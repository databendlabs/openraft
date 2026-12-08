#!/usr/bin/env python3
"""Turn the output of run_grid.sh into Markdown tables: the median of the repetitions.

    python3 benchmarks/compio-idle-spin/scripts/summarize.py <out-dir>
"""

import json
import os
import statistics
import sys
from collections import defaultdict

GAPS = [0, 5, 20, 50, 80, 200, 1000, 5000]
LONG_GAPS = [500, 1000, 2000]
SQPOLL_GAPS = [5, 20, 200, 1000]
ORDER = [f"{w}{s}" for w in ("no spin", "spin 10 µs", "spin 50 µs", "spin 100 µs") for s in ("", ", SQPOLL")]
ORDER.append("busy vCPUs, no spin")


def load(path):
    """The JSON lines of `path`, or none when it does not exist."""
    if not os.path.exists(path):
        return []
    with open(path) as f:
        return [json.loads(line) for line in f if line.startswith("{")]


def label(row):
    if row["control"] == "busy":
        return "busy vCPUs, no spin"
    name = "no spin" if row["window_us"] == 0 else f"spin {row['window_us']} µs"
    return name + (", SQPOLL" if row.get("sqpoll_idle_ms", 0) > 0 else "")


def median(values):
    return statistics.median(values) if values else float("nan")


def fmt(x, digits=1):
    """A number for a table cell: thousands separators from 100 up, `–` for a missing value."""
    if x != x:
        return "–"
    if abs(x) >= 100:
        return f"{x:,.0f}"
    return f"{x:.{digits}f}"


def gap_table(title, by, value, digits=1, gaps=GAPS):
    """One row per label, one column per gap, of the median of `value` over the runs."""
    lines = [f"**{title}**", "", "| | " + " | ".join(f"{g} µs" for g in gaps) + " |",
             "|:--|" + "--:|" * len(gaps)]
    for name in ORDER:
        if not any((name, g) in by for g in gaps):
            continue
        cells = [fmt(median([value(r) for r in by.get((name, g), [])]), digits) for g in gaps]
        lines.append(f"| {name} | " + " | ".join(cells) + " |")
    return "\n".join(lines)


def handoff_tables(rows):
    by = defaultdict(list)
    for r in rows:
        if r["bench"] == "handoff":
            by[(label(r), r["gap_us"])].append(r)
    return [
        gap_table("Wake latency p50, µs", by, lambda r: r["latency"]["p50_us"]),
        gap_table("Wake latency p99, µs", by, lambda r: r["latency"]["p99_us"]),
        gap_table("The sender's `send()`, p50, µs", by, lambda r: r["send_cost"]["p50_us"]),
        gap_table("The runtime thread's CPU, % of a core", by, lambda r: r["recv_cpu_pct"], 0),
        gap_table("How often the runtime thread blocked, per message", by,
                  lambda r: r["recv_blocks_per_msg"], 2),
    ]


def followers(r, key):
    """The mean over the followers, nodes 2 and 3, of `r[key]`."""
    return (r[key]["2"] + r[key]["3"]) / 2


CLUSTER_COLUMNS = ("writes/s | p50 µs | p99 µs | p99.9 µs | leader cores | follower cores "
                   "| CPU µs/write | leader blocks/write | follower blocks/write | rejected")


def cluster_cells(rs):
    """The cells of one cluster row: medians over the runs `rs`, and the range of writes/s."""
    wps = [r["writes_per_s"] for r in rs]
    return [
        f"{fmt(median(wps))} ({fmt(min(wps))}–{fmt(max(wps))})",
        fmt(median([r["latency"]["p50_us"] for r in rs])),
        fmt(median([r["latency"]["p99_us"] for r in rs])),
        fmt(median([r["latency"]["p999_us"] for r in rs])),
        fmt(median([r["node_cores"]["1"] for r in rs]), 2),
        fmt(median([followers(r, "node_cores") for r in rs]), 2),
        fmt(median([r["cpu_us_per_write"] for r in rs])),
        fmt(median([r["node_blocks_per_write"]["1"] for r in rs]), 2),
        fmt(median([followers(r, "node_blocks_per_write") for r in rs]), 2),
        str(sum(r["rejected"] for r in rs)),
    ]


def clients_title(clients):
    return f"**{clients} client{'s' if clients > 1 else ''}**"


def cluster_tables(rows):
    by = defaultdict(list)
    for r in rows:
        if r["bench"] == "cluster":
            by[(label(r), r["clients"])].append(r)
    tables = []
    for clients in sorted({c for _, c in by}):
        lines = [clients_title(clients), "", f"| | {CLUSTER_COLUMNS} |", "|:--|" + "--:|" * 10]
        for name in ORDER:
            rs = by.get((name, clients), [])
            if rs:
                lines.append(f"| {name} | " + " | ".join(cluster_cells(rs)) + " |")
        tables.append("\n".join(lines))
    return tables


