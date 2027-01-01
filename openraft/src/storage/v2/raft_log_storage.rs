use std::io;

use openraft_macros::add_async_trait;
use openraft_macros::since;

use crate::OptionalSend;
use crate::OptionalSync;
use crate::RaftLogReader;
use crate::RaftTypeConfig;
use crate::storage::IOFlushed;
use crate::storage::LogState;
use crate::type_config::alias::EntryOf;
use crate::type_config::alias::LogIdOf;
use crate::type_config::alias::VoteOf;

/// API for log store.
///
/// `vote` API is also included because in raft, vote is part of the log: `vote` is about **when**,
/// while `log` is about **what**. A distributed consensus is about **at what a time, happened what
/// a event**.
///
/// ## Related Types
///
/// - [`RaftStateMachine`](crate::storage::RaftStateMachine) - For state machine operations
/// - [`RaftNetworkFactory`](crate::network::RaftNetworkFactory) - For network communication
/// - [`Config`](crate::config::Config) - For configuration options
///
/// ### To ensure correctness:
///
/// - Logs must be consecutive, i.e., there must **NOT** leave a **hole** in logs.
/// - All write-IO must be serialized, i.e., the internal implementation must **NOT** apply a latter
///   write request before a former write request is completed. This rule applies to both `vote` and
///   `log` IO. E.g., Saving a vote and appending a log entry must be serialized too.
#[add_async_trait]
pub trait RaftLogStorage<C>: OptionalSend + OptionalSync + 'static
where C: RaftTypeConfig
{
    /// Log reader type.
    ///
    /// Log reader is used by multiple replication tasks, which read logs and send them to remote
    /// nodes.
    type LogReader: RaftLogReader<C>;

    /// Returns the last deleted log id and the last log id.
    ///
    /// The impl should **not** consider the applied log id in state machine.
    /// The returned `last_log_id` could be the log id of the last present log entry, or the
    /// `last_purged_log_id` if there is no entry at all.
    // NOTE: This can be made into sync, provided all state machines will use atomic read or the
    // like.
    async fn get_log_state(&mut self) -> Result<LogState<C>, io::Error>;

    /// Get the log reader.
    ///
    /// The method is intentionally async to give the implementation a chance to use asynchronous
    /// primitives to serialize access to the common internal object, if needed.
    ///
    /// The reader must omit every entry purged by a [`purge`](Self::purge) call that returned
    /// before this call, even one the store has not deleted yet. A purge that returns after this
    /// call may or may not show in the reader, as `purge` describes. Appends do not depend on when
    /// the reader was created: the reader must return each entry as soon as the
    /// [`append`](Self::append) call that stores it returns, including entries appended after this
    /// call.
    async fn get_log_reader(&mut self) -> Self::LogReader;

    /// Save vote to storage.
    ///
    /// ### To ensure correctness:
    ///
    /// The vote must be persisted on disk before returning.
    ///
    /// On startup, [`StorageHelper::get_initial_state`] saves the vote read by
    /// [`read_vote`](crate::storage::RaftLogReader::read_vote) again, because after a process crash
    /// that vote may have been written but not yet persisted. This call must persist the vote even
    /// if it equals the one already stored.
    ///
    /// The same call is what makes the log read back on startup durable. Entries written before a
    /// process crash may also be only in the page cache, and a follower acknowledges entries it
    /// already holds without writing them again. As vote and log writes must not be reordered, once
    /// this call returns, every log entry the store can read back must be on disk as well,
    /// including entries written by the previous process.
    ///
    /// [`StorageHelper::get_initial_state`]: `crate::storage::StorageHelper::get_initial_state`
    async fn save_vote(&mut self, vote: &VoteOf<C>) -> Result<(), io::Error>;

    /// Saves the last committed log id to storage.
    ///
    /// Openraft calls this method with the log id it is about to apply through, and submits the
    /// entries up to it to the state machine only after this method returns. On startup,
    /// [`StorageHelper::get_initial_state`] installs the last persistent snapshot when it is ahead
    /// of the state machine, then re-applies logs from the state machine's applied log id through
    /// the log id that [`Self::read_committed`] returns.
    ///
    /// # Optional feature
    ///
    /// The default implementation saves nothing. A persistent state machine that durably stores
    /// each entry's effects and applied log id before sending that entry's response, as
    /// [`RaftStateMachine::apply`] requires, does not need this method. A state machine that
    /// sends responses first and flushes only before `apply()` returns does not qualify: a crash
    /// between the two loses entries that were already acknowledged. Any other state machine
    /// should implement this method; without it, the state machine may revert to an older state
    /// on restart, as described below.
    ///
    /// # Durability
    ///
    /// How far startup re-applies depends on what this method made durable before a crash:
    ///
    /// - Durable marker: before returning, the store makes `committed` durable, together with the
    ///   log entries that startup re-applies to reach it. Startup then recovers every entry that
    ///   the state machine applied before the crash. An application that relies on this marker, and
    ///   on no other durability gate, to recover every acknowledged entry needs this mode. Openraft
    ///   may call this method before the [`append`](Self::append) callback reports those entries
    ///   flushed, but always after passing them to `append`. A store that persists its writes in
    ///   submission order, such as a single write-ahead log, therefore meets this by flushing
    ///   through the marker.
    /// - Best-effort marker: the store buffers `committed` and returns before it is durable,
    ///   leaving a later write to persist it. A crash before that write recovers an older marker,
    ///   and startup re-applies only through it.
    ///
    /// For example, a transient state machine has a persistent snapshot and a durable marker
    /// through index 10, and logs through 11 on disk. `save_committed(11)` returns, entry 11 is
    /// applied, and the process crashes. With a durable marker, startup reads 11 and re-applies
    /// through 11. With a best-effort marker that had not reached disk, startup reads 10 and
    /// re-applies through 10; entry 11 is applied again only after this node learns the cluster
    /// commit.
    ///
    /// In either mode, the marker must not become durable before the log entries it covers.
    /// Otherwise a crash can leave the marker ahead of the durable log, and startup fails when it
    /// cannot read an entry that it needs to re-apply.
    ///
    /// # Reads after a restart
    ///
    /// When `committed` is not saved, on restart the state machine is recovered only to the last
    /// snapshot; with a best-effort marker, only to the marker that reached disk. It catches back
    /// up as this node learns the cluster commit and re-applies logs up to it. Until then, a read
    /// of the local state machine that skips a per-read barrier may observe a state older than
    /// one already observed before the restart.
    ///
    /// An ordinary linearizable read does not regress this way. The leader authorizes each read
    /// afresh, through [`Raft::ensure_linearizable`] or, for a follower read, a [`Linearizer`] it
    /// issues, and the read waits until the local state machine applies through its
    /// `read_log_id`. That log id covers every entry committed before the read was authorized, so
    /// it covers every entry that a read before the restart could have observed. Relaxed reads
    /// have their own conditions; see [`docs::protocol::read`].
    ///
    /// To avoid serving a reverted read without a per-read barrier, either:
    ///
    /// - save a durable marker here (recommended): startup then recovers every entry that was
    ///   applied before the restart; or
    /// - wait for recovery once before serving such reads: [`Raft::wait_for_recovery`] waits until
    ///   this node sees a cluster commit that covers its durable log tail, then until the state
    ///   machine applies through that commit. It recovers no entry beyond the durable log. A
    ///   follower may apply a committed entry before flushing it locally, and a crash before the
    ///   flush removes that entry from both its log and its in-memory state. For example, a
    ///   follower that applied entry 11 with its log flushed only through 10 restarts with a log
    ///   through 10. A delayed commit report at 10 satisfies the wait, so the method can return
    ///   without entry 11 applied; the node catches up when the leader sends entry 11 again. A
    ///   linearizable read issued after the restart waits through the leader's committed log id, at
    ///   least 11. See the limitation in [`Raft::wait_for_recovery`].
    ///
    /// ```ignore
    /// let raft = Raft::new(id, config, network, log_store, sm).await?;
    /// raft.wait_for_recovery(Some(Duration::from_secs(5))).await?;
    /// ```
    ///
    /// See: [`docs::data::log_pointers`], [`docs::protocol::read`] and [`docs::protocol::commit`].
    ///
    /// [`docs::data::log_pointers`]: `crate::docs::data::log_pointers#optionally-persisted-committed`
    /// [`docs::protocol::read`]: `crate::docs::protocol::read`
    /// [`docs::protocol::commit`]: `crate::docs::protocol::commit`
    /// [`Raft::wait_for_recovery`]: `crate::Raft::wait_for_recovery`
    /// [`Raft::ensure_linearizable`]: `crate::Raft::ensure_linearizable`
    /// [`Linearizer`]: `crate::raft::linearizable_read::Linearizer`
    /// [`StorageHelper::get_initial_state`]: `crate::storage::StorageHelper::get_initial_state`
    /// [`RaftStateMachine::apply`]: `crate::storage::RaftStateMachine::apply`
    async fn save_committed(&mut self, _committed: Option<LogIdOf<C>>) -> Result<(), io::Error> {
        // By default `committed` log id is not saved
        Ok(())
    }

    /// Returns the last committed log id saved by [`Self::save_committed`].
    ///
    /// Snapshot installation does not update this marker. It bounds startup replay only beyond
    /// the position [`StorageHelper::get_initial_state`] recovers from the state machine or
    /// snapshot. After a restart, the store returns the last marker it made durable. For a
    /// best-effort store this can be older than the last one saved before a crash; startup then
    /// re-applies fewer entries, and the node catches up as it learns the cluster commit. See
    /// [`Self::save_committed`].
    ///
    /// The default implementation returns `None`, so startup re-applies no log beyond the state
    /// machine's recovered position.
    ///
    /// [`StorageHelper::get_initial_state`]: `crate::storage::StorageHelper::get_initial_state`
    async fn read_committed(&mut self) -> Result<Option<LogIdOf<C>>, io::Error> {
        // By default `committed` log id is not saved and this method just returns None.
        Ok(None)
    }

    /// Append log entries and call the `callback` once logs are persisted on disk.
    ///
    /// It should return immediately after saving the input log entries in memory and calls the
    /// `callback` when the entries are persisted on disk, i.e., avoid blocking.
    ///
    /// This method is still async because preparing the IO is usually async.
    ///
    /// ### To ensure correctness:
    ///
    /// - When this method returns, the entries must be readable, i.e., a `LogReader` can read these
    ///   entries.
    ///
    /// - When the `callback` is called, the entries must be persisted on disk.
    ///
    ///   NOTE that: the `callback` can be called either before or after this method returns.
    ///
    /// - There must not be a **hole** in logs. Because Raft only examines the last log id to ensure
    ///   correctness.
    async fn append<I>(&mut self, entries: I, callback: IOFlushed<C>) -> Result<(), io::Error>
    where
        I: IntoIterator<Item = EntryOf<C>> + OptionalSend,
        I::IntoIter: OptionalSend;

    /// Truncate logs after `last_log_id`, exclusive
    ///
    /// ### To ensure correctness:
    ///
    /// - It must not leave a **hole** in logs: It is OK if the truncation is not done in
    ///   transaction, but it must not leave a **hole** in logs. In other words, a non-transactional
    ///   truncation removes log entries from the end backward to this `last_log_id`.
    ///
    /// - It need not be on disk when this method returns, but it must reach disk no later than any
    ///   log write submitted after it: once the callback of a later [`append`](Self::append) is
    ///   called, this truncation must be on disk as well.
    ///
    ///   A store that persists an append but loses the truncation before it can, after a crash,
    ///   hold the new entries in front of the stale suffix that should have been removed. For
    ///   example, a follower holding `T1-1, T1-2, T1-3` truncates after index 0 and appends a
    ///   committed `T2-1`. If only the append survives, the log becomes `T2-1, T1-2, T1-3`, and
    ///   its last log id looks like `T1-3`. After the restart this node may vote for a candidate
    ///   that lacks the committed `T2-1`, and a committed entry can be lost. A store that writes
    ///   every operation to one log in order, and makes a write durable only together with all
    ///   writes before it, meets this requirement.
    #[since(version = "0.10.0")]
    async fn truncate_after(&mut self, last_log_id: Option<LogIdOf<C>>) -> Result<(), io::Error>;

    /// Purge logs up to `log_id`, inclusive
    ///
    /// `log_id` becomes the store's purge boundary: the store deletes every entry at or before
    /// `log_id.index()`, and [`get_log_state`](Self::get_log_state) returns `log_id` as
    /// `last_purged_log_id`. Record `log_id` itself, not the log id of the last entry deleted,
    /// because `log_id` may lie beyond the last stored entry, or the store may hold no entry at
    /// all. Openraft passes such a log id in two cases:
    ///
    /// - A follower that installs a snapshot ending past its last log entry purges up to the
    ///   snapshot's last log id.
    /// - On startup, [`StorageHelper::get_initial_state`] purges up to the state machine's applied
    ///   log id when it is ahead of the last log entry.
    ///
    /// When no entry follows the boundary, `get_log_state` also returns `log_id` as
    /// `last_log_id`. For example, a store holds entries through term 1, index 10, and Openraft
    /// purges up to term 1, index 20. The store then holds no entry, and `get_log_state` returns
    /// the log id of term 1, index 20 as both `last_purged_log_id` and `last_log_id`. The next
    /// [`append`](Self::append) starts at index 21.
    ///
    /// The store may delete the entries in the background, after this method returns. An entry
    /// left at or before the boundary, because the deletion has not finished or a restart
    /// interrupted it, counts as purged: `get_log_state` must not return it as `last_log_id`.
    ///
    /// When a reader was created decides whether it sees the purge:
    ///
    /// - A reader from a [`get_log_reader`](Self::get_log_reader) call made after this method
    ///   returns must omit every entry at or before the boundary from its first read, even while
    ///   the background deletion still runs. For example, after a purge up to index 5 of a log that
    ///   ends at index 10, such a reader returns entries 6 through 10 for the range `0..=10`.
    /// - A reader created before this method returns may still return the purged entries, or may
    ///   omit them, even in a read that starts after this method returns.
    ///
    /// This allowance covers purged entries only. Every reader, including one created before an
    /// [`append`](Self::append) call, must return the entries that call stores as soon as `append`
    /// returns.
    ///
    /// ### To ensure correctness:
    ///
    /// - It must not leave a **hole** in logs.
    ///
    /// [`StorageHelper::get_initial_state`]: `crate::storage::StorageHelper::get_initial_state`
    async fn purge(&mut self, log_id: LogIdOf<C>) -> Result<(), io::Error>;
}
