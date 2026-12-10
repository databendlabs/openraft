#!/usr/bin/env python3
"""Tables for #2648's report from run-2648.sh's output directory.

Usage: analyze_2648.py RUN_DIR [--rounds N] > tables.md

For each delay, flush wait and client count it splits a write into phases, from the per-write
rows of write_trace.py's --json output, and subtracts the external delays:

  netem         half the echo probe's added round trip, from the probe run in the same round with
                the same delay, or, where that probe is missing, the median of every other probe
                with that delay, the grid's and those run after it, echo-d<delay>-post-<n>.txt;
                against the probes without netem; a constant, so subtracted per write
  flush worker  the quorum follower's enqueued_to_flushed for the write's append: raft-log's flush
                worker picking the append up, waiting for more (flush wait default), writing and
                syncing it, until its callback; subtracted per write

The flush metrics' sync and group-wait p50 of each node are listed beside, per batch.

The phase values are p50 and p99 over the run's writes; a table cell is the median of the
rounds' values, and the per-round tables list every round.
"""

import argparse
import json
import re
import statistics
import sys
from pathlib import Path

DELAYS = (100, 500)
WAITS = ("0", "default")
CLIENTS = (1, 16, 256)

# Each phase is a sum of hops or parts of write_trace.py's rows.
PHASES = (
    ("client HTTP", ("client_to_leader", "leader_to_client")),
    ("leader intake", ("leader_intake",)),
    ("replication start", ("replication_start",)),
    ("RPC to follower", ("rpc_to_follower",)),
    ("follower flush", ("follower_flush",)),
    ("reply to leader", ("follower_answer", "response_encode", "response_transport", "response_decode")),
    ("commit and apply", ("reply_to_apply", "apply_to_response")),
)
# The external delay inside each phase.
EXTERNAL = {"RPC to follower": "netem", "follower flush": "worker", "reply to leader": "netem"}


def pct(values, q):
    values = sorted(values)
    return values[min(len(values) - 1, int(round((len(values) - 1) * q)))]


def probe_rtt(path):
    text = path.read_text() if path.exists() else ""
    match = re.search(r"p50 ([0-9.]+)", text)
    return float(match.group(1)) if match else None


def netem_one_way(run_dir, delay, rnd):
    base = median([probe_rtt(p) for p in run_dir.glob("echo-d0*.txt")])
    with_netem = probe_rtt(run_dir / f"echo-d{delay}-r{rnd}.txt")
    if with_netem is None:
        with_netem = median([probe_rtt(p) for p in run_dir.glob(f"echo-d{delay}-*.txt")])
    return (with_netem - base) / 2


def value(row, name):
    return row[name] if name in row else row["parts"][name]


def phase_rows(summary, netem_ns):
    """Per-write phase durations, ns, and the remainder after the external delays."""
    appends = {(a["index"], a["node"]): a for a in summary["flush"]["appends"]}
    out = []
    for row in summary["writes"]:
        append = appends.get((row["index"], row["quorum_follower"]))
        if not row.get("parts") or append is None:
            continue
        phases = {name: sum(value(row, part) for part in parts) for name, parts in PHASES}
        external = {"netem": netem_ns, "worker": append["enqueued_to_flushed"]}
        remainder = {name: phases[name] - external[EXTERNAL[name]] for name in EXTERNAL}
        # What is left of the write without the client's HTTP, netem both ways and the flush worker.
        openraft = row["total"] - phases["client HTTP"] - 2 * netem_ns - external["worker"]
        out.append((row["total"], phases, remainder, external["worker"], row["parts"], openraft))
    return out


