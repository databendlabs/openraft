# Background apply I/O with the current `apply()` API

## Summary

- [#2351](https://github.com/databendlabs/openraft/issues/2351) asks whether a state machine can
  already overlap the I/O of successive `apply()` calls, before Openraft adds an API for the
  worker to track asynchronous apply completion
  ([#2348](https://github.com/databendlabs/openraft/issues/2348)). It can.
  `benchmarks/minimal`'s `--apply-background-io N` publishes a call's entries, hands its I/O and
  its client responses to a background task, and returns once fewer than N tasks are pending.
  Responses still go out in log order. It needs no change to Openraft.
- At saturation, with 256 clients and 500, 1,000 or 2,000 µs of I/O per call, 4 pending tasks give
  62 to 65% more writes/s than waiting inside `apply()`, with a 43 to 47% lower p50 and a 30 to 31%
  lower p99. 2 pending tasks give 9 to 13% more writes/s and a 23 to 24% lower p99.
- 1 pending task is worse than waiting: 33% fewer writes/s and a 48 to 51% higher p50 in every
  saturated row with I/O. `apply()` takes its batch, then waits for the previous task, so the
  batch's entries wait for two I/O delays instead of one.
- A cost per entry, paid inside `apply()`, does not overlap: 10 µs per entry alone gives the same
  writes/s in every mode. With 500 µs of I/O as well, background I/O gives 37% more writes/s and a
  28% lower p50 at every limit, because the I/O of one batch overlaps the entry work of the next.
- With one client nothing can overlap. Background I/O costs 0.3 to 4.3% of writes/s and 1 to 4% of
  p50, the cost of handing each call to a task.
- At a paced 50,000 writes/s with 500 µs of I/O, every mode keeps up and p50 differs by at most
  2.2%. With 10 µs per entry as well, waiting cannot keep up, 48,620 writes/s with a p50 of 28 ms,
  while every background mode serves the offered load with a p50 of 2.8 ms.
- Peak memory is 21 to 25 MB in every mode of every 256-client row. At most 256 entries were
  pending, the number of clients.

## What was measured

`benchmarks/minimal/scripts/background_io.py` runs four modes of one build of `benchmarks/minimal`
(`bf897800`: `ups/main` at `38c5e8f6` with #2624 and #2623 applied locally; its Openraft and
benchmark code equal `ups/main` at `8fac2639`):

- **wait**: the bench's default. `apply()` applies its entries under the state-machine lock, then
  pays the I/O delay (`--apply-io-delay-us`) and the entry delay (`--apply-entry-delay-us` times
  its entries) as one sleep, and sends its responses.
- **bg-1, bg-2, bg-4**: `--apply-background-io` 1, 2 or 4. `apply()` applies its entries and pays
  the entry delay under the lock, releases the lock, which publishes the entries, waits for a free
  slot, then hands the I/O delay and the responses to a task and returns. A task sends its
  responses only after every earlier task has sent its own.

The README section "Background apply I/O" of `benchmarks/minimal` describes the mode's bound,
order, snapshot, recovery and failure assumptions. Every run uses 3 members, no network, append
or flush delay, and `--measure-apply`, which reports the leader's `apply()` calls and entries per
call. The rows:

| row | clients | writes | I/O µs per call | µs per entry | arrival |
| :-- | --: | --: | --: | --: | :-- |
| 1-client/io=500 | 1 | 2,000 | 500 | 0 | closed loop |
| 1-client/io=500/entry=10 | 1 | 2,000 | 500 | 10 | closed loop |
| paced-50k/io=500 | 256 | 102,400 | 500 | 0 | 50,000 writes/s |
| paced-50k/io=500/entry=10 | 256 | 102,400 | 500 | 10 | 50,000 writes/s |
| saturated/io=500, 1000, 2000 | 256 | 102,400 | 500, 1,000, 2,000 | 0 | closed loop |
| saturated/io=500/entry=10 | 256 | 102,400 | 500 | 10 | closed loop |
| saturated/entry=10 | 256 | 102,400 | 0 | 10 | closed loop |

Each round runs every mode of a row back to back, in an order that rotates between rounds. The
change of a mode is the median over rounds of its change against "wait" in the same round, with a
95% interval from a bootstrap over whole rounds; an interval that contains 0 means the two modes
cannot be told apart.

## Method

- Machine: Apple M3 Max (16 cores, 128 GiB), macOS 14.5, rustc 1.102.0-nightly (2026-11-19),
  release build.
- 10 rounds, run `20261204-011713-8c4906bf`, 13 minutes. The 1-minute load average was 8.3 at the
  start and 3.3 at the end.

## Results

Every metric of every row is in [`results/tables.md`](results/tables.md).

### Saturated, I/O per call

| I/O µs | mode | writes/s | change | p50 µs | p99 µs | `apply()` calls | entries/call p50 | mean pending |
| --: | :-- | --: | --: | --: | --: | --: | --: | --: |
| 500 | wait | 161,768 | | 1,573 | 2,245 | 807 | 124 | |
| 500 | bg-1 | 108,717 | −32.8% [−33.2%, −32.5%] | 2,359 | 2,818 | 1,204 | 84 | 1.00 |
| 500 | bg-2 | 183,445 | +13.4% [+10.8%, +15.6%] | 1,556 | 1,753 | 1,392 | 69 | 1.83 |
| 500 | bg-4 | 266,560 | +64.7% [+63.5%, +67.8%] | 893 | 1,565 | 1,576 | 54 | 3.03 |
| 1,000 | wait | 83,115 | | 3,080 | 4,555 | 808 | 127 | |
| 1,000 | bg-1 | 55,889 | −32.7% [−33.1%, −32.3%] | 4,653 | 5,669 | 1,204 | 87 | 1.00 |
| 1,000 | bg-2 | 91,329 | +10.4% [+9.1%, +11.2%] | 3,080 | 3,572 | 1,452 | 66 | 1.84 |
| 1,000 | bg-4 | 136,132 | +63.4% [+62.5%, +66.7%] | 1,688 | 3,113 | 1,644 | 52 | 3.04 |
| 2,000 | wait | 43,165 | | 6,095 | 8,847 | 806 | 124 | |
| 2,000 | bg-1 | 28,998 | −32.6% [−33.5%, −32.4%] | 9,044 | 10,879 | 1,202 | 88 | 1.00 |
| 2,000 | bg-2 | 47,127 | +8.8% [+7.8%, +11.9%] | 6,029 | 6,488 | 1,461 | 66 | 1.83 |
| 2,000 | bg-4 | 69,927 | +61.9% [+59.3%, +66.1%] | 3,211 | 6,095 | 1,716 | 51 | 3.20 |

"mean pending" is the number of tasks pending when a task started, itself included, averaged
over the run; with 4 slots it stays near 3, so the I/O of about three calls overlaps.

The 256 clients each wait for a response before they write again, so writes/s is 256 divided by
the latency of a write. With one slot, a call returns as soon as its task starts, and Openraft
calls `apply()` again at once with the entries committed since. That call publishes them, then
waits for the slot, so its entries wait for the previous task's I/O and then their own. In wait
mode, the entries that arrive during a call's I/O are applied by the next call, which waits only
for its own I/O. With two slots the next task starts at once, and with four the I/O of three
calls overlaps, so each entry waits for about one I/O delay however fast calls arrive, while
calls get smaller: 54 entries at p50 against 124.

### Cost per entry

| row | wait writes/s | background writes/s, bg-1 to bg-4 | change | wait p50 µs | background p50 µs |
| :-- | --: | --: | --: | --: | --: |
| saturated/entry=10 | 66,807 | 66,953 to 67,037 | −0.0% to +0.3% | 3,932 | 3,899 |
| saturated/io=500/entry=10 | 48,629 | 66,855 to 67,110 | +37.2% to +37.6% | 5,439 | 3,899 |

The entry delay stays inside `apply()`, under the state-machine lock, because it stands for work
the state machine does before it can publish: 10 µs per entry caps every mode at about 100,000
entries/s, and the 256 clients reach 67,000. With 500 µs of I/O on top, waiting pays both in
sequence; a background task pays the I/O while the next call does its entry work, so every limit
reaches the entry-only rate.

### One client and paced load

With one client, one write is in flight, so there is never a second call to overlap. Background
I/O changes writes/s by −0.6% to −0.3% with 500 µs of I/O, and by −4.3% to −3.5% with 10 µs per
entry as well, where p50 rises from 848 to 877 or 885 µs: one more task to wake per write.

At 50,000 writes/s with 500 µs of I/O, every mode serves the offered load; background I/O lowers
p50 by 0.9 to 2.2%, from 1,835 µs. With 10 µs per entry as well, a waiting call costs
500 µs + 10 µs × its entries, and waiting tops out at 48,620 writes/s: the queue grows for the
whole run, p50 is 28,180 µs and p99 59,507 µs. Every background mode keeps up, with a p50 of 2,818
to 2,851 µs and a p99 of 4,653 to 4,686 µs.

## What these numbers mean for #2348

- The current API already lets a state machine overlap the I/O of successive `apply()` calls: it
  publishes, starts the I/O, and returns, holding the client responses until the I/O is done. The
  bench's version, `src/store/background_io.rs`, bounds the pending tasks, sends the responses of
  successive calls in log order, and makes the next `apply()` fail after a failed task, in about
  130 lines of store code.
- A store that does this should allow at least two pending batches: with one, it is slower than
  waiting inside `apply()`.
- What it cannot do through the API: report a failure if no later `apply()` call arrives, or tell
  Openraft that a batch's effects are durable. Openraft counts a batch as applied when `apply()`
  returns, before its I/O finishes, so a store that recovers from its own durable state must still
  be able to replay the committed logs of the batches whose I/O did not finish.
- These runs found no workload where a store must accept the next batch before it can publish the
  previous one, which is the case #2348 says a new API would serve, such as an update that must
  fetch an object before computing its new value.

## What these numbers do not show

- A real store. The I/O is a sleep on a blocking-pool thread, independent between tasks; a disk
  that serializes fsyncs, or a group commit, would overlap less.
- Crash recovery. The bench keeps everything in memory, so it does not test that the committed logs
  of a batch whose I/O did not finish are replayed.
- Followers. Each node runs the same mode, but only the leader's calls and tasks are reported.
- Networked clusters. All three nodes share one process and one runtime, with no network delay.

## Reproduce

From the repository root, on `ups/main` at `8fac2639` or later, which has `--apply-background-io` (#2623):

```sh
python3 benchmarks/minimal/scripts/background_io.py --runs 10
python3 benchmarks/minimal/scripts/summarize_run.py ~/.cache/openraft-bench/runs/<run-id> \
  "writes/s" "write p50 ns" "write p99 ns" "node 0 apply calls" "node 0 entries/apply p50" \
  "node 0 background I/O mean pending" "node 0 background I/O max pending" \
  "node 0 background I/O max pending entries"
```

One row by hand:

```sh
cargo build --release --manifest-path benchmarks/minimal/Cargo.toml --bin bench
benchmarks/minimal/target/release/bench --latency -c 256 -n 102400 --apply-io-delay-us 500 \
  --apply-background-io 4 --measure-apply
```
