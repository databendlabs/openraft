# Where a WAL append goes until RaftCore handles its flush

## Summary

- For #2639: the append-to-persisted interval of the [single-write hops
  report](../2026-12-07-single-write-hops/report-full.md), split on a Linux VM. Three
  `benchmarks/durable` WAL nodes, one paced client, logs on `/dev/shm`, `raft-log`'s flush batch
  wait at 0, `raft-log` 0.4.8 with `chunked-wal` 0.2.5, three rounds.
- An append took 98 to 122 µs at p50 on the leader, from RaftCore's submission to RaftCore
  handling its flush, and 149 to 178 µs on the mean. On `/dev/shm` the write and sync inside it
  take 5 µs and 0.3 µs.
- **The largest part is the hand-off to the flush worker thread.** From the flush request's
  enqueue to the start of its batch's write, `chunked-wal` measured 40 to 47 µs at p50 and 84 to
  111 µs on the mean: 59% of the leader's mean and 39% of a follower's. With the wait at 0 the
  worker does not wait for more requests, so this is the thread waking from its blocking receive. Its p99 is
  294 to 351 µs on every node.
- **The callback and RaftCore's side are next:** 43 to 48 µs on the leader's mean and 73 to
  83 µs on a follower's, by difference. These runs do not split the callback from RaftCore's
  wakeup.
- **`log-wal`'s `append()` takes 17 µs:** the store lock, encoding, and queuing the flush, 10% of
  the mean.
- A change, if any, belongs in the WAL worker's hand-off, not in RaftCore or the storage adapter.
  It is worth 50 to 100 µs per append, against a write of about 950 µs through this harness's HTTP
  client and transport.

## What was measured

