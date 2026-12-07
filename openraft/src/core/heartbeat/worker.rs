use std::fmt;
use std::future::Future;
use std::sync::Arc;
use std::time::Duration;

use futures_util::FutureExt;

use crate::Config;
use crate::OptionalSend;
use crate::RaftTypeConfig;
use crate::async_runtime::watch::WatchReceiver;
use crate::core::heartbeat::errors::RaftCoreClosed;
use crate::core::heartbeat::event::HeartbeatEvent;
use crate::core::heartbeat::failure_log::FailureLog;
use crate::core::heartbeat::heartbeat_send::HeartbeatSend;
use crate::core::notification::Notification;
use crate::network::NetStreamAppend;
use crate::progress::stream_id::StreamId;
use crate::raft::AppendError;
use crate::raft::AppendResult;
use crate::replication::Progress;
use crate::replication::response::ReplicationResult;
use crate::type_config::TypeConfigExt;
use crate::type_config::alias::CancelHandleOf;
use crate::type_config::alias::CommittedVoteOf;
use crate::type_config::alias::MpscSenderOf;
use crate::type_config::alias::WatchReceiverOf;
use crate::type_config::async_runtime::mpsc::MpscSender;

/// A dedicated worker sending heartbeat to a specific follower.
///
/// It keeps at most one heartbeat in flight, and sends the next one only once the last one has
/// ended, even after its deadline: see `HeartbeatSend::send()`.
pub struct HeartbeatWorker<C, N>
where
    C: RaftTypeConfig,
    N: NetStreamAppend<C>,
{
    pub(crate) id: C::NodeId,

    /// The leader this heartbeat worker works for
    pub(crate) leader_vote: CommittedVoteOf<C>,

    /// A unique stream.
    pub(crate) stream_id: StreamId,

    /// The receiver will be changed when a new heartbeat is needed to be sent.
    pub(crate) rx: WatchReceiverOf<C, Option<HeartbeatEvent<C>>>,

    pub(crate) network: N,

    pub(crate) target: C::NodeId,

    #[allow(dead_code)]
    pub(crate) node: C::Node,

    pub(crate) config: Arc<Config>,

    /// For sending back result to the [`RaftCore`].
    ///
    /// [`RaftCore`]: crate::core::RaftCore
    pub(crate) tx_notification: MpscSenderOf<C, Notification<C>>,
}

impl<C, N> fmt::Display for HeartbeatWorker<C, N>
where
    C: RaftTypeConfig,
    N: NetStreamAppend<C>,
{
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "HeartbeatWorker(id={}, target={})", self.id, self.target)
    }
}

