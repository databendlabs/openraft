"""Where a run past saturation loses writes (#2730): per run, the share the full queue refused, and
from history.jsonl, which keeps every 8th write, the 100 ms windows in which the slowest write
waited over 10 ms from its scheduled arrival: their count, their start times in seconds since the
origin, and each one's slowest write.

    plateau.py RUN_DIR...
"""
import json
import sys
from pathlib import Path

for arg in sys.argv[1:]:
    run = Path(arg)
    report = json.loads((run / "report.json").read_text())
    w = report["workload"]["write"]
    o = w["outcomes"]
    windows = {}
    for line in open(run / "history.jsonl"):
        e = json.loads(line)
        if e["outcome"] != "completed":
            continue
        k = e["scheduled_ns"] // 100_000_000
        windows[k] = max(windows.get(k, 0), e["completed_ns"] - e["scheduled_ns"])
    slow = sorted(k for k, v in windows.items() if v > 10_000_000)
    spans = []
    for k in slow:
        if spans and k == spans[-1][1] + 1:
            spans[-1][1] = k
            spans[-1][2] = max(spans[-1][2], windows[k])
        else:
            spans.append([k, k, windows[k]])
    text = ", ".join(f"{a / 10:.1f}-{(b + 1) / 10:.1f} s max {m / 1e6:.0f} ms" for a, b, m in spans)
    refused = o.get("rejected", 0)
    print(f"{run.name}: {w['operations_per_second']:.0f} w/s, p99 {w['latency']['p99_ns'] // 1000} µs, "
          f"refused {refused / o['offered']:.1%}; {len(slow)} slow windows: {text or 'none'}")
