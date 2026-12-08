# CompioRuntime's idle spin window and SQPOLL, with streaming replication

The [first report](../2026-12-07-idle-spin/report-full.md) and the
[report with network delay](../2026-12-07-idle-spin-with-network-delay/report-full.md) measured
`CompioRuntime::with_idle_spin(window)` on a 3-node cluster whose network used Openraft's default
`stream_append()`, one AppendEntries in flight per follower, so a lone write waited about two
round trips. Since #2664 the cluster streams replication: the follower's `Raft::stream_append()`
takes the leader's requests as they come. This report reruns both grids that way and adds
io_uring's SQPOLL thread, with [`benchmarks/compio-idle-spin`](../../../benchmarks/compio-idle-spin/README.md)
at `57a71904` on 2026-12-08.

No disk sync is simulated, and the network is a set of in-process channels with an optional
fixed delay, so these numbers are a best case for both settings.

## Summary

- **With no network delay, a 50 µs window doubles the writes of one client.** One client went
  from 16,470 to 32,762 writes/s, p50 from 58.5 to 23.5 µs and p99 from 86.6 to 67.2 µs; 16
  clients went from 186,515 to 257,101 writes/s. With the default `stream_append()`, the same
  window had tripled one client's writes, to 46,243 writes/s. Streaming costs the leader more
  work per write in this benchmark, 29 instead of 22 µs of CPU with the window, and the leader's
  core is then the limit.
- **Streaming halves a write's wait over the network, and leaves the window less to gain.**
  Without a window, a lone write now takes one round trip plus 43–81 µs: one client wrote 1.9
  times as much at a 20 µs one-way delay as with the default, 1.8 times at 100 µs and 1.7 times
  at 500 µs. On top of that, a 100 µs window gave 1.29 times the writes at 20 µs, 13% more and a
  43% lower p99 at 100 µs, and 2.5% fewer at 500 µs, for 2.9 to 5.3 times the CPU per write.
- **SQPOLL helps only on top of a window, and costs a core per runtime.** With a 50 µs window and
  no delay, SQPOLL raised one client from 25,432 to 41,683 writes/s, p50 from 33.3 to 22.9 µs, and
  16 clients by 22%. Without a window it gave 42% and 6%, and at a 20 µs delay between −7% and
  +18%. Each runtime's SQPOLL thread ran a whole core all the time: three cores for the cluster,
  on top of the nodes' own threads.
- **What SQPOLL changes is the sender's side.** In the hand-off, a `send()` that wakes a blocked
  runtime took 1.6–2.5 µs instead of 8.2–10.5 µs, but the message reached the task no sooner: 13.6
  instead of 13.2 µs at p50 after a 5 µs gap.
- **The hand-off and the idle cost are as before.** The window still brings a hand-off inside it
  from 12 µs to 1 µs, and an idle cluster with heartbeats every 100 ms used 0.36% of a core on
  the leader with a 100 µs window, against 0.15% without. The slow wake-up after about 1 ms of
  idle that the first scratch run saw did not appear.

## Setup

- **Machine:** the evot sandbox of the first two reports, a KVM guest with 8 vCPUs (Intel Xeon, 4
  cores × 2 threads), Linux 6.1.177, no cpuidle driver, rustc 1.102.0-nightly, Compio on io_uring.
- **Replication:** the network's `stream_append()` passes the leader's requests to the
  follower's `Raft::stream_append()` through a channel as they come, and returns its responses in
  order. Each follower handled 2.0 AppendEntries per write with one client, as with the default:
  the write's entries, and the entry-less request that carries its commit.
