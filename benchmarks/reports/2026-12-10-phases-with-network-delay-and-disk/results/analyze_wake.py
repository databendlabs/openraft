#!/usr/bin/env python3
"""Tables for the wake-clock probes of #2728, from run-wake.sh, run-wake-extra.sh and
run-idle-trace.sh output.

Usage: analyze_wake.py DIR > tables-wake.md

DIR holds `wake/` from run-wake.sh; `ttf/`, `hold/`, `neighbor/` and `power/` from
run-wake-extra.sh; `itrace/` from run-idle-trace.sh; and `lone/`, the turbostat files of
run-lone.sh's `base` and `c1-one` runs. A slice's speed is its calibration time over its time:
1.00 at 3.5 GHz, 0.23 at 800 MHz.
"""

import bisect
import collections
import statistics
import sys
from pathlib import Path

VARIANTS = ("base", "no-c6", "c1", "c1-one", "c1-other", "epb0", "spin")
GAPS = (100, 300, 1000, 2000, 5000, 10000)
EXIT = 4294967295


def probe(path):
    lines = path.read_text().splitlines()
    head = dict(kv.split("=", 1) for kv in lines[0].split() if "=" in kv)
    slices = [tuple(map(float, l.split("\t")[1:])) for l in lines[1:]]
    return head, slices


def fmt(x):
    return f"{x:.2f}"


def wake_table(root, w):
    w("## The clock after a wake\n")
    w("run-wake.sh: wake_probe on CPU 20, the host otherwise idle; each cell is slice 0's p50 speed,")
    w("the first 5 µs after the wake, and in brackets the mean of the 40 slices' p50s, the first")
    w("200 µs; two rounds, as `round 1 / round 2`.\n")
    w("| variant | " + " | ".join(f"{g:,} µs gap" for g in GAPS) + " |")
    w("| :-- |" + " --: |" * len(GAPS))
    for v in VARIANTS:
        cells = []
        for g in GAPS:
            parts = []
            for r in (1, 2):
                p = root / "wake" / f"{v}-g{g}-r{r}.txt"
                if not p.exists():
                    continue
                _, s = probe(p)
                parts.append(f"{fmt(s[0][1])} ({fmt(statistics.mean(x[1] for x in s))})")
            cells.append(" / ".join(parts))
        w(f"| `{v}` | " + " | ".join(cells) + " |")
    w("")
    w("How late `clock_nanosleep` returned, p50 µs, round 1; the timer slack is 50 µs.\n")
    w("| variant | " + " | ".join(f"{g:,} µs" for g in GAPS) + " |")
    w("| :-- |" + " --: |" * len(GAPS))
    for v in VARIANTS:
        cells = []
        for g in GAPS:
            p = root / "wake" / f"{v}-g{g}-r1.txt"
            cells.append(probe(p)[0]["late_p50_us"] if p.exists() else "")
        w(f"| `{v}` | " + " | ".join(cells) + " |")
    w("")


def ttf_table(root, w):
    w("## Time to the full clock\n")
    w("wake_probe on CPU 20 with `--log`, 2 µs slices, the host idle: per wake, the time from the")
    w("wake to its first slice at 0.6 speed or more. Share of the wakes per range.\n")
    edges = ((0, 10), (10, 30), (30, 50), (50, 100), (100, 500), (500, 1000), (1000, 2000))
    w("| gap | wakes | " + " | ".join(f"{a}–{b} µs" for a, b in edges) + " | never |")
    w("| --: | --: |" + " --: |" * (len(edges) + 1))
    for g in (300, 1000, 5000):
        p = root / "ttf" / f"g{g}.tsv"
        if not p.exists():
            continue
        t = [int(l.split()[2]) for l in p.read_text().splitlines()]
        n = len(t)
        cells = [f"{sum(1 for x in t if a * 1000 <= x < b * 1000) / n:.0%}" for a, b in edges]
        w(f"| {g:,} µs | {n:,} | " + " | ".join(cells) + f" | {sum(1 for x in t if x < 0) / n:.0%} |")
    w("")


