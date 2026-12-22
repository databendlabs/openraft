use std::fmt;
use std::sync::Arc;
use std::time::Duration;

use crate::Config;
use crate::RaftTypeConfig;
use crate::StorageError;
use crate::async_runtime::MpscSender;
use crate::async_runtime::Select3;
use crate::async_runtime::watch::WatchReceiver;
use crate::core::SharedReplicateBatch;
use crate::core::notification::Notification;
use crate::engine::quorum_loss_probe::QuorumLossProbe;
use crate::errors::ReplicationClosed;
use crate::progress::inflight_id::InflightId;
use crate::progress::stream_id::StreamId;
use crate::proposer::SendStamp;
use crate::raft::ConflictHint;
use crate::raft_state::IOId;
use crate::replication::response::Progress;
use crate::replication::response::ReplicationResult;
use crate::storage::IOCompletionSender;
use crate::type_config::TypeConfigExt;
use crate::type_config::alias::CommittedVoteOf;
use crate::type_config::alias::InstantOf;
use crate::type_config::alias::MpscSenderOf;
use crate::type_config::alias::WatchReceiverOf;
use crate::type_config::alias::WatchSenderOf;
use crate::vote::raft_vote::RaftVote;

/// Shared context for replication tasks.
///
/// Contains the common state needed by both log replication (`ReplicationCore`)
/// and snapshot transmission (`SnapshotTransmitter`) tasks, including node identifiers,
/// session information, configuration, and the notification channel back to `RaftCore`.
#[derive(Clone)]
pub(crate) struct ReplicationContext<C>
where C: RaftTypeConfig
{
    /// This node id
    #[allow(dead_code)]
    pub(crate) id: C::NodeId,

    /// The ID of the target Raft node which replication events are to be sent to.
    pub(crate) target: C::NodeId,

    /// The leader this replication works for
    pub(crate) leader_vote: CommittedVoteOf<C>,

    /// Identifies which session this replication belongs to.
    pub(crate) stream_id: StreamId,

    /// The Raft's runtime config.
    pub(crate) config: Arc<Config>,

    /// A channel for sending events to the RaftCore.
    #[allow(clippy::type_complexity)]
    pub(crate) tx_notify: MpscSenderOf<C, Notification<C>>,

    /// Publishes a local storage failure on the same watch as local writes.
    pub(crate) local_io_completion_tx: IOCompletionSender<C>,

    /// Watch channel receiver for cancellation signal.
    ///
    /// When the sender is dropped, this signals that replication should stop.
    pub(crate) cancel_rx: WatchReceiverOf<C, ()>,

    /// Watch channel sender for resetting replication backoff.
    ///
    /// Shared with [`ReplicationHandle`](crate::replication::replication_handle::ReplicationHandle)
    /// so external resets and successful responses signal the same channel. `ReplicationCore`
    /// subscribes to it via [`WatchSender::subscribe`](rt::WatchSender::subscribe).
    pub(crate) backoff_reset_tx: WatchSenderOf<C, ()>,

    /// Shared histogram for recording replication batch sizes.
    pub(crate) replicate_batch: SharedReplicateBatch,

    /// The quiet periods the Leader keeps after losing its quorum, published by `RaftCore`.
    pub(crate) quorum_loss_probe_rx: WatchReceiverOf<C, Option<QuorumLossProbe<InstantOf<C>>>>,
}

