# What a bounded spin before parking saves a single write

For #2649, on a Linux VM and a Mac. The bare-metal Linux runs follow in a later commit.

## Summary

- For #2649: a wake-up benchmark whose receiver polls for a bounded window after each message
  before it blocks, on a Linux VM and a Mac; and a local experiment in which RaftCore polls its
  inputs for 50, 100 or 200 µs before parking, on three `benchmarks/durable` WAL nodes with one
  paced client on the VM.
- **A spin window helps only a message that arrives after the receiver woke and inside the
  window.** On the VM a thread blocked in `recv()` woke 157 to 159 µs after a lone send at p50.
  The second message of a burst, 50 to 200 µs later, arrived in 0.4 to 0.5 µs when the window
  covered the gap, against 13 to 97 µs without one. A message sent while the receiver was still
  waking for the previous one, 5 or 20 µs later, waited for that wake-up whatever the window.
- **A window costs its length in CPU per message, idle or not.** A lone message every 5 ms gained
  nothing from any window up to 200 µs; the receiver's CPU per message rose from 21 to 122 µs
  with a 100 µs window and 220 µs with 200.
- **Spinning RaftCore alone does not speed up a write.** Its p50 stayed at 678 to 708 µs with
  every window. The followers' RaftCore now caught its flush callback while spinning, 5 µs
  instead of 29 to 32, and the write's mean fell by 3 to 34 µs and its p99 by up to 23%; the
  CPU per write rose from 1.8 ms to 2.4, 2.8 and 3.5 ms. Keeping every vCPU busy instead halved
  the write, to 372 to 401 µs, because every hand-off of a write got fast, not one.
- **For Tokio, a spin inside one task is not worth it; for #2609, the runtime-wide window that
  #2652 added to `CompioRuntime` is the form that pays**, as its own reports show, while the
  messages of a write follow each other within the window.

## What was measured

### The wake-up benchmark

[`results/wakeup_bench.rs`](results/wakeup_bench.rs) extends the [WAL append report's
one](../2026-12-07-wal-append-to-persisted/results/wakeup_bench.rs). A sender thread sends a
burst of messages on a `std::sync::mpsc::sync_channel` every 5 ms; the receiver thread polls
`try_recv()` for `SPIN_US` after each message it receives, then blocks in `recv()`. A burst has
one message, or three, `GAP_US` apart, like the hops of one write that reach one thread. The
first message of a burst follows a gap of about 5 ms, the later ones a gap of `GAP_US`; their
latencies, from the send until the receiver runs, are reported apart, with the receiver's CPU
time per message. The sender sleeps until 1 ms before each send and spins the rest, so it sends
on time and runs when it sends, as RaftCore does.

Each cell is one run of 2,000 bursts. Windows of 0, 10, 50, 100 and 200 µs and gaps of 5, 20,
50, 100 and 200 µs; `inf` never blocks. A last set ran with window 0 beside one `nice -n 19` busy
loop per CPU.

### The RaftCore experiment

The patch in [`results/raft-core-spin.diff`](results/raft-core-spin.diff), not for merging, makes
RaftCore poll its five inputs with `now_or_never()` for `OPENRAFT_EXP_SPIN_US` before it awaits
them, yielding to the runtime between polls, so that the tasks queued behind it still run. The
WAL nodes of #2676, with each node's CPU time per write from #2678, ran the `/dev/shm` row of
the [WAL append report](../2026-12-07-wal-append-to-persisted/report-full.md): one client, 200
writes/s, `raft-log`'s flush batch wait at 0, `--write-trace`, 30 s measured. Three rounds, each
with windows of 0, 50, 100 and 200 µs on every node, then window 0 beside the busy loops.

## Method

- **Linux VM:** an evot sandbox, Ubuntu 24.04, Linux 6.1, a KVM guest with 8 vCPUs (Intel Xeon)
  and 16 GiB; no `cpuidle` driver, so no guest halt polling, `menu` governor. Load 0.0 to 0.8
  during the wake-up runs, 0.3 to 1.9 during the experiment, except the window-0 runs that
  followed a run with busy loops, which started at up to 5.1.
- **Mac:** Apple M1 Max, macOS 13.2.1, 16 cores; other applications ran, load 1.2 to 1.9.
- Build: `rustc -O --edition 2024` for the benchmark; the experiment on `cde63d9e` with #2678's
  commit and the patch, `nightly-2026-11-20`, release.

