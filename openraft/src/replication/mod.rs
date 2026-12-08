//! Replication stream.

mod backoff_consumer;
pub(crate) mod backoff_state;
pub(crate) mod event_watcher;
pub(crate) mod inflight_append;
pub(crate) mod inflight_append_queue;
pub(crate) mod payload;
pub(crate) mod replicate;
pub(crate) mod replication_context;
pub(crate) mod replication_handle;
mod replication_session_id;
pub(crate) mod response;
pub(crate) mod snapshot_transmitter;
pub(crate) mod snapshot_transmitter_handle;
pub(crate) mod stream_state;

#[cfg(test)]
mod clear_plan_test;

use std::fmt;
use std::sync::Arc;
use std::sync::Mutex as StdMutex;
use std::sync::atomic::AtomicBool;
use std::sync::atomic::Ordering;
use std::time::Duration;

use display_more::DisplayOptionExt;
use futures_util::FutureExt;
use futures_util::StreamExt;
use payload::Payload;
pub(crate) use replication_session_id::ReplicationSessionId;
pub(crate) use response::Progress;

/// Fallback delay used when a [`Backoff`] iterator is exhausted.
pub(crate) const EXHAUSTED_BACKOFF_DELAY: Duration = Duration::from_millis(500);
use response::ReplicationResult;
use stream_state::StreamState;
use tracing::Instrument;

use crate::RaftNetworkFactory;
use crate::RaftTypeConfig;
use crate::async_runtime::Mutex;
use crate::async_runtime::Select2;
use crate::async_runtime::watch::WatchReceiver;
use crate::async_runtime::watch::WatchSender;
use crate::base::BoxStream;
use crate::core::notification::Notification;
use crate::display_ext::display_instant::DisplayInstantExt;
use crate::errors::RPCError;
use crate::errors::ReplicationClosed;
use crate::log_id_range::LogIdRange;
use crate::network::Backoff;
use crate::network::NetBackoff;
use crate::network::NetStreamAppend;
use crate::network::RPCOption;
use crate::progress::inflight_id::InflightId;
use crate::raft::AppendError;
use crate::raft::AppendResult;
use crate::raft::ConflictHint;
use crate::raft_state::IOId;
use crate::replication::backoff_consumer::BackoffConsumer;
use crate::replication::backoff_state::BackoffState;
use crate::replication::event_watcher::EventWatcher;
use crate::replication::inflight_append_queue::InflightAppendQueue;
use crate::replication::replicate::Replicate;
use crate::replication::replication_context::ReplicationContext;
use crate::storage::RaftLogStorage;
use crate::type_config::TypeConfigExt;
use crate::type_config::alias::InstantOf;
use crate::type_config::alias::JoinHandleOf;
use crate::type_config::alias::LogIdOf;
use crate::type_config::alias::MutexOf;
use crate::type_config::alias::WatchReceiverOf;
use crate::type_config::alias::WatchSenderOf;
use crate::type_config::async_runtime::mpsc::MpscSender;

/// The error rank that a stream session adds when the target confirmed no log this task did not
/// know to match, and left an entry it sent unaccepted, or the transport ended the response stream
/// before the request stream.
///
/// It exceeds `BACKOFF_RANK_THRESHOLD` (20), as the rank of `Unreachable` does, so the next session
/// waits on the backoff instead of resending the entries at once. A lower rank would never start
/// the backoff, because each `Ok` answer in a session resets the rank to 0.
const NO_PROGRESS_BACKOFF_RANK: u64 = 100;

