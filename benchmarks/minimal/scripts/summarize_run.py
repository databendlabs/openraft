#!/usr/bin/env python3
"""Print Markdown tables of a benchmarks/minimal run: per row, each mode's medians and its paired
change against the reference mode, which comes first, with the peak RSS of the runs.

Usage: python3 summarize_run.py ~/.cache/openraft-bench/runs/<run-id> [METRIC ...]
"""

import json
import re
import statistics
import sys
from collections import defaultdict

DEFAULT_METRICS = ["writes/s", "write p50 ns", "write p99 ns"]


def pct(value):
    return f"{value:+.1f}%".replace("-", "−")


def change(c):
    if not c:
        return ""
    lo, hi = c["ci95_percent"]
    return f"{pct(c['median_percent'])} [{pct(lo)}, {pct(hi)}]"


def number(metric, value):
    if value is None:
        return "–"
    if metric.endswith(" ns"):
        return f"{value / 1000:,.0f}"
    if isinstance(value, float) and value < 100:
        return f"{value:,.2f}"
    return f"{value:,.0f}"


def peak_rss(root):
    rss = defaultdict(list)
    for run in json.load(open(f"{root}/manifest.json"))["runs"]:
        if run["group"] != "performance":
            continue
        stderr = open(run["artifact_directory"] + "/stderr").read()
        found = re.search(r"(\d+)\s+maximum resident set size", stderr)
        if found:
            rss[(run["scenario"], run["mode"])].append(int(found[1]) / 2**20)
    return {key: statistics.median(values) for key, values in rss.items()}


def main(root, metrics):
    summary = json.load(open(f"{root}/summary.json"))
    rss = peak_rss(root)
    print(f"{summary['rounds']} rounds; latencies in µs; paired change against the first mode, 95% CI.\n")
    for metric in metrics + ["peak RSS MB"]:
        rows = [r for r in summary["rows"] if r.get("group", "performance") == "performance"]
        reference = next(iter(rows[0]["modes"].values()))["paired_to"]
        modes = [reference] + [m for m in rows[0]["modes"] if m != reference]
        print(f"### {metric.replace(' ns', ' µs')}\n")
        header = ["row"] + [f"{m}" for m in modes] + [f"{m} change" for m in modes[1:]]
        print("| " + " | ".join(header) + " |")
        print("| :-- | " + " | ".join(["--:"] * (len(header) - 1)) + " |")
        for r in rows:
            if metric == "peak RSS MB":
                cells = [f"{rss.get((r['scenario'], m), 0):,.1f}" for m in modes] + [""] * (len(modes) - 1)
            else:
                cells = [number(metric, r["modes"][m]["metrics"].get(metric, {}).get("median")) for m in modes]
                cells += [change(r["modes"][m].get("changes", {}).get(metric)) for m in modes[1:]]
            print("| " + " | ".join([r["scenario"]] + cells) + " |")
        print()


if __name__ == "__main__":
    main(sys.argv[1], sys.argv[2:] or DEFAULT_METRICS)
