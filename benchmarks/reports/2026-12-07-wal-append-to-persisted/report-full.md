# Where a WAL append goes until RaftCore handles its flush

## Summary

- For #2639: the append-to-persisted interval of the [single-write hops
  report](../2026-12-07-single-write-hops/report-full.md), split on a Linux VM. Three
  `benchmarks/durable` WAL nodes, one paced client, logs on `/dev/shm`, `raft-log`'s flush batch
  wait at 0, `raft-log` 0.4.8 with `chunked-wal` 0.2.5. Two sets of three rounds; the second also
  stamps each append's flush callback.
- An append took 98 to 170 µs at p50 on the leader, from RaftCore's submission to RaftCore
  handling its flush, and 149 to 185 µs on the mean. On `/dev/shm` the write and sync inside it
  take 5 µs and 0.3 µs.
- In the second set, the leader's mean append splits into `log-wal`'s `append()`, 16 µs (10%);
  the flush worker up to the callback, 98 µs (58%); and the callback until RaftCore handles it,
  55 µs (32%). On a follower the shares are 10%, 38% and 52%.
- **Both large parts are a thread waking up.** On the leader, the flush worker waits 48 to 78 µs
  at p50 from the request's enqueue to its batch's write, and the callback reaches RaftCore in 43
  to 48 µs at p50; 31 µs and 49 to 55 µs on a follower.
  On the same VM, a thread blocked on a `std::sync::mpsc` channel, as the flush worker is, woke
  156 µs at p50 after a send, and 1.8 µs when a lowest-priority busy loop kept every vCPU from
  going idle.
- **With idle vCPUs kept busy, an append took 27 µs at p50 on the leader and a write 517 µs,**
  against 119 to 170 µs and 895 to 958 µs. Every hop that crosses a thread or a process shrank.
  The largest remaining cost is the VM waking an idle vCPU, which every hand-off of a lone write
  pays, not code in Openraft, `log-wal` or `chunked-wal`.
- A flush worker that polled instead of blocking would avoid its own wake-up only by polling
  through the whole gap between appends, 5 ms here: a busy core per log.
- The trace, with the new stamp, changed the client's mean service time by −3 to +23 µs, within
  the round-to-round spread.

## What was measured

