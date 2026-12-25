# Entry timestamps

A leader can store a timestamp in each entry it appends. Every replica reads the same timestamp
from the same entry, so a state machine can use it as a time that all replicas agree on, for
example to expire client sessions, where each replica's own clock would differ. Timestamps do not
decrease in log order, also across leader changes, except in the cases that
[Reading timestamps](#reading-timestamps) lists.

Timestamps are off by default. Entries and snapshot metadata keep their existing formats.

## Enabling timestamps changes stored and sent formats

**Enabling timestamps changes what nodes write to their log store's WAL, to their snapshot store
and to the network.** A node may be unable to read the records written before the switch, and a
node that has not switched yet may be unable to read the new ones. Openraft converts no stored or
sent data: the application's codecs must read both forms.

What changes:

- **Log entries**, in the WAL and in `AppendEntries` requests: each [`Entry`] gains a `timestamp`
  field, written after the payload.
- **[`SnapshotMeta`]**, wherever the state machine stores it and the network sends it: with a
  timestamp type other than [`NoTimestamp`], it writes `last_timestamp` and
  `last_membership_timestamp` after `snapshot_id`. The chunked v1 snapshot protocol writes both
  fields too.
- **The state machine's own data and snapshots**, if it stores the log time described in
  [Reading timestamps](#reading-timestamps).

Whether a codec reads both forms depends on the format. [`Entry`] and [`SnapshotMeta`] write
timestamp fields last and read missing timestamps as the default where the format allows it:

- A format that names its fields, such as JSON or RON, reads both. A reader without timestamps
  skips the fields, unless it denies unknown fields.
- A positional format that records the field count, such as `rmp_serde::to_vec`, reads a record
  without timestamps as the default, but a reader without timestamps fails on a record with them.
- A positional format without the count, such as bincode or postcard, reads neither. A new reader
  expects timestamps that an old record lacks, and an old reader leaves those bytes
  unread. Either fails, or, in a record nested in a larger one, reads the fields that follow from
  the wrong bytes without an error.
- Rolling back to a version without timestamps meets the same problems.

## Switching a running cluster

Nodes of both forms run at once during a rolling upgrade, so switch in steps:

1. With a positional format, first upgrade every node to codecs that read both forms while still
   writing the old one, for example with a version prefix that no old record starts with.
2. Upgrade every node to the timestamp type, without a source. Every entry carries the default
   timestamp, which stands for none.
3. Restart each node with a [`TimestampSource`]. Until every node has one, timestamps in the log
   can decrease: a leader without a source writes the default. A state machine that keeps the
   greatest timestamp it applied is not affected.

Test each codec with records that the running version wrote, not only with a fresh round trip, as
[durable schemas] describes.

## Setting up

Set [`RaftTypeConfig::Timestamp`] to the timestamp type:

```ignore
openraft::declare_raft_types!(
    pub TypeConfig:
        D = Request,
        R = Response,
        Timestamp = u64,
);
```

- The timestamp type, such as `u64` milliseconds since the Unix epoch, implements
  [`RaftTimestamp`]. `Default` stands for no timestamp, so it must not be greater than a real one,
  as `0` is not. A float is no timestamp, because its `NaN` breaks `Eq`.
- Each [`Entry`] holds its timestamp in [`Entry::timestamp`], whatever its payload, the default
  [`EntryPayload`] included. The [integration test] has a complete config.
- Each node gets its own [`TimestampSource`], installed before the node starts:

```ignore
// `WallClockMs` is the example source of `TimestampSource`.
let raft = Raft::build(id, config, network, log_store, state_machine)
    .await?
    .with_timestamp_source(WallClockMs)
    .run();
```

A node that [`Raft::new()`] starts has no source, and its entries carry no timestamp.
[`with_timestamp_source()`] takes a source of the config's timestamp type.

## How the leader stamps entries

For each batch it appends, such as client writes, a membership change or the blank entry of a new
leader, the leader stamps the first entry with [`now(last)`][`TimestampSource::now()`] and each
later entry with [`next(prev)`][`TimestampSource::next()`]. A batch reads the clock once. The
entry that [`Raft::initialize()`] appends is stamped the same way.

`last` is the greatest timestamp the node has observed, even when it has no source of its own.
It observes entries it stamps or accepts and the [log time][`SnapshotMeta::last_timestamp()`] of
snapshots it builds or installs. At startup, it uses the recovered applied watermark, the
snapshot and the last log entry. A follower that becomes leader therefore continues from the
previous leader's time, even when its clock is behind.

- `now()` must not return less than `last`, and `next()` must return more than `prev`. Debug builds
  panic on a smaller value; release builds store `last` or `prev` in its place.
- `last` does not decrease while the node runs, even if an entry that raised it is truncated.
  After a restart, the node reconstructs `last` from storage.
- In debug builds, a follower checks that the timestamps of each batch it receives do not decrease,
  ignoring entries without one.

## Reading timestamps

- In [`apply()`], keep `log_time = max(log_time, timestamp)` with the applied state. Every replica
  computes the same `log_time`. Return it with the last applied log ID in [`applied_state()`].
  Return the last membership with its own entry timestamp, not `log_time`.
- In [`build_snapshot()`], pass both positions from the captured prefix to [`SnapshotMeta::new()`].
  The last log position carries `log_time`, even when the last entry had no timestamp. An empty
  snapshot has no last log position and no log time. On install, restore both positions so the
  store can rebuild the snapshot after the logs are purged.
- An entry without a timestamp holds the default, such as one written before the switch or by a
  leader without a source.

A persistent state machine stores both positions atomically with its application changes. A
transient one restores them from its snapshot and replays retained committed logs. A store or
snapshot that has a log position but does not record its timestamp uses the default.

## A wall-clock source

The [`TimestampSource`] docs show two wall-clock sources: one in milliseconds, whose entries in a
batch count up by 1 ms, and one in nanoseconds, which gives every entry its own timestamp. Both
return at least `last`, so:

- when the clock jumps back, log time stands still until the clock catches up;
- when the clock jumps ahead, log time stays ahead, because later leaders continue from it;
- in milliseconds, a batch of 1,000 entries spans 1 s, so under load log time can run ahead of the
  clock. A finer unit avoids that.

[durable schemas]: crate::docs::components::state_machine#deterministic-commands-and-durable-schemas
[integration test]: https://github.com/databendlabs/openraft/blob/main/tests/tests/client_api/t10_entry_timestamp.rs
[`with_timestamp_source()`]: `crate::UnstartedRaft::with_timestamp_source`
[`SnapshotMeta`]: `crate::storage::SnapshotMeta`
[`SnapshotMeta::last_timestamp()`]: `crate::storage::SnapshotMeta::last_timestamp`
[`SnapshotMeta::new()`]: `crate::storage::SnapshotMeta::new`
[`applied_state()`]: `crate::storage::RaftStateMachine::applied_state`
[`NoTimestamp`]: `crate::impls::NoTimestamp`
[`RaftTypeConfig::Timestamp`]: `crate::RaftTypeConfig::Timestamp`
[`RaftTimestamp`]: `crate::timestamp::RaftTimestamp`
[`TimestampSource`]: `crate::timestamp::TimestampSource`
[`TimestampSource::now()`]: `crate::timestamp::TimestampSource::now`
[`TimestampSource::next()`]: `crate::timestamp::TimestampSource::next`
[`Entry`]: `crate::impls::Entry`
[`Entry::timestamp`]: `crate::impls::Entry::timestamp`
[`EntryPayload`]: `crate::impls::EntryPayload`
[`Raft::new()`]: `crate::Raft::new`
[`Raft::initialize()`]: `crate::Raft::initialize`
[`apply()`]: `crate::storage::RaftStateMachine::apply`
[`build_snapshot()`]: `crate::storage::RaftSnapshotBuilder::build_snapshot`
