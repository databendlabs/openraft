#!/usr/bin/env python3
"""Compare the runs of run-trace-cost-rust.sh and run-trace-cost-history.sh within each round.

    python3 analyze_trace_cost.py OUT_DIR... > tables-trace-cost.md

A run is named GENERATOR-cCLIENTS-rROUND-VARIANT: h128 untraced with the default history
sampling, h1 untraced with every write's history, t128 and t1 traced with each. Each traced or h1
run is compared with the h128 run of its round; the table gives the median of the rounds and their
range.

The driver's CPU is left out for the Rust load generator: when it has no backlog, its process can
exit before the window's end sample, which then misses its CPU.
"""
import json
import re
import statistics
import sys
from pathlib import Path

NAME = re.compile(r"(?P<group>\w+-c\d+)-r(?P<round>\d+)-(?P<variant>h128|h1|t128|t1)$")


def measures(report, rust):
    write = report["workload"]["write"]
    cpu = report["workload"]["cpu"]
    writes = cpu["writes"]
    values = {
        "writes/s": write["operations_per_second"],
        "service mean µs": write["service"]["mean_ns"] / 1e3,
        "service p50 µs": write["service"]["p50_ns"] / 1e3,
        "service p99 µs": write["service"]["p99_ns"] / 1e3,
        "nodes CPU µs/write": sum(node["total_s"] for node in cpu["nodes"].values()) * 1e6 / writes,
        "driver CPU µs/write": cpu["client"]["total_s"] * 1e6 / writes,
    }
    if rust:
        del values["driver CPU µs/write"]
    return values


def main():
    runs = {}
    for out in map(Path, sys.argv[1:]):
        for path in sorted(out.glob("*/report.json")):
            match = NAME.match(path.parent.name)
            report = json.loads(path.read_text())
            if match and report.get("success"):
                rust = match["group"].startswith("rust-")
                runs[(match["group"], int(match["round"]), match["variant"])] = measures(report, rust)
    groups = sorted({group for group, _, _ in runs})

    print("Medians of the rounds; each ratio compares a run with the h128 run of its round.\n")
    for index, group in enumerate(groups):
        keys = list(next(v for (g, _, _), v in runs.items() if g == group))
        if index:
            print()
        print(f"## {group}\n")
        print("| variant | rounds | " + " | ".join(keys) + " |")
        print("| :-- | --: |" + " --: |" * len(keys))
        rounds = sorted({r for g, r, v in runs if g == group and v == "h128"})
        base = [runs[(group, r, "h128")] for r in rounds]
        print("| h128 | " + str(len(base)) + " | "
              + " | ".join(f"{statistics.median(b[k] for b in base):,.0f}" for k in keys) + " |")
        for variant in ("h1", "t128", "t1"):
            pairs = [(runs[(group, r, variant)], runs[(group, r, "h128")]) for r in rounds if (group, r, variant) in runs]
            if not pairs:
                continue
            cells = []
            for k in keys:
                ratios = [(run[k] / h[k] - 1) * 100 for run, h in pairs]
                cells.append(f"{statistics.median(ratios):+.0f}% ({min(ratios):+.0f} to {max(ratios):+.0f})")
            print(f"| {variant} | {len(pairs)} | " + " | ".join(cells) + " |")


main()
