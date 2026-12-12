# Openraft v0.10.0, v0.10.2 and main: a three-node WAL cluster on one Mac

## Summary

- In a near-realistic setup, three separate processes of the `raft-kv-log-wal-sm-mem` example
  with an fsynced write-ahead log and the example's HTTP transport, v0.10.0, v0.10.2 and main
  perform the same. In every row, the builds' writes/s, service times and CPU per write overlap
  over the rounds, with one exception below.
- With 256 clients and every node's data on a RAM disk, the three builds saturate at 64,154,
  62,581 and 63,792 writes/s; on the SSD at 11,796, 11,729 and 11,443. The ranges overlap.
- A lone client's write takes the same time on all three: 3.1 ms at p50 on the RAM disk and 13.1
  to 13.6 ms on the SSD. The 2026-12-07 report traced lone writes to the same log store on this
  kind of host: on a RAM disk raft-log's 1 ms flush wait made each append take 1.72 ms to persist,
  and on the SSD the followers' `F_FULLFSYNC` was 87% of a write.
- The exception: with 16 clients paced at 4,200 writes/s on the RAM disk, v0.10.2 and main use
  5 to 6% more CPU per write than v0.10.0, 109 and 110 µs against 104, with ranges that do not
  overlap. Their service time is the same. The other rows do not show it, and the runs do not
  show which change between v0.10.0 and v0.10.2 causes it.

## What was compared

| build   | commit      | date       |
| :--     | :--         | :--        |
| v0.10.0 | `6a6c8e71e` | 2026-11-10 |
| v0.10.2 | `949610b8a` | 2026-11-30 |
| main    | `5ea4841c5` | 2026-12-12 |

v0.10.2 is 320 commits after v0.10.0, main 202 after v0.10.2. The `perf:` commits between
v0.10.0 and v0.10.2 include the state-machine worker's merged apply commands (`b0656ad1d`) and
read-ahead (`b91ba61d9`); those between v0.10.2 and main include reading local I/O completions in
RaftCore without a forwarder task (`825736aa4`) and carrying a replication answer's send time in
its progress (`67d4f600c`). The 2026-11-17 report found that the first two change throughput only
when `apply()` is slow; this example's in-memory state machine applies in microseconds.

## Scenario

Each build runs its own, unmodified `examples/raft-kv-log-wal-sm-mem`, as an application built on
Openraft would:

- Three node processes on one host, each with its own data directory, joined into one cluster
  through the example's HTTP API: `/init` on node 1, `/add-learner` for nodes 2 and 3, then
  `/change-membership`.
- The log is `log-wal` on `raft-log`, which fsyncs every append after its flush worker waits up to
  1 ms for more, the example's default. The state machine is `sm-mem`, in memory.
- Raft RPCs go over the example's HTTP client and server, `network-v2-http`, one AppendEntries in
  flight per follower. Clients write to the leader's `/write`.
- Config is the example's: heartbeat every 500 ms, elections after 1.5 to 3 s, snapshots off.
- Each write is a `Set` of a 256-byte value to one of 1,024 keys, spread evenly.

