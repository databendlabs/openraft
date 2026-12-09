# A WAL append on a shared virtual disk: the sync and the rest

## Summary

- For #2646: the gap between one `fdatasync` and a persisted append on the Linux VM's virtio
  disk, split with the flush worker's metrics and the `flushed` stamp of #2639. Three
  `benchmarks/durable` WAL nodes, one paced client, `raft-log`'s flush batch wait at 0, three
  rounds; then three rounds with only the leader's log on the disk and three with only one
  follower's, the other logs on `/dev/shm`. A standalone probe times `fdatasync` alone.
- **On the shared disk, the sync is 81% of an append.** On the leader an append took 538 to
  562 µs at p50 to persist: `log-wal`'s `append()` 16 µs, the flush worker's wake-up 36 to 42 µs,
  the write 11 µs, the sync 436 to 455 µs, and the callback until RaftCore handles it 35 µs. On
  the followers, 474 to 496 µs, with syncs of 339 to 393 µs.
- **The nodes sharing the disk do not explain it.** Alone on the disk, the leader's sync took
  454 to 470 µs at p50, and a follower's 413 to 431 µs: no faster than with three nodes syncing.
  The standalone probe agrees: three writers on one disk each sync faster than one writer alone.
- **The file growing does.** On this VM an `fdatasync` of 300 bytes that overwrite a file in
  place took 291 µs at p50; of 300 bytes that extend the file, 867 µs, since the sync must also
  commit the new size. `chunked-wal` appends to a growing chunk file; its syncs, 339 to 470 µs,
  lie between the two. These runs do not show why they are faster than the probe's.
- **The 600 µs gap of the single-write report is gone on today's VM.** There, an append took
  1,080 µs on the leader against a 236 µs `fdatasync`; here, 538 to 562 µs, of which the sync
  is all but about 100 µs. Neither the 1,080 µs nor the 236 µs reproduced, and the earlier runs
  had no flush metrics to split them.

## What was measured

With `--write-trace`, each node splits each of its appends at the flush worker's callback, and
`chunked-wal`'s `FlushMetrics` reports per batch the worker's `queued_wait`, `write` and `sync`;
the [WAL append report](../2026-12-07-wal-append-to-persisted/report-full.md) defines them. Every
batch here held one append and one sync: 7,004 to 7,008 per node and run.

