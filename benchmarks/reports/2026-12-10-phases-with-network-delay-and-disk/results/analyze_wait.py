#!/usr/bin/env python3
"""Tables for #2727's flush-wait sweep at three rates per delay, from run-cap.sh's output.

Usage: analyze_wait.py RUN_DIR [TAIL_DIR] [--rounds N] [--json PATH] > tables-wait-rates.md

RUN_DIR holds the runs of 16 clients with 64 requests in flight, flush waits of 0 to 1,000 µs, and
the rates of RATES; a run at a rate other than the #2648 grid's paced one is named
`d<delay>-q<rate>-w<wait>-cap64-r<round>`. The phases and counts are those of analyze_stream.py.
TAIL_DIR, from run-cap.sh with HISTORY=1, holds untraced runs that record every write and each
node's files; the last table lists each write slower than 5 ms against the WAL chunk files the
nodes created.
"""

import argparse
import json
import sys
from pathlib import Path

import analyze_2648 as base
import analyze_stream as stream

RATES = {100: (3000, 6000, 12489), 500: (1250, 2500, 5064)}
PACED = {100: 12489, 500: 5064}
WAITS = ("0", "50", "100", "200", "500", "750", "1000")
SLOW_MS = 5


_netem_one_way = base.netem_one_way


def netem_one_way(run_dir, delay, rnd):
    """The netem probe of a delay, whose name has no rate: `100-q3000` probes as `100`."""
    return _netem_one_way(run_dir, int(str(delay).split("-")[0]), rnd)


base.netem_one_way = netem_one_way


def run_tables(run_dir, delay, rate, wait, rnd):
    """analyze_stream.run_tables names a run `d<delay>-w<wait>-cap64-r<round>`; a rate other than
    the paced one goes into the delay's part, `d<delay>-q<rate>-...`."""
    q = "" if rate == PACED[delay] else f"-q{rate}"
    return stream.run_tables(run_dir, f"{delay}{q}", wait, 16, "cap64", rnd)


def gap_us(rate):
    """The gap between a follower's appends when each carries one write: 16 clients' writes
    arrive at `rate`, and with 64 in flight each goes out alone."""
    return 1e6 / rate


def tail(tail_dir, w):
    w("## Writes over 5 ms and WAL chunk files\n")
    w(f"Untraced runs with every write recorded: 100 µs of netem, 12,489 writes/s, flush wait 500 µs.")
    w("For each run, the writes over 5 ms, grouped where they follow each other within 100 ms: the")
    w("group's first scheduled arrival, s from the start, its writes, and its slowest; and each WAL")
    w("chunk file a node created after its first, s from the start, that is, when a chunk closed.\n")
    w("| run | p99 µs | writes over 5 ms | groups: start s, writes, slowest ms | chunks created, s |")
    w("| :-- | --: | --: | :-- | :-- |")
    for run in sorted(p for p in tail_dir.iterdir() if p.is_dir() and (p / "history.jsonl").exists()):
        report = json.loads((run / "report.json").read_text())
        if not report.get("success"):
            continue
        p99 = report["workload"]["write"]["latency"]["p99_ns"] / 1000
        wall_ns, mono_ns = map(int, (run / "clock.txt").read_text().split())
        origin = report["window"]["client_origin_monotonic_ns"]
        slow = []
        for line in (run / "history.jsonl").read_text().splitlines():
            e = json.loads(line)
            if e.get("kind") == "write" and e.get("outcome") == "completed":
                latency = (e["completed_ns"] - e["scheduled_ns"]) / 1e6
                if latency > SLOW_MS:
                    slow.append((e["scheduled_ns"] / 1e9, latency))
        slow.sort()
        groups = []
        for t, latency in slow:
            if groups and t - groups[-1][1] < 0.1:
                g = groups[-1]
                groups[-1] = (g[0], t, g[2] + 1, max(g[3], latency))
            else:
                groups.append((t, t, 1, latency))
        chunks = []
        for node in (1, 2, 3):
            path = run / f"files-n{node}.txt"
            if not path.exists():
                continue
            wal = []
            for line in path.read_text().splitlines():
                born, _, _, name = line.split(maxsplit=3)
                if name.endswith(".wal"):
                    wal.append(float(born))
            for born in sorted(wal)[1:]:
                # Wall time to the client's monotonic clock, then to the time since the start.
                mono = born * 1e9 - wall_ns + mono_ns
                chunks.append(f"n{node} {(mono - origin) / 1e9:.2f}")
        listed = "; ".join(f"{a:.2f}, {n}, {m:.0f}" for a, _, n, m in groups) or "none"
        w(f"| {run.name} | {p99:,.0f} | {len(slow)} | {listed} | {', '.join(chunks) or 'none'} |")
    w("")


