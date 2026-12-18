# A write's phases with a real network delay and a real disk

## Summary

- For #2648: three `benchmarks/durable` WAL nodes on an AWS c6id.metal, each node's log on its
  own instance-store NVMe drive, the Raft RPCs delayed with netem on loopback by 100 µs each way,
  as within one datacenter, and by 500 µs, as across availability zones. `raft-log`'s flush batch
  wait at 0 and at its default 1 ms; one client at 200 writes/s, and 16 and 256 clients paced at
  70% of their saturated rate. Three rounds, each row traced and untraced; every write of every
  traced run was split into hops, 3.3 million writes.
- **With one client, Openraft's own phases take 250 to 370 µs of a write at p50**, the HTTP RPC
  stack and every thread's wake-up included. The rest is netem, 206 or 1,016 µs both ways; the
  follower's flush worker, 142 to 174 µs, or 1,200 to 1,256 µs with the 1 ms wait; and the
  client's own HTTP hops, 318 to 362 µs. Openraft is 12 to 28% of a one-client write's mean.
- **Under load, the largest Openraft phase is waiting for the previous RPC.** The replication
  task sends one AppendEntries request at a time to each follower, so a new entry waits until the
  request in flight returns. With 16 clients that took 140 µs at p50 with 100 µs of netem and no
  flush wait, 446 µs with 500 µs of netem, and 691 and 1,123 µs with the 1 ms wait. The
  followers sync once per request at every load; the entries per request grow instead.
