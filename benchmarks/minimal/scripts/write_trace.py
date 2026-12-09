#!/usr/bin/env python3
"""Split each write of a process_profile.py --write-trace run into hops, on one host clock.

The client and the three nodes stamp their steps with the host's monotonic clock, so every hop of
a write is a difference of two stamps. A write's hops, in order:

  client_to_leader      the client sends the request; the leader's /write handler starts
  leader_intake         client_write() reaches RaftCore, which submits the leader's append
  replication_start     RaftCore publishes the log, ReplicationCore wakes, reads it, sends the RPC
  rpc_to_follower       the RPC reaches the follower, whose RaftCore submits its append
  follower_to_reply     the follower flushes and answers; the leader's RPC call returns
  reply_to_apply        the leader commits, after its own flush too, and hands the entry to apply
  apply_to_response     the state machine applies the entry; the /write handler returns
  leader_to_client      the response reaches the client

The follower hops use the follower whose answer arrived first, the one that made the quorum.
The hops of a write sum to its client latency.

When the nodes also report `persisted` steps and the WAL flush worker's metrics, it splits each
append, on every node, from RaftCore's submission to RaftCore handling its flush:

  submit_to_enqueued    append() runs: the store lock, encoding, and queuing the flush request
  enqueued_to_flushed   the flush worker picks the request up, writes and syncs it, and calls its
                        callback
  flushed_to_persisted  the callback reports the flush; RaftCore wakes and handles it

and sets the worker's own metrics beside them: `queued_wait` (enqueue to the start of the
batch's write), `write` and `sync`, the parts of `enqueued_to_flushed`. The worker reports per
batch, so these rows are distributions beside the per-append ones. A run whose nodes report no
`flushed` steps, from before the callback was stamped, has `enqueued_to_persisted` in place of
the two middle stages, and the callback and RaftCore's side only as a difference of means.

When the nodes also stamp the JSON coding of each AppendEntries request and reply in the
benchmark's RPC client and server, each replication read, and when the state machine is done
with each entry, it splits four hops of each write into parts that sum to the hop:

  replication_start   replication_wakeup  the leader's append until its replication task reads
                                          the entries; the read is the last one of the task that
                                          sent the RPC
                      replication_read    the read
                      request_build       the read until the RPC starts
  rpc_to_follower     request_encode      the RPC start until the client has the request's JSON
                      request_transport   reqwest, loopback and hyper, up to the follower's decode
                      request_decode      the follower decodes the request's JSON
                      follower_intake     Raft::append_entries() until RaftCore submits the append
  follower_to_reply   follower_flush      the follower's append until its RaftCore handles the flush
                      follower_answer     RaftCore answers; the RPC handler wakes
                      response_encode     the follower encodes the reply's JSON
                      response_transport  hyper, loopback and reqwest, up to the leader's decode
                      response_decode     the leader decodes the reply's JSON; the RPC returns
  apply_to_response   state_machine       the state machine applies the entry and sends its response
                      response_wakeup     the /write handler wakes and returns

Usage: write_trace.py RUN_DIR [--json OUT]
"""

import argparse
import collections
import json
import sys
from pathlib import Path

HOPS = ("client_to_leader", "leader_intake", "replication_start", "rpc_to_follower",
        "follower_to_reply", "reply_to_apply", "apply_to_response", "leader_to_client")

PARTS = {
    "replication_start": ("replication_wakeup", "replication_read", "request_build"),
    "rpc_to_follower": ("request_encode", "request_transport", "request_decode", "follower_intake"),
    "follower_to_reply": ("follower_flush", "follower_answer", "response_encode", "response_transport",
                          "response_decode"),
    "apply_to_response": ("state_machine", "response_wakeup"),
}
PART_STEPS = ("replication_read", "request_encode", "request_decode", "response_encode", "response_decode",
              "responded")


def first_step_by_index(steps, name):
    """Map each log index to the earliest step `name` that covers it."""
    found = {}
    for step in sorted((s for s in steps if s["step"] == name), key=lambda s: s["start_ns"]):
        for index in range(step["first"], step["last"] + 1):
            found.setdefault(index, step)
    return found


