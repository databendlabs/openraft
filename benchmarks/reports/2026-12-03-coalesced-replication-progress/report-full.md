# Replication progress with the heartbeat send time

## Summary

- [#2603](https://github.com/databendlabs/openraft/issues/2603) proposes that a replication
  response which acknowledges or conflicts with a log send one notification to RaftCore instead
  of two: `ReplicationProgress` would carry the send time that `HeartbeatProgress` carries now. A
  local experiment does that, and `benchmarks/minimal` compares it with `main` on seven write-path
  rows.
- The experiment removes almost every `HeartbeatProgress` notification of the leader: with one
  client, 20,514 to 20,658 per run become 6 to 141. The leader handles 35 to 40% fewer
  notifications in every row.
- RaftCore's busy time falls by about 5% with one client and no I/O delay or fast storage: 82 to
  78 ms and 93 to 88 ms, about 200 ns per notification removed. In the other rows it changes by at
  most 2.3%.
- Writes/s, p50 and p99 change in no row beyond noise; the largest change is +1.6% [−0.0%, +4.2%]
  writes/s with 256 clients and no delays.

## What was measured

`benchmarks/minimal/scripts/write_path.py --diagnostics` compares two revisions on the rows of
the [write-path wakeups report](../2026-12-03-write-path-wakeups/report-full.md):

- **main**: `bf897800`, `ups/main` at `38c5e8f6` with #2624 and #2623 applied locally. Its
  Openraft and benchmark code equal `ups/main` at `8fac2639`.
- **coalesce**: `88a19468`, an experiment on top of it, not a proposed change; its diff is
  [`results/coalesce.diff`](results/coalesce.diff). A
  `stream_append` response that acknowledges or conflicts with a log sends one
  `ReplicationProgress` that also carries the send time of the answered request, and RaftCore
  advances the leader clock with it before it updates the progress, the order the two
  notifications had. A response that needs no progress notification still sends
  `HeartbeatProgress` alone, and so do the heartbeat worker and the snapshot transmitter.

`--diagnostics` adds a second group of runs built with `runtime-stats`, which counts the
notifications RaftCore handles by kind and reports how long RaftCore was busy. Writes/s and
latencies come from the first group, built without it.

## Method

- Machine: Apple M3 Max (16 cores, 128 GiB), macOS 14.5, rustc 1.102.0-nightly (2026-11-19),
  release builds.
- 10 rounds, run `20261204-015917-0847de21`, 8 minutes. The 1-minute load average was 4.2 at the
  start and 4.8 at the end.

## Results

Every row is in [`results/tables.md`](results/tables.md).

| row | main writes/s | change | main p50 µs | coalesce p50 µs | main notifications | coalesce notifications | main busy ms | coalesce busy ms |
| :-- | --: | --: | --: | --: | --: | --: | --: | --: |
| 1-client/no-delay | 36,609 | +0.6% [−1.2%, +3.1%] | 26 | 26 | 51,291 | 30,776 | 82 | 78 |
| 1-client/fast | 5,012 | +0.4% [−0.6%, +1.0%] | 199 | 199 | 51,360 | 30,842 | 93 | 88 |
| 1-client/lan | 1,412 | +0.0% [−0.0%, +0.3%] | 705 | 705 | 51,511 | 30,994 | 327 | 323 |
| 16-client/lan | 21,240 | +0.3% [−0.3%, +0.5%] | 754 | 754 | 23,296 | 14,399 | 221 | 216 |
| 256-client/no-delay | 1,785,938 | +1.6% [−0.0%, +4.2%] | 129 | 129 | 8,044 | 5,188 | 51 | 50 |
| 256-client/lan | 281,447 | −0.1% [−0.5%, +0.7%] | 901 | 901 | 6,126 | 3,963 | 90 | 89 |
| 1024-client/saturated | 305,945 | −0.2% [−1.2%, +0.9%] | 3,342 | 3,342 | 4,314 | 2,772 | 305 | 307 |

With one client, a write makes each of the two followers answer about twice, once for the entry
and once for the commit index that follows it, and each answer cost two notifications. Most of
the leader's notifications were these, so they fall from 51,291 to 30,776. With more clients one
response covers many entries, and the count is already small. RaftCore spends about 200 ns on
each notification it no longer receives, which shows in its busy time but not in the latency of
a write, whose time goes to waiting for the followers and storage.

## What these numbers do not show

- Separate processes. A notification is an in-process channel message here and in production.
- Many groups in one process, where RaftCore's CPU time is shared and a 5% saving would show in
  throughput sooner.
- Correctness. The experiment keeps the clock-then-progress order, but its tests were not updated
  and were not run.

## Reproduce

From the repository root, commit the experiment on top of the current revision, then compare
them:

```sh
base=$(git rev-parse HEAD)
git worktree add --detach /tmp/exp-coalesce $base
(cd /tmp/exp-coalesce && git apply -p0 \
  "$OLDPWD/benchmarks/reports/2026-12-03-coalesced-replication-progress/results/coalesce.diff" \
  && git commit -qam "exp: coalesce")
python3 benchmarks/minimal/scripts/write_path.py --runs 10 --diagnostics \
  --variant main=$base --variant coalesce=$(git -C /tmp/exp-coalesce rev-parse HEAD)
python3 benchmarks/minimal/scripts/summarize_run.py ~/.cache/openraft-bench/runs/<run-id>
```

The notification counts are the `Notifications` table that each `runtime-stats` run prints to its
`stderr` after `Final:`, and the busy time is its `Core busy duration` line.