## Results

### Wake-up latency against the gap, Linux VM

p50 µs of the later messages of a burst, against the gap before them; the first message of each
burst, after a gap of about 5 ms, took 140 to 180 µs in 24 of the 30 cells and 25 to 90 µs in
the other six:

| window | 5 µs | 20 µs | 50 µs | 100 µs | 200 µs | receiver CPU per message, 3-message bursts |
| --: | --: | --: | --: | --: | --: | --: |
| 0 | 142 | 141 | 13 | 28 | 27 | 5–9 |
| 10 µs | 143 | 60 | 81 | 15 | 28 | 10–19 |
| 50 µs | 132 | 138 | 97 | 29 | 25 | 24–55 |
| 100 µs | 169 | 134 | **0.4** | **0.5** | 25 | 40–91 |
| 200 µs | 133 | 147 | 63 | **0.5** | **0.5** | 74–168 |
| never blocks | 0.4 | 0.4 | 0.4 | 0.4 | 0.4 | 1,667 |

A lone message every 5 ms, µs:

| window | p50 | p99 | receiver CPU per message |
| --: | --: | --: | --: |
| 0 | 159 | 295 | 21 |
| 10 µs | 158 | 254 | 36 |
| 50 µs | 159 | 304 | 70 |
| 100 µs | 153 | 215 | 122 |
| 200 µs | 162 | 273 | 220 |
| never blocks | 0.6 | 1.1 | 5,000 |
| 0, every vCPU busy | 2.4 | 3.3 | 1.2 |

Bold cells are those where the window outlasted the gap after the receiver had woken: the
receiver was still polling when the message came. With a gap of 5 or 20 µs, the second and third
messages were sent while the receiver was still waking for the first, about 150 µs; they waited
for the same wake-up, polled or not. Where the gap was 50 to 200 µs and the window shorter, the
receiver had blocked again. Two sets of the grid ran, the first without the 200 µs window, and a
cell can differ between them by up to 100 µs: window 100 µs with gap 50 µs took 103 µs in the
first set and 0.4 µs in the second, whose first messages of that cell happened to wake in 37 µs.
The rows of 5 and 20 µs gaps, and window 100 µs with gap 100 µs, agreed.

With every vCPU busy, a lone message took 2.4 µs, as the WAL append report found. The bursts
beside the busy loops behaved oddly, the first message waiting about twice the gap, and are left
out; they are in [`results/tables.md`](results/tables.md).

### Wake-up latency, Mac

A thread blocked in `recv()` woke 14 to 17 µs after a send at p50, against about 150 µs on the
VM. A 50 µs window caught the later messages of bursts 20 and 50 µs apart in 0.4 to 0.5 µs. With
windows of 100 and 200 µs, the later messages were also caught by polling, 88 to 100% of them,
yet took
8 to 11 µs at p50; these runs do not show why. The busy loops made the Mac's sender late by up
to 8 ms at p99, so that set says nothing.

### RaftCore polling before it parks

Ranges over the three rounds, µs; CPU is per write over the measured window, from #2678.

| | window 0 | 50 µs | 100 µs | 200 µs | window 0, busy vCPUs |
| :-- | --: | --: | --: | --: | --: |
| **write p50** | **684–706** | **678–697** | **692–708** | **683–700** | **372–401** |
| write mean | 758–783 | 739–763 | 755–767 | 739–749 | 380–412 |
| write p99 | 1,414–1,468 | 1,323–1,406 | 1,353–1,389 | 1,133–1,312 | 506–575 |
| `follower_to_reply` p50 | 145–157 | 125–137 | 124–127 | 123–134 | 65–77 |
| follower `flushed_to_persisted` p50 | 28.7–31.6 | 4.9–5.5 | 4.9–5.4 | 4.8–5.3 | 3.9–4.6 |
| leader `flushed_to_persisted` p50 | 29.7–30.2 | 30.4–32.0 | 32.0–33.6 | 20.5–23.3 | 5.1–6.7 |
| `reply_to_apply` p50 | 36.3–36.6 | 39.9–40.6 | 41.6–41.8 | 41.2–42.2 | 15.9–17.8 |
| `apply_to_response` p50 | 15.1–16.0 | 9.8–10.2 | 9.0–9.4 | 7.8–8.2 | 35.5–39.8 |
| `replication_start` p50 | 36.6–37.1 | 36.4–37.2 | 37.3–45.7 | 36.7–37.4 | 26.7–28.8 |
| **CPU per write, all** | **1,832–1,844** | **2,368–2,392** | **2,796–2,811** | **3,449–3,472** | 891–920 |
| CPU per write, leader | 787–800 | 1,045–1,058 | 1,225–1,245 | 1,452–1,467 | 360–383 |
| CPU per write, each follower | 343–353 | 472–485 | 592–597 | 807–815 | 133–160 |

