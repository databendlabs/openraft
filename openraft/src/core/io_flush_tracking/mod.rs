//! Progress channels for vote and log I/O, local commitment, state-machine application, and
//! snapshots.
//!
//! [`IoProgressSender`] holds the sending ends of five watch channels, and [`IoProgressWatcher`]
//! hands out their receivers as the handles that [`Raft`] exports. Each channel reports a different
//! stage:
//!
//! - [`LogProgress`]: the vote and log I/O that storage reported as flushed, as a [`FlushPoint`].
//!   The value comes from an [`IOId`], a cumulative boundary of a vote and the last log id it
//!   covers, not an identifier of one I/O operation.
//! - [`VoteProgress`]: the vote of that boundary, published only when the vote changes.
//! - [`CommitProgress`]: the local committed log id, which is safe to apply. It can be ahead of the
//!   log that this node has flushed.
//! - [`AppliedProgress`]: the last log id that the state machine applied. Entries can be applied
//!   before the local log flush completes, and a transient state machine need not persist the
//!   result.
//! - [`SnapshotProgress`]: the last log id of the latest persisted snapshot, built locally or
//!   installed from the leader.
//!
//! So commit or applied progress alone does not show that the local log is durable.
//!
//! Each channel holds `None` until the node starts running. RaftCore then publishes the state it
//! recovered from storage, and later publishes a channel's value on each pass of its main loop
//! when the value changed. A `Some` value alone does not show that a write happened: with empty
//! storage, the log and vote channels hold the default vote. Each channel keeps only its latest
//! value, so a receiver can miss intermediate values.
//!
//! [`LogProgress`] and [`VoteProgress`] describe the startup values, and
//! [`Raft::watch_log_progress()`] describes the vote check needed when waiting for a log entry.
//!
//! [`Raft`]: crate::Raft
//! [`IOId`]: crate::raft_state::IOId
//! [`Raft::watch_log_progress()`]: crate::Raft::watch_log_progress

mod flush_point;
mod sender;
mod watch_progress;
mod watcher;

pub use flush_point::FlushPoint;
pub(crate) use sender::IoProgressSender;
pub use watch_progress::AppliedProgress;
pub use watch_progress::CommitProgress;
pub use watch_progress::LogProgress;
pub use watch_progress::SnapshotProgress;
pub use watch_progress::VoteProgress;
pub(crate) use watcher::IoProgressWatcher;