The load comes from `bench-durable-load` at main (#2688, #2705), the same binary for every build:
arrivals at a fixed rate from a queue of 8,192, sent by 1, 16 or 256 client tasks, each write
checked against the value it set.

Two disks:

- **SSD**: the Mac's internal SSD. A sync is macOS's `F_FULLFSYNC`, about 5 ms here, so it sets
  the pace; this is the durable setup a Mac offers.
- **RAM disk**: a 4 GiB HFS+ RAM disk, where a sync takes about 30 µs. This takes the disk out and
  leaves Openraft, the transport and raft-log's flush wait.

## Method

- Machine: Apple M1 Max, 10 cores, 32 GB, macOS 13.2.1. Load average 1.3 at the start and 3.5 at
  the end; other applications were open.
- All three builds compile with nightly-2026-11-20, main's pinned toolchain, in release mode.
  v0.10.0 and v0.10.2 pin nightly-2026-03-01, which was not installed. The examples have no
  committed lockfile; each resolved to the same versions of tokio 1.54.2, hyper 1.13.1, reqwest
  0.12.28, raft-log 0.4.8 and chunked-wal 0.2.5.
- Each run: start the cluster, 3 s warmup, 10 s measured, 3 s drain, then stop the nodes and
  remove their data. The load generator runs on 4 Tokio threads.
- Rows, with rates from one calibration round:
  - paced at 60 to 70% of main's saturated rate: 1 client at 200 writes/s on the RAM disk and
    20 on the SSD, 16 clients at 4,200, 256 clients at 44,000 on the RAM disk;
  - saturated, offering more than any build completes: 256 clients at 80,000 writes/s on the RAM
    disk, 16 at 20,000 and 256 at 40,000 on the SSD.
- 5 rounds; each round runs every row once per build, in an order that rotates each round. 105
  runs; none failed, every write's response carried its value, and every node was alive at the
  end.
- Tables give the median of the rounds and the range. Service time runs from a write's first send
  to its response; percentiles are the upper edge of a histogram bucket, up to 6% above the true
  value, so a change of one bucket, 4 to 6%, is resolution, not a difference.
- CPU per write is the three nodes' user plus system time over the measured window, from `ps` at
  10 ms resolution, divided by the writes completed in it.

## Results

The full tables, with latency from each write's scheduled arrival as well, are in
[`results/tables.md`](results/tables.md).

### Paced rows

| row | service p50 µs, 0.10.0 / 0.10.2 / main | service p99 µs | CPU µs per write |
| :-- | --: | --: | --: |
| RAM, 1 client, 200/s | 3,146 / 3,146 / 3,146 | 4,981 / 4,981 / 4,981 | 2,250 / 2,295 / 2,270 |
| RAM, 16 clients, 4,200/s | 2,228 / 2,228 / 2,228 | 3,408 / 3,408 / 3,408 | **104 / 109 / 110** |
| RAM, 256 clients, 44,000/s | 2,490 / 2,490 / 2,490 | 3,932 / 3,932 / 3,932 | 36.6 / 35.3 / 36.9 |
| SSD, 1 client, 20/s | 13,631 / 13,107 / 13,631 | 17,826 / 17,826 / 18,874 | 3,850 / 3,100 / 3,900 |

- Every build completed every offered write in every paced row.
- Service p50 is the same bucket in every row but SSD with one client, where v0.10.2's 13,107 is
  one bucket below.
- With one client the CPU per write is mostly what three idle nodes spend between writes: their
  heartbeats and runtimes. On the SSD a run completes only 200 writes, so `ps`'s 10 ms resolution
  is 50 µs per write per node. v0.10.2's median, 3,100, is below the others', but its range, 3,000
  to 3,900, overlaps theirs.
- With 16 clients on the RAM disk, v0.10.0's CPU per write was 103 to 106 µs, v0.10.2's 108 to
  110, main's 108 to 110. At 42,000 writes per run, `ps`'s resolution is under 1 µs per write,
  so this is a real difference of 5 to 6%. It did not show with 256 clients.

### Saturated rows

| row | writes/s, 0.10.0 / 0.10.2 / main | service p50 µs | CPU µs per write |
| :-- | --: | --: | --: |
| RAM, 256 clients | 64,154 / 62,581 / 63,792 | 3,932 / 3,932 / 3,801 | 50.0 / 51.7 / 51.7 |
| SSD, 16 clients | 597 / 601 / 572 | 19,923 / 19,923 / 19,923 | 143 / 153 / 156 |
| SSD, 256 clients | 11,796 / 11,729 / 11,443 | 22,020 / 22,020 / 23,069 | 44.5 / 44.6 / 44.3 |

Most offered writes were refused by the full queue or expired in it; writes/s counts those
completed in the measured window. The writes/s ranges overlap in every row: on the RAM disk
60,219 to 67,173, 60,739 to 65,335 and 63,276 to 67,968; on the SSD with 256 clients 11,118 to
11,981, 11,133 to 11,901 and 11,296 to 11,792. On the SSD, 16 clients completed about 37 writes/s
each at a service p50 of 20 ms; 256 clients completed 20 times as many at 22 ms.

## What these numbers do not show

- **A real network or a server disk.** All three nodes share one Mac's CPUs and loopback; the SSD's
  `F_FULLFSYNC` is slower than a server NVMe drive's fsync.
- **Which commit costs the 16-client CPU.** A bisection between v0.10.0 and v0.10.2 on that row
  would find it; each step takes about 3 minutes.
- **Reads, faults, slow state machines and streaming transports.** The workload writes only, with
  no fault, to an in-memory state machine, over the example's one-request-at-a-time transport.
  The 2026-11-17 report compares v0.10.0 and main with a slow `apply()`; the 2026-12-10 report
  measures streamed AppendEntries.
- **An idle machine.** The load average rose from 1.3 to 3.5 during the runs; the rotation spreads
  that over every build, but it widens the ranges.

## Reproduce

From a checkout of main at or after `5ea4841c5`, with nightly-2026-11-20 installed:

```sh
R=benchmarks/reports/2026-12-12-v0.10.0-v0.10.2-main/results
W=/tmp/openraft-releases
E=examples/raft-kv-log-wal-sm-mem/target/release/raft-kv-log-wal-sm-mem
for v in v0.10.0 v0.10.2 5ea4841c5; do
    git worktree add --detach $W/$v $v
    (cd $W/$v && cargo +nightly-2026-11-20 build --release --manifest-path examples/raft-kv-log-wal-sm-mem/Cargo.toml)
done
cargo +nightly-2026-11-20 build --release --manifest-path benchmarks/durable/Cargo.toml --bin bench-durable-load
diskutil erasevolume HFS+ orb-ram $(hdiutil attach -nomount ram://8388608)

python3 $R/run-releases.py --out /tmp/releases --load benchmarks/durable/target/release/bench-durable-load \
    --build v0.10.0=$W/v0.10.0/$E --build v0.10.2=$W/v0.10.2/$E --build main=$W/5ea4841c5/$E \
    --row ram-c1:1:200:ram --row ram-c16:16:4200:ram --row ram-c256:256:44000:ram \
    --row ram-c256-sat:256:80000:ram --row ssd-c1:1:20:ssd --row ssd-c16-sat:16:20000:ssd \
    --row ssd-c256-sat:256:40000:ssd --rounds 5
python3 $R/analyze-releases.py /tmp/releases > $R/tables.md
```

`run-releases.py` takes the SSD directory from `--ssd`, `/tmp/openraft-releases-ssd` by default,
and the RAM disk from `--ram`. The 105 runs take about 26 minutes.