/// A task that streams AppendEntries requests to a target follower.
///
/// The request stream generates requests as the transport polls it, independently of the worker's
/// processing of responses. The transport controls how many requests are in flight and yields
/// responses in the order of the requests it sent.
pub(crate) struct ReplicationCore<C, N, LS>
where
    C: RaftTypeConfig,
    N: RaftNetworkFactory<C>,
    LS: RaftLogStorage<C>,
{
    /// Shared context containing node IDs, session info, and notification channel.
    replication_context: ReplicationContext<C>,

    /// The log reader, which every request stream of this task reads the log through.
    ///
    /// It is the only state that the request streams share, with each other and with this task:
    /// each session's stream owns the rest of its [`StreamState`]. A transport may poll a request
    /// stream after its session has ended, so the streams of two sessions may run at the same time.
    /// This task takes the lock to wait until no stream reads, see [`Self::wait_for_reads()`].
    log_reader: Arc<MutexOf<C, LS::LogReader>>,

    /// Resets the backoff of a stream session. Each session's request stream gets a clone, see
    /// [`Self::reconcile_backoff()`].
    backoff_reset_rx: WatchReceiverOf<C, ()>,

    /// Watches the replication plan, accepted and submitted IO, and commit updates from RaftCore.
    ///
    /// The snapshot transmitter reports progress directly to RaftCore through the notification
    /// channel in [`ReplicationContext`], not through these watches.
    event_watcher: EventWatcher<C>,

    /// The next replication payload to send, set when partially completed.
    next_action: Option<Payload<C>>,

    /// Identifies the current in-flight replication batch for progress tracking.
    ///
    /// The responses of a session carry it to RaftCore. A commit probe resets it to `None`.
    inflight_id: Option<InflightId>,

    /// The inflight id of the plan this task adopted last, written only by [`Self::adopt()`].
    ///
    /// Unlike `inflight_id`, a commit probe does not reset it, so it tells whether the plan in
    /// `replicate_rx` is one this task has already run.
    adopted: Option<InflightId>,

    /// The network interface for replicating logs and heartbeat.
    network: Option<N::Network>,

    /// The last log id known to match on the follower.
    remote_matched: Option<LogIdOf<C>>,

    /// Backoff state for rate-limiting retries on persistent errors.
    ///
    /// Encapsulates both the accumulated error rank and the shared backoff iterator
    /// handed to [`StreamState`] via
    /// [`BackoffState::consumer`](crate::replication::backoff_state::BackoffState::consumer).
    /// See [issue #1723](https://github.com/databendlabs/openraft/issues/1723) for the
    /// invariant these two pieces must maintain together.
    backoff_state: BackoffState<C>,
}