- **Runs:** `PARTS="base net-delay sqpoll" scripts/run_grid.sh` ran each part three times,
  interleaved, each row in a fresh process; the tables give the median, and the range of writes/s.
  - `base`: the hand-off at eight gaps and the cluster with 1 and 16 clients, for windows of 0, 10,
    50 and 100 µs, then with no window beside one `nice -n 19` busy loop per vCPU; an idle
    cluster; and the hand-off at gaps of 0.5 to 2 ms.
  - `net-delay`: the cluster at one-way delays of 0, 20, 100 and 500 µs, for windows of 0, 50 and
    100 µs.
  - `sqpoll`: the hand-off at four gaps and the cluster at delays of 0 and 20 µs, with and
    without SQPOLL at an idle time of 10 ms, each with no window and with 50 µs. Its rows without
    SQPOLL ran after the other parts and wrote 13–22% less than the same rows of `base`, so this
    report compares SQPOLL only with the rows of its own part.
- **Lost runs:** 3 runs of 366 did not finish: one 1-client row beside the busy loops and two
  idle-cluster rows. Two grew to 16 GB at shutdown, after their measured window, and the kernel
  killed them; the third did not end within the script's 120 s limit. When the followers stopped
  first, every new stream to them ended at once, and log
  replication, which takes a stream that just ends as a finished session, opened the next one
  without yielding. #2668 makes the benchmark's network report that as `Unreachable`. Those rows
  have the median of two runs.

All the tables are in [`results/tables.md`](results/tables.md); this report quotes the ones it
discusses.

## The cluster without network delay

**1 client**

| | writes/s | p50 µs | p99 µs | p99.9 µs | leader cores | follower cores | CPU µs/write | leader blocks/write | follower blocks/write | rejected |
|:--|--:|--:|--:|--:|--:|--:|--:|--:|--:|--:|
| no spin | 16,470 (16,282–16,500) | 58.5 | 86.6 | 99.1 | 0.99 | 0.47 | 117 | 0.05 | 1.98 | 0 |
| spin 10 µs | 27,996 (27,568–28,311) | 26.1 | 78.0 | 92.4 | 0.97 | 0.78 | 90.2 | 0.07 | 0.43 | 0 |
| spin 50 µs | 32,762 (31,748–33,223) | 23.5 | 67.2 | 85.2 | 0.96 | 0.93 | 86.1 | 0.07 | 0.14 | 0 |
| spin 100 µs | 32,461 (31,620–32,786) | 23.3 | 67.2 | 83.9 | 0.96 | 0.92 | 86.2 | 0.08 | 0.17 | 0 |
| busy vCPUs, no spin | 14,331 (14,197–14,466) | 69.1 | 93.3 | 108 | 0.97 | 0.50 | 137 | 0.10 | 2.00 | 0 |

**16 clients**

| | writes/s | p50 µs | p99 µs | p99.9 µs | leader cores | follower cores | CPU µs/write | leader blocks/write | follower blocks/write | rejected |
|:--|--:|--:|--:|--:|--:|--:|--:|--:|--:|--:|
| no spin | 186,515 (185,539–187,506) | 87.5 | 121 | 140 | 0.93 | 0.41 | 9.4 | 0.03 | 0.13 | 0 |
| spin 10 µs | 239,464 (236,160–240,242) | 60.3 | 114 | 133 | 0.98 | 0.66 | 9.6 | 0.01 | 0.07 | 0 |
| spin 50 µs | 257,101 (253,411–262,075) | 61.0 | 105 | 127 | 0.95 | 0.90 | 10.7 | 0.02 | 0.03 | 0 |
| spin 100 µs | 258,694 (240,739–278,762) | 61.4 | 105 | 122 | 0.95 | 0.90 | 10.6 | 0.02 | 0.03 | 0 |
| busy vCPUs, no spin | 183,043 (152,810–188,216) | 84.4 | 116 | 141 | 0.98 | 0.48 | 10.3 | 0.00 | 0.13 | 0 |

- **The followers stop blocking, as with the default.** Without a window each follower blocked
  1.98 times per write with one client; with 50 µs, 0.14 times.
- **The window gains less than with the default.** One client went 2.0 times as fast, against 3.0
  times with the default `stream_append()`. Without a window the two paths wrote about as much,
  16,470 and 15,571 writes/s, but with it the leader ran out of core: 0.96 of a core at 29 µs per
  write, against 1.00 at 22 µs with the default. The streaming path adds a forwarding task and a
  channel send for every request and every reply.