impl<C, N> HeartbeatWorker<C, N>
where
    C: RaftTypeConfig,
    N: NetStreamAppend<C>,
{
    /// Returns a cancel handle and the future of the worker, which ends when the worker stops.
    ///
    /// Dropping the handle stops the worker at once while it waits for an event or for room in
    /// the channel to RaftCore. A heartbeat in flight is not interrupted: the worker stops once it
    /// has ended, and does not report it, see `HeartbeatSend::send()`. The worker also stops once
    /// its event channel has closed and it has handled the events sent before.
    pub(crate) fn run(self) -> (CancelHandleOf<C>, impl Future<Output = ()> + OptionalSend) {
        // `stopped` completes once `cancel` is dropped.
        let (cancel, stopped) = C::cancellable(std::future::pending::<()>());
        // An `async` block awaiting `do_run()` would reserve its bytes twice: once for the captured
        // variable and once for the moved value it polls (rust-lang/rust#62958). `map()` stores
        // it once.
        let task = self.do_run(stopped).map(|res| {
            tracing::info!("HeartbeatWorker finished with result: {:?}", res);
        });
        (cancel, task)
    }

    async fn do_run<Stop>(mut self, stopped: Stop) -> Result<(), RaftCoreClosed>
    where Stop: Future + OptionalSend {
        let mut stopped = std::pin::pin!(stopped);

        // The heartbeats in a row that got no reply in time, see `FailureLog`.
        let mut failed_in_row: u64 = 0;

        loop {
            tracing::debug!("{} is waiting for a new heartbeat event.", self);

            // An event sent while the last heartbeat was in flight is still unseen, so `changed()`
            // returns at once, and the latest of them goes out now.
            let changed = C::cancellable_by(self.rx.changed(), stopped.as_mut()).await;
            let Some(Ok(())) = changed else {
                // The worker is stopped, or its event channel closed.
                return Ok(());
            };

            // Mark the event read here as seen: an event sent after `changed()` returned is read
            // here, and would otherwise wake the next `changed()` and be sent a second time. The
            // guard is dropped at the end of this statement, before any await.
            let heartbeat: Option<HeartbeatEvent<C>> = self.rx.borrow_and_update().clone();

            // None is the initial value of the WatchReceiver, ignore it.
            let Some(heartbeat) = heartbeat else {
                continue;
            };

            let send = HeartbeatSend {
                network: &mut self.network,
                leader_vote: &self.leader_vote,
                interval: Duration::from_millis(self.config.heartbeat_interval),
                log: FailureLog {
                    id: &self.id,
                    target: &self.target,
                    failed_in_row: &mut failed_in_row,
                },
            };
            let reply = send.send(&heartbeat).await;

            tracing::debug!("{} sent a heartbeat: {}, reply: {:?}", self, heartbeat, reply);

            if let Some(reply) = reply {
                // A stopped worker reports nothing, and a stop also ends a wait for room in the
                // channel to RaftCore.
                let handled = C::cancellable_by(self.handle_stream_result(reply, &heartbeat), stopped.as_mut()).await;
                let Some(handled) = handled else {
                    return Ok(());
                };
                handled?;
            }
        }
    }

    /// Handle the stream append result, send appropriate notifications.
    async fn handle_stream_result(
        &self,
        result: AppendResult<C>,
        heartbeat: &HeartbeatEvent<C>,
    ) -> Result<(), RaftCoreClosed> {
        match result {
            Ok(_) => {
                self.send_heartbeat_progress(heartbeat).await?;
            }
            Err(AppendError::HigherVote(vote)) => {
                tracing::debug!(
                    "seen a higher vote({vote}) from {}; when:(sending heartbeat)",
                    self.target
                );

                let noti = Notification::HigherVote {
                    target: self.target.clone(),
                    higher: vote,
                    leader_vote: self.leader_vote.clone(),
                };

                self.send_notification(noti, "Seeing higher Vote").await?;
                // Higher vote means leadership is not granted, don't send HeartbeatProgress
            }
            Err(AppendError::Conflict { .. }) => {
                // The follower does not have `matching` log id.
                // Use `matching` (which may be None) as the conflict point.
                //
                // Safe unwrap(): a None never conflict
                let conflict_log_id = heartbeat.matching.clone().unwrap();

                // Drop the conflict hint: a heartbeat has no inflight id, so RaftCore cannot tell
                // whether the hint answers its current request, and ignores it.
                let noti = Notification::ReplicationProgress {
                    stream_id: self.stream_id,
                    progress: Progress {
                        target: self.target.clone(),
                        result: Ok(ReplicationResult(Err(conflict_log_id))),
                        hint: None,
                    },
                    inflight_id: None,
                    sending_time: None,
                };

                self.send_notification(noti, "Seeing conflict").await?;
                self.send_heartbeat_progress(heartbeat).await?;
            }
        }
        Ok(())
    }

    async fn send_heartbeat_progress(&self, heartbeat: &HeartbeatEvent<C>) -> Result<(), RaftCoreClosed> {
        let noti = Notification::HeartbeatProgress {
            stream_id: self.stream_id,
            sending_time: heartbeat.time,
            target: self.target.clone(),
        };
        self.send_notification(noti, "send HeartbeatProgress").await
    }

    async fn send_notification(
        &self,
        notification: Notification<C>,
        when: impl fmt::Display,
    ) -> Result<(), RaftCoreClosed> {
        let res = self.tx_notification.send(notification).await;

        if let Err(e) = res {
            let notification = e.0;
            tracing::error!("{self} failed to send {notification} to RaftCore; when:({when})");
            return Err(RaftCoreClosed);
        }
        Ok(())
    }
}

#[cfg(test)]
mod worker_test;
