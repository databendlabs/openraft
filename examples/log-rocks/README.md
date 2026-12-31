# log-rocks

A RocksDB-backed implementation of
[`RaftLogStorage`](https://docs.rs/openraft/latest/openraft/storage/trait.RaftLogStorage.html).

This crate stores Raft log entries and metadata in the `logs` and `meta` RocksDB column families.
`RocksLogStore::open()` creates a standalone database. A caller that already owns a suitable
database can instead pass an `Arc<rocksdb::DB>` to `RocksLogStore::new()`.

`RocksLogStore::open_read_only()` opens an existing database without creating column families or
repairing purged entries. Use it, together with `first_log_id()`, when inspecting a stopped copy
for recovery; it never writes the database.

## Release checks

Run these from the repository root before releasing changes to the RocksDB stores:

| Command | Coverage |
|---|---|
| `make test-example-log-rocks` | Log conformance and reopen, including injected WAL sync errors reaching `save_vote()` and append completion. |
| `make test-example-sm-rocks` | [Process interruption](../sm-rocks/src/state_machine/recovery_test/crash_test.rs) at apply and snapshot publication boundaries, followed by reopening the database. |
| `make test-example-raft-kv-rocksdb` | [Cluster recovery](../raft-kv-rocksdb/tests/cluster/test_snapshot_recovery.rs), including a restarted snapshot recipient that resumes replication. |

The [snapshot crash simulation](../../tests-turmoil/src/scenarios/snapshot_install_crash_test.rs)
also drops unflushed log writes in its power-loss model. Killing a RocksDB process
leaves the OS and storage caches running; these real-backend tests do not prove
recovery after power loss.

## Performance

Raft log workloads are mostly append-only, with occasional suffix truncation and prefix purging.
RocksDB is a general-purpose LSM key-value store, so its memtables, compaction, and write
amplification add overhead that a purpose-built append-only log can avoid.

This implementation is useful as a durable example, but it does not provide optimal log-store
performance. Benchmark the workload and consider a dedicated append-only storage engine for
production deployments where log throughput or latency matters.

To cache decoded log entries, wrap the store before passing it to `Raft::new`:

```rust,ignore
let store = RocksLogStore::<TypeConfig>::open(path)?;
let log = openraft::impls::LogTailCache::new(store, 256);
```

The cache starts empty and falls back to RocksDB for any range it cannot serve in full.
Use `RocksLogStore` directly to leave caching off.
See the [three-node benchmark](../../benchmarks/reports/2026-12-27-rocks-hot-tail-cache/report-full.md).

`RocksLogStore` overrides `entries_stream()` for applications that read the log with it: it
streams the entries from a RocksDB iterator bounded to the requested range, without collecting
the range first. Openraft itself reads the entries to apply with `try_get_log_entries()`, one
call per chunk. `benches/entries_stream.rs` compares the override with the default
implementation; see
[the benchmark report](../../benchmarks/reports/2026-12-01-log-rocks-entries-stream/report-full.md).