- **10 µs is too short, and 100 µs is no better than 50 µs,** as in the first report.
- **The busy loops still do not help:** 13% fewer writes with one client.

## The cluster with network delay

**1 client**

| one-way delay | window | writes/s | p50 µs | p99 µs | p99.9 µs | leader cores | follower cores | CPU µs/write | leader blocks/write | follower blocks/write | rejected |
|--:|:--|--:|--:|--:|--:|--:|--:|--:|--:|--:|--:|
| 0 µs | no spin | 16,451 (16,326–16,555) | 58.3 | 87.0 | 97.8 | 0.99 | 0.46 | 116 | 0.05 | 1.99 | 0 |
| 0 µs | spin 50 µs | 32,502 (30,670–32,558) | 23.8 | 67.6 | 85.4 | 0.96 | 0.92 | 86.2 | 0.08 | 0.15 | 0 |
| 0 µs | spin 100 µs | 30,684 (30,352–31,658) | 24.7 | 70.5 | 87.1 | 0.96 | 0.91 | 90.9 | 0.07 | 0.18 | 0 |
| 20 µs | no spin | 11,785 (11,730–11,805) | 82.8 | 108 | 122 | 0.32 | 0.23 | 66.0 | 1.01 | 1.01 | 0 |
| 20 µs | spin 50 µs | 13,780 (13,774–14,149) | 73.5 | 105 | 117 | 0.94 | 0.88 | 195 | 0.28 | 0.44 | 0 |
| 20 µs | spin 100 µs | 15,171 (14,874–15,403) | 60.6 | 99.1 | 115 | 0.96 | 0.97 | 191 | 0.16 | 0.15 | 0 |
| 100 µs | no spin | 3,643 (3,619–3,650) | 271 | 457 | 564 | 0.10 | 0.08 | 69.7 | 1.03 | 1.00 | 0 |
| 100 µs | spin 50 µs | 4,097 (4,097–4,108) | 242 | 265 | 276 | 0.31 | 0.29 | 217 | 1.00 | 1.00 | 0 |
| 100 µs | spin 100 µs | 4,105 (4,097–4,106) | 242 | 262 | 276 | 0.52 | 0.49 | 367 | 1.00 | 1.00 | 0 |
| 500 µs | no spin | 909 (904–910) | 1,081 | 1,313 | 1,402 | 0.03 | 0.03 | 100 | 1.16 | 1.02 | 0 |
| 500 µs | spin 50 µs | 902 (902–923) | 1,082 | 1,350 | 1,485 | 0.08 | 0.08 | 269 | 1.17 | 1.02 | 0 |
| 500 µs | spin 100 µs | 886 (886–895) | 1,085 | 1,345 | 1,416 | 0.14 | 0.12 | 438 | 1.04 | 1.01 | 0 |

**16 clients**

