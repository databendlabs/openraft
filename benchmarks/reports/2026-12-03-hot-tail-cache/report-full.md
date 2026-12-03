# Hot-tail log cache

## Summary

- [#2605](https://github.com/databendlabs/openraft/issues/2605) proposes a `HotTailCache` wrapper
  for `RaftLogStorage` that serves reads of the newest entries from memory, because on a leader
  each entry is read once per follower for replication and once more to apply it. This report
  measures what such a cache saves when every log read costs time, with the cache model that
  `benchmarks/minimal`'s realistic profile already has. It measures no implementation of the
  wrapper.
- A cache of the newest 256 entries served every read of the leader, in every row: replication
  and apply read only entries that were just appended. 4,096 entries gave the same results.
- With 100 µs per uncached read and no other delay, the cache raised writes/s 12-fold with one
  client (2,727 to 33,309, p50 365 to 29 µs), 7.8-fold with 16 clients, and 2.2-fold with 256
  clients. With 500 µs per read, or 100 µs plus a 100 MB/s read bandwidth, 256 clients gained
  8.2 to 9.1-fold.
- With LAN delays, 200 µs flushes and 100 µs network each way, a 100 µs read still cost 24% of the
  writes/s: the cache raised 185,881 to 245,199 writes/s, +31.4% [+30.7%, +32.3%], and lowered p50
  by 25%.
- So for a store that pays a fixed cost on every log read, the reads of a leader are on the write
  path, and a small hot-tail cache removes that cost. A store that already serves recent entries
  from memory, such as RocksDB from its memtable, gains nothing from it; these runs do not measure
  a real store.

## What was measured

`benchmarks/minimal/scripts/hot_tail.py` runs the realistic profile (`--profile`) with 256-byte
payloads. In that profile a log read, through `try_get_log_entries()` by the state-machine worker
or `limited_get_log_entries()` by replication, pays `--cache-miss-us` once if any entry it returns
is older than the newest `--cache-entries` entries, plus the bytes of those entries at
`--log-read-bytes-per-second` when that is set. Three modes run on the same build:

- **no-cache**: `--cache-entries 0`, so every read pays the miss cost, like a store that reads each
  range from storage.
- **cache-256**, **cache-4096**: a hot-tail cache of the newest 256 or 4,096 entries, whose reads
  cost nothing.

| row | clients | writes | miss µs | other |
| :-- | --: | --: | --: | :-- |
| 1-client/miss=100 | 1 | 2,000 | 100 | |
| 16-client/miss=100 | 16 | 16,000 | 100 | |
| 256-client/miss=100 | 256 | 51,200 | 100 | |
| 256-client/miss=500 | 256 | 51,200 | 500 | |
| 256-client/miss=100/100MB/s | 256 | 51,200 | 100 | uncached bytes at 100 MB/s |
| 256-client/lan/miss=100 | 256 | 51,200 | 100 | 20 µs append, 200 µs flush, 100 µs network each way |

Every row has 3 members in one process. The change of a mode is the median over rounds of its
change against "no-cache" in the same round, with a 95% interval from a bootstrap over whole
rounds.

## Method

- Machine: Apple M3 Max (16 cores, 128 GiB), macOS 14.5, rustc 1.102.0-nightly (2026-11-19),
  release build with `realistic-profiles`, at `44135490`, whose benchmark and Openraft code equal
  `ups/main` at `8fac2639`.
- 10 rounds, run `20261204-014639-2b4839ce`, 2 minutes. The 1-minute load average was 2.9 at the
  start and 6.7 at the end.

## Results

Every row is in [`results/tables.md`](results/tables.md), with the leader's reads per run.

| row | no-cache writes/s | cache-256 writes/s | change | no-cache p50 µs | cache-256 p50 µs | no-cache p99 µs | cache-256 p99 µs |
| :-- | --: | --: | --: | --: | --: | --: | --: |
| 1-client/miss=100 | 2,727 | 33,309 | +1,120.7% [+1,018.8%, +1,131.3%] | 365 | 29 | 420 | 55 |
| 16-client/miss=100 | 31,993 | 249,649 | +679.0% [+622.3%, +733.4%] | 500 | 47 | 684 | 633 |
| 256-client/miss=100 | 405,505 | 880,271 | +117.9% [+109.5%, +122.9%] | 549 | 180 | 2,146 | 1,917 |
| 256-client/miss=500 | 105,017 | 877,414 | +723.5% [+706.9%, +780.2%] | 2,376 | 181 | 3,391 | 1,974 |
| 256-client/miss=100/100MB/s | 94,959 | 863,820 | +813.4% [+802.0%, +850.0%] | 2,589 | 179 | 3,555 | 1,917 |
| 256-client/lan/miss=100 | 185,881 | 245,199 | +31.4% [+30.7%, +32.3%] | 1,360 | 1,008 | 1,950 | 1,819 |

cache-4096 was within the interval of cache-256 in every row. Peak RSS was 13 to 74 MB. The
model keeps no copy of the entries, so the one outlier, 73.9 MB for cache-256 in the 100 MB/s row
against 60.8 and 62.4 MB for the other modes, is run-to-run variation.

The leader read 6,389 times for the 2,128 writes of the one-client row, warmup included: three
reads per write, one by each follower's replication stream and one by the state-machine worker.
Without a cache, a write waits for a replication read, then for the read that applies it, so at
least 200 µs of its 365 µs p50 is reads; with the cache p50 is 29 µs. With more clients the reads
cover more entries each, so a read's fixed cost is shared: 256 clients made 2,338 reads for
51,328 writes without a cache.

## What these numbers do not show

- A real store. The miss cost is a sleep on a blocking-pool thread; RocksDB serves recent entries
  from its memtable, and a file-backed log from the page cache, at a few microseconds per read,
  as `2026-12-01-log-rocks-entries-stream` measured.
- The cost of a cache: the model's hits cost nothing and the model keeps no entries, so it shows
  neither the memory nor the copying that a wrapper would add.
- Followers and lagging readers. Only the leader's reads are reported; a follower that falls more
  than the cache behind would read from the store.

## Reproduce

From the repository root:

```sh
python3 benchmarks/minimal/scripts/hot_tail.py --profile --payload-bytes 256 --runs 10
python3 benchmarks/minimal/scripts/summarize_run.py ~/.cache/openraft-bench/runs/<run-id>
```
