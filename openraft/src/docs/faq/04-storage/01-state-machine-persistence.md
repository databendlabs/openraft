### Does the state machine need to be persisted to disk?

**Question**: Should I persist the state machine to disk, or just rely on snapshots and log replay?

**Answer**: Either works, but they recover different states on restart.

- **Persistent state machine**: before sending an entry's response, durably store the entry's effects and the applied log id, as [`RaftStateMachine::apply()`][] requires. A restart then recovers every acknowledged entry, without [`RaftLogStorage::save_committed()`][].
- **Transient state machine**: keep the state in memory and persist only snapshots. This avoids persisting both the full state machine and its snapshot representation. It requires:
  - [`RaftSnapshotBuilder::build_snapshot()`][] to make each snapshot durable, and select it as the one [`RaftStateMachine::get_current_snapshot()`][] returns, before it returns, because Openraft may then purge the logs that the snapshot covers;
  - the log store to keep every log after the last snapshot durable, as [`RaftLogStorage::append()`][] requires.

A snapshot holds a durable prefix of the applied logs, up to its `last_log_id`. It is not the latest committed state: entries applied after it exist only in memory and in the log. On startup, [`StorageHelper::get_initial_state()`][] installs the snapshot into a transient state machine, then re-applies logs from the snapshot's `last_log_id` up to the committed log id that [`RaftLogStorage::read_committed()`][] returns. When the log store keeps the default `save_committed()` and `read_committed()`, `read_committed()` returns `None`, so startup re-applies no log, and the state machine restarts at the snapshot, behind every entry it acknowledged after the snapshot. It catches up only after this node learns the cluster commit from the leader.

For example, a transient state machine has a durable snapshot through index 10, applies and acknowledges entry 11, keeps entry 11 in its durable log, and restarts:

- Without `save_committed()`, the state machine recovers to 10. Entry 11 is applied again only after this node learns that it is committed.
- With a durable committed marker at 11, saved by `save_committed()`, startup re-applies entry 11 before [`Raft::new()`][] returns, so the state machine recovers to 11. [`RaftLogStorage::save_committed()`][] describes when a marker is durable, and what a best-effort marker recovers.

A linearizable read through [`Raft::ensure_linearizable()`][] waits until the state machine applies the entries it needs, so it does not see the lag. A local read without such a barrier can return a state older than one returned before the restart. To serve such reads, save a durable committed marker, or await [`Raft::wait_for_recovery()`][] once before serving them; that method describes the case it does not cover.

[`RaftStateMachine::apply()`]: `crate::storage::RaftStateMachine::apply`
[`RaftStateMachine::get_current_snapshot()`]: `crate::storage::RaftStateMachine::get_current_snapshot`
[`RaftSnapshotBuilder::build_snapshot()`]: `crate::storage::RaftSnapshotBuilder::build_snapshot`
[`RaftLogStorage::append()`]: `crate::storage::RaftLogStorage::append`
[`RaftLogStorage::save_committed()`]: `crate::storage::RaftLogStorage::save_committed`
[`RaftLogStorage::read_committed()`]: `crate::storage::RaftLogStorage::read_committed`
[`StorageHelper::get_initial_state()`]: `crate::storage::StorageHelper::get_initial_state`
[`Raft::new()`]: `crate::Raft::new`
[`Raft::ensure_linearizable()`]: `crate::Raft::ensure_linearizable`
[`Raft::wait_for_recovery()`]: `crate::Raft::wait_for_recovery`
