# A decoded hot-tail cache on RocksDB

For [#2605](https://github.com/databendlabs/openraft/issues/2605), `openraft::impls::LogTailCache`
wrapped an unmodified RocksDB log store. With 256 cached entries at 8,000 offered writes/s,
the cache served about 98–99% of leader apply-range calls and 63–68% of replication-range calls.
Throughput, CPU, and p99 gains did not repeat. Leave caching opt-in.

## Setup

- Three durable RocksDB nodes on one Apple M3 Max (16 cores, macOS 14.5, APFS SSD), with separate
  log and state-machine databases per node and Raft RPCs over loopback HTTP. Both modes used the
  same release binary and durability settings. The snapshot threshold was 65,536 entries; no
  run reached it.
- Each run started with fresh databases, 1.5 s of warmup, a 6 s measurement window, and up to 15 s
  to drain. The Rust client used three Tokio workers; each node used four. Each pair ran both
  cache capacities consecutively and reversed their order in even-numbered pairs. The host
  sampler did not observe a compiler.
- A cache hit skips the RocksDB iterator and JSON decoding, but still clones owned entries.
  A range goes entirely to RocksDB if the cache lacks any requested index or a log write is
  in progress. The counters separate `try_get_log_entries()` (mainly apply) from
  `limited_get_log_entries()` (replication). They count calls through post-workload sampling,
  including startup, not entries or physical disk reads.
- The [earlier benchmark](../2026-12-03-hot-tail-cache/report-full.md) modeled a fixed 100 or 500 µs
  cost on log reads. These runs add no synthetic read delay and include the cost of the cache.

## Generic wrapper

Each number is the median for its mode, from [three pairs per workload](results/tables.md#generic-wrapper).
Throughput counts completions during measurement. Client p99 includes queueing for completed writes
and excludes rejects. CPU is user plus system time per completed write on the leader. RSS is the
leader process's high-water mark, including both RocksDB databases. All writes carried 4 KiB.

| offered writes/s | clients | writes/s off → on | p99 ms off → on | leader CPU µs/write off → on | leader peak RSS MiB off → on |
| :-- | --: | --: | --: | --: | --: |
| 1,000 | 16 | 1,000 → 1,000 | 6.55 → 7.34 | 383.3 → 373.3 | 112.5 → 113.2 |
| 8,000 | 128 | 7,647 → 7,417 | 243.27 → 369.10 | 146.8 → 145.0 | 255.7 → 263.1 |
| 1,500, follower restart | 32 | 1,500 → 1,470 | 335.54 → 268.44 | 289.2 → 290.8 | 158.4 → 156.4 |

- At 1,000 writes/s, the wrapper served at least 99.94% of both kinds of leader range reads.
  No writes were rejected; paired p99 and CPU changes varied in sign.
- At 8,000 offered writes/s, the wrapper served 98.4–98.9% of leader `try_get_log_entries()`
  and 62.6–68.1% of `limited_get_log_entries()` calls. Both modes rejected writes. Paired
  throughput changed −21.4% to +1.2%, and p99 changed −20.7% to +100%. The wrapper keeps the
  cache unavailable throughout the inner write and clones retained entries on append. The
  trials do not isolate either cost from queueing and host variation.
- Each restarted follower caught up from 1,813–1,823 entries behind, with no leader purge.
  The leader counted 12–121 replication misses in the cached runs, including steady-state
  reads. Replay latency was not timed separately.

All 18 wrapper runs passed the final applied-index, value, and CAS checks and finished with
node 1 as leader. One-minute host load was 7.5–11.8. These short runs on one shared host and
one store do not establish a suitable default capacity.

## Store-local prototype

Before the wrapper, `log-rocks` moved decoded entries into the cache under the RocksDB write
lock. The wrapper and prototype were measured separately, not head-to-head. Here are the mode
medians from the [20 prototype pairs](results/tables.md#store-local-prototype):

| payload, offered writes/s | clients | pairs | writes/s off → on | p99 ms off → on | leader CPU µs/write off → on | leader peak RSS MiB off → on |
| :-- | --: | --: | --: | --: | --: | --: |
| 256 B, 1,000 | 16 | 3 | 1,000 → 1,000 | 4.06 → 4.19 | 371.7 → 355.0 | 53.5 → 53.6 |
| 4 KiB, 1,000 | 16 | 4 | 1,000 → 1,000 | 5.11 → 5.31 | 369.2 → 375.0 | 110.8 → 114.0 |
| 4 KiB, 3,500 | 48 | 4 | 3,173 → 3,370 | 805.31 → 461.37 | — | — |
| 4 KiB, 8,000 | 128 | 6 | 7,476 → 7,338 | 301.99 → 247.46 | 129.8 → 125.9 | 257.1 → 265.3 |
| 4 KiB, 1,500, follower restart | 32 | 3 | 1,499 → 1,500 | 285.21 → 201.33 | 242.2 → 274.4 | 156.7 → 158.1 |

- At 1,000 writes/s, both payload sizes completed the offered load without rejects. The cache
  hit all of the leader's `try_get_log_entries()` calls and at least 99.97% of its replication
  reads. p99 and CPU changes varied in sign. With 4 KiB payloads, leader peak RSS rose by about
  2–4 MiB in every pair; that is a whole-process measurement, not the cache's size.
- At 8,000 offered writes/s, the median **paired** p99 change was −32.7% (−82.4% to +17.2%).
  Paired throughput changed −4.9% to +32.2%, and CPU per write −18.6% to +22.1%. The leader
  hit 99.0–99.4% of `try_get_log_entries()` calls and 80.0–83.7% of replication calls. The
  3,500/s row was also unstable: both modes rejected requests, and three runs ended under a
  different leader, so leader CPU and RSS are omitted in that row.
- The restarted follower was 1,812–1,852 entries behind before restart, past the cache window
  and with no logs purged. It caught up in every run. The leader counted 12–27 replication
  misses in cached runs; those counts include the whole run. Client p99 fell in all three pairs,
  but the runs did not time replay separately.

All 40 prototype runs passed the same checks. One-minute host load was 7.0–12.6.

## Reproduce

Run each wrapper row with both capacities using the same release binaries. For the restart row,
add `--scenario restart --fault-after 1.5 --fault-seconds 1.2` and set `--clients 32` and
`--write-rate 1500`. Use a fresh output directory for each trial.

```sh
export CARGO_TARGET_DIR="$PWD/target/hot-tail"
cargo build --release --manifest-path benchmarks/durable/Cargo.toml --features rocks --bins
out=$(mktemp -d)
for capacity in 0 256; do
  RUST_LOG=error python3 benchmarks/minimal/scripts/process_profile.py --backend rocks \
    --binary "$CARGO_TARGET_DIR/release/bench-durable-node" \
    --load-generator rust --load-binary "$CARGO_TARGET_DIR/release/bench-durable-load" \
    --output "$out/$capacity" --rocks-tail-cache-entries "$capacity" \
    --server-workers 4 --load-threads 3 --port-base 41440 --snapshot-logs 65536 \
    --seconds 6 --warmup 1.5 --drain 15 --read-rate 0 --read-clients 0 \
    --clients 128 --write-rate 8000 --payload-bytes 4096
done
```

Both builds used rustc 1.102.0-nightly (`6905905bb`) and RocksDB 8.10.0.

| build | run ID | base commit | node binary SHA-256 |
| :-- | :-- | :-- | :-- |
| wrapper | `20261227-233214` | `546dd85f6` | `e7a9d89bcaf2f8ca8eed87fd7a206a126aa267d35b9f069bd9e480053538f78e` |
| prototype | `20261227-133558` | `2e9158cb0` | `82f01bbb23e23666a5a483de5470268f4e3f73b8e3d64b986a148f78fb8b71e0` |
