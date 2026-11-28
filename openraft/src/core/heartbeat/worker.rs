use std::fmt;
use std::future::Future;
use std::sync::Arc;
use std::time::Duration;

use futures_util::FutureExt;
use futures_util::Stream;
use futures_util::StreamExt;

use crate::Config;
use crate::OptionalSend;
use crate::RaftTypeConfig;
use crate::async_runtime::watch::WatchReceiver;
use crate::core::heartbeat::errors::HeartbeatFailure;
use crate::core::heartbeat::errors::RaftCoreClosed;
use crate::core::heartbeat::event::HeartbeatEvent;
use crate::core::notification::Notification;
use crate::network::NetStreamAppend;
use crate::network::RPCOption;
use crate::progress::stream_id::StreamId;
use crate::raft::AppendEntriesRequest;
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
/// ended, even after its deadline: see `send_heartbeat()`.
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
    /// has ended, and does not report it, see `send_heartbeat()`. The worker also stops once its
    /// event channel has closed and it has handled the events sent before.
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

        // The heartbeats in a row that got no reply in time, since the target last replied in
        // time. Only the first of them logs a warning, so that a target that is down, and fails
        // every heartbeat, logs one warning instead of one per heartbeat.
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

            let timeout = Duration::from_millis(self.config.heartbeat_interval);
            let option = RPCOption::new(timeout);

            let payload = AppendEntriesRequest {
                vote: self.leader_vote.clone().into_vote(),
                // Use last known matching log id as prev_log_id to detect follower state reversion.
                // prev_log_id == None does not conflict.
                //
                // Fail test `t99_issue_1500_heartbeat_cause_reversion_panic` by changing the
                // following line to `prev_log_id = heartbeat.cluster_committed.clone()`.
                prev_log_id: heartbeat.matching.clone(),
                leader_commit: heartbeat.cluster_committed.clone(),
                entries: vec![],
            };

            // `stream::iter()` over an array is `Unpin`, so the one-request input needs no
            // `Box::pin()` and no allocation.
            let input_stream = futures_util::stream::iter([payload]);

            let reply = self.send_heartbeat(input_stream, option, &mut failed_in_row).await;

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

    /// Sends one heartbeat, and returns its reply if one arrived.
    ///
    /// The heartbeat fails when the network fails it, when its response stream ends without a
    /// response, and when no response arrives within `option.hard_ttl()`, the heartbeat interval.
    /// A heartbeat without a response in time keeps running, and its reply is returned when it
    /// arrives late. Nothing cuts it short before its response, not even a stop of the worker:
    /// dropping it would cancel the request, an HTTP/2 transport resets the stream of a canceled
    /// request, and a server that finds more than 20 reset streams waiting for it to accept them
    /// closes the connection with `GOAWAY`. The worker sends no other heartbeat meanwhile.
    ///
    /// It logs each failure with `failed_in_row`, only the first in a row at warn level, and the
    /// first reply in time after failures.
    async fn send_heartbeat<S>(
        &mut self,
        input: S,
        option: RPCOption,
        failed_in_row: &mut u64,
    ) -> Option<AppendResult<C>>
    where
        S: Stream<Item = AppendEntriesRequest<C>> + OptionalSend + Unpin + 'static,
    {
        // The call borrows the network, so the messages below name the fields that `Display`
        // would print.
        let (id, target) = (&self.id, &self.target);
        let interval = option.hard_ttl();
        let sent_at = C::now();

        let call = Self::call(&mut self.network, id, target, input, option);
        let mut call = std::pin::pin!(call);

        let result = match C::timeout(interval, call.as_mut()).await {
            Ok(result) => result,
            Err(_elapsed) => {
                Self::count_failure(id, target, failed_in_row, HeartbeatFailure::Timeout(interval));
                let result = call.await;

                // No heartbeat went out while this one was in flight, so each interval it took
                // after the first counts as another failed heartbeat, as if each of them had
                // failed on its own.
                let elapsed = C::now() - sent_at;
                *failed_in_row += (elapsed.div_duration_f64(interval) as u64).saturating_sub(1);

                match &result {
                    Ok(_) => tracing::debug!(
                        "id={} target={} a late reply arrived, {:?} after the heartbeat was sent",
                        id,
                        target,
                        elapsed
                    ),
                    Err(failure) => tracing::debug!(
                        "id={} target={} the heartbeat ended without a reply, {:?} after it was sent: {}",
                        id,
                        target,
                        elapsed,
                        failure
                    ),
                }
                return result.ok();
            }
        };

        match result {
            Ok(reply) => {
                Self::count_reply(id, target, failed_in_row);
                Some(reply)
            }
            Err(failure) => {
                Self::count_failure(id, target, failed_in_row, failure);
                None
            }
        }
    }

    /// Opens the response stream of one heartbeat and reads it until it ends.
    ///
    /// A transport may return more than one response, so all of them are read, and the one that
    /// matters most is returned: a higher vote, then a conflict, then a success. When no response
    /// arrives, it returns why, for the caller to log.
    ///
    /// It waits as long as it takes for the first response or error. Then it drops the stream at an
    /// error, and `option.hard_ttl()` after a response if the stream has not ended by then. The
    /// request has ended or been answered by then, so the target's server has accepted its stream,
    /// and the reset does not count toward the server's limit on streams reset before it accepts
    /// them.
    async fn call<S>(
        network: &mut N,
        id: &C::NodeId,
        target: &C::NodeId,
        input: S,
        option: RPCOption,
    ) -> Result<AppendResult<C>, HeartbeatFailure<C>>
    where
        S: Stream<Item = AppendEntriesRequest<C>> + OptionalSend + Unpin + 'static,
    {
        let interval = option.hard_ttl();
        let mut output = network.stream_append(input, option).await.map_err(HeartbeatFailure::Rpc)?;

        let mut reply: Option<AppendResult<C>> = None;
        loop {
            let next = match reply {
                None => output.next().await,
                Some(_) => match C::timeout(interval, output.next()).await {
                    Ok(next) => next,
                    Err(_elapsed) => {
                        tracing::warn!("id={} target={} heartbeat responses did not end in time", id, target);
                        break;
                    }
                },
            };
            let result = match next {
                Some(Ok(result)) => result,
                Some(Err(error)) => {
                    let Some(reply) = reply else {
                        return Err(HeartbeatFailure::Rpc(error));
                    };
                    tracing::warn!(
                        "id={} target={} heartbeat response failed after a reply: {}",
                        id,
                        target,
                        error
                    );
                    return Ok(reply);
                }
                None => break,
            };

            if reply.as_ref().is_none_or(|kept| importance(&result) > importance(kept)) {
                reply = Some(result);
            }
        }
        reply.ok_or(HeartbeatFailure::NoResponse)
    }

    /// Counts a failed heartbeat to `target`, and logs it: the first failure in a row at warn
    /// level, and the others at debug level.
    fn count_failure(id: &C::NodeId, target: &C::NodeId, failed_in_row: &mut u64, failure: HeartbeatFailure<C>) {
        *failed_in_row += 1;
        if *failed_in_row == 1 {
            tracing::warn!(
                "id={} target={} heartbeat failed; until the target replies in time, failures log at debug level: {}",
                id,
                target,
                failure
            );
        } else {
            tracing::debug!(
                "id={} target={} heartbeat failed again, {} in a row: {}",
                id,
                target,
                failed_in_row,
                failure
            );
        }
    }

    /// Ends the failures in a row at a reply in time, and logs how many there were: at debug
    /// level after a single failure, so that an isolated failure, which a loaded node sees often,
    /// logs its warning and nothing else above debug level.
    fn count_reply(id: &C::NodeId, target: &C::NodeId, failed_in_row: &mut u64) {
        match *failed_in_row {
            0 => {}
            1 => tracing::debug!(
                "id={} target={} the target replied after 1 failed heartbeat",
                id,
                target
            ),
            n => tracing::info!(
                "id={} target={} the target replied after {} failed heartbeats",
                id,
                target,
                n
            ),
        }
        *failed_in_row = 0;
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

/// How much a heartbeat response tells the leader: a higher vote ends its leadership, a conflict
/// reports a log without the matching entry, and a success only acknowledges it.
fn importance<C>(result: &AppendResult<C>) -> u8
where C: RaftTypeConfig {
    match result {
        Ok(_) => 0,
        Err(AppendError::Conflict { .. }) => 1,
        Err(AppendError::HigherVote(_)) => 2,
    }
}

#[cfg(test)]
mod worker_test;