def run_tables(run_dir, delay, wait, clients, rnd):
    name = f"d{delay}-w{wait}-c{clients}-r{rnd}"
    traced = run_dir / f"{name}-trace"
    summary = json.loads((traced / "write-trace-summary.json").read_text())
    netem = netem_one_way(run_dir, delay, rnd)
    rows = phase_rows(summary, netem * 1000)
    flush = summary["flush"]["wal_flush"]
    result = {
        "netem_us": netem,
        "writes": len(rows),
        "missing": sum(summary["missing"].values()) if isinstance(summary["missing"], dict) else summary["missing"],
        "total": [pct([r[0] for r in rows], q) / 1000 for q in (0.5, 0.99)],
        "phases": {p: [pct([r[1][p] for r in rows], q) / 1000 for q in (0.5, 0.99)] for p, _ in PHASES},
        "remainder": {p: [pct([r[2][p] for r in rows], q) / 1000 for q in (0.5, 0.99)] for p in EXTERNAL},
        "worker": [pct([r[3] for r in rows], q) / 1000 for q in (0.5, 0.99)],
        "openraft": [pct([r[5] for r in rows], q) / 1000 for q in (0.5, 0.99)],
        "openraft_mean": statistics.fmean(r[5] for r in rows) / 1000,
        "total_mean": statistics.fmean(r[0] for r in rows) / 1000,
        "parts": {part: [pct([r[4][part] for r in rows], q) / 1000 for q in (0.5, 0.99)]
                  for part in ("replication_wakeup", "request_transport", "follower_intake", "response_transport",
                               "state_machine", "response_wakeup")},
        "sync_p50": {n: m["percentiles"]["sync"]["p50_us"] for n, m in flush.items()},
        "group_wait_p50": {n: m["percentiles"]["group_wait"]["p50_us"] for n, m in flush.items()},
        "batch_appends": {n: m["write_request_count"] / max(1, m["sync_batch_count"]) for n, m in flush.items()},
    }
    for kind, path in (("traced", traced), ("untraced", run_dir / name)):
        report = json.loads((path / "report.json").read_text())
        write = report["workload"]["write"]
        cpu = report["workload"].get("cpu", {})
        result[kind] = {
            "rate": write["operations_per_second"],
            "p50": write["latency"]["p50_ns"] / 1000,
            "p99": write["latency"]["p99_ns"] / 1000,
            "cpu_per_write": (cpu.get("total_ns_per_write") or 0) / 1000,
            "leader_cpu_per_write": (cpu.get("nodes", {}).get("1", {}).get("ns_per_write") or 0) / 1000,
        }
    return result


def fmt(x):
    if x is None:
        return "—"
    return f"{x:,.0f}" if abs(x) >= 100 else f"{x:.1f}"


def median(values):
    values = [v for v in values if v is not None]
    return statistics.median(values) if values else None


def rng(values):
    values = [v for v in values if v is not None]
    if not values:
        return "—"
    lo, hi = min(values), max(values)
    return fmt(lo) if fmt(lo) == fmt(hi) else f"{fmt(lo)}–{fmt(hi)}"


