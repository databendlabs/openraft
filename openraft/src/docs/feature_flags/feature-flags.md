
By default openraft enables `["tokio-rt", "clap"]`.


## feature-flag `adapt-network-v1` (removed)

This feature flag has been removed since `0.10.0`.

For backward compatibility with the v1 `RaftNetwork` trait and chunk-based
snapshot transport, use the [`openraft-legacy`] crate instead.

[`openraft-legacy`]: https://crates.io/crates/openraft-legacy


## feature-flag `bench`

Exposes internal types used by the Criterion benchmarks in `openraft/benches/`.
Run them with `cargo bench --features bench -p openraft`.
Automatically enables `tokio-rt` because the benchmark helpers use `TokioRuntime`.

## feature-flag `bt`

attaches backtrace to generated errors.
This feature requires nightly Rust on older toolchains due to the `error_generic_member_access` feature, which has been stabilized in recent nightly versions.


## feature-flag `clap`

Enables building [`Config`] from command-line arguments via
[`Config::build`], and derives [`clap::Parser`] on `Config`.
Pulls in `clap`. Byte sizes like `3MiB` for
`Config::snapshot_max_chunk_size` are parsed by openraft itself, without
another dependency.

Enabled by default. When disabled, `Config` must be constructed
programmatically using [`Config::default`] and struct-update syntax:

```rust,ignore
use openraft::Config;

let config = Config {
    cluster_name: "my-cluster".into(),
    election_timeout_min: 200,
    ..Default::default()
};
```

[`Config`]: crate::Config
[`Config::build`]: https://docs.rs/openraft/latest/openraft/struct.Config.html#method.build
[`Config::default`]: crate::Config::default
[`clap::Parser`]: https://docs.rs/clap/latest/clap/trait.Parser.html


## feature-flag `compat`

Enables compatibility supporting types.
Implies `serde`, since these types are serialization shims.

## feature-flag `loosen-follower-log-revert` (removed)

This feature flag has been removed since `0.10.0`.

Use [`Config::allow_log_reversion`] instead to allow a follower's log to revert
to an earlier state.

[`Config::allow_log_reversion`]: crate::Config::allow_log_reversion


## feature-flag `metrics-logids`

Includes `LogIdList` in [`RaftMetrics`] and [`RaftDataMetrics`].
This is primarily used for deterministic testing, where the exact per-leader
log state needs to be observable through metrics.

Since `LogIdList` is heap-allocated, it is gated behind this feature flag
to avoid overhead in production builds.

[`RaftMetrics`]: crate::metrics::RaftMetrics
[`RaftDataMetrics`]: crate::metrics::RaftDataMetrics


## feature-flag `proptest`

Makes [`Suite::test_all()`] also run a model test of the log store. The test
makes random sequences of the log store calls that openraft makes, each on a
fresh store, and after each call checks that `get_log_state()`,
`try_get_log_entries()`, `entries_stream()`, `read_vote()` and
`read_committed()` return what a model of the store holds. A failure reports
the shrunk sequence and the `PROPTEST_RNG_SEED` that reproduces it.
`PROPTEST_CASES` sets the number of sequences, 64 by default.

Pulls in `proptest`. Enable it in the dev-dependencies of a storage
implementation:

```toml
[dev-dependencies]
openraft = { version = "0.10", features = ["proptest"] }
```

[`Suite::test_all()`]: crate::testing::log::Suite::test_all


## feature-flag `runtime-stats`

**Unstable**: This feature is experimental and the API may change in future versions.

Exposes the `stats` module and adds the `Raft::runtime_stats()` method
for accessing runtime statistics.

Without this feature, openraft keeps no histograms. With it, each node allocates
about 36 KiB for its histograms, and a process builds the scale tables of
`base2histogram`, about 25.6 MiB, when it creates its first node.

When enabled, the `stats` module provides:
- `Histogram`: Tracks distribution of values in logarithmic buckets
- `RuntimeStats`: Contains histograms for apply and append batch sizes, plus
  lifecycle latency histograms, core-loop busy time, and its histogram

Example usage:
```rust,ignore
use openraft::stats::RuntimeStats;

let raft = Raft::new(...).await?;
let stats: RuntimeStats = raft.runtime_stats().await?;
println!("Total applies: {}", stats.apply_batch.total());
println!("P99 batch size: {:?}", stats.apply_batch.percentile(0.99));
```

Every node records when each log entry reaches 6 lifecycle stages:

- **proposed**: for a client write, just before the write message is sent to
  `RaftCore`; for a membership change, just before `RaftCore` writes its entry.
- **received**: after `RaftCore` admits the write, assigns log IDs, builds the
  entries, and queues the storage append. The gap from **proposed** includes
  API channel queueing, batching, admission, and append preparation; it does
  not end when `RaftCore` dequeues the request.
