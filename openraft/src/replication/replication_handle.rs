use std::sync::Arc;
use std::sync::Mutex;

use rt::WatchSender;

use crate::RaftTypeConfig;
use crate::errors::ReplicationClosed;
use crate::progress::stream_id::StreamId;
use crate::replication::replicate::Replicate;
use crate::replication::snapshot_transmitter_handle::SnapshotTransmitterHandle;
use crate::type_config::alias::JoinHandleOf;
use crate::type_config::alias::WatchSenderOf;

/// The handle to a spawned replication stream.
pub(crate) struct ReplicationHandle<C>
where C: RaftTypeConfig
{
    /// Identifies the target's current progress entry and the replication stream that serves it.
    /// See [`StreamId`] for the ID's lifetime.
    pub(crate) stream_id: StreamId,

    /// The node metadata that the stream's network client was created from.
    ///
    /// A client may capture it, such as a connection address, so a stream is reused only for
    /// the same metadata.
    pub(crate) node: C::Node,

    /// The log plan for the replication task to run.
    ///
    /// It holds the plan that [`Command::Replicate`] or [`Command::ClearReplicate`] sent last, or
    /// `None` before either has run.
    ///
    /// [`Command::Replicate`]: crate::engine::Command::Replicate
    /// [`Command::ClearReplicate`]: crate::engine::Command::ClearReplicate
    pub(crate) replicate_tx: WatchSenderOf<C, Option<Replicate<C>>>,

    /// Sender for the cancellation signal; dropping this stops replication.
    pub(crate) cancel_tx: WatchSenderOf<C, ()>,

    /// Sender for the backoff reset signal; sending on it ends the active backoff of replication.
    ///
    /// Shared with [`BackoffState`](crate::replication::backoff_state::BackoffState) so both
    /// external resets and successful replication responses wake any waiting backoff sleep.
    pub(crate) backoff_reset_tx: Arc<Mutex<WatchSenderOf<C, ()>>>,

    /// The spawn handle of the `ReplicationCore` task.
    pub(crate) join_handle: Option<JoinHandleOf<C, Result<(), ReplicationClosed>>>,

    /// Handle to the snapshot transmitter task, if one is running.
    pub(crate) snapshot_transmit_handle: Option<SnapshotTransmitterHandle<C>>,
}

impl<C> ReplicationHandle<C>
where C: RaftTypeConfig
{
    pub(crate) fn new(
        stream_id: StreamId,
        node: C::Node,
        replicate_tx: WatchSenderOf<C, Option<Replicate<C>>>,
        cancel_tx: WatchSenderOf<C, ()>,
        backoff_reset_tx: Arc<Mutex<WatchSenderOf<C, ()>>>,
    ) -> Self {
        Self {
            stream_id,
            node,
            join_handle: None,
            replicate_tx,
            snapshot_transmit_handle: None,
            cancel_tx,
            backoff_reset_tx,
        }
    }

    /// Signal the replication task to end its active backoff.
    pub(crate) fn reset_backoff(&self) {
        let send_res = self.backoff_reset_tx.lock().unwrap().send(());
        if send_res.is_err() {
            tracing::warn!(
                "Failed to reset backoff for replication stream {}: channel closed",
                self.stream_id
            );
        }
    }
}
