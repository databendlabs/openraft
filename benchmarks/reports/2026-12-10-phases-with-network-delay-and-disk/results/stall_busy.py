"""Print, per 10 ms sample around a slow flush batch, the CPU each thread of one node used since the
previous sample and its state, for threads that used over 1 ms or are the flush worker (#2732).

    stall_busy.py RUN NODE_ID END_WALL_NS SYNC_US [BEFORE_MS] [AFTER_MS]
"""
import json
import subprocess
import sys

run, node, end_wall, sync_us = sys.argv[1], sys.argv[2], int(sys.argv[3]), int(sys.argv[4])
before = float(sys.argv[5]) if len(sys.argv) > 5 else 25
after = float(sys.argv[6]) if len(sys.argv) > 6 else 15
wall0, mono0 = map(int, open(run + "-clock.txt").read().split())
start = end_wall - sync_us * 1000 - wall0 + mono0
pid = next(int(line.split()[0]) for line in open(run + "-pids.txt") if line.split()[-1] == node)
prev = {}
samples = subprocess.run(["zstdcat", run + "-samples.jsonl.zst"], capture_output=True, text=True).stdout
for line in samples.splitlines():
    s = json.loads(line)
    rel = (s["t"] - start) / 1e6
    cur = {t["tid"]: t for t in s["threads"] if t["pid"] == pid}
    if -before <= rel <= sync_us / 1000 + after:
        busy = []
        for tid, t in cur.items():
            used = (t["cpu_ns"] - prev[tid]["cpu_ns"]) / 1e6 if tid in prev else 0
            if used > 1 or t["comm"].startswith("chunked"):
                busy.append(f"{t['comm']}:{tid} {t['state']} {used:.1f} {t['wchan'][:24]}")
        print(f"{rel:7.1f}  " + " | ".join(sorted(busy)))
    prev = cur