def main():
    parser = argparse.ArgumentParser(description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter)
    parser.add_argument("run_dir", type=Path)
    parser.add_argument("tail_dir", type=Path, nargs="?")
    parser.add_argument("--rounds", type=int, default=3)
    parser.add_argument("--json", type=Path)
    args = parser.parse_args()
    rounds = range(1, args.rounds + 1)
    data = {}
    for delay, rates in RATES.items():
        for rate in rates:
            for wait in WAITS:
                for rnd in rounds:
                    try:
                        data[(delay, rate, wait, rnd)] = run_tables(args.run_dir, delay, rate, wait, rnd)
                    except (FileNotFoundError, KeyError) as error:
                        print(f"<!-- missing d{delay} q{rate} w{wait} r{rnd}: {error!r} -->", file=sys.stderr)

    fmt, median, rng = base.fmt, base.median, base.rng

    def rows():
        for delay, rates in RATES.items():
            for rate in rates:
                for wait in WAITS:
                    rs = [data[(delay, rate, wait, r)] for r in rounds if (delay, rate, wait, r) in data]
                    if rs:
                        yield delay, rate, wait, rs

    def ratio(values):
        lo, hi = f"{min(values):.2f}", f"{max(values):.2f}"
        return lo if lo == hi else f"{lo}–{hi}"

    out = []
    w = out.append
    w("# Tables: flush waits of 0 to 1,000 µs at three rates per delay, 16 clients, 64 in flight\n")
    w("Generated by `results/analyze_wait.py` from run-cap.sh's output. µs. Each delay ran at three")
    w("paced rates; the highest is the #2648 grid's, as in tables-wait.md. The gap is the time between")
    w("a follower's appends when each request carries one write, 10⁶ / rate µs.\n")

    w("## Overview\n")
    w("Ranges over the rounds. Untraced latency is the driver's, from each write's scheduled arrival;")
    w("traced latency is the sum of a write's hops. CPU is user plus system time of the three nodes")
    w("and the driver per write.\n")
    w("| delay | writes/s | gap | flush wait | completed writes/s | untraced p50 | untraced p99 | traced p50 "
      "| traced p99 | CPU per write | splits |")
    w("| --: | --: | --: | --: | --: | --: | --: | --: | --: | --: | --: |")
    for delay, rate, wait, rs in rows():
        w(f"| {delay} µs | {rate:,} | {gap_us(rate):.0f} | {wait} µs | {rng([r['untraced']['rate'] for r in rs])} "
          f"| {rng([r['untraced']['p50'] for r in rs])} | {rng([r['untraced']['p99'] for r in rs])} "
          f"| {rng([r['total'][0] for r in rs])} | {rng([r['total'][1] for r in rs])} "
          f"| {rng([r['untraced']['cpu_per_write'] for r in rs])} "
          f"| {sum(r['writes'] for r in rs):,} of {sum(r['writes'] + r['missing'] for r in rs):,} |")
    w("")

    w("## Against no wait\n")
    w("Per rate, each wait's medians over the rounds against the no-wait row's: the traced p50, the")
    w("CPU per write, both as a change, and the follower syncs per write, median of both followers.\n")
    w("| delay | writes/s | flush wait | traced p50 | change | CPU per write | change | syncs per write |")
    w("| --: | --: | --: | --: | --: | --: | --: | --: |")
    for delay, rate, wait, rs in rows():
        zero = [data[(delay, rate, "0", r)] for r in rounds if (delay, rate, "0", r) in data]
        if not zero:
            continue
        p50 = median([r["total"][0] for r in rs])
        cpu = median([r["untraced"]["cpu_per_write"] for r in rs])
        p50_0 = median([r["total"][0] for r in zero])
        cpu_0 = median([r["untraced"]["cpu_per_write"] for r in zero])
        syncs = median([x for r in rs for x in r["syncs_per_write"]])
        w(f"| {delay} µs | {rate:,} | {wait} µs | {fmt(p50)} | {p50 / p50_0 - 1:+.0%} | {fmt(cpu)} "
          f"| {cpu / cpu_0 - 1:+.0%} | {syncs:.2f} |")
    w("")

    w("## Phases\n")
    w("p50 / p99 of each traced write's phases, median of the rounds.\n")
    w("| delay | writes/s | flush wait | write | replication start | RPC to follower | follower flush "
      "| reply to leader | Openraft |")
    w("| --: | --: | --: | --: | --: | --: | --: | --: | --: |")
    for delay, rate, wait, rs in rows():

        def cell(get):
            return f"{fmt(median([get(r)[0] for r in rs]))} / {fmt(median([get(r)[1] for r in rs]))}"

        w(f"| {delay} µs | {rate:,} | {wait} µs | {cell(lambda r: r['total'])} "
          f"| {cell(lambda r: r['phases']['replication start'])} | {cell(lambda r: r['phases']['RPC to follower'])} "
          f"| {cell(lambda r: r['phases']['follower flush'])} | {cell(lambda r: r['phases']['reply to leader'])} "
          f"| {cell(lambda r: r['openraft'])} |")
    w("")

    w("## Follower appends and syncs\n")
    w("Per follower over each traced run, warmup included, and its CPU per write untraced; ranges over")
    w("the rounds and both followers.\n")
    w("| delay | writes/s | flush wait | entries per append | appends per sync | syncs per write "
      "| follower CPU per write |")
    w("| --: | --: | --: | --: | --: | --: | --: |")
    for delay, rate, wait, rs in rows():

        def every(key):
            return [x for r in rs for x in r[key]]

        w(f"| {delay} µs | {rate:,} | {wait} µs | {ratio(every('entries_per_append'))} "
          f"| {ratio(every('appends_per_sync'))} | {ratio(every('syncs_per_write'))} "
          f"| {rng([x for r in rs for x in r['untraced']['follower_cpu_per_write']])} |")
    w("")

    if args.tail_dir:
        tail(args.tail_dir, w)

    print("\n".join(out).rstrip("\n"))
    if args.json:
        args.json.write_text(json.dumps({"-".join(map(str, k)): v for k, v in data.items()}, indent=1) + "\n")


if __name__ == "__main__":
    main()
