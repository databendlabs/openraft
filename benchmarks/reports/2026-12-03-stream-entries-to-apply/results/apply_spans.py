"""Per `apply()` call of the apply-pipeline runs in a compare.py artifact directory: how long after
the first log read of its range the call starts, how long it runs, and how many reads it took.

Usage: python3 apply_spans.py ~/.cache/openraft-bench/runs/<run-id>
"""

import json
import statistics
import sys


def spans(stdout):
    """(reads, first read to apply start, apply duration, first read to apply end, entries) per call."""
    report = json.loads(open(stdout).read().strip().splitlines()[-1])
    traces = report["apply_pipeline"]["0"]["traces"]
    reads = [t for t in traces if t["kind"] == "read" and t["status"] == "completed"]
    out = []
    for apply in (t for t in traces if t["kind"] == "apply" and t["status"] == "completed"):
        lo, hi = apply["range"]["start"], apply["range"]["end"]
        own = [t for t in reads if lo <= t["range"]["start"] and t["range"]["end"] <= hi]
        if not own:
            continue
        first = min(t["start_ns"] for t in own)
        out.append((len(own), apply["start_ns"] - first, apply["end_ns"] - apply["start_ns"],
                    apply["end_ns"] - first, hi - lo))
    return out


def main(root):
    by_mode = {}
    for run in json.load(open(f"{root}/manifest.json"))["runs"]:
        by_mode.setdefault(run["mode"], []).extend(spans(run["artifact_directory"] + "/stdout"))
    for mode, calls in by_mode.items():
        med = lambda i: statistics.median(c[i] for c in calls)
        print(f"{mode}: {len(calls)} calls, {med(4):.0f} entries and {med(0):.0f} reads per call; "
              f"first read to apply start {med(1) / 1e6:.3f} ms, apply {med(2) / 1e6:.3f} ms, "
              f"first read to apply end {med(3) / 1e6:.3f} ms")


if __name__ == "__main__":
    main(sys.argv[1])