| one-way delay | window | writes/s | p50 µs | p99 µs | p99.9 µs | leader cores | follower cores | CPU µs/write | leader blocks/write | follower blocks/write | rejected |
|--:|:--|--:|--:|--:|--:|--:|--:|--:|--:|--:|--:|
| 0 µs | no spin | 183,941 (182,480–189,661) | 88.2 | 124 | 145 | 0.93 | 0.41 | 9.5 | 0.03 | 0.13 | 0 |
| 0 µs | spin 50 µs | 256,613 (254,832–272,397) | 61.5 | 105 | 123 | 0.94 | 0.90 | 10.7 | 0.02 | 0.03 | 0 |
| 0 µs | spin 100 µs | 252,214 (245,250–260,555) | 62.2 | 114 | 149 | 0.95 | 0.90 | 10.9 | 0.02 | 0.03 | 0 |
| 20 µs | no spin | 164,056 (160,218–167,861) | 89.3 | 146 | 185 | 0.50 | 0.30 | 6.7 | 0.08 | 0.08 | 0 |
| 20 µs | spin 50 µs | 169,245 (159,691–188,042) | 90.8 | 147 | 173 | 0.93 | 0.86 | 15.7 | 0.02 | 0.04 | 0 |
| 20 µs | spin 100 µs | 177,077 (162,608–189,096) | 85.3 | 142 | 174 | 0.96 | 0.92 | 15.8 | 0.02 | 0.03 | 0 |
| 100 µs | no spin | 57,768 (55,242–57,930) | 275 | 389 | 548 | 0.16 | 0.11 | 6.5 | 0.07 | 0.07 | 0 |
| 100 µs | spin 50 µs | 62,099 (60,981–63,920) | 253 | 310 | 360 | 0.41 | 0.33 | 17.3 | 0.06 | 0.07 | 0 |
| 100 µs | spin 100 µs | 63,147 (60,355–63,898) | 250 | 298 | 326 | 0.59 | 0.52 | 25.9 | 0.06 | 0.07 | 0 |
| 500 µs | no spin | 14,195 (14,190–14,398) | 1,109 | 1,295 | 1,544 | 0.07 | 0.05 | 11.5 | 0.08 | 0.07 | 0 |
| 500 µs | spin 50 µs | 14,510 (13,970–14,605) | 1,089 | 1,304 | 1,481 | 0.11 | 0.08 | 18.9 | 0.07 | 0.07 | 0 |
| 500 µs | spin 100 µs | 14,418 (14,046–14,643) | 1,084 | 1,289 | 1,586 | 0.16 | 0.13 | 28.8 | 0.07 | 0.07 | 0 |

- **A lone write now waits one round trip.** Without a window, p50 was 82.8 µs at a 20 µs one-way
  delay, 271 µs at 100 µs and 1,081 µs at 500 µs, two delays plus 43–81 µs. With the default it was
  159, 522 and 1,983 µs. One client wrote 1.9, 1.8 and 1.7 times as much as with the default.
- **The window still pays at 20 µs, but less.** A 100 µs window gave one client 1.29 times the
  writes and cut p50 from 82.8 to 60.6 µs; with the default it gave 2.0 times. With 16 clients it
  gave 8%. A 50 µs window gave less, because the follower waits a round trip plus the leader's
  work between two requests, and 50 µs often runs out: the followers blocked 0.44 times per write
  with one client, against 0.15 with 100 µs.
- **At 100 µs the window trims the tail.** Writes/s rose 12–13% with one client and 7–9% with 16,
  and p99 fell from 457 to 262–265 µs with one client and from 389 to 298–310 µs with 16, although
  with one client every thread still blocked about once per write. The CPU per write rose 3.1 to
  5.3 times with one client.
- **At 500 µs it only costs CPU:** writes/s changed by −3% to +2%, for 1.6 to 4.4 times the CPU
  per write.

## SQPOLL

The hand-off, with and without SQPOLL at an idle time of 10 ms:

**Wake latency p50, µs**

| | 5 µs | 20 µs | 200 µs | 1000 µs |
|:--|--:|--:|--:|--:|
| no spin | 13.2 | 13.9 | 25.5 | 38.4 |
| no spin, SQPOLL | 13.6 | 14.2 | 23.6 | 39.8 |
| spin 50 µs | 1.1 | 1.1 | 15.7 | 36.9 |
| spin 50 µs, SQPOLL | 1.0 | 1.1 | 13.9 | 37.2 |

**The sender's `send()`, p50, µs**

| | 5 µs | 20 µs | 200 µs | 1000 µs |
|:--|--:|--:|--:|--:|
| no spin | 9.1 | 8.2 | 10.1 | 10.5 |
| no spin, SQPOLL | 1.7 | 1.6 | 2.0 | 2.5 |
| spin 50 µs | 0.7 | 0.6 | 9.5 | 11.2 |
| spin 50 µs, SQPOLL | 0.7 | 0.7 | 1.7 | 2.3 |

**The SQPOLL thread's CPU, % of a core**

| | 5 µs | 20 µs | 200 µs | 1000 µs |
|:--|--:|--:|--:|--:|
| no spin | 0 | 0 | 0 | 0 |
| no spin, SQPOLL | 95 | 98 | 99 | 100 |
| spin 50 µs | 0 | 0 | 0 | 0 |
| spin 50 µs, SQPOLL | 91 | 99 | 99 | 100 |