The write trace of [#2637](https://github.com/databendlabs/openraft/issues/2637) gains four
inputs on every node, all opt-in with `--write-trace`:

| input | from | per |
| :-- | :-- | :-- |
| `append` span | `TracedLog`: the call to `RaftLogStorage::append()` and its return | append |
| `flushed` | `log-wal`'s `FlushObserver`: the flush worker thread, just before it reports an append's flush | append; second set only |
| `persisted` | Openraft's runtime stats: when RaftCore handled the flush of each log range | append |
| `wal_flush` | `chunked-wal`'s `FlushMetrics`, through `WalLogStore::flush_metrics()` | batch, aggregated |

`append()` returns once `log-wal` has queued the flush request, so the append span is
`submit_to_enqueued`. From its end, `enqueued_to_flushed` runs to the `flushed` stamp, and
`flushed_to_persisted` from there to `persisted`; the first set, without the stamp, has only their
sum, `enqueued_to_persisted`. Every stamp is matched to each client write by log index, on every
node. The runtime stats record Tokio instants, which the node maps to the host clock through one
pair of readings; it keeps 16,384 log ranges with the trace on, enough for every write of a run.

`chunked-wal` reports, per batch, `queued_wait` (from each write request's enqueue to the start of
its batch's write), `write` and `sync`, as percentiles and sums since the log opened. Every batch
here but one held a single append: 7,004 to 7,008 batches per node for 7,004 to 7,008 requests,
one sync each. `queued_wait` starts at the send inside `append()`, a few µs before the append span
ends, so the worker's stages add up to slightly more than `enqueued_to_flushed`.

A flush can finish before `append()` returns, which makes `enqueued_to_flushed` negative. That
happened for 0 to 2 of each round's 6,000 leader appends and for 26 to 63 of its 12,000 follower
appends; those appends are kept.

## Method

- Host: an evot sandbox, Ubuntu 24.04, Linux 6.1, a KVM guest with 8 vCPUs (4 cores × 2 threads,
  Intel Xeon) and 15 GiB. The 1-minute load average was 0.4 to 1.4 during the rounds.
- Build: the harness of each set's commit, `nightly-2026-11-20`, release, `raft-log` 0.4.8 and
  `chunked-wal` 0.2.5.
- Rows: one client, 200 writes/s paced, `--wal-flush-batch-wait-us 0`, logs on `/dev/shm`, 5 s
  warmup, 30 s measured. Each set has three rounds, each a run with `--write-trace` and a run
  without, in that order. Every write in the window was traced: 6,000 per round, 18,000 appends
  over three nodes. Every append was matched.
- After the second set, one more traced run of the same row ran beside eight `nice -n 19` busy
  loops, one per vCPU, so that no vCPU went idle; the load average rose to 5.5 during it.
- [`results/wakeup_bench.rs`](results/wakeup_bench.rs) times the hand-off alone: a thread sends
  an `Instant` on a `std::sync::mpsc::sync_channel` every 5 ms, 6,000 times, and the receiving
  thread records how long after the send it ran. It blocks in `recv()`, as `chunked-wal`'s worker
  does, or polls `try_recv()` without sleeping.
- The worker metrics cover each node's whole run, warmup and drain included; the per-append
  stages cover the measured window.

## Results

Ranges over the three rounds of each set; µs. Worker percentiles are `chunked-wal`'s, the highest
of the nodes in the role. Every table is in [`results/tables.md`](results/tables.md).

Second set, with the `flushed` stamp:

| stage | leader p50 | leader p99 | leader mean | follower p50 | follower p99 | follower mean |
| :-- | --: | --: | --: | --: | --: | --: |
| `submit_to_enqueued` | 16 | 30–41 | 16 | 17 | 41–43 | 17–18 |
| `enqueued_to_flushed` | 48–109 | 297–309 | **97–111** | 27 | 315–331 | **63–68** |
| worker `queued_wait` | 48–78 | 295–310 | 98–111 | 31 | 316–334 | 66–71 |
| worker `write` | 5 | 13–25 | 5–6 | 4 | 12–22 | 5 |
| worker `sync` | 1 | 9–28 | 0.1–0.2 | 1 | 20–25 | 0.1–0.2 |
| `flushed_to_persisted` | 43–48 | 294–309 | **52–58** | 49–55 | 327–355 | **89–96** |
| **`submit_to_persisted`** | **119–170** | 525–531 | **165–185** | **129–171** | 522–550 | **170–181** |

First set, without the stamp:

| stage | leader p50 | leader p99 | leader mean | follower p50 | follower p99 | follower mean |
| :-- | --: | --: | --: | --: | --: | --: |
| `submit_to_enqueued` | 16–17 | 22–43 | 17 | 17 | 41–43 | 18 |
| worker `queued_wait` | 40–47 | 294–344 | 84–111 | 31–33 | 341–351 | 66–77 |
| worker `write` | 5 | 16–20 | 5–6 | 4–5 | 13–15 | 5 |
| worker `sync` | 1 | 2–9 | 0.3 | 1 | 4–8 | 0.2 |
| callback and RaftCore, by difference | | | 43–48 | | | 73–83 |
| `enqueued_to_persisted` | 81–104 | 540–614 | 132–161 | 89–148 | 550–617 | 144–165 |
| **`submit_to_persisted`** | **98–122** | 556–631 | **149–178** | **107–167** | 568–635 | **162–183** |

Shares of the second set's mean, each part the median over the rounds: on the leader,
`submit_to_enqueued` 10%, `enqueued_to_flushed` 58%, `flushed_to_persisted` 32%; on a follower,
10%, 38% and 52%.

### The worker hand-off

With `flush_batch_wait` at 0, `chunked-wal` 0.2.5 drains the requests already queued and starts
the batch, so `queued_wait` holds no collection time: it is the worker thread waking from its
blocking receive, plus `try_recv()` and the bookkeeping before the write. Its p99, about 300 to
350 µs, sets most of the stage's tail on every node. The write of one 300-byte append and its
`fdatasync` on `/dev/shm` take about 6 µs together.

### The callback and RaftCore

After the sync, the worker calls each request's callback, which publishes the completion on
RaftCore's local I/O watch; RaftCore wakes, reads the watch and records the range as persisted.
Measured per append, that took 43 to 48 µs at p50 and 52 to 58 µs on the mean on the leader, and
49 to 55 µs and 89 to 96 µs on a follower. The first set's differences of means, 43 to 48 and 73
to 83 µs, were close. With every vCPU kept busy, below, the stage took 2.9 µs at p50 on the leader
and 3.3 µs on a follower. That bounds the callback's publication and RaftCore's handling together,
so nearly all of the 43 to 55 µs is RaftCore's wake-up. A follower's RaftCore is also answering
the leader's RPC at that point, which may be why its mean is larger; these runs do not show it.

### Idle vCPUs

The wake-up benchmark on the same VM, µs:

| receiver | p50 | p90 | p99 | mean |
| :-- | --: | --: | --: | --: |
| blocks in `recv()` | 156.2 | 229.1 | 305.6 | 150.1 |
| polls `try_recv()` | 0.8 | 0.9 | 1.0 | 0.8 |
| blocks in `recv()`, every vCPU busy | 1.8 | 2.0 | 2.4 | 1.8 |

A thread that blocks gives up its vCPU, which goes idle when nothing else runs; a send must then
wake the vCPU before the thread can run. With every vCPU busy, the woken thread preempts a
lowest-priority loop instead, and the hand-off costs 1.8 µs. The benchmark's 156 µs is more than
the flush worker's 31 to 78 µs, likely because the benchmark leaves the VM idler than three nodes
and a client do.

The traced run beside the busy loops, against the second set's ranges, µs:

| stage or hop | p50 | p50, busy vCPUs | mean | mean, busy vCPUs |
| :-- | --: | --: | --: | --: |
| leader `enqueued_to_flushed` | 48–109 | 4.1 | 97–111 | 13.3 |
| leader `flushed_to_persisted` | 43–48 | 2.9 | 52–58 | 31.5 |
| leader `submit_to_persisted` | 119–170 | 26.8 | 165–185 | 60.7 |
| follower `submit_to_persisted` | 129–171 | 18.3 | 170–181 | 24.9 |
| `client_to_leader` | 209–260 | 100.3 | 220–229 | 86.8 |
| `rpc_to_follower` | 125–130 | 58.4 | 159–173 | 63.9 |
| `follower_to_reply` | 186–223 | 57.5 | 241–261 | 61.0 |
| `leader_to_client` | 141–142 | 154.0 | 162–169 | 116.0 |
| **write, total** | **895–958** | **516.7** | **924–978** | **440.8** |

Most hops shrank, most of all those that wait for another thread or process to wake: the
follower's RPC, the flush worker, the callback to RaftCore, and the client's request reaching the
leader. `replication_start` stayed at 33 to 35 µs at p50, `leader_to_client` at 141 to 154 µs, and
`apply_to_response` grew from 22 to 53 µs at p50; these runs do not show why. The busy loops take
CPU time from the benchmark whenever they run, so the busy run measures how much the wake-ups
cost, not a setting to deploy.

### What it means for the WAL worker, the storage adapter and RaftCore

A flush worker that polled instead of blocking would skip its wake-up only while it polls: for a
lone writer at 200 writes/s, through the whole 5 ms between appends, a busy core per log. A
bounded poll shorter than that gap would not catch the next append. RaftCore's wake-up after the
callback is the same cost on the other side, and the storage adapter's own work, `log-wal`'s
`append()`, is 16 µs. Each wake-up is one of several in a write, and the VM, not the code of
`chunked-wal`, `log-wal` or RaftCore, sets its cost. None of these numbers calls for a change in
them.

### Overhead

The same row without the trace gave a client service time of 935, 934 and 963 µs on the mean in
the second set, and with it 958, 931 and 986 µs: differences of +23, −3 and +23 µs, within the
29 µs spread of the untraced rounds. The first set, without the `flushed` stamp, gave +26, −4 and
+1 µs. The p50 moved by at most one 33 µs bucket in the second set and two in the first, and the
p99 by at most two 66 µs buckets.

### Against the earlier Linux run

The single-write report's Linux row with the wait at 0, on `chunked-wal` 0.2.4, persisted an append
in 99 µs at p50 on the leader and 143 to 161 µs on the followers. These rounds gave 98 to 170 and
107 to 171 µs: `chunked-wal` 0.2.5's change to a 0 wait does not change a lone writer's append.

## What these numbers do not show

- **Per-append worker stages.** `chunked-wal` reports per batch and in aggregate, so the worker
  rows are distributions beside the per-append ones, not their parts.
- **Bare metal.** An idle core may wake faster than an idle vCPU; these runs use one KVM guest,
  whose neighbors on the physical host are unknown.
- **The busy-vCPU run is one run.** It ran once, after the second set.
- **A real disk.** On a disk, the sync dominates the append, as the single-write report shows.
- **Concurrent writers.** With more appends per batch, one wake-up serves the whole batch, and a
  busier process leaves fewer vCPUs idle.

## Reproduce

On Linux, from the repository root:

```sh
P=benchmarks/minimal/scripts
ROW="--clients 1 --read-clients 0 --read-rate 0 --write-rate 200 --seconds 30 --warmup 5 --drain 5 \
  --history-every 1 --history-capacity 20000 --wal-flush-batch-wait-us 0"
for round in 1 2 3; do
  for trace in --write-trace ""; do
    python3 $P/process_profile.py --build $ROW $trace --output /dev/shm/flush-r$round${trace:+-trace}
  done
  python3 $P/write_trace.py /dev/shm/flush-r$round-trace
done

# The same row with every vCPU kept busy.
for i in $(seq "$(nproc)"); do nice -n 19 sh -c 'while :; do :; done' & done
python3 $P/process_profile.py --build $ROW --write-trace --output /dev/shm/flush-busy
kill $(jobs -p)
python3 $P/write_trace.py /dev/shm/flush-busy

# The wake-up benchmark: block, poll, then block with every vCPU busy.
R=benchmarks/reports/2026-12-07-wal-append-to-persisted/results
rustc -O --edition 2021 $R/wakeup_bench.rs -o /tmp/wakeup-bench
/tmp/wakeup-bench block 5000 6000
/tmp/wakeup-bench spin 5000 6000
for i in $(seq "$(nproc)"); do nice -n 19 sh -c 'while :; do :; done' & done
/tmp/wakeup-bench block 5000 6000
kill $(jobs -p)
```

`write_trace.py` prints the hops of each write, then the append-to-persisted stages per role. The
build needs `pkg-config` and the OpenSSL headers (`libssl-dev` on Ubuntu).
