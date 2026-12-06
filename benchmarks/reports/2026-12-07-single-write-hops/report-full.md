# Where a single write's latency goes across processes

## Summary

- For #2637: three `benchmarks/durable` WAL nodes as separate processes on one Mac, one paced
  HTTP client, each write split into eight hops. The client and the nodes stamp every step with
  the host's monotonic clock, so each hop is a difference of two stamps and the hops of a write
  sum to its latency.
- **On the SSD, the followers' log sync is the write.** The hop from the follower's append to its
  answer takes 11.6 ms of a 12.6 ms p50 write, 87% of the mean. Each `F_FULLFSYNC` takes 4.7 ms
  alone, and the three processes sync one drive.
- **On a RAM disk, `raft-log`'s group-commit wait is the write.** Its flush worker waits up to
  1 ms for more writes before it syncs, and a lone write gets no company, so every append took
  1.72 ms to persist although a sync took 28 µs. That hop was 1.71 ms of a 2.13 ms p50 write.
  With the wait set to 0, a write took 657 µs at p50.
- **What remains with the wait at 0:** the follower's flush and answer, 229 µs at p50; the
  Python client and the HTTP/JSON exchange with the leader, 161 + 128 µs; the HTTP/JSON
  replication RPC up to the follower's append, 90 µs.
- **Openraft's own scheduling is small.** RaftCore's intake, the replication wake-up and log
  read, the commit and the apply hand-off take 10, 20, 18 and 8 µs at p50: 8% of a write's mean.
  The wake-up between the leader's append and the replication RPC, which #2604 targeted, is
  20 µs at p50.
- #2604's 136 µs single-client p50 came from a different transport and client. With this
  harness's HTTP transport and Python client, those two parts alone take longer than that.

## What was measured

`process_profile.py --write-trace` starts three `bench-durable-node` processes: Openraft with
`log-wal` and an in-memory state machine, the `network-v2-http` replication adapter, and Tokio
with 16 workers each. One client thread sends paced `/write` requests to the leader over
`http.client`. With `--write-trace`, the nodes record these steps:

| step | where | stamps |
| :-- | :-- | :-- |
| `write` | the leader's `/write` handler | start and end of `App::write()`, which returns after apply |
| `append` | every node's log store | the call to `RaftLogStorage::append()` |
| `replicate` | the leader's network | start and end of each `append_entries()` RPC that carries entries |
| `apply` | every node's state machine | each entry's arrival in the stream that `apply()` reads |

`write_trace.py` joins them by log index with the client's invoke and completion times. It
uses the follower whose RPC returned first, the one that made the quorum:

| hop | from | to |
| :-- | :-- | :-- |
| `client_to_leader` | the client invokes the request | the leader's handler starts |
| `leader_intake` | the handler starts | RaftCore submits the leader's append |
| `replication_start` | the leader's append | the RPC to the follower starts |
| `rpc_to_follower` | the RPC starts | the follower's RaftCore submits its append |
| `follower_to_reply` | the follower's append | the leader's RPC call returns |
| `reply_to_apply` | the RPC returns | the entry reaches the leader's `apply()` |
| `apply_to_response` | the entry reaches `apply()` | the handler ends |
| `leader_to_client` | the handler ends | the client has the response |

`follower_to_reply` holds the follower's flush, its RaftCore answering, the JSON response and
the way back. `reply_to_apply` holds the commit, which also waits for the leader's own flush,
and the hand-off to the state machine worker. Each node's `submitted_to_persisted` stage, from
`runtime-stats`, splits out the flush: from the append's submission to RaftCore handling the
flush.

The four rows vary two settings:

- **Storage:** the internal SSD, where `log-wal` syncs every append with `F_FULLFSYNC`, or an
  HFS+ RAM disk (`hdiutil attach -nomount ram://2097152`), where the same sync takes 28 µs at
  p50 and 76 µs at p99.
- **`raft-log`'s flush batch wait:** its default, 1,000 µs, or 0, through the node's new
  `--wal-flush-batch-wait-us`. The flush worker waits this long for more writes before it
  starts a sync batch.

The SSD rows offer 20 writes/s and the RAM-disk rows 200/s, so that one write finishes before
the next starts.

## Method

- Machine: Apple M3 Max (16 cores, 128 GiB), macOS 14.5, rustc 1.102.0-nightly (2026-11-19),
  release builds. Openraft at `0e7dabcf` with this commit's harness.
- Each row: one run, 5 s warmup, 30 s measured, every write in the window traced: 600 writes on
  the SSD and 6,000 on the RAM disk. Every write was matched to every step.
- Other work ran on the host: the 1-minute load average was 3.9 to 6.1 at the starts and ends
  of the runs.
- Clock: the nodes read `CLOCK_UPTIME_RAW`, which Python's `time.monotonic_ns()` matches on
  macOS within 1 µs.
- Overhead: the RAM-disk row with a 0 wait, run without and with the trace, gave a client
  service time of 623 and 655 µs at p50 and 905 and 987 µs on the mean. One unpaired run
  each, so this bounds the overhead roughly: about one 32 µs histogram bucket at p50.

## Results

Every table is in [`results/tables.md`](results/tables.md). p50 / p99 in µs per write.
Percentiles of hops do not add up to the total's; means do.

