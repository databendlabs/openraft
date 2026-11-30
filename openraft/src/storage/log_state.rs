use crate::RaftTypeConfig;
use crate::type_config::alias::LogIdOf;

/// The range of log entries that a [`RaftLogStorage`] stores, as returned by
/// [`RaftLogStorage::get_log_state`].
///
/// The stored entries are `(last_purged_log_id, last_log_id]`, so
/// `last_purged_log_id <= last_log_id` always holds. A log store that reports an inverted range is
/// corrupted, and [`StorageHelper::get_initial_state`] refuses to start from it.
///
/// Both fields describe the log store alone: `get_log_state` does not consult
/// [`RaftStateMachine::applied_state`]. So when a node starts, the applied log id may lie outside
/// this range:
///
/// - It may be ahead of `last_log_id`. The state machine may persist an applied entry before the
///   local log store flushes it, because applying an entry requires only that a quorum stored it,
///   and the quorum need not include this node. Installing a snapshot that ends past the local tail
///   also advances the applied log id before the log store purges up to it, and a crash between the
///   two steps leaves the same gap. In both cases, `get_initial_state` purges the log up to the
///   applied log id.
/// - It may be behind `last_purged_log_id`. A transient state machine starts empty, and
///   `get_initial_state` restores it from the persisted snapshot before it requires the applied log
///   id to cover the purged entries.
///
/// See [log pointers](crate::docs::data::log_pointers) for how these log ids relate while a node
/// runs.
///
/// [`RaftLogStorage`]: crate::storage::RaftLogStorage
/// [`RaftLogStorage::get_log_state`]: crate::storage::RaftLogStorage::get_log_state
/// [`RaftStateMachine::applied_state`]: crate::storage::RaftStateMachine::applied_state
/// [`StorageHelper::get_initial_state`]: crate::storage::StorageHelper::get_initial_state
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct LogState<C: RaftTypeConfig> {
    /// The log id of the last purged entry, inclusive, or `None` if no entry has been purged.
    ///
    /// The log store holds no entry at or before this log id. Openraft purges only entries that
    /// the state machine has applied or received in a snapshot. Installing a snapshot, or the
    /// recovery in [`StorageHelper::get_initial_state`], can purge up to a log id past the local
    /// tail, which moves this boundary past every entry the log store has ever held.
    ///
    /// [`StorageHelper::get_initial_state`]: crate::storage::StorageHelper::get_initial_state
    pub last_purged_log_id: Option<LogIdOf<C>>,

    /// The log id of the last stored entry, or `last_purged_log_id` if no entry follows the purge
    /// boundary.
    ///
    /// So both fields are `None` for a new log store that has neither entries nor a purge
    /// boundary, and both are the same `Some` log id when every stored entry has been purged.
    pub last_log_id: Option<LogIdOf<C>>,
}
