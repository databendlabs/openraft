# CompioRuntime's idle spin window

`CompioRuntime::with_idle_spin(window)`, added in #2652 for #2609, keeps a runtime polling for
`window` after a task last ran instead of blocking in the kernel. This report measures what it
changes for a hand-off into a runtime and for writes to a 3-node Raft cluster on Compio, with
[`benchmarks/compio-idle-spin`](../../../benchmarks/compio-idle-spin/README.md) at `58299e1b` on
2026-12-07.

No delay is injected. RPCs go through in-process channels, and the log is in memory and syncs
nothing, so a write's round trip is a few µs of work plus the wake-ups of the threads it passes
through, the part the window removes. The gains below are a best case: where a reply or an
`fsync` takes longer than the window, the runtime blocks before it arrives, and less is left to
save. The [report with network delay](../2026-12-07-idle-spin-with-network-delay/report-full.md)
measures how much is left.

## Summary

- **A hand-off into a spinning runtime takes 1 µs instead of 12 µs.** While the gap since the
  runtime's last task is shorter than the window, the runtime thread is still polling when the
  message arrives. The delay falls from 12.0–12.2 µs to 0.9–1.2 µs at p50, and the sender's
  `send()` from 7.9 µs to 0.6–0.7 µs, because it no longer writes the eventfd that wakes a
  blocked Compio thread.
- **The cluster writes 3.0× faster with one client and 72% faster with 16.** With a 50 µs window,
  one client went from 15,571 to 46,243 writes/s, p50 from 62.5 to 18.9 µs and p99 from 84.1 to
  49.2 µs. Sixteen clients went from 184,781 to 317,134 writes/s, p50 from 88.1 to 45.7 µs and
  p99 from 118 to 87.6 µs. A 100 µs window gave the same results; a 10 µs window gave less.
- **The cost is CPU while writes flow.** The three node threads went from 1.84 to 2.94 cores with
  one client, because each follower's thread now spins between RPCs: 0.42 → 0.97 of a core. CPU
  per write still fell, from 118 to 64 µs with one client and from 9.3 to 8.7 µs with 16. An
  idle cluster used 0.37% of a core on the leader with a 100 µs window, against 0.12% without.
- **Without a window, the leader spends most of its core waking the followers.** Its thread ran
  all the time at one client and blocked 0.01 times per write, while each follower blocked twice
  per write. In 27 of 40 stack samples of the leader, it was writing a follower's eventfd.
- **Keeping every vCPU busy does not replace the window.** With one `nice -n 19` busy loop per
  vCPU and no window, the cluster was 1–4% slower. The loops remove the slow wake-ups after long
  idle gaps, but a blocked Compio thread still takes 11.6 µs to wake on an awake vCPU.
- **With no window, nothing changes.** In an earlier run of the same benchmark, before it was
  committed, the parent of #2652, `0bc19808`, and `562af684` with no window gave the same
  hand-off delay, 12.1 and 12.2 µs, and the same writes/s: 15,540 and 15,624 with one client,
  182,894 and 183,629 with 16.

## Setup

- **Machine:** an evot sandbox, a KVM guest with 8 vCPUs (Intel Xeon, 4 cores × 2 threads), 16 GiB
  of memory, Linux 6.1.177 and no cpuidle driver. rustc 1.102.0-nightly. Compio 0.19.2, with
  compio-runtime 0.12.6 and compio-driver 0.12.5, on io_uring.
- **Code:** Openraft `58299e1b`, which adds the benchmark on top of `562af684`, the merge of
  #2652. *No spin* is a window of 0, which runs the runtime as before #2652.
- **Benchmark:** see its [README](../../../benchmarks/compio-idle-spin/README.md).
  - `handoff`: a plain thread sends a message to a task of a Compio runtime `--gap-us` after the
    task handled the previous one. It reports the delay from just before `send()` until the task
    ran, how long `send()` took, and the runtime thread's CPU time and voluntary context
    switches, which count how often it blocked.
  - `cluster`: three Raft nodes, each a `CompioRuntime` on its own thread, with an in-memory log, a
    state machine that keeps no data, and in-process channels, so every RPC and reply crosses
    threads. The clients are tasks on the leader's runtime and write in a closed loop, for 2 s
    of warm-up and 10 s measured.
- **Runs:** `scripts/run_grid.sh` ran the grid three times, interleaved, each row in a fresh
  process, for windows of 0, 10, 50 and 100 µs, then each part again with no window beside the
  busy loops. The tables give the median of the three; for the cluster, writes/s also gives the
  range. The third repetition was slower in every cluster row, with or without a window: with
  one client and no window, 13,212 writes/s against 15,571 and 15,657. The other two agree within
  a few percent.
- **Stack samples:** 40 gdb samples of the leader thread during a 25 s run with one client and no
  window, taken after the grid.

The tables are in [`results/tables.md`](results/tables.md).

