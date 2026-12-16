"""Sample every node's threads and the nodes' disks every INTERVAL seconds for SECONDS, as JSON lines
(#2732): the monotonic time; per disk, /proc/diskstats' writes, sectors written, in-flight I/O and
ms spent writing; per thread, its node, name, state, CPU ns from schedstat, wchan, and for a thread
not running, its kernel stack's top frames. Run as root, to read the stacks.

    sample_stall.py OUT SECONDS INTERVAL DISK... -- PID...
"""
import json
import sys
import time

out, seconds, interval = sys.argv[1], float(sys.argv[2]), float(sys.argv[3])
split = sys.argv.index("--")
disks = sys.argv[4:split]
pids = [int(p) for p in sys.argv[split + 1:]]


def read(path):
    try:
        with open(path) as f:
            return f.read()
    except OSError:
        return ""


def disk_stats():
    stats = {}
    for line in read("/proc/diskstats").splitlines():
        x = line.split()
        if x[2] in disks:
            stats[x[2]] = {"writes": int(x[7]), "sectors": int(x[9]), "write_ms": int(x[10]),
                           "in_flight": int(x[11])}
    return stats


def threads(pid):
    import os
    rows = []
    try:
        tids = os.listdir(f"/proc/{pid}/task")
    except OSError:
        return rows
    for tid in tids:
        base = f"/proc/{pid}/task/{tid}"
        stat = read(base + "/stat")
        if not stat:
            continue
        state = stat[stat.rindex(")") + 2]
        row = {"pid": pid, "tid": int(tid), "comm": read(base + "/comm").strip(), "state": state,
               "cpu_ns": int((read(base + "/schedstat").split() or ["0"])[0]), "wchan": read(base + "/wchan")}
        if state != "R":
            row["stack"] = [line.split(" ", 1)[-1].split("+")[0] for line in read(base + "/stack").splitlines()[:6]]
        rows.append(row)
    return rows


end = time.monotonic() + seconds
with open(out, "w") as f:
    while time.monotonic() < end:
        t = time.monotonic_ns()
        sample = {"t": t, "disks": disk_stats(), "threads": [r for pid in pids for r in threads(pid)]}
        f.write(json.dumps(sample) + "\n")
        time.sleep(max(0.0, interval - (time.monotonic_ns() - t) / 1e9))