def hold_table(root, w):
    w("## Another core's activity\n")
    w("wake_probe on CPU 20, 5 ms gap, with `--neighbor`: a thread on CPU 25, another core of the")
    w("socket, spins before each wake and stops a given time before it; or on CPU 84, the probe's")
    w("sibling thread. Slice 0's speed, p10 / p50 / p90 over 400 wakes.\n")
    w("| neighbour | spins | stops before the wake | slice 0 |")
    w("| :-- | --: | --: | --: |")
    for stop in (0, 25, 50, 100, 200, 400, 800, 1600):
        p = root / "hold" / f"stop{stop}.txt"
        if p.exists():
            s = probe(p)[1][0]
            w(f"| CPU 25 | 2,000 µs | {stop:,} µs | {' / '.join(map(fmt, s))} |")
    for cpu in (25, 84):
        for stop in (0, 50, 100, 150, 200, 250, 300, 500, 1000):
            p = root / "neighbor" / f"cpu{cpu}-stop{stop}.txt"
            if p.exists():
                s = probe(p)[1][0]
                w(f"| CPU {cpu} | 300 µs | {stop:,} µs | {' / '.join(map(fmt, s))} |")
    w("")


def turbostat_rows(path):
    """turbostat's per-package rows and its summary row, as dicts."""
    header, rows = None, []
    for line in path.read_text().splitlines():
        x = line.split()
        if not x:
            continue
        if x[0] == "Package":
            header = x
            continue
        if header is not None and len(x) == len(header):
            rows.append(dict(zip(header, x)))
    return rows


def power_table(root, w):
    w("## Power\n")
    w("turbostat's package power and package C6 residency over 30 s, the host idle,")
    w("run-wake-extra.sh; `c1-one` keeps one core of each socket, both its threads, out of C1E and C6.\n")
    w("| variant | package 0 W | package 1 W | both W | package C6, % of time |")
    w("| :-- | --: | --: | --: | --: |")
    for v in ("base", "c1-one", "c1", "poll"):
        p = root / "power" / f"{v}.txt"
        if not p.exists():
            continue
        rows = turbostat_rows(p)
        pkg = {r["Package"]: r for r in rows if r["Package"] != "-" and "PkgWatt" in r}
        total = next(r for r in rows if r["Package"] == "-")
        pc6 = statistics.mean(float(r["Pkg%pc6"]) for r in pkg.values())
        w(f"| `{v}` | {float(pkg['0']['PkgWatt']):.1f} | {float(pkg['1']['PkgWatt']):.1f} "
          f"| {float(total['PkgWatt']):.1f} | {pc6:.1f} |")
    w("")
    w("During the lone-write row of run-lone.sh, `TURBOSTAT=1`: both packages' power over 20 s of")
    w("each run, the nodes and the driver on package 0, and package 1's PC2 residency.\n")
    w("| variant | round | package 0 W | package 1 W | package 1 PC2, % |")
    w("| :-- | --: | --: | --: | --: |")
    for v in ("base", "c1-one"):
        for r in (1, 2, 3):
            p = root / "lone" / f"{v}-r{r}-turbostat.txt"
            if not p.exists():
                continue
            pkg = collections.defaultdict(list)
            for row in turbostat_rows(p):
                if row["Package"] != "-" and "PkgWatt" in row:
                    pkg[row["Package"]].append(row)
            mean = lambda rows, k: statistics.mean(float(x[k]) for x in rows)
            w(f"| `{v}` | {r} | {mean(pkg['0'], 'PkgWatt'):.1f} | {mean(pkg['1'], 'PkgWatt'):.1f} "
              f"| {mean(pkg['1'], 'Pkg%pc2'):.1f} |")
    w("")


