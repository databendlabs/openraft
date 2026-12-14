# Compio idle spin

This benchmark measures what `CompioRuntime::with_idle_spin(window)` of `openraft-rt-compio`
changes, for [#2609](https://github.com/databendlabs/openraft/issues/2609). With a window, a
runtime keeps polling for that long after a task last ran, instead of blocking in the kernel right
away, so a message that arrives within the window needs no wake-up. The benchmark has two parts,
and each run prints one JSON line.

- `handoff`: a task spawned with `CompioRuntime::spawn` waits on a flume channel, as Openraft's
  tasks wait on `AsyncRuntime` channels. A plain thread waits until the task has handled the
  previous message, waits `--gap-us` more, then sends the current time. The run reports the
  delay from just before `send()` until the task ran, how long `send()` took, and the CPU time of
  the runtime thread and how often it blocked.
- `cluster`: three Raft nodes, each a `CompioRuntime` on its own thread, with an in-memory log and
  a state machine that keeps no data. Every message crosses threads through flume channels. Log
  replication streams: the network's `stream_append()` passes the leader's AppendEntries requests
  to the follower's `Raft::stream_append()` as they come, and the follower answers each in order,
  so several are in flight. The clients are tasks on the leader's runtime and write in a closed
  loop. The run reports writes/s, latency percentiles, the CPU time of each node thread and how
  often it blocked, and the AppendEntries requests each follower handled per write.

Neither part simulates a disk sync, and by default the cluster has no network latency. A write's
round trip is then a few µs of work plus thread wake-ups, which is what the window removes, so the
results are a best case for it. `--net-delay-us` adds a one-way delay to every RPC and every reply:
a thread of its own holds each message and spins until it is due, then sends it into the
receiver's channel, so a blocked receiver is woken when the message arrives, as by a packet. That
thread keeps one vCPU busy, and its CPU time is not in the nodes' numbers.

Before `stream_append()` streamed, the cluster used Openraft's default, `stream_append_sequential()`,
which sends one AppendEntries and waits for its reply before it sends the next; `--sequential`
uses it again. A lone write then waited about two round trips: the entry-less request that carries
the previous write's commit went out first, and the write's own request waited for its reply. The
reports of 2026-12-07 were measured that way. Since #2706, log replication holds that request for
`Config::commit_linger`, so that the next write carries the commit, and `--commit-linger-us 0`
turns the hold off.

CPU time and blocks come from each thread's POSIX CPU-time clock and its voluntary context
switches in `/proc`, so they are zero off Linux. Compio uses io_uring on Linux. With
`--sqpoll-idle-ms`, each runtime builds its io_uring with a kernel thread that polls the
submission queue, through `CompioRuntime::from_runtime()`. Those threads, named `iou-sqp-<pid>`,
are not runtime threads: their CPU time is reported apart, as `sqpoll_cpu_pct` and
`sqpoll_cores`.

## Running

```sh
cargo run --release --manifest-path benchmarks/compio-idle-spin/Cargo.toml -- handoff --window-us 50 --gap-us 20
cargo run --release --manifest-path benchmarks/compio-idle-spin/Cargo.toml -- cluster --window-us 50 --clients 16
```

| Option               | Benchmark | Default    | Meaning                                                               |
|----------------------|-----------|------------|-----------------------------------------------------------------------|
| `--window-us`        | both      | 0          | The spin window of every runtime; 0 turns spinning off.               |
| `--sqpoll-idle-ms`   | both      | 0          | Turn on io_uring's SQPOLL thread, idle after this many ms; 0 is off.  |
| `--control`          | both      | `none`     | A label copied to the output, such as `busy`.                         |
| `--gap-us`           | handoff   | 0          | The wait after the task handled the previous message.                 |
| `--samples`          | handoff   | 2000       | The number of messages.                                               |
| `--clients`          | cluster   | 1          | The clients writing in a closed loop; 0 leaves the cluster idle.      |
| `--warmup-s`         | cluster   | 2          | Seconds of writes before the measured window.                         |
| `--secs`             | cluster   | 10         | Seconds of the measured window.                                       |
| `--net-delay-us`     | cluster   | 0          | The one-way delay of every RPC and reply; 0 adds none.                |
| `--sequential`       | cluster   | off        | Replicate with `stream_append_sequential()` instead of streaming.     |
| `--commit-linger-us` | cluster   | Openraft's | `Config::commit_linger` in µs; 0 sends a commit-only request at once. |

## The grid

`scripts/run_grid.sh <out-dir>` builds the benchmark and runs it three times, interleaved, each
row in a fresh process:

- the hand-off at gaps of 0, 5, 20, 50, 80, 200, 1,000 and 5,000 µs, and the cluster with 1 and
  16 clients, for windows of 0, 10, 50 and 100 µs;
- both again with no window while one `nice -n 19` busy loop per vCPU runs, labelled `busy`;
- an idle cluster for each window, and the hand-off at gaps of 0.5, 1 and 2 ms six times each,
  without a window and with 100 µs.

It takes about 12 minutes. With `PARTS=net-delay` it runs the cluster instead with one-way delays
of 0, 20, 100 and 500 µs and windows of 0, 50 and 100 µs, which takes about 15 minutes.
`PARTS=sqpoll` runs the hand-off at gaps of 5, 20, 200 and 1,000 µs and the cluster at one-way
delays of 0 and 20 µs, each with and without SQPOLL, and with no window and a 50 µs window, in
about 12 minutes. `PARTS="base net-delay sqpoll"` runs all three. `REPS` sets the repetitions.
`scripts/summarize.py <out-dir>` prints the median of the repetitions as Markdown tables.

The results with streaming replication and SQPOLL, of 2026-12-08, are in
[rt-compio/reports/2026-12-08-idle-spin-streaming](../../rt-compio/reports/2026-12-08-idle-spin-streaming/report-full.md).
Those of 2026-12-07, with the default `stream_append()`, are in
[rt-compio/reports/2026-12-07-idle-spin](../../rt-compio/reports/2026-12-07-idle-spin/report-full.md),
and with network delay in
[rt-compio/reports/2026-12-07-idle-spin-with-network-delay](../../rt-compio/reports/2026-12-07-idle-spin-with-network-delay/report-full.md).
