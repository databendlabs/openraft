# CompioRuntime's idle spin window with network delay

The [first report](../2026-12-07-idle-spin/report-full.md) measured
`CompioRuntime::with_idle_spin(window)` on a 3-node cluster with no network delay, a best case
for it. This one adds a one-way delay to every RPC and every reply, with
`compio-idle-spin cluster --net-delay-us`, to see how much of the gain remains when messages
take longer to arrive. It ran [`benchmarks/compio-idle-spin`](../../../benchmarks/compio-idle-spin/README.md)
at `90c13102` on 2026-12-07.

## Summary

- **A 20 µs delay keeps most of the gain.** With one client, writes/s rose 1.7× with a 50 µs
  window and 2.0× with 100 µs, and p50 fell from 159 to 83–86 µs. With 16 clients, writes/s
  rose 1.7–1.8×. The CPU per write rose 2.2–2.8×, because the nodes now spin through the delays.
- **From a 100 µs delay on, the window only costs CPU.** At 100 µs, writes/s rose 1–5%, p50 fell
  7–10% and p99 18–24%, for 2.7–6.0 times the CPU per write. At 500 µs, writes/s fell up to 5%,
  p50 rose up to 8%, and the CPU per write was 2.5–4.4 times higher.
- **The window must outlast the wait between a write's messages.** A follower waits a round trip
  plus the leader's work between two RPCs. At a 20 µs delay, a 100 µs window covered that wait
  and the followers blocked 0.06 times per write with one client; a 50 µs window often ran out,
  and they blocked 0.43 times. At 100 µs and more, no window covered it: with one client, every
  thread blocked about twice per write, as without a window.
- **Each write took about two round trips.** With one client and no window, p50 was 159 µs at a
  20 µs delay, 522 µs at 100 µs and 1,983 µs at 500 µs, about four one-way delays each, and every
  follower blocked twice per write. The benchmark's network uses the default
  `RaftNetworkV2::stream_append()`, which keeps one AppendEntries in flight per follower, so a
  new entry probably waits for the reply to the RPC that carried the previous commit.

## Setup

The machine, code and cluster are those of the first report, except for the delay and the
windows. The machine is an evot sandbox, a KVM guest with 8 vCPUs, Linux 6.1.177 and io_uring.

- **Delay:** `--net-delay-us` of 0, 20, 100 and 500 µs, each way. A wire thread holds each RPC and
  each reply and spins until it is due, then sends it into the receiver's channel, so a blocked
  receiver is woken by another thread when the message arrives. The wire thread keeps one vCPU
  busy; its CPU time is not in the tables.
- **Windows:** 0, 50 and 100 µs. The first report showed 10 µs to be too short without a delay.
- **Runs:** `PARTS=net-delay scripts/run_grid.sh` ran each of the 24 rows three times,
  interleaved, each in a fresh process, with 2 s of warm-up and 10 s measured. The tables give the
  median of the three, and the range of writes/s.

The tables are also in [`results/tables.md`](results/tables.md). *Cores* is the CPU time of a
node's thread over the measured window, *follower* the mean of the two followers, and
*blocks/write* the thread's voluntary context switches per write.

## Results

**1 client**

| one-way delay | window | writes/s | p50 µs | p99 µs | p99.9 µs | leader cores | follower cores | CPU µs/write | leader blocks/write | follower blocks/write | rejected |
|--:|:--|--:|--:|--:|--:|--:|--:|--:|--:|--:|--:|
| 0 µs | no spin | 14,890 (14,730–14,931) | 63.6 | 108 | 191 | 0.99 | 0.41 | 122 | 0.04 | 1.98 | 0 |
| 0 µs | spin 50 µs | 44,253 (34,431–44,430) | 19.4 | 56.5 | 79.9 | 1.00 | 0.96 | 66.2 | 0.00 | 0.05 | 0 |
| 0 µs | spin 100 µs | 41,447 (40,724–41,783) | 19.7 | 63.4 | 85.0 | 1.00 | 0.95 | 70.2 | 0.00 | 0.06 | 0 |
| 20 µs | no spin | 6,143 (5,829–6,167) | 159 | 203 | 276 | 0.23 | 0.18 | 94.4 | 2.02 | 1.98 | 0 |
| 20 µs | spin 50 µs | 10,538 (9,509–10,611) | 86.2 | 179 | 254 | 0.95 | 0.92 | 264 | 0.34 | 0.43 | 0 |
| 20 µs | spin 100 µs | 12,307 (12,200–12,469) | 82.9 | 134 | 238 | 1.00 | 0.99 | 241 | 0.00 | 0.06 | 0 |
| 100 µs | no spin | 2,043 (2,008–2,046) | 522 | 739 | 877 | 0.09 | 0.07 | 116 | 2.30 | 1.84 | 0 |
| 100 µs | spin 50 µs | 2,067 (2,047–2,107) | 487 | 609 | 874 | 0.30 | 0.27 | 410 | 2.01 | 1.95 | 0 |
| 100 µs | spin 100 µs | 2,072 (2,060–2,081) | 483 | 590 | 847 | 0.50 | 0.47 | 699 | 1.97 | 1.97 | 0 |
| 500 µs | no spin | 539 (491–545) | 1,983 | 2,383 | 2,628 | 0.04 | 0.03 | 174 | 2.63 | 1.71 | 0 |
| 500 µs | spin 50 µs | 513 (510–542) | 2,121 | 2,497 | 2,611 | 0.09 | 0.07 | 472 | 2.30 | 1.78 | 0 |
| 500 µs | spin 100 µs | 522 (520–530) | 2,135 | 2,506 | 2,714 | 0.16 | 0.12 | 763 | 2.28 | 1.75 | 0 |

