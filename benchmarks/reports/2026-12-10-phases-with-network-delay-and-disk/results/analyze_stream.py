#!/usr/bin/env python3
"""Tables for the streaming rerun of #2648's rows, from run-stream.sh's output.

Usage: analyze_stream.py RUN_DIR [--rounds N] [--clients N ...] > tables-stream.md

Each row runs once with the node binary that sends one AppendEntries at a time per follower,
`seq`, and once with the one that streams them, `stream`. The phases are those of
analyze_2648.py, computed the same way; a cell is the median of the rounds, or their range. A run
without a client count in its name, as the first run-stream.sh named them, has 16 clients.
"""

import argparse
import json
import sys
from pathlib import Path

import analyze_2648 as base

DELAYS = (100, 500)
WAITS = ("0", "default")
BINARIES = ("seq", "stream")


def followers(report):
    return [n for n, s in report["runtime_stats"].items() if s["state"] != "Leader"]


def follower_flush(report, summary):
    """Per follower over the whole run, warmup included: entries per append, the log's length over
    its flush requests, one per append; appends per sync; and syncs per log entry."""
    flush = summary["flush"]["wal_flush"]
    last = max(report["verification"]["applied_boundaries"].values())
    nodes = [flush[n] for n in followers(report)]
    return {
        "entries_per_append": [last / m["write_request_count"] for m in nodes],
        "appends_per_sync": [m["write_request_count"] / m["sync_batch_count"] for m in nodes],
        "syncs_per_write": [m["sync_batch_count"] / last for m in nodes],
    }


def run_name(run_dir, delay, wait, clients, binary, rnd):
    name = f"d{delay}-w{wait}-c{clients}-{binary}-r{rnd}"
    unnamed = f"d{delay}-w{wait}-{binary}-r{rnd}"
    if clients == 16 and not (run_dir / name).exists() and (run_dir / unnamed).exists():
        return unnamed
    return name


def run_tables(run_dir, delay, wait, clients, binary, rnd):
    name = run_name(run_dir, delay, wait, clients, binary, rnd)
    traced = run_dir / f"{name}-trace"
    summary = json.loads((traced / "write-trace-summary.json").read_text())
    netem = base.netem_one_way(run_dir, delay, rnd)
    rows = base.phase_rows(summary, netem * 1000)
    pct = base.pct
    result = {
        "netem_us": netem,
        "writes": len(rows),
        "missing": sum(summary["missing"].values()) if isinstance(summary["missing"], dict) else summary["missing"],
        "total": [pct([r[0] for r in rows], q) / 1000 for q in (0.5, 0.99)],
        "phases": {p: [pct([r[1][p] for r in rows], q) / 1000 for q in (0.5, 0.99)] for p, _ in base.PHASES},
        "worker": [pct([r[3] for r in rows], q) / 1000 for q in (0.5, 0.99)],
        "openraft": [pct([r[5] for r in rows], q) / 1000 for q in (0.5, 0.99)],
        "wakeup": [pct([r[4]["replication_wakeup"] for r in rows], q) / 1000 for q in (0.5, 0.99)],
        **follower_flush(json.loads((traced / "report.json").read_text()), summary),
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
            "follower_cpu_per_write": [cpu["nodes"][n]["ns_per_write"] / 1000 for n in followers(report)],
        }
    return result


