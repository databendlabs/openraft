# log-rocks

A RocksDB-backed implementation of
[`RaftLogStorage`](https://docs.rs/openraft/latest/openraft/storage/trait.RaftLogStorage.html).

This crate stores Raft log entries and metadata in the `logs` and `meta` RocksDB column families.
`RocksLogStore::open()` creates a standalone database. A caller that already owns a suitable
database can instead pass an `Arc<rocksdb::DB>` to `RocksLogStore::new()`.

## Performance

Raft log workloads are mostly append-only, with occasional suffix truncation and prefix purging.
RocksDB is a general-purpose LSM key-value store, so its memtables, compaction, and write
amplification add overhead that a purpose-built append-only log can avoid.

This implementation is useful as a durable example, but it does not provide optimal log-store
performance. Benchmark the workload and consider a dedicated append-only storage engine for
production deployments where log throughput or latency matters.

`RocksLogStore::open_with_tail_cache(path, entries)` opts into `openraft::impls::LogTailCache`,
a count-bounded cache of decoded entries. Replication and apply use it. A hit clones the
appended entries, so the entry codec must preserve them across a round trip. Any range the
cache cannot serve in full goes to RocksDB. `open()` leaves the cache off, and the cache starts
empty on restart.
See the [three-node benchmark](../../benchmarks/reports/2026-12-27-rocks-hot-tail-cache/report-full.md).

`RocksLogStore` overrides `entries_stream()` for applications that read the log with it: it
streams the entries from a RocksDB iterator bounded to the requested range, without collecting
the range first. Openraft itself reads the entries to apply with `try_get_log_entries()`, one
call per chunk. `benches/entries_stream.rs` compares the override with the default
implementation; see
[the benchmark report](../../benchmarks/reports/2026-12-01-log-rocks-entries-stream/report-full.md).