## The hand-off

By the gap since the task handled the previous message:

**Wake latency p50, µs**

| | 0 µs | 5 µs | 20 µs | 50 µs | 80 µs | 200 µs | 1000 µs | 5000 µs |
|:--|--:|--:|--:|--:|--:|--:|--:|--:|
| no spin | 12.2 | 12.1 | 12.1 | 12.0 | 12.1 | 25.8 | 33.5 | 192 |
| spin 10 µs | 1.1 | 1.0 | 12.1 | 12.2 | 12.2 | 25.7 | 30.7 | 200 |
| spin 50 µs | 1.2 | 0.9 | 1.0 | 12.1 | 12.3 | 12.2 | 29.4 | 195 |
| spin 100 µs | 1.2 | 0.9 | 1.0 | 1.0 | 1.0 | 12.4 | 30.8 | 179 |
| busy vCPUs, no spin | 11.6 | 11.3 | 11.5 | 11.6 | 11.5 | 11.7 | 13.0 | 13.6 |

**The sender's `send()`, p50, µs**

| | 0 µs | 5 µs | 20 µs | 50 µs | 80 µs | 200 µs | 1000 µs | 5000 µs |
|:--|--:|--:|--:|--:|--:|--:|--:|--:|
| no spin | 7.9 | 7.9 | 8.0 | 7.9 | 7.9 | 10.2 | 9.0 | 12.9 |
| spin 10 µs | 0.7 | 0.7 | 7.9 | 7.9 | 8.0 | 10.1 | 10.4 | 12.9 |
| spin 50 µs | 0.7 | 0.6 | 0.7 | 7.9 | 8.1 | 8.0 | 10.4 | 12.9 |
| spin 100 µs | 0.7 | 0.6 | 0.6 | 0.6 | 0.6 | 8.1 | 10.3 | 12.8 |
| busy vCPUs, no spin | 9.9 | 9.7 | 9.8 | 9.8 | 9.8 | 9.9 | 10.5 | 10.8 |

- **Inside the window, the wake-up disappears.** Where the gap was shorter than the window, the
  thread blocked at most 0.13 times per message, the message reached the task in 0.9–1.2 µs at
  p50, and the send took 0.6–0.7 µs. The window counts from the task's last poll, so a 50 µs gap
  falls just outside a 50 µs window; only the 100 µs window caught it.
- **A blocked Compio thread costs both sides.** With no window, a thread blocked for less than
  0.1 ms woke in 12 µs at p50, and the sender spent 7.9 µs in `send()`. A sender that finds the
  runtime awake skips the eventfd write, and its `send()` takes 0.6 µs.
- **The vCPU's idle state adds the rest.** After 0.2 ms of idle the wake-up took 25.8 µs, after
  1 ms 29–34 µs, and after 5 ms 179–200 µs, whatever the window. A 50 or 100 µs window left
  the vCPU idle for only 100–150 µs at a 200 µs gap, and the wake-up took 12.2–12.4 µs. The busy
  loops kept the vCPUs awake, so every gap woke in 11.3–13.6 µs, but none in less.
- **The spin uses the core while messages keep coming.** With gaps inside the window, the runtime
  thread ran 77–99% of the time; without a window, 4–18%. At a gap of 0 the sender sends while
  the task may still hold the channel's lock, so those rows block 0.08–0.15 times per message,
  probably on that lock, and say little about the runtime.

Earlier on the same VM, in the run before this benchmark was committed, a message sent 1 ms after
the previous one waited 161 µs at p50 with a 100 µs window in six of six runs, against 30 µs
without a window. This run found no such jump: at gaps of 0.5, 1 and 2 ms, six runs each, the
medians were 27, 34 and 47 µs without a window and 27, 30 and 39 µs with 100 µs. Where a VM's
wake-up time jumps after 1 to 2 ms of idle depends on the host, not only on the window.

## The cluster

**1 client**

| | writes/s | p50 µs | p99 µs | p99.9 µs | leader cores | follower cores | CPU µs/write | leader blocks/write | follower blocks/write | rejected |
|:--|--:|--:|--:|--:|--:|--:|--:|--:|--:|--:|
| no spin | 15,571 (13,212–15,657) | 62.5 | 84.1 | 100 | 1.00 | 0.42 | 118 | 0.01 | 2.00 | 0 |
| spin 10 µs | 43,046 (21,017–43,273) | 19.1 | 66.9 | 82.4 | 1.00 | 0.91 | 65.8 | 0.00 | 0.12 | 0 |
| spin 50 µs | 46,243 (28,319–49,588) | 18.9 | 49.2 | 66.7 | 1.00 | 0.97 | 63.6 | 0.00 | 0.04 | 0 |
| spin 100 µs | 45,233 (28,594–48,236) | 19.0 | 50.2 | 67.6 | 1.00 | 0.97 | 64.8 | 0.00 | 0.05 | 0 |
| busy vCPUs, no spin | 14,894 (14,698–14,990) | 67.0 | 88.7 | 106 | 0.93 | 0.48 | 125 | 0.03 | 2.01 | 0 |