def main():
    parser = argparse.ArgumentParser(description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter)
    parser.add_argument("run_dir", type=Path)
    parser.add_argument("--rounds", type=int, default=3)
    parser.add_argument("--clients", type=int, nargs="+", default=[16])
    parser.add_argument("--json", type=Path)
    parser.add_argument("--calibration", type=Path, help="calibration.tsv of the streaming binary's saturation search")
    args = parser.parse_args()
    rounds = range(1, args.rounds + 1)
    data = {}
    profiles = [(delay, wait, clients) for delay in DELAYS for wait in WAITS for clients in args.clients]
    for delay, wait, clients in profiles:
        for binary in BINARIES:
            for rnd in rounds:
                try:
                    data[(delay, wait, clients, binary, rnd)] = run_tables(args.run_dir, delay, wait, clients, binary, rnd)
                except (FileNotFoundError, KeyError) as error:
                    name = run_name(args.run_dir, delay, wait, clients, binary, rnd)
                    print(f"<!-- missing {name}: {error!r} -->", file=sys.stderr)

    fmt, median, rng = base.fmt, base.median, base.rng

    def rows_of(delay, wait, clients, binary):
        return [data[(delay, wait, clients, binary, r)] for r in rounds if (delay, wait, clients, binary, r) in data]

    out = []
    w = out.append
    counts = " and ".join(map(str, args.clients))
    w(f"# Tables: one AppendEntries at a time against streamed, {counts} client{'s' * (args.clients != [1])}\n")
    w("Generated by `results/analyze_stream.py` from run-stream.sh's output. µs. `seq` sends one")
    w("AppendEntries at a time per follower, `stream` streams them; each row ran both, interleaved, at")
    w("the paced rate of the #2648 grid.\n")

    w("## Overview\n")
    w("Ranges over the rounds. Untraced latency is the driver's, from each write's scheduled arrival;")
    w("traced latency is the sum of a write's hops. CPU is user plus system time of the three nodes")
    w("and the driver per write.\n")
    w("| delay | flush wait | clients | transport | writes/s | untraced p50 | untraced p99 | traced p50 "
      "| traced p99 | CPU per write | leader CPU per write | splits |")
    w("| --: | :-- | --: | :-- | --: | --: | --: | --: | --: | --: | --: | --: |")
    for delay, wait, clients in profiles:
        for binary in BINARIES:
            rs = rows_of(delay, wait, clients, binary)
            if not rs:
                continue
            w(f"| {delay} µs | {wait} | {clients} | {binary} | {rng([r['untraced']['rate'] for r in rs])} "
              f"| {rng([r['untraced']['p50'] for r in rs])} | {rng([r['untraced']['p99'] for r in rs])} "
              f"| {rng([r['total'][0] for r in rs])} | {rng([r['total'][1] for r in rs])} "
              f"| {rng([r['untraced']['cpu_per_write'] for r in rs])} "
              f"| {rng([r['untraced']['leader_cpu_per_write'] for r in rs])} "
              f"| {sum(r['writes'] for r in rs):,} of {sum(r['writes'] + r['missing'] for r in rs):,} |")
    w("")

    w("## Phases\n")
    w("p50 / p99 of each traced write's phases, median of the rounds; `replication_wakeup` is the part")
    w("of replication start until the task reads the entries.\n")
    w("| delay | flush wait | clients | transport | write | replication start | of which `replication_wakeup` "
      "| RPC to follower | follower flush | reply to leader | Openraft |")
    w("| --: | :-- | --: | :-- | --: | --: | --: | --: | --: | --: | --: |")
    for delay, wait, clients in profiles:
        for binary in BINARIES:
            rs = rows_of(delay, wait, clients, binary)
            if not rs:
                continue

            def cell(get):
                return f"{fmt(median([get(r)[0] for r in rs]))} / {fmt(median([get(r)[1] for r in rs]))}"

            w(f"| {delay} µs | {wait} | {clients} | {binary} | {cell(lambda r: r['total'])} "
              f"| {cell(lambda r: r['phases']['replication start'])} | {cell(lambda r: r['wakeup'])} "
              f"| {cell(lambda r: r['phases']['RPC to follower'])} | {cell(lambda r: r['phases']['follower flush'])} "
              f"| {cell(lambda r: r['phases']['reply to leader'])} | {cell(lambda r: r['openraft'])} |")
    w("")
    w("## Follower appends and syncs\n")
    w("Per follower over each traced run, warmup included, and its CPU per write untraced; ranges over")
    w("the rounds and both followers.\n")
    w("| delay | flush wait | clients | transport | entries per append | appends per sync | syncs per write "
      "| follower CPU per write |")
    w("| --: | :-- | --: | :-- | --: | --: | --: | --: |")
    for delay, wait, clients in profiles:
        for binary in BINARIES:
            rs = rows_of(delay, wait, clients, binary)
            if not rs:
                continue

            def every(key):
                return [x for r in rs for x in r[key]]

            def ratio(values):
                lo, hi = f"{min(values):.2f}", f"{max(values):.2f}"
                return lo if lo == hi else f"{lo}–{hi}"

            w(f"| {delay} µs | {wait} | {clients} | {binary} | {ratio(every('entries_per_append'))} "
              f"| {ratio(every('appends_per_sync'))} | {ratio(every('syncs_per_write'))} "
              f"| {rng([x for r in rs for x in r['untraced']['follower_cpu_per_write']])} |")
    w("")

    if args.calibration:
        w("## Saturation, streamed\n")
        w("calibrate-2648.sh's search with 16 clients and the `stream` binary: the driver offers 2,000,")
        w("4,000, … writes/s for 8 s each until a step completes less than 95% of the offer or its p50")
        w("exceeds 10 ms; cores are the driver's and the leader's over the step.\n")
        w("| delay | flush wait | offered | completed/s | p50 | p99 | driver cores | leader cores |")
        w("| --: | :-- | --: | --: | --: | --: | --: | --: |")
        lines = args.calibration.read_text().splitlines()[1:]
        for line in lines:
            delay, wait, _clients, offered, done, p50, p99, _p2a, driver, leader = line.split("\t")
            w(f"| {delay} µs | {wait} | {int(offered):,} | {int(done):,} | {int(p50):,} | {int(p99):,} | {driver} | {leader} |")
        w("")
    print("\n".join(out).rstrip("\n"))
    if args.json:
        args.json.write_text(json.dumps({"-".join(map(str, k)): v for k, v in data.items()}, indent=1) + "\n")


if __name__ == "__main__":
    main()