The cluster; *SQPOLL cores* is the CPU time of the three SQPOLL threads, which *CPU µs/write*
leaves out:

**1 client**

| one-way delay | runtime | writes/s | p50 µs | p99 µs | p99.9 µs | leader cores | follower cores | CPU µs/write | leader blocks/write | follower blocks/write | rejected | SQPOLL cores |
|--:|:--|--:|--:|--:|--:|--:|--:|--:|--:|--:|--:|--:|
| 0 µs | no spin | 13,919 (13,642–16,408) | 68.0 | 112 | 143 | 0.97 | 0.45 | 135 | 0.14 | 1.93 | 0 | 0.00 |
| 0 µs | no spin, SQPOLL | 19,709 (19,231–22,342) | 49.2 | 82.2 | 126 | 0.63 | 0.42 | 76.2 | 0.99 | 1.00 | 0 | 2.99 |
| 0 µs | spin 50 µs | 25,432 (22,846–30,318) | 33.3 | 92.2 | 117 | 0.96 | 0.90 | 108 | 0.09 | 0.23 | 0 | 0.00 |
| 0 µs | spin 50 µs, SQPOLL | 41,683 (39,547–48,296) | 22.9 | 57.0 | 84.4 | 1.00 | 1.00 | 71.7 | 0.00 | 0.00 | 0 | 3.00 |
| 20 µs | no spin | 10,941 (10,790–11,772) | 88.8 | 126 | 156 | 0.35 | 0.25 | 78.0 | 1.03 | 1.02 | 0 | 0.00 |
| 20 µs | no spin, SQPOLL | 10,365 (10,188–11,279) | 92.8 | 130 | 225 | 0.32 | 0.25 | 79.8 | 1.02 | 0.99 | 0 | 2.96 |
| 20 µs | spin 50 µs | 12,119 (12,067–13,841) | 80.2 | 122 | 164 | 0.90 | 0.84 | 212 | 0.40 | 0.49 | 0 | 0.00 |
| 20 µs | spin 50 µs, SQPOLL | 14,252 (13,815–15,846) | 62.6 | 119 | 183 | 0.95 | 0.92 | 196 | 0.15 | 0.18 | 0 | 2.99 |

**16 clients**

| one-way delay | runtime | writes/s | p50 µs | p99 µs | p99.9 µs | leader cores | follower cores | CPU µs/write | leader blocks/write | follower blocks/write | rejected | SQPOLL cores |
|--:|:--|--:|--:|--:|--:|--:|--:|--:|--:|--:|--:|--:|
| 0 µs | no spin | 161,741 (159,616–186,251) | 95.7 | 145 | 170 | 0.91 | 0.42 | 10.9 | 0.03 | 0.13 | 0 | 0.00 |
| 0 µs | no spin, SQPOLL | 171,357 (154,230–203,038) | 91.4 | 143 | 223 | 0.69 | 0.45 | 9.3 | 0.08 | 0.12 | 0 | 2.99 |
| 0 µs | spin 50 µs | 220,008 (204,150–266,910) | 71.1 | 133 | 161 | 0.95 | 0.89 | 12.4 | 0.02 | 0.03 | 0 | 0.00 |
| 0 µs | spin 50 µs, SQPOLL | 268,051 (257,926–317,722) | 54.7 | 102 | 138 | 0.97 | 0.93 | 10.6 | 0.01 | 0.02 | 0 | 3.00 |
| 20 µs | no spin | 165,206 (155,472–166,946) | 89.5 | 137 | 160 | 0.49 | 0.30 | 6.6 | 0.08 | 0.08 | 0 | 0.00 |
| 20 µs | no spin, SQPOLL | 154,366 (129,662–160,578) | 106 | 143 | 165 | 0.47 | 0.31 | 7.1 | 0.10 | 0.09 | 0 | 3.00 |
| 20 µs | spin 50 µs | 186,443 (163,747–193,848) | 81.7 | 123 | 141 | 0.96 | 0.89 | 14.7 | 0.02 | 0.04 | 0 | 0.00 |
| 20 µs | spin 50 µs, SQPOLL | 193,987 (149,723–196,462) | 79.3 | 124 | 155 | 0.99 | 0.94 | 14.8 | 0.00 | 0.03 | 0 | 3.00 |

