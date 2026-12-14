#!/usr/bin/env python3
"""Tables for the lone-write variants of run-lone.sh (#2710).

Usage: analyze_lone.py RUN_DIR... [--rounds N] > tables-lone.md
       analyze_lone.py --hops RUN_DIR... [--rounds N] >> tables-lone.md

Each RUN_DIR is one batch of run-lone.sh. For each batch, variant and round: the p50 of each phase
of analyze_2648.py over the run's traced writes, netem subtracted from the request and the reply,
and the p50 of the parts of replication start and of the request; then the CPUs' clock and idle
residency that turbostat recorded, and the scheduling delays that `perf sched latency` measured in
the sched runs. With --hops, only each hop's p50 over the run's slow writes, those over 700 µs,
and over the others. A run missing from a batch is listed on stderr.
"""

import argparse
import json
import re
import sys
from pathlib import Path

import analyze_2648 as base

VARIANTS = ("c16", "base", "w1", "own-cores", "poll", "c1", "c1-nodes", "c1-driver", "c1-one", "no-c1e", "no-c6",
            "max-freq", "sched")
# A write slower than this, µs, is slow: with C1E and C6 disabled, a run's p95 was 570 µs; the slow
# writes' p50 is about 900.
SLOW_US = 700
REQUEST_PARTS = ("request_encode", "request_transport", "request_decode", "follower_intake")
START_PARTS = ("replication_wakeup", "replication_read", "request_build")
HOPS = ("client_to_leader", "leader_intake", "replication_start", "rpc_to_follower", "follower_to_reply",
        "reply_to_apply", "apply_to_response", "leader_to_client")


def run_row(run_dir, variant, rnd):
    path = run_dir / f"{variant}-r{rnd}"
    summary = json.loads((path / "write-trace-summary.json").read_text())
    netem = base.netem_one_way(run_dir, 100, rnd) * 1000
    rows = base.phase_rows(summary, netem)
    p50 = lambda values: base.pct(values, 0.5) / 1000
    write = json.loads((path / "report.json").read_text())["workload"]["write"]
    groups = {"slow": [w for w in summary["writes"] if w["total"] > SLOW_US * 1000],
              "fast": [w for w in summary["writes"] if w["total"] <= SLOW_US * 1000]}
    return {
        "hops": {name: (len(group), [p50([w[hop] for w in group]) if group else None for hop in ("total", *HOPS)])
                 for name, group in groups.items()},
        "writes": len(rows),
        "slow_share": sum(r[0] > SLOW_US * 1000 for r in rows) / len(rows),
        "driver_p50": write["latency"]["p50_ns"] / 1000,
        "total": p50([r[0] for r in rows]),
        "phases": {name: p50([r[1][name] for r in rows]) for name, _ in base.PHASES},
        "request_beyond_netem": p50([r[2]["RPC to follower"] for r in rows]),
        "reply_beyond_netem": p50([r[2]["reply to leader"] for r in rows]),
        "flush_worker": p50([r[3] for r in rows]),
        "openraft": p50([r[5] for r in rows]),
        "parts": {part: p50([r[4][part] for r in rows]) for part in (*START_PARTS, *REQUEST_PARTS)},
    }


def cpu_sets(run_dir):
    """The node CPUs and the driver CPUs that run-lone.sh pinned to."""
    lines = (run_dir / "cpu-sets.txt").read_text().splitlines()
    return {role: {int(c) for c in lines[i].split(",")} for i, role in enumerate(("nodes", "driver"))}