def steps_by_index(steps, name):
    """Map each log index to every step `name` that covers it."""
    found = {}
    for step in steps:
        if step["step"] == name:
            for index in range(step["first"], step["last"] + 1):
                found.setdefault(index, []).append(step)
    return found


def replicate_by_peer(steps):
    """Map each peer to its first replicate step for each log index."""
    peers = {}
    for step in steps:
        if step["step"] == "replicate":
            peers.setdefault(step["peer"], []).append(step)
    return {peer: first_step_by_index(items, "replicate") for peer, items in peers.items()}


def client_writes(run):
    """Yield (index, invoked_ns, completed_ns) of each completed write invoked during measurement."""
    report = json.loads((run / "report.json").read_text())
    window = report["window"]
    origin = window["client_origin_monotonic_ns"]
    start, end = window["measurement_start_ns"], window["measurement_end_ns"]
    for line in (run / "history.jsonl").read_text().splitlines():
        event = json.loads(line)
        if event.get("kind") != "write" or event.get("outcome") != "completed":
            continue
        if not start <= event["attempt_invoked_ns"] < end:
            continue
        yield event["log_id"]["index"], origin + event["attempt_invoked_ns"], origin + event["completed_ns"]


def trace_problems(run):
    """Why the trace of `run` cannot hold every step of every measured write, or no reason.

    A node keeps a bounded number of steps and counts the later ones as dropped, and runtime stats
    keep only the newest log ranges, from which the `persisted` steps come; a long or fast run can
    exceed either, and its writes then go unmatched for a reason the run itself does not show."""
    traces = json.loads((run / "write-trace.json").read_text())
    problems = []
    for node, trace in traces.items():
        if trace.get("dropped"):
            problems.append(f"node {node} kept {len(trace['steps']):,} steps and dropped {trace['dropped']:,} more: "
                            "raise CAPACITY in benchmarks/durable/src/write_trace.rs, or shorten the run")
    indexes = [index for index, _, _ in client_writes(run)]
    for node, trace in traces.items():
        persisted = [step["first"] for step in trace["steps"] if step["step"] == "persisted"]
        if indexes and persisted and min(persisted) > min(indexes):
            problems.append(f"node {node} kept persisted ranges from index {min(persisted)} on, after the first "
                            f"measured write, {min(indexes)}: raise TRACED_LOG_STAGE_CAPACITY in "
                            "benchmarks/durable/src/wal.rs, or shorten the run")
    return problems


def split(run):
    """Return the hops of every traced write, and the count of writes that could not be split, by
    the step they lack.

    When the nodes stamp the steps of the parts, each row also has `parts`: the parts of four
    hops, or `None` when a step of a part is missing."""
    traces = json.loads((run / "write-trace.json").read_text())
    nodes = {str(node): trace["steps"] for node, trace in traces.items()}
    writes = {node: first_step_by_index(steps, "write") for node, steps in nodes.items()}
    appends = {node: first_step_by_index(steps, "append") for node, steps in nodes.items()}
    applies = {node: first_step_by_index(steps, "apply") for node, steps in nodes.items()}
    replicates = {node: replicate_by_peer(steps) for node, steps in nodes.items()}
    detailed = any(step["step"] == "request_decode" for steps in nodes.values() for step in steps)
    if detailed:
        detail = {node: {name: steps_by_index(steps, name) for name in PART_STEPS} for node, steps in nodes.items()}
        persisted = {node: first_step_by_index(steps, "persisted") for node, steps in nodes.items()}

    rows, missing = [], collections.Counter()
    for index, invoked, completed in client_writes(run):
        leader = next((node for node in nodes if index in writes[node]), None)
        rpcs = [] if leader is None else [(peer, by_index[index]) for peer, by_index in replicates[leader].items()
                                          if index in by_index]
        lacking = ("the leader's `write`" if leader is None else "a `replicate`" if not rpcs
                   else "the leader's `append`" if index not in appends[leader]
                   else "the leader's `apply`" if index not in applies[leader] else None)
        if lacking:
            missing[lacking] += 1
            continue
        peer, rpc = min(rpcs, key=lambda item: item[1]["end_ns"])
        if index not in appends.get(peer, {}):
            missing["the follower's `append`"] += 1
            continue
        write = writes[leader][index]
        stamps = [invoked, write["start_ns"], appends[leader][index]["start_ns"], rpc["start_ns"],
                  appends[peer][index]["start_ns"], rpc["end_ns"], applies[leader][index]["start_ns"],
                  write["end_ns"], completed]
        hops = {name: stamps[i + 1] - stamps[i] for i, name in enumerate(HOPS)}
        row = {"index": index, "leader": leader, "quorum_follower": peer, "total": completed - invoked, **hops}
        if detailed:
            row["parts"] = split_parts(detail[leader], detail[peer], persisted[peer].get(index), index, rpc, stamps)
        rows.append(row)
    return rows, missing


