use crate::RaftTypeConfig;
use crate::raft_state::IOId;
use crate::type_config::alias::LogIdOf;
use crate::type_config::alias::WatchSenderOf;

/// The watch channels [`RaftCore`] uses to broadcast I/O and commit progress to replication.
///
/// Replication tasks use `accepted` to stop streams for an earlier vote, `submitted` to find
/// readable entries, and `committed` to report the commit boundary. Each watch retains its
/// latest value.
///
/// [`IOCompletionSender`] publishes local completions and storage failures to RaftCore.
///
/// [`RaftCore`]: crate::core::RaftCore
/// [`IOCompletionSender`]: crate::storage::IOCompletionSender
pub(crate) struct IoBroadcast<C>
where C: RaftTypeConfig
{
    /// Announces an IO that is about to be submitted to storage.
    ///
    /// Sent when [`RaftCore`] executes the IO rather than when `Engine` accepts it, because
    /// `Engine` is a pure algorithm with no IO of its own. Observers use it to prepare for work
    /// that has not happened yet.
    ///
    /// [`RaftCore`]: crate::core::RaftCore
    pub(crate) accepted: WatchSenderOf<C, IOId<C>>,

    /// Announces an IO that has reached storage, so replication may read those entries.
    pub(crate) submitted: WatchSenderOf<C, IOId<C>>,

    /// Announces the committed log id to the replication tasks.
    pub(crate) committed: WatchSenderOf<C, Option<LogIdOf<C>>>,
}
