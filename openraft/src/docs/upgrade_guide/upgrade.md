# Guide for upgrading from older version Openraft

When upgrading to a new version, first read the release notes of that version
in the [change log](https://github.com/databendlabs/openraft/blob/main/change-log.md).
Since v0.10.0, their "Upgrade tips" section lists the changes that need code or
data migration. The sections below list the upgrade steps of each release.

Commit messages start with a keyword indicating the type of change:

- `data-change:` changes on-disk data types and may require a manual upgrade.
- `change:` introduces incompatible changes.
- `feat:` adds compatible, non-breaking features.
- `fix:` contains only bug fixes.

## Upgrade from v0.10.2 to v0.10.3

- The state-machine worker passes entries to `RaftStateMachine::apply()` as it reads them from
  the log, with `RaftLogReader::try_get_log_entries()` in chunks, instead of reading a whole
  batch first. While `apply()` waits on its stream, it must not hold a lock that the log reader
  needs, or the read and the call wait for each other. An `apply()` that returns `Ok(())`
  before it takes every entry of its stream now fails the worker.
- Openraft no longer calls `RaftLogReader::entries_stream()`. An override that streamed entries
  to speed up applying has no effect there; optimize the fixed cost of a
  `try_get_log_entries()` call instead.
- `NotificationName::LocalIO` and `NotificationName::StorageError` are removed. `RaftCore` reads
  local I/O completions and storage errors from a watch channel, not as notifications, so the
  `runtime-stats` notification counts no longer include them. Remove any match arm that names
  either variant.
- `Raft::build()` returns an `UnstartedRaft`, and `Raft::run()` is no longer public: only
  `UnstartedRaft::run()` starts the node, and it returns the `Raft` handle. Before the start,
  reach the node through `UnstartedRaft::raft()`. `Raft::new()` is unchanged.
- `StorageHelper::last_membership_in_log()` is deprecated. Call
  `RaftLogReaderExt::last_membership_in_log()` on a log reader instead: it takes the index range to
  search, `[start, end)`, which it assumes lies within the log that
  `RaftLogStorage::get_log_state()` reports, and returns the last membership entry in it. To find
  the entry before that one, search again with its index as `end`.
- `RaftTypeConfig` has a new associated type `Timestamp`, the timestamp type that log entries can
  carry. `declare_raft_types!` defaults it to `NoTimestamp`, which holds no time, so a config
  declared with the macro needs no change. A `RaftTypeConfig` written by hand adds
  `type Timestamp = openraft::impls::NoTimestamp;`. Changing it from `NoTimestamp` on a running
  cluster changes the serialized form of entries, in the log store's WAL and on the wire, and of
  `SnapshotMeta`; [entry timestamps](crate::docs::data::entry_timestamp) describes what that
  affects and how to switch.
- `RaftStateMachine::applied_state()` returns an [`AppliedState<C>`](crate::storage::AppliedState)
  struct. Its `last_applied` field pairs the last applied log ID with the greatest applied
  timestamp and a unit payload. Its `last_membership` field carries the membership and its own
  log ID and timestamp. Store both as optional `AtLogPositionOf<C, P>` values, with `P = ()`
  for the last log and `P = MembershipOf<C>` for membership. If a store encodes separate fields,
  convert at that boundary: with `NoTimestamp`, use `AtLogPositionOf::<C, ()>::new(log_id, ())`
  for the applied position and `StoredMembership::try_into_entry(Default::default())` for the
  membership. Return `AppliedState::default()` when both are absent.
- Replace `SnapshotMeta` struct literals with `SnapshotMeta::new(applied.last_applied,
  applied.last_membership)` when both positions describe the captured prefix. Use `None` for
  an absent position. Do not include a stored membership ahead of the prefix.
  `last_log_id()` borrows the ID, `stored_membership()` returns a `StoredMembership`, and
  `last_log()` and `last_membership()` borrow the `AtLogPosition` values if present.
  For `openraft_legacy::network_v1::SnapshotMeta`, use `SnapshotMeta::new(meta, snapshot_id)`
  or add both `last_timestamp` and `last_membership_timestamp` to its struct literal.
  Its `into_meta()` returns a `Result`: like core metadata deserialization, it rejects a
  non-default membership without a log ID.
  With `NoTimestamp`, the serialized form of valid metadata is unchanged. The memstores,
  examples, and benchmarks do not migrate their old snapshot payloads. The gRPC example's
  snapshot header also changes without migration support.
- `MembershipState` also takes the configured timestamp type. Its `committed()` and `effective()`
  methods return optional `AtLogPosition` references. Read `payload` for the membership or use
  `committed_log_id()` and `effective_log_id()` to borrow only the ID. Metrics still expose
  `StoredMembership`.
- `SnapshotMeta` and `Snapshot` take the timestamp type as a new last type parameter, which
  defaults to `NoTimestamp`: `SnapshotMeta<CLID, Mem, T>` and `Snapshot<CLID, Mem, SD, T>`. Code
  that names them without it keeps compiling for a config without timestamps. A config with
  timestamps names its timestamp type there, or uses the aliases `SnapshotMetaOf<C>` and
  `SnapshotOf<C, SD>`, which are unchanged.
- `RaftTypeConfig::Entry` and the `Entry` option of `declare_raft_types!` are removed. Every log
  entry is now an [`Entry`](crate::impls::Entry) of the configured `Payload`, which
  `EntryOf<C>` names; `DefaultEntryOf<C>`, the same type, is deprecated. Remove `Entry = ...`
  from `declare_raft_types!` and from bounds such as `C: RaftTypeConfig<Entry = ...>`, remove
  `type Entry` from a `RaftTypeConfig` written by hand, and replace `C::Entry` with `EntryOf<C>`,
  in bounds too. `EntryOf` is in `openraft::type_config::alias`, which the `type-alias` feature
  also exports as `openraft::alias`.
- An application with its own `RaftEntry` type converts its entries to and from `EntryOf<C>` in
  its log store and network, which keeps the format of the entries it stores and sends. The
  `raft-kv-memstore-grpc` example converts its protobuf `Entry` this way.
  `RaftStateMachine::apply()` receives `EntryOf<C>` as well, and reads what it applies from
  `entry.payload`. A type that derives serde's traits and holds only `log_id: LogIdOf<C>` followed
  by `payload: C::Payload` needs no conversion: with the `serde` feature, `Entry` serializes the
  same way, so the `raft-kv-rkyv` example replaced its type with `Entry`. A timestamp that the type
  stored moves into `Entry::timestamp`, and other data into the payload.
- `Entry` has a new field, `timestamp`, and takes the timestamp type as a new last type parameter,
  which defaults to `NoTimestamp`: `Entry<CLID, P, T>`. `EntryOf<C>` passes `TimestampOf<C>`. A
  struct literal of `Entry` adds `timestamp: Default::default()`, and a pattern adds `..`. With
  `NoTimestamp`, the serialized form of `Entry` is unchanged. `Entry` no longer implements
  `AsRef<Entry>`: replace `entry.as_ref()` with `&entry`.
- The methods of `RaftEntry`, such as `log_id()`, `index()`, `new_normal()` and
  `get_membership()`, are inherent methods of `Entry`, and the trait has no items left. A method
  call on an entry needs no change, and `use openraft::entry::RaftEntry;` still compiles, with an
  unused-import warning, so remove it. Replace a call through the trait, such as
  `RaftEntry::new_normal(...)`, with `EntryOf::<C>::new_normal(...)`, and a type parameter
  `E: RaftEntry` whose methods are called with `EntryOf<C>`. An `impl RaftEntry` for an
  application's own type must drop its items.

## Upgrade from v0.10.1 to v0.10.2

- `RaftLogId::new` and `RaftLogId::to_type` are removed: `RaftLogId` only
  reads a log ID. Build a [`LogId`](crate::LogId) with
  `LogId::new(leader_id, index)` and a tuple log ID as `(term, index)`, and
  remove `fn new` from custom `RaftLogId` implementations.

## Upgrade from [v0.9](https://github.com/databendlabs/openraft/tree/release-0.9) to [v0.10](https://github.com/databendlabs/openraft/tree/release-0.10):

[Change log v0.10.0](https://github.com/databendlabs/openraft/blob/release-0.10/change-log.md)

[Guide for upgrading v0.9 to v0.10](`crate::docs::upgrade_guide::upgrade_09_10`)

## Upgrade from [v0.8](https://github.com/databendlabs/openraft/tree/v0.8.9) to [v0.9](https://github.com/databendlabs/openraft/tree/release-0.9):

[Change log v0.9.0](https://github.com/databendlabs/openraft/blob/release-0.9/change-log.md)

[Guide for upgrading v0.8 to v0.9](`crate::docs::upgrade_guide::upgrade_08_09`)

## Upgrade from [v0.8.3](https://github.com/databendlabs/openraft/tree/v0.8.3) to [v0.8.4](https://github.com/databendlabs/openraft/tree/v0.8.4):

[Change log v0.8.4](https://github.com/databendlabs/openraft/blob/release-0.8/change-log.md)

[Guide for upgrading v0.8.3 to v0.8.4](https://docs.rs/openraft/0.8.9/openraft/docs/upgrade_guide/upgrade_083_084)

## Upgrade from [v0.7](https://github.com/databendlabs/openraft/tree/v0.7.4) to [v0.8](https://github.com/databendlabs/openraft/tree/release-0.8):

[Change log v0.8](https://github.com/databendlabs/openraft/blob/release-0.8/change-log.md)

[Guide for upgrading v0.7 to v0.8](https://docs.rs/openraft/0.8.9/openraft/docs/upgrade_guide/upgrade_07_08)

## Upgrade from [v0.6.8](https://github.com/databendlabs/openraft/tree/v0.6.8) to [v0.7.0](https://github.com/databendlabs/openraft/tree/v0.7.0):

[Change log v0.7.0](https://github.com/databendlabs/openraft/blob/release-0.7/change-log.md#v070)

[Guide for upgrading v0.6 to v0.7](https://docs.rs/openraft/0.8.9/openraft/docs/upgrade_guide/upgrade_06_07)


## Upgrade from [v0.6.5](https://github.com/databendlabs/openraft/tree/v0.6.5) to [v0.6.6](https://github.com/databendlabs/openraft/tree/v0.6.6):

[Change log v0.6.6](https://github.com/databendlabs/openraft/blob/release-0.6/change-log.md#v066)

just modify application code to pass compilation.

- API changes: struct fields changed in `StorageIOError` and `Violation`.
- Data changes: none.