**16 clients**

| one-way delay | window | writes/s | p50 µs | p99 µs | p99.9 µs | leader cores | follower cores | CPU µs/write | leader blocks/write | follower blocks/write | rejected |
|--:|:--|--:|--:|--:|--:|--:|--:|--:|--:|--:|--:|
| 0 µs | no spin | 177,920 (152,378–179,974) | 89.4 | 140 | 263 | 0.93 | 0.40 | 9.6 | 0.04 | 0.13 | 0 |
| 0 µs | spin 50 µs | 301,710 (299,256–322,645) | 47.9 | 102 | 271 | 0.96 | 0.92 | 9.2 | 0.01 | 0.02 | 0 |
| 0 µs | spin 100 µs | 261,659 (250,219–317,446) | 58.4 | 119 | 236 | 0.97 | 0.91 | 10.6 | 0.01 | 0.02 | 0 |
| 20 µs | no spin | 95,395 (94,432–95,632) | 164 | 218 | 417 | 0.32 | 0.20 | 7.6 | 0.13 | 0.12 | 0 |
| 20 µs | spin 50 µs | 164,277 (162,170–167,805) | 92.7 | 184 | 336 | 0.98 | 0.93 | 17.3 | 0.01 | 0.02 | 0 |
| 20 µs | spin 100 µs | 173,904 (156,661–177,546) | 87.9 | 151 | 338 | 0.99 | 0.97 | 16.9 | 0.00 | 0.01 | 0 |
| 100 µs | no spin | 31,536 (31,514–32,030) | 535 | 745 | 865 | 0.13 | 0.09 | 9.7 | 0.14 | 0.12 | 0 |
| 100 µs | spin 50 µs | 33,211 (32,454–33,306) | 483 | 567 | 798 | 0.33 | 0.28 | 26.6 | 0.12 | 0.12 | 0 |
| 100 µs | spin 100 µs | 32,707 (32,533–33,312) | 494 | 581 | 800 | 0.53 | 0.48 | 45.9 | 0.12 | 0.12 | 0 |
| 500 µs | no spin | 8,603 (8,581–8,658) | 1,979 | 2,418 | 2,588 | 0.05 | 0.03 | 12.7 | 0.16 | 0.11 | 0 |
| 500 µs | spin 50 µs | 8,587 (8,198–8,693) | 2,006 | 2,450 | 2,657 | 0.12 | 0.08 | 32.2 | 0.15 | 0.11 | 0 |
| 500 µs | spin 100 µs | 8,464 (8,067–8,515) | 2,114 | 2,456 | 2,637 | 0.17 | 0.12 | 49.1 | 0.14 | 0.11 | 0 |

- **At a 20 µs delay the window still pays.** Without it, the leader and the followers each
  blocked about twice per write with one client, and a write took 159 µs at p50. A 100 µs window
  kept every thread awake through the round trip: 0.00 and 0.06 blocks per write, 12,307 writes/s
  instead of 6,143, and p99 down from 203 to 134 µs. The nodes then ran about a core each, so the
  CPU per write rose from 94 to 241 µs.
- **At 100 µs the threads block anyway.** A follower waits more than 200 µs between two RPCs, so
  both windows run out and the threads block about twice per write with one client, as without a
  window. Writes/s barely moved. The p99 still fell, by 130–180 µs: a thread that spun for the
  window has been idle for less time when the next message comes, and the hand-off of the first
  report woke in 12.2–12.4 µs after a 200 µs gap with a 50 or 100 µs window, against 25.8 µs
  without one.
- **At 500 µs the window is a loss.** p50 rose by 27–152 µs, and the CPU per write rose 2.5 to 4.4
  times. The threads are idle for about 1 ms between messages, near where the first report saw
  the VM's wake-up time jump.
- **With 16 clients the pattern is the same.** The window raised writes/s 1.7–1.8× at a 20 µs
  delay, 4–5% at 100 µs and nothing at 500 µs. With 16 writes in flight and a delay of 20 µs or
  more, the threads blocked only 0.11–0.16 times per write without a window, and the window's CPU
  cost per write was smaller than with one client.

## Limits

- **One VM, as in the first report.** Bare metal wakes faster, and the costs here depend on the
  host.
- **A simulated network.** The delay is the same for every message, and the wire thread hands
  each one over into a channel, as a socket's completion would wake the receiver. A real network
  adds jitter, and a socket adds the cost of its system calls.
- **One RPC in flight per follower.** A network that implements `stream_append()` with several
  requests in flight would spend about one round trip per write instead of two. The time between
  a follower's messages, and so what the window catches, would change with it.

## Reproduce

On a Linux machine, at `90c13102` or later:

```sh
PARTS=net-delay benchmarks/compio-idle-spin/scripts/run_grid.sh /tmp/compio-idle-spin
python3 benchmarks/compio-idle-spin/scripts/summarize.py /tmp/compio-idle-spin
```

The grid took 15 minutes.