def turbostat(path, sets):
    """Per CPU set, the clock while busy weighted by busy time, MHz, the busy share and the C1E and
    C6 residency, %; and package 0's PC2 and PC6 residency, % of time, PC2 None where turbostat did
    not record it, and uncore clock, MHz. A CPU's row lists the per-CPU columns; the first CPU of a
    package also lists the package's."""
    sums = {role: [0.0, 0.0, 0.0, 0.0, 0] for role in sets}
    package = {"Pkg%pc2": [], "Pkg%pc6": [], "UncMHz": []}
    header = None
    for line in path.read_text().splitlines():
        fields = line.split()
        if not fields:
            continue
        if fields[0] == "Package":
            header = fields
            continue
        if header is None or len(fields) < header.index("C6%") + 1 or fields[0] == "-":
            continue
        row = dict(zip(header, fields))
        if row["Package"] == "0" and len(fields) == len(header):
            for column, values in package.items():
                if column in row:
                    values.append(float(row[column]))
        cpu = int(row["CPU"])
        for role, cpus in sets.items():
            if cpu in cpus:
                busy = float(row["Busy%"])
                entry = sums[role]
                entry[0] += busy * float(row["Bzy_MHz"])
                entry[1] += busy
                entry[2] += float(row["C1E%"])
                entry[3] += float(row["C6%"])
                entry[4] += 1
    out = {}
    for role, (mhz, busy, c1e, c6, n) in sums.items():
        out[role] = (mhz / busy if busy else 0.0, busy / n if n else 0.0, c1e / n if n else 0.0,
                     c6 / n if n else 0.0)
    mean = lambda values: sum(values) / len(values) if values else None
    return out, mean(package["Pkg%pc2"]), mean(package["Pkg%pc6"]), mean(package["UncMHz"])


def sched_delays(path):
    """Per row of `perf sched latency`, the task, its switches and its average and maximum
    scheduling delay, ms."""
    found = []
    for line in path.read_text().splitlines():
        match = re.match(r"\s*(\S[^|]*?)\s*\|\s*([\d.]+) ms\s*\|\s*(\d+)\s*\|\s*avg:\s*([\d.]+) ms\s*\|\s*max:\s*([\d.]+) ms", line)
        if match:
            task, _runtime, switches, avg, peak = match.groups()
            found.append((task, int(switches), float(avg), float(peak)))
    return found