impl<C> ReplicationContext<C>
where C: RaftTypeConfig
{
    /// Whether the leader this replication works for has been superseded.
    ///
    /// A replication task is bound to the leader that spawned it. Once local IO is accepted under
    /// a different leader, anything this task still sends would carry a stale vote, so the caller
    /// must stop rather than finish what it started.
    pub(crate) fn leader_changed(&self, accepted_io: &IOId<C>) -> bool {
        let current_leader = accepted_io.leader_id();
        let belonging_leader = self.leader_vote.leader_id();

        if current_leader == belonging_leader {
            return false;
        }

        tracing::info!(
            "{}: Leader changed from {} to {}, quit replication",
            self,
            belonging_leader,
            current_leader
        );
        true
    }

    /// Wait until the Leader may send to the target.
    ///
    /// A Leader that has lost its quorum sends nothing in a quiet period, see
    /// [`QuorumLossProbe`]. This waits for the current one to end, or for a quorum acknowledgement
    /// that ends it early. It returns at once outside a quiet period.
    pub(crate) async fn wait_for_send_period(&mut self) -> Result<(), ReplicationClosed> {
        loop {
            let probe = *self.quorum_loss_probe_rx.borrow_and_update();
            let Some(quiet_for) = probe.and_then(|probe| probe.quiet_for(C::now())) else {
                return Ok(());
            };

            tracing::debug!("{}: quorum lost, keep quiet for {:?}", self, quiet_for);

            self.wait_for_probe_change(Some(quiet_for)).await?;
        }
    }

    /// Wait for a quiet period to interrupt an active snapshot, following quorum acknowledgements.
    pub(crate) async fn wait_for_quiet_period(&mut self) -> Result<(), ReplicationClosed> {
        loop {
            let probe = *self.quorum_loss_probe_rx.borrow_and_update();
            let remaining = match probe {
                Some(probe) => {
                    let now = C::now();
                    let (is_quiet, remaining) = probe.phase(now);
                    if is_quiet {
                        return Ok(());
                    }
                    Some(remaining)
                }
                None => None,
            };
            self.wait_for_probe_change(remaining).await?;
        }
    }

    async fn wait_for_probe_change(&mut self, timeout: Option<Duration>) -> Result<(), ReplicationClosed> {
        let sleep = async move {
            match timeout {
                Some(duration) => C::sleep(duration).await,
                None => std::future::pending::<()>().await,
            }
        };
        let cancel = self.cancel_rx.changed();
        let probe_changed = self.quorum_loss_probe_rx.changed();
        match C::select3(cancel, probe_changed, sleep).await {
            Select3::First(_) => Err(ReplicationClosed::new("canceled")),
            Select3::Second(Err(_)) => Err(ReplicationClosed::new("RaftCore is dropped")),
            Select3::Second(Ok(())) | Select3::Third(()) => Ok(()),
        }
    }

    /// Store a failed read of the local log or snapshot on the I/O completion watch.
    ///
    /// The replication task records the error synchronously. The watch retains it if the
    /// transport drops the request stream before [`RaftCore`] reads the watch.
    ///
    /// [`RaftCore`]: crate::core::RaftCore
    pub(crate) fn notify_storage_error(&self, error: StorageError<C>) {
        self.local_io_completion_tx.fail(error);
    }

    /// Confirm to [`RaftCore`] that this task no longer reads the log for the plan RaftCore
    /// dropped, answering the clear request `inflight_id`.
    ///
    /// [`RaftCore`]: crate::core::RaftCore
    pub(crate) async fn notify_cleared(&mut self, inflight_id: InflightId) {
        self.tx_notify
            .send(Notification::ReplicateCleared {
                stream_id: self.stream_id,
                target: self.target.clone(),
                inflight_id,
            })
            .await
            .ok();
    }

    /// Report to [`RaftCore`], which has closed this task's stream, that the task reads the log no
    /// more.
    ///
    /// [`RaftCore`]: crate::core::RaftCore
    pub(crate) async fn notify_stopped(&mut self) {
        let stopped = Notification::ReplicationStopped {
            stream_id: self.stream_id,
            target: self.target.clone(),
        };
        self.tx_notify.send(stopped).await.ok();
    }

    /// Report that the target answered a request sent at `sending_time`.
    ///
    /// Any successful exchange with the target also proves the leader is still reachable, so this
    /// doubles as a heartbeat acknowledgement. A replication request belongs to no heartbeat round,
    /// so its stamp has round `0`.
    pub(crate) async fn notify_heartbeat_progress(&mut self, sending_time: InstantOf<C>) {
        self.tx_notify
            .send(Notification::HeartbeatProgress {
                stream_id: self.stream_id,
                target: self.target.clone(),
                sending_time: SendStamp::new(sending_time, 0),
            })
            .await
            .ok();
    }

    /// Report the outcome of the payload identified by `inflight_id`, with optional conflict hints.
    ///
    /// `inflight_id` is `None` when nothing was sent that [`RaftCore`] is waiting on, such as a
    /// bare committed-index update. `sending_time` is when the answered request was sent, if the
    /// answer shows that the target still accepts this leader; [`RaftCore`] advances the leader
    /// clock with it, as for [`Self::notify_heartbeat_progress()`].
    ///
    /// [`RaftCore`]: crate::core::RaftCore
    pub(crate) async fn notify_progress(
        &mut self,
        result: Result<ReplicationResult<C>, String>,
        inflight_id: Option<InflightId>,
        hint: Option<ConflictHint<C>>,
        sending_time: Option<InstantOf<C>>,
    ) {
        self.tx_notify
            .send(Notification::ReplicationProgress {
                stream_id: self.stream_id,
                progress: Progress {
                    target: self.target.clone(),
                    result,
                    hint,
                },
                inflight_id,
                sending_time: sending_time.map(|time| SendStamp::new(time, 0)),
            })
            .await
            .ok();
    }
}

impl<C> fmt::Display for ReplicationContext<C>
where C: RaftTypeConfig
{
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{{id: {}, target: {}, {}}}", self.id, self.target, self.stream_id)
    }
}

impl<C> fmt::Debug for ReplicationContext<C>
where C: RaftTypeConfig
{
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("ReplicationContext")
            .field("id", &self.id)
            .field("target", &self.target)
            .field("session_id", &self.stream_id)
            .field("config", &self.config)
            .finish_non_exhaustive()
    }
}

#[cfg(test)]
mod tests {
    use std::sync::Arc;

    use super::ReplicationContext;
    use crate::Config;
    use crate::core::SharedReplicateBatch;
    use crate::engine::testing::UTConfig;
    use crate::progress::stream_id::StreamId;
    use crate::storage::IOCompletionSender;
    use crate::type_config::TypeConfigExt;
    use crate::type_config::alias::VoteOf;
    use crate::vote::raft_vote::RaftVoteExt;

    #[test]
    fn test_display_and_debug() {
        let (tx_notify, _rx_notify) = UTConfig::<()>::mpsc(1);
        let (_cancel_tx, cancel_rx) = UTConfig::<()>::watch_channel(());
        let (backoff_reset_tx, _backoff_reset_rx) = UTConfig::<()>::watch_channel(());
        let (_probe_tx, quorum_loss_probe_rx) = UTConfig::<()>::watch_channel(None);
        let config = Arc::new(Config::default());

        let context = ReplicationContext::<UTConfig> {
            id: 1,
            target: 2,
            leader_vote: VoteOf::<UTConfig>::new_committed(1, 1).to_committed(),
            stream_id: StreamId::new(3),
            config: config.clone(),
            tx_notify,
            local_io_completion_tx: IOCompletionSender::channel().0,
            cancel_rx,
            backoff_reset_tx,
            replicate_batch: SharedReplicateBatch::new(),
            quorum_loss_probe_rx,
        };

        assert_eq!("{id: 1, target: 2, StreamId(3)}", context.to_string());
        assert_eq!(
            format!(
                "ReplicationContext {{ id: 1, target: 2, session_id: {:?}, config: {:?}, .. }}",
                StreamId::new(3),
                config
            ),
            format!("{:?}", context)
        );
    }
}
