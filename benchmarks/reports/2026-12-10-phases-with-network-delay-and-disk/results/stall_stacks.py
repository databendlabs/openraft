"""Print what one node's threads and the disks did around a slow flush batch (#2732).

    stall_stacks.py RUN NODE_ID END_WALL_NS SYNC_US [BEFORE_MS] [AFTER_MS]

RUN is run-stall.sh's <out-dir>/<name>; END_WALL_NS and SYNC_US come from the slow `ORB batch`
line. Times are ms from the start of that batch's sync. For each 10 ms sample it prints each
disk's write count, sectors written and I/O in flight, then every thread of the node in state D,
or in state S with a kernel stack in the file system, with its wchan and stack.
"""
import json
import subprocess
import sys

run, node, end_wall, sync_us = sys.argv[1], sys.argv[2], int(sys.argv[3]), int(sys.argv[4])
before = float(sys.argv[5]) if len(sys.argv) > 5 else 20
after = float(sys.argv[6]) if len(sys.argv) > 6 else 10
wall0, mono0 = map(int, open(run + "-clock.txt").read().split())
start = end_wall - sync_us * 1000 - wall0 + mono0
pid = next(int(line.split()[0]) for line in open(run + "-pids.txt") if line.split()[-1] == node)
samples = subprocess.run(["zstdcat", run + "-samples.jsonl.zst"], capture_output=True, text=True).stdout
FS = ("jbd2", "ext4", "fsync", "sync", "blk", "wait_on", "folio", "filemap", "io_schedule")
last = None
for line in samples.splitlines():
    s = json.loads(line)
    rel = (s["t"] - start) / 1e6
    if not -before <= rel <= sync_us / 1000 + after:
        continue
    disks = []
    for name, d in sorted(s["disks"].items()):
        delta = "" if last is None else f" +{d['writes'] - last[name]['writes']}w +{(d['sectors'] - last[name]['sectors']) // 2}KiB"
        disks.append(f"{name} inflight {d['in_flight']}{delta}")
    last = s["disks"]
    print(f"{rel:7.1f} ms  " + "; ".join(disks))
    for t in s["threads"]:
        if t["pid"] != pid:
            continue
        stack = t.get("stack", [])
        if t["state"] == "D" or any(any(k in f for k in FS) for f in stack):
            print(f"        {t['state']} {t['comm']:<16} {t['wchan']:<28} {' < '.join(stack[:5])}")
