"""Tables of the chunk-close stall for #2732, from run-stall.sh's runs.

    analyze_stall.py RUN_DIR... > part of tables-stall.md

For each run: its refused writes and p99 from report.json, and for each node from its `ORB `
lines, written by a node built with instrument_stall.py: the records and bytes of the chunk that
closed, the time `try_close_full_chunk()` took, the longest `append_and_apply()`, the longest
hold of log-wal's write lock in `append()`, and the largest eviction of the payload cache with its
time. A run of an uninstrumented node shows only the first two columns.
"""
import json
import re
import sys
from pathlib import Path


def fields(line):
    return dict(re.findall(r"(\w+)=(\d+)", line))


def node_summary(path):
    closes, apply_us, held_us, evict = [], 0, 0, (0, 0)
    for line in path.read_text().splitlines():
        f = fields(line)
        if line.startswith("ORB close_chunk"):
            closes.append((int(f["records"]), int(f["bytes"]), int(f["done"])))
        elif line.startswith("ORB append_and_apply"):
            apply_us = max(apply_us, int(f["us"]))
        elif line.startswith("ORB log_wal_append"):
            held_us = max(held_us, int(f["held_us"]))
        elif line.startswith("ORB try_evict"):
            evict = max(evict, (int(f["evicted"]), int(f["us"])))
    return closes, apply_us, held_us, evict


print("| run | refused | p99 µs | node | chunk closes, records / MB | close µs | longest `append_and_apply()` ms "
      "| longest lock hold ms | largest eviction, entries in ms |")
print("| :-- | --: | --: | --: | :-- | --: | --: | --: | :-- |")
for arg in sys.argv[1:]:
    run = Path(arg.rstrip("/"))
    w = json.loads((run / "report.json").read_text())["workload"]["write"]
    o = w["outcomes"]
    refused = f"{o.get('rejected', 0):,} ({o.get('rejected', 0) / o['offered']:.1%})"
    p99 = f"{w['latency']['p99_ns'] // 1000:,}"
    nodes = [(n, run / f"orb-n{n}.txt") for n in (1, 2, 3)]
    if not any(p.exists() and p.stat().st_size for _, p in nodes):
        print(f"| {run.name} | {refused} | {p99} | | | | | | |")
        continue
    for n, path in nodes:
        closes, apply_us, held_us, evict = node_summary(path)
        chunks = ", ".join(f"{r:,} / {b / 1e6:.0f}" for r, b, _ in closes) or "none"
        close_us = ", ".join(str(d) for _, _, d in closes) or "–"
        ev = f"{evict[0]:,} in {evict[1] / 1000:.0f}" if evict[0] else "–"
        head = f"| {run.name} | {refused} | {p99} " if n == 1 else "| | | "
        print(f"{head}| {n} | {chunks} | {close_us} | {apply_us / 1000:.1f} | {held_us / 1000:.1f} | {ev} |")
