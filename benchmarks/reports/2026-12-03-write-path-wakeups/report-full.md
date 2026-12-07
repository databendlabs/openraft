# Write-path wakeups: I/O completion forwarding and the submitted-log broadcast

## Summary

- Two proposals claim that RaftCore's wakeups add latency to a write.
  [#2602](https://github.com/databendlabs/openraft/issues/2602) says the task that forwards log
  I/O completions to RaftCore adds up to 1 ms through a 1 µs batching sleep, plus a channel hop.
  [#2604](https://github.com/databendlabs/openraft/issues/2604) says deferring the broadcast that
  wakes replication after a log append slows single-client writes, and proposes broadcasting at
  once when nothing else is queued. Three local experiments and the existing switch
  `broadcast_submitted_on_append` were compared with `main` on seven write-path rows.
- Removing only the 1 µs sleep (#2602 "no-sleep") changed no row beyond noise; p99 with one client
  stayed at 49 to 50 µs without delays and 230 to 234 µs with 50 µs flushes. The 1 ms stall does
  not show in these runs.
- Reading the completion watch in RaftCore, without the forwarder task (#2602 "core-poll"), gave
  4.6% [+3.7%, +8.6%] more writes/s with one client and no delays, p50 26 → 25 µs, and 3.4%
  [+1.0%, +7.2%] more with 256 clients and no delays. With storage or network delays it changed
  writes/s by at most 0.3%. The hop costs about 1.6 µs per write, which matters only without I/O.
- The adaptive broadcast (#2604 "adaptive") changed no row beyond noise, including one client,
  whose p50 stayed at 26, 199 and 705 µs without delays, with fast storage and with LAN delays.
  The deferred broadcast already goes out at the end of the same RaftCore loop pass.
- Broadcasting on every append, `broadcast_submitted_on_append: true`, gave 5.2% more writes/s
  with 16 clients and LAN delays and 3.5% more at saturation with 1,024 clients, but 47% fewer
  with 256 clients and no delays, whose p99 rose from 283 to 1,671 µs, and a 56% higher p99 with
  256 clients and LAN delays. It did not help one client: with 50 µs flushes it was 0.5% slower,
  with a 3% higher p99.
- **Correction, 2026-12-06: the penalty of `true` is gone on later code.** Two reruns after
  #2634, which reads local I/O completions in RaftCore without the forwarder task, measured 26%
  and 28% *more* writes/s for `true` with 256 clients and no delays, with an unchanged p99; see
  [Later runs of `broadcast_submitted_on_append: true`](#later-runs-of-broadcast_submitted_on_append-true).
  The results above hold for the revision measured here, not for current code.

## What was measured

`benchmarks/minimal/scripts/write_path.py` compares variants, each a revision with an optional Raft
config override, on the same rows in paired, rotated rounds. Every revision is `bf897800`
(`ups/main` at `38c5e8f6` with #2624 and #2623 applied locally; its Openraft and benchmark code
equal `ups/main` at `8fac2639`) or one experiment on top of it, whose diff is in `results/`:

| variant | revision | change |
| :-- | :-- | :-- |
| main | `bf897800` | none; `broadcast_submitted_on_append` unset, which means `false` |
| broadcast | `bf897800` | `broadcast_submitted_on_append: true`: broadcast the submitted log I/O after every append |
| no-sleep | `54c33751`, [`no-sleep.diff`](results/no-sleep.diff) | `io_completion_forwarder` forwards each completion at once, without the sleep until 1 µs after the start of its loop iteration |
| core-poll | `d9bbc7cd`, [`core-poll.diff`](results/core-poll.diff) | no forwarder task: RaftCore waits on the I/O completion watch beside its notification channel, and reads a completion that arrived during a loop pass without waiting |
| adaptive | `264bf9e6`, [`adaptive.diff`](results/adaptive.diff) | with the switch unset, `run_append_entries()` broadcasts at once if no other append command is queued and `rx_api` holds no message |

The experiments are local commits for measurement, not proposed changes. "core-poll" no longer
orders a completion with the notifications sent before it, which a real change would have to
examine.

The rows, all with 3 members in one process:

| row | clients | writes | delays |
| :-- | --: | --: | :-- |
| 1-client/no-delay | 1 | 5,000 | none |
| 1-client/fast | 1 | 5,000 | 50 µs flush, 25 µs network each way |
| 1-client/lan | 1 | 5,000 | 20 µs append, 200 µs flush, 100 µs network each way |
| 16-client/lan | 16 | 32,000 | as lan |
| 256-client/no-delay | 256 | 102,400 | none |
| 256-client/lan | 256 | 102,400 | as lan |
| 1024-client/saturated | 1,024 | 262,144 | 250 µs append, 250 µs flush, 500 µs network each way |

The change of a variant is the median over rounds of its change against "main" in the same round,
with a 95% interval from a bootstrap over whole rounds; an interval that contains 0 means the two
cannot be told apart.

## Method

- Machine: Apple M3 Max (16 cores, 128 GiB), macOS 14.5, rustc 1.102.0-nightly (2026-11-19),
  release builds, Tokio runtime with 16 server threads and one client thread.
- 10 rounds, run `20261204-013036-9e5a249b`, 12 minutes. The 1-minute load average was 2.9 at the
  start and 3.5 at the end.

## Results

Every row is in [`results/tables.md`](results/tables.md).

| row | metric | main | no-sleep | core-poll | adaptive | broadcast |
| :-- | :-- | --: | --: | --: | --: | --: |
| 1-client/no-delay | writes/s | 36,414 | +0.3% [−4.9%, +3.6%] | +4.6% [+3.7%, +8.6%] | +1.6% [−3.5%, +4.3%] | −0.4% [−4.3%, +1.4%] |
| | p50 µs | 26 | +0.0% [−2.0%, +3.9%] | −6.3% [−7.8%, −5.4%] | −0.5% [−1.9%, +2.0%] | +0.0% [−1.0%, +2.0%] |
| 1-client/fast | writes/s | 5,016 | −0.1% [−0.6%, +0.7%] | +0.0% [−0.3%, +0.5%] | −0.1% [−0.5%, +0.3%] | −0.5% [−0.7%, −0.1%] |
| | p99 µs | 230 | +1.8% [−2.7%, +5.0%] | +1.8% [−2.7%, +3.6%] | +0.5% [−2.7%, +2.8%] | +3.1% [+0.9%, +8.0%] |
| 1-client/lan | writes/s | 1,413 | +0.1% [−0.1%, +1.2%] | +0.2% [−0.1%, +0.6%] | +0.2% [−0.1%, +0.4%] | +0.0% [−0.2%, +0.5%] |
| 16-client/lan | writes/s | 21,260 | +0.3% [−0.1%, +0.6%] | +0.0% [−0.3%, +0.3%] | −0.2% [−0.5%, +0.1%] | +5.2% [+4.8%, +5.9%] |
| | p50 µs | 754 | +0.0% [−1.1%, +1.1%] | +0.0% [−0.5%, +1.1%] | +0.0% [+0.0%, +0.5%] | −5.4% [−6.5%, −4.9%] |
| 256-client/no-delay | writes/s | 1,840,040 | +3.5% [−2.1%, +9.2%] | +3.4% [+1.0%, +7.2%] | −2.6% [−6.8%, +0.5%] | −47.2% [−49.9%, −42.1%] |
| | p99 µs | 283 | +3.0% [−45.1%, +14.4%] | −7.9% [−42.0%, +4.4%] | +5.6% [−41.0%, +91.8%] | +483.2% [+248.6%, +566.7%] |
| 256-client/lan | writes/s | 282,425 | −0.3% [−1.1%, +0.6%] | −0.3% [−0.7%, −0.0%] | −0.6% [−1.0%, +0.3%] | −0.1% [−1.2%, +1.4%] |
| | p99 µs | 1,090 | +0.0% [−3.7%, +3.1%] | +0.0% [−1.5%, +3.8%] | +1.5% [−1.5%, +3.7%] | +56.1% [+29.7%, +66.2%] |
| 1024-client/saturated | writes/s | 305,642 | +1.0% [−0.8%, +2.2%] | +0.5% [−0.9%, +3.0%] | +0.9% [−1.7%, +2.5%] | +3.5% [+2.6%, +5.5%] |
| | p99 µs | 4,047 | −1.6% [−6.7%, +0.8%] | −2.1% [−10.2%, +4.2%] | −2.4% [−8.2%, +0.0%] | −5.7% [−14.9%, −2.5%] |

Peak RSS differed by at most 1.4 MB between variants in every row.

### The forwarder's sleep (#2602)

The forwarder computes a deadline 1 µs ahead before it waits for a change, and sleeps until that
deadline only if the change was already there. A Tokio sleep rounds up to the next 1 ms tick, so
each such sleep can hold a completion for up to 1 ms. Removing the sleep changed no row, so these
workloads rarely or never find a completion already waiting when the forwarder starts its loop: one
client has one append in flight, and with more clients the forwarder's hop is short enough that
completions arrive after it is waiting again. A workload whose completions arrive faster than the
forwarder can hand them on might still hit it; these runs do not include one.

### The forwarder's hop (#2602)

Without the forwarder, a completion wakes RaftCore directly instead of waking the forwarder, which
then sends a notification that wakes RaftCore. With one client and no delays, a write took 1.6 µs
less at p50, 26 → 25 µs at the resolution of the histogram, and writes/s rose 4.6%; with 256
clients and no delays, writes/s rose 3.4%. Every row with a storage or network delay changed by
less than 1%: the hop is small next to any I/O.

### The submitted-log broadcast (#2604)

With the switch unset, `run_append_entries()` leaves the broadcast to `trigger_routine_actions()`,
which runs at the end of the same loop pass, after the queued client messages and notifications
are processed. The adaptive rule broadcasts at once only when nothing is queued, when the pass has only its
notifications left before that point, so it behaves as `main` in every row, one client
included.

Broadcasting on every append wakes replication on each sub-batch. That helps when a few clients
keep a short queue, 16 clients with LAN delays, and at saturation with 1,024 clients, where
replication can start on the first append of a pass. With 256 clients and no delays it wakes
replication for every few entries, and writes/s fall by half. With one client there is one append
per pass, so when the broadcast happens within the pass makes no difference.

The 256-client results of this paragraph do not hold on later code; see the next section.

### Later runs of `broadcast_submitted_on_append: true`

On 2026-12-06, two runs of the same seven rows compared `true` with `false` on `bcbb3d77`, `main`
after [#2634](https://github.com/databendlabs/openraft/pull/2634), plus an experiment that changes
only the unset switch and so leaves `true` and `false` as they are on `main`. Each run had 10
paired, rotated rounds on the same machine, with a 1-minute load average of 4.1 to 7.7. The results
are in [#2604's comment](https://github.com/databendlabs/openraft/issues/2604#issuecomment-7460374539);
the change of `true` against `false`:

| row | metric | this report | 2026-12-06, first run | 2026-12-06, second run |
| :-- | :-- | --: | --: | --: |
| 16-client/lan | writes/s | +5.2% [+4.8%, +5.9%] | +5.5% [+4.6%, +6.0%] | +5.2% [+1.7%, +5.9%] |
| 256-client/no-delay | writes/s | −47.2% [−49.9%, −42.1%] | +28.2% [+22.9%, +34.2%] | +26.2% [+24.0%, +29.2%] |
| | p99 µs | +483.2% [+248.6%, +566.7%] | −0.0% [−7.7%, +7.9%] | +2.5% [−7.2%, +13.6%] |
| 256-client/lan | p99 µs | +56.1% [+29.7%, +66.2%] | +1.5% [+0.0%, +9.2%] | +3.1% [−2.1%, +6.3%] |
| 1024-client/saturated | writes/s | +3.5% [+2.6%, +5.5%] | +1.6% [+1.2%, +2.6%] | +6.1% [+4.1%, +10.1%] |

Since #2634, a local I/O completion no longer arrives as a notification, which is the likely
reason the penalty is gone; no run isolated it. The second run also measured CPU per write: `true`
used 85% to 468% more in the rows with several clients and network delays, and 18% more with 256
clients and no delays. The doc comment of `Config::broadcast_submitted_on_append` describes this
trade since #2636.

## What these numbers do not show

- Separate processes and real sockets. All nodes share one process and one Tokio runtime, and
  network delays are sleeps on a blocking-pool thread. #2604's 136 µs single-client p50 was
  measured across processes; these runs show that the broadcast's timing within a loop pass does
  not set it, not what does.
- Runtimes other than Tokio, whose timers may round differently.
- How often the forwarder's sleep runs. Counting the sleeps would show whether a workload exists
  where it matters.
- Many Raft groups in one process, where #2602 also counts one forwarder task per group.

## Reproduce

From the repository root, commit each experiment on top of the current revision, then compare
them:

```sh
R=benchmarks/reports/2026-12-03-write-path-wakeups/results
base=$(git rev-parse HEAD)
for v in no-sleep core-poll adaptive; do
  git worktree add --detach /tmp/exp-$v $base
  (cd /tmp/exp-$v && git apply -p0 "$OLDPWD/$R/$v.diff" && git commit -qam "exp: $v")
done
python3 benchmarks/minimal/scripts/write_path.py --runs 10 \
  --variant main=$base \
  --variant "broadcast=$base@{\"broadcast_submitted_on_append\":true}" \
  --variant no-sleep=$(git -C /tmp/exp-no-sleep rev-parse HEAD) \
  --variant core-poll=$(git -C /tmp/exp-core-poll rev-parse HEAD) \
  --variant adaptive=$(git -C /tmp/exp-adaptive rev-parse HEAD)
python3 benchmarks/minimal/scripts/summarize_run.py ~/.cache/openraft-bench/runs/<run-id>
```
