"""Summarize run-profiled.sh's runs (#2730, #2731): per run, the writes completed per second, the
p50, and for the leader and bench-durable-load their cores over the sampled 10 s, split by thread
name, with each thread group's run-queue wait and its context switches per second.

    analyze_profiled.py DIR [--who leader|load] [--top N]
"""
import argparse
import json
import re
from pathlib import Path


def threads(path):
    groups, stamp = {}, None
    for line in open(path):
        x = line.rstrip("\n").split("\t")
        if len(x) < 5 or not x[2]:
            continue
        comm = re.sub(r"[-_ ]?\d+$", "", x[0])
        run_ns, wait_ns, _ = map(int, x[2].split())
        switches = sum(int(v) for v in x[3].split())
        g = groups.setdefault(comm, [0, 0, 0, 0])
        g[0] += run_ns
        g[1] += wait_ns
        g[2] += switches
        g[3] += 1
        stamp = float(x[4])
    return groups, stamp


def summary(run, who, top):
    a, t0 = threads(f"{run}-{who}-0.txt")
    b, t1 = threads(f"{run}-{who}-1.txt")
    span = t1 - t0
    rows = []
    for comm, g in b.items():
        o = a.get(comm, [0, 0, 0, 0])
        rows.append(((g[0] - o[0]) / 1e9 / span, (g[1] - o[1]) / 1e9 / span, (g[2] - o[2]) / span, comm, g[3]))
    rows.sort(reverse=True)
    total = sum(r[0] for r in rows)
    parts = ", ".join(f"{comm}×{n} {cores:.2f} rq {rq:.2f} sw {sw / 1000:.0f}k/s"
                      for cores, rq, sw, comm, n in rows[:top])
    return total, parts


def main():
    parser = argparse.ArgumentParser()
    parser.add_argument("dir", type=Path)
    parser.add_argument("--who", default="leader")
    parser.add_argument("--top", type=int, default=4)
    args = parser.parse_args()
    runs = sorted((p for p in args.dir.iterdir() if p.is_dir() and (p / "report.json").exists()),
                  key=lambda p: (re.sub(r"-o\d+", "", p.name), int(re.search(r"-o(\d+)", p.name).group(1))))
    for p in runs:
        run = str(p)
        if not Path(f"{run}-{args.who}-1.txt").exists():
            continue
        report = json.loads((p / "report.json").read_text())
        w = report["workload"]["write"]
        total, parts = summary(run, args.who, args.top)
        print(f"{p.name}: {w['operations_per_second']:.0f} w/s, p50 {w['latency']['p50_ns'] // 1000} µs; "
              f"{args.who} {total:.2f} cores: {parts}")


if __name__ == "__main__":
    main()