- **submitted**: just before `RaftCore` calls `append` on the log store.
- **persisted**: when `RaftCore` handles the notification that the local log
  write completed, not when the storage callback runs. The gap from
  **submitted** includes storage I/O and the delivery of that notification.
- **committed**: when `RaftCore` starts saving the committed log ID and
  applying the entry. This is local commit processing, not the time a quorum
  committed the entry.
- **applied**: when `RaftCore` handles the state machine worker's apply
  result, not when the worker finished applying the entry.

Only the leader that proposed an entry observes **proposed** and **received**.
A follower, and a leader for the blank entry it appends after its election,
first observes an entry at **submitted**, and records that time for the two
earlier stages too. The proposed→received and received→submitted samples of
such an entry are zero because those intervals were not observed, not because
they took no time, and its proposed→applied sample starts at local
submission.

`RaftCore` merges queued client writes into one batch, and the batch keeps the
proposal time of its first write. Every entry of the batch gets that time, so
for a later write of the batch, proposed→received is measured from the first
write's proposal, not its own.

`RuntimeStats::log_stage`, a `LogStages`, keeps the most recent
`Config::log_stage_capacity` records of each stage, 1024 by default. One record
covers the entries that reached the stage together, such as one storage append
or one apply result; recording one more evicts the oldest. Entries this node
did not observe, such as those applied before it started or covered by an
installed snapshot, are left out.

Each call to `Raft::runtime_stats()` rebuilds
`RuntimeStats::log_stage_histograms`, a `LogStageHistograms`, from the entries
for which `log_stage` still holds all 6 stages: `proposed_to_received` through
`committed_to_applied` for the adjacent stages, and `proposed_to_applied`, in
microseconds, with one sample per entry. These histograms describe this
retained window, not the node's lifetime: an evicted or not yet applied entry
has no sample. The batch-size histograms, such as `apply_batch`, instead count
every sample since the node started.


## feature-flag `serde`

Derives `serde::Serialize, serde::Deserialize` for type that are used
in storage and network, such as `Vote` or `AppendEntriesRequest`.

These derives do not provide a stable wire or storage format. OpenRaft does not
guarantee that serialized data remains compatible across versions. Applications
that require compatibility must version or migrate their data.

## feature-flag `singlethreaded` (removed)

This feature flag has been renamed to `single-threaded` since `0.10.0`.

Please update your `Cargo.toml` to use `single-threaded` instead.


## feature-flag `single-term-leader` (removed)

This feature flag has been removed since `0.10.0`.
Use [`leader_id_std::LeaderId`] in [`RaftTypeConfig`] instead.

Allows only one leader to be elected in each `term`.
This is the standard raft policy, which increases election conflict rate
but reduce `LogId` size(`(term, node_id, index)` to `(term, index)`).

Read more about how it is implemented in:
[`leader_id`](crate::docs::data::leader_id)
and [`vote`](crate::docs::data::vote).


## feature-flag `single-threaded`

Removes `Send` and `Sync` bounds from `AppData`, `AppDataResponse`, `RaftPayload`, `SnapshotData`
and other types to force the asynchronous runtime to spawn any tasks in the current thread.
This is for any single-threaded application that never allows a raft instance to be shared among multiple threads.
This feature relies on the `async_fn_in_trait` language feature that is officially supported from Rust 1.75.0.
If the feature is enabled, affected asynchronous trait methods will not require `Send` bounds.
In order to use the feature, `AsyncRuntime::spawn` should invoke `task::spawn_local` or equivalents.


## feature-flag `tokio-rt`

Using `tokio` as the default runtime implementation.
With this feature disabled, application should implement and set the
async-runtime to `AsyncRuntime` manually in [`RaftTypeconfig`] implementation.


## feature-flag `tracing-log`

Enables "log" feature in `tracing` crate, to let tracing events
emit log record.
See: [tracing doc: emitting-log-records](https://docs.rs/tracing/latest/tracing/#emitting-log-records)


## feature-flag `type-alias`

The type shortcuts in `openraft::type_config::alias` are always available. This
feature also exports them under the shorter path `openraft::alias`.

For example:
```rust,ignore
use openraft::alias::SnapshotDataOf;

struct MyTypeConfig;
struct MyStateMachine;
impl RaftTypeConfig for MyTypeConfig { /*...*/ }
impl RaftStateMachine<MyTypeConfig> for MyStateMachine { /*...*/ }

// The following two lines are equivalent:
let snapshot_data: SnapshotDataOf<MyTypeConfig, MyStateMachine>;
let snapshot_data: <MyStateMachine as RaftStateMachine<MyTypeConfig>>::SnapshotData;
```

Note that the type shortcuts are not stable and may be changed in the future.
It is also a good idea to copy the type shortcuts to your own codebase if you
want to use them.

[`RaftTypeConfig`]: crate::RaftTypeConfig
[`leader_id_std::LeaderId`]: crate::impls::leader_id_std::LeaderId