- **Streaming AppendEntries removes that wait** ([below](#with-streamed-appendentries), #2694).
  With 16 clients, replication start fell to 14 to 15 µs at p50, and a write's p50 by 22 to 53%.
  But each entry then travels and, without a flush wait, syncs alone: the followers synced 0.72
  to 0.99 times per write instead of 0.16 to 0.18, for 42 to 60% more CPU per write.
- **With 256 clients streaming cuts a write's p50 by 27 to 47%, for 110 to 203% more node CPU
  per write; a lone write gains little** ([below](#with-1-and-256-clients), #2708). With one
  client nothing waits for a request in flight, and the traced p50 changed by −5 to 0%. Without a
  flush wait the streamed 256-client runs stalled for up to 194 ms twice, each time when a node's
  raft-log closed its first WAL chunk. raft-log then evicted the chunk's 540,000 to 570,000 cached
  payloads in one call, holding the log ([below](#why-a-chunk-close-stalls-writes), #2732);
  evicting at most 8 per insert, drmingdrmer/raft-log#3, removed the stall.
- **Capping the requests in flight trades that latency back for CPU**
  ([below](#with-fewer-requests-in-flight), #2696). With 100 µs of netem and no flush wait, 2 in
  flight gave a p50 of 721 µs, against 688 with 64 and 885 one at a time, at the CPU per write of
  one at a time. With 500 µs it gave 1,835 µs, against 1,442 and 1,966. Most of the extra CPU of
  64 in flight goes with the followers' requests, not their syncs.
- **A flush wait pays only where each request carries about one entry**
  ([below](#flush-waits-below-1-ms), #2711). With 64 in flight and 100 µs of netem, 50 µs
  halved the follower syncs per write for a 7% higher traced p50 and 9% less CPU per write. With
  500 µs of netem, appends arrived 197 µs apart and 50 µs grouped few; 200 µs halved the syncs
  for 6% and 15%. With 2 in flight, whose requests already carried 2.5 to 4.8 entries, each wait
  raised the p50 by 4 to 71% for at most 8% less CPU, and 500 µs fell behind the load at 100 µs.
  At 1,250 to 12,489 writes/s ([below](#at-other-write-rates), #2727), a wait just above the
  gap between a follower's appends saved 11 to 18% of the CPU per write for 6 to 13% more p50;
  shorter waits added their length, and with 16 clients 750 µs and 1 ms fell behind at 12,489
  writes/s. The 500 µs wait's 24 to 61 ms p99 there is writes queued in the driver.
- **The request and the reply take 28 to 150 µs each beyond netem** at p50: HTTP, JSON and, for
  the request, the follower's intake. The request takes 43 to 48 µs with 16 clients, 98 to
  150 µs with one.
- **With one client the leader's intake and the request are slower than with 16, because the CPUs
  idle deeply between writes** ([below](#why-a-lone-write-is-slow), #2710). The intake took 10
  to 24 µs against 6, and the request 98 to 150 µs beyond netem against 43 to 48. With 5 ms
  between writes, every core of the socket can idle in C1E or C6, and then a write's first hops
  run at a lower clock and take 3 to 5 times as long. Disabling only C6 did not help, because the
  idle cores then used C1E. With C1E and C6 disabled, on every CPU or on just one core, a lone
  write took 523 to 538 µs at p50, below 16 clients' 594 to 597. The scheduler and the Tokio
  runtime are not the cause. A core wakes at 800 MHz once every core of its socket has idled for
  200 to 400 µs, and most wakes then take 0.5 to 1.5 ms to reach 3.5 GHz
  ([below](#the-clock-after-an-idle-gap), #2728). Keeping one core in C1 cost 10 to 11 W on the
  loaded package, and 92 W on the idle host, whose packages it kept out of package C6.
- **raft-log's default 1 ms flush wait is the largest part of every row that keeps it**: it holds
  each follower append 1.14 to 1.15 ms before its sync, and the request in flight with it. The
  sync itself took 89 to 187 µs at p50.
- **The driver limits the 256-client rows.** They saturated at 28,800 to 31,000 writes/s in all
  four profiles, with the driver at 8.1 to 9.0 of its 10 cores. At the paced rates, 70% of that,
  the driver used about 5.5 cores and the p50 was at most 24% above that of 2,000 writes/s, so
  the paced rows measure the cluster.
- **The cluster itself saturates at 55,695 to 103,530 writes/s**, measured with
  `bench-durable-load` ([below](#the-clusters-own-throughput-limit), #2709). Without a flush
  wait streaming stops at about 89,500 in every profile, below one at a time at 100 µs; with the
  1 ms wait and 256 clients it goes 1.4 and 1.7 times as far. Neither 89,500 nor 103,000 is a
  limit: there a WAL chunk close's stall first refused 5% of a step's writes
  ([below](#where-the-search-stops), #2730). Without chunk closes, streaming kept up with
  150,000 writes/s, and with the 1 ms wait the 256 clients stopped it at about 138,000.
- **`bench-durable-load`'s CPU per write triples from 16,000 to 20,000 writes/s**, from 64 to 79
  µs to 242 to 521: its 256 client tasks contend for the lock of the one channel they take
  arrivals from ([below](#bench-durable-loads-cpu), #2731).

## What was measured

The nodes are the WAL backend of `benchmarks/durable` with `--write-trace` (#2637, #2639, #2647):
each node stamps every step of each write on the host's monotonic clock, and
[`write_trace.py`](../../minimal/scripts/write_trace.py) splits each write into eight hops, four
of them into parts, and each append into its flush stages. #2684 sized each node's trace for the
run: `--write-trace-capacity` was the run's writes, warmup and drain included, plus 20%.

The Raft RPCs go through netem; nothing else does. [`results/netem.sh`](results/netem.sh) puts a
`prio` qdisc on `lo` whose band 1 holds a `netem delay` and sends every other packet to a FIFO
band; u32 filters send a packet to band 1 when its source or destination port is one of the
nodes' Raft ports, 42001 to 42003, or the echo probe's, 42999. The client's requests to the
leader and the control traffic are not delayed. [`results/echo_probe.rs`](results/echo_probe.rs)
times TCP round trips of 64 bytes, one every millisecond, on the probe's port:

| netem | round trip p50 | p99 | added each way |
| --: | --: | --: | --: |
| off | 39.9–40.1 µs | 48.0–49.1 µs | |
| 100 µs | 245.7–253.1 µs | 261.2–262.1 µs | 103 µs |
| 500 µs | 1,055–1,056 µs | 1,064–1,065 µs | 508 µs |

A write is split into phases, sums of hops and parts, and each phase's external delay is
subtracted per write:

| phase | hops or parts | external delay, subtracted per write |
| :-- | :-- | :-- |
| client HTTP | `client_to_leader`, `leader_to_client` | none: the driver and the leader's `/write` server |
| leader intake | `leader_intake` | |
| replication start | `replication_start` | |
| RPC to follower | `rpc_to_follower` | netem, the probe's added delay each way |
| follower flush | `follower_flush` | the flush worker: the quorum follower's `enqueued_to_flushed` for the write's append, its wait, write and sync until the callback |
| reply to leader | `follower_answer` to `response_decode` | netem |
| commit and apply | `reply_to_apply`, `apply_to_response` | |

What remains of a write without the client's HTTP hops, netem both ways and the flush worker is
called **Openraft** below: the phases of the leader and the follower, the HTTP RPC stack with
its JSON, the follower's `append()` call and its RaftCore handling the flush, and every thread's
wake-up between them. Each value is a percentile over a run's writes; a table cell is the median
of the three rounds. [`results/analyze_2648.py`](results/analyze_2648.py) computes them, and
[`results/tables.md`](results/tables.md) holds every round.

## Method

- **Host:** AWS c6id.metal in ap-southeast-1, 2 × Intel Xeon Platinum 8375C, 64 cores, 128
  CPUs, 256 GiB; Ubuntu 24.04, Linux 7.0.0-1021-aws; `intel_idle` with C1, C1E and C6 enabled,
  `performance` frequency governor. Four 1.7 TB instance-store NVMe drives, each ext4 with
  `noatime`: node N's log on drive N − 1, the outputs on the fourth.
  [`results/host-setup.sh`](results/host-setup.sh) prepares the host.
- **Pinning:** the three nodes ran on 22 cores of NUMA node 0, both threads of each, and the
  driver on the other 10 cores of that node.
- **Build:** `fc83cc58`, with #2684; `nightly-2026-11-20`, release. Each node has 16 Tokio
  workers; the WAL nodes' HTTP RPC client and server of #2676, one request at a time to each
  follower.
- **Driver:** `process_profile.py` under free-threaded Python 3.14.10, writes only, 256-byte
  payloads on 64 keys.
- **Rates:** [`results/calibrate-2648.sh`](results/calibrate-2648.sh) offered 2,000, 4,000, …
  writes/s for 8 s each until a row completed less than 95% of what was offered or its p50
  exceeded 10 ms; the paced rate is 70% of the most a row completed per second. One client ran
  at 200 writes/s.
- **Rows:** netem 100 and 500 µs × flush wait 0 and default × 1, 16 and 256 clients, each traced
  and untraced; 5 s warmup and 5 s drain, then 30 s measured, or 10 s for traced rows with more
  than one client. [`results/run-2648.sh`](results/run-2648.sh) runs three rounds, each probing
  netem first. The probe binary was missing during rounds 1 and 2; the added delay is the median
  of the round-3 probe and three probes after the grid, which agree within 4 µs.
- **Control:** after the grid, the one-client rows of both delays with flush wait 0 ran three
  rounds again with C6 disabled on every CPU ([`results/post-2648.sh`](results/post-2648.sh)).
- **fsync probe:** #2646's [`fsync_bench.rs`](../2026-12-09-wal-sync-on-shared-disk/results/fsync_bench.rs)
  on one drive, 6,000 records of 300 bytes every 5 ms.

## Results

### Saturation and the paced rates

With 16 clients a row saturates once every client always has a write outstanding: 16 writes per
write latency, such as 17,842 writes/s at about 0.9 ms. With 256 clients every profile stopped at 28,800 to 31,000 writes/s, the driver
then running 8.1 to 9.0 of its 10 cores. At the paced rates the untraced p50 was 0 to 24% above
the p50 of 2,000 writes/s with 256 clients, and with 16 clients −18 to +22%:

| netem | flush wait | clients | saturated writes/s | driver cores there | leader cores there | paced at | p50 µs at 2,000/s |
| --: | :-- | --: | --: | --: | --: | --: | --: |
| 100 µs | 0 | 16 | 17,842 | 3.8 | 1.3 | 12,489 | 753 |
| 100 µs | 0 | 256 | 31,041 | 9.0 | 1.9 | 21,728 | 819 |
| 100 µs | default | 16 | 5,543 | 1.3 | 0.4 | 3,880 | 2,883 |
| 100 µs | default | 256 | 30,092 | 8.7 | 1.5 | 21,064 | 2,883 |
| 500 µs | 0 | 16 | 7,235 | 1.7 | 0.5 | 5,064 | 2,097 |
| 500 µs | 0 | 256 | 30,474 | 8.9 | 1.6 | 21,331 | 2,097 |
| 500 µs | default | 16 | 3,989 | 1.1 | 0.3 | 2,792 | 3,801 |
| 500 µs | default | 256 | 28,776 | 8.1 | 1.4 | 20,143 | 3,932 |

Every step of the calibration is in [`results/tables.md`](results/tables.md).

### Every row

Untraced latency is the driver's, from each write's scheduled arrival, so it includes the 82 to
172 µs the driver takes to send; traced latency is the sum of a write's hops, from the send.

| delay | flush wait | clients | writes/s | untraced p50 | untraced p99 | traced p50 | traced p99 | CPU per write, untraced | splits |
| --: | :-- | --: | --: | --: | --: | --: | --: | --: | --: |
| 100 µs | 0 | 1 | 200 | 786–1,245 | 1,507–1,704 | 628–986 | 1,192–1,492 | 1,324–1,658 | 18,000 of 18,000 |
| 100 µs | 0 | 16 | 12,489 | 885–918 | 1,245–1,311 | 810–853 | 1,116–1,202 | 360–363 | 373,804 of 373,804 |
| 100 µs | 0 | 256 | 21,728 | 983–1,016 | 1,507–1,573 | 949–965 | 1,886–1,910 | 362–364 | 645,123 of 645,123 |
| 100 µs | default | 1 | 200 | 2,228–2,359 | 2,753 | 1,962–2,079 | 2,387–2,585 | 1,619–2,110 | 18,000 of 18,000 |
| 100 µs | default | 16 | 3,880 | 2,359–2,490 | 3,277–3,408 | 2,202–2,467 | 3,324–3,614 | 359–367 | 116,400 of 116,400 |
| 100 µs | default | 256 | 21,064 | 2,884–3,015 | 3,932–4,063 | 2,622–2,714 | 5,228–5,395 | 349 | 631,915 of 631,915 |
| 500 µs | 0 | 1 | 200 | 2,097–2,228 | 2,490–2,621 | 1,856–1,908 | 2,280–2,330 | 2,170–2,454 | 18,000 of 18,000 |
| 500 µs | 0 | 16 | 5,064 | 1,966–2,032 | 2,884 | 1,875–1,922 | 2,691–2,724 | 363–367 | 151,920 of 151,920 |
| 500 µs | 0 | 256 | 21,331 | 2,359–2,490 | 3,277–3,408 | 2,193–2,224 | 4,397–4,458 | 355–356 | 638,807 of 638,807 |
| 500 µs | default | 1 | 200 | 3,146–3,408 | 3,539–3,670 | 2,996–3,045 | 3,386–3,419 | 2,210–2,461 | 18,000 of 18,000 |
| 500 µs | default | 16 | 2,792 | 3,801–4,063 | 5,505–5,767 | 3,766–3,917 | 5,404–5,499 | 477–485 | 83,760 of 83,760 |
| 500 µs | default | 256 | 20,143 | 4,063–4,194 | 5,767–6,029 | 3,909–3,930 | 7,302–7,595 | 348–350 | 604,032 of 604,032 |

### Where a write's time goes

| delay | flush wait | clients | write p50 / p99 | client HTTP p50 | netem, both ways | flush worker p50 | Openraft p50 / p99 | Openraft mean, share of the write's |
| --: | :-- | --: | --: | --: | --: | --: | --: | --: |
| 100 µs | 0 | 1 | 893 / 1,429 | 318 | 206 | 142 | 248 / 493 | 242, 28% |
| 100 µs | 0 | 16 | 811 / 1,127 | 165 | 206 | 130 | 303 / 609 | 323, 38% |
| 100 µs | 0 | 256 | 949 / 1,895 | 217 | 206 | 135 | 368 / 829 | 406, 38% |
| 100 µs | default | 1 | 2,025 / 2,489 | 326 | 206 | 1,200 | 305 / 457 | 299, 15% |
| 100 µs | default | 16 | 2,463 / 3,607 | 172 | 206 | 1,214 | 860 / 1,757 | 883, 35% |
| 100 µs | default | 256 | 2,624 / 5,298 | 357 | 206 | 1,208 | 822 / 2,168 | 899, 30% |
| 500 µs | 0 | 1 | 1,882 / 2,315 | 358 | 1,016 | 174 | 332 / 511 | 329, 18% |
| 500 µs | 0 | 16 | 1,913 / 2,694 | 164 | 1,016 | 134 | 604 / 1,353 | 647, 33% |
| 500 µs | 0 | 256 | 2,207 / 4,422 | 320 | 1,016 | 156 | 672 / 1,814 | 747, 30% |
| 500 µs | default | 1 | 3,022 / 3,394 | 362 | 1,016 | 1,256 | 366 / 536 | 366, 12% |
| 500 µs | default | 16 | 3,845 / 5,450 | 187 | 1,016 | 1,192 | 1,354 / 2,724 | 1,368, 35% |
| 500 µs | default | 256 | 3,911 / 7,500 | 437 | 1,016 | 1,217 | 1,205 / 2,769 | 1,190, 28% |

The 1 ms flush wait adds 1.13 to 1.14 ms to a one-client write at p50 and 1.65 to 1.93 ms with
16 or 256 clients, where the replication task waits longer for the request in flight too.
raft-log holds each follower append 1,142 to 1,152 µs at p50 before it syncs, waiting for more
writes that, with one request at a time per follower, do not come. With the wait at 0 the flush
worker takes 127 to 185 µs at p50, 89 to 187 µs of it the sync. Alone on one drive, #2646's
fsync probe synced 300 bytes that grow a file in 161 µs at p50, 154 µs with three writers, and
300 bytes that overwrite in place in 66 µs, 35 µs with three.

### Each phase

The four tables give each phase's p50 and p99 with its external delay and the remainder, for each
delay, flush wait and client count. µs, median of the three rounds.

netem 100 µs each way, flush wait 0; netem added 103 µs each way:

| phase | 1 client p50 / p99 | 16 clients p50 / p99 | 256 clients p50 / p99 |
| :-- | --: | --: | --: |
| client HTTP | 318 / 545 | 165 / 269 | 217 / 919 |
| leader intake | 23.2 / 40.6 | 5.7 / 30.5 | 6.0 / 53.9 |
| replication start | 49.7 / 73.5 | 140 / 423 | 146 / 497 |
| &nbsp;&nbsp;of which `replication_wakeup` | 42.8 / 59.9 | 135 / 419 | 138 / 484 |
| RPC to follower | 209 / 304 | 150 / 169 | 162 / 227 |
| &nbsp;&nbsp;of which `follower_intake` | 7.5 / 35.3 | 7.1 / 13.3 | 8.0 / 17.0 |
| &nbsp;&nbsp;netem | 103 | 103 | 103 |
| &nbsp;&nbsp;remainder | 106 / 201 | 46.6 / 65.6 | 59.2 / 124 |
| follower flush | 154 / 288 | 149 / 213 | 159 / 226 |
| &nbsp;&nbsp;flush worker | 142 / 263 | 130 / 190 | 135 / 172 |
| &nbsp;&nbsp;remainder | 12.1 / 46.8 | 19.2 / 30.0 | 23.7 / 63.2 |
| reply to leader | 133 / 223 | 137 / 155 | 141 / 164 |
| &nbsp;&nbsp;netem | 103 | 103 | 103 |
| &nbsp;&nbsp;remainder | 28.2 / 120 | 33.8 / 51.5 | 38.1 / 60.3 |
| commit and apply | 23.4 / 86.0 | 54.2 / 97.3 | 75.0 / 192 |
| &nbsp;&nbsp;of which `response_wakeup` | 2.4 / 10.3 | 7.3 / 21.1 | 11.3 / 39.5 |
| **write** | **893 / 1,429** | **811 / 1,127** | **949 / 1,895** |

netem 100 µs each way, flush wait default:

| phase | 1 client p50 / p99 | 16 clients p50 / p99 | 256 clients p50 / p99 |
| :-- | --: | --: | --: |
| client HTTP | 326 / 557 | 172 / 431 | 357 / 2,247 |
| leader intake | 24.1 / 44.6 | 5.7 / 19.3 | 5.1 / 85.7 |
| replication start | 63.0 / 95.0 | 691 / 1,495 | 465 / 1,605 |
| &nbsp;&nbsp;of which `replication_wakeup` | 46.7 / 83.0 | 687 / 1,490 | 446 / 1,578 |
| RPC to follower | 253 / 301 | 151 / 294 | 203 / 373 |
| &nbsp;&nbsp;of which `follower_intake` | 19.7 / 32.9 | 7.5 / 24.8 | 11.6 / 22.0 |
| &nbsp;&nbsp;netem | 103 | 103 | 103 |
| &nbsp;&nbsp;remainder | 150 / 194 | 47.5 / 191 | 100 / 269 |
| follower flush | 1,214 / 1,367 | 1,235 / 1,380 | 1,261 / 1,431 |
| &nbsp;&nbsp;flush worker | 1,200 / 1,335 | 1,214 / 1,322 | 1,208 / 1,289 |
| &nbsp;&nbsp;remainder | 18.5 / 42.2 | 21.5 / 63.0 | 52.9 / 166 |
| reply to leader | 134 / 244 | 137 / 228 | 148 / 180 |
| &nbsp;&nbsp;netem | 103 | 103 | 103 |
| &nbsp;&nbsp;remainder | 30.5 / 141 | 33.5 / 125 | 44.7 / 73.2 |
| commit and apply | 24.1 / 97.9 | 58.7 / 215 | 128 / 384 |
| &nbsp;&nbsp;of which `response_wakeup` | 2.5 / 13.4 | 9.8 / 28.3 | 20.7 / 63.6 |
| **write** | **2,025 / 2,489** | **2,463 / 3,607** | **2,624 / 5,298** |

netem 500 µs each way, flush wait 0; netem added 508 µs each way:

| phase | 1 client p50 / p99 | 16 clients p50 / p99 | 256 clients p50 / p99 |
| :-- | --: | --: | --: |
| client HTTP | 358 / 579 | 164 / 326 | 320 / 1,846 |
| leader intake | 23.3 / 33.5 | 5.6 / 20.8 | 5.2 / 79.4 |
| replication start | 49.4 / 75.7 | 446 / 1,179 | 356 / 1,325 |
| &nbsp;&nbsp;of which `replication_wakeup` | 42.6 / 63.8 | 441 / 1,175 | 339 / 1,300 |
| RPC to follower | 606 / 696 | 551 / 575 | 592 / 730 |
| &nbsp;&nbsp;of which `follower_intake` | 20.6 / 36.6 | 7.1 / 13.9 | 10.6 / 19.9 |
| &nbsp;&nbsp;netem | 508 | 508 | 508 |
| &nbsp;&nbsp;remainder | 97.8 / 188 | 43.2 / 67.6 | 84.2 / 222 |
| follower flush | 207 / 333 | 154 / 210 | 207 / 329 |
| &nbsp;&nbsp;flush worker | 174 / 296 | 134 / 185 | 156 / 221 |
| &nbsp;&nbsp;remainder | 29.9 / 54.4 | 20.4 / 34.1 | 47.9 / 130 |
| reply to leader | 598 / 652 | 537 / 553 | 546 / 576 |
| &nbsp;&nbsp;netem | 508 | 508 | 508 |
| &nbsp;&nbsp;remainder | 90.5 / 144 | 28.8 / 45.5 | 38.4 / 67.9 |
| commit and apply | 74.2 / 123 | 56.1 / 93.6 | 117 / 332 |
| &nbsp;&nbsp;of which `response_wakeup` | 7.9 / 23.2 | 8.4 / 24.3 | 18.9 / 54.3 |
| **write** | **1,882 / 2,315** | **1,913 / 2,694** | **2,207 / 4,422** |

netem 500 µs each way, flush wait default:

| phase | 1 client p50 / p99 | 16 clients p50 / p99 | 256 clients p50 / p99 |
| :-- | --: | --: | --: |
| client HTTP | 362 / 577 | 187 / 662 | 437 / 3,350 |
| leader intake | 10.5 / 32.9 | 6.2 / 34.8 | 5.1 / 77.6 |
| replication start | 21.7 / 70.4 | 1,123 / 2,409 | 787 / 2,217 |
| &nbsp;&nbsp;of which `replication_wakeup` | 18.1 / 58.2 | 1,117 / 2,400 | 761 / 2,188 |
| RPC to follower | 620 / 700 | 553 / 709 | 620 / 825 |
| &nbsp;&nbsp;of which `follower_intake` | 22.0 / 38.9 | 7.5 / 29.3 | 13.2 / 25.2 |
| &nbsp;&nbsp;netem | 508 | 508 | 508 |
| &nbsp;&nbsp;remainder | 112 / 192 | 45.6 / 201 | 112 / 317 |
| follower flush | 1,289 / 1,401 | 1,216 / 1,407 | 1,285 / 1,454 |
| &nbsp;&nbsp;flush worker | 1,256 / 1,365 | 1,192 / 1,363 | 1,217 / 1,278 |
| &nbsp;&nbsp;remainder | 32.6 / 54.2 | 24.5 / 69.5 | 70.0 / 184 |
| reply to leader | 604 / 660 | 542 / 656 | 550 / 577 |
| &nbsp;&nbsp;netem | 508 | 508 | 508 |
| &nbsp;&nbsp;remainder | 95.8 / 153 | 34.3 / 148 | 42.6 / 69.3 |
| commit and apply | 72.8 / 116 | 64.2 / 314 | 154 / 370 |
| &nbsp;&nbsp;of which `response_wakeup` | 7.8 / 22.3 | 13.1 / 65.7 | 22.5 / 69.2 |
| **write** | **3,022 / 3,394** | **3,845 / 5,450** | **3,911 / 7,500** |

### Replication start: waiting for the request in flight

`replication_start` runs from the leader's append to its replication task sending the RPC; nearly
all of it is `replication_wakeup`, until the task reads the entries. With one client the task is
idle and wakes in 18 to 47 µs at p50. With more clients it is still waiting for the reply to its
previous request, because the WAL nodes' network sends one AppendEntries at a time per follower,
through `RaftNetworkV2`'s default `stream_append`. The wait grows with that request's round
trip:

| netem | flush wait | 16 clients | 256 clients | entries per follower append, 16 / 256 clients |
| --: | :-- | --: | --: | --: |
| 100 µs | 0 | 140 | 146 | 5.6–6.1 / 10.8–11.1 |
| 100 µs | default | 691 | 465 | 5.9–6.1 / 36.3–37.4 |
| 500 µs | 0 | 446 | 356 | 6.4–6.6 / 30.5–31.5 |
| 500 µs | default | 1,123 | 787 | 6.7–6.8 / 52.8–53.4 |

p50 µs. The leader appends about one entry at a time, 1.00 to 1.17 per append; each request
carries what arrived while the previous one was out, so the followers append, and sync, once per
request, 5.6 to 53 entries at a time. The entries per append are whole-run counts, warmup
included. The p99 of `replication_start` reached 0.4 to 2.4 ms, about one request's round
trip.

`RaftNetworkV2::stream_append`'s documentation describes this default and what a streaming
implementation gains: in the `compio-idle-spin` benchmark, with 500 µs each way over in-process
channels, it took a lone write from 2,115 to 1,071 µs at p50 and 16 clients from 7,605 to 14,848
writes/s. [With streamed AppendEntries](#with-streamed-appendentries) measures the WAL nodes after
#2694 gave them one.

### One client

With one write every 5 ms, the leader's intake, the request and the client's HTTP hops are
slower than with 16 clients. At p50 over the profiles, the intake took 10.5 to 24 µs against 5.6
to 6.2, the request 98 to 150 µs beyond netem against 43 to 48, and the client's HTTP hops 318
to 362 µs against 164 to 187. The reply and commit and apply were not slower. The
row with 100 µs of netem and no flush wait varied most between rounds, 628, 893 and 986 µs at
p50; the other one-client rows stayed within 120 µs.

With C6 disabled on every CPU, the one-client rows were no faster: 986 and 2,002 µs at p50 for the
two delays, against 893 and 1,882, with 894 to 1,055 and 1,954 to 2,160 µs between rounds.
With C6 disabled the idle CPUs used C1E, which slows a lone write as much:
[Why a lone write is slow](#why-a-lone-write-is-slow) splits it. The
[bounded-spin report](../2026-12-09-bounded-spin-before-park/report-full.md) measured a parked
thread on this host waking in 5 µs at p50.

### CPU per write

With 16 and 256 clients, the three nodes and the driver used 348 to 485 µs of CPU per write, the
leader 53 to 122 µs of it. With one client, 1.3 to 2.5 ms, of which the leader 0.6 to 1.1 ms: the
heartbeats, the replication tasks and the runtimes' idle work spread over 200 writes/s.

### Tracing cost

The trace adds a stamp under one mutex per step. Against the untraced run of the same round, a
traced run's mean service time was −13 to +11% with one client, +2 to +12% with 16 and +17 to
+23% with 256, at 20,000 to 21,700 writes/s. Little of it is the nodes': with 256 clients their
CPU per write changed by −1 to +2%, while the driver's rose 5 to 8%, because a traced run also
kept every write's history, `--history-every 1`, against one write in 128. The increase sat in
the tail: the 256-client p50 rose 0 to 15% and the p99 55 to 79%.

A later check on a 10-core M1 Max, every node's data on a RAM disk, separates the two
([`tables-trace-cost.md`](results/tables-trace-cost.md)). With the driver on Python 3.11, at 3,500
writes/s and 256 clients, keeping every write's history raised the mean service time by a median
39%, almost all in the tail, without the trace as much as with it. With the Rust load generator,
at 38,000 writes/s and the default sampling, the trace changed the mean service time by a median
−1% and the nodes' CPU per write by 0%. The extra time of the traced 256-client rows is thus
mostly the driver's, not the trace's.

## With streamed AppendEntries

#2694 made the WAL nodes stream AppendEntries: one upgraded HTTP connection per follower session,
up to 64 requests in flight, into the follower's `Raft::stream_append()`. The 16-client rows ran
again on a new c6id.metal, set up as above: three rounds, each row once with the node binary
before #2694 (`seq`, `1e91546c`) and once after it (`stream`, `19f3ff7a`), interleaved, at the
paced rates above. netem added 103 and 508 µs each way. The `seq` rows matched the grid's within
one histogram bucket at p50. Every table is in [`results/tables-stream.md`](results/tables-stream.md).

| netem | flush wait | write p50, seq / stream | write p99 | replication start p50 | follower syncs per write | CPU per write |
| --: | :-- | --: | --: | --: | --: | --: |
| 100 µs | 0 | 885–918 / 688 | 1,245 / 786 | 136 / 14 | 0.17–0.18 / 0.72–0.75 | 362–363 / 514–516 |
| 100 µs | default | 2,490–2,621 / 1,180–1,245 | 3,408 / 1,769–1,835 | 720 / 15 | 0.17 / 0.20 | 365–369 / 446–447 |
| 500 µs | 0 | 1,966 / 1,442 | 2,753–2,884 / 1,507 | 402 / 14 | 0.16 / 0.99 | 366–368 / 585–588 |
| 500 µs | default | 3,801–3,932 / 1,966–2,228 | 5,505 / 2,753 | 1,086 / 15 | 0.15 / 0.28 | 473–476 / 453–455 |

µs, ranges over the rounds. Write latencies are the untraced driver's; replication start is the
traced median; CPU is the three nodes' and the driver's.

- **The wait for the request in flight is gone.** Replication start took 14 to 15 µs at p50 in
  every row, against 136 to 1,086 µs. Openraft's phases took 81 to 129 µs at p50, against 294 to
  1,319 µs.
- **A write's p50 fell by 22 to 27% without a flush wait, and by 43 to 53% with the 1 ms wait.**
  Its p99 fell by 37 to 50%, all medians of the rounds.
- **Each entry now travels alone.** A request no longer collects the entries that arrive while
  the previous one is out, so the followers appended 1.0 to 1.1 entries at a time, against 5.5
  to 6.8. Without a flush wait each append also syncs almost alone, so the CPU per write rose by
  42 to 60%, mostly on the followers: 73 to 98 µs per write each, against 19 to 21.
- **raft-log's 1 ms wait now groups appends**: 3.5 to 5.0 per sync, 0.20 to 0.28 syncs per
  write. The CPU per write changed by +22% and −4%. The follower flush shrank, from 1,232 to 457
  µs and from 1,220 to 790 µs at p50, because an append that joins a batch already waiting waits
  less than 1 ms. A write still took 1.81 and 1.55 times as long at p50 as without the wait.
- **16 clients saturate later.** The search of [Saturation](#saturation-and-the-paced-rates)
  stopped at 23,339, 9,260, 11,297 and 6,232 writes/s, in the table's order, against 17,842,
  5,543, 7,235 and 3,989: 1.3 to 1.7 times.

### With 1 and 256 clients

The 1- and 256-client rows ran on another c6id.metal for #2708, set up as above, with the same
`seq` and `stream` binaries, three rounds, interleaved, at the grid's paced rates. The driver
sent one client's writes; `bench-durable-load` (#2688) sent the 256 clients', so that the
Python driver no longer limits them. netem added 103 and 508 µs each way. One traced run, round 3
of the streamed 256-client row with 500 µs and no wait, timed out reading the leader's write
trace; it ran again after the grid. The `seq` rows matched
the grid's 1-client p50 within one bucket, except −6% at 500 µs without a wait; its 256-client
rows were 11 to 14% faster than the grid's, which the Python driver sent. Every table is in
[`results/tables-stream-clients.md`](results/tables-stream-clients.md).

| netem | flush wait | clients | write p50, seq / stream | write p99 | replication start p50 | follower syncs per write | nodes' CPU per write |
| --: | :-- | --: | --: | --: | --: | --: | --: |
| 100 µs | 0 | 1 | 1,180–1,245 / 721–1,049 | 1,376–1,638 / 1,245–1,573 | 49 / 52 | 1.00 / 1.00 | 1,102–1,217 / 745–815 |
| 100 µs | default | 1 | 2,228–2,359 / 2,228 | 2,753 / 2,621 | 49 / 48 | 1.00 / 1.00 | 1,217–1,502 / 995–1,162 |
| 500 µs | 0 | 1 | 2,032–2,490 / 2,097–2,359 | 2,490–2,621 / 2,359–2,490 | 47 / 18 | 1.00 / 1.00 | 1,593–1,978 / 1,295–1,368 |
| 500 µs | default | 1 | 3,146–3,277 / 3,146 | 3,539–3,670 / 3,408–3,539 | 50 / 48 | 1.00 / 1.00 | 1,622–1,710 / 1,215–1,335 |
| 100 µs | 0 | 256 | 852–885 / 623 | 1,245 / 819 | 153 / 16 | 0.09–0.10 / 0.40–0.43 | 89–90 / 200–203 |
| 100 µs | default | 256 | 2,490 / 1,245–1,311 | 3,408–3,539 / 1,835–1,966 | 506 / 17 | 0.03 / 0.04 | 60–61 / 126–127 |
| 500 µs | 0 | 256 | 2,032–2,228 / 1,442 | 2,884–3,146 / 1,638 | 427 / 16 | 0.03 / 0.41–0.45 | 65–67 / 202–204 |
| 500 µs | default | 256 | 3,670 / 1,901–2,097 | 5,243 / 2,621–2,753 | 770 / 17 | 0.02 / 0.04 | 56–57 / 125–126 |

µs, ranges over the rounds, measured as in the table above, except the CPU: the three nodes' only,
because `bench-durable-load` used 417 to 508 µs per write, more than the nodes and than the
Python driver's 266 in the grid.

- **With 256 clients streaming removes the wait as with 16.** Replication start fell from 153 to
  770 µs to 16 to 17 at p50, and Openraft's phases from 348 to 1,137 µs to 102 to 241. A write's
  p50 fell by 27 to 31% without a flush wait and by 46 to 47% with the 1 ms wait, its p99 by 34 to
  48%, medians of the rounds.
- **The 256-client CPU doubles or triples.** The followers appended 1.41 to 1.48 entries at a
  time, against 10 to 51. The nodes' CPU per write rose by 124 and 203% without a flush wait,
  where the followers synced 0.40 to 0.45 times per write instead of 0.03 to 0.10, and by 110 and
  121% with it, where the wait grouped 17 to 18 appends per sync.
- **A lone write gains little.** With one write every 5 ms nothing is in flight to wait for:
  replication start took 47 to 52 µs at p50 with both transports, 18 in one row, most of it the
  replication task waking up. Streaming changed the traced p50 by −5 to 0% and the untraced
  median by −18 to +6%. The −18% is the row with 100 µs and no wait, whose traced p50 did not
  change and whose p50 in the grid varied from 786 to 1,245 µs. The request took 69 to 81 µs
  beyond netem at p50, against 106 to 143, and the nodes used 21 to 36% less CPU per write, the
  leader 30 to 38% less.
- **The streamed 256-client rows without a flush wait stalled twice per untraced run**, about 29
  and 31 s after the start: writes took up to 180 to 194 ms, and the full queue refused 3,025 to
  5,233 of the 639,930 to 651,840 offered, 0.5 to 0.8%. In a rerun of the 100 µs row, each stall
  began within 1 ms of a node's raft-log closing its first WAL chunk, the leader's first and the
  followers' 1.5 s later. A chunk closes at 1,048,576 records, chunked-wal's default; the
  leader's held 319 MB, under the 1 GiB size limit. raft-log writes a record per entry and per
  commit update, and here the commit, which needs a follower's sync, advances in steps of 2.3 to
  2.5 entries. No other row of this run stalled: its traced runs last 20 s, and its other
  untraced rows sync once per 10 to 50 entries or, with one client, write 6,000 entries. The
  stall is raft-log's next append evicting the closed chunk's cached payloads
  ([below](#why-a-chunk-close-stalls-writes)).

## With fewer requests in flight

#2696 lets the WAL nodes cap the streamed AppendEntries requests in flight per follower with
`--append-max-in-flight`. While that many are unanswered, the leader's new entries wait and go out
together in the next request. The 16-client rows ran again on another c6id.metal, set up as above:
three rounds, caps 2, 4 and 64, the transport's default, interleaved, with the flush wait at 0 and
at 200 µs. Each delay's rows ran at the paced rate of its no-wait row, 12,489 and 5,064 writes/s,
so the rows of one delay compare at one load. netem added 103 to 106 and 508 µs each way. The
cap-64 rows matched the `stream` rows above within 0.5%. Every table is in
[`results/tables-cap.md`](results/tables-cap.md); the `seq` rows are those above.

| netem | flush wait | in flight | write p50 | write p99 | replication start p50 | entries per follower append | follower syncs per write | CPU per write |
| --: | --: | :-- | --: | --: | --: | --: | --: | --: |
| 100 µs | 0 | `seq` | 885–918 | 1,245 | 136 | 5.52–5.81 | 0.17–0.18 | 362–363 |
| 100 µs | 0 | 2 | 721 | 950 | 66 | 2.60–2.65 | 0.38 | 365–368 |
| 100 µs | 0 | 4 | 688–721 | 819 | 41 | 1.48–1.51 | 0.65–0.67 | 415–419 |
| 100 µs | 0 | 64 | 688 | 786 | 14 | 1.05–1.07 | 0.71–0.78 | 512–513 |
| 100 µs | 200 µs | 2 | 1,245–39,846 | 2,097–83,886 | 197 | 6.69–6.94 | 0.12–0.13 | 334–337 |
| 100 µs | 200 µs | 4 | 1,016–1,114 | 1,442–1,507 | 77 | 3.04–3.34 | 0.15–0.17 | 357 |
| 100 µs | 200 µs | 64 | 786 | 1,049 | 15 | 1.09 | 0.19–0.22 | 439–441 |
| 500 µs | 0 | `seq` | 1,966 | 2,753–2,884 | 402 | 6.32–6.41 | 0.16 | 366–368 |
| 500 µs | 0 | 2 | 1,835 | 2,621 | 323 | 4.25–4.36 | 0.23–0.24 | 367–369 |
| 500 µs | 0 | 4 | 1,638 | 2,359 | 118 | 2.36–2.52 | 0.40–0.42 | 403–408 |
| 500 µs | 0 | 64 | 1,442 | 1,507 | 14 | 1.01 | 0.99 | 583–585 |
| 500 µs | 200 µs | 2 | 2,097–2,228 | 3,146 | 327 | 4.59–6.14 | 0.15–0.21 | 341–342 |
| 500 µs | 200 µs | 4 | 1,901–1,966 | 2,753 | 148 | 2.80–2.97 | 0.24–0.27 | 371–374 |
| 500 µs | 200 µs | 64 | 1,573 | 1,769 | 15 | 1.01 | 0.48–0.49 | 490–495 |

µs, ranges over the rounds, measured as in the table above.

- **A lower cap brings part of the wait back.** At p50, replication start took 66 and 41 µs with
  caps 2 and 4 at 100 µs of netem, and 323 and 118 µs at 500 µs, against 14 with 64.
- **Cap 2 is the cheapest gain at 100 µs.** Without a flush wait its requests carried 2.6
  entries, and a write's p50 and p99 were 18% and 24% below one at a time, for 1% more CPU per
  write. Cap 64 was 22% and 37% below, for 42% more.
- **At 500 µs a request is out about three times as long:** with cap 2, the p50s of the RPC, the
  follower flush and the reply add up to 1,193 µs, against 365. An entry waits longer for a free
  slot. Cap 2 cut the p50 by 7% for no extra CPU, cap 4 by 17% for 11% more, and cap 64 by 27%
  for 59%.
- **The 200 µs flush wait pays only with 64 in flight.** There it cut the CPU per write by 14 and
  16%, at 100 and 500 µs, for a p50 14 and 9% higher. With cap 4, and cap 2 at 500 µs, whose
  requests already carried several entries, it raised the p50 by 16 to 52% for 7 to 15% less CPU.
  Cap 2 with the wait fell behind at 100 µs in one round, whose p50 was 39.8 ms.
- **The extra CPU goes with the requests, not the syncs.** With the 200 µs wait, cap 64 at
  100 µs synced 0.19 to 0.22 times per write, about as often as one at a time, but its requests
  carried 1.09 entries, and its followers spent 46 to 48 µs per write, against 19 to 21. Without a
  wait the followers spent 30 to 32 µs per write at cap 2, 47 to 51 at cap 4 and 71 to 73 at
  cap 64.

## Flush waits below 1 ms

For #2711, [`results/run-cap.sh`](results/run-cap.sh) ran the 16-client rows again on a fifth
c6id.metal, set up as above, at `458f0426`: flush waits of 0, 50, 100, 200 and 500 µs, caps 2 and
64, three rounds, the waits and caps interleaved, each delay at its paced rate as above. netem
added 103 to 107 and 508 µs each way. The rows with 0 and 200 µs matched those
[above](#with-fewer-requests-in-flight) within one histogram bucket of p50 and 2% of CPU per
write, except that no round of cap 2 with 200 µs fell behind this time. Every table is in
[`results/tables-wait.md`](results/tables-wait.md).

| netem | in flight | flush wait | write p50 | write p99 | traced p50 | follower syncs per write | CPU per write |
| --: | --: | --: | --: | --: | --: | --: | --: |
| 100 µs | 64 | 0 | 688 | 786 | 591–596 | 0.74–0.79 | 516–520 |
| 100 µs | 64 | 50 µs | 721 | 885–918 | 631–643 | 0.40–0.42 | 470–477 |
| 100 µs | 64 | 100 µs | 754 | 918 | 661–664 | 0.31–0.32 | 459–464 |
| 100 µs | 64 | 200 µs | 786–819 | 1,049 | 704–729 | 0.20–0.23 | 442–448 |
| 100 µs | 64 | 500 µs | 1,016–1,180 | 1,507–26,214 | 986–1,002 | 0.10–0.11 | 415–428 |
| 100 µs | 2 | 0 | 721 | 950 | 633–638 | 0.38–0.40 | 369–374 |
| 100 µs | 2 | 50 µs | 852 | 1,114 | 760–768 | 0.29–0.31 | 353–356 |
| 100 µs | 2 | 100 µs | 950 | 1,311–1,376 | 865–875 | 0.19–0.22 | 347–349 |
| 100 µs | 2 | 200 µs | 1,245–1,311 | 2,032–2,490 | 1,078–1,133 | 0.13–0.15 | 340–343 |
| 100 µs | 2 | 500 µs | 109,052–113,246 | 117,441 | 1,461–1,732 | 0.10–0.11 | 334–347 |
| 500 µs | 64 | 0 | 1,442 | 1,507 | 1,347–1,352 | 1.00 | 581–587 |
| 500 µs | 64 | 50 µs | 1,573 | 1,638 | 1,471–1,475 | 0.86–0.96 | 553–561 |
| 500 µs | 64 | 100 µs | 1,573 | 1,704–1,769 | 1,484–1,490 | 0.69–0.70 | 524–526 |
| 500 µs | 64 | 200 µs | 1,573 | 1,769 | 1,431–1,437 | 0.50 | 498–501 |
| 500 µs | 64 | 500 µs | 1,704 | 2,228 | 1,595–1,597 | 0.29 | 463–466 |
| 500 µs | 2 | 0 | 1,835–1,966 | 2,621–2,753 | 1,715–1,847 | 0.21–0.23 | 369–372 |
| 500 µs | 2 | 50 µs | 1,901–1,966 | 2,753 | 1,779–1,836 | 0.23–0.26 | 366–369 |
| 500 µs | 2 | 100 µs | 1,901 | 2,753 | 1,765–1,786 | 0.25–0.27 | 359–361 |
| 500 µs | 2 | 200 µs | 2,097–2,228 | 3,146 | 1,963–1,981 | 0.16–0.18 | 344–351 |
| 500 µs | 2 | 500 µs | 2,490 | 5,505–6,816 | 2,303–2,396 | 0.14–0.17 | 342–344 |

µs, ranges over the rounds, measured as in the tables above. The driver's p50 and p99 come from
histogram buckets 3 to 6% apart; the traced p50 is exact.

- **With 64 in flight, a wait of 50 to 200 µs trades a little latency for fewer syncs.** Each
  request carried 1.00 to 1.06 entries, so without a wait a follower synced about once per
  request. At 100 µs of netem, 50 µs cut the follower syncs per write from 0.74–0.79 to 0.40–0.42
  and the CPU per write by 9%, for a traced p50 7% higher. 100 µs cut the CPU by 12% for 11%, and
  200 µs by 14% for 20%.
- **A wait shorter than the gap between appends groups little.** At 500 µs of netem and 5,064
  writes/s, each follower received an append about every 197 µs. With 64 in flight, 50 µs grouped
  1.04 to 1.16 appends per sync and cut the CPU per write by 5%; 200 µs grouped 2.00, half the
  syncs, and cut it by 15%. The traced p50 rose 9% with 50 µs and 6% with 200 µs. At 100 µs of
  netem and 12,489 writes/s the gap was about 80 µs, and 50 µs already grouped 2.29 to 2.42.
- **With 2 in flight a wait mostly adds latency.** Without a wait each request already carried
  2.5 to 2.6 entries at 100 µs of netem and 4.3 to 4.8 at 500 µs. At 100 µs, 50 µs raised the
  traced p50 by 20% for 5% less CPU per write, and 200 µs by 71% for 8% less. At 500 µs, 50 and
  100 µs raised it by 4% for 1 and 3% less CPU, and the syncs per write did not fall: 0.23 to 0.27
  against 0.21 to 0.23.
- **At 100 µs of netem, 2 in flight without a wait matches 64 with one for less CPU.** It had the
  p50 of 64 in flight with 50 µs, 721 µs by the driver, at 21% less CPU per write: 369 to 374 µs
  against 470 to 477. At 500 µs, 64 in flight with 200 µs had a 14% lower p50 than 2 without a
  wait, for 35% more CPU.
- **500 µs raises the tail and can fall behind.** With 64 in flight it cut the syncs to 0.10–0.11
  and 0.29 per write and the CPU by 18 and 21%, for a traced p50 67 and 18% higher; at 100 µs of
  netem two of its three rounds had a p99 of 24 and 26 ms. With 2 in flight at 100 µs of netem it
  fell behind in every round, completing 9,213 to 9,906 of 12,489 writes/s at a p50 of 109 to
  113 ms.

### At other write rates

For #2727, [`results/run-cap.sh`](results/run-cap.sh) ran the 16-client rows with 64 in flight
again on a sixth c6id.metal, set up as above, at `76cc54f6`: three paced rates per delay, flush
waits of 0 to 1,000 µs, three rounds, the rates and waits interleaved. The highest rate of each
delay is the grid's, as above. netem added 103 to 107 and 507 to 508 µs each way. Those rows
matched #2711's within 2% of traced p50, except the 500 µs wait at 100 µs of netem, 11% higher.
Every table is in [`results/tables-wait-rates.md`](results/tables-wait-rates.md). The gap below
is the time between a follower's appends when each request carries one write.

Each wait's traced p50 / CPU per write against no wait, medians of the rounds:

| netem | writes/s | gap | 50 µs | 100 µs | 200 µs | 500 µs | 750 µs | 1,000 µs |
| --: | --: | --: | --: | --: | --: | --: | --: | --: |
| 100 µs | 3,000 | 333 µs | +18% / +0% | +27% / −1% | +49% / −6% | +53% / −14% | +92% / −17% | +89% / −19% |
| 100 µs | 6,000 | 167 µs | +19% / −6% | +21% / −9% | +30% / −14% | +58% / −18% | +87% / −21% | +108% / −24% |
| 100 µs | 12,489 | 80 µs | +7% / −9% | +12% / −11% | +19% / −15% | +87% / −20% | behind | behind |
| 500 µs | 1,250 | 800 µs | +6% / −7% | +9% / −18% | +16% / −26% | +39% / −29% | +58% / −5% | +47% / −6% |
| 500 µs | 2,500 | 400 µs | +8% / −5% | +12% / −5% | +19% / −4% | +13% / −18% | +33% / −21% | +49% / −22% |
| 500 µs | 5,064 | 197 µs | +9% / −6% | +11% / −11% | +6% / −16% | +19% / −21% | +33% / −25% | +32% / −26% |

Follower syncs per write, median of the rounds and both followers:

| netem | writes/s | 0 µs | 50 µs | 100 µs | 200 µs | 500 µs | 750 µs | 1,000 µs |
| --: | --: | --: | --: | --: | --: | --: | --: | --: |
| 100 µs | 3,000 | 1.00 | 1.00 | 1.00 | 0.86 | 0.50 | 0.33 | 0.25 |
| 100 µs | 6,000 | 1.00 | 0.75 | 0.60 | 0.45 | 0.25 | 0.18 | 0.14 |
| 100 µs | 12,489 | 0.78 | 0.40 | 0.32 | 0.22 | 0.09 | 0.06 | 0.06 |
| 500 µs | 1,250 | 1.00 | 1.00 | 1.00 | 1.00 | 0.92 | 0.63 | 0.52 |
| 500 µs | 2,500 | 1.00 | 1.00 | 1.00 | 1.00 | 0.50 | 0.37 | 0.33 |
| 500 µs | 5,064 | 1.00 | 0.94 | 0.69 | 0.50 | 0.29 | 0.20 | 0.17 |

- **A wait well below the gap adds its length and groups little.** At 3,000 writes/s and
  100 µs of netem, 50 and 100 µs left 1.00 syncs per write, and the follower flush took 211 and
  259 µs at p50 against 108 without a wait; at 1,250 and 2,500 writes/s with 500 µs of netem,
  waits up to 200 µs did the same. Each wait cost about 50 µs beyond its length, the default
  timer slack of a Linux thread. Appends do not arrive evenly, so at higher rates a wait below
  the gap still grouped some: 50 µs gave 0.75 syncs per write at 6,000 writes/s and 0.40 at
  12,489.
- **A wait just above the gap saved the most CPU per latency.** 200 µs at 5,064 writes/s and
  500 µs of netem halved the syncs for 6% more p50 and 16% less CPU per write, and 500 µs at
  2,500 for 13% and 18%. At 12,489 writes/s and 100 µs, 100 µs cut the CPU by 11% for 12%. At
  3,000 and 6,000 writes/s with 100 µs of netem every wait that saved CPU raised the p50 by 19%
  or more, because a wait is a larger part of a 540 µs write than of a 1,340 µs one.
- **Longer waits save less for more.** Above the gap a sync covered about 1 + wait / gap appends:
  with the 1 ms wait, 4.00 at 3,000 writes/s and 7.08 to 7.30 at 6,000. Going from 500 µs to 1 ms
  cut the CPU per write by 5 and 6 more points at those rates, for 36 and 50 more points of p50.
- **750 µs and 1 ms fall behind at 12,489 writes/s and 100 µs of netem.** They completed 10,558
  to 10,776 and 9,022 to 9,178 writes/s, at a p50 of 96 to 117 ms. Traced, a write took 1,334 and
  1,588 µs at p50, above 1,281 µs, 16 / 12,489 s, the most a write may take on average for 16
  clients to keep up.
- **The 500 µs wait's tail is the driver's queue, not a WAL chunk.** At 12,489 writes/s and
  100 µs of netem its p99 was 33.6 to 60.8 ms over the sweep's rounds, and 24.1 to 52.4 ms in
  three more rounds that recorded every write. In those, the writes over 5 ms came in 6 to 9
  bursts per run, and they waited in the driver's queue: a write's p99 from its scheduled
  arrival to its dispatch was 23 to 50 ms, from dispatch to response 1.38 to 1.44 ms. A write
  took 969 to 1,021 µs on average, so the 16 clients were 76 to 80% busy, and the queue reached
  422 to 684 writes. These runs do not show what slowed the writes at the start of each burst.
  No node created a second WAL chunk file, so #2732's stall played no part.
- **At 1,250 writes/s and 500 µs of netem, 100 to 500 µs cut the CPU per write by 18 to 29%**,
  with 0.92 to 1.00 syncs per write, and 750 µs and 1 ms by 5 to 6%. At that rate the no-wait
  row used 884 µs per write, against 582 at 5,064 writes/s, and varied from 817 to 984 µs
  between rounds; these runs do not show where the saving comes from.

Four runs of the first round failed because a node could not bind its port, which an outgoing
connection had taken; `host-setup.sh` now reserves the nodes' ports, and the four ran again after
the sweep.

## The cluster's own throughput limit

For #2709, [`results/calibrate-limit.sh`](results/calibrate-limit.sh) ran the search of
[Saturation](#saturation-and-the-paced-rates) on a third c6id.metal, set up as above, with
`bench-durable-load` sending the writes on 8 Tokio workers: 256 and 1,024 clients, the `seq` and
`stream` binaries of the streamed rows, offers of 8,000 to 112,000 writes/s for 8 s each, one
round. The saturated rate is the most a step completed per second; in every profile that was the
first step that fell short. Every step is in [`results/tables-limit.md`](results/tables-limit.md).

| netem | flush wait | clients | saturated writes/s, seq / stream | leader cores there | `bench-durable-load` cores there |
| --: | :-- | --: | --: | --: | --: |
| 100 µs | 0 | 256 | 103,262 / 89,289 | 3.46 / 4.14 | 6.04 / 6.41 |
| 100 µs | 0 | 1,024 | 103,530 / 89,331 | 3.45 / 4.10 | 6.54 / 6.44 |
| 100 µs | default | 256 | 72,536 / 103,125 | 2.35 / 3.97 | 3.15 / 5.99 |
| 100 µs | default | 1,024 | 102,898 / 102,888 | 3.33 / 3.93 | 6.25 / 6.51 |
| 500 µs | 0 | 256 | 86,284 / 89,285 | 2.71 / 4.10 | 3.78 / 6.24 |
| 500 µs | 0 | 1,024 | 103,438 / 89,597 | 3.41 / 4.12 | 6.36 / 6.45 |
| 500 µs | default | 256 | 55,695 / 92,421 | 1.78 / 3.22 | 2.48 / 4.09 |
| 500 µs | default | 1,024 | 90,750 / 103,444 | 2.98 / 3.96 | 4.28 / 6.52 |

The driver's cores there are `bench-durable-load`'s plus at most 0.01 of its own.

- **The cluster saturates at 55,695 to 103,530 writes/s**, 1.8 to 3.6 times the 28,800 to 31,000
  at which the Python driver stopped the grid's 256-client rows.
- **Without a flush wait streaming saturates at 89,285 to 89,597 in every profile**, against
  86,284 to 103,530 one at a time. There the three streamed nodes spent 73 to 74 µs of CPU per
  write, against 38 to 43, as in the paced rows, where each streamed entry travelled alone.
- **With the 1 ms wait streaming saturates higher with 256 clients**, 1.4 and 1.7 times, where
  one at a time stops on its p50 of 17.8 and 22.0 ms. With 1,024 clients the two match at
  100 µs, and streaming is 14% higher at 500 µs.
- **More clients help one at a time.** With 1,024 clients its 500 µs saturation rose from
  86,284 to 103,438 without a wait and from 55,695 to 90,750 with it. Streaming gained at most
  12%.
- **Seven profiles of both transports stop between 102,888 and 103,530 writes/s**, with the
  leader at 3.3 to 4.0 cores. The stall of a WAL chunk close stops them there, and the four
  streamed profiles without a wait at 89,285 to 89,597 ([below](#where-the-search-stops)).
- **`bench-durable-load` is not the limit.** Rerun with 16 workers, each 256-client profile's
  saturated step completed −5 to +8% as many writes. Its cores do not follow the load: 0.4 to
  1.2 below 20,000 writes/s, then 4.4 to 6.1 at 20,000, where its client tasks start to contend
  for their queue's lock ([below](#bench-durable-loads-cpu)).
- **1,024 clients need more open files.** Each client holds a connection to the leader, so with
  the default limit of 1,024 the leader exited with "Too many open files" in every profile, at
  12,000 or 16,000 writes/s; `calibrate-limit.sh` raises the limit to 65,536.

### Where the search stops

For #2730, `calibrate-limit.sh` searched four of these profiles again, on a seventh c6id.metal,
set up as above, at `0136ac73`: with `seq` and `stream`, steps of 1,000 or 2,000 writes/s, three
rounds. [`results/run-profiled.sh`](results/run-profiled.sh) then offered more for 20 s, with the
leader's threads sampled; and a node with 8 Mi records per chunk instead of 1 Mi, so that no
chunk closes, ran the search and 20 s runs again. Every table is in
[`results/tables-limit-fine.md`](results/tables-limit-fine.md).

| profile | saturated writes/s, #2709 / finer steps | completed in 20 s past it, at offered | without chunk closes |
| :-- | --: | --: | --: |
| `seq`, no wait, 1,024 clients | 103,530 / 93,575–93,713 | 119,581 at 128,000 | |
| `stream`, no wait, 256 clients | 89,289 / 83,846–84,108 | 104,700 at 112,000 | 150,001–150,010 at 150,000 |
| `stream`, 1 ms wait, 256 clients | 103,125 / 91,998–92,006 | | 136,797–138,734 at 140,000–150,000 |
| `stream`, no wait, 1,024 clients, 500 µs | 89,597 / 84,645–84,733 | | |

100 µs of netem unless noted.

- **Neither plateau is a limit of the cluster.** In #2709's search, the seven profiles near
  103,000 writes/s first completed under 95% of an offer at the 112,000 step, and the four near
  89,300 at the 96,000 step. With finer steps the same profiles stopped lower, at 83,846 to
  93,713 writes/s, each within 0.3% over three rounds. Offered more for 20 s, the cluster
  completed more, while the full queue refused 5.9 to 6.6% of every offer from 88,000 writes/s
  with `stream` and from 100,000 with `seq`.
- **The refused writes are the chunk-close stall of #2732**
  ([below](#why-a-chunk-close-stalls-writes)). Without chunk closes the streamed profile without
  a wait refused none of 112,000 to 150,000 writes/s. With them a chunk closed every 8 to 10 s at
  these rates, and writes then waited up to 270 to 390 ms over 0.6 to 0.8 s while the queue
  refused what arrived. In runs of #2732's instrumented node at 96,000 to 128,000 writes/s, each
  close left 847,051 to 895,610 evictable payloads, which raft-log 0.4.8 evicted in 206 to 311 ms
  per node. A search step offers writes for 8 s after a 3 s warmup, so a step that holds a close
  loses more than the 5% it may.
- **Without chunk closes the streamed cluster kept up with 150,000 writes/s without a wait**,
  the highest offer: every step of both rounds completed it, at a p50 of 1,114 µs and a p99 of
  3.1 to 3.7 ms, and 20 s runs refused no write. The leader used 5.3 cores there, none of its
  threads over 0.34 of one.
- **With the 1 ms wait the 256 clients stop it at about 138,000 writes/s.** It completed every
  offer up to 130,000, then 136,797 to 138,734. Each client has one write in flight, and a write
  took 1.84 ms at p50 from its dispatch, so 256 clients send about 139,000 writes/s at most; the
  rest waited in the queue, 7.3 ms at p50. The leader used 4.7 cores, none of its threads over 0.30.
- **The bounded eviction of drmingdrmer/raft-log#3 helps at 96,000 writes/s and hurts at
  128,000.** In 20 s runs at main it refused 2.8 to 3.9% of 96,000 writes/s, against 5.9 to 6.0%
  with 0.4.8, 5.3 to 5.5% of 112,000 against 6.1 to 6.2%, and 8.4 to 8.6% of 128,000 against 6.6
  to 6.9%: after each close its inserts stayed slower for 1.5 to 2 s, at a p99 of about 22 ms.

### `bench-durable-load`'s CPU

For #2731, [`results/run-profiled.sh`](results/run-profiled.sh) ran `bench-durable-load` with 256
clients against the `stream` binary, with 100 µs of netem and the 1 ms flush wait, offering 8,000
to 32,000 writes/s for 20 s, far below the cluster's limit. It ran with 8 Tokio workers and with
its default, one per CPU of the driver, 20, two rounds, on a seventh c6id.metal, set up as above,
at `0136ac73`. Each run sampled the generator's threads over 10 s of the measured window, and six
more runs sampled it with `perf record` at 999 Hz. Every table is in
[`results/tables-load-cpu.md`](results/tables-load-cpu.md).

| workers | writes/s | µs per write | context switches per write |
| :-- | --: | --: | --: |
| 8 | 8,000 to 16,000 | 64 to 77 | 4.2 to 4.8 |
| 8 | 18,000 | 87 to 105 | 5.3 to 5.9 |
| 8 | 20,000 | 242 to 256 | 10.1 to 12.0 |
| 8 | 32,000 | 174 | 7.7 to 7.8 |
| 20 | 8,000 to 16,000 | 65 to 79 | 4.2 to 4.7 |
| 20 | 20,000 | 326 to 521 | 12.3 to 20.9 |
| 20 | 32,000 | 321 to 341 | 12.4 to 13.8 |

µs per write by function, from `perf record`, with 8 workers:

| | 16,000 writes/s | 20,000 writes/s |
| :-- | --: | --: |
| locks: `Mutex::lock_contended`, the kernel's futex and spin locks | 4 | 104 |
| flume, the arrival queue | 2 | 38 |
| Tokio's scheduler | 8 | 23 |
| HTTP client: hyper, reqwest | 11 | 12 |
| JSON, allocation, kernel network | 16 | 13 |
| other kernel | 14 | 29 |
| other: libc, the generator's own code | 21 | 23 |
| total | 76 | 242 |

- **Up to 16,000 writes/s the generator uses 64 to 79 µs per write**, with either worker count:
  11 µs in its HTTP client, 15 to 16 in JSON, allocation and the kernel's network code, and the
  rest spread over Tokio, the kernel and its own code.
- **From 18,000 to 20,000 writes/s its client tasks contend for the arrival queue's lock.** All
  256 clients wait for the next arrival in `recv_async()` on one flume channel, and each poll of
  it takes the channel's mutex. At 20,000 writes/s, 97% of the samples in
  `Mutex::lock_contended` came from those polls, and the locks took 104 of 242 µs per write, with
  38 more in flume itself, against 4 and 2 of 76 at 16,000. The losers sleep in the kernel and are
  woken again, so the context switches per write double. At 18,000 writes/s some runs were past
  the step: the profiled one with 8 workers, at 212 µs per write, and one of the two rounds with
  20, at 305.
- **More workers make it worse.** With 20 workers the kernel's futex and spin locks alone took
  101 µs per write at 20,000 writes/s, and the generator used 326 to 521 µs per write.
- **Past the step the cost per write falls again**, to 174 µs with 8 workers at 32,000 writes/s,
  because the cores stay about the same, 4.8 to 5.6, while the writes grow. A queue per client
  task, or a channel whose receive takes no lock, would avoid the contention; neither was tried.

## Why a lone write is slow

For #2710, [`results/run-lone.sh`](results/run-lone.sh) reran the one-client row with 100 µs of
netem and no flush wait on a fourth c6id.metal, set up and pinned as above, at `29f4a7b1`, which
streams AppendEntries. Every run was traced, the one-client runs 6,000 writes each, and each
variant changed one thing:

| variant | change from the one-client row |
| :-- | :-- |
| `base` | none |
| `w1` | one Tokio worker per node, not 16 |
| `own-cores` | each node pinned to its own 7 of the 22 cores |
| `sched` | `perf sched record` over 5 s of the run |
| `poll` | every idle state but POLL disabled on every CPU |
| `c1` | C1E and C6 disabled on every CPU, so that C1 is the deepest |
| `no-c1e`, `no-c6` | only C1E, or only C6, disabled on every CPU |
| `c1-nodes`, `c1-driver`, `c1-one` | C1E and C6 disabled on the nodes' 22 cores, the driver's 10, or one driver core |
| `max-freq` | every CPU's lowest allowed frequency raised to its highest, 3.5 GHz |
| `c16` | 16 clients at the grid's paced 12,489 writes/s, for reference |

The runs went in four batches of two or three rounds. In the last three, turbostat recorded each
CPU's clock and idle residency for 20 s of each run. The first batch ran in two invocations into
one directory, so its round 1 and 2 netem probes are the second's; the probes gave 103 to 107 µs
each way. A write over 700 µs is called slow below: with C1 the deepest state, one run's p95 was
570 µs. [`results/analyze_lone.py`](results/analyze_lone.py) computes the tables, and
[`results/tables-lone.md`](results/tables-lone.md) holds every run.

| variant | runs | slow writes | traced write | client HTTP | leader intake | request beyond netem | Openraft | nodes' clock while busy |
| :-- | --: | --: | --: | --: | --: | --: | --: | --: |
| `c16` | 4 | 0–1% | 594–597 | 156–157 | 5.9 | 15.5–19.2 | 91–99 | 3,498 |
| `base` | 8 | 46–72% | 586–921 | 141–334 | 8.7–21.4 | 25.3–79.2 | 106–230 | 1,561–2,017 |
| `sched` | 2 | 36–76% | 556–878 | 137–322 | 7.7–28.7 | 25.0–81.9 | 104–221 | |
| `w1` | 2 | 85–92% | 826–902 | 316–329 | 16.7 | 64.4–72.4 | 188–216 | |
| `own-cores` | 2 | 79–89% | 834–966 | 323 | 21.7–21.9 | 63.6–82.8 | 195–249 | |
| `max-freq` | 3 | 67–79% | 840–851 | 322–328 | 21.1–22.5 | 64.4–66.0 | 195–197 | 1,634–1,802 |
| `no-c1e` | 3 | 34–91% | 546–952 | 134–344 | 7.3–22.1 | 19.7–84.2 | 91–226 | |
| `no-c6` | 3 | 38–79% | 550–945 | 151–330 | 7.0–21.3 | 21.5–79.6 | 91–231 | 1,528–2,190 |
| `poll` | 3 | 0% | 541–550 | 141–144 | 6.6–7.0 | 18.8–22.4 | 89–95 | |
| `c1` | 6 | 0% | 524–538 | 129–136 | 6.3–6.7 | 16.4–22.2 | 78–93 | 3,500 |
| `c1-nodes` | 3 | 0% | 523–531 | 130–133 | 6.3–6.7 | 20.4–21.3 | 88–89 | 3,500 |
| `c1-driver` | 3 | 0–1% | 532–537 | 132–135 | 6.5–6.7 | 20.9–21.5 | 92–94 | 3,426–3,456 |
| `c1-one` | 2 | 0–4% | 534 | 131–133 | 6.5–6.9 | 17.8–21.6 | 87–94 | 3,447–3,454 |

p50 µs over each run's traced writes, ranges over the runs. The clock is turbostat's, MHz,
weighted by busy time over 20 s, where recorded.

- **A lone write is either fast or slow.** In `base` 46 to 72% of the writes were slow, mixed
  within every run. At p50 the slow writes of `base` and `sched` took 879 to 1,081 µs and the
  others 536 to 542. The share of slow writes sets a run's p50. This matches the grid's row, whose
  p50 varied from 628 to 986 µs between rounds.
- **A slow write loses its time in the hops after the 5 ms idle gap.** Against the fast writes of
  the same runs, at p50, netem included:
  - the client's request to the leader took 255 to 277 µs against 63 to 65;
  - the leader's intake took 22 to 31 µs against 6.5 to 6.9;
  - replication start took 52 to 65 µs against 15 to 16;
  - the request to the follower took 180 to 191 µs against 125 to 126.

  The follower's flush and reply took 242 to 394 µs against 231 to 235. The commit, the apply
  and the response to the client took 16 to 36, 5.7 to 7.7 and 68 to 73 µs, against 15 to 17,
  5.6 to 6.1 and 67 to 69.
- **The CPUs run below their clock.** In the runs with slow writes, turbostat saw the nodes' CPUs
  at 1,528 to 2,190 MHz while busy. In the runs without, they ran at 3,426 to 3,500 MHz, and at
  3,498 with 16 clients; 3,500 is the processor's highest clock.
- **Either deep idle state slows a lone write.** With C1E and C6 disabled on every CPU, or every
  state but POLL, no run had slow writes. A lone write took 524 to 550 µs at p50, below 16
  clients' 594 to 597. With only C6 disabled, the idle CPUs spent 99% of their time in C1E, and
  38 to 79% of the writes were slow; with only C1E disabled, 34 to 91%. So the grid's C6 control
  was no faster.
- **One core is enough.** With C1E and C6 disabled on one core of the socket, 2 of its 64 CPUs,
  0 to 4% of the writes were slow. The nodes' CPUs ran at 3,447 to 3,454 MHz while idling 98.4 to
  98.7% of the time in C6. So the clock drops only when no core of the socket stays in C1 or
  shallower. turbostat counted no time in package C6, nor in package C2 in the four runs that
  recorded it.
- **A higher frequency floor does not help.** With every CPU's lowest allowed frequency at
  3.5 GHz, 67 to 79% of the writes were slow, and the nodes ran at 1,634 to 1,802 MHz.
- **The scheduler and the runtime are not the cause.** `perf sched latency` measured 7 µs on
  average from a Tokio worker's wake-up to its running, and 6 to 7 µs for raft-log's
  `chunked_wal_flush_worker` threads. It measured the same in a run with 36% slow writes and in
  one with 76%. With one Tokio worker per node, 85 to 92% of the writes were slow; with each node
  on its own cores, 79 to 89%.
- **Without slow writes, Openraft's own phases take less than half as long.** They took 78 to
  95 µs at p50 in the runs without slow writes, against 170 to 249 in the runs where most writes
  were slow, and 91 to 99 with 16 clients. The grid's one-client values above were measured with
  C1E and C6 enabled, so they include the slow writes.

### The clock after an idle gap

For #2728, the scripts below ran on the c6id.metal of [#2727's runs](#at-other-write-rates),
before and after them, with nothing else running unless noted.
[`results/wake_probe.rs`](results/wake_probe.rs) sleeps for a gap with `clock_nanosleep`, then
times slices of a fixed loop. A slice's speed is 1.00 at the
3.5 GHz the loop reached after 200 ms of spinning, and 0.23 at 800 MHz, the processor's lowest
clock. Every CPU's frequency request, `IA32_HWP_REQUEST`, asked for 3.5 GHz as both minimum and
maximum. Bit 1 of `MSR_POWER_CTL`, which the plan on #2728 suspected, was 0
([`results/wake-settings.txt`](results/wake-settings.txt)).
[`results/analyze_wake.py`](results/analyze_wake.py) computes
[`results/tables-wake.md`](results/tables-wake.md).

[`results/run-wake.sh`](results/run-wake.sh) ran the probe on CPU 20 under these variants, two
rounds each:

| variant | change | slice 0's p50 speed, gaps of 300 µs to 10 ms |
| :-- | :-- | --: |
| `base` | none | 0.22–0.23 |
| `no-c6` | C6 disabled on every CPU | 0.23 |
| `epb0` | `IA32_ENERGY_PERF_BIAS` 0, performance, on every CPU | 0.22–0.23 |
| `c1-other` | C1E and C6 disabled on one core of the other socket | 0.22–0.23 |
| `c1-one` | C1E and C6 disabled on one core of the probe's socket | 0.95–1.00 |
| `c1` | C1E and C6 disabled on every CPU | 1.00 |
| `spin` | the probe spins through the gap | 1.00 |

With a 100 µs gap every variant started at 1.00.

- **After 300 µs or more of sleep, a core wakes at 800 MHz.** Slice 0, the first 5 µs, ran at
  0.22 to 0.23 at p50 after gaps of 300 µs to 10 ms, and at 1.00 after 100 µs.
- **It stays slow for 0.5 to 1.5 ms.** After a gap of 1 or 5 ms, 26 to 31% of the wakes reached
  0.6 speed within 100 µs, 59 to 61% after 500 to 1,000 µs, and 11 to 13% after 1,000 to
  2,000 µs.
- **The socket's activity decides, not the core's own state.** One core of the probe's socket
  kept out of C1E and C6 removed the slow start; one core of the other socket did not. With C6
  disabled the idle CPUs waited in C1E, and the start stayed slow. An energy bias of 0 changed
  nothing. Throughout, the frequency request stayed at 3.5 GHz.
- **Another core that ran recently keeps the clock up.** A thread spinning 2 ms on another core
  of the socket kept the probe's slice 0 at 1.00 when it stopped 0 to 200 µs before the
  wake, and at 0.23 when it stopped 400 µs or more before. With socket 1's idle events traced
  ([`results/run-idle-trace.sh`](results/run-idle-trace.sh), the probe on CPU 40, while #2727's
  sweep ran on socket 0), 96% of the wakes that came 0 to 100 µs after another CPU of the
  socket stopped running reached 0.6 speed within 100 µs, against 24 to 34% of those 200 µs or
  more after. Socket 1's other activity, mostly CPUs 33 and 96 running about 6,000 times per
  second for 5 to 6 µs each, made some wakes fast by chance.
- **A lone write is fast more often after a short idle, but not only then.** With node 0's idle
  events traced in two runs of the one-client row
  ([`results/tables-lone-idle.md`](results/tables-lone-idle.md)), the 237 and 238 writes sent
  less than 200 µs after node 0's previous activity were 7 to 14% slow in a run with 33% slow
  writes, and 35 to 76% in a run with 94%. After 200 µs or more, 28 to 53% and 74 to 97% were.
  The two runs differ more than the idle times explain.
- **Keeping one core in C1 costs about 10 W under this load.** During the one-client row,
  package 0, which holds the nodes and the driver, drew 112 W with every idle state enabled and
  122 to 124 W with C1E and C6 disabled on one of its cores; it reached no package C-state in
  either. On the idle host the same on one core of each socket raised the two packages from 121
  to 213 W and kept them out of package C6, where they otherwise spent 80% of the time. Every
  CPU in C1 drew 278 W, and every CPU polling 437 W.
- **This host repeated #2710's row:** 61 to 72% of the one-client writes were slow over three
  rounds with every idle state enabled, and 0 to 1% with one core in C1.

So the clock falls once every core of the socket has idled for 200 to 400 µs in C1E or C6,
against a request of 3.5 GHz, whether or not the package reaches a package C-state. These runs
do not show which unit of the processor lowers it; none of the counters readable on this host
names one.

## Why a chunk close stalls writes

For #2732, [`results/run-stall.sh`](results/run-stall.sh) reran #2708's streamed 256-client row
with 100 µs of netem and no flush wait, untraced, on a seventh c6id.metal, set up as above, at
`0136ac73`. The nodes ran
copies of chunked-wal 0.2.5, raft-log 0.4.8 and `log-wal` that
[`results/instrument_stall.py`](results/instrument_stall.py) changes to log the time of each step
of a chunk close, of each slow flush batch, `append_and_apply()` call and eviction, and of each
slow hold of `log-wal`'s write lock. [`results/sample_stall.py`](results/sample_stall.py) sampled
every node's threads, their kernel stacks and the disks every 10 ms. Every table is in
[`results/tables-stall.md`](results/tables-stall.md).

- **Closing the chunk is fast.** In every round, each node closed its first chunk of 1,048,576
  records, 320 to 334 MB, 29.4 to 31.0 s after the clients started, and
  `try_close_full_chunk()` took 143 to 221 µs, most of it creating the next chunk's file and
  syncing the directory.
- **The next append evicts the closed chunk's payloads at once.** raft-log caches each payload
  until its chunk is closed and synced, because a cache miss reads only closed chunks, so the cache
  grew past its 100,000-entry limit to the whole chunk. Once the close was synced, the next
  `append_and_apply()` evicted 541,849 to 569,872 entries in one call, in 137 to 178 ms, while
  `log-wal` held its write lock: that node's appends and log reads waited. In three rounds its
  longest `append_and_apply()` took 123 to 173 ms, the 100 ms window after the leader's close had a
  p99 of 177 to 192 ms, and the full queue refused 4,290 to 5,106 of 651,840 writes. Meanwhile the flush worker idled and one Tokio
  worker ran on its CPU the whole time.
- **The stall grows with the chunk.** With 262,144 records per chunk, each node's four closes
  stalled its appends for 20 to 32 ms, and no write was refused.
- **Evicting at most 8 entries per insert removes it.** drmingdrmer/raft-log#3 bounds each
  insert's eviction, so a backlog drains over the next inserts, 7 more than each adds. In three
  interleaved rounds of uninstrumented nodes, raft-log 0.4.8 refused 3,858 to 4,761 writes and its
  slowest write took 180 to 188 ms, 29.3 s after the start; with the fix no write was refused, and
  the slowest 100 ms window was the first, while the clients connect. With 16 evictions per
  insert the instrumented nodes' longest `append_and_apply()` took 5.4 ms.

Past saturation the backlog is larger. In #2730's runs offered 96,000 to 128,000 writes/s, each
close left 847,051 to 895,610 evictable entries, which 0.4.8 evicted in 206 to 311 ms; with the
bound, the inserts stayed slower for 1.5 to 2 s, at a p99 of about 22 ms.

## What these numbers do not show

- **A real network.** netem delays packets on loopback by a fixed time, 3 and 8 µs above its
  setting; there is no NIC, jitter or loss, and the three nodes share one host's CPUs.
- **The cluster's limit without chunk closes.** Without a wait it kept up with 150,000 writes/s,
  the highest offer, and with the 1 ms wait its 256 clients limited it; more clients or a higher
  offer were not run.
- **A run of the published raft-log 0.4.9.** The rows ran raft-log 0.4.8, and the bounded eviction
  ran from a local build of drmingdrmer/raft-log#3, whose code 0.4.9 released unchanged.
- **`bench-durable-load` without the queue contention.** Its client tasks contend for one
  channel's lock from 18,000 to 20,000 writes/s ([above](#bench-durable-loads-cpu)); a generator
  without that lock was not built.
- **A cap that adapts.** Each run kept one cap; a cap that follows the load or the round trip was
  not tried.
- **Flush waits with other client counts.** The sweeps ran 16 clients, which the 750 µs and 1 ms
  waits held below 12,489 writes/s; other counts were not run. Nor do the runs show where the
  500 µs wait's slow bursts start, or where the CPU saving at 1,250 writes/s comes from.
- **Which part of the processor lowers the clock.** The clock falls once every core of the
  socket has idled for 200 to 400 µs ([above](#the-clock-after-an-idle-gap)); no counter on
  this host shows which unit decides it, or why, after the same idle time, one lone-write run
  had 41% slow writes and the next 96%.
- **Exact remainders for every part.** netem and the flush worker are subtracted per write; the
  other phases are percentiles of their own, so their p50s do not add up to the write's.
- **The raw output.** The traces and histories are not committed; the grid's are 1.3 GB
  compressed.

## Reproduce

On a Linux host with `sch_netem`, four NVMe drives and the scripts of `results/` in `~`:

```sh
R=benchmarks/reports/2026-12-10-phases-with-network-delay-and-disk/results
cp $R/* ~ && cd ~
./host-setup.sh <commit at or after #2684>     # drives at /mnt/nvme0..3, Rust, Python 3.14t
./calibrate-2648.sh /mnt/nvme3/cal ~/rates.txt  # the paced rates
./run-2648.sh /mnt/nvme3/r2648 ~/rates.txt 3     # the grid, three rounds
./post-2648.sh                                   # probes, the C6 control, both tables.md
```

The streamed rows need the node binary before #2694 at `~/bin/seq` and after it at
`~/bin/stream`, `1e91546c` and `19f3ff7a` here, with `~/openraft` at or after #2694:

```sh
./run-stream.sh /mnt/nvme3/rs 3                  # both transports, three rounds
~/echo_probe 42999 5000 1000 > /mnt/nvme3/rs/echo-d0.txt
sed 's/for clients in 16 256; do/for clients in 16; do/' calibrate-2648.sh > calibrate-16.sh
bash calibrate-16.sh /mnt/nvme3/cal-stream ~/rates-stream.txt
python3 analyze_stream.py /mnt/nvme3/rs --calibration /mnt/nvme3/cal-stream/calibration.tsv > tables-stream.md
```

The 1- and 256-client rows need `~/openraft` at or after #2688, whose `host-setup.sh` build
includes `bench-durable-load`:

```sh
mkdir -p /mnt/nvme3/rs-clients && ~/echo_probe 42999 5000 1000 > /mnt/nvme3/rs-clients/echo-d0.txt
CLIENTS="1 256" ./run-stream.sh /mnt/nvme3/rs-clients 3
python3 analyze_stream.py /mnt/nvme3/rs-clients --clients 1 256 > tables-stream-clients.md
```

The capped rows need the node binary at or after #2696 at `~/bin/cap`:

```sh
./run-cap.sh /mnt/nvme3/rc 3                     # caps 2, 4 and 64, three rounds
python3 analyze_cap.py /mnt/nvme3/rc > tables-cap.md
```

The flush-wait sweep needs `~/openraft` at `458f0426` or later and its node binary:

```sh
WAITS="0 50 100 200 500" CAPS="2 64" BINARY=~/openraft/benchmarks/durable/target/release/bench-durable-node \
    ./run-cap.sh /mnt/nvme3/rw 3
python3 analyze_cap.py /mnt/nvme3/rw --waits 0 50 100 200 500 --caps 2 64 > tables-wait.md
```

The rows at other rates need `~/openraft` at `76cc54f6` or later; the tail runs record every
write:

```sh
B=~/openraft/benchmarks/durable/target/release/bench-durable-node
WAITS="0 50 100 200 500 750 1000" CAPS=64 RATES_100="3000 6000 12489" RATES_500="1250 2500 5064" \
    BINARY=$B ./run-cap.sh /mnt/nvme3/rw 3
HISTORY=1 TRACED=0 DELAYS=100 WAITS=500 CAPS=64 BINARY=$B ./run-cap.sh /mnt/nvme3/rw-tail 3
python3 analyze_wait.py /mnt/nvme3/rw /mnt/nvme3/rw-tail > tables-wait-rates.md
```

The cluster's own limit needs `~/bin/seq` and `~/bin/stream` as above, and `~/openraft` at the
commit that added `calibrate-limit.sh` or later, whose `bench-durable-load` reports its own CPU
time:

```sh
./calibrate-limit.sh /mnt/nvme3/limit            # 256 and 1,024 clients, both transports
python3 analyze_limit.py /mnt/nvme3/limit/calibration.tsv > tables-limit.md
```

The lone-write runs need `~/openraft` at `29f4a7b1` or later; `host-setup.sh` installs `perf` and
`turbostat` with `linux-tools`. Here they ran in four batches, `lone`, `lone3`, `lone3-c16` and
`lone5`, with the variants listed in `tables-lone.md`; one batch of every variant is:

```sh
TURBOSTAT=1 ./run-lone.sh /mnt/nvme3/lone 3      # every variant, three rounds
python3 analyze_lone.py /mnt/nvme3/lone > tables-lone.md
python3 analyze_lone.py --hops /mnt/nvme3/lone >> tables-lone.md
```

The clock probes of #2728 need `rustc` and `msr-tools`, and no other load on the host; the idle
trace needs ftrace at `/sys/kernel/tracing`:

```sh
sudo apt-get install -y msr-tools && sudo modprobe msr
rustc -O --edition 2021 wake_probe.rs -o ~/wake_probe
./run-wake.sh /mnt/nvme3/wake/wake 2             # the variants and gaps, two rounds
./run-wake-extra.sh /mnt/nvme3/wake              # time to the full clock, another core, power
./run-idle-trace.sh /mnt/nvme3/wake/itrace 40 5000 1500
VARIANTS="base c1-one" TURBOSTAT=1 ./run-lone.sh /mnt/nvme3/wake/lone 3
python3 analyze_wake.py /mnt/nvme3/wake > tables-wake.md
VARIANTS=base IDLE_TRACE=1 ./run-lone.sh /mnt/nvme3/lone-trace 2
python3 analyze_lone_idle.py /mnt/nvme3/lone-trace base 1 2 > tables-lone-idle.md
```

The chunk-close runs of #2732 need the instrumented node at `~/bin/inst`, and for the fix a node
built with drmingdrmer/raft-log#3 at `~/bin/fix`, each patched into a worktree of `~/openraft`:

```sh
git -C ~/openraft worktree add --detach ~/w-stall
python3 instrument_stall.py ~/.cargo/registry/src/index.crates.io-*/ ~/patched ~/w-stall
cargo build --release --manifest-path ~/w-stall/benchmarks/durable/Cargo.toml --bin bench-durable-node
cp ~/w-stall/benchmarks/durable/target/release/bench-durable-node ~/bin/inst
for r in 1 2 3; do ./run-stall.sh /mnt/nvme3/stall base-r$r; done
./run-stall.sh /mnt/nvme3/stall quarter-r1 262144
./run-stall.sh /mnt/nvme3/stall evict-r1
for r in 1 2 3; do EVICT=16 ./run-stall.sh /mnt/nvme3/stall bounded-r$r; done
for r in 1 2 3; do
    BIN=~/openraft/benchmarks/durable/target/release/bench-durable-node ./run-stall.sh /mnt/nvme3/stall2 stock-r$r
    BIN=~/bin/fix ./run-stall.sh /mnt/nvme3/stall2 fix-r$r
done
cd /mnt/nvme3 && python3 ~/analyze_stall.py stall/*/ stall2/*/    # the first table of tables-stall.md
python3 ~/stall_timeline.py stall/*/ stall2/*/
```

The load generator's CPU of #2731 needs `~/bin/stream` as above; round 1's runs at 12,000, 20,000
and 24,000 writes/s also ran `perf record`:

```sh
for r in 1 2; do for t in 8 default; do for o in 8000 12000 16000 18000 20000 22000 24000 32000; do
    p=0; [ $r = 1 ] && case $o in 12000|20000|24000) p=1 ;; esac
    ./run-profiled.sh /mnt/nvme3/load-cpu/r$r stream=$HOME/bin/stream 100 default 256 $o $t load $p
done; done; done
for o in 12000 16000 18000 20000 24000; do
    ./run-profiled.sh /mnt/nvme3/load-sym stream=$HOME/bin/stream 100 default 256 $o 8 load 1
done
./run-profiled.sh /mnt/nvme3/load-sym stream=$HOME/bin/stream 100 default 256 20000 default load 1
cd /mnt/nvme3 && python3 ~/analyze_load_cpu.py load-cpu/r1 load-cpu/r2 --symbols load-sym > tables-load-cpu.md
```

The finer search of #2730 needs `~/bin/seq` and `~/bin/stream` as above; the runs at main need a
node built with drmingdrmer/raft-log#3 at `~/bin/fix`, and one at `~/bin/big` whose
`benchmarks/durable/src/wal.rs` sets `log_config.wal.chunk_max_records` to `Some(8 << 20)` and
`chunk_max_size` to `Some(8 << 30)`:

```sh
hi="90000 92000 94000 96000 98000 100000 102000 104000 106000 108000 110000 112000"
lo="82000 83000 84000 85000 86000 87000 88000 89000 90000 91000 92000 93000 94000 96000"
for r in 1 2 3; do
    o=/mnt/nvme3/limit2/r$r
    BINARIES="seq=$HOME/bin/seq" DELAYS=100 WAITS=0 CLIENTS=1024 OFFERED="$hi" ./calibrate-limit.sh $o
    BINARIES="stream=$HOME/bin/stream" DELAYS=100 WAITS=0 CLIENTS=256 OFFERED="$lo" ./calibrate-limit.sh $o
    BINARIES="stream=$HOME/bin/stream" DELAYS=100 WAITS=default CLIENTS=256 OFFERED="$hi" ./calibrate-limit.sh $o
    BINARIES="stream=$HOME/bin/stream" DELAYS=500 WAITS=0 CLIENTS=1024 OFFERED="$lo" ./calibrate-limit.sh $o
done
for o in 88000 94000 100000 106000 112000 120000 128000; do
    ./run-profiled.sh /mnt/nvme3/prof seq=$HOME/bin/seq 100 0 1024 $o 8 leader 1
done
for o in 80000 84000 88000 92000 96000 104000 112000; do
    ./run-profiled.sh /mnt/nvme3/prof stream=$HOME/bin/stream 100 0 256 $o 8 leader 1
done
stock=$HOME/openraft/benchmarks/durable/target/release/bench-durable-node
for r in 1 2; do for o in 96000 112000 128000; do for pair in stock=$stock fix=$HOME/bin/fix; do
    EXTRA_OPTS="--history-every 8 --history-capacity 400000" KEEP_HISTORY=1 \
        ./run-profiled.sh /mnt/nvme3/plateau/r$r $pair 100 0 256 $o 8 leader 0
done; done; done
o="90000 95000 100000 105000 110000 115000 120000 125000 130000 140000 150000"
for r in 1 2; do for w in 0 default; do
    BINARIES="big=$HOME/bin/big" DELAYS=100 WAITS=$w CLIENTS=256 OFFERED="$o" ./calibrate-limit.sh /mnt/nvme3/limit-big/r$r
done; done
for o in 112000 128000 150000; do ./run-profiled.sh /mnt/nvme3/prof-big big=$HOME/bin/big 100 0 256 $o 8 leader 1; done
for o in 120000 150000; do for t in leader follower; do
    ./run-profiled.sh /mnt/nvme3/prof-big big=$HOME/bin/big 100 default 256 $o 8 $t 1
done; done
python3 analyze_limit_fine.py /mnt/nvme3 > tables-limit-fine.md
python3 plateau.py /mnt/nvme3/plateau/r*/d100-*-leader       # the last section of tables-limit-fine.md
```

On the host, `post-2648.sh` waited for the grid to finish, and the C6 control was analyzed by hand
afterwards; the script here runs after `run-2648.sh` and analyzes both.

The tracing-cost check runs on macOS, from a checkout at or after #2688, with
`cargo build --release --manifest-path benchmarks/durable/Cargo.toml` and a 2 GiB RAM disk:

```sh
diskutil erasevolume HFS+ orb-ram $(hdiutil attach -nomount ram://4194304)
R=benchmarks/reports/2026-12-10-phases-with-network-delay-and-disk/results
B=benchmarks/durable/target/release
$R/run-trace-cost-rust.sh /tmp/tc-rust $B 9 256 38000      # traced against untraced
$R/run-trace-cost-rust.sh /tmp/tc-rust $B 3 16 20000
$R/run-trace-cost-history.sh /tmp/tc-py $B 6 256 3500 python  # history, with and without the trace
python3 $R/analyze_trace_cost.py /tmp/tc-rust /tmp/tc-py > $R/tables-trace-cost.md
```
