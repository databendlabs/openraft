#!/usr/bin/env python3
"""Tabulate run-releases.py's runs: per row and build, the median over the rounds and its range.

    analyze-releases.py DIR [--baseline v0.10.0] > tables.md

Throughput is the writes completed inside the measured window per second. Latency is from each
write's scheduled arrival to its response, so in a saturated row it includes the wait in the
load generator's queue; service time is from the first send to the response. CPU per write is the
three nodes' user plus system time over the window, per write completed in it. Percentiles come
from the load generator's histogram, 16 sub-buckets per power of two, so each is the upper edge
of its bucket, up to 6% above the true value.
"""
import argparse
import json
import math
import statistics
from collections import defaultdict
from pathlib import Path

BUCKETS = 1025


def percentile(buckets, count, percent):
    rank = math.ceil(count * percent / 100)
    seen = 0
    for index, n in enumerate(buckets):
        seen += n
        if n and seen >= rank:
            exponent = max(0, (index - 16) // 16)
            mantissa = index - exponent * 16
            return ((mantissa + 1) << exponent) - 1
    return None


def measures(run):
    stats = run["stats"]
    completed = stats["outcomes"].get("completed_in_window", 0)
    cpu = sum(run["cpu"]["end"][node] - run["cpu"]["start"][node] for node in run["cpu"]["start"])
    latency, service = stats["latency"], stats["service"]
    return {
        "writes/s": completed / run["window_s"],
        "p50 µs": percentile(latency["buckets"], latency["count"], 50) / 1e3,
        "p99 µs": percentile(latency["buckets"], latency["count"], 99) / 1e3,
        "service p50 µs": percentile(service["buckets"], service["count"], 50) / 1e3,
        "service p99 µs": percentile(service["buckets"], service["count"], 99) / 1e3,
        "CPU µs/write": cpu * 1e6 / completed if completed else float("nan"),
    }


def cell(values, digits=0):
    middle = statistics.median(values)
    low, high = min(values), max(values)
    return f"{middle:,.{digits}f} ({low:,.{digits}f}–{high:,.{digits}f})"


def main():
    parser = argparse.ArgumentParser()
    parser.add_argument("dirs", type=Path, nargs="+")
    parser.add_argument("--baseline", default="v0.10.0")
    args = parser.parse_args()
    runs = defaultdict(lambda: defaultdict(list))
    rows, builds, failures = {}, [], []
    for directory in args.dirs:
        for path in sorted((directory / "runs").glob("*.json")):
            run = json.loads(path.read_text())
            problems = []
            if not run["nodes_alive"]:
                problems.append("a node exited")
            if run["stats"]["oracle_error_count"]:
                problems.append(f"{run['stats']['oracle_error_count']} oracle errors")
            if run["generator_late"]:
                problems.append("generator late")
            if problems:
                failures.append(f"{path.name}: {', '.join(problems)}")
                continue
            runs[run["row"]][run["build"]].append(measures(run))
            rows[run["row"]] = (run["clients"], run["rate"], run["disk"])
            if run["build"] not in builds:
                builds.append(run["build"])
    order = sorted(builds, key=lambda b: (b != "v0.10.0", b != "v0.10.2", b))

    print("Median of the rounds, with their range in parentheses; latency from each write's scheduled")
    print("arrival, service time from its first send. Change is the median against", args.baseline + ".\n")
    for index, (row, (clients, rate, disk)) in enumerate(rows.items()):
        if index:
            print()
        print(f"## {row}: {clients} clients offering {rate:,} writes/s, data on {'the RAM disk' if disk == 'ram' else 'the SSD'}\n")
        keys = list(next(iter(runs[row].values()))[0])
        print("| build | rounds | " + " | ".join(keys) + " |")
        print("| :-- | --: |" + " --: |" * len(keys))
        base = {k: statistics.median(m[k] for m in runs[row][args.baseline]) for k in keys} if args.baseline in runs[row] else None
        for build in order:
            items = runs[row].get(build)
            if not items:
                continue
            cells = []
            for k in keys:
                values = [m[k] for m in items]
                text = cell(values, 1 if "CPU" in k and statistics.median(values) < 100 else 0)
                if base and build != args.baseline and base[k]:
                    text += f" {statistics.median(values) / base[k] - 1:+.0%}"
                cells.append(text)
            print(f"| {build} | {len(items)} | " + " | ".join(cells) + " |")
    if failures:
        print("\n## Runs left out\n")
        for failure in failures:
            print(f"- {failure}")


main()