The write trace of [#2637](https://github.com/databendlabs/openraft/issues/2637) gains three
inputs on every node, all opt-in with `--write-trace`:

| input | from | per |
| :-- | :-- | :-- |
| `append` span | `TracedLog`: the call to `RaftLogStorage::append()` and its return | append |
| `persisted` | Openraft's runtime stats: when RaftCore handled the flush of each log range | append |
| `wal_flush` | `chunked-wal`'s `FlushMetrics`, through `WalLogStore::flush_metrics()` | batch, aggregated |

`append()` returns once `log-wal` has queued the flush request, so the append span is
`submit_to_enqueued`, and `persisted` minus its end is `enqueued_to_persisted`. Both are matched to
each client write by log index, on every node. The runtime stats record Tokio instants, which the
node maps to the host clock through one pair of readings; it keeps 16,384 log ranges with the
trace on, enough for every write of a run.

`chunked-wal` reports, per batch, `queued_wait` (from each write request's enqueue to the start of
its batch's write), `write` and `sync`, as percentiles and sums since the log opened. Every batch
here but one held a single append: 7,004 to 7,007 batches per node for 7,004 to 7,008 requests,
one sync each. What the worker's means leave
of `enqueued_to_persisted` is the callback, the completion watch, and RaftCore waking and handling
it; it is a difference of means, not of per-append stamps.

## Method

- Host: an evot sandbox, Ubuntu 24.04, Linux 6.1, a KVM guest with 8 vCPUs (4 cores × 2 threads,
  Intel Xeon) and 15 GiB. The 1-minute load average was 0.4 to 1.4 during the runs.
- Build: this commit's harness, `nightly-2026-11-20`, release, `raft-log` 0.4.8 and `chunked-wal`
  0.2.5.
- Rows: one client, 200 writes/s paced, `--wal-flush-batch-wait-us 0`, logs on `/dev/shm`, 5 s
  warmup, 30 s measured. Three rounds, each a run with `--write-trace` and a run without, in that
  order. Every write in the window was traced: 6,000 per round, 18,000 appends over three nodes.
  Every append was matched.
- The worker metrics cover each node's whole run, warmup and drain included; the per-append
  stages cover the measured window.

## Results

Ranges over the three rounds; µs. Worker percentiles are `chunked-wal`'s, the highest of the
nodes in the role. Every table is in [`results/tables.md`](results/tables.md).

| stage | leader p50 | leader p99 | leader mean | follower p50 | follower p99 | follower mean |
| :-- | --: | --: | --: | --: | --: | --: |
| `submit_to_enqueued` | 16–17 | 22–43 | 17 | 17 | 41–43 | 18 |
| worker `queued_wait` | 40–47 | 294–344 | **84–111** | 31–33 | 341–351 | **66–77** |
| worker `write` | 5 | 16–20 | 5–6 | 4–5 | 13–15 | 5 |
| worker `sync` | 1 | 2–9 | 0.3 | 1 | 4–8 | 0.2 |
| callback and RaftCore, by difference | | | **43–48** | | | **73–83** |
| `enqueued_to_persisted` | 81–104 | 540–614 | 132–161 | 89–148 | 550–617 | 144–165 |
| **`submit_to_persisted`** | **98–122** | 556–631 | **149–178** | **107–167** | 568–635 | **162–183** |

Shares of the mean, each part the median over the rounds: on the leader, `submit_to_enqueued` 10%, `queued_wait` 59%,
write and sync 3%, the rest 26%; on a follower, 11%, 39%, 3% and 48%.

### The worker hand-off

With `flush_batch_wait` at 0, `chunked-wal` 0.2.5 drains the requests already queued and starts
the batch, so `queued_wait` holds no collection time: it is the worker thread waking from its
blocking receive, plus `try_recv()` and the bookkeeping before the write. It is the largest part
of the leader's append, and its p99, about 300 to 350 µs, sets most of the stage's tail on every
node. The write of one 300-byte append and its `fdatasync` on `/dev/shm` take about 6 µs together.

### The callback and RaftCore

After the sync, the worker calls each request's callback, which publishes the completion on
RaftCore's local I/O watch; RaftCore wakes, reads the watch and records the range as persisted.
That takes 43 to 48 µs on the leader's mean and 73 to 83 µs on a follower's. A follower's RaftCore
is also busy answering the leader's RPC at that point, which may be why its share is larger; these
runs do not show it.

### Overhead

The same row without the trace gave a client service time of 934, 960 and 984 µs on the mean, and
with it 960, 955 and 985 µs: differences of +26, −4 and +1 µs, within the round-to-round spread.
The p50 matched in two rounds and was two 33 µs buckets higher in the first; the p99 moved by at
most one 66 µs bucket.

### Against the earlier Linux run

The single-write report's Linux row with the wait at 0, on `chunked-wal` 0.2.4, persisted an append
in 99 µs at p50 on the leader and 143 to 161 µs on the followers. These rounds gave 98 to 122 and
107 to 167 µs: `chunked-wal` 0.2.5's change to a 0 wait does not change a lone writer's append.

## What these numbers do not show

- **The callback against RaftCore's wakeup.** Separating them needs a stamp where `log-wal`'s
  callback runs, on the worker thread; this harness adds none inside `log-wal` or `chunked-wal`.
- **Per-append worker stages.** `chunked-wal` reports per batch and in aggregate, so the worker
  rows are distributions beside the per-append ones, not their parts.
- **A real disk.** On a disk, the sync dominates the append, as the single-write report shows.
- **Concurrent writers.** With more appends per batch, the hand-off is shared by the batch.
- **Other hosts.** One KVM guest, whose neighbors on the physical host are unknown.

## Reproduce

On Linux, from the repository root:

```sh
P=benchmarks/minimal/scripts
for round in 1 2 3; do
  for trace in --write-trace ""; do
    python3 $P/process_profile.py --build --clients 1 --read-clients 0 --read-rate 0 --write-rate 200 \
      --seconds 30 --warmup 5 --drain 5 --history-every 1 --history-capacity 20000 \
      --wal-flush-batch-wait-us 0 $trace --output /dev/shm/flush-r$round${trace:+-trace}
  done
  python3 $P/write_trace.py /dev/shm/flush-r$round-trace
done
```

`write_trace.py` prints the hops of each write, then the append-to-persisted stages per role. The
build needs `pkg-config` and the OpenSSL headers (`libssl-dev` on Ubuntu).