| hop | SSD, wait 1 ms | SSD, wait 0 | RAM disk, wait 1 ms | RAM disk, wait 0 |
| :-- | --: | --: | --: | --: |
| `client_to_leader` | 282 / 1,088 | 310 / 1,523 | 159 / 636 | 161 / 726 |
| `leader_intake` | 28 / 87 | 30 / 71 | 9 / 45 | 10 / 52 |
| `replication_start` | 41 / 215 | 45 / 376 | 20 / 116 | 20 / 155 |
| `rpc_to_follower` | 147 / 859 | 174 / 1,327 | 93 / 445 | 90 / 682 |
| `follower_to_reply` | **11,564** / 16,944 | **10,226** / 14,817 | **1,707** / 3,295 | **229** / 1,681 |
| `reply_to_apply` | 52 / 5,452 | 45 / 402 | 18 / 206 | 18 / 85 |
| `apply_to_response` | 13 / 246 | 13 / 165 | 8 / 144 | 8 / 138 |
| `leader_to_client` | 230 / 966 | 247 / 887 | 136 / 947 | 128 / 833 |
| **total** | **12,617** / 19,029 | **11,353** / 16,297 | **2,129** / 5,004 | **657** / 3,670 |
| append to persisted, leader | 7,171 / 17,323 | 5,493 / 13,531 | 1,727 / 3,355 | 183 / 1,585 |
| append to persisted, followers | 11,577–12,627 | 10,284–14,500 | 1,717–1,721 | 193–194 |

### Storage

On the SSD, `follower_to_reply` is 87 to 90% of a write's mean, and the followers' flush,
10.3 to 14.5 ms at p50, is most of it. The leader's own flush runs during the replication
round trip, and the commit waits for both: when the leader's sync finishes last, the wait shows
in `reply_to_apply`, whose p99 is 5.5 ms with the 1 ms wait. The [2026-11-27
report](../2026-11-27-apply-lag-on-real-disk/report-full.md) found the same drive contention:
three processes sync one drive, and `F_FULLFSYNC` flushes its whole cache.

### The flush batch wait

`raft-log`'s flush worker collects writes for up to `flush_batch_wait` after the first one, so
that concurrent appends share one sync. A single writer has no concurrent append, so each append
waits the full time. On the RAM disk every node's append took 1.72 ms to persist with the
default wait, 0.7 ms more than the wait itself, and 0.19 ms without it. The write's p50 fell
from 2,129 to 657 µs. On the SSD the wait cost 1.3 ms of a 12.6 ms p50 write.

With the wait at 0, persisting an append still took 190 µs at p50 on a RAM disk whose sync takes
28 µs. The rest is the hand-off to `raft-log`'s flush thread, the write, and the callback back to
RaftCore; this trace does not split it.

### Transport and client

The two HTTP exchanges with the client take 161 and 128 µs at p50, 40% of a write's mean with
the wait at 0:
Python's `http.client`, hyper, and JSON on both sides. The replication RPC adds 90 µs before the
follower's append, through `reqwest`, the follower's HTTP server, JSON decoding and the
follower's RaftCore. Part of `follower_to_reply` is the same path back.

### Openraft's scheduling

`leader_intake`, `replication_start`, `reply_to_apply` and `apply_to_response` are the hops
inside the leader that Openraft schedules: client message to append, append to replication RPC,
quorum answer to apply, apply to response. They take 10, 20, 18 and 8 µs at p50 on the RAM disk,
87 µs together on the mean, 8% of a write. `replication_start` includes RaftCore publishing the
submitted log at the end of its loop pass, the replication task waking, and its log read.

The SSD rows' non-storage hops are 1.6 to 3 times the RAM-disk rows'. Their writes arrive 50 ms
apart instead of 5 ms, so threads sleep longer between them; these runs do not separate that.

## What these numbers do not show

- **Separate hosts.** The trace needs one clock, so every process ran on one host, and the
  replication RPCs crossed loopback.
- **Other transports and clients.** A binary RPC and a compiled client would shrink the HTTP
  hops; this harness has neither, so #2604's 136 µs setup is not reproduced here.
- **Concurrent writers.** With more clients, the flush batch wait groups appends, and the hops
  queue behind each other.
- **Inside the flush path.** The 190 µs from a RAM-disk append to RaftCore handling its flush is
  one hop here.
- **Quiet-host numbers.** Other work ran on the host, and each row is a single run.

## Reproduce

From the repository root, with a RAM disk mounted at `/Volumes/wtram` for the RAM-disk rows
(`diskutil erasevolume HFS+ wtram $(hdiutil attach -nomount ram://2097152)`):

```sh
COMMON="--clients 1 --read-clients 0 --read-rate 0 --seconds 30 --warmup 5 --drain 5 \
  --history-every 1 --history-capacity 20000 --write-trace --build"
P=benchmarks/minimal/scripts
python3 $P/process_profile.py $COMMON --write-rate 20 --output /tmp/hops-ssd-wait1ms
python3 $P/process_profile.py $COMMON --write-rate 20 --wal-flush-batch-wait-us 0 --output /tmp/hops-ssd-wait0
python3 $P/process_profile.py $COMMON --write-rate 200 --output /Volumes/wtram/hops-ram-wait1ms
python3 $P/process_profile.py $COMMON --write-rate 200 --wal-flush-batch-wait-us 0 --output /Volumes/wtram/hops-ram-wait0
for run in /tmp/hops-ssd-wait1ms /tmp/hops-ssd-wait0 /Volumes/wtram/hops-ram-wait1ms /Volumes/wtram/hops-ram-wait0; do
  python3 $P/write_trace.py $run
done
```

Each node's `submitted_to_persisted` stage is in `report.json` under `runtime_stats`.