def trace_table(root, w):
    w("## Which wakes start fast\n")
    w("run-idle-trace.sh: wake_probe on CPU 40, socket 1, 5 ms gap, 2 µs slices, with every idle")
    w("entry and exit of socket 1's CPUs traced. Per wake, how long before it another CPU of the")
    w("socket, not the probe's core, last stopped running, and the share of those wakes that reached")
    w("0.6 speed within 100 µs.\n")
    probe_cpu = 40
    siblings = {probe_cpu, probe_cpu + 64}
    spans, opened = [], {}
    for line in (root / "itrace" / "idle-cpu40-g5000.txt").read_text().splitlines():
        t, state, cpu = line.split()
        t, state, cpu = int(float(t) * 1e9), int(state), int(cpu)
        if cpu in siblings:
            continue
        if state == EXIT:
            opened[cpu] = t
        elif cpu in opened:
            spans.append((opened.pop(cpu), t))
    spans.sort()
    ends = sorted(e for _, e in spans)
    first, last = spans[0][0], max(ends)
    edges = ((0, 0), (0, 100), (100, 150), (150, 200), (200, 400), (400, 1000), (1000, 10**9))
    counts = collections.defaultdict(lambda: [0, 0])
    for line in (root / "itrace" / "wakes-cpu40-g5000.tsv").read_text().splitlines():
        woke, _, fast_at = map(int, line.split())
        if not first < woke < last:
            continue
        i = bisect.bisect(spans, (woke, 10**30))
        running = any(s <= woke <= e for s, e in spans[max(0, i - 300):i])
        j = bisect.bisect(ends, woke) - 1
        since = 0 if running else (woke - ends[j]) / 1000
        for a, b in edges:
            if (a == b == 0 and since == 0) or (since > 0 and a <= since < b):
                counts[(a, b)][0] += 0 <= fast_at < 100_000
                counts[(a, b)][1] += 1
                break
    w("| another CPU last ran | wakes | at full clock within 100 µs |")
    w("| :-- | --: | --: |")
    for a, b in edges:
        f, n = counts[(a, b)]
        if n:
            label = "at the wake" if a == b == 0 else (f"{a:,}–{b:,} µs before" if b < 10**9 else f"{a:,} µs or more before")
            w(f"| {label} | {n:,} | {f / n:.0%} |")
    w("")
    w("The same wakes by the shallowest state any other CPU of the socket was in at the wake.\n")
    timeline = collections.defaultdict(list)
    for line in (root / "itrace" / "idle-cpu40-g5000.txt").read_text().splitlines():
        t, state, cpu = line.split()
        t, state, cpu = int(float(t) * 1e9), int(state), int(cpu)
        if cpu not in siblings:
            timeline[cpu].append((t, -1 if state == EXIT else state))
    times = {cpu: [t for t, _ in ev] for cpu, ev in timeline.items()}
    lo = max(ev[0][0] for ev in timeline.values())
    hi = min(ev[-1][0] for ev in timeline.values())
    by_state = collections.defaultdict(lambda: [0, 0])
    for line in (root / "itrace" / "wakes-cpu40-g5000.tsv").read_text().splitlines():
        woke, _, fast_at = map(int, line.split())
        if not lo < woke < hi:
            continue
        shallowest = 3
        for cpu, ev in timeline.items():
            i = bisect.bisect(times[cpu], woke) - 1
            if i >= 0:
                shallowest = min(shallowest, ev[i][1])
        by_state[shallowest][0] += 0 <= fast_at < 100_000
        by_state[shallowest][1] += 1
    names = {-1: "running", 0: "POLL", 1: "C1", 2: "C1E", 3: "C6"}
    w("| shallowest other CPU | wakes | at full clock within 100 µs |")
    w("| :-- | --: | --: |")
    for state in sorted(by_state):
        f, n = by_state[state]
        w(f"| {names[state]} | {n:,} | {f / n:.0%} |")
    w("")


def main():
    root = Path(sys.argv[1])
    out = []
    w = out.append
    w("# Tables: the clock after a wake (#2728)\n")
    w("Generated by `results/analyze_wake.py`. c6id.metal, Intel Xeon Platinum 8375C; every CPU's")
    w("`intel_pstate` request is 3.5 GHz minimum and maximum.\n")
    wake_table(root, w)
    ttf_table(root, w)
    hold_table(root, w)
    trace_table(root, w)
    power_table(root, w)
    print("\n".join(out).rstrip("\n"))


if __name__ == "__main__":
    main()
