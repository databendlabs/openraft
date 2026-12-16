"""The slowest stretch of a run-stall.sh run (#2732): from history.jsonl, each write's latency from
its scheduled arrival, the slowest write and the 100 ms window with the highest p99, with the
time of each `close_chunk` in the nodes' `ORB ` lines, all on the client's monotonic clock as
seconds since the run's origin.

    stall_timeline.py RUN_DIR...
"""
import json
import sys
from pathlib import Path


def closes(run):
    clock = Path(str(run) + "-clock.txt")
    if not clock.exists():
        return []
    wall0, mono0 = map(int, clock.read_text().split())
    out = []
    for n in (1, 2, 3):
        f = run / f"orb-n{n}.txt"
        if not f.exists():
            continue
        for line in f.read_text().splitlines():
            if line.startswith("ORB close_chunk"):
                wall = int(line.split("wall_ns=")[1].split()[0])
                out.append((n, wall - wall0 + mono0))
    return out


for arg in sys.argv[1:]:
    run = Path(arg.rstrip("/"))
    report = json.loads((run / "report.json").read_text())
    origin = report["window"]["client_origin_monotonic_ns"]
    lat = []
    for line in open(run / "history.jsonl"):
        e = json.loads(line)
        if e.get("kind") != "write" or e.get("outcome") != "completed" or "scheduled_ns" not in e:
            continue
        lat.append((e["scheduled_ns"], e["completed_ns"] - e["scheduled_ns"]))
    if not lat:
        keys = json.loads(open(run / "history.jsonl").readline())
        print(f"{run.name}: no write events; first event keys {sorted(keys)}")
        continue
    lat.sort()
    worst = max(lat, key=lambda x: x[1])
    windows = {}
    for t, d in lat:
        windows.setdefault(t // 100_000_000, []).append(d)
    p99 = {k: sorted(v)[int(0.99 * (len(v) - 1))] for k, v in windows.items() if len(v) > 100}
    k = max(p99, key=p99.get)
    o = report["workload"]["write"]["outcomes"]
    # The history's times are since the client's origin; the closes are on the host's monotonic clock.
    c = ", ".join(f"n{n} {(t - origin) / 1e9:.2f} s" for n, t in closes(run))
    print(f"{run.name}: slowest write {worst[1] / 1e6:.1f} ms at {worst[0] / 1e9:.2f} s; worst 100 ms p99 "
          f"{p99[k] / 1e6:.1f} ms at {k / 10:.1f} s; rejected {o.get('rejected', 0)}; chunk closes: {c or 'none'}")