def net_delay_tables(rows):
    """One table per client count, one row per one-way delay and window."""
    by = defaultdict(list)
    for r in rows:
        by[(r["clients"], r["net_delay_us"], label(r))].append(r)
    tables = []
    for clients in sorted({c for c, _, _ in by}):
        lines = [clients_title(clients), "", f"| one-way delay | window | {CLUSTER_COLUMNS} |",
                 "|--:|:--|" + "--:|" * 10]
        for delay in sorted({d for c, d, _ in by if c == clients}):
            for name in ORDER:
                rs = by.get((clients, delay, name), [])
                if rs:
                    lines.append(f"| {delay} µs | {name} | " + " | ".join(cluster_cells(rs)) + " |")
        tables.append("\n".join(lines))
    return tables


def sqpoll_tables(rows):
    """The hand-off at a few gaps, then the cluster, each with and without SQPOLL."""
    by = defaultdict(list)
    for r in rows:
        if r["bench"] == "handoff":
            by[(label(r), r["gap_us"])].append(r)
    tables = [
        gap_table("Wake latency p50, µs", by, lambda r: r["latency"]["p50_us"], gaps=SQPOLL_GAPS),
        gap_table("The sender's `send()`, p50, µs", by, lambda r: r["send_cost"]["p50_us"], gaps=SQPOLL_GAPS),
        gap_table("The runtime thread's CPU, % of a core", by, lambda r: r["recv_cpu_pct"], 0, gaps=SQPOLL_GAPS),
        gap_table("The SQPOLL thread's CPU, % of a core", by, lambda r: r["sqpoll_cpu_pct"], 0, gaps=SQPOLL_GAPS),
    ]
    clusters = defaultdict(list)
    for r in rows:
        if r["bench"] == "cluster":
            clusters[(r["clients"], r["net_delay_us"], label(r))].append(r)
    for clients in sorted({c for c, _, _ in clusters}):
        lines = [clients_title(clients), "",
                 f"| one-way delay | runtime | {CLUSTER_COLUMNS} | SQPOLL cores |", "|--:|:--|" + "--:|" * 11]
        for delay in sorted({d for c, d, _ in clusters if c == clients}):
            for name in ORDER:
                rs = clusters.get((clients, delay, name), [])
                if rs:
                    sqpoll = fmt(median([r["sqpoll_cores"] for r in rs]), 2)
                    lines.append(f"| {delay} µs | {name} | " + " | ".join(cluster_cells(rs)) + f" | {sqpoll} |")
        tables.append("\n".join(lines))
    return tables


def idle_table(rows):
    by = defaultdict(list)
    for r in rows:
        by[label(r)].append(r)
    lines = ["| | leader, % of a core | follower, % of a core |", "|:--|--:|--:|"]
    for name in ORDER:
        rs = by.get(name, [])
        if rs:
            leader = median([r["node_cores"]["1"] * 100 for r in rs])
            follower = median([followers(r, "node_cores") * 100 for r in rs])
            lines.append(f"| {name} | {leader:.2f}% | {follower:.2f}% |")
    return "\n".join(lines)


def long_gap_table(rows):
    by = defaultdict(list)
    for r in rows:
        by[(label(r), r["gap_us"])].append(r["latency"]["p50_us"])
    names = [n for n in ORDER if any((n, g) in by for g in LONG_GAPS)]
    lines = ["| gap | " + " | ".join(f"{n}, p50 of each run, µs | median" for n in names) + " |",
             "|--:|" + ":--|--:|" * len(names)]
    for g in LONG_GAPS:
        cells = []
        for n in names:
            runs = by.get((n, g), [])
            cells += [", ".join(f"{x:.0f}" for x in runs), fmt(median(runs), 0)]
        lines.append(f"| {g / 1000:g} ms | " + " | ".join(cells) + " |")
    return "\n".join(lines)


def summarize(out_dir):
    results = load(os.path.join(out_dir, "results.jsonl"))
    idle = load(os.path.join(out_dir, "idle.jsonl"))
    long_gaps = load(os.path.join(out_dir, "long_gaps.jsonl"))
    net_delay = load(os.path.join(out_dir, "net_delay.jsonl"))
    sqpoll = load(os.path.join(out_dir, "sqpoll.jsonl"))
    parts = []
    if results:
        parts += ["## Hand-off", "\n\n".join(handoff_tables(results)),
                  "## Cluster", "\n\n".join(cluster_tables(results))]
    if net_delay:
        parts += ["## Cluster with network delay", "\n\n".join(net_delay_tables(net_delay))]
    if sqpoll:
        parts += ["## SQPOLL", "\n\n".join(sqpoll_tables(sqpoll))]
    if idle:
        parts += ["## Idle cluster", idle_table(idle)]
    if long_gaps:
        parts += ["## Hand-off after 0.5 to 2 ms of idle", long_gap_table(long_gaps)]
    return "\n\n".join(parts) + "\n"


if __name__ == "__main__":
    sys.stdout.write(summarize(sys.argv[1]))