def main():
    parser = argparse.ArgumentParser(description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter)
    parser.add_argument("run_dir", type=Path)
    parser.add_argument("--rounds", type=int, default=3)
    parser.add_argument("--json", type=Path)
    args = parser.parse_args()
    rounds = range(1, args.rounds + 1)
    data = {}
    for delay in DELAYS:
        for wait in WAITS:
            for clients in CLIENTS:
                for rnd in rounds:
                    try:
                        data[(delay, wait, clients, rnd)] = run_tables(args.run_dir, delay, wait, clients, rnd)
                    except (FileNotFoundError, KeyError) as error:
                        print(f"<!-- missing d{delay}-w{wait}-c{clients}-r{rnd}: {error!r} -->", file=sys.stderr)

    out = []
    w = out.append
    w("# Tables\n")
    w("Generated by `results/analyze_2648.py` from run-2648.sh's output. µs. A cell of the phase tables")
    w("is the median of the three rounds' values; the round tables give every round.\n")

    w("## Overview\n")
    w("Ranges over the rounds. Untraced runs measure 30 s; traced runs 30 s with one client and 10 s")
    w("with more. The untraced latency is the driver's, from each write's scheduled arrival; the traced")
    w("one is the sum of a write's hops, from the driver's send to its receipt of the response. CPU is")
    w("user plus system time of the three nodes and the driver per write.\n")
    w("| delay | flush wait | clients | writes/s | untraced p50 | untraced p99 | traced p50 | traced p99 "
      "| CPU per write, untraced | splits |")
    w("| --: | :-- | --: | --: | --: | --: | --: | --: | --: | --: |")
    for delay in DELAYS:
        for wait in WAITS:
            for clients in CLIENTS:
                rs = [data.get((delay, wait, clients, r)) for r in rounds]
                rs = [r for r in rs if r]
                if not rs:
                    continue
                w(f"| {delay} µs | {wait} | {clients} | {rng([r['untraced']['rate'] for r in rs])} "
                  f"| {rng([r['untraced']['p50'] for r in rs])} | {rng([r['untraced']['p99'] for r in rs])} "
                  f"| {rng([r['total'][0] for r in rs])} | {rng([r['total'][1] for r in rs])} "
                  f"| {rng([r['untraced']['cpu_per_write'] for r in rs])} "
                  f"| {sum(r['writes'] for r in rs):,} of {sum(r['writes'] + r['missing'] for r in rs):,} |")
    w("")

    w("## Where a write's time goes\n")
    w("Per write: the client's HTTP hops, netem both ways, the quorum follower's flush worker, and")
    w("what is left, Openraft's phases with the HTTP RPC stack and every thread's wake-up. p50 and p99")
    w("are of each per-write value, so they do not add up; the means do. Median of the rounds.\n")
    w("| delay | flush wait | clients | write p50 / p99 | client HTTP p50 | netem, both ways | flush worker p50 "
      "| Openraft p50 / p99 | Openraft mean, share of the write's |")
    w("| --: | :-- | --: | --: | --: | --: | --: | --: | --: |")
    for delay in DELAYS:
        for wait in WAITS:
            for clients in CLIENTS:
                rs = [data[(delay, wait, clients, r)] for r in rounds if (delay, wait, clients, r) in data]
                if not rs:
                    continue
                share = median([r["openraft_mean"] / r["total_mean"] for r in rs]) * 100
                w(f"| {delay} µs | {wait} | {clients} | {fmt(median([r['total'][0] for r in rs]))} / "
                  f"{fmt(median([r['total'][1] for r in rs]))} | {fmt(median([r['phases']['client HTTP'][0] for r in rs]))} "
                  f"| {fmt(2 * median([r['netem_us'] for r in rs]))} | {fmt(median([r['worker'][0] for r in rs]))} "
                  f"| {fmt(median([r['openraft'][0] for r in rs]))} / {fmt(median([r['openraft'][1] for r in rs]))} "
                  f"| {fmt(median([r['openraft_mean'] for r in rs]))}, {share:.0f}% |")
    w("")

    for delay in DELAYS:
        for wait in WAITS:
            w(f"## netem {delay} µs each way, flush wait {wait}\n")
            cols = [c for c in CLIENTS if any(data.get((delay, wait, c, r)) for r in rounds)]
            if not cols:
                continue
            netem = median([data[(delay, wait, c, r)]["netem_us"] for c in cols for r in rounds
                            if (delay, wait, c, r) in data])
            w(f"netem added {fmt(netem)} µs each way, the median over the rounds' probes.\n")
            w("| phase | " + " | ".join(f"{c} client{'s' if c > 1 else ''} p50 / p99" for c in cols) + " |")
            w("| :-- |" + " --: |" * len(cols))
            for phase, _ in PHASES:
                cells = []
                for c in cols:
                    rs = [data[(delay, wait, c, r)] for r in rounds if (delay, wait, c, r) in data]
                    cells.append(f"{fmt(median([r['phases'][phase][0] for r in rs]))} / "
                                 f"{fmt(median([r['phases'][phase][1] for r in rs]))}")
                w(f"| {phase} | " + " | ".join(cells) + " |")
                inner = {"replication start": "replication_wakeup", "RPC to follower": "follower_intake",
                         "commit and apply": "response_wakeup"}.get(phase)
                if inner:
                    parts = []
                    for c in cols:
                        rs = [data[(delay, wait, c, r)] for r in rounds if (delay, wait, c, r) in data]
                        parts.append(f"{fmt(median([r['parts'][inner][0] for r in rs]))} / "
                                     f"{fmt(median([r['parts'][inner][1] for r in rs]))}")
                    w(f"| &nbsp;&nbsp;of which `{inner}` | " + " | ".join(parts) + " |")
                if phase in EXTERNAL:
                    ext = []
                    rem = []
                    for c in cols:
                        rs = [data[(delay, wait, c, r)] for r in rounds if (delay, wait, c, r) in data]
                        if EXTERNAL[phase] == "netem":
                            ext.append(f"{fmt(median([r['netem_us'] for r in rs]))}")
                        else:
                            ext.append(f"{fmt(median([r['worker'][0] for r in rs]))} / "
                                       f"{fmt(median([r['worker'][1] for r in rs]))}")
                        rem.append(f"{fmt(median([r['remainder'][phase][0] for r in rs]))} / "
                                   f"{fmt(median([r['remainder'][phase][1] for r in rs]))}")
                    label = "netem" if EXTERNAL[phase] == "netem" else "flush worker"
                    w(f"| &nbsp;&nbsp;{label} | " + " | ".join(ext) + " |")
                    w(f"| &nbsp;&nbsp;remainder | " + " | ".join(rem) + " |")
            cells = []
            for c in cols:
                rs = [data[(delay, wait, c, r)] for r in rounds if (delay, wait, c, r) in data]
                cells.append(f"**{fmt(median([r['total'][0] for r in rs]))} / {fmt(median([r['total'][1] for r in rs]))}**")
            w("| **write** | " + " | ".join(cells) + " |")
            w("")

    w("## Every round\n")
    for key in sorted(data):
        delay, wait, clients, rnd = key
        r = data[key]
        w(f"### d{delay}-w{wait}-c{clients}-r{rnd}\n")
        w(f"{r['writes']:,} writes split, {r['missing']} not; netem {fmt(r['netem_us'])} µs each way; "
          f"traced {r['traced']['rate']:,.0f} writes/s, untraced {r['untraced']['rate']:,.0f}.\n")
        w("| phase | p50 | p99 | remainder p50 | remainder p99 |")
        w("| :-- | --: | --: | --: | --: |")
        for phase, _ in PHASES:
            p50, p99 = r["phases"][phase]
            rem = r["remainder"].get(phase)
            w(f"| {phase} | {fmt(p50)} | {fmt(p99)} | {fmt(rem[0]) if rem else ''} | {fmt(rem[1]) if rem else ''} |")
        w(f"| **write** | {fmt(r['total'][0])} | {fmt(r['total'][1])} | | |")
        w(f"| flush worker | {fmt(r['worker'][0])} | {fmt(r['worker'][1])} | | |")
        w(f"| Openraft | {fmt(r['openraft'][0])} | {fmt(r['openraft'][1])} | | |")
        for part, (p50, p99) in r["parts"].items():
            w(f"| `{part}` | {fmt(p50)} | {fmt(p99)} | | |")
        w("")
        w("| node | sync p50 | group wait p50 | appends per sync |")
        w("| --: | --: | --: | --: |")
        for node in sorted(r["sync_p50"]):
            w(f"| {node} | {fmt(r['sync_p50'][node])} | {fmt(r['group_wait_p50'][node])} | {r['batch_appends'][node]:.2f} |")
        w("")
    print("\n".join(out))
    if args.json:
        args.json.write_text(json.dumps({"-".join(map(str, k)): v for k, v in data.items()}, indent=1) + "\n")


if __name__ == "__main__":
    main()