def main():
    parser = argparse.ArgumentParser(description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter)
    parser.add_argument("run_dirs", type=Path, nargs="+")
    parser.add_argument("--rounds", type=int, default=3)
    parser.add_argument("--hops", action="store_true", help="print only the slow and fast writes per hop")
    args = parser.parse_args()
    data = {}
    for run_dir in args.run_dirs:
        for variant in VARIANTS:
            for rnd in range(1, args.rounds + 1):
                try:
                    data[(run_dir, variant, rnd)] = run_row(run_dir, variant, rnd)
                except (FileNotFoundError, KeyError) as error:
                    print(f"<!-- missing {run_dir.name}/{variant}-r{rnd}: {error!r} -->", file=sys.stderr)
    fmt = base.fmt
    if args.hops:
        out = ["", "## Slow and fast writes per hop", "",
               "Generated by `results/analyze_lone.py --hops`: each hop's p50 over the run's writes over",
               "700 µs, then over the others, µs, netem included; every traced write.", "",
               "| batch | variant | round | slow / fast writes | total | " + " | ".join(f"`{hop}`" for hop in HOPS) + " |",
               "| :-- | :-- | --: | --: | --: |" + " --: |" * len(HOPS)]
        for (run_dir, variant, rnd), row in data.items():
            (n_slow, slow), (n_fast, fast) = row["hops"]["slow"], row["hops"]["fast"]
            cells = [" / ".join("–" if v is None else fmt(v) for v in pair) for pair in zip(slow, fast)]
            out.append(f"| {run_dir.name} | {variant} | {rnd} | {n_slow:,} / {n_fast:,} | " + " | ".join(cells) + " |")
        print("\n".join(out))
        return
    out = ["# Tables: a lone write's phases under each variant", ""]
    out += ["Generated by `results/analyze_lone.py` from run-lone.sh's output: the one-client row with",
            "100 µs of netem and no flush wait, and `c16`, 16 clients at 12,489 writes/s. p50 over each",
            "run's traced writes, µs; the request and the reply without netem. A batch is one run of",
            "run-lone.sh, named by its output directory; `over 700 µs` is the share of traced writes",
            "slower than that.", ""]
    out += ["## Phases", ""]
    names = [name for name, _ in base.PHASES]
    out += ["| batch | variant | round | writes | over 700 µs | driver p50 | traced write | " + " | ".join(names)
            + " | Openraft |", "| :-- | :-- | --: | --: | --: | --: | --: |" + " --: |" * (len(names) + 1)]
    for (run_dir, variant, rnd), row in data.items():
        cells = []
        for name in names:
            value = row["phases"][name]
            if name == "RPC to follower":
                value = row["request_beyond_netem"]
            elif name == "reply to leader":
                value = row["reply_beyond_netem"]
            cells.append(fmt(value))
        out.append(f"| {run_dir.name} | {variant} | {rnd} | {row['writes']:,} | {row['slow_share']:.0%} | {fmt(row['driver_p50'])} | "
                   f"{fmt(row['total'])} | "
                   + " | ".join(cells) + f" | {fmt(row['openraft'])} |")
    out += ["", "## Parts of replication start and of the request", ""]
    parts = (*START_PARTS, *REQUEST_PARTS)
    out += ["| batch | variant | round | " + " | ".join(f"`{part}`" for part in parts) + " |",
            "| :-- | :-- | --: |" + " --: |" * len(parts)]
    for (run_dir, variant, rnd), row in data.items():
        out.append(f"| {run_dir.name} | {variant} | {rnd} | " + " | ".join(fmt(row["parts"][part]) for part in parts) + " |")
    clock = []
    for (run_dir, variant, rnd), row in data.items():
        path = run_dir / f"{variant}-r{rnd}-turbostat.txt"
        if path.exists():
            roles, pc2, pc6, uncore = turbostat(path, cpu_sets(run_dir))
            cells = [f"{mhz:,.0f} | {busy:.2f} | {c1e:.1f} | {c6:.1f}" for mhz, busy, c1e, c6 in
                     (roles["nodes"], roles["driver"])]
            clock.append(f"| {run_dir.name} | {variant} | {rnd} | {row['slow_share']:.0%} | " + " | ".join(cells)
                         + f" | {'' if pc2 is None else f'{pc2:.1f}'} | {pc6:.1f} | {uncore:,.0f} |")
    if clock:
        out += ["", "## CPU clock and idle residency", "",
                "turbostat over 20 s of the measured window: for the nodes' and the driver's CPUs, the clock",
                "while busy weighted by busy time, MHz, and the busy, C1E and C6 shares, %; package 0's PC2",
                "share, recorded in lone5 only, and PC6 share, %, and uncore clock, MHz.", "",
                "| batch | variant | round | over 700 µs | nodes MHz | busy | C1E | C6 | driver MHz | busy | C1E | C6 | PC2 | PC6 | uncore MHz |",
                "| :-- | :-- | --: | --: | --: | --: | --: | --: | --: | --: | --: | --: | --: | --: | --: |", *clock]
    out += ["", "## Scheduling delay, sched runs", "",
            "`perf sched latency` over 5 s of the measured window, the 12 tasks with the most context",
            "switches: threads of one name form one row, `(N)` the number of threads; the average and",
            "maximum delay from wake-up to running, ms.", ""]
    for (run_dir, variant, rnd), row in data.items():
        path = run_dir / f"{variant}-r{rnd}-sched-latency.txt"
        if variant != "sched" or not path.exists():
            continue
        delays = sorted(sched_delays(path), key=lambda item: -item[1])[:12]
        out += [f"### {run_dir.name}, round {rnd}: {row['slow_share']:.0%} over 700 µs", "",
                "| task | switches | avg delay | max delay |", "| :-- | --: | --: | --: |"]
        out += [f"| `{name}` | {n:,} | {avg:.3f} | {peak:.3f} |" for name, n, avg, peak in delays]
        out.append("")
    print("\n".join(out).rstrip("\n"))


if __name__ == "__main__":
    main()
