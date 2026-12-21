# log-wal

A write-ahead-log implementation of
[`RaftLogStorage`](https://docs.rs/openraft/latest/openraft/storage/trait.RaftLogStorage.html),
built on the [raft-log](https://crates.io/crates/raft-log) crate.

`raft-log` stores records in chunk files in write order. A Raft log only grows at the tail, drops a
suffix on truncation and drops a prefix on purge, so a purge frees whole chunk files instead of
leaving keys for a compaction to reclaim. Compare with [log-rocks](../log-rocks/), which stores the
same data in a general-purpose LSM key-value store.

`WalLogStore::open(dir)` opens the log in `dir`, creating the directory and the log in it when they
do not exist yet. Every clone shares one log behind an async `RwLock`, so reads for replication run
at the same time as each other and only the writing methods take the lock exclusively.

```rust
let log_store = WalLogStore::<TypeConfig>::open("/path/to/raft-log-dir")?;
```

`WalLogStore::open_with_config` takes a `raft_log::Config` instead of a directory, which sets the
chunk size limits, the size of the payload cache that serves reads without touching disk, and the
flush wait below.

[raft-kv-log-wal-sm-mem](../raft-kv-log-wal-sm-mem/) is a runnable key-value application built on
this log store.

## Adapting openraft to raft-log

Two pieces of glue sit between the two crates.

`raft-log` reads and writes every value through the `codeq::Codec` trait, which openraft types do
not implement. `src/codec.rs` adds that impl with two wrappers: `MsgPack<T>` for any serde type, and
`MsgPackVote<C>` for the vote, which additionally needs the `PartialOrd` that `raft_log::Types::Vote`
requires. Both encode with MessagePack, because a decoder has to stop at the end of one value in a
stream that holds more records after it.

`raft-log` hands a flush to a background worker and returns before the data reaches disk. The worker
calls back when the write lands. `src/callback.rs` routes that result either to openraft, which
tracks it as flushed IO, or to a caller that waits for the flush before returning.

## What reaches disk, and when

`append` and `save_vote` fsync. A vote decides an election and an append is the entry openraft
promises to a quorum, so neither may be lost. `save_vote` waits for the fsync before returning;
`append` returns at once and lets openraft learn about the completion through its callback.

`save_committed` and `truncate_after` do not fsync. Each one writes a record that a crash may drop,
and neither loss breaks correctness. A lost `save_committed` record leaves the older committed
marker on disk. `StorageHelper` re-applies logs at startup only through the marker that
`read_committed()` returns, so startup re-applies fewer entries, and the rest are applied after
this node learns the cluster's commit. A lost `truncate_after` record leaves the conflicting suffix
in place. Records reach disk in the order they are written, so every `append` written after the
truncation is lost with it: the log goes back to what it held before the truncation, and the
leader replaces the conflicting suffix again. The records reach disk with the next `append`. Without
that ordering, a store must not let an `append` reach disk before an earlier `truncate_after`; see
`RaftLogStorage::truncate_after`.

`purge` fsyncs, for the disk space rather than for the record. Losing a purge record is as harmless
as losing the two above, but `raft-log` unlinks a purged chunk file only after the covering purge
record is on disk. Without the fsync the freed space would wait for the next `append`, and a node
that stops writing after a purge would never get it back. `purge` queues the fsync and returns
without waiting for it.

## The flush wait

`raft-log`'s flush worker waits up to `wal.flush_batch_wait`, 1 ms by default, for more writes
before it syncs, so that one sync covers several appends. Whether the wait pays depends on how the
leader replicates. Three `benchmarks/durable` nodes on NVMe drives, with 100 or 500 µs of network
delay each way and 16 clients unless noted,
[measured it](../../benchmarks/reports/2026-12-10-phases-with-network-delay-and-disk/report-full.md):

- With `RaftNetworkV2`'s default `stream_append()`, one AppendEntries request in flight per
  follower, no second append reaches a follower while it waits. The wait held each follower append
  1.14 to 1.15 ms before its sync, the largest part of a write, which took 1.13 to 1.93 ms longer
  at p50 than with no wait.
- With a `stream_append()` that streams up to 64 requests, the 1 ms wait grouped 3.5 to 5.0
  appends per sync, 0.20 to 0.28 syncs per write against 0.72 to 0.99 without it. But a write with
  16 clients took 1.55 to 1.81 times as long at p50 as with no wait.
- With the same streaming and 64 requests in flight, each request carried about one entry, and a
  wait shorter than the gap between a follower's appends grouped little. With 100 µs of delay and
  appends about 80 µs apart, 50 µs halved the syncs per write, 0.40 to 0.42 against 0.74 to 0.79,
  for a 7% higher p50 and 9% less CPU per write; 200 µs cut the CPU by 14% for 20%. With 500 µs of
  delay and appends 197 µs apart, 50 µs cut the CPU by 5% for 9%, and 200 µs by 15% for 6%.
- With 2 requests in flight, each request already carried 2.5 to 4.8 entries. A wait of 50 to
  200 µs raised the p50 by 4 to 71% for 1 to 8% less CPU, and 500 µs, with 100 µs of delay, fell
  behind the load. With 100 µs of delay, 2 in flight without a wait had the p50 of 64 in flight
  with 50 µs, at 21% less CPU per write.
- With 64 in flight at 1,250 to 12,489 writes/s, a wait well below the gap between appends
  grouped little and added its own length plus about 50 µs. A wait just above the gap halved the
  syncs and saved 11 to 18% of the CPU per write for 6 to 13% more p50. With 16 clients at
  12,489 writes/s and 100 µs of delay, 750 µs and 1 ms fell behind the load.
- With 256 or 1,024 clients streaming, the cluster saturated at 89,285 to 89,597 writes/s without
  a wait and at 92,421 to 103,444 with the 1 ms default.

Which wait suits which load:

- **One request in flight per follower, few in flight, or one client:** no wait. Each request
  already carries what arrived while the previous one was out, and a lone write waits the whole
  wait.
- **Many requests in flight, latency first:** a wait a little longer than the gap between a
  follower's appends, which is about one second over the write rate: 100 µs at 12,489 writes/s,
  200 µs at 5,064, 500 µs at 2,500. It saved 11 to 18% of the CPU per write for 6 to 13% more
  p50 in these runs. A shorter wait adds latency and saves little.
- **The most writes per second:** the 1 ms default, with enough clients in flight. Each write then
  takes over 1 ms, so 16 clients offered 12,489 writes/s completed only 9,022 to 9,178.

The examples keep the default. To sync without waiting:

```rust
let mut config = raft_log::Config::new("/path/to/raft-log-dir");
config.wal.flush_batch_wait = Some(std::time::Duration::ZERO);
let log_store = WalLogStore::<TypeConfig>::open_with_config(config)?;
```

A zero wait still groups the writes already queued when the worker starts a sync.