`--node-data-dir` (#2651) placed the logs of the one-disk controls: the leader's, node 1's, on
the disk and the followers' on `/dev/shm`, or node 2's on the disk and the others' on `/dev/shm`.
The leader stayed node 1 in every run.

[`results/fsync_bench.rs`](results/fsync_bench.rs) times `fdatasync` alone: one or three writer
threads, each on its own file in one directory on the disk, write 300 bytes and sync, every 5 ms,
6,000 times. Writer k starts 150 µs after writer k − 1, as followers append after the leader. In
`grow` mode each write extends its file, as a WAL does; in `overwrite` mode the file is written
and synced in full first, so no sync changes its size.

## Method

- Host: an evot sandbox, Ubuntu 24.04, Linux 6.1, a KVM guest with 8 vCPUs (Intel Xeon) and
  16 GiB. The disk is one virtio block device, `/dev/vda`, ext4 mounted `rw,relatime,discard`,
  `mq-deadline` scheduler, one hardware queue, write cache reported as write-through. The 1-minute
  load average was 0.1 to 1.1 during the runs.
- Build: `cde63d9e` (#2676) on `4d7b7aee`, `nightly-2026-11-20`, release, `raft-log` 0.4.8,
  `chunked-wal` 0.2.5, Python 3.12.3.
- Row: one client, 200 writes/s paced, `--wal-flush-batch-wait-us 0`, 5 s warmup, 30 s measured,
  `--history-every 1`. Each round ran, in order: the shared-disk row traced and untraced, the
  leader-only row traced, the follower-only row traced. Every append of every traced run was
  matched.
- The probes ran just before the rounds, on the same filesystem.

## Results

### The standalone probe

`fdatasync` of each 300-byte write, µs:

| mode | writers | p50 | p90 | p99 | mean | p50 per writer |
| :-- | --: | --: | --: | --: | --: | :-- |
| grow | 1 | 867 | 1,533 | 1,918 | 911 | |
| grow | 3 | 561 | 1,078 | 1,477 | 631 | 654, 495, 424 |
| overwrite | 1 | 291 | 493 | 775 | 330 | |
| overwrite | 3 | 256 | 417 | 570 | 253 | 312, 207, 143 |
| grow, on `/dev/shm` | 1 | 0.6 | 0.7 | 0.7 | 0.6 | |

A sync that extends the file costs about three times one that does not. With three writers the
later ones sync faster than the first, which fits ext4 committing one journal transaction for
syncs that overlap; the probe does not show that directly.

### The append on the shared disk

Ranges over the three rounds, µs. Worker rows are `chunked-wal`'s percentiles of the role's
nodes. Every table is in [`results/tables.md`](results/tables.md).

| stage | leader p50 | leader p99 | leader mean | followers p50 | followers p99 | followers mean |
| :-- | --: | --: | --: | --: | --: | --: |
| `submit_to_enqueued` | 16.3–16.7 | 36.6–43.2 | 17.1–19.1 | 17.1–17.2 | 75.4–76.9 | 18.8–18.9 |
| worker `queued_wait` | 36–42 | 246–266 | 55–59 | 23–24 | 228–263 | 36–39 |
| worker `write` | 11 | 23–35 | 12–13 | 11–14 | 92–348 | 23–46 |
| worker `sync` | **436–455** | 1,237–1,435 | 485–528 | **339–393** | 1,090–1,320 | 398–424 |
| `flushed_to_persisted` | 35.0–35.4 | 150–185 | 43.2–44.3 | 34.8–34.9 | 187–213 | 42.7–44.1 |
| **`submit_to_persisted`** | **538–562** | 1,471–1,654 | 604–649 | **474–496** | 1,274–1,505 | 508–548 |

A write took 1,100 to 1,127 µs at p50, and `follower_to_reply` 522 to 544 µs of it. The parts of
the append add up: on the leader 16 + 39 + 11 + 445 + 35 µs at their middle p50s is 546 µs, against
538 to 562 µs measured. The sync is 81% of the leader's append and 75% of a follower's, at p50.

### One node's log on the disk

Per node, sync p50 µs, ranges over the three rounds of each row:

| row | node 1, leader | node 2 | node 3 | write p50 |
| :-- | --: | --: | --: | --: |
| all three on the disk | 436–455 | 339–362 | 339–393 | 1,100–1,127 |
| only the leader on the disk | **454–470** | 1 | 1 | 811–817 |
| only node 2 on the disk | 1 | **413–431** | 1 | 717–738 |

Alone on the disk, each node synced no faster than when it shared the disk; node 2 synced 14 to
27% slower. The appends followed: the leader's took 551 to 566 µs at p50 alone against 538 to
562 µs shared, and node 2's 493 to 514 µs against 476 to 496 µs. In the row with only node 2 on
the disk, node 3 answered first in 5,992 or 5,993 of 6,000 writes, so the write did not wait for
the disk at all; it still took 717 to 738 µs, against 678 to 706 µs with every log on `/dev/shm`
in [#2647's runs](../2026-12-09-follower-and-replication-hops/report-full.md) on the same build.

### Against the single-write report

That report's Linux row on the VM's disk with the wait at 0, before the flush metrics, gave an
append of 1,080 µs on the leader and 843 to 865 µs on the followers, a write of 1,738 µs, and a
standalone `fdatasync` of 236 µs, measured how it does not say. On today's VM the same row gave
538 to 562 µs, 474 to 496 µs and 1,100 to 1,127 µs. Every part shrank, the `/dev/shm` hops too,
so the VM or the host under it ran faster; the 600 µs gap that #2646 asked about cannot be split
after the fact. What these runs show is that on this disk the sync is most of an append and the
rest, about 100 µs at p50, is the same flush-worker wake-up, write and callback as on `/dev/shm`.

### Overhead

Client service time, mean µs, shared-disk row, traced against untraced: 1,167 against 1,167,
1,209 against 1,169, and 1,218 against 1,170: +0, +40 and +49 µs. The untraced rounds spread over
3 µs; the traced ones over 51 µs, so the trace may cost up to about 50 µs here, against +6 to
+34 µs on `/dev/shm`.

## What these numbers do not show

- **Why `chunked-wal`'s syncs are faster than the growing probe's.** Both append about 300 bytes
  to a file that grows; `chunked-wal` writes with `write_vectored` to a file opened for append,
  the probe with `pwrite`. Neither run traced the filesystem.
- **A real disk.** The virtio disk's cost depends on the host's storage, which the guest does not
  see; on bare metal NVMe, #2648's runs measure it.
- **Concurrent writers.** With the flush batch wait at 0 and one client every batch held one
  append; with more clients, batches share a sync.

## Reproduce

On Linux, from the repository root at #2676 or later, with `$DISK` a directory on the disk:

```sh
R=benchmarks/reports/2026-12-09-wal-sync-on-shared-disk/results
rustc -O --edition 2021 $R/fsync_bench.rs -o /tmp/fsync-bench
for mode in grow overwrite; do for writers in 1 3; do
  /tmp/fsync-bench $mode $writers 5000 6000 $DISK/fsync
done; done

P=benchmarks/minimal/scripts
cargo build --release --manifest-path benchmarks/durable/Cargo.toml
B=$PWD/benchmarks/durable/target/release/bench-durable-node
ROW="--clients 1 --read-clients 0 --read-rate 0 --write-rate 200 --seconds 30 --warmup 5 --drain 5 \
  --history-every 1 --history-capacity 20000 --wal-flush-batch-wait-us 0"
S=/dev/shm/sync
for round in 1 2 3; do
  python3 $P/process_profile.py --binary $B $ROW --write-trace --output $DISK/disk-r$round-trace
  python3 $P/process_profile.py --binary $B $ROW --output $DISK/disk-r$round
  python3 $P/process_profile.py --binary $B $ROW --write-trace --output $DISK/lead-r$round-trace \
    --node-data-dir 2=$S/lead-r$round-n2 --node-data-dir 3=$S/lead-r$round-n3
  python3 $P/process_profile.py --binary $B $ROW --write-trace --output $S/f2-r$round-trace \
    --node-data-dir 2=$DISK/f2-r$round-n2
done
for run in $DISK/disk-r?-trace $DISK/lead-r?-trace $S/f2-r?-trace; do python3 $P/write_trace.py $run; done
```

`write_trace.py` prints the hops, their parts, and each role's append split; the per-node sync
percentiles are in its `--json` output under `flush.wal_flush`.