Every write of every run was split. A follower's RaftCore waits for its own flush, which on
`/dev/shm` completes within any of the windows: it then took 5 µs instead of 29 to 32 µs to
handle the flush, and `follower_to_reply` fell by about 20 µs. The leader's RaftCore did the
same only with the 200 µs window; between submitting its append and the flush callback it also
handles other events, and the window starts again after each. `reply_to_apply` rose by 4 to 6 µs,
probably the spinning RaftCore's polls and yields; `apply_to_response` fell by 6 to 8 µs, from a
Tokio worker kept awake by the spinning task. The client's hops, the HTTP transport and
`replication_start` stayed: they wait for other tasks and processes, which still park.

The write's p50 did not move, because the follower that answered first gained only part of its
wake-ups and its RaftCore is one of about eight hand-offs of a write. The mean fell by 3 to
34 µs, up to 4%, and the p99 by 4 to 23%. The CPU per write rose by 29%, 53% and 89%.

## What it means for #2609 and Tokio

A spin pays when the next message to a thread comes after the thread woke and within the window.
The hops of one write reach different threads and processes; a thread's own next event comes 50
to 200 µs later on `/dev/shm`, longer on a disk, and a lone writer's next write 5 ms later. In
Tokio a single task can spin, as here, but every other task of the write still parks its worker,
and Tokio has no runtime-wide window; the gain stays a few percent of the mean for more than
half again the CPU. `CompioRuntime::with_idle_spin()` (#2652, for #2609) spins the whole runtime
thread, so every task on it is caught; its [reports](../../../rt-compio/reports/2026-12-07-idle-spin/report-full.md)
measured 3× more writes/s for one client with no network delay, and the gain vanishing from a
100 µs network delay on. These results agree with that: a window must outlast the wait between a
write's messages, and costs CPU while it spins.

## What these numbers do not show

- **Bare metal.** An idle core may wake in a few µs there, which leaves less for a spin to save;
  the wake-up benchmark runs on #2648's bare-metal host next.
- **Guest halt polling.** The VM has no `cpuidle` driver, so the guest's `haltpoll` cannot be
  tried as a control.
- **Concurrent writers.** With more writes in flight, threads park less often.
- **A spin in the flush worker.** A lone writer's next append comes 5 ms after the last, so a
  bounded spin in `chunked-wal`'s worker cannot catch it; it was not tried.

## Reproduce

```sh
R=benchmarks/reports/2026-12-09-bounded-spin-before-park/results
rustc -O --edition 2024 $R/wakeup_bench.rs -o /tmp/wakeup-bench
for spin in 0 10 50 100 200 inf; do
  /tmp/wakeup-bench $spin 5000 2000 1 0
  for gap in 5 20 50 100 200; do /tmp/wakeup-bench $spin 5000 2000 3 $gap; done
done

# The experiment, from the repository root at #2678 or later:
git apply -p0 $R/raft-core-spin.diff
cargo build --release --manifest-path benchmarks/durable/Cargo.toml
B=$PWD/benchmarks/durable/target/release/bench-durable-node
ROW="--clients 1 --read-clients 0 --read-rate 0 --write-rate 200 --seconds 30 --warmup 5 --drain 5 \
  --history-every 1 --history-capacity 20000 --wal-flush-batch-wait-us 0 --write-trace"
for round in 1 2 3; do for spin in 0 50 100 200; do
  OPENRAFT_EXP_SPIN_US=$spin python3 benchmarks/minimal/scripts/process_profile.py --binary $B $ROW \
    --output /dev/shm/spin$spin-r$round
done; done
```
