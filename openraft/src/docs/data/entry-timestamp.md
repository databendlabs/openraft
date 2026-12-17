# Entry timestamps

A leader can store a timestamp in each entry it appends. Every replica reads the same timestamp
from the same entry, so a state machine can use it as a time that all replicas agree on, for
example to expire client sessions, where each replica's own clock would differ. Timestamps do not
decrease in log order, also across leader changes, except in the cases that
[Reading timestamps](#reading-timestamps) lists.

Timestamps are off by default. A config without them pays nothing, and its formats do not change.

## Enabling timestamps changes stored and sent formats

**Enabling timestamps changes what nodes write to their log store's WAL, to their snapshot store
and to the network.** A node may be unable to read the records written before the switch, and a
node that has not switched yet may be unable to read the new ones. Openraft converts no stored or
sent data: the application's codecs must read both forms.

What changes:

- **Log entries**, in the WAL and in `AppendEntries` requests: the payload gains a timestamp
  field. The default [`EntryPayload`] stores none, so a config that uses it switches to a payload
  type of its own, which must also read the records that `EntryPayload` wrote.
- **[`SnapshotMeta`]**, wherever the state machine stores it and the network sends it: with a
  timestamp type other than [`NoTimestamp`], it gains a fourth field, `last_timestamp`. So does
  `openraft_legacy::network_v1::SnapshotMeta`, the metadata of the chunked v1 snapshot protocol.
- **The state machine's own data and snapshots**, if it stores the log time described in
  [Reading timestamps](#reading-timestamps).

Whether a codec reads both forms depends on the format:

- A format that names its fields, such as JSON or RON, can read both. A reader with the field
  reads a record without it as the default, if the field is `#[serde(default)]`, and a reader
  without the field skips it, unless it denies unknown fields. [`SnapshotMeta`] does both.
- A positional format, such as bincode, postcard or `rmp_serde::to_vec`, reads neither. A new
  reader expects a timestamp that an old record lacks, and an old reader leaves the timestamp's
  bytes unread. Either fails, or, in a record nested in a larger one, reads the fields that follow
  from the wrong bytes without an error.
- Rolling back to a version without timestamps meets the same problems.

## Switching a running cluster

Nodes of both forms run at once during a rolling upgrade, so switch in steps:

1. With a positional format, first upgrade every node to codecs that read both forms while still
   writing the old one, for example with a version prefix that no old record starts with.
2. Upgrade every node to the timestamp type and payload, without a source. Every entry carries
   the default timestamp, which stands for none.
3. Restart each node with a [`TimestampSource`]. Until every node has one, timestamps in the log
   can decrease: a leader without a source writes the default, and a node that starts on a log
   ending in such an entry does not know the timestamps before it. A state machine that keeps the
   greatest timestamp it applied is not affected.

Test each codec with records that the running version wrote, not only with a fresh round trip, as
[durable schemas] describes.

## Setting up

Set [`RaftTypeConfig::Timestamp`] to the timestamp type, and use a payload that stores one:

```ignore
openraft::declare_raft_types!(
    pub TypeConfig:
        D = Request,
        R = Response,
        Timestamp = u64,
        Payload = MyPayload,
);
```

- The timestamp type, such as `u64` milliseconds since the Unix epoch, implements
  [`RaftTimestamp`]. `Default` stands for no timestamp, so it must not be greater than a real one,
  as `0` is not. A float is no timestamp, because its `NaN` breaks `Eq`.
- The payload implements [`Timestamped`] with the same type, and the default [`Entry`] forwards it
  to its payload. The default [`EntryPayload`] stores no timestamp. A custom [`RaftEntry`]
  implements [`Timestamped`] itself. The [integration test] has a complete config.
- Each node gets its own [`TimestampSource`], installed before the node starts:

```ignore
// `WallClockMs` is the example source of `TimestampSource`.
let raft = Raft::build(id, config, network, log_store, state_machine)
    .await?
    .with_timestamp_source(WallClockMs)
    .run();
```

A node that [`Raft::new()`] starts has no source, and its entries carry no timestamp.
[`with_timestamp_source()`] does not compile unless the entries store the config's timestamp type.

## How the leader stamps entries

For each batch it appends, such as client writes, a membership change or the blank entry of a new
leader, the leader stamps the first entry with [`now(last)`][`TimestampSource::now()`] and each
later entry with [`next(prev)`][`TimestampSource::next()`]. A batch reads the clock once. The
entry that [`Raft::initialize()`] appends is stamped the same way.

`last` is the greatest timestamp the node knows of in its log: those it stamped, that of the last
entry of each batch it received, the `last_timestamp` of each snapshot it installs, and, at
startup, those of its snapshot and its last log entry. A follower that becomes leader therefore
continues from the previous leader's time, even when its clock is behind.

- `now()` must not return less than `last`, and `next()` must return more than `prev`. Debug builds
  panic on a smaller value; release builds store `last` or `prev` in its place.
- `last` may come from an entry that was later truncated, so it errs high.
- In debug builds, a follower checks that the timestamps of each batch it receives do not decrease,
  ignoring entries without one.

## Reading timestamps

- In [`apply()`], read [`get_timestamp()`] and keep `log_time = max(log_time, timestamp)` with the
  state and in its snapshots. Every replica computes the same `log_time`.
- In [`build_snapshot()`], set [`SnapshotMeta::last_timestamp`] to `log_time`. A node that
  installs the snapshot, or restarts on it with its log purged, then continues from that time.
- An entry without a timestamp returns the default, such as one written before the switch or by a
  leader without a source.

Timestamps can decrease where `last` lags behind the log, and the `max()` keeps `log_time` from
going back then:

- the state machine leaves `last_timestamp` at the default;
- a node starts on a log that ends in an entry without a timestamp;
- a node crashed after its state machine applied entries that its log store had not flushed: at
  startup the log is purged up to the applied log ID, and an older snapshot does not cover them.

A source can close these gaps too, by not returning less than the `log_time` the state machine
has applied, read through a value the two share.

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
[`SnapshotMeta::last_timestamp`]: `crate::storage::SnapshotMeta::last_timestamp`
[`NoTimestamp`]: `crate::impls::NoTimestamp`
[`RaftTypeConfig::Timestamp`]: `crate::RaftTypeConfig::Timestamp`
[`RaftTimestamp`]: `crate::timestamp::RaftTimestamp`
[`Timestamped`]: `crate::timestamp::Timestamped`
[`get_timestamp()`]: `crate::timestamp::Timestamped::get_timestamp`
[`TimestampSource`]: `crate::timestamp::TimestampSource`
[`TimestampSource::now()`]: `crate::timestamp::TimestampSource::now`
[`TimestampSource::next()`]: `crate::timestamp::TimestampSource::next`
[`Entry`]: `crate::impls::Entry`
[`EntryPayload`]: `crate::impls::EntryPayload`
[`RaftEntry`]: `crate::entry::RaftEntry`
[`Raft::new()`]: `crate::Raft::new`
[`Raft::initialize()`]: `crate::Raft::initialize`
[`apply()`]: `crate::storage::RaftStateMachine::apply`
[`build_snapshot()`]: `crate::storage::RaftSnapshotBuilder::build_snapshot`