impl<C, N, LS> ReplicationCore<C, N, LS>
where
    C: RaftTypeConfig,
    N: RaftNetworkFactory<C>,
    LS: RaftLogStorage<C>,
{
    /// Spawn a new replication task for the target node.
    #[tracing::instrument(level = "trace", skip_all, fields(context=display(&replication_context)
    ))]
    #[allow(clippy::type_complexity)]
    #[allow(clippy::too_many_arguments)]
    pub(crate) fn spawn(
        replication_context: ReplicationContext<C>,
        remote_matched: Option<LogIdOf<C>>,
        network: N::Network,
        log_reader: LS::LogReader,
        event_watcher: EventWatcher<C>,
        span: tracing::Span,
    ) -> JoinHandleOf<C, Result<(), ReplicationClosed>> {
        tracing::debug!(
            "spawn replication: session_id={}, target={}, matching={}",
            replication_context.stream_id,
            replication_context.target,
            remote_matched.display()
        );

        let backoff_reset_tx = replication_context.backoff_reset_tx.clone();
        let backoff_reset_rx = backoff_reset_tx.subscribe();

        let this = Self {
            replication_context,
            log_reader: Arc::new(C::mutex(log_reader)),
            backoff_reset_rx,
            inflight_id: None,
            adopted: None,
            event_watcher,
            network: Some(network),
            remote_matched,
            backoff_state: BackoffState::new(backoff_reset_tx),
            next_action: None,
        };

        C::spawn(this.main().instrument(span))
    }

    /// Run the replication loop until it ends, then stop reading the log.
    ///
    /// Once `RaftCore` has closed the stream, it purges the logs that this task could read when the
    /// task reports that it reads the log no more, or when the task has returned, see
    /// [`Notification::ReplicationStopped`]. A transport that polls the request stream on a task
    /// of its own may still poll it after the loop has ended, so the task returns only once no
    /// read runs, see [`Self::wait_for_reads()`].
    async fn main(mut self) -> Result<(), ReplicationClosed> {
        let res = self.replicate().await;

        self.wait_for_reads().await;

        res
    }

    /// Main replication loop that sends AppendEntries requests and processes responses.
    async fn replicate(&mut self) -> Result<(), ReplicationClosed> {
        // Avoid holding a mut ref to self during streaming.
        let mut network = self.network.take().unwrap();

        // reset the streaming state
        self.next_action = None;
        self.inflight_id = None;

        loop {
            tracing::debug!(
                "ReplicationCore: new stream start, next_action = {:?}",
                self.next_action
            );

            self.ensure_still_leading()?;

            // Kept separate from `on_error` because only this scope holds a reference
            // to `network`, which is needed to construct the `Backoff` iterator.
            // If the network returns None, fall back to the policy configured in `Config::backoff`.
            let config = self.replication_context.config.clone();
            self.reconcile_backoff(|| network.backoff().unwrap_or_else(|| config.build_backoff()));

            let mut payload = self.select_next_payload().await?;
            let mut backoff_consumer = self.backoff_state.consumer(
                self.backoff_reset_rx.clone(),
                self.replication_context.cancel_rx.clone(),
            );

            // A failed open may never poll its request stream. Charge the first delay here,
            // then give the session the same consumer for later requests.
            if backoff_consumer.backoff_if_enabled().await? {
                self.ensure_still_leading()?;
                self.next_action = Some(payload);
                payload = self.select_next_payload().await?;
            }

            let (mut session_tx, session_rx) = C::watch_channel(false);
            let result =
                self.run_stream_session(&mut network, &payload, backoff_consumer, &mut session_tx, session_rx).await;
            // Retire this upload before a replacement can start or a clear can release its logs.
            session_tx.send(true).ok();
            self.next_action = result?;
        }
    }

    /// Enable or clear the backoff of the next stream session, as [`BackoffState::reconcile()`]
    /// decides.
    ///
    /// The next session's request stream clones `backoff_reset_rx` and with it which resets it has
    /// seen, so the resets that a new backoff discards here do not reach that stream.
    fn reconcile_backoff(&mut self, backoff_factory: impl FnOnce() -> Backoff) {
        let reset_rx = &mut self.backoff_reset_rx;
        self.backoff_state.reconcile(|| {
            let backoff = backoff_factory();
            // Discard resets from before this backoff; later resets remain pending.
            reset_rx.borrow_and_update();
            backoff
        });
    }

    /// Wait until no request stream of this task reads the log.
    ///
    /// Call it only once every session has ended. A stream reads the log only while it holds the
    /// lock of `log_reader`, and checks under the lock, before and after the read, that its
    /// session has not ended. So once this has taken the lock, no read runs or can start: RaftCore
    /// may purge any log, see [`Self::confirm_clear()`] and [`Notification::ReplicationStopped`].
    async fn wait_for_reads(&mut self) {
        drop(self.log_reader.lock().await);
    }

    /// Check the two reasons this task must stop before opening another stream: the leader
    /// dropped its handle, or a different leader has taken over locally.
    fn ensure_still_leading(&mut self) -> Result<(), ReplicationClosed> {
        let canceled = self.replication_context.cancel_rx.changed().now_or_never();
        if canceled.map(|x| x.is_err()) == Some(true) {
            tracing::info!("ReplicationCore: canceled, quit");
            return Err(ReplicationClosed::new("canceled"));
        }

        let accepted_io: IOId<C> = self.event_watcher.io_accepted_rx.borrow_watched().clone();
        if self.replication_context.leader_changed(&accepted_io) {
            return Err(ReplicationClosed::new("Leader changed"));
        }

        Ok(())
    }

    /// Decide what the next stream should carry.
    ///
    /// A payload still unfinished is resumed unless [`RaftCore`] has published a plan since this
    /// task last adopted one. Then adopt that plan, as when a reverted log makes a `LogsSince`
    /// payload obsolete: resuming the payload would send entries that may no longer exist. With
    /// nothing to run, block until [`RaftCore`] hands over work.
    ///
    /// [`RaftCore`]: crate::core::RaftCore
    async fn select_next_payload(&mut self) -> Result<Payload<C>, ReplicationClosed> {
        if self.next_action.is_some() {
            let unfinished = self.inflight_id;
            if self.adopt_published().await {
                tracing::info!(
                    "ReplicationCore replaced the unfinished payload of inflight id {} with the plan {}",
                    unfinished.display(),
                    self.inflight_id.display()
                );
            }
        }

        while self.next_action.is_none() {
            self.drain_events().await?;
        }

        Ok(self.next_action.take().unwrap())
    }

    /// Adopt the plan in `replicate_rx` if this task has not adopted it yet, and return whether it
    /// did.
    ///
    /// Every plan RaftCore publishes carries a new inflight id, so a plan other than the one
    /// adopted last is a new one. `inflight_id` cannot tell: a commit probe resets it, while the
    /// channel may still hold a plan this task already ran and RaftCore has finished since. The
    /// decision reads only the value, so it does not depend on which reader of the channel has
    /// marked a change as seen. RaftCore publishes `None` only as the initial value, before any
    /// plan.
    async fn adopt_published(&mut self) -> bool {
        let current = self.event_watcher.replicate_rx.borrow_watched().clone();
        let Some(current) = current else {
            return false;
        };
        if self.adopted == Some(current.inflight_id) {
            return false;
        }

        tracing::debug!("ReplicationCore adopts {}", current);
        self.adopt(current).await;
        true
    }

    /// Run `replicate` from now on, in place of the plan this task ran before.
    ///
    /// A plan without payload clears the earlier plan: [`RaftCore`] waits for this task to confirm
    /// that it no longer reads the log for it, and only then purges the logs that plan could read.
    /// The task adopts a plan only between stream sessions. A session for the earlier plan ends
    /// once its request stream ends, which the stream does at its next request after the plan
    /// changes, and the transport has answered the requests in flight. It is not cut short: a
    /// transport may not survive a request dropped halfway, and a dropped request may take with it
    /// a commit that no later request carries.
    ///
    /// [`RaftCore`]: crate::core::RaftCore
    async fn adopt(&mut self, replicate: Replicate<C>) {
        self.adopted = Some(replicate.inflight_id);
        self.inflight_id = Some(replicate.inflight_id);
        self.next_action = replicate.payload;

        if self.next_action.is_none() {
            self.confirm_clear(replicate.inflight_id).await;
        }
    }

    /// Confirm to [`RaftCore`], answering the clear request `inflight_id`, that this task no longer
    /// reads the log for the plan [`RaftCore`] dropped.
    ///
    /// The task adopts a clear only between stream sessions, so the session that ran the dropped
    /// plan has ended. Its request stream, which a transport that polls it on a task of its own may
    /// still run, reads nothing more once [`Self::wait_for_reads()`] returns.
    ///
    /// [`RaftCore`]: crate::core::RaftCore
    async fn confirm_clear(&mut self, inflight_id: InflightId) {
        self.wait_for_reads().await;

        tracing::debug!("ReplicationCore cleared its plan; confirm inflight_id: {}", inflight_id);
        self.replication_context.notify_cleared(inflight_id).await;
    }

    /// Stream `payload` to the target and consume the responses.
    ///
    /// Returns the payload left to send: `None` when `payload` completed, or when the session
    /// was interrupted and RaftCore will reschedule. An `Err` is fatal and ends the task.
    async fn run_stream_session(
        &mut self,
        network: &mut N::Network,
        payload: &Payload<C>,
        backoff_consumer: BackoffConsumer<C>,
        session_tx: &mut WatchSenderOf<C, bool>,
        session_rx: WatchReceiverOf<C, bool>,
    ) -> Result<Option<Payload<C>>, ReplicationClosed> {
        let inflight_queue = InflightAppendQueue::new();
        let inflight_queue = StdMutex::new(inflight_queue);
        let inflight_queue = Arc::new(inflight_queue);
        let fatal_error = Arc::new(C::mutex(None));
        let ended = Arc::new(AtomicBool::new(false));

        // The request stream of this session owns its state, so a stream of an earlier session
        // that the transport still polls neither sees nor advances this session's payload.
        let stream_state = StreamState::<C, LS> {
            session_rx,
            has_yielded_request: false,
            inflight_id: self.inflight_id,
            payload: Some(payload.clone()),
            replication_context: self.replication_context.clone(),
            event_watcher: self.event_watcher.clone(),
            backoff_consumer,
            log_reader: self.log_reader.clone(),
            inflight_append_queue: inflight_queue.clone(),
            fatal_error: fatal_error.clone(),
            ended: ended.clone(),
            #[cfg(test)]
            after_leader_check: None,
        };

        let req_strm = stream_state.into_request_stream();

        let rpc_timeout = self.replication_context.config.append_entries_timeout();
        let option = RPCOption::new(rpc_timeout);

        // Once RaftCore closes the stream, the transport finishes the session while this task
        // reports nothing more, see `Self::finish_closed_session()`.
        let mut cancel_rx = self.replication_context.cancel_rx.clone();
        let mut opening = network.stream_append(req_strm, option);
        let Some(resp_strm_res) = C::cancellable_by(&mut opening, cancel_rx.changed()).await else {
            tracing::info!("ReplicationCore: closed while opening a stream");
            let rest = async move {
                if let Ok(resp_strm) = opening.await {
                    Self::drain(resp_strm).await;
                }
            };
            self.finish_closed_session(session_tx, rest).await;
            return Err(ReplicationClosed::new("canceled"));
        };
        // A custom streaming transport may poll the request stream while establishing
        // `stream_append()` and then still return an RPC error. Check the fatal marker here too,
        // because in that case there is no response stream for `handle_response_stream()` to
        // consume.
        if let Some(err) = Self::take_stream_fatal_error(&fatal_error).await {
            return Err(err);
        }

        let mut resp_strm = match resp_strm_res {
            Ok(resp_strm) => resp_strm,
            Err(rpc_err) => {
                self.backoff_state.on_error(rpc_err.backoff_rank());
                self.send_progress_error(rpc_err, "initiate-stream-replication").await;

                return Ok(None);
            }
        };

        // The matching point known before this session, whose answers update `remote_matched`.
        let matched_before = self.remote_matched.clone();
        let res = self.handle_response_stream(&mut resp_strm, inflight_queue.clone()).await;
        let (acked, continue_res) = match res {
            Ok(stopped) => stopped,
            Err(closed) => {
                self.finish_closed_session(session_tx, Self::drain(resp_strm)).await;
                return Err(closed);
            }
        };
        if let Some(err) = Self::take_stream_fatal_error(&fatal_error).await {
            return Err(err);
        }

        // If the stream stops with an un-handleable status, such as conflict,
        // do not continue the payload.
        let stopped_normally = continue_res.is_ok();

        // Whether the target confirmed a log that this task did not know to match: an entry
        // accepted after where the payload starts, or a log above `matched_before`, such as a
        // probe's `prev`, which moves RaftCore's search although the target accepted no entry.
        // The first check matters after the target's log reverted: RaftCore lowers its matching
        // point then, but `remote_matched` stays above what the target holds until its next answer.
        // That a probe completed does not tell: it completes once its `prev` is confirmed, also
        // when that is the matching point already known.
        let confirmed_new = {
            let start = match payload {
                Payload::Probe { log_id_range } => &log_id_range.prev,
                Payload::LogsSince { prev } => prev,
            };
            acked.as_ref().is_some_and(|matching| matching > start || matching > &matched_before)
        };

        let answered = acked.is_some();
        let remaining = if stopped_normally {
            match acked {
                None => Some(payload.clone()),
                Some(matching) => payload.clone().update_matching(matching),
            }
        } else {
            None
        };

        // The target confirmed nothing new, and either a sent entry is unaccepted or the transport
        // ended the response stream before the request stream, which it may do before taking any
        // request, such as when it maps a closed connection to the end of the stream. Without a
        // backoff, the same entries would be sent again at once: a `LogsSince` payload resumes
        // unchanged, and RaftCore sends a probe again whose answer left its search where it was.
        let has_unacked = {
            let inflight_queue = inflight_queue.lock().unwrap();
            !inflight_queue.is_empty()
        };
        let ended_early = !ended.load(Ordering::Relaxed);
        if stopped_normally && !confirmed_new && (has_unacked || ended_early) {
            if ended_early && !answered {
                tracing::warn!(
                    "ReplicationCore: the response stream to target {} ended with no response or error \
                     before its request stream; back off before reopening",
                    self.replication_context.target
                );
            }
            self.backoff_state.on_error(NO_PROGRESS_BACKOFF_RANK);
        }

        Ok(remaining)
    }

    async fn take_stream_fatal_error(
        fatal_error: &Arc<MutexOf<C, Option<ReplicationClosed>>>,
    ) -> Option<ReplicationClosed> {
        let mut fatal_error = fatal_error.lock().await;
        fatal_error.take()
    }

    /// Let the transport finish a session after RaftCore has closed the stream, and report nothing
    /// more of it.
    ///
    /// `rest` polls what the transport has not finished: the future that opens the stream and then
    /// the response stream, or the response stream alone. Publishing retirement ends the request
    /// stream, so the transport sends no new request, and `rest` polls the response stream to its
    /// end, even after an error, while the transport answers or fails the requests in flight.
    /// Dropping them instead would make a transport over HTTP/2 reset their streams, and a server
    /// closes the connection with `GOAWAY` once too many reset streams wait for it, failing every
    /// request on it; see the cancellation rules of [`NetStreamAppend::stream_append()`].
    ///
    /// RaftCore runs no purge, and no command queued behind one, while a task that it closed may
    /// still read the log, see [`RaftCore::lingering_replications`]. So the task reports that it
    /// reads the log no more without waiting for `rest`: once [`Self::wait_for_reads()`] has
    /// returned, as [`Self::confirm_clear()`] does. `rest` runs meanwhile, because the transport
    /// may poll the request stream from within it.
    ///
    /// [`RaftCore::lingering_replications`]: crate::core::RaftCore::lingering_replications
    async fn finish_closed_session<F>(&mut self, session_tx: &mut WatchSenderOf<C, bool>, rest: F)
    where F: Future<Output = ()> {
        session_tx.send(true).ok();

        let stop_reading = async {
            self.wait_for_reads().await;
            self.replication_context.notify_stopped().await;
        };
        futures_util::future::join(stop_reading, rest).await;
    }

    /// Poll the responses of a session that RaftCore has closed until the stream ends, and report
    /// none of them.
    ///
    /// An error does not end the stream: a transport may still answer other requests in flight
    /// after it.
    async fn drain(mut resp_strm: BoxStream<'_, Result<AppendResult<C>, RPCError<C>>>) {
        while let Some(rpc_res) = resp_strm.next().await {
            tracing::debug!("ReplicationCore: closed, ignore the response: {:?}", rpc_res);
        }
    }

    /// Consume the response stream, returning its greatest acknowledgement and stop reason.
    ///
    /// Returns `Err` once RaftCore closes the stream, and leaves the rest of `resp_strm` to the
    /// caller.
    async fn handle_response_stream<'s>(
        &mut self,
        resp_strm: &mut BoxStream<'s, Result<AppendResult<C>, RPCError<C>>>,
        inflight_queue: Arc<StdMutex<InflightAppendQueue<C>>>,
    ) -> Result<(Option<Option<LogIdOf<C>>>, Result<(), &'static str>), ReplicationClosed> {
        let mut cancel_rx = self.replication_context.cancel_rx.clone();
        let mut acked: Option<Option<LogIdOf<C>>> = None;

        loop {
            let next_resp = resp_strm.next();
            let cancel = cancel_rx.changed();
            let rpc_res = C::cancellable_by(next_resp, cancel).await;
            let Some(rpc_res) = rpc_res else {
                tracing::info!("ReplicationCore: closed while waiting for a response");
                return Err(ReplicationClosed::new("canceled"));
            };

            let Some(rpc_res) = rpc_res else {
                return Ok((acked, Ok(())));
            };

            tracing::debug!("AppendEntries RPC response: {:?}", rpc_res);

            self.backoff_state.observe(&rpc_res);
            let append_res = match rpc_res {
                Ok(stream_append_res) => stream_append_res,
                Err(rpc_err) => {
                    self.send_progress_error(rpc_err, "stream-replication").await;
                    return Ok((acked, Err("RPCError")));
                }
            };

            match append_res {
                Ok(matching) => {
                    let last_acked_sending_time = {
                        let mut inflight_queue = inflight_queue.lock().unwrap();
                        inflight_queue.drain_acked(&matching)
                    };

                    acked = acked.max(Some(matching.clone()));

                    let greatest_acked = match &acked {
                        Some(greatest_acked) => greatest_acked.clone(),
                        None => unreachable!("acked was just updated"),
                    };
                    let result = ReplicationResult(Ok(greatest_acked));
                    self.notify_progress(result, None, last_acked_sending_time).await;
                }
                Err(append_err) => {
                    match append_err {
                        AppendError::Conflict { log_id, hint } => {
                            let sending_time = {
                                let mut inflight_queue = inflight_queue.lock().unwrap();
                                inflight_queue.drain_conflicted(&log_id)
                            };
                            let result = ReplicationResult(Err(log_id));
                            self.notify_progress(result, hint, sending_time).await;
                        }
                        AppendError::HigherVote(higher) => {
                            self.replication_context
                                .tx_notify
                                .send(Notification::HigherVote {
                                    target: self.replication_context.target.clone(),
                                    higher,
                                    leader_vote: self.replication_context.leader_vote.clone(),
                                })
                                .await
                                .ok();
                        }
                    }

                    return Ok((acked, Err("AppendError")));
                }
            }
        }
    }

    /// Send the error result to RaftCore.
    /// RaftCore will then submit another replication command.
    async fn send_progress_error(&mut self, err: RPCError<C>, when: impl fmt::Display) {
        tracing::warn!(
            "ReplicationCore recv RPCError: {}, when:({}); sending error to RaftCore",
            err,
            when
        );

        // no inflight id means there is no payload is sent, and no one is waiting the response, no
        // need to report.
        if self.inflight_id.is_none() {
            return;
        }
        self.replication_context.notify_progress(Err(err.to_string()), self.inflight_id, None, None).await;
    }

    /// A successful replication implies a successful heartbeat.
    /// This method notifies [`RaftCore`] with a heartbeat progress.
    ///
    /// A response that acknowledges or conflicts with a log carries its send time in the
    /// `ReplicationProgress` that reports it, so it costs one notification. This one is sent only
    /// for an answer that RaftCore needs no progress for, see [`Self::notify_progress()`]. The
    /// [coalesced replication progress report](https://github.com/databendlabs/openraft/blob/main/benchmarks/reports/2026-12-03-coalesced-replication-progress/report-full.md)
    /// measured the change: the leader handled 35 to 40% fewer notifications and `RaftCore` was up
    /// to 5% less busy, with writes/s and latency unchanged.
    ///
    /// [`RaftCore`]: crate::core::RaftCore
    async fn notify_heartbeat_progress(&mut self, sending_time: InstantOf<C>) {
        tracing::debug!("ReplicationCore notify_heartbeat_progress: {}", sending_time.display());
        self.replication_context.notify_heartbeat_progress(sending_time).await;
    }

    /// Notify RaftCore with the success replication result (log matching or conflict).
    ///
    /// `hint` is the conflict hint the target returned with a conflict. `sending_time` is when the
    /// answered request was sent, if the target answered it; the notification carries it, and
    /// RaftCore advances the leader clock with it.
    async fn notify_progress(
        &mut self,
        replication_result: ReplicationResult<C>,
        hint: Option<ConflictHint<C>>,
        sending_time: Option<InstantOf<C>>,
    ) {
        tracing::debug!(
            "{}: target={}, curr_matching={}, result={}, inflight_id={}",
            func_name!(),
            self.replication_context.target,
            self.remote_matched.display(),
            replication_result,
            self.inflight_id.display()
        );

        match &replication_result.0 {
            Ok(matching) => {
                self.remote_matched = matching.clone();

                // No progress to report, but the answer still advances the leader clock.
                if matching.is_none() && self.inflight_id.is_none() {
                    if let Some(sending_time) = sending_time {
                        self.notify_heartbeat_progress(sending_time).await;
                    }
                    return;
                }
            }
            Err(_conflict) => {
                // Conflict is not allowed to be less than the current matching.
            }
        }

        // always send Conflict error back, even when the inflight id is None
        // for heartbeat to detect log reversion
        self.replication_context
            .notify_progress(Ok(replication_result), self.inflight_id, hint, sending_time)
            .await;
    }

    /// Receive and process events from RaftCore and set `next_action` and `inflight_id`.
    ///
    /// - For log entries: sets `inflight_id = Some(id)` and `next_action = Some(payload)`
    /// - For a clear: sets `inflight_id = Some(id)`, leaves `next_action = None`, and confirms the
    ///   clear to RaftCore, see [`Self::adopt()`]
    /// - For committed update: sets `inflight_id = None` and `next_action =
    ///   Some(empty_range_payload)`
    ///
    /// A plan this task has not adopted is taken without waiting, so a change notification that
    /// was consumed elsewhere costs no plan. Otherwise it blocks until at least one event is
    /// received.
    #[tracing::instrument(level = "trace", skip_all)]
    pub async fn drain_events(&mut self) -> Result<(), ReplicationClosed> {
        tracing::debug!("drain_events");

        if self.adopt_published().await {
            return Ok(());
        }

        let entries = self.event_watcher.replicate_rx.changed();
        let committed = self.event_watcher.committed_rx.changed();

        let selected = C::select2(entries, committed).await;
        match selected {
            Select2::First(entries_res) => {
                entries_res.map_err(|_e| ReplicationClosed::new("replicate_rx closed"))?;
                // The value decides, not the notification: a plan already adopted is skipped.
                self.adopt_published().await;
            }
            Select2::Second(committed_res) => {
                committed_res.map_err(|_e| ReplicationClosed::new("committed_rx closed"))?;

                // Mark the latest commit as seen; the request generator reads it separately.
                self.event_watcher.committed_rx.borrow_and_update();

                let m = self.remote_matched.clone();
                let log_id_range = LogIdRange::new(m.clone(), m);
                self.inflight_id = None;
                self.next_action = Some(Payload::Probe { log_id_range });
            }
        };

        tracing::debug!(
            "drain_events set: inflight_id={:?}, next_action={:?}",
            self.inflight_id,
            self.next_action
        );

        Ok(())
    }
}