- **SQPOLL moves the sender's cost, not the receiver's.** A message reached a blocked runtime no
  sooner with SQPOLL, but the sender's `send()` took 1.6–2.5 µs instead of 8.2–10.5 µs. The eventfd
  that wakes a blocked runtime probably wakes the SQPOLL thread, which is always running, instead of
  the runtime's own thread, which then pays the wake-up itself; this run does not show it
  directly.
- **On top of a 50 µs window it helps most.** With no delay, one client wrote 64% more, at a p50 of
  22.9 µs instead of 33.3 µs, and 16 clients 22% more. With neither the window nor SQPOLL, the same
  part's one client wrote 13,919 times per second; with both, 41,683.
- **Without a window, or with a delay, it helps little.** Without a window it gave 42% with one
  client and 6% with 16. At a 20 µs delay it gave −5% and +18% with one client, and −7% and +4%
  with 16, without and with a window.
- **It costs a core per runtime.** Each SQPOLL thread ran 91–100% of a core in the hand-off at
  every gap up to 1 ms, and the three of the cluster 2.96–3.00 cores in every row, because a
  runtime submits far more often than every 10 ms while writes flow. With both settings, the
  cluster used about 6 of the VM's 8 vCPUs for one client.

## Idle cost and long gaps

| | leader, % of a core | follower, % of a core |
|:--|--:|--:|
| no spin | 0.15% | 0.11% |
| spin 10 µs | 0.19% | 0.10% |
| spin 50 µs | 0.27% | 0.15% |
| spin 100 µs | 0.36% | 0.20% |

| gap | no spin, p50 of each run, µs | median | spin 100 µs, p50 of each run, µs | median |
|--:|:--|--:|:--|--:|
| 0.5 ms | 31, 27, 28, 27, 28, 26 | 28 | 29, 27, 27, 27, 29, 28 | 27 |
| 1 ms | 38, 29, 30, 30, 31, 29 | 30 | 30, 29, 30, 29, 27, 37 | 29 |
| 2 ms | 87, 135, 45, 159, 39, 23 | 66 | 37, 37, 56, 37, 42, 39 | 38 |

The idle cost is as in the first report. The idle cost of SQPOLL was not measured: its threads
sleep after 10 ms without a submission, and heartbeats submit every 100 ms.

## What to use

For the lowest latency of a write, on threads that own their cores and a network whose round
trip is shorter than about 50 µs: a 50 µs window, and SQPOLL if a core per runtime can be spared.
Here that gave one client 3.0 times the writes of neither, p50 22.9 µs instead of 68.0 µs, for
about 4 more cores. Without SQPOLL, the window alone gave 1.8–2.0 times, for about one more core.
With round trips of 200 µs or more, leave the window off: it then costs about 3 to 5 times the CPU
per write for a lower p99 at best. SQPOLL was not measured there; without a window it did not help
even at a 20 µs delay.

## Limits

- **One VM.** Wake-up costs depend on the hypervisor and the host's load; the `sqpoll` part ran
  13–22% slower than `base` without any change. Bare metal wakes faster; #2649 asks for it.
- **In-process channels.** The network is a set of channels with a fixed delay. A socket adds
  system calls, which SQPOLL could save, and a real network adds jitter.
- **No storage.** The log is in memory and syncs nothing.
- **One SQPOLL idle time.** Only 10 ms was measured.

## Reproduce

On a Linux machine, at `57a71904` or later:

```sh
PARTS="base net-delay sqpoll" benchmarks/compio-idle-spin/scripts/run_grid.sh /tmp/compio-idle-spin
python3 benchmarks/compio-idle-spin/scripts/summarize.py /tmp/compio-idle-spin
```

The three parts took 40 minutes.