**16 clients**

| | writes/s | p50 µs | p99 µs | p99.9 µs | leader cores | follower cores | CPU µs/write | leader blocks/write | follower blocks/write | rejected |
|:--|--:|--:|--:|--:|--:|--:|--:|--:|--:|--:|
| no spin | 184,781 (151,773–186,491) | 88.1 | 118 | 135 | 0.92 | 0.40 | 9.3 | 0.04 | 0.13 | 0 |
| spin 10 µs | 238,775 (172,816–257,750) | 61.1 | 111 | 157 | 0.96 | 0.67 | 9.6 | 0.01 | 0.07 | 0 |
| spin 50 µs | 317,134 (229,701–332,816) | 45.7 | 87.6 | 226 | 0.97 | 0.91 | 8.7 | 0.01 | 0.02 | 0 |
| spin 100 µs | 317,494 (268,629–331,986) | 48.9 | 88.7 | 106 | 0.97 | 0.93 | 8.9 | 0.01 | 0.02 | 0 |
| busy vCPUs, no spin | 182,448 (173,109–187,872) | 84.3 | 124 | 169 | 0.91 | 0.44 | 9.8 | 0.01 | 0.15 | 0 |

*Cores* is the CPU time of a node's thread over the 10 s window, and *follower* the mean of the
two followers. *Blocks/write* counts the thread's voluntary context switches per write.

- **The followers stop blocking; the leader never did.** Without a window, each follower blocked
  twice per write with one client, and the leader 0.01 times. With a 50 µs window the followers
  blocked 0.04 times per write.
- **Without a window, the leader's core goes to waking followers.** The leader's thread ran all
  the time with one client, 64 µs of CPU per write, against 5 µs per write with 16 clients. Of 40
  stack samples of it, 27 were in Compio's `Notify::wake_by_ref`, which writes the eventfd of a
  blocked runtime, 11 in `io_uring_enter` under `Runtime::poll_with`, and 2 in Openraft and
  flume code. The hand-off measured such a `send()` at 7.9 µs. With the window the followers are
  awake when an RPC arrives, the leader skips the eventfd write, and its CPU per write fell to
  22 µs.
- **10 µs is too short; 50 and 100 µs are the same.** With 10 µs, the followers still blocked
  0.12 times per write with one client and p99 stayed at 66.9 µs. With 50 or 100 µs they hardly
  blocked, and the two settings agree within the run-to-run range.
- **The CPU cost is the followers' cores.** The three threads went from 1.84 to 2.94 cores with
  one client, and from 1.72 to 2.79 with 16. CPU per write fell with one client, from 118 to
  64 µs, because 1.6 times the CPU served 3.0 times the writes, and from 9.3 to 8.7 µs with 16.
- **The busy loops do not help.** With them and no window, writes/s fell 4% with one client and
  1% with 16: the loops took CPU from the nodes, and the followers still blocked twice per write.

## The idle cluster

No clients, heartbeats every 100 ms, 10 s per run; the median of three runs:

| | leader, % of a core | follower, % of a core |
|:--|--:|--:|
| no spin | 0.12% | 0.08% |
| spin 10 µs | 0.15% | 0.09% |
| spin 50 µs | 0.27% | 0.15% |
| spin 100 µs | 0.37% | 0.20% |

Each heartbeat wakes the nodes, and each then spins for one window before it blocks again.

## Limits

- **One VM.** Wake-up costs depend on the hypervisor and the host's load, as the third repetition
  and the 1 ms gap of the earlier run show. Bare metal wakes faster, so the gain there is probably
  smaller; #2649 asks for that measurement.
- **Channels, not sockets.** The nodes pass RPCs through in-process channels, and a blocked runtime
  is woken through its eventfd. Over a socket the wake-up comes from an io_uring completion, and
  the network adds its own latency.
- **No storage cost.** The log and the state machine are in memory and sync nothing. A write that
  waits for `fsync` spends most of its time there, and the window can save at most the hand-offs
  around it.
- **Clients on the leader's runtime.** Requests from other threads or from a network would add a
  hand-off to the leader, which the window would also cover.

## Reproduce

On a Linux machine, at `58299e1b` or later:

```sh
benchmarks/compio-idle-spin/scripts/run_grid.sh /tmp/compio-idle-spin
python3 benchmarks/compio-idle-spin/scripts/summarize.py /tmp/compio-idle-spin
```

The grid took 12 minutes. The stack samples came from `gdb -p <pid> -batch -ex 'thread apply all
bt 12'`, 40 times 0.3 s apart, during
`compio-idle-spin cluster --window-us 0 --clients 1 --warmup-s 1 --secs 25`, keeping the thread
with the most CPU.