def split_parts(lead, follow, stored, index, rpc, stamps):
    """Split four hops of the write at `index` into their parts; `None` when a step is missing.

    `lead` and `follow` are the part steps of the leader and of the follower that answered first,
    `stored` the follower's `persisted` step, and `stamps` the write's hop boundaries. The leader's
    steps are those of the replication task that sent `rpc`; the follower's lie within `rpc`."""
    task = rpc.get("task")

    def within(step):
        return rpc["start_ns"] <= step["start_ns"] and step["end_ns"] <= rpc["end_ns"]

    def found(steps, name, keep):
        return [step for step in steps[name].get(index, ()) if keep(step)]

    def sent(step):
        return step.get("task") == task and within(step)

    reads = found(lead, "replication_read", lambda step: step.get("task") == task and step["end_ns"] <= rpc["start_ns"])
    encoded, decoded = found(lead, "request_encode", sent), found(lead, "response_decode", sent)
    received, answered = found(follow, "request_decode", within), found(follow, "response_encode", within)
    responded = found(lead, "responded", lambda step: step["start_ns"] >= stamps[6])
    if not (reads and encoded and decoded and received and answered and responded and stored):
        return None
    read = max(reads, key=lambda step: step["end_ns"])
    encode, decode, receive, answer, respond = (min(steps, key=lambda step: step["start_ns"])
                                                for steps in (encoded, decoded, received, answered, responded))
    bounds = {
        "replication_start": (stamps[2], read["start_ns"], read["end_ns"], rpc["start_ns"]),
        "rpc_to_follower": (rpc["start_ns"], encode["end_ns"], receive["start_ns"], receive["end_ns"], stamps[4]),
        "follower_to_reply": (stamps[4], stored["start_ns"], answer["start_ns"], answer["end_ns"],
                              decode["start_ns"], rpc["end_ns"]),
        "apply_to_response": (stamps[6], respond["start_ns"], stamps[7]),
    }
    return {part: edges[i + 1] - edges[i] for hop, edges in bounds.items() for i, part in enumerate(PARTS[hop])}


FLUSH_STAGES = ("submit_to_enqueued", "enqueued_to_flushed", "flushed_to_persisted", "submit_to_persisted")
UNSTAMPED_FLUSH_STAGES = ("submit_to_enqueued", "enqueued_to_persisted", "submit_to_persisted")


