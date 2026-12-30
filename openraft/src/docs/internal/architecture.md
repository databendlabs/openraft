# Openraft Architecture

Each node runs a [`RaftCore`] task. The application and inbound RPC handlers reach it through
[`Raft`]. The [`Engine`] lives inside `RaftCore`: it updates in-memory Raft state and emits
`Command`s without performing I/O. `RaftCore` executes those commands and feeds the results
back into the engine.

```text
Application / inbound RPC handlers
    | Raft: API and full-snapshot request channels
    v
RaftCore task (Engine decisions and command execution)
    |-- log writes by method call ---> RaftLogStorage
    |-- sm::Command channel ---------> state-machine worker
    |-- plan and progress watches ---> ReplicationCore (per target) --> peer
    |-- heartbeat watch -------------> HeartbeatWorker (per target) --> peer
    `-- spawn on demand -------------> SnapshotTransmitter ---------> peer
```

The application implements [`RaftLogStorage`], [`RaftStateMachine`], and the [network traits].
`RaftCore` owns log writes. The [state-machine worker] and the [log replication tasks] use
separate [`RaftLogReader`]s. Heartbeats have their own workers so they can run while log or
snapshot transfers are in flight. Workers report progress to `RaftCore` through a shared
`Notification` channel. Local I/O completions use a separate watch.

## Client write

1. [`client_write`] sends `RaftMsg::ClientWrite` to `RaftCore`. The leader's `Engine` assigns
   a log ID, queues `Command::AppendEntries`, and plans replication. `RaftCore` keeps the
   client responder by log index.
2. `RaftCore` calls [`RaftLogStorage::append`]. The store reports durability through the
   [`IOFlushed`] callback, which updates the local I/O completion watch. Replication tasks
   read the entry once it is available and send it through [`NetStreamAppend::stream_append`].
   A follower acknowledges the matching prefix after its vote and that prefix are durable.
3. `RaftCore` feeds local flushes and peer matches (`Notification::ReplicationProgress`)
   into the engine's replication progress. When a quorum matches the new entry, the engine
   advances the commit position and the core broadcasts commit progress to replication tasks.
   See [Log replication] and [Commit].
4. To execute `Command::SaveCommittedAndApply`, `RaftCore` calls [`save_committed`] and sends
   `sm::Command::Apply` with the committed range and its responders. The worker streams the
   entries from the log to [`RaftStateMachine::apply`]. The state machine sends each entry's
   result through its responder. The worker reports the completed batch to `RaftCore` through
   `Notification::StateMachine`.

## Snapshot install

1. When a target needs a snapshot, the `Engine` issues `Command::ReplicateSnapshot`.
   The leader's `RaftCore` spawns a `SnapshotTransmitter`. The transmitter requests the
   current snapshot with `sm::Command::GetSnapshot`, receives it from the state-machine
   worker over a oneshot, and sends it through [`NetSnapshot::full_snapshot`].
2. The receiving transport completes the transfer before calling [`Raft::install_full_snapshot`].
   That API sends the snapshot on a dedicated channel, separate from `RaftMsg`. The receiver's
   engine checks the vote and whether it needs the snapshot. For a new install it schedules
   any required log truncation, installation, and purge.
3. `RaftCore` waits for the installing leader's vote to flush before forwarding
   `sm::Command::InstallFullSnapshot`. The worker calls [`RaftStateMachine::install_snapshot`]
   to make the replacement recoverable and publish it. It reports the new log endpoint on
   the local I/O completion watch and sends `Notification::StateMachine` so the core can
   advance the applied and installed snapshot positions.
4. `RaftCore` replies to `install_full_snapshot` over a oneshot after installation finishes.
   Purging the covered logs also waits for installation and for any replication tasks still
   reading them. When the reply confirms the snapshot, the transmitter reports the target's
   matching position to the leader as replication progress. See [Snapshot replication] for
   the ordering and transfer contracts.

## Recovery state

- The log store persists votes and log entries. A vote must be durable when `save_vote`
  returns; an append must be durable when its callback fires, which may be after `append`
  returns. The committed log ID is optional persistent metadata. See [I/O ordering] and
  [Log I/O progress].
- A persistent state machine makes the effects and apply progress of an acknowledged write
  durable. A transient state machine keeps a durable snapshot and retains the logs needed to
  recover later entries. Use a durable [`save_committed`] marker for automatic replay at
  startup. See [State machine recovery].
- Queued commands, responders, and per-peer replication progress are in memory.
  [`StorageHelper::get_initial_state`] reconstructs the node's starting state from the log
  store and state machine.

## Checks by boundary

Run `make verify` before pushing. For a focused integration run, use
`cargo test -p tests --test <suite>` with a suite from the table. See the
[integration test guide] for test setup and fault injection.

| Boundary | Check |
|---|---|
| `Engine` decisions and `RaftCore` command execution | Unit tests in `make verify`; `client_api` for end-to-end writes. |
| Log storage and restart | [`Suite::test_all`] for the storage implementation; `log_store` and `life_cycle` for core integration. |
| Replication and network | `make verify-timing` before pushing: delayed-network integration tests and deterministic simulations. |
| State-machine worker and snapshot install | `state_machine` for apply ordering and `snapshot_streaming` for install and purge. |
| Documentation and links | `make docs-check`. |

[`RaftCore`]: https://github.com/databendlabs/openraft/blob/main/openraft/src/core/raft_core.rs
[`Engine`]: https://github.com/databendlabs/openraft/blob/main/openraft/src/engine/engine_impl.rs
[state-machine worker]: https://github.com/databendlabs/openraft/blob/main/openraft/src/core/sm/worker.rs
[log replication tasks]: https://github.com/databendlabs/openraft/blob/main/openraft/src/replication/mod.rs
[integration test guide]: https://github.com/databendlabs/openraft/blob/main/tests/tests/README.md
[`Raft`]: `crate::Raft`
[`client_write`]: `crate::Raft::client_write`
[`Raft::install_full_snapshot`]: `crate::Raft::install_full_snapshot`
[`RaftLogStorage`]: `crate::storage::RaftLogStorage`
[`RaftLogStorage::append`]: `crate::storage::RaftLogStorage::append`
[`IOFlushed`]: `crate::storage::IOFlushed`
[`save_committed`]: `crate::storage::RaftLogStorage::save_committed`
[`RaftLogReader`]: `crate::storage::RaftLogReader`
[`RaftStateMachine`]: `crate::storage::RaftStateMachine`
[`RaftStateMachine::apply`]: `crate::storage::RaftStateMachine::apply`
[`RaftStateMachine::install_snapshot`]: `crate::storage::RaftStateMachine::install_snapshot`
[`NetStreamAppend::stream_append`]: `crate::network::NetStreamAppend::stream_append`
[`NetSnapshot::full_snapshot`]: `crate::network::NetSnapshot::full_snapshot`
[`StorageHelper::get_initial_state`]: `crate::storage::StorageHelper::get_initial_state`
[`Suite::test_all`]: `crate::testing::log::Suite::test_all`
[network traits]: `crate::network`
[Log replication]: `crate::docs::protocol::replication::log_replication`
[Commit]: `crate::docs::protocol::commit`
[Snapshot replication]: `crate::docs::protocol::replication::snapshot_replication`
[I/O ordering]: `crate::docs::protocol::io_ordering`
[Log I/O progress]: `crate::docs::data::log_io_progress`
[State machine recovery]: `crate::docs::components::state_machine#recovery-boundaries`