def flush_split(run):
    """Split every node's append of each measured write; return the rows, the unmatched count and
    each node's WAL flush metrics, or `None` when the run lacks `persisted` steps."""
    traces = json.loads((run / "write-trace.json").read_text())
    nodes = {str(node): trace for node, trace in traces.items()}
    if not all(any(s["step"] == "persisted" for s in trace["steps"]) for trace in nodes.values()):
        return None
    writes = {node: first_step_by_index(trace["steps"], "write") for node, trace in nodes.items()}
    appends = {node: first_step_by_index(trace["steps"], "append") for node, trace in nodes.items()}
    persisted = {node: first_step_by_index(trace["steps"], "persisted") for node, trace in nodes.items()}
    stamped = all(any(s["step"] == "flushed" for s in trace["steps"]) for trace in nodes.values())
    flushed = {node: first_step_by_index(trace["steps"], "flushed") for node, trace in nodes.items()}
    rows, missing = [], 0
    for index, _, _ in client_writes(run):
        leader = next((node for node in nodes if index in writes[node]), None)
        for node in nodes:
            append, done = appends[node].get(index), persisted[node].get(index)
            flush = flushed[node].get(index)
            if (leader is None or append is None or done is None or (stamped and flush is None)
                    or done["start_ns"] < append["end_ns"]):
                missing += 1
                continue
            row = {"index": index, "node": node, "role": "leader" if node == leader else "follower",
                   "submit_to_enqueued": append["end_ns"] - append["start_ns"],
                   "submit_to_persisted": done["start_ns"] - append["start_ns"]}
            if stamped:
                # A flush can finish before append() returns, which makes `enqueued_to_flushed`
                # negative: the append span ends after the request is queued.
                row.update(enqueued_to_flushed=flush["start_ns"] - append["end_ns"],
                           flushed_to_persisted=done["start_ns"] - flush["start_ns"])
            else:
                row["enqueued_to_persisted"] = done["start_ns"] - append["end_ns"]
            rows.append(row)
    flush = {node: trace.get("wal_flush") for node, trace in nodes.items()}
    return rows, missing, flush


def worker_means(metrics):
    """Mean µs of the worker's stages, from its sums: queued wait per write request, write per
    batch, sync per synced batch."""
    sums = metrics["sum_us"]
    return {"queued_wait": sums["queued_wait"] / max(1, metrics["write_request_count"]),
            "write": sums["write"] / max(1, metrics["batch_count"]),
            "sync": sums["sync"] / max(1, metrics["sync_batch_count"])}


def flush_markdown(rows, missing, flush):
    lines = [f"{len(rows)} appends split, over every node; {missing} could not be matched.", ""]
    for role in ("leader", "follower"):
        items = [row for row in rows if row["role"] == role]
        if not items:
            continue
        nodes = sorted({row["node"] for row in items})
        means = [worker_means(flush[node]) for node in nodes if flush.get(node)]
        worker = {name: sum(m[name] for m in means) / len(means) for name in ("queued_wait", "write", "sync")}
        pct = {name: [flush[node]["percentiles"][name] for node in nodes if flush.get(node)]
               for name in ("queued_wait", "write", "sync")}
        stamped = "enqueued_to_flushed" in items[0]
        lines += [f"**{role}** (node {', '.join(nodes)}), µs:", "",
                  "| stage | p50 | p99 | mean |", "| :-- | --: | --: | --: |"]
        for name in FLUSH_STAGES if stamped else UNSTAMPED_FLUSH_STAGES:
            values = [row[name] for row in items]
            lines.append(f"| `{name}` | {percentile(values, 50) / 1000:,.1f} | {percentile(values, 99) / 1000:,.1f} "
                         f"| {sum(values) / len(values) / 1000:,.1f} |")
        for name in ("queued_wait", "write", "sync"):
            p50 = "–".join(f"{v:,}" for v in sorted({p["p50_us"] for p in pct[name]}))
            p99 = "–".join(f"{v:,}" for v in sorted({p["p99_us"] for p in pct[name]}))
            lines.append(f"| worker `{name}` | {p50} | {p99} | {worker[name]:,.1f} |")
        if not stamped:
            rest = sum(row["enqueued_to_persisted"] for row in items) / len(items) / 1000 - sum(worker.values())
            lines.append(f"| callback and RaftCore, by difference | | | {rest:,.1f} |")
        lines.append("")
        counts = {node: {k: flush[node][k] for k in ("batch_count", "sync_batch_count", "write_request_count",
                                                    "callback_count")} for node in nodes if flush.get(node)}
        lines += [f"Worker counts, whole run: {json.dumps(counts)}", ""]
    return "\n".join(lines).rstrip("\n")


def percentile(values, percent):
    ordered = sorted(values)
    rank = max(0, min(len(ordered) - 1, round(percent / 100 * len(ordered) + 0.5) - 1))
    return ordered[rank]


def summarize(rows):
    total_mean = sum(row["total"] for row in rows) / len(rows)
    summary = {}
    for name in (*HOPS, "total"):
        values = [row[name] for row in rows]
        mean = sum(values) / len(values)
        summary[name] = {"p50_us": percentile(values, 50) / 1000, "p99_us": percentile(values, 99) / 1000,
                         "mean_us": mean / 1000, "share_of_mean": mean / total_mean}
    return summary


def summarize_parts(rows):
    """p50, p99 and mean µs of each part, over the rows that have parts."""
    rows = [row["parts"] for row in rows if row.get("parts")]
    summary = {}
    for parts in PARTS.values():
        for name in parts:
            values = [row[name] for row in rows]
            summary[name] = {"p50_us": percentile(values, 50) / 1000, "p99_us": percentile(values, 99) / 1000,
                             "mean_us": sum(values) / len(values) / 1000}
    return summary


def parts_markdown(summary, count, missing):
    lines = [f"{count} writes split into parts; {missing} lack a step of a part.", "",
             "| hop | part | p50 µs | p99 µs | mean µs |", "| :-- | :-- | --: | --: | --: |"]
    for hop, parts in PARTS.items():
        for i, name in enumerate(parts):
            item = summary[name]
            label = f"`{hop}`" if i == 0 else ""
            lines.append(f"| {label} | `{name}` | {item['p50_us']:,.1f} | {item['p99_us']:,.1f} | {item['mean_us']:,.1f} |")
    return "\n".join(lines)


def markdown(summary, count, missing):
    lacking = "".join(f"; {n} lack {step}" for step, n in sorted(missing.items()))
    lines = [f"{count} writes split into hops; {sum(missing.values())} could not be matched to every step{lacking}.", "",
             "| hop | p50 µs | p99 µs | mean µs | share of mean |", "| :-- | --: | --: | --: | --: |"]
    for name in (*HOPS, "total"):
        item = summary[name]
        label = f"**{name}**" if name == "total" else f"`{name}`"
        lines.append(f"| {label} | {item['p50_us']:,.1f} | {item['p99_us']:,.1f} | {item['mean_us']:,.1f} "
                     f"| {item['share_of_mean']:.1%} |")
    return "\n".join(lines)


def main():
    parser = argparse.ArgumentParser(description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter)
    parser.add_argument("run", type=Path, help="output directory of process_profile.py --write-trace")
    parser.add_argument("--json", type=Path, help="also write the summary and per-write hops as JSON")
    args = parser.parse_args()
    problems = trace_problems(args.run)
    if problems:
        sys.exit("the trace misses steps of measured writes:\n" + "\n".join(f"- {p}" for p in problems))
    rows, missing = split(args.run)
    if not rows:
        sys.exit("no write could be split; run process_profile.py with --write-trace and --history-every 1")
    summary = summarize(rows)
    print(markdown(summary, len(rows), missing))
    output = {"summary": summary, "missing": missing, "writes": rows}
    detailed = [row for row in rows if "parts" in row]
    split_rows = [row for row in detailed if row["parts"]]
    if split_rows:
        parts = summarize_parts(split_rows)
        print()
        print(parts_markdown(parts, len(split_rows), len(detailed) - len(split_rows)))
        output["parts"] = {"summary": parts, "missing": len(detailed) - len(split_rows)}
    elif detailed:
        print()
        print(f"No write could be split into parts: all {len(detailed)} lack a step of a part.")
    split_flush = flush_split(args.run)
    if split_flush is not None:
        appends, unmatched, flush = split_flush
        print()
        print(flush_markdown(appends, unmatched, flush))
        output["flush"] = {"missing": unmatched, "appends": appends, "wal_flush": flush}
    if args.json:
        args.json.write_text(json.dumps(output, indent=1) + "\n")


if __name__ == "__main__":
    main()
