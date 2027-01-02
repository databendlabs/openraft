use std::collections::BTreeMap;
use std::collections::BTreeSet;
use std::fmt;
use std::fmt::Debug;
use std::future::Future;
use std::sync::Arc;
use std::sync::atomic::Ordering;
use std::time::Duration;

use display_more::DisplayOptionExt;
use display_more::DisplaySliceExt;
use futures_util::FutureExt;
use tracing::Instrument;
use tracing::Level;
use tracing::Span;

use crate::Instant;
use crate::OptionalSend;
use crate::RaftState;
use crate::RaftTypeConfig;
use crate::StorageError;
use crate::async_runtime::MpscReceiver;
use crate::async_runtime::Mutex;
use crate::async_runtime::OneshotSender;
use crate::async_runtime::Select2;
use crate::async_runtime::Select3;
use crate::async_runtime::Select5;
use crate::async_runtime::TryRecvError;
use crate::async_runtime::mpsc::BatchingReceiver;
use crate::async_runtime::watch::WatchReceiver;
use crate::async_runtime::watch::WatchSender;
use crate::batch::Batch;
use crate::config::Config;
use crate::config::RuntimeConfig;
use crate::core::ClientResponderQueue;
use crate::core::DeadlineNotifier;
use crate::core::IoBroadcast;
use crate::core::LeaseReadStatePublisher;
use crate::core::MetricsChannels;
use crate::core::PendingRead;
use crate::core::PendingReadQueue;
use crate::core::ServerState;
use crate::core::SharedReplicateBatch;
use crate::core::balancer::Balancer;
use crate::core::core_state::CoreState;
use crate::core::heartbeat::event::HeartbeatEvent;
use crate::core::heartbeat::handle::HeartbeatWorkersHandle;
use crate::core::notification::Notification;
use crate::core::notification_channel::NotificationChannel;
use crate::core::raft_msg::AppendEntriesTx;
use crate::core::raft_msg::ClientReadTx;
use crate::core::raft_msg::RaftMsg;
use crate::core::raft_msg::RaftMsgName;
use crate::core::raft_msg::ResultSender;
use crate::core::raft_msg::VoteTx;
use crate::core::raft_msg::external_command::ExternalCommand;
use crate::core::raft_msg::install_full_snapshot_request::InstallFullSnapshotRequest;
use crate::core::raft_msg::membership_payloads::MembershipPayloads;
use crate::core::runtime_stats::RuntimeStats;
use crate::core::sm;
use crate::core::stage::Stage;
use crate::display_ext::DisplayInstantExt;
use crate::engine::Command;
use crate::engine::CommandName;
use crate::engine::Condition;
use crate::engine::Engine;
use crate::engine::Respond;
use crate::engine::TargetProgress;
use crate::engine::handler::leader_handler::LeaderHandler;
use crate::engine::leader_log_ids::LeaderLogIds;
use crate::engine::quorum_loss_probe::QuorumLossProbe;
use crate::entry::RaftPayload;
use crate::errors::AllowNextRevertError;
use crate::errors::ClientWriteError;
use crate::errors::Fatal;
use crate::errors::ForwardReason;
use crate::errors::ForwardToLeader;
use crate::errors::Infallible;
use crate::errors::InitializeError;
use crate::errors::LinearizableReadError;
use crate::errors::NodeMetadataChanged;
use crate::errors::PreconditionFailed;
use crate::errors::StorageIOResult;
use crate::errors::Timeout;
use crate::errors::UncommittedLeaderLog;
use crate::errors::VoterPromotionError;
use crate::impls::ProgressResponder;
use crate::log_id::option_raft_log_id_ext::OptionRaftLogIdExt;
use crate::membership::RaftMembership;
use crate::membership::RaftMembershipExt;
use crate::metrics::HeartbeatMetrics;
use crate::metrics::MembershipMetrics;
use crate::metrics::MetricsRecorder;
use crate::metrics::RaftDataMetrics;
use crate::metrics::RaftMetrics;
use crate::metrics::RaftServerMetrics;
use crate::metrics::ReplicationMetrics;
use crate::metrics::SerdeInstant;
use crate::network::NetSnapshot;
use crate::network::NetTransferLeader;
use crate::network::NetVote;
use crate::network::RPCOption;
use crate::network::RPCTypes;
use crate::network::RaftNetworkFactory;
use crate::progress::VecProgressEntry;
use crate::progress::inflight_id::InflightId;
use crate::progress::stream_id::StreamId;
use crate::proposer::Leader;
use crate::proposer::SendStamp;
use crate::proposer::WriteQuorumSet;
use crate::raft::AppendEntriesRequest;
use crate::raft::ClientWriteResult;
use crate::raft::LogSegment;
use crate::raft::Precondition;
use crate::raft::VoteRequest;
use crate::raft::VoteResponse;
use crate::raft::linearizable_read::LinearizerOption;
use crate::raft::linearizable_read::lease_read_state::LeaseReadState;
use crate::raft::message::TransferLeaderRequest;
use crate::raft::responder::Responder;
use crate::raft::responder::core_responder::CoreResponder;
use crate::raft_state::LogStateReader;
use crate::raft_state::io_state::io_id::IOId;
use crate::raft_state::io_state::log_io_id::LogIOId;
use crate::replication::ReplicationCore;
use crate::replication::ReplicationSessionId;
use crate::replication::event_watcher::EventWatcher;
use crate::replication::replicate::Replicate;
use crate::replication::replication_context::ReplicationContext;
use crate::replication::replication_handle::ReplicationHandle;
use crate::replication::snapshot_transmitter::SnapshotTransmitter;
use crate::runtime::RaftRuntime;
use crate::storage::IOCompletionKind;
use crate::storage::IOCompletionReceiver;
use crate::storage::IOCompletionSender;
use crate::storage::IOCompletions;
use crate::storage::IOFlushed;
use crate::storage::RaftLogReaderExt;
use crate::storage::RaftLogStorage;
use crate::storage::RaftStateMachine;
use crate::type_config::TypeConfigExt;
use crate::type_config::alias::AsyncRuntimeOf;
use crate::type_config::alias::BatchOf;
use crate::type_config::alias::ChangeMembershipErrorOf;
use crate::type_config::alias::CommittedLeaderIdOf;
use crate::type_config::alias::CommittedVoteOf;
use crate::type_config::alias::EntryOf;
use crate::type_config::alias::InstantOf;
use crate::type_config::alias::LogIdOf;
use crate::type_config::alias::MembershipEditOf;
use crate::type_config::alias::MembershipStateOf;
use crate::type_config::alias::MpscReceiverOf;
use crate::type_config::alias::MpscSenderOf;
use crate::type_config::alias::MutexOf;
use crate::type_config::alias::PayloadOf;
use crate::type_config::alias::VoteOf;
use crate::type_config::alias::WatchReceiverOf;
use crate::type_config::alias::WatchSenderOf;
use crate::type_config::async_runtime::mpsc::MpscSender;
use crate::vote::RaftLeaderId;
use crate::vote::RaftVote;
use crate::vote::raft_vote::RaftVoteExt;

/// The result of applying log entries to state machine.
#[derive(PartialEq, Eq)]
pub(crate) struct ApplyResult<C: RaftTypeConfig> {
    pub(crate) since: u64,
    pub(crate) end: u64,
    pub(crate) last_applied: LogIdOf<C>,
}

impl<C: RaftTypeConfig> Debug for ApplyResult<C> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("ApplyResult")
            .field("since", &self.since)
            .field("end", &self.end)
            .field("last_applied", &self.last_applied)
            .finish()
    }
}

impl<C: RaftTypeConfig> fmt::Display for ApplyResult<C> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(
            f,
            "ApplyResult([{}, {}), last_applied={})",
            self.since, self.end, self.last_applied,
        )
    }
}

fn apply_membership_to_payload<C>(
    membership_state: &MembershipStateOf<C>,
    changes: MembershipEditOf<C>,
    retain: bool,
    payloads: MembershipPayloads<C>,
    validate: impl FnOnce(&C::Membership) -> Result<(), ChangeMembershipErrorOf<C>>,
) -> Result<C::Payload, ChangeMembershipErrorOf<C>>
where
    C: RaftTypeConfig,
{
    let (membership, target) = membership_state.next_membership(changes, retain)?;
    validate(&membership)?;
    let payload = payloads.select(membership, target);
    Ok(payload)
}

/// The core type implementing the Raft protocol.
pub struct RaftCore<C, NF, LS, SM>
where
    C: RaftTypeConfig,
    NF: RaftNetworkFactory<C>,
    NF::Network: NetSnapshot<C, SnapshotData = SM::SnapshotData>,
    LS: RaftLogStorage<C>,
    SM: RaftStateMachine<C>,
{
    /// This node's ID.
    pub(crate) id: C::NodeId,

    /// This node's runtime config.
    pub(crate) config: Arc<Config>,

    pub(crate) runtime_config: Arc<RuntimeConfig>,

    /// Additional state that does not directly affect the consensus.
    pub(crate) core_state: CoreState<C>,

    /// The `RaftNetworkFactory` implementation.
    pub(crate) network_factory: Arc<MutexOf<C, NF>>,

    /// The [`RaftLogStorage`] implementation.
    pub(crate) log_store: LS,

    /// A controlling handle to the [`RaftStateMachine`] worker.
    ///
    /// [`RaftStateMachine`]: `crate::storage::RaftStateMachine`
    pub(crate) sm_handle: sm::handle::Handle<C, SM>,

    pub(crate) engine: Engine<C, SM>,

    /// Owns the published lease-read state and invalidates it when the core is dropped.
    pub(crate) lease_read_state_publisher: LeaseReadStatePublisher<C>,

    /// Responders to send result back to client when logs are applied.
    pub(crate) client_responders: ClientResponderQueue<CoreResponder<C>>,

    /// Linearizable reads waiting for the quorum acknowledgement clock to exceed their thresholds.
    pub(crate) pending_reads: PendingReadQueue<C>,

    /// Wakes this core when a pending linearizable read reaches its deadline.
    pub(crate) pending_read_deadline_notifier: DeadlineNotifier<C>,

    /// Wakes this core when its election may be due.
    ///
    /// Only [`Self::refresh_election_deadline`] sets its deadline, and only a campaigner with
    /// `enable_elect` on gets one.
    pub(crate) election_deadline_notifier: DeadlineNotifier<C>,

    /// Wakes this core with a [`Notification::Tick`] when a leader's next heartbeat is due.
    ///
    /// Only [`Self::refresh_heartbeat_deadline`] sets its deadline, and only a leader with
    /// `enable_tick` and `enable_heartbeat` on gets one.
    pub(crate) heartbeat_deadline_notifier: DeadlineNotifier<C>,

    /// A mapping of node IDs the replication state of the target node.
    pub(crate) replications: BTreeMap<C::NodeId, ReplicationHandle<C>>,

    /// The lingering replications: the replication streams that this node closed and whose tasks
    /// may still read the log.
    ///
    /// A closed task finishes the read it is running and then reads nothing more, which it reports
    /// with [`Notification::ReplicationStopped`] before it lets the transport finish the requests
    /// in flight. Its join reports it again once the task has returned, for a task that returned
    /// or panicked without reporting it. Until the list is empty, a [`Command::PurgeLog`] waits, as
    /// it waits for the snapshot that covers the logs to purge, so that a task never reads a log
    /// that the purge removed. The list does not belong to the leader's state: a node that stops
    /// leading drops that state before it closes its streams, and their tasks may still read when
    /// it purges as a follower.
    pub(crate) lingering_replications: Vec<StreamId>,

    pub(crate) heartbeat_handle: HeartbeatWorkersHandle<C>,

    #[allow(dead_code)]
    pub(crate) tx_api: MpscSenderOf<C, RaftMsg<C>>,
    /// Client writes and protocol requests; consecutive client writes merge into one batch.
    pub(crate) rx_api: BatchingReceiver<AsyncRuntimeOf<C>, RaftMsg<C>>,

    /// A self-held keepalive sender for the dedicated install-snapshot channel.
    ///
    /// Mirrors [`Self::tx_api`]: it keeps `rx_install_snapshot` open after the application drops
    /// its last `Raft` handle, so the core shuts down only via `rx_control` instead of
    /// truncating an in-flight `stream_append`.
    #[allow(dead_code)]
    pub(crate) tx_install_snapshot: MpscSenderOf<C, Box<InstallFullSnapshotRequest<C, SM>>>,

    /// Receiver of the dedicated channel that delivers a full snapshot to install.
    ///
    /// The snapshot data type is defined by the state machine, thus it does not go through
    /// `rx_api`, which is independent of the state machine type.
    pub(crate) rx_install_snapshot: MpscReceiverOf<C, Box<InstallFullSnapshotRequest<C, SM>>>,

    /// The control channel from the `Raft` handles.
    ///
    /// A send only wakes this core up, so that it reads the switches in [`Self::runtime_config`]
    /// again; unseen sends merge into one, and none of them carries data that could be lost.
    /// Closing the channel, by [`Raft::shutdown`] or by dropping every `Raft` handle, stops it.
    ///
    /// [`Raft::shutdown`]: crate::Raft::shutdown
    pub(crate) rx_control: WatchReceiverOf<C, ()>,

    /// Shared notification channel and buffered self-notifications.
    pub(crate) notifications: NotificationChannel<C>,

    /// Sender for local I/O completions and the first storage error.
    ///
    /// RaftCore reads this watch through [`Self::local_io_completion_rx`] and handles its value
    /// in [`Self::handle_io_completed`].
    pub(crate) local_io_completion_tx: IOCompletionSender<C>,

    /// The latest local I/O completions. `RaftCore` waits on this watch beside `notifications`
    /// in its main loop, and reads it once per pass in [`Self::process_notification`]; see
    /// [`Self::handle_io_completed`].
    pub(crate) local_io_completion_rx: IOCompletionReceiver<C>,

    /// The watch channels that broadcast I/O and commit progress to replication tasks.
    pub(crate) io_broadcast: IoBroadcast<C>,

    /// Publishes the Leader's quorum-loss quiet periods to the replication tasks, which keep them
    /// as heartbeats do.
    pub(crate) quorum_loss_probe_tx: WatchSenderOf<C, Option<QuorumLossProbe<InstantOf<C>>>>,

    /// The watch channels that publish this node's state for observers.
    pub(crate) metrics: MetricsChannels<C>,

    /// Runtime statistics for Raft operations.
    ///
    /// Owned directly by RaftCore for lock-free access to most stats.
    /// Only `replicate_batch` is shared with replication tasks via `shared_replicate_batch`.
    pub(crate) runtime_stats: RuntimeStats<C>,

    /// Shared histogram for replication batch sizes.
    ///
    /// This is the only stats field that needs to be shared with replication tasks.
    /// All other stats are updated only by RaftCore.
    pub(crate) shared_replicate_batch: SharedReplicateBatch,

    /// External metrics recorder for exporting metrics to custom backends.
    ///
    /// Defaults to `None`. Applications can install a custom recorder
    /// via [`Raft::set_metrics_recorder`] to collect metrics.
    ///
    /// [`Raft::set_metrics_recorder`]: crate::Raft::set_metrics_recorder
    pub(crate) metrics_recorder: Option<Arc<dyn MetricsRecorder>>,

    pub(crate) span: Span,
}

/// Selects whether [`RaftCore::spawn_parallel_vote_requests`] sends real Vote or Pre-Vote RPCs.
#[derive(Clone, Copy)]
enum VoteRequestKind {
    Vote,
    PreVote,
}

impl VoteRequestKind {
    /// Lowercase label used in log messages: `"vote"` or `"pre-vote"`.
    fn as_str(self) -> &'static str {
        match self {
            VoteRequestKind::Vote => "vote",
            VoteRequestKind::PreVote => "pre-vote",
        }
    }

    /// The RPC that a [`Timeout`] of this request names.
    fn rpc_type(self) -> RPCTypes {
        match self {
            VoteRequestKind::Vote => RPCTypes::Vote,
            VoteRequestKind::PreVote => RPCTypes::PreVote,
        }
    }
}

impl<C, NF, LS, SM> RaftCore<C, NF, LS, SM>
where
    C: RaftTypeConfig,
    NF: RaftNetworkFactory<C>,
    NF::Network: NetSnapshot<C, SnapshotData = SM::SnapshotData>,
    LS: RaftLogStorage<C>,
    SM: RaftStateMachine<C>,
{
    /// The main loop of the Raft protocol.
    pub(crate) async fn main(mut self: Box<Self>) -> Result<Infallible, Fatal<C>> {
        let span = tracing::span!(parent: &self.span, Level::DEBUG, "main");
        let res = self.do_main().instrument(span).await;
        let err = match res.unwrap_err() {
            Fatal::StorageError(error) => Fatal::StorageError(self.local_io_completion_tx.fail(error)),
            other => other,
        };

        self.lease_read_state_publisher.clear();

        // Flush buffered metrics
        self.flush_metrics();

        match err {
            Fatal::Stopped => { /* Normal quit */ }
            _ => {
                tracing::error!("RaftCore::main error: {}", err);
            }
        }

        tracing::debug!("update metrics for shutdown");
        {
            let mut curr = self.metrics.all.borrow_watched().clone();
            curr.state = ServerState::Shutdown;
            curr.running_state = Err(err.clone());

            // The server metrics and the recorder report the server state too. Like
            // `report_metrics()`, send the full metrics last: `Wait` examines only them, so a
            // waiter that sees `Shutdown` there finds it in the other two as well.
            let server_sent = self.metrics.server.send_if_modified(|server| {
                if server.state == ServerState::Shutdown {
                    return false;
                }
                server.state = ServerState::Shutdown;
                true
            });
            if server_sent {
                self.runtime_stats.server_metrics_sends += 1;
            }
            if let Some(r) = &self.metrics_recorder {
                crate::metrics::forward_metrics(&curr, r.as_ref());
            }

            self.metrics.all.send(curr).ok();
        }

        tracing::info!("RaftCore shutdown complete");

        Err(err)
    }

    #[tracing::instrument(level = "trace", skip_all, fields(id=display(&self.id), cluster=%self.config.cluster_name
    ))]
    async fn do_main(&mut self) -> Result<Infallible, Fatal<C>> {
        tracing::debug!("raft node is initializing");

        self.observe_last_timestamp().await?;
        let enable_pre_vote = self.runtime_config.enable_pre_vote.load(Ordering::Relaxed);
        self.engine.startup(enable_pre_vote);
        // It may not finish running all the commands, if there is a command waiting for a callback.
        self.run_engine_commands().await?;

        // Initialize metrics.
        self.flush_metrics();

        self.runtime_loop().await
    }

    /// Raise the watermark from the snapshot and the last log entry before startup can stamp an
    /// entry.
    async fn observe_last_timestamp(&mut self) -> Result<(), StorageError<C>> {
        if let Some(timestamp) = self.engine.state.snapshot_meta.last_timestamp().cloned() {
            self.engine.state.observe_timestamp(&timestamp);
        }

        let Some(last_log_id) = self.engine.state.last_log_id() else {
            return Ok(());
        };
        let index = last_log_id.index();

        // A log purged up to its last entry holds no entry at `index`; the snapshot includes it.
        let mut log_reader = self.log_store.get_log_reader().await;
        if let Some(entry) = log_reader.try_get_log_entry(index).await? {
            self.engine.state.observe_timestamp(&entry.timestamp);
        }
        Ok(())
    }

    fn ensure_preconditions_satisfied(
        &self,
        preconditions: BatchOf<C, Precondition<C>>,
    ) -> Result<(), PreconditionFailed<C>> {
        for c in preconditions {
            c.ensure_satisfied(&self.engine.state)?;
        }

        Ok(())
    }

    /// Handle `is_leader` requests.
    ///
    /// Send heartbeat to all voters. We respond once we have
    /// a quorum of agreement.
    ///
    /// Why:
    /// To ensure linearizability, a read request proposed at time `T1` confirms this node's
    /// leadership to guarantee that all the committed entries proposed before `T1` are present in
    /// this node.
    ///
    /// Both the fast path and the queue require `now < acked + age`; an acknowledgement at the
    /// exact threshold is not fresh enough. The queue also accepts an acknowledgement at the
    /// threshold time when it is for a heartbeat round started after the read arrived; see
    /// [`SendStamp`].
    ///
    /// Broadcasting a heartbeat per read does not amplify RPCs: heartbeat events reach each target
    /// through a watch channel, so a burst coalesces to the latest event, and a heartbeat sent
    /// later also satisfies the thresholds of the reads queued before it.
    #[tracing::instrument(level = "trace", skip(self, tx))]
    pub(super) fn handle_get_linearizer(&mut self, linearizer_option: LinearizerOption, tx: ClientReadTx<C>) {
        // Setup sentinel values to track when we've received majority confirmation of leadership.

        let now = C::now();
        let leader_lease = self.engine.config.timer_config.leader_lease;
        let max_quorum_ack_age = linearizer_option.effective_max_quorum_ack_age(leader_lease);
        // The no-op barrier is safe only while followers apply no further than this leader, which
        // `enable_relaxed_read` guarantees. Without it, serve the standard barrier.
        let relaxed = linearizer_option.relaxed && self.config.get_enable_relaxed_read();

        let mut lh = match self.ensure_leader_handler() {
            Ok(leading_handler) => leading_handler,
            Err(forward) => {
                tx.send(Err(forward.into())).ok();
                return;
            }
        };

        let linearizer = lh.get_linearizer().with_relaxed(relaxed);

        if lh.leader.is_self_quorum() {
            tx.send(Ok(linearizer)).ok();
            return;
        }

        let last_quorum_acked_at = lh.leader.last_quorum_acked_time();

        // This comparison must remain strict. A zero `max_quorum_ack_age` selects ReadIndex,
        // which requires a fresh heartbeat round to be acknowledged by a quorum. It must not reuse
        // a recorded acknowledgement, even when its timestamp equals `now`; using `<=` would take
        // this fast path and skip the new quorum confirmation.
        if last_quorum_acked_at.is_some_and(|last_quorum_acked_at| now < last_quorum_acked_at + max_quorum_ack_age) {
            tx.send(Ok(linearizer)).ok();
            return;
        }

        // A heartbeat broadcast after this read has a higher round, so its acknowledgement exceeds
        // this threshold even if the clock has not moved since `now`.
        let heartbeat_round = lh.leader.heartbeat_round();
        let min_quorum_acked_at = SendStamp::new(now - max_quorum_ack_age, heartbeat_round);
        let wait_timeout = linearizer_option.effective_wait_timeout(leader_lease);

        // A read that will not wait cannot benefit from a newer quorum acknowledgement.
        if wait_timeout.is_zero() {
            let quorum_not_enough = lh.leader.clock_quorum_not_enough(min_quorum_acked_at);
            let err = LinearizableReadError::QuorumNotEnough(quorum_not_enough);
            tx.send(Err(err)).ok();
            return;
        }

        if linearizer_option.heartbeat_if_quorum_ack_stale {
            lh.send_heartbeat(true);
        }

        // A wait that ends beyond the clock's range never elapses, and `+` would panic on it.
        // Such a read gets no deadline: a qualifying acknowledgement or the loss of leadership
        // answers it.
        let deadline = now.checked_add(wait_timeout);
        let pending_read = PendingRead::new(deadline, linearizer, tx);
        self.pending_reads.push(min_quorum_acked_at, pending_read);
        self.reschedule_pending_read_check();
    }

    /// Submit change-membership by writing a Membership log entry.
    ///
    /// If `retain` is `true`, removed `voter` will becomes `learner`. Otherwise they will
    /// be just removed.
    ///
    /// Changing membership includes changing voters config or adding/removing learners:
    ///
    /// - To change voters config, it will build a new **joint** config. If it already a joint
    ///   config, it returns the final uniform config.
    /// - Adding a learner does not affect election, thus it does not need to enter joint consensus.
    ///   But it still has to wait for the previous membership to commit. Otherwise a second
    ///   proposed membership implies the previous one is committed.
    #[tracing::instrument(level = "debug", skip(self, payloads, tx, preconditions))]
    pub(super) fn change_membership(
        &mut self,
        changes: MembershipEditOf<C>,
        retain: bool,
        preconditions: BatchOf<C, Precondition<C>>,
        payloads: MembershipPayloads<C>,
        tx: ProgressResponder<C, ClientWriteResult<C>>,
    ) {
        let lh = match self.ensure_writable_leader_handler() {
            Ok(lh) => lh,
            Err(e) => {
                tx.on_complete(Err(ClientWriteError::ForwardToLeader(e)));
                return;
            }
        };

        // Report the barrier after the preconditions, in the same order as `append_membership()`.
        let leader_log_committed = Self::ensure_leader_log_committed(lh.state, lh.leader);

        if let Err(e) = self.ensure_preconditions_satisfied(preconditions) {
            tx.on_complete(Err(e.into()));
            return;
        }

        if let Err(e) = leader_log_committed {
            tx.on_complete(Err(ClientWriteError::ChangeMembershipError(e.into())));
            return;
        }

        let res = apply_membership_to_payload::<C>(
            &self.engine.state.membership_state,
            changes,
            retain,
            payloads,
            |membership| self.ensure_voter_promotion(membership),
        );
        let payload = match res {
            Ok(x) => x,
            Err(e) => {
                tx.on_complete(Err(ClientWriteError::ChangeMembershipError(e)));
                return;
            }
        };

        self.write_entries(
            Batch::of([payload]),
            Batch::of([Some(CoreResponder::Progress(tx))]),
            None,
            #[cfg(feature = "runtime-stats")]
            C::now(),
        );
    }

    /// Append a caller-built membership as one log entry, with no intermediate joint membership.
    ///
    /// `payload` already carries the proposed membership, bound by
    /// [`RaftPayload::with_membership()`]. That payload is the only source of truth here: the
    /// membership this method validates is read back out of it, and the entry written to the log
    /// is that same payload.
    ///
    /// [`RaftPayload::with_membership()`]: crate::entry::RaftPayload::with_membership
    #[tracing::instrument(level = "debug", skip(self, payload, tx, preconditions))]
    pub(super) fn append_membership(
        &mut self,
        payload: C::Payload,
        preconditions: BatchOf<C, Precondition<C>>,
        tx: ProgressResponder<C, ClientWriteResult<C>>,
    ) {
        let lh = match self.ensure_writable_leader_handler() {
            Ok(lh) => lh,
            Err(forward) => {
                tx.on_complete(Err(ClientWriteError::ForwardToLeader(forward)));
                return;
            }
        };

        // Read the barrier while the leader handler is still borrowed, but report it only after
        // the preconditions: every `Precondition` is checked before anything else is validated,
        // so a caller holding a stale membership log id learns that instead of being told to
        // retry.
        let leader_log_committed = Self::ensure_leader_log_committed(lh.state, lh.leader);

        if let Err(e) = self.ensure_preconditions_satisfied(preconditions) {
            tx.on_complete(Err(e.into()));
            return;
        }

        if let Err(e) = leader_log_committed {
            tx.on_complete(Err(ClientWriteError::ChangeMembershipError(e.into())));
            return;
        }

        // Safe unwrap(): the caller bound `membership` into this payload with
        // `RaftPayload::with_membership()`, whose contract is that `get_membership()` returns it.
        let membership = payload.get_membership().unwrap();

        let membership_state = &self.engine.state.membership_state;
        let validated = membership_state
            .validate_append_membership::<C::ErrorSource>(&membership)
            .and_then(|()| self.ensure_voter_promotion(&membership));
        if let Err(e) = validated {
            tx.on_complete(Err(ClientWriteError::ChangeMembershipError(e)));
            return;
        }

        self.write_entries(
            Batch::of([payload]),
            Batch::of([Some(CoreResponder::Progress(tx))]),
            None,
            #[cfg(feature = "runtime-stats")]
            C::now(),
        );
    }

    /// Check new quorum roles against live progress before appending a membership.
    ///
    /// Both callers have already checked leadership and that the effective membership is
    /// committed. Compare roles with that membership so removals and joint finalization do not
    /// recheck voters. There is no await between this check and the append.
    fn ensure_voter_promotion(&self, proposed: &C::Membership) -> Result<(), ChangeMembershipErrorOf<C>> {
        if self.config.allow_unvalidated_voters {
            return Ok(());
        }

        let leader = self.engine.leader.as_ref().expect("membership proposals require a leader");
        let state = &self.engine.state;
        let current = state.membership_state.effective_membership();
        let membership_index = state.membership_state.effective_log_id().index();
        let lag_limit = self.config.replication_lag_threshold;
        let lag_floor = state.last_log_id().index().map(|index| index.saturating_sub(lag_limit));
        let required_index = membership_index.max(lag_floor).unwrap_or(0);
        let max_age = self.engine.config.timer_config.leader_lease;
        let now = C::now();

        for node_id in proposed.voter_ids() {
            let next = proposed.get_node(&node_id).expect("proposed voters have metadata");
            let Some(previous) = current.get_node(&node_id) else {
                return Err(VoterPromotionError::NotAdmitted { node_id }.into());
            };
            let adds_read = next.is_read_voter && !previous.is_read_voter;
            let adds_write = next.is_write_voter && !previous.is_write_voter;
            if !adds_read && !adds_write {
                continue;
            }
            if next.node != previous.node {
                return Err(NodeMetadataChanged { node_id }.into());
            }
            if node_id == self.id {
                continue;
            }

            let ack = leader.clock_progress.try_get(&node_id).and_then(|entry| entry.val);
            if !ack.is_some_and(|stamp| now.saturating_duration_since(stamp.time) < max_age) {
                return Err(VoterPromotionError::NotReachable { node_id }.into());
            }

            // Matching the current membership also rules out progress from before a change to
            // this learner's metadata, even when the leader kept that progress on stream rebuild.
            let matched_index = leader.progress.try_get(&node_id).and_then(|entry| entry.matching.as_ref()).index();
            if matched_index < Some(required_index) {
                return Err(VoterPromotionError::NotCaughtUp {
                    node_id,
                    matched_index,
                    required_index,
                }
                .into());
            }
        }

        Ok(())
    }

    /// Ensure the leader has committed a log entry proposed in its own term.
    ///
    /// Every membership change needs this barrier. Without it, two configurations proposed in
    /// different terms from the same committed parent can both become committed, even when their
    /// quorums do not intersect. See [`UncommittedLeaderLog`] for a run that loses a committed
    /// membership this way.
    ///
    /// A valid lease does not imply the barrier. The lease reads the quorum acknowledgement clock,
    /// which the heartbeat worker advances even when a follower reports a log conflict, so the
    /// lease proves a quorum still sees this leader but not that a quorum stored the blank log.
    ///
    /// [`Raft::change_membership()`] needs the barrier too. Every quorum of each of its proposals
    /// intersects every quorum of the parent, but two proposals from one parent may have disjoint
    /// quorums: from the committed joint `[c0, c1]`, one leader may propose `[c0]` and a later
    /// leader `[c1]`.
    ///
    /// [`Raft::change_membership()`]: crate::raft::Raft::change_membership
    fn ensure_leader_log_committed(
        state: &RaftState<C>,
        leader: &Leader<C, WriteQuorumSet<C>>,
    ) -> Result<(), UncommittedLeaderLog<CommittedLeaderIdOf<C>>> {
        let noop_log_id = leader.noop_log_id();
        let cluster_committed = state.cluster_committed();

        if cluster_committed >= Some(noop_log_id) {
            return Ok(());
        }

        Err(UncommittedLeaderLog {
            committed: cluster_committed.cloned(),
            leader_log_id: noop_log_id.clone(),
        })
    }

    /// Ensure this node is the leader and is not transferring leadership.
    ///
    /// Returns `Err(ForwardToLeader)` if:
    /// - This node is not the leader
    /// - The leader is transferring leadership to another node
    fn ensure_leader_handler(&mut self) -> Result<LeaderHandler<'_, C, SM>, ForwardToLeader<C>> {
        let lh = self.engine.try_leader_handler()?;

        // If the leader is transferring leadership, forward requests to the new leader.
        if let Some(to) = lh.leader.get_transfer_to() {
            let forward = lh.state.new_forward_to_leader(to.clone());
            return Err(forward.with_reason(ForwardReason::LeadershipTransfer));
        }

        Ok(lh)
    }

    /// Refreshes the coherent snapshot before read-relevant effects leave the core.
    ///
    /// Command batches publish engine changes before exposing their effects. Notification handlers
    /// also publish because notifications can change engine state while a command is awaiting I/O.
    fn publish_lease_read_state(&mut self) {
        let enabled = self.config.get_enable_local_lease_read();
        if !enabled {
            return;
        }
        let state = self.build_lease_read_state();
        self.lease_read_state_publisher.publish(state);
    }

    fn build_lease_read_state(&mut self) -> Option<LeaseReadState<C>> {
        self.engine.leader.as_ref()?;
        let lh = self.ensure_leader_handler().ok()?;
        // Unlike `handle_get_linearizer()`, also require the vote lease. Besides
        // `LeaderHandler::transfer_leader()`, which sets `transfer_to` as well, only a
        // `HandleTransferLeader` for this leader's own vote disables it. This check keeps the cache
        // closed after that until the vote changes, while core reads continue.
        let (_, _, lease_enabled) = lh.state.vote.lease_info();
        if !lease_enabled {
            return None;
        }
        let self_quorum = lh.leader.is_self_quorum();
        let quorum_acked_at = if self_quorum {
            None
        } else {
            lh.leader.last_quorum_acked_time()
        };
        let state = LeaseReadState {
            leader_vote: lh.leader.committed_vote_ref().clone(),
            noop_log_id: lh.leader.noop_log_id().clone(),
            committed: lh.state.local_committed().cloned(),
            quorum_acked_at,
            leader_lease: lh.config.timer_config.leader_lease,
            self_quorum,
        };
        Some(state)
    }

    /// Ensure this node has a valid leader lease and may accept new writes.
    fn ensure_writable_leader_handler(&mut self) -> Result<LeaderHandler<'_, C, SM>, ForwardToLeader<C>> {
        let lh = self.ensure_leader_handler()?;

        if !lh.is_lease_valid() {
            return Err(ForwardToLeader::empty().with_reason(ForwardReason::LeaseExpired));
        }

        Ok(lh)
    }

    /// Write log entries to the cluster through raft protocol.
    ///
    /// I.e.: append the log entries to local store, forward them to a quorum(including the
    /// leader), waiting for them to be committed and applied.
    ///
    /// `precondition` is checked against the leader's state right before the entries are
    /// appended, after this node is known to accept writes. If it does not hold, every responder
    /// receives [`ClientWriteError::PreconditionFailed`] and nothing is appended.
    ///
    /// Returns the log IDs assigned to the entries, or `None` if the entries could not be
    /// written (e.g., this node is not the leader).
    ///
    /// The result of applying each entry to state machine is sent to its corresponding responder,
    /// if provided. The calling side may not receive a result if raft is shut down.
    ///
    /// The responder is either Responder type of [`RaftTypeConfig::Responder`]
    /// (application-defined) or [`ProgressResponder`] (general-purpose); the former is for
    /// application-defined entries like user data, the latter is for membership configuration
    /// changes.
    #[tracing::instrument(level = "debug", skip_all, fields(id = display(&self.id)))]
    pub fn write_entries(
        &mut self,
        payloads: BatchOf<C, PayloadOf<C>>,
        responders: BatchOf<C, Option<CoreResponder<C>>>,
        precondition: Option<Precondition<C>>,
        #[cfg(feature = "runtime-stats")] proposed_at: InstantOf<C>,
    ) -> Option<LeaderLogIds<CommittedLeaderIdOf<C>>> {
        debug_assert_eq!(
            payloads.len(),
            responders.len(),
            "payloads and responders must have same length"
        );

        tracing::debug!("write {} entries", payloads.len());

        let mut lh = match self.ensure_writable_leader_handler() {
            Ok(lh) => lh,
            Err(forward_err) => {
                let err = ClientWriteError::ForwardToLeader(forward_err);
                for tx in responders.into_iter().flatten() {
                    tx.on_complete(Err(err.clone()))
                }
                return None;
            }
        };

        if let Some(precondition) = precondition
            && let Err(e) = precondition.ensure_satisfied(lh.state)
        {
            let err = ClientWriteError::PreconditionFailed(e);
            for tx in responders.into_iter().flatten() {
                tx.on_complete(Err(err.clone()))
            }
            return None;
        }

        let entry_count = payloads.len() as u64;
        let log_ids = lh.leader_append_entries(payloads)?;

        #[cfg(feature = "runtime-stats")]
        {
            let right = log_ids.last_ref().index() + 1;
            self.runtime_stats.record_log_stage(Stage::Proposed, right, proposed_at);
            self.runtime_stats.record_log_stage_now(Stage::Received, right);
        }

        // Record write batch size to external metrics recorder
        if let Some(r) = &self.metrics_recorder {
            r.record_write_batch(entry_count);
        }

        for (log_id, resp_tx) in log_ids.clone().into_iter().zip(responders) {
            if let Some(tx) = resp_tx {
                let index = log_id.index();
                tracing::debug!("write entries: push tx to responders, log_id: {}", log_id);
                self.client_responders.push(index, tx);
            }
        }

        Some(log_ids)
    }

    /// Send a heartbeat message to every follower/learners.
    #[tracing::instrument(level = "debug", skip_all, fields(id = display(&self.id)))]
    pub(crate) fn send_heartbeat(&mut self, emitter: impl fmt::Display) -> bool {
        tracing::debug!("send heartbeat, now: {}", C::now().display());

        let Some(mut lh) = self.engine.try_leader_handler().ok() else {
            tracing::debug!(
                "{} failed to send heartbeat, not a Leader: now: {}",
                emitter,
                C::now().display()
            );
            return false;
        };

        if lh.leader.get_transfer_to().is_some() {
            tracing::debug!(
                "{} is transferring leadership, skip sending heartbeat: now: {}",
                emitter,
                C::now().display()
            );
            return false;
        }

        if !lh.send_heartbeat(false) {
            return false;
        }

        // Record heartbeat to external metrics recorder
        if let Some(r) = &self.metrics_recorder {
            r.increment_heartbeat();
        }

        tracing::debug!("{} triggered sending heartbeat", emitter);
        true
    }

    #[tracing::instrument(level = "debug", skip_all)]
    pub fn flush_metrics(&mut self) {
        let io_state = self.engine.state.io_state();
        self.metrics.progress.send_log_progress(io_state.log_progress.flushed().cloned());
        self.metrics.progress.send_commit_progress(io_state.apply_progress.accepted().cloned());
        self.metrics.progress.send_apply_progress(io_state.apply_progress.flushed().cloned());
        self.metrics.progress.send_snapshot_progress(io_state.snapshot.flushed().cloned());

        let (replication, heartbeat) = if let Some(leader) = self.engine.leader.as_ref() {
            let replication_prog = &leader.progress;
            let replication = Some(replication_prog.collect_mapped(|item| item.id_progress_owned()));

            let clock_prog = &leader.clock_progress;
            let heartbeat = Some(clock_prog.collect_mapped(|item| {
                let sending_time = item.val.map(|stamp| stamp.time);
                (item.id.clone(), sending_time.map(SerdeInstant::new))
            }));

            (replication, heartbeat)
        } else {
            (None, None)
        };

        self.report_metrics(replication, heartbeat);
    }

    /// Report a metrics payload on the current state of the Raft node.
    #[tracing::instrument(level = "debug", skip_all)]
    pub(crate) fn report_metrics(
        &mut self,
        replication: Option<ReplicationMetrics<C>>,
        heartbeat: Option<HeartbeatMetrics<C>>,
    ) {
        let last_quorum_acked = self.last_quorum_acked_time();
        let is_self_quorum = self.engine.leader.as_ref().is_some_and(|leader| leader.is_self_quorum());
        let millis_since_quorum_ack = if is_self_quorum {
            Some(0)
        } else {
            last_quorum_acked.map(|t| t.elapsed().as_millis() as u64)
        };

        let st = &self.engine.state;

        // Get the last flushed vote, or use initial vote (term=0, node_id=self.id)
        // if no IO has been flushed yet (e.g., during startup).
        let vote = st
            .log_progress()
            .flushed()
            .map(|io_id| io_id.to_app_vote())
            .unwrap_or_else(|| VoteOf::<C>::new_with_default_term(self.id.clone()));

        #[allow(deprecated)]
        let data_metrics = RaftDataMetrics {
            last_log: st.last_log_id().cloned(),
            local_committed: st.local_committed().cloned(),
            committed: st.local_committed().cloned(),
            cluster_committed: st.cluster_committed().cloned(),
            last_applied: st.io_applied().cloned(),
            snapshot: st.io_snapshot_last_log_id().cloned(),
            purged: st.io_purged().cloned(),

            #[cfg(feature = "metrics-logids")]
            log_id_list: st.log_ids.clone(),

            millis_since_quorum_ack,
            last_quorum_acked: last_quorum_acked.map(SerdeInstant::new),
            last_leader_contact: st.last_leader_contact().map(SerdeInstant::new),
            replication,
            heartbeat,
        };

        let membership = MembershipMetrics {
            last: st.membership_state.shared_effective(),
            committed: st.membership_state.shared_committed(),
        };
        let (membership_config, committed_membership_config) = self.metrics.legacy_membership_configs(&membership);
        #[allow(deprecated)]
        let server_metrics = RaftServerMetrics::<C> {
            id: self.id.clone(),
            vote,
            state: st.server_state,
            current_leader: self.current_leader(),
            membership,
            membership_config,
            committed_membership_config,
        };

        // `RaftMetrics` is the union of the two above, plus the running state and the term.
        // It is assembled from them rather than re-read from the state, so that every field has
        // exactly one place where it is derived.
        #[allow(deprecated)]
        let m = RaftMetrics {
            running_state: Ok(()),
            id: server_metrics.id.clone(),

            // --- data ---
            current_term: st.vote_ref().term(),
            vote: server_metrics.vote.clone(),
            last_log_index: data_metrics.last_log.index(),
            local_committed: data_metrics.local_committed.clone(),
            committed: data_metrics.committed.clone(),
            cluster_committed: data_metrics.cluster_committed.clone(),
            last_applied: data_metrics.last_applied.clone(),
            snapshot: data_metrics.snapshot.clone(),
            purged: data_metrics.purged.clone(),

            #[cfg(feature = "metrics-logids")]
            log_id_list: data_metrics.log_id_list.clone(),

            // --- cluster ---
            state: server_metrics.state,
            current_leader: server_metrics.current_leader.clone(),
            millis_since_quorum_ack: data_metrics.millis_since_quorum_ack,
            last_quorum_acked: data_metrics.last_quorum_acked,
            last_leader_contact: data_metrics.last_leader_contact,
            membership: server_metrics.membership.clone(),
            membership_config: server_metrics.membership_config.clone(),
            committed_membership_config: server_metrics.committed_membership_config.clone(),
            heartbeat: data_metrics.heartbeat.clone(),

            // --- replication ---
            replication: data_metrics.replication.clone(),
        };

        // Record to external metrics recorder
        if let Some(r) = &self.metrics_recorder {
            crate::metrics::forward_metrics(&m, r.as_ref());
        }

        // Start to send metrics
        // `RaftMetrics` is sent last, because `Wait` only examines `RaftMetrics`
        // but not `RaftDataMetrics` and `RaftServerMetrics`.
        // Thus if `RaftMetrics` change is perceived, the other two should have been updated.

        let data_sent = self.metrics.data.send_if_modified(|metrics| {
            if data_metrics.ne(metrics) {
                *metrics = data_metrics.clone();
                return true;
            }
            false
        });
        if data_sent {
            self.runtime_stats.data_metrics_sends += 1;
        }

        let server_sent = self.metrics.server.send_if_modified(|metrics| {
            if server_metrics.ne(metrics) {
                *metrics = server_metrics.clone();
                return true;
            }
            false
        });
        if server_sent {
            self.runtime_stats.server_metrics_sends += 1;
        }

        tracing::debug!("report metrics: {}", m);
        self.runtime_stats.metrics_sends += 1;
        let res = self.metrics.all.send(m);

        if let Err(err) = res {
            tracing::error!("failed to report metrics, error: {}, id: {}", err, &self.id);
        }
    }

    /// Handle the admin command `initialize`.
    ///
    /// It is allowed to initialize only when this node has no log and its vote has the default
    /// term. See: [Conditions for initialization][precondition]
    ///
    /// [precondition]: crate::docs::cluster_control::cluster_formation#preconditions-for-initialization
    #[tracing::instrument(level = "debug", skip(self, tx))]
    pub(crate) fn handle_initialize(&mut self, membership: C::Membership, tx: ResultSender<C, (), InitializeError<C>>) {
        tracing::debug!("{}: membership: {}", func_name!(), membership);

        let res = self.engine.initialize(membership);

        let has_error = res.is_err();

        // If there is an error, respond at once.
        // Otherwise, wait for storage to flush the membership log.
        let condition = if has_error {
            None
        } else {
            // Wait for the initialization log to be flushed, not applied.
            //
            // Because committing a log entry requires a leader, the first leader may or may not be
            // able to established, for example, there are already other nodes in the cluster with
            // more logs.
            //
            // Thus, initialization should never wait for to apply of the initialization log.
            //
            // When adding new learners after initialization, we should not wait for the log to be
            // applied. But this introduces an issue, if the client send a change membership at once
            // after initialization, it may receive an UncommittedLeaderLog error:
            // `"UncommittedLeaderLog": { "committed": null, "leader_log_id": { "leader_id": {
            // "term": 1,             "node_id": 0 }, "index": 1 } }`

            // Wait for the generated IO to be flushed before respond.
            let accepted = self.engine.state.io_state().log_progress.accepted().cloned();
            accepted.map(|io_id| Condition::IOFlushed { io_id })
        };
        self.engine.output.push_command(Command::Respond {
            when: condition,
            resp: Respond::new(res, tx),
        });

        if !has_error {
            // With the new config, start to elect to become leader
            self.engine.elect();
        }
    }

    /// Trigger a snapshot building(log compaction) job if there is no pending building job.
    ///
    /// Returns `true` if a build was queued, `false` if one is already in progress and the request
    /// was dropped.
    #[tracing::instrument(level = "debug", skip(self))]
    pub(crate) fn trigger_snapshot(&mut self) -> bool {
        tracing::debug!("{}", func_name!());
        self.engine.snapshot_handler().trigger_snapshot()
    }

    /// Reset the backoff of the replication streams to `to`, or of every stream if `to` is empty.
    pub(crate) fn trigger_reset_backoff(&mut self, to: BatchOf<C, C::NodeId>) {
        if to.is_empty() {
            for repl_handle in self.replications.values() {
                repl_handle.reset_backoff();
            }
            return;
        }

        for node_id in to {
            if let Some(repl_handle) = self.replications.get(&node_id) {
                repl_handle.reset_backoff();
            }
        }
    }

    /// Trigger routine actions that need to be checked after processing messages.
    ///
    /// This is called in the main event loop after processing messages and running engine commands.
    /// It performs routine checks and triggers corresponding actions:
    /// - Snapshot building based on `SnapshotPolicy`
    /// - Initiate replication if the replication stream is idle (for leader)
    /// - Publish the leader's quorum-loss quiet periods to replication tasks
    ///
    /// Unlike tick-based triggers, this runs after every message batch, making it independent of
    /// the tick configuration and more responsive to state changes.
    #[tracing::instrument(level = "debug", skip(self))]
    pub(crate) fn trigger_routine_actions(&mut self) {
        // Check snapshot policy and trigger snapshot if needed
        if let Some(at) = self
            .config
            .snapshot_policy
            .should_snapshot(&self.engine.state, self.core_state.snapshot_tried_at.as_ref())
        {
            tracing::debug!("snapshot policy triggered at: {}", at);
            // Only record the attempt if a build was actually queued. A trigger dropped because a
            // build is already in flight must not advance `snapshot_tried_at`; otherwise the
            // phantom attempt suppresses `should_snapshot` and the snapshot never re-arms once the
            // in-flight build completes. See https://github.com/databendlabs/openraft/issues/1829
            if self.trigger_snapshot() {
                self.core_state.snapshot_tried_at = Some(at);
            }
        }

        // Keep replicating to a target if the replication stream to it is idle
        if let Ok(mut lh) = self.engine.try_leader_handler() {
            lh.replication_handler().initiate_replication();
        }

        let quorum_loss_probe = self.engine.try_leader_handler().ok().and_then(|lh| lh.quorum_loss_probe());
        self.quorum_loss_probe_tx.send_if_different(quorum_loss_probe);

        // Broadcast I/O progress so replication tasks can read submitted logs.
        if let Some(submitted) = self.engine.state.log_progress().submitted().cloned() {
            self.io_broadcast.submitted.send_if_greater(submitted);
        }

        self.process_pending_reads();
    }

    fn process_pending_reads(&mut self) {
        let now = C::now();
        let applied = self.engine.state.io_applied().cloned();

        let lh_res = self.engine.try_leader_handler();
        match lh_res {
            Ok(lh) => {
                // Quorum satisfaction takes precedence over a delayed timeout wake-up.
                let quorum_acked_at = lh.leader.last_quorum_acked_stamp();
                if let Some(quorum_acked_at) = quorum_acked_at {
                    self.pending_reads.drain_satisfied(quorum_acked_at, applied);
                }

                let leader = &*lh.leader;
                let make_error = |min_quorum_acked_at| {
                    let quorum_not_enough = leader.clock_quorum_not_enough(min_quorum_acked_at);
                    LinearizableReadError::QuorumNotEnough(quorum_not_enough)
                };

                self.pending_reads.drain_expired(now, make_error);
            }
            Err(forward) => {
                let err = LinearizableReadError::ForwardToLeader(forward);
                self.pending_reads.drain_all_with_error(err);
            }
        }

        self.reschedule_pending_read_check();
    }

    fn fail_pending_reads(&mut self) {
        let forward = self.engine.state.forward_to_leader();
        let err = LinearizableReadError::ForwardToLeader(forward);
        self.pending_reads.drain_all_with_error(err);
        self.reschedule_pending_read_check();
    }

    fn reschedule_pending_read_check(&mut self) {
        let deadline = self.pending_reads.earliest_deadline();
        let update = self.pending_read_deadline_notifier.set_deadline(deadline);
        if update.woke {
            self.runtime_stats.pending_read_rearm_wakes += 1;
        }
    }

    /// Return the current leader node ID based on the committed vote.
    ///
    /// In OpenRaft, a leader does not have to be a voter — it can be a learner
    /// or even a node outside the membership. Leadership is determined solely by
    /// a committed vote (i.e., a vote granted by a quorum), following Paxos
    /// semantics. Therefore, this method does not check voter or membership
    /// status.
    ///
    /// Currently, this situation arises when a membership change removes the
    /// leader from the voter set (or from the membership entirely). The leader
    /// continues to operate and commit logs until it steps down or a new leader
    /// is elected. In the future, OpenRaft will also allow a node that was never
    /// in the membership to become a leader.
    #[tracing::instrument(level = "debug", skip(self))]
    pub(crate) fn current_leader(&self) -> Option<C::NodeId> {
        tracing::debug!(
            "get current_leader: self_id: {}, vote: {}",
            self.id,
            self.engine.state.vote_ref()
        );

        let vote = self.engine.state.vote_ref();

        if !vote.is_committed() {
            return None;
        }

        Some(vote.to_leader_id().node_id().clone())
    }

    /// Return the send time of the greatest RPC stamp that a write quorum has accepted.
    ///
    /// It is the time at which this leader sent the RPC, not the time at which a reply arrived,
    /// so a delayed reply yields the earlier send time. This leader counts toward the quorum when
    /// it is a voter: its own entry starts at the time its leader state was built, and rises to
    /// the stamp of each RPC that a node acknowledges. A leader that alone forms a write quorum
    /// therefore has a time without any reply from a follower. See [`Leader::clock_progress`].
    ///
    /// Returns `None` if this node has no leader state, or if no write quorum has accepted a
    /// stamp yet.
    fn last_quorum_acked_time(&self) -> Option<InstantOf<C>> {
        let leading = self.engine.leader.as_ref();
        leading.and_then(|l| l.last_quorum_acked_time())
    }

    pub(crate) fn get_leader_node(&self, leader_id: Option<C::NodeId>) -> Option<C::Node> {
        let leader_id = leader_id?;

        let membership = self.engine.state.membership_state.effective_membership();
        membership.get_node(&leader_id).map(|node| node.node.clone())
    }

    /// Apply log entries to the state machine, from the `first`(inclusive) to `last`(inclusive).
    #[tracing::instrument(level = "debug", skip_all)]
    pub(crate) async fn apply_to_state_machine(&mut self, first: LogIdOf<C>, last: LogIdOf<C>) -> Result<(), Fatal<C>> {
        tracing::debug!("{}: {}..={}", func_name!(), first, last);

        debug_assert!(
            first.index() <= last.index(),
            "first.index {} should <= last.index {}",
            first.index(),
            last.index()
        );

        #[cfg(debug_assertions)]
        if let Some(first_idx) = self.client_responders.first_index() {
            debug_assert!(
                first.index() <= first_idx,
                "first.index {} should <= client_resp_channels.first index {}",
                first.index(),
                first_idx,
            );
        }

        // Drain responders up to last.index
        let mut responders = self.client_responders.drain_upto(last.index());

        // Call on_commit on each responder
        for (index, responder) in responders.iter_mut() {
            let log_id = self.engine.state.get_log_id(*index).unwrap();
            responder.on_commit(log_id);
        }

        let cmd = sm::Command::apply(first, last, responders);
        self.send_sm_command(cmd).await
    }

    /// Spawn a new replication stream returning its replication state handle.
    #[tracing::instrument(level = "debug", skip(self))]
    #[allow(clippy::type_complexity)]
    pub(crate) async fn spawn_replication_stream(
        &mut self,
        leader_vote: CommittedVoteOf<C>,
        prog: &TargetProgress<C>,
    ) -> ReplicationHandle<C> {
        let network = {
            let mut factory = self.network_factory.lock().await;
            factory.new_client(prog.progress.id.clone(), &prog.target_node).await
        };

        let (replicate_tx, replicate_rx) = C::watch_channel(None);

        let event_watcher = self.new_event_watcher(replicate_rx);

        let (mut replication_handle, replication_context) = self.new_replication(leader_vote, prog, replicate_tx);

        let join_handle = ReplicationCore::<C, NF, LS>::spawn(
            replication_context,
            prog.progress.matching.clone(),
            network,
            self.log_store.get_log_reader().await,
            event_watcher,
            tracing::span!(parent: &self.span, Level::DEBUG, "replication", id=display(&self.id), target=display(&prog.progress.id)),
        );

        replication_handle.join_handle = Some(join_handle);

        replication_handle
    }

    fn new_replication(
        &self,
        leader_vote: CommittedVoteOf<C>,
        prog: &TargetProgress<C>,
        replicate_tx: WatchSenderOf<C, Option<Replicate<C>>>,
    ) -> (ReplicationHandle<C>, ReplicationContext<C>) {
        let stream_id = prog.progress.data.stream_id;
        let target = prog.progress.id.clone();
        let (context, cancel_tx) = self.new_replication_context(leader_vote, stream_id, target);

        let handle = ReplicationHandle::new(
            stream_id,
            prog.target_node.clone(),
            replicate_tx,
            cancel_tx,
            context.backoff_reset_tx.clone(),
        );

        (handle, context)
    }

    fn new_event_watcher(&self, replicate_rx: WatchReceiverOf<C, Option<Replicate<C>>>) -> EventWatcher<C> {
        EventWatcher {
            replicate_rx,
            committed_rx: self.io_broadcast.committed.subscribe(),
            io_accepted_rx: self.io_broadcast.accepted.subscribe(),
            io_submitted_rx: self.io_broadcast.submitted.subscribe(),
        }
    }

    /// Run ready engine commands and retry postponed commands.
    ///
    /// Flush notifications from ready responses before entering the command loop. This delivers
    /// a pending self-vote even when the command queue is empty. A blocked send can consume a
    /// notification during this flush or the command pass, so recheck for work before returning.
    #[tracing::instrument(level = "debug", skip_all)]
    pub(crate) async fn run_engine_commands(&mut self) -> Result<(), Fatal<C>> {
        if tracing::enabled!(Level::DEBUG) {
            tracing::debug!("queued commands: start...");
            for c in self.engine.output.iter_commands() {
                tracing::debug!("queued commands: {:?}", c);
            }
            tracing::debug!("queued commands: end...");
        }

        self.publish_lease_read_state();
        self.send_ready_responses().await?;

        loop {
            self.core_state.state_needs_recheck = false;

            self.run_command_pass().await?;
            self.send_ready_responses().await?;

            if !self.core_state.state_needs_recheck {
                break;
            }
        }

        Ok(())
    }

    /// Run queued, postponed, and progress-driven commands in that order.
    async fn run_command_pass(&mut self) -> Result<(), Fatal<C>> {
        loop {
            // Batch commands for better I/O performance (e.g., merge consecutive AppendEntries)
            self.engine.output.sched_commands(&self.config);

            let Some(cmd) = self.engine.output.pop_command() else {
                break;
            };

            let res = self.run_command(cmd).await?;

            let Some(cmd) = res else {
                self.flush_notifications().await?;
                continue;
            };

            // cmd is returned, means it can not be executed now, postpone it.

            tracing::debug!(
                "RAFT_stats id={:<2}    cmd: postpone command: {}, pending: {}",
                self.id,
                cmd,
                self.engine.output.len()
            );

            if self.engine.output.postpone_command(cmd).is_ok() {
                continue;
            }

            // cmd is put back to the front of the queue. quit the loop

            if tracing::enabled!(Level::DEBUG) {
                for c in self.engine.output.iter_commands().take(8) {
                    tracing::debug!("postponed, first 8 queued commands: {:?}", c);
                }
            }

            // A command must be postponed, but progress driven command may be ready to run.
            // Thus, we do not return, but find progress driven commands to run.
            break;
        }

        // Retry postponed commands after the main queue.
        self.run_postponed_commands().await?;

        // Progress driven commands run at last because some command may generate progress changes.
        self.run_progress_driven_command().await?;

        Ok(())
    }

    /// Run ready commands from [`EngineOutput::postponed_commands`] in FIFO order, stopping at the
    /// first command whose condition is not met.
    ///
    /// Postponed commands may wait indefinitely without blocking the main command queue.
    ///
    /// [`EngineOutput::postponed_commands`]: crate::engine::EngineOutput::postponed_commands
    async fn run_postponed_commands(&mut self) -> Result<(), Fatal<C>> {
        while let Some(cmd) = self.engine.output.pop_postponed_command() {
            if let Some(cmd) = self.run_command(cmd).await? {
                self.engine.output.prepend_postponed_command(cmd);
                break;
            }

            self.flush_notifications().await?;
        }

        Ok(())
    }

    /// Run all commands that are automatically generated by progress changes.
    async fn run_progress_driven_command(&mut self) -> Result<(), Fatal<C>> {
        while let Some(cmd) = self.engine.next_progress_driven_command() {
            tracing::debug!("RAFT_event id={:<2}    progress_driven cmd: {}", self.id, cmd);

            // IO progress generated command is always ready to run. no need to postpone.
            let res: Option<Command<C, SM>> = self.run_command(cmd).await?;
            debug_assert!(res.is_none(), "progress driven command should always be executed");

            self.flush_notifications().await?;
        }

        Ok(())
    }

    async fn send_ready_responses(&mut self) -> Result<(), Fatal<C>> {
        self.send_satisfied_responds();
        self.flush_notifications().await
    }

    /// Send ready replies and enqueue ready notifications from
    /// [`PendingResponds::drain_satisfied()`].
    ///
    /// [`PendingResponds::drain_satisfied()`]: crate::engine::pending_responds::PendingResponds::drain_satisfied
    fn send_satisfied_responds(&mut self) {
        let io_state = self.engine.state.io_state();

        tracing::debug!(
            "RAFT_stats id={:<2}    cmd: try send satisfied responds: log_io: {}, apply: {}, snapshot: {}",
            self.id,
            io_state.log_progress.flushed().display(),
            io_state.apply_progress.flushed().display(),
            io_state.snapshot.flushed().display(),
        );

        for (phase, respond) in self.engine.output.pending_responds.drain_satisfied(io_state) {
            tracing::debug!(
                "RAFT_stats id={:<2}    cmd: send respond waiting for {}: {}",
                self.id,
                phase,
                respond
            );
            if let Some(notification) = respond.send() {
                self.runtime_stats.record_command(CommandName::SendNotification);
                self.notifications.enqueue(notification);
            }
        }
    }

    /// Run an event handling loop
    ///
    /// It always returns a [`Fatal`] error upon returning.
    #[tracing::instrument(level = "debug", skip_all, fields(id=display(&self.id)))]
    async fn runtime_loop(&mut self) -> Result<Infallible, Fatal<C>> {
        let mut busy_since = self.runtime_stats.begin_core_busy();

        // Ratio control the ratio of number of RaftMsg to process to number of Notification to
        // process.
        let mut balancer = Balancer::new(10_000);

        loop {
            self.flush_metrics();

            // Set the election and heartbeat deadlines once per round, before the wait below, which
            // is the only one that can last indefinitely. A command send that blocks inside a round
            // only delays the wake-up, and an election started meanwhile runs its commands after
            // that send.
            self.refresh_election_deadline();
            self.refresh_heartbeat_deadline();

            tracing::debug!(
                "RAFT_stats id={:<2} log_io: {}",
                self.id,
                self.engine.state.log_progress()
            );

            // In each loop, it does not have to check rx_control and flush metrics for every
            // RaftMsg processed.
            // In each loop, the first step is blocking waiting for any message from any channel.
            // Then if there is any message, process as many as possible to maximize throughput.

            // Check shutdown first so that a message flood in `tx_api` won't block shutting down.
            self.runtime_stats.end_core_busy(busy_since);
            let selected = C::select5(
                self.rx_control.changed(),
                self.notifications.recv(),
                self.local_io_completion_rx.changed(),
                self.rx_install_snapshot.recv(),
                self.rx_api.wait_non_empty(),
            )
            .await;
            busy_since = self.runtime_stats.begin_core_busy();
            match selected {
                Select5::First(Ok(())) => {
                    // A wake-up: the top of the loop reads the runtime switches again.
                    tracing::debug!("woken up through rx_control");
                }

                Select5::First(Err(_)) => {
                    tracing::info!("rx_control is closed, shut down");
                    return Err(Fatal::Stopped);
                }

                Select5::Second(notify_res) => {
                    match notify_res {
                        Some(notify) => self.handle_notification(notify)?,
                        None => {
                            tracing::error!("all rx_notify senders are dropped");
                            return Err(Fatal::Stopped);
                        }
                    };
                }

                Select5::Third(Ok(())) => {
                    self.handle_io_completed()?;
                }

                Select5::Third(Err(_)) => {
                    tracing::error!("the local I/O completion watch is closed");
                    return Err(Fatal::Stopped);
                }

                Select5::Fourth(install_res) => {
                    match install_res {
                        Some(req) => self.handle_install_full_snapshot_request(*req),
                        None => {
                            tracing::error!("all rx_install_snapshot senders are dropped");
                            return Err(Fatal::Stopped);
                        }
                    };
                }

                Select5::Fifth(non_empty) => {
                    if !non_empty {
                        tracing::info!("all rx_api senders are dropped");
                        return Err(Fatal::Stopped);
                    }
                }
            };

            self.run_engine_commands().await?;

            // There is a message waking up the loop, process channels one by one.

            let raft_msg_processed = self.process_raft_msg(balancer.raft_msg()).await?;
            let notify_processed = self.process_notification(balancer.notification()).await?;

            // If one of the channel consumed all its budget, re-balance the budget ratio.

            #[allow(clippy::collapsible_else_if)]
            if notify_processed == balancer.notification() {
                tracing::info!("there may be more Notification to process, increase Notification ratio");
                balancer.increase_notification();
            } else {
                if raft_msg_processed == balancer.raft_msg() {
                    tracing::info!("there may be more RaftMsg to process, increase RaftMsg ratio");
                    balancer.increase_raft_msg();
                }
            }

            // Trigger routine actions after processing all messages
            self.trigger_routine_actions();

            self.run_engine_commands().await?;
        }
    }

    /// Handle the latest local I/O completions, which the watch has just reported as changed.
    ///
    /// Reading the watch here replaces a forwarder task that slept until 1 µs after it woke and
    /// then sent the value through `notifications`. The sleep and the task were measured for #2602
    /// on the write-path rows of `benchmarks/minimal`, in the
    /// [write-path wakeups report](https://github.com/databendlabs/openraft/blob/main/benchmarks/reports/2026-12-03-write-path-wakeups/report-full.md):
    ///
    /// - Forwarding each completion at once, without the sleep, changed no row.
    /// - Removing the task, as here, gave 3.4 to 4.6% more writes/s only in rows with no storage or
    ///   network delay, and nothing in rows with delays.
    ///
    /// # Ordering
    ///
    /// RaftCore reads the watch itself, so it may handle a completion before notifications that
    /// were queued earlier. That is safe because handling local I/O does not depend on its order
    /// relative to other notifications. Code added later must keep it that way:
    ///
    /// - The watch only advances. [`IOCompletionSender`] keeps the newest [`IOId`] of each kind and
    ///   the first storage error, and [`Self::handle_local_io`] ignores progress that is not newer
    ///   than what it has recorded.
    /// - Log appends, saved votes, I/O progress updates and installed snapshots all advance the
    ///   flushed I/O position through this watch, so none of them can overtake another. A purge
    ///   reports through `notifications`, but it advances only the purge progress.
    /// - The other notifications come from replication streams, the state machine worker and the
    ///   snapshot path. They run as separate tasks, with no fixed order relative to a flush: with
    ///   the forwarder, a flush that completed sooner, or a task that sent later, gave the same
    ///   order.
    /// - [`Self::handle_local_io`] checks a completion against the current state. It records the
    ///   persisted stage only while the log still holds the entry, and it updates the leader's
    ///   local progress only for the current leader's vote.
    fn handle_io_completed(&mut self) -> Result<(), Fatal<C>> {
        let latest = self.local_io_completion_rx.borrow_and_update().clone();
        let result = match latest {
            Ok(completed) => {
                tracing::debug!(
                    "RAFT_event id={:<2} local I/O: flushed: {}, last_append: {}",
                    self.id,
                    completed.flushed_io_id.display(),
                    completed.last_append_io_id.display()
                );
                self.handle_local_io(completed);
                Ok(())
            }
            Err(error) => {
                tracing::error!("RaftCore read a storage error from the completion watch: {}", error);
                Err(Fatal::StorageError(error))
            }
        };
        self.update_lease_read_state(&result);
        result
    }

    /// Process RaftMsg up to the budget, yielding to ready notifications in eager mode.
    ///
    /// It returns the number of processed messages.
    /// If the input channel is closed, it returns `Fatal::Stopped`.
    async fn process_raft_msg(&mut self, at_most: u64) -> Result<u64, Fatal<C>> {
        self.runtime_stats.raft_msg_budget.record(at_most);

        let mut processed = 0u64;
        let mut total = 0u64;
        // Zero disables batching across Raft messages.
        let run_command_threshold = 0;
        let mut last_run_log_end = 0;

        for _i in 0..at_most {
            // Process at least one RaftMsg so notifications cannot starve API traffic.
            if total > 0 && self.config.broadcast_submitted_on_append() {
                match self.notifications.try_peek() {
                    Ok(_) => break,
                    Err(TryRecvError::Empty) => {}
                    Err(TryRecvError::Disconnected) => {
                        tracing::error!("rx_notify is disconnected, quit");
                        return Err(Fatal::Stopped);
                    }
                }
            }

            let msg = match self.rx_api.try_recv().await {
                Ok(msg) => msg,
                Err(TryRecvError::Empty) => break,
                Err(TryRecvError::Disconnected) => {
                    tracing::info!("all rx_api senders are dropped");
                    return Err(Fatal::Stopped);
                }
            };

            self.handle_api_msg(msg);
            processed += 1;
            total += 1;

            // The exclusive end can be `u64::MAX + 1`, even though each log index fits in `u64`.
            let log_end = self.engine.state.last_log_id().map_or(0, |log_id| u128::from(log_id.index()) + 1);

            if log_end.saturating_sub(last_run_log_end) >= run_command_threshold {
                self.runtime_stats.raft_msg_per_run.record(processed);
                self.run_engine_commands().await?;

                last_run_log_end = log_end;
                processed = 0;
            }
        }

        // One utilization sample per drain, of every message it processed.
        self.runtime_stats.raft_msg_usage_permille.record(total * 1000 / at_most);

        // Run commands for the remaining messages, and recheck pending work even if none arrived.
        self.runtime_stats.raft_msg_per_run.record(processed);
        self.run_engine_commands().await?;

        if total == at_most {
            tracing::debug!("at_most({}) reached, there are more queued RaftMsg to process", at_most);
        }

        Ok(total)
    }

    /// Process Notification as many as possible.
    ///
    /// It returns the number of processed notifications.
    /// If the input channel is closed, it returns `Fatal::Stopped`.
    async fn process_notification(&mut self, at_most: u64) -> Result<u64, Fatal<C>> {
        self.runtime_stats.notification_budget.record(at_most);

        let mut processed = 0u64;

        // Read a local I/O completion that arrived while this pass was busy, without waiting.
        if let Some(changed) = self.local_io_completion_rx.changed().now_or_never() {
            if changed.is_err() {
                tracing::error!("the local I/O completion watch is closed");
                return Err(Fatal::Stopped);
            }
            self.handle_io_completed()?;
            processed += 1;
        }

        for _i in 0..at_most {
            let res = self.notifications.try_recv();
            let notify = match res {
                Ok(msg) => msg,
                Err(e) => match e {
                    TryRecvError::Empty => {
                        tracing::debug!("all Notification are processed, wait for more");
                        break;
                    }
                    TryRecvError::Disconnected => {
                        tracing::error!("rx_notify is disconnected, quit");
                        return Err(Fatal::Stopped);
                    }
                },
            };

            self.handle_notification(notify)?;
            processed += 1;
        }

        if processed > 0 {
            self.run_engine_commands().await?;
        }

        self.runtime_stats.notification_usage_permille.record(processed * 1000 / at_most);

        if processed == at_most {
            tracing::debug!(
                "at_most({}) reached, there are more queued Notification to process",
                at_most
            );
        }

        Ok(processed)
    }

    /// Send buffered notifications into the channel in order.
    ///
    /// Retain the same send future while receiving to free capacity. Notification handlers only
    /// update the engine; the caller runs their commands after the entire batch has been sent.
    async fn flush_notifications(&mut self) -> Result<(), Fatal<C>> {
        if !self.notifications.has_pending() {
            return Ok(());
        }

        let send = self.notifications.send_pending();
        let mut send = std::pin::pin!(send);
        loop {
            let selected = C::select2(send.as_mut(), self.notifications.recv()).await;
            match selected {
                Select2::First(Ok(())) => return Ok(()),
                Select2::Second(Some(notify)) => self.handle_notification(notify)?,
                Select2::First(Err(_)) | Select2::Second(None) => {
                    tracing::error!("notification channel closed while flushing self-notifications");
                    return Err(Fatal::Stopped);
                }
            }
        }
    }

    /// Spawn parallel Vote or Pre-Vote requests to all other cluster members, selected by `kind`.
    ///
    /// For a Pre-Vote, only an affirmative `Ok(granted)` response counts toward the quorum: a
    /// transport error — including [`Unreachable`](crate::error::Unreachable) from a genuinely
    /// partitioned peer — is **not** a grant, otherwise a fully isolated node would synthesize a
    /// quorum and inflate its term. A network that has not implemented `pre_vote` returns
    /// `Ok(granted)` from the default impl, keeping Pre-Vote a no-op during a rolling upgrade.
    ///
    /// A request without a response within `election_timeout_min` stays in flight until the
    /// network returns, because dropping it would reset its HTTP/2 stream. A late response still
    /// counts if its election is still running. Each election sends its own requests, even to a
    /// target that has not answered earlier ones.
    #[tracing::instrument(level = "trace", skip_all)]
    async fn spawn_parallel_vote_requests(&mut self, vote_req: &VoteRequest<C>, kind: VoteRequestKind) {
        let vote = vote_req.vote.clone();
        let id = self.id.clone();
        let tx = self.notifications.sender();
        let ttl = Duration::from_millis(self.config.election_timeout_min);
        let membership = self.engine.state.membership_state.effective_membership();
        let targets: Vec<_> = membership.voter_ids().collect();

        self.broadcast_to(targets, ttl, |target, mut client, option| {
            let req = vote_req.clone();
            let vote = vote.clone();
            let id = id.clone();
            let tx = tx.clone();

            let span = match kind {
                VoteRequestKind::Vote => {
                    tracing::debug_span!(parent: &Span::current(), "send_vote_req", target = display(&target))
                }
                VoteRequestKind::PreVote => {
                    tracing::debug_span!(parent: &Span::current(), "send_pre_vote_req", target = display(&target))
                }
            };

            async move {
                let rpc = async {
                    match kind {
                        VoteRequestKind::Vote => client.vote(req, option).await,
                        VoteRequestKind::PreVote => client.pre_vote(req, option).await,
                    }
                };
                let mut rpc = std::pin::pin!(rpc);

                let res = match C::timeout(ttl, rpc.as_mut()).await {
                    Ok(res) => res,
                    Err(_timeout) => {
                        let timeout_err = Timeout::<C> {
                            action: kind.rpc_type(),
                            id,
                            target: target.clone(),
                            timeout: ttl,
                        };
                        tracing::warn!(
                            "timeout while requesting {}: {}; the request stays in flight until it ends",
                            kind.as_str(),
                            timeout_err
                        );
                        rpc.await
                    }
                };

                match res {
                    Ok(resp) => {
                        let candidate_vote = vote.to_non_committed();
                        let notification = match kind {
                            VoteRequestKind::Vote => Notification::VoteResponse {
                                target,
                                resp,
                                candidate_vote,
                            },
                            VoteRequestKind::PreVote => Notification::PreVoteResponse {
                                target,
                                resp,
                                candidate_vote,
                            },
                        };
                        tx.send(notification).await.ok();
                    }
                    // A transport failure is not a grant: a partitioned peer must not count
                    // toward the (Pre-)Vote quorum. A network that has not implemented
                    // `pre_vote` returns `Ok(granted)` from the default impl, so Pre-Vote
                    // degrades to a no-op rather than relying on this.
                    Err(err) => {
                        tracing::warn!("while requesting {}, error: {}, target: {}", kind.as_str(), err, target)
                    }
                }
            }
            .instrument(span)
        })
        .await;
    }

    /// Tell every other voter and the known transfer target to accept a new leader.
    ///
    /// A request without a response within `election_timeout_min` stays in flight until the
    /// network returns, because dropping it would reset its HTTP/2 stream. Each transfer sends its
    /// own requests, even to a target that has not answered earlier ones.
    #[tracing::instrument(level = "trace", skip_all)]
    async fn broadcast_transfer_leader(&mut self, req: TransferLeaderRequest<C>) {
        self.lease_read_state_publisher.clear();

        let ttl = Duration::from_millis(self.config.election_timeout_min);
        let membership = self.engine.state.membership_state.effective_membership();
        let mut targets: BTreeSet<_> = membership.voter_ids().collect();
        let to = req.to_node_id();
        let known_target = membership.get_node(to).is_some();
        if known_target {
            targets.insert(to.clone());
        }

        self.broadcast_to(targets, ttl, |target, mut client, option| {
            let r = req.clone();

            let span = tracing::debug_span!(
                parent: &Span::current(),
                "send_transfer_leader",
                target = display(&target)
            );

            async move {
                let mut rpc = std::pin::pin!(client.transfer_leader(r, option));

                let res = match C::timeout(ttl, rpc.as_mut()).await {
                    Ok(res) => res,
                    Err(timeout) => {
                        tracing::warn!(
                            "timeout sending transfer_leader: {}, target: {}; it stays in flight",
                            timeout,
                            target
                        );
                        rpc.await
                    }
                };

                match res {
                    Err(e) => {
                        tracing::warn!("error sending transfer_leader: {}, target: {}", e, target);
                    }
                    Ok(resp) => {
                        tracing::info!("Done transfer_leader sent to {}, resp: {:?}", target, resp);
                    }
                }
            }
            .instrument(span)
        })
        .await;
    }

    /// Send an RPC to each target except this node, each in its own detached task.
    ///
    /// `make_rpc` is handed a fresh client for one target and the shared [`RPCOption`], and returns
    /// the future that talks to it. Nothing is joined, so each future has to report its own
    /// outcome, and decide what to do once `ttl` has passed.
    async fn broadcast_to<I, F, Fut>(&mut self, targets: I, ttl: Duration, make_rpc: F)
    where
        I: IntoIterator<Item = C::NodeId>,
        F: Fn(C::NodeId, NF::Network, RPCOption) -> Fut,
        Fut: Future<Output = ()> + OptionalSend + 'static,
    {
        for target in targets {
            if target == self.id {
                continue;
            }

            // Safe unwrap(): target must be in membership
            let membership = self.engine.state.membership_state.effective_membership();
            let target_node = membership.get_node(&target).unwrap().node;
            let client = {
                let mut factory = self.network_factory.lock().await;
                factory.new_client(target.clone(), target_node).await
            };

            let fut = make_rpc(target, client, RPCOption::new(ttl));

            // False positive lint warning(`non-binding `let` on a future`): https://github.com/rust-lang/rust-clippy/issues/9932
            #[allow(clippy::let_underscore_future)]
            let _ = C::spawn(fut);
        }
    }

    #[tracing::instrument(level = "debug", skip_all)]
    pub(super) fn handle_vote_request(&mut self, req: VoteRequest<C>, tx: VoteTx<C>) {
        tracing::info!("{}: req: {}", func_name!(), req);

        let resp = self.engine.handle_vote_req(req);

        // Record vote to external metrics recorder
        if let Some(r) = &self.metrics_recorder {
            r.increment_vote();
        }

        let condition = Some(Condition::IOFlushed {
            io_id: IOId::new(self.engine.state.vote_ref()),
        });
        self.engine.output.push_command(Command::Respond {
            when: condition,
            resp: Respond::new(resp, tx),
        });
    }

    #[tracing::instrument(level = "debug", skip_all)]
    pub(super) fn handle_pre_vote_request(&mut self, req: VoteRequest<C>, tx: VoteTx<C>) {
        tracing::info!("{}: req: {}", func_name!(), req);

        let resp = self.engine.handle_pre_vote_req(req);

        // A Pre-Vote persists nothing, so there is no vote IO to wait for: respond at once.
        self.engine.output.push_command(Command::Respond {
            when: None,
            resp: Respond::new(resp, tx),
        });
    }

    #[tracing::instrument(level = "debug", skip_all)]
    pub(super) fn handle_append_entries_request(&mut self, req: AppendEntriesRequest<C>, tx: AppendEntriesTx<C>) {
        tracing::debug!("{}: req: {}", func_name!(), req);

        let segment = LogSegment::new(req.prev_log_id, req.entries);
        self.engine.handle_append_entries(&req.vote, segment, tx);

        // Record append entries to external metrics recorder
        if let Some(r) = &self.metrics_recorder {
            r.increment_append();
        }

        let committed = LogIOId::new(req.vote.to_committed(), req.leader_commit);
        self.engine.state.update_committed(committed);
    }

    /// Handle a full snapshot received from the dedicated install-snapshot channel.
    #[tracing::instrument(level = "debug", skip(self, req), fields(state = debug(self.engine.state.server_state), id=display(&self.id)
    ))]
    pub(crate) fn handle_install_full_snapshot_request(&mut self, req: InstallFullSnapshotRequest<C, SM>) {
        tracing::debug!("RAFT_event id={:<2}  input: {}", self.id, req);

        self.runtime_stats.record_raft_msg(RaftMsgName::InstallSnapshot);

        self.engine.handle_install_full_snapshot(req.vote, req.snapshot, req.tx);
    }

    #[tracing::instrument(level = "debug", skip(self, msg), fields(state = debug(self.engine.state.server_state), id=display(&self.id)
    ))]
    pub(crate) fn handle_api_msg(&mut self, msg: RaftMsg<C>) {
        tracing::debug!("RAFT_event id={:<2}  input: {}", self.id, msg);

        self.runtime_stats.record_raft_msg(msg.name());

        match msg {
            RaftMsg::AppendEntries { rpc, tx } => {
                self.handle_append_entries_request(rpc, tx);
            }
            RaftMsg::RequestVote { rpc, tx } => {
                let now = C::now();
                tracing::info!(
                    "received RaftMsg::RequestVote: {}, now: {}, vote_request: {}",
                    func_name!(),
                    now.display(),
                    rpc
                );

                self.handle_vote_request(rpc, tx);
            }
            RaftMsg::RequestPreVote { rpc, tx } => {
                tracing::info!("received RaftMsg::RequestPreVote: vote_request: {}", rpc);

                self.handle_pre_vote_request(rpc, tx);
            }
            RaftMsg::GetLinearizer { linearizer_option, tx } => {
                self.handle_get_linearizer(linearizer_option, tx);
            }
            RaftMsg::ClientWrite {
                payloads,
                responders,
                write_option,
                #[cfg(feature = "runtime-stats")]
                proposed_at,
            } => {
                // Check if expected leader matches current leader
                if let Some(expected) = write_option.expected_leader {
                    let vote = self.engine.state.vote_ref();

                    let committed_leader_id = vote.try_to_committed_leader_id();

                    if committed_leader_id.as_ref() != Some(&expected) {
                        // Leader has changed, return ForwardToLeader error to all responders
                        let forward_err = self.engine.state.forward_to_leader();
                        for r in responders.into_iter().flatten() {
                            let err = ClientWriteError::ForwardToLeader(forward_err.clone());
                            r.on_complete(Err(err));
                        }
                        return;
                    }
                }
                self.runtime_stats.write_batch.record(payloads.len() as u64);

                let precondition = write_option.expected_last_log_id.map(|last_log_id| Precondition::LastLogId {
                    last_log_id: Some(last_log_id),
                });
                self.write_entries(
                    payloads,
                    responders,
                    precondition,
                    #[cfg(feature = "runtime-stats")]
                    proposed_at,
                );
            }
            RaftMsg::Initialize { members, tx } => {
                tracing::info!("received RaftMsg::Initialize: {}, members: {:?}", func_name!(), members);

                self.handle_initialize(members, tx);
            }
            RaftMsg::ChangeMembership {
                changes,
                payloads,
                retain,
                preconditions,
                tx,
            } => {
                tracing::info!(
                    "received RaftMsg::ChangeMembership: {}, members: {:?}, retain: {:?}, preconditions: {}",
                    func_name!(),
                    changes,
                    retain,
                    preconditions.as_ref().display()
                );

                self.change_membership(changes, retain, preconditions, *payloads, tx);
            }
            RaftMsg::AppendMembership {
                payload,
                preconditions,
                tx,
            } => {
                tracing::info!(
                    "received RaftMsg::AppendMembership: {}, payload: {}, preconditions: {}",
                    func_name!(),
                    payload,
                    preconditions.as_ref().display()
                );

                self.append_membership(payload, preconditions, tx);
            }
            RaftMsg::WithRaftState { req } => {
                req(&self.engine.state);
            }
            RaftMsg::HandleTransferLeader {
                from: current_leader_vote,
                to,
                last_log_id,
            } => {
                if self.engine.state.vote_ref() == &current_leader_vote {
                    tracing::info!("Transfer Leader from: {}, to {}", current_leader_vote, to);

                    self.lease_read_state_publisher.clear();
                    self.engine.state.vote.disable_lease();
                    if self.id == to {
                        if last_log_id.as_ref() > self.engine.state.last_log_id() {
                            tracing::info!(
                                "ignore transfer Leader: local log is not up to date; expected: {}, local: {}",
                                last_log_id.display(),
                                self.engine.state.last_log_id().display()
                            );
                            return;
                        }

                        self.engine.elect_by_leadership_transfer(current_leader_vote);
                    }
                }
            }
            RaftMsg::ExternalCommand { cmd } => {
                tracing::info!("{}: received RaftMsg::ExternalCommand, cmd: {:?}", func_name!(), cmd);

                self.handle_external_command(cmd);
            }
            #[cfg(feature = "runtime-stats")]
            RaftMsg::GetRuntimeStats { tx } => {
                // Copy runtime_stats and sync the shared replicate_batch
                let mut stats = self.runtime_stats.clone();
                stats.replicate_batch = self.shared_replicate_batch.snapshot();

                stats.build_log_stage_histograms();

                tx.send(stats).ok();
            }
        };
    }

    /// Handle an [`ExternalCommand`], a request from the application that bypasses the Raft
    /// protocol, such as triggering an election or a snapshot.
    fn handle_external_command(&mut self, cmd: ExternalCommand<C>) {
        match cmd {
            ExternalCommand::Elect { pre_vote } => {
                if self.engine.leader.is_some() {
                    // A Leader can not win a campaign it starts: its own heartbeats keep
                    // refreshing the voters' leader lease, and a lease that has not expired
                    // rejects the vote request. Leave the established leadership alone.
                    tracing::info!("ExternalCommand: already a Leader, ignore election trigger");
                } else {
                    if self.engine.state.membership_state.is_campaigner_in_effective_or_committed(&self.id) {
                        if pre_vote {
                            self.engine.pre_elect();
                        } else {
                            self.engine.elect();
                        }
                        tracing::debug!("ExternalCommand: triggered election, pre_vote: {}", pre_vote);
                    } else {
                        // Node is not a campaigner.
                    }
                }
            }
            ExternalCommand::Heartbeat => {
                self.send_heartbeat("ExternalCommand");
            }
            ExternalCommand::Snapshot => {
                self.trigger_snapshot();
            }
            ExternalCommand::PurgeLog { upto } => {
                self.engine.trigger_purge_log(upto);
            }
            ExternalCommand::TriggerTransferLeader { to, removal } => {
                // The step-down watcher observed the removal before this command was queued. Check
                // that it still holds before any side effect: a command handled ahead of this one,
                // such as a readmission, may have made it stale.
                let removed = removal.as_ref().is_none_or(|r| self.engine.is_removed_leader(r));
                if removed {
                    self.lease_read_state_publisher.clear();
                    if self.config.get_reset_backoff_on_transfer_leader() {
                        let targets = BatchOf::<C, _>::of([to.clone()]);
                        self.trigger_reset_backoff(targets);
                    }
                    self.engine.trigger_transfer_leader(to);
                } else {
                    tracing::info!(
                        "TriggerTransferLeader to {} is dropped: {} no longer holds; current vote: {}, membership log id: {}",
                        to,
                        removal.display(),
                        self.engine.state.vote_ref(),
                        self.engine.state.membership_state.effective_log_id().display(),
                    );
                }
            }
            ExternalCommand::ResetBackoff { to } => {
                self.trigger_reset_backoff(to);
            }
            ExternalCommand::AllowNextRevert { to, allow, tx } => {
                //
                let res = match self.engine.try_leader_handler() {
                    Ok(mut l) => {
                        let res = l.replication_handler().allow_next_revert(to, allow);
                        res.map_err(AllowNextRevertError::from)
                    }
                    Err(e) => {
                        tracing::warn!("AllowNextRevert: current node is not a Leader");
                        Err(AllowNextRevertError::from(e))
                    }
                };
                tx.send(res).ok();
            }
            ExternalCommand::SetMetricsRecorder { recorder } => {
                tracing::info!("setting metrics recorder");
                self.metrics_recorder = recorder;
            }
            ExternalCommand::RefreshServerState {
                vote,
                membership_log_id,
            } => {
                // The condition to refresh, e.g., the membership config that removes the
                // Leader being committed, is checked by the sender. Refresh only if the
                // vote and the effective membership config log id still match what the
                // sender observed, so that a delayed command can not cause an unexpected
                // server state refresh. A `None` skips the corresponding check.
                let st = &self.engine.state;
                let vote_unchanged = vote.as_ref().is_none_or(|v| st.vote_ref() == v);
                let membership_unchanged = membership_log_id
                    .as_ref()
                    .is_none_or(|log_id| st.membership_state.effective_log_id() == Some(log_id));

                if vote_unchanged && membership_unchanged {
                    self.engine.refresh_server_state();
                } else {
                    tracing::info!(
                        "RefreshServerState is dropped: expected vote: {}, membership log id: {}; current vote: {}, membership log id: {}",
                        vote.display(),
                        membership_log_id.display(),
                        self.engine.state.vote_ref(),
                        self.engine.state.membership_state.effective_log_id().display(),
                    );
                }
            }
            ExternalCommand::Tick => {
                self.handle_tick("external-tick");

                // Keep the due-election check in the same command as the heartbeat check for
                // `Trigger::tick()` compatibility. Automatic elections use a deadline notifier:
                // https://github.com/databendlabs/openraft/commit/312e8500d92a8a43ab5002f4c63c5d28a76779b0
                // TODO: Remove this check only when the manual tick contract changes.
                self.elect_if_due();
            }
        }
    }

    #[tracing::instrument(level = "debug", skip_all, fields(state = debug(self.engine.state.server_state), id=display(&self.id)
    ))]
    pub(crate) fn handle_notification(&mut self, notify: Notification<C>) -> Result<(), Fatal<C>> {
        let result = self.handle_notification_inner(notify);
        self.core_state.state_needs_recheck = true;
        self.update_lease_read_state(&result);
        result
    }

    /// Publish the lease-read state after an event that may have changed engine state, or clear
    /// it when the event stops RaftCore.
    fn update_lease_read_state(&mut self, result: &Result<(), Fatal<C>>) {
        if result.is_err() {
            self.lease_read_state_publisher.clear();
        } else {
            self.publish_lease_read_state();
        }
    }

    fn handle_notification_inner(&mut self, notify: Notification<C>) -> Result<(), Fatal<C>> {
        tracing::debug!("RAFT_event id={:<2} notify: {}", self.id, notify);

        self.runtime_stats.record_notification(notify.name());

        match notify {
            Notification::VoteResponse {
                target,
                resp,
                candidate_vote,
            } => {
                let now = C::now();

                tracing::info!(
                    "received Notification::VoteResponse: {}, now: {}, resp: {}",
                    func_name!(),
                    now.display(),
                    resp
                );

                #[allow(clippy::collapsible_if)]
                if self.engine.candidate.is_some() {
                    let my_vote = self.engine.candidate_ref().map(|x| x.vote_ref());
                    if Self::does_vote_match("Candidate", &candidate_vote, my_vote, "VoteResponse") {
                        self.engine.handle_vote_resp(target, resp);
                    }
                }
            }

            Notification::PreVoteResponse {
                target,
                resp,
                candidate_vote,
            } => {
                tracing::info!(
                    "received Notification::PreVoteResponse: target: {}, resp: {}",
                    target,
                    resp
                );

                #[allow(clippy::collapsible_if)]
                if self.engine.pre_candidate.is_some() {
                    let my_vote = self.engine.pre_candidate_ref().map(|x| x.vote_ref());
                    if Self::does_vote_match("Pre-Candidate", &candidate_vote, my_vote, "PreVoteResponse") {
                        self.engine.handle_pre_vote_resp(target, resp);
                    }
                }
            }

            Notification::HigherVote {
                target,
                higher,
                leader_vote,
            } => {
                tracing::info!(
                    "{}: received Notification::HigherVote, target: {}, higher_vote: {}, sending_vote: {}",
                    func_name!(),
                    target,
                    higher,
                    leader_vote
                );

                let my_vote = self.engine.leader.as_ref().map(|x| &x.committed_vote);
                if Self::does_vote_match("Leader", &leader_vote, my_vote, "HigherVote") {
                    // Rejected vote change is ok.
                    self.engine.vote_handler().update_vote(&higher).ok();
                }
            }

            Notification::Tick { i } => self.handle_tick(format_args!("tick-{i}")),
            Notification::LogPurged { upto } => {
                self.engine.state.purge_progress_mut().flush(upto);
            }
            Notification::ReplicationProgress {
                stream_id,
                progress,
                inflight_id,
                sending_time,
            } => {
                tracing::debug!("recv Notification::ReplicationProgress: progress: {}", progress);

                if let Some(mut rh) = self.engine.try_replication_handler() {
                    // The clock first, as when the send time came in a `HeartbeatProgress` before
                    // the progress.
                    if let Some(sending_time) = sending_time {
                        rh.try_update_leader_clock(stream_id, progress.target.clone(), sending_time);
                    }
                    rh.update_progress(stream_id, progress, inflight_id);
                }
            }

            Notification::ReplicateCleared {
                stream_id,
                target,
                inflight_id,
            } => {
                if let Some(mut rh) = self.engine.try_replication_handler() {
                    rh.update_cleared(stream_id, target, inflight_id);
                }
            }

            Notification::ReplicationStopped { stream_id, target } => {
                tracing::debug!(
                    "the closed replication stream {} to {} reads the log no more",
                    stream_id,
                    target
                );
                self.lingering_replications.retain(|id| *id != stream_id);
            }

            Notification::HeartbeatProgress {
                stream_id,
                sending_time,
                target,
            } => {
                if let Some(mut rh) = self.engine.try_replication_handler() {
                    rh.try_update_leader_clock(stream_id, target, sending_time);
                }
            }

            Notification::StateMachine { response } => self.handle_state_machine_response(response),
            Notification::PendingReadDeadlineReached => self.process_pending_reads(),
            Notification::ElectionDeadlineReached => self.elect_if_due(),
        };
        Ok(())
    }

    /// Handle [`Notification::Tick`] and [`ExternalCommand::Tick`]: send a heartbeat if this node
    /// is leading and one is due.
    ///
    /// [`Self::heartbeat_deadline_notifier`] sends [`Notification::Tick`] when the next heartbeat
    /// is due, and [`Self::election_deadline_notifier`] wakes the core when an election may be
    /// due. `emitter` names the tick source in log messages.
    fn handle_tick(&mut self, emitter: impl fmt::Display) {
        let now = C::now();
        tracing::debug!("received {}, now: {}", emitter, now.display());

        // Leader send heartbeat
        let heartbeat_at = self.engine.leader_ref().map(|l| l.next_heartbeat);
        if let Some(t) = heartbeat_at
            && now >= t
        {
            if self.runtime_config.enable_heartbeat.load(Ordering::Relaxed) {
                self.send_heartbeat(&emitter);
            }

            // Install next heartbeat
            if let Some(l) = self.engine.leader_mut() {
                l.next_heartbeat = C::now() + Duration::from_millis(self.config.heartbeat_interval);
            }
        }
    }

    /// Set the heartbeat deadline to the instant at which this leader's next heartbeat is due.
    ///
    /// [`Self::handle_tick`] moves `next_heartbeat` later whenever it handles a due heartbeat, so
    /// the deadline changes and the notifier re-arms for the next one.
    fn refresh_heartbeat_deadline(&mut self) {
        let wake_at = self.heartbeat_wake_at();
        let update = self.heartbeat_deadline_notifier.set_deadline(wake_at);
        if update.woke {
            self.runtime_stats.heartbeat_rearm_wakes += 1;
        }
        if update.changed {
            tracing::debug!(
                "heartbeat deadline: {}",
                wake_at.as_ref().map(|t| t.display()).display()
            );
        }
    }

    /// Return when this node's next heartbeat is due, or `None` if it sends none on its own.
    ///
    /// Only a leader with `enable_tick` and `enable_heartbeat` on sends automatic heartbeats. An
    /// idle leader without them is not woken at all. Turning either switch back on wakes the core
    /// through [`Self::rx_control`], and the deadline returns at that round.
    fn heartbeat_wake_at(&self) -> Option<InstantOf<C>> {
        if !self.runtime_config.enable_tick.load(Ordering::Relaxed) {
            return None;
        }
        if !self.runtime_config.enable_heartbeat.load(Ordering::Relaxed) {
            return None;
        }
        let leader = self.engine.leader_ref()?;
        Some(leader.next_heartbeat)
    }

    /// Set the election deadline to the instant at which this node's election may be due.
    ///
    /// A heartbeat that extends the lease moves the deadline later before it is reached, so no
    /// [`Notification::ElectionDeadlineReached`] is sent while the leader is alive.
    fn refresh_election_deadline(&mut self) {
        let wake_at = self.election_wake_at();
        let update = self.election_deadline_notifier.set_deadline(wake_at);
        if update.woke {
            self.runtime_stats.election_rearm_wakes += 1;
        }
        if update.changed {
            tracing::debug!("election deadline: {}", wake_at.as_ref().map(|t| t.display()).display());
        }
    }

    /// Return when this node's election may be due, or `None` if it has none to wait for.
    ///
    /// It covers every election that [`Self::elect_if_due`] may start: a follower's or a learner's
    /// after its leader lease expires, a candidate's retry, and the election of a leader whose
    /// leadership transfer timed out. Only a campaigner with `enable_elect` on has one. A leader
    /// without a transfer in progress, and a single campaigner whose election is already in
    /// progress, have none.
    ///
    /// Turning `enable_elect` back on wakes the core through [`Self::rx_control`], and the
    /// deadline returns at that round.
    fn election_wake_at(&self) -> Option<InstantOf<C>> {
        if !self.runtime_config.enable_elect.load(Ordering::Relaxed) {
            return None;
        }

        if !self.engine.state.membership_state.is_campaigner_in_effective_or_committed(&self.id) {
            return None;
        }

        // A leader campaigns only once its leadership transfer has timed out.
        let transfer_deadline = match self.engine.leader_ref() {
            Some(leader) => Some(leader.transfer_deadline()?),
            None => None,
        };

        let is_single_campaigner = self.engine.is_single_campaigner();
        let pre_vote = self.runtime_config.enable_pre_vote.load(Ordering::Relaxed) && !is_single_campaigner;
        let deadline = self.engine.election_deadline(pre_vote)?;

        let wake_at = deadline.earliest_due_at().max(transfer_deadline).unwrap_or_else(C::now);
        Some(wake_at)
    }

    /// Advance flushed I/O progress and record persistence for a new append ID.
    fn handle_local_io(&mut self, completed: IOCompletions<C>) {
        if let Some(IOId::Log(append_io_id)) = completed.last_append_io_id {
            let io_state = self.engine.state.io_state_mut();
            let advanced = io_state.flushed_append.try_update(append_io_id).is_ok();

            // A late completion can refer to a truncated entry. Check that the log still holds
            // that entry before recording its persistence time.
            let flushed_append = &self.engine.state.io_state().flushed_append;
            if advanced
                && let Some(log_id) = flushed_append.value().and_then(LogIOId::last_log_id)
                && self.engine.state.has_log_id(log_id)
            {
                self.runtime_stats.record_log_stage_now(Stage::Persisted, log_id.index() + 1);
            }
        }

        let Some(io_id) = completed.flushed_io_id else { return };
        self.engine.state.log_progress_mut().try_flush(io_id.clone());

        let IOId::Log(log_io_id) = io_id else { return };
        let Some(leader) = self.engine.leader_ref() else { return };
        let my_vote = Some(&leader.committed_vote);
        if Self::does_vote_match("Leader", &log_io_id.committed_vote, my_vote, "local I/O completion") {
            self.engine.replication_handler().update_local_progress(log_io_id.log_id);
        }
    }

    /// Handle [`Notification::StateMachine`]: the state machine worker finished a command.
    fn handle_state_machine_response(&mut self, response: sm::Response<C>) {
        tracing::debug!("sm::StateMachine command response: {:?}", response);

        match response {
            sm::Response::BuildSnapshotDone(meta) => {
                tracing::info!(
                    "sm::StateMachine command done: BuildSnapshotDone: {}: {}",
                    meta.display(),
                    func_name!()
                );

                self.engine.on_building_snapshot_done(meta);
            }
            sm::Response::InstallSnapshot(meta) => {
                tracing::info!(
                    "{}: sm::StateMachine command done: InstallSnapshot: {}",
                    func_name!(),
                    meta
                );

                let st = self.engine.state.io_state_mut();
                if let Some(last) = meta.last_log_id() {
                    // This node applied none of the logs that the snapshot covers past its applied
                    // ones, so the stages a later record gives them would describe other logs.
                    let applied_end = st.apply_progress.flushed().cloned().next_index();
                    self.runtime_stats.exclude_log_stages(applied_end..last.index() + 1);

                    // The installed snapshot covers its prefix on restart. A commit marker
                    // only bounds log replay beyond the recovered applied position.
                    st.apply_progress.try_flush(last.clone());
                    st.snapshot.try_flush(last.clone());
                }
            }
            sm::Response::Apply(res) => {
                // The worker merges queued `Apply` commands, so one result covers one `apply()`
                // call, which may span several commands.
                let entry_count = res.end - res.since;
                self.runtime_stats.apply_batch.record(entry_count);
                if let Some(r) = &self.metrics_recorder {
                    r.record_apply_batch(entry_count);
                }

                self.runtime_stats.record_log_stage_now(Stage::Applied, res.last_applied.index() + 1);
                self.engine.state.apply_progress_mut().try_flush(res.last_applied);
                self.broadcast_applied_bound();
            }
        }
    }

    /// With relaxed reads, announces a leader's new applied log ID to followers.
    ///
    /// Followers may then apply up to it. Without this, a follower would learn the bound only
    /// from the next commit or heartbeat, and could stall when heartbeats are disabled.
    ///
    /// The announcement is queued as a command rather than sent at once: commands from the same
    /// notification batch, such as the IO of a newly established leader, must reach the
    /// replication tasks first.
    fn broadcast_applied_bound(&mut self) {
        let relaxed_read = self.config.get_enable_relaxed_read();
        if !relaxed_read || self.engine.leader.is_none() {
            return;
        }
        let committed = self.engine.state.follower_apply_bound(relaxed_read);
        self.engine.output.push_command(Command::ReplicateCommitted { committed });
    }

    /// Start a Pre-Vote or a real election if this node may campaign and its election is due.
    ///
    /// It handles [`Notification::ElectionDeadlineReached`], and runs for
    /// [`ExternalCommand::Tick`]. The notification may have been sent for a deadline that has
    /// since moved, or before this node changed role or elections were disabled, so
    /// [`Engine::elect_if_due`] checks every condition again.
    fn elect_if_due(&mut self) {
        let enable_elect = self.runtime_config.enable_elect.load(Ordering::Relaxed);
        let enable_pre_vote = self.runtime_config.enable_pre_vote.load(Ordering::Relaxed);
        self.engine.elect_if_due(C::now(), enable_elect, enable_pre_vote);
    }

    /// If a message is sent under a vote that this node no longer holds, it is a stale message
    /// and should be just ignored.
    ///
    /// `role` names the role the vote belongs to, for the log message, e.g. `"Candidate"`.
    /// `my_vote` is the vote this node currently holds in that role, `None` if it left the role
    /// (a Candidate that finished voting has no vote).
    ///
    /// The two votes may have different types: the vote a message was sent under is an
    /// `UncommittedVote`/`CommittedVote`, while the vote this node holds may be the
    /// application's `C::Vote`. They are therefore compared by leader id.
    fn does_vote_match<V, W>(role: &str, sent_vote: &V, my_vote: Option<&W>, msg: impl fmt::Display) -> bool
    where
        V: RaftVote,
        W: RaftVote<LeaderId = V::LeaderId>,
    {
        let Some(my_vote) = my_vote else {
            tracing::warn!(
                "A message will be ignored because this node is no longer {}: \
                 msg sent by vote: {}; when ({})",
                role,
                sent_vote,
                msg
            );
            return false;
        };

        if sent_vote.leader_id() != my_vote.leader_id() {
            tracing::warn!(
                "A message will be ignored because {} vote changed: \
                msg sent by vote: {}; current my vote: {}; when ({})",
                role,
                sent_vote,
                my_vote,
                msg
            );
            return false;
        }

        true
    }

    /// Broadcast heartbeat to all followers with per-follower matching log ids.
    ///
    /// This method validates the session and sends heartbeat events only if the current
    /// session matches the requested session (no leader change or membership change).
    fn broadcast_heartbeat(&mut self, session_id: ReplicationSessionId<C>, bypass_min_interval: bool) {
        // Lazy get the progress data for heartbeat. If the leader changes or replication
        // config changes, no need to send heartbeat.
        let Ok(lh) = self.engine.try_leader_handler() else {
            // No longer a leader
            return;
        };

        if lh.replication_session_id() != session_id {
            // Session changed, skip heartbeat
            return;
        }

        // With relaxed reads, followers apply only what this leader has applied.
        let cluster_committed = lh.state.follower_apply_bound(self.config.get_enable_relaxed_read());
        let now = C::now();
        let round = lh.leader.next_heartbeat_round();
        let min_interval = Duration::from_millis(self.config.heartbeat_min_interval());
        let leader = &*lh.leader;
        let events = leader
            .progress
            .iter()
            .filter(|progress_entry| progress_entry.id != self.id)
            .filter(|progress_entry| {
                bypass_min_interval || leader.need_heartbeat(&progress_entry.id, now, min_interval)
            })
            .map(|progress_entry| {
                (progress_entry.id.clone(), HeartbeatEvent {
                    time: SendStamp::new(now, round),
                    matching: progress_entry.matching.clone(),
                    cluster_committed: cluster_committed.clone(),
                })
            });

        self.heartbeat_handle.broadcast(events);
    }

    /// Creates a new replication context and its associated cancellation channel.
    ///
    /// Returns the context for the replication task and the sender half of the
    /// cancellation channel. Dropping the sender signals the task to stop.
    fn new_replication_context(
        &self,
        leader_vote: CommittedVoteOf<C>,
        stream_id: StreamId,
        target: C::NodeId,
    ) -> (ReplicationContext<C>, WatchSenderOf<C, ()>) {
        let (cancel_tx, cancel_rx) = C::watch_channel(());
        let (backoff_reset_tx, _) = C::watch_channel(());
        let ctx = ReplicationContext {
            id: self.id.clone(),
            target,
            leader_vote,
            stream_id,
            config: self.config.clone(),
            tx_notify: self.notifications.sender(),
            local_io_completion_tx: self.local_io_completion_tx.clone(),
            cancel_rx,
            backoff_reset_tx,
            replicate_batch: self.shared_replicate_batch.clone(),
            quorum_loss_probe_rx: self.quorum_loss_probe_tx.subscribe(),
        };
        (ctx, cancel_tx)
    }

    /// Close the replication stream `s` to `target`.
    ///
    /// The task stops at its next cancellation check, after the log read it may be running, but
    /// lets the transport finish the requests in flight first. No log is purged until the task
    /// reads the log no more, which it reports with [`Notification::ReplicationStopped`] without
    /// waiting for the transport, and which its join reports again once it has returned; see
    /// [`Self::lingering_replications`].
    fn close_replication(&mut self, target: &C::NodeId, mut s: ReplicationHandle<C>) {
        let Some(handle) = s.join_handle.take() else {
            return;
        };

        // Drop sender to notify the task to shutdown
        drop(s.replicate_tx);
        drop(s.cancel_tx);
        drop(s.backoff_reset_tx);

        let stream_id = s.stream_id;
        self.lingering_replications.push(stream_id);

        let target = target.clone();
        let tx_notify = self.notifications.sender();
        #[allow(clippy::let_underscore_future)]
        let _ = C::spawn(async move {
            tracing::debug!("joining removed replication: {}", target);
            let _x = handle.await;
            tracing::info!("done joining removed replication: {}", target);
            let stopped = Notification::ReplicationStopped { stream_id, target };
            tx_notify.send(stopped).await.ok();
        });
    }

    /// Run [`Command::UpdateIOProgress`].
    fn run_update_io_progress(&mut self, io_id: IOId<C>) {
        self.record_io_submission(&io_id);
        self.local_io_completion_tx.complete(io_id, IOCompletionKind::UpdateIOProgress);
    }

    /// Run [`Command::AppendEntries`].
    async fn run_append_entries(
        &mut self,
        committed_vote: CommittedVoteOf<C>,
        entries: BatchOf<C, EntryOf<C>>,
    ) -> Result<(), StorageError<C>> {
        let last_log_id = entries.last().unwrap().log_id();
        let last_log_index = last_log_id.index();
        tracing::debug!("AppendEntries: {}", entries.as_ref().display_n(10));

        let entry_count = entries.len() as u64;

        // Record to internal histogram
        self.runtime_stats.append_batch.record(entry_count);

        // Record to external metrics recorder
        if let Some(r) = &self.metrics_recorder {
            r.record_append_batch(entry_count);
        }

        let io_id = IOId::new_log_io(committed_vote.clone(), Some(last_log_id.clone()));
        let callback = IOFlushed::for_append(committed_vote, last_log_id, self.local_io_completion_tx.clone());
        self.record_io_submission(&io_id);
        self.runtime_stats.record_log_stage_now(Stage::Submitted, last_log_index + 1);

        // Submit IO request, do not wait for the response.
        self.log_store.append(entries, callback).await.sto_write_logs()?;

        if self.config.broadcast_submitted_on_append() {
            self.io_broadcast.submitted.send_if_greater(io_id);
        }

        Ok(())
    }

    /// Run [`Command::SaveVote`].
    async fn run_save_vote(&mut self, vote: VoteOf<C>) -> Result<(), StorageError<C>> {
        let io_id = IOId::new(&vote);
        self.record_io_submission(&io_id);
        self.log_store.save_vote(&vote).await.sto_write_vote()?;
        self.local_io_completion_tx.complete(io_id, IOCompletionKind::UpdateIOProgress);

        Ok(())
    }

    /// Run [`Command::PurgeLog`].
    ///
    /// Skips the purge if a later purge with a greater or equal `upto` has already been submitted.
    /// This can happen when an earlier purge waited in [`EngineOutput::postponed_commands`] while
    /// a later purge ran from the main queue; because [`RaftLogStorage::purge`] removes all logs
    /// through `upto`, the earlier purge is already covered and must not move `purge_progress`
    /// backward.
    ///
    /// [`EngineOutput::postponed_commands`]: crate::engine::EngineOutput::postponed_commands
    async fn run_purge_log(&mut self, upto: LogIdOf<C>) -> Result<(), StorageError<C>> {
        if Some(&upto) <= self.engine.state.purge_progress().submitted() {
            tracing::debug!(
                "skip PurgeLog({}): already submitted up to {}",
                upto,
                self.engine.state.purge_progress().submitted().display()
            );
            return Ok(());
        }

        self.engine.state.purge_progress_mut().submit(upto.clone());
        self.log_store.purge(upto.clone()).await.sto_write_logs()?;

        self.discard_client_responders_upto(upto.index());

        self.notifications.enqueue(Notification::LogPurged { upto });

        Ok(())
    }

    /// Fail responders through `upto` when their log outcomes are unknown.
    fn discard_client_responders_upto(&mut self, upto: u64) {
        // Another node may have committed these logs before the snapshot superseded them.
        let leader_id = self.current_leader();
        let leader_node = self.get_leader_node(leader_id.clone());
        for (log_index, tx) in self.client_responders.drain_upto(upto) {
            tx.on_complete(Err(ClientWriteError::LogEntryDiscarded(ForwardToLeader {
                leader_id: leader_id.clone(),
                leader_node: leader_node.clone(),
                reason: ForwardReason::NotLeader,
            })));
            tracing::debug!("sent LogEntryDiscarded for discarded log_index: {}", log_index);
        }
    }

    /// Run [`Command::TruncateLog`].
    async fn run_truncate_log(&mut self, after: Option<LogIdOf<C>>) -> Result<(), StorageError<C>> {
        self.log_store.truncate_after(after.clone()).await.sto_write_logs()?;

        // The stages of the discarded logs must not describe the logs written in their place.
        self.runtime_stats.truncate_log_stages(after.next_index());

        // Inform clients waiting for logs to be applied.
        let leader_id = self.current_leader();
        let leader_node = self.get_leader_node(leader_id.clone());

        for (log_index, tx) in self.client_responders.drain_from(after.next_index()) {
            tx.on_complete(Err(ClientWriteError::LogEntryDiscarded(ForwardToLeader {
                leader_id: leader_id.clone(),
                leader_node: leader_node.clone(),
                reason: ForwardReason::NotLeader,
            })));

            tracing::debug!("sent LogEntryDiscarded for truncated log_index: {}", log_index);
        }

        Ok(())
    }

    /// Run [`Command::SaveCommittedAndApply`].
    async fn run_save_committed_and_apply(
        &mut self,
        already_applied: Option<LogIdOf<C>>,
        upto: LogIdOf<C>,
    ) -> Result<(), Fatal<C>> {
        self.runtime_stats.record_log_stage_now(Stage::Committed, upto.index() + 1);

        self.engine.state.apply_progress_mut().submit(upto.clone());

        self.log_store.save_committed(Some(upto.clone())).await.sto_write()?;

        let first = self.engine.state.get_log_id(already_applied.next_index()).unwrap();
        self.apply_to_state_machine(first, upto).await?;

        Ok(())
    }

    /// Run [`Command::ReplicateSnapshot`].
    async fn run_replicate_snapshot(
        &mut self,
        leader_vote: CommittedVoteOf<C>,
        target: C::NodeId,
        inflight_id: InflightId,
    ) {
        let membership = self.engine.state.membership_state.effective_membership();
        let receives_logs = membership.receives_logs(&target);
        if !receives_logs {
            return;
        }
        let node = self.replications.get(&target).expect("replication to target node exists");

        let snapshot_reader = self.sm_handle.new_snapshot_reader();
        let stream_id = node.stream_id;
        let (replication_task_context, cancel_tx) =
            self.new_replication_context(leader_vote, stream_id, target.clone());

        let target_node = membership.get_node(&target).unwrap().node;
        let snapshot_network = {
            let mut factory = self.network_factory.lock().await;
            factory.new_snapshot_client(target.clone(), target_node).await
        };

        let handle = SnapshotTransmitter::<C, NF, SM>::spawn(
            replication_task_context,
            snapshot_network,
            snapshot_reader,
            inflight_id,
            cancel_tx,
        );

        let node = self.replications.get_mut(&target).expect("replication to target node exists");
        node.snapshot_transmit_handle = Some(handle);
    }

    /// Run [`Command::CloseReplicationStreams`].
    fn run_close_replication_streams(&mut self) {
        self.heartbeat_handle.close_workers();

        let left = std::mem::take(&mut self.replications);
        for (target, s) in left {
            self.close_replication(&target, s);
        }
    }

    /// Run [`Command::RebuildReplicationStreams`].
    async fn run_rebuild_replication_streams(
        &mut self,
        leader_vote: CommittedVoteOf<C>,
        targets: Vec<TargetProgress<C>>,
        close_old_streams: bool,
    ) {
        {
            let mut factory = self.network_factory.lock().await;
            self.heartbeat_handle
                .spawn_workers::<NF>(
                    leader_vote.clone(),
                    &mut *factory,
                    &self.notifications.sender(),
                    &targets,
                    close_old_streams,
                )
                .await;
        }

        let mut new_replications = BTreeMap::new();

        for prog in targets.iter() {
            let target = &prog.progress.id;

            let membership = self.engine.state.membership_state.effective_membership();
            let receives_logs = membership.receives_logs(target);
            if !receives_logs {
                continue;
            }
            let removed = self.replications.remove(target);

            // A stream serves one stream id and the node metadata its client was created from. The
            // engine gives a target a new stream id when its metadata changes, such as a new
            // address from `SetNodes`, and drops the request the old stream had in flight.
            let handle = match removed {
                Some(removed)
                    if !close_old_streams
                        && removed.stream_id == prog.progress.data.stream_id
                        && removed.node == prog.target_node =>
                {
                    Some(removed)
                }
                Some(removed) => {
                    debug_assert!(
                        close_old_streams || removed.stream_id != prog.progress.data.stream_id,
                        "the node of target {} changed without a new stream id",
                        target
                    );
                    self.close_replication(target, removed);
                    None
                }
                None => None,
            };

            let handle = if let Some(handle) = handle {
                handle
            } else {
                self.spawn_replication_stream(leader_vote.clone(), prog).await
            };

            new_replications.insert(target.clone(), handle);
        }

        tracing::debug!("removing unused replications");

        let left = std::mem::replace(&mut self.replications, new_replications);

        for (target, s) in left {
            self.close_replication(&target, s);
        }
    }

    /// Run [`Command::StateMachine`], forwarding the inner command to the state machine worker.
    async fn run_state_machine(&mut self, command: sm::Command<C, SM>) -> Result<(), Fatal<C>> {
        let io_id = command.get_log_progress();
        let snapshot_log_id = command.get_snapshot_progress();

        // A submitted snapshot permits later applies before its PurgeLog runs.
        // Remove covered responders before advancing apply progress.
        if let Some(log_id) = &snapshot_log_id {
            self.discard_client_responders_upto(log_id.index());
        }

        // A full snapshot may end inside the local log, behind log I/O already submitted from the
        // same leader. The snapshot does not shorten the log, so log progress must not move back.
        // `accept_log_io()` and the completion `try_flush()` keep the other cursors monotonic too.
        if let Some(io_id) = io_id {
            self.engine.state.log_progress_mut().try_submit(io_id);
        }

        // If this command update the last-applied log id, mark it as submitted(to state machine).
        if let Some(log_id) = command.get_apply_progress() {
            self.engine.state.apply_progress_mut().submit(log_id);
        }

        if let Some(log_id) = snapshot_log_id {
            self.engine.state.snapshot_progress_mut().submit(log_id);
        }

        // Just forward a state machine command to the worker.
        self.send_sm_command(command).await
    }

    /// Send a command while draining notifications to prevent a cyclic channel wait.
    ///
    /// With unbounded state-machine buffering disabled, RaftCore sends through a bounded
    /// command channel. The worker can block on the bounded notification channel before
    /// receiving its next command. If both channels fill, awaiting only the command send
    /// deadlocks: RaftCore waits for the worker to receive a command, while the worker
    /// waits for RaftCore to receive a notification.
    ///
    /// Keep polling the same send future while receiving and handling notifications.
    /// This frees notification capacity so the worker can finish reporting and receive
    /// another command, allowing the send to complete. Also poll shutdown so a blocked
    /// send can stop promptly.
    ///
    /// Notification handlers may enqueue engine commands. Defer their execution to the
    /// outer command loop until this send finishes. Running them here could start
    /// another state-machine send before this command, breaking command order.
    async fn send_sm_command(&mut self, command: sm::Command<C, SM>) -> Result<(), Fatal<C>> {
        let send = self.sm_handle.send(command);
        let mut send = std::pin::pin!(send);
        loop {
            let selected = C::select3(self.rx_control.changed(), send.as_mut(), self.notifications.recv()).await;
            match selected {
                // A wake-up: the top of the main loop, reached after this round, reads the
                // switches.
                Select3::First(Ok(())) => {}
                Select3::First(Err(_)) | Select3::Third(None) => return Err(Fatal::Stopped),
                Select3::Second(Ok(())) => return Ok(()),
                // RaftCore sends `sm::Command` messages over a channel to the state machine task,
                // which applies log entries and installs snapshots. If a storage operation fails,
                // the task records the error on the local I/O completion watch before dropping
                // the receiving end of that command channel.
                //
                // This loop does not wait on the completion watch, so the command send can fail
                // before RaftCore has read the error. Read it directly from the watch.
                Select3::Second(Err(_)) => {
                    let first_error = self.local_io_completion_rx.borrow_watched().as_ref().err().cloned();
                    if let Some(error) = first_error {
                        return Err(Fatal::StorageError(error));
                    }
                    tracing::error!("the state machine worker stopped, RaftCore stops");
                    return Err(Fatal::Stopped);
                }
                Select3::Third(Some(notify)) => self.handle_notification(notify)?,
            }
        }
    }

    /// Announce the accepted I/O to replication and advance the engine's submitted cursor.
    ///
    /// Mark the I/O submitted before calling storage so an inline `append()` callback reports
    /// completion for an I/O ID the engine already considers submitted.
    fn record_io_submission(&mut self, io_id: &IOId<C>) {
        self.io_broadcast.accepted.send_if_greater(io_id.clone());
        self.engine.state.log_progress_mut().submit(io_id.clone());
    }

    /// Schedule the candidate's own grant for delivery after its vote I/O is flushed.
    fn schedule_self_vote_response(&mut self, vote: &VoteOf<C>) {
        let resp = VoteResponse::new(vote, None, true);
        let candidate_vote = vote.to_non_committed();
        let notification = Notification::VoteResponse {
            target: self.id.clone(),
            resp,
            candidate_vote,
        };
        let io_id = IOId::new(vote);
        let send_notification = Command::SendNotification {
            when: Some(Condition::IOFlushed { io_id }),
            notification,
        };
        self.engine.output.prepend_command(send_notification);
    }
}

impl<C, N, LS, SM> RaftRuntime<C, SM> for RaftCore<C, N, LS, SM>
where
    C: RaftTypeConfig,
    N: RaftNetworkFactory<C>,
    N::Network: NetSnapshot<C, SnapshotData = SM::SnapshotData>,
    LS: RaftLogStorage<C>,
    SM: RaftStateMachine<C>,
{
    async fn run_command(&mut self, cmd: Command<C, SM>) -> Result<Option<Command<C, SM>>, Fatal<C>> {
        // tracing::debug!("RAFT_event id={:<2} trycmd: {}", self.id, cmd);

        let condition = cmd.condition();
        tracing::debug!("condition: {:?}", condition);

        if let Some(condition) = condition {
            if condition.is_met(&self.engine.state.io_state) {
                // continue run the command
            } else {
                tracing::debug!("{} is not yet met, postpone cmd: {}", condition, cmd);
                return Ok(Some(cmd));
            }
        }

        if matches!(cmd, Command::PurgeLog { .. }) && !self.lingering_replications.is_empty() {
            tracing::debug!(
                "the lingering replications {} may still read the log, postpone cmd: {}",
                self.lingering_replications.display(),
                cmd
            );
            return Ok(Some(cmd));
        }

        tracing::debug!("RAFT_event id={:<2}    cmd: {}", self.id, cmd);

        // Record command execution
        self.runtime_stats.record_command(cmd.name());

        match cmd {
            Command::UpdateIOProgress { io_id, .. } => self.run_update_io_progress(io_id),
            Command::AppendEntries {
                committed_vote,
                entries,
            } => self.run_append_entries(committed_vote, entries).await?,
            Command::SaveVote { vote } => self.run_save_vote(vote).await?,
            Command::PurgeLog { upto, .. } => self.run_purge_log(upto).await?,
            Command::TruncateLog { after } => self.run_truncate_log(after).await?,
            Command::SendVote { vote_req } => {
                self.schedule_self_vote_response(&vote_req.vote);
                self.spawn_parallel_vote_requests(&vote_req, VoteRequestKind::Vote).await;
            }
            Command::SendPreVote { vote_req } => {
                self.spawn_parallel_vote_requests(&vote_req, VoteRequestKind::PreVote).await;
            }
            Command::ReplicateCommitted { committed } => {
                self.io_broadcast.committed.send_if_greater(committed);
            }
            Command::BroadcastHeartbeat {
                session_id,
                bypass_min_interval,
            } => self.broadcast_heartbeat(session_id, bypass_min_interval),
            Command::SaveCommittedAndApply { already_applied, upto } => {
                self.run_save_committed_and_apply(already_applied, upto).await?
            }
            Command::Replicate { req, target } => {
                let membership = self.engine.state.membership_state.effective_membership();
                let receives_logs = membership.receives_logs(&target);
                if receives_logs {
                    let node = self.replications.get(&target).expect("replication to target node exists");
                    node.replicate_tx.send(Some(req)).ok();
                }
            }
            Command::ClearReplicate { target, inflight_id } => {
                if let Some(node) = self.replications.get(&target) {
                    node.replicate_tx.send(Some(Replicate::new_clear(inflight_id))).ok();
                }
            }
            Command::ReplicateSnapshot {
                leader_vote,
                target,
                inflight_id,
            } => self.run_replicate_snapshot(leader_vote, target, inflight_id).await,
            Command::BroadcastTransferLeader { req } => self.broadcast_transfer_leader(req).await,
            Command::CloseReplicationStreams => self.run_close_replication_streams(),
            Command::FailPendingReads => self.fail_pending_reads(),
            Command::RebuildReplicationStreams {
                leader_vote,
                targets,
                close_old_streams,
            } => {
                self.run_rebuild_replication_streams(leader_vote, targets, close_old_streams).await;
            }
            Command::StateMachine { command } => self.run_state_machine(command).await?,
            Command::Respond { resp, .. } => {
                if let Some(notification) = resp.send() {
                    self.notifications.enqueue(notification);
                }
            }
            Command::SendNotification { notification, .. } => self.notifications.enqueue(notification),
        }

        Ok(None)
    }
}

#[cfg(test)]
mod tests {
    use std::fmt;
    use std::sync::Arc;
    use std::time::Duration;

    use maplit::btreemap;
    use maplit::btreeset;
    use openraft_rt_tokio::TokioRuntime;

    use super::VoteRequestKind;
    use super::apply_membership_to_payload;
    use crate::Membership;
    use crate::core::raft_msg::membership_payloads::MembershipPayloads;
    use crate::engine::testing::log_id;
    use crate::entry::RaftPayload;
    use crate::errors::Timeout;
    use crate::impls::ChangeMembers;
    use crate::storage::AtLogPosition;
    use crate::type_config::TypeConfigExt;
    use crate::type_config::alias::MembershipStateOf;

    #[derive(Debug, PartialEq)]
    #[cfg_attr(feature = "serde", derive(serde::Deserialize, serde::Serialize))]
    struct TestPayload {
        normal: Option<u64>,
        membership: Option<Membership<u64, ()>>,
    }

    impl fmt::Display for TestPayload {
        fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
            write!(f, "normal={:?}, membership={:?}", self.normal, self.membership)
        }
    }

    impl RaftPayload for TestPayload {
        type D = u64;
        type Membership = Membership<u64, ()>;

        fn blank() -> Self {
            Self {
                normal: None,
                membership: None,
            }
        }

        fn with_normal(mut self, data: u64) -> Self {
            self.normal = Some(data);
            self
        }

        fn with_membership(mut self, membership: Membership<u64, ()>) -> Self {
            self.membership = Some(membership);
            self
        }

        fn get_membership(&self) -> Option<Membership<u64, ()>> {
            self.membership.clone()
        }
    }

    crate::declare_raft_types!(
        TestConfig:
            D = u64,
            R = (),
            Node = (),
            Payload = TestPayload,
            ErrorSource = anyerror::AnyError,
            AsyncRuntime = TokioRuntime,
    );

    fn membership_state(current: Membership<u64, ()>) -> MembershipStateOf<TestConfig> {
        let position = Some(Arc::new(AtLogPosition::new(log_id(1, 1, 1), current)));
        MembershipStateOf::<TestConfig>::new(position.clone(), position)
    }

    #[test]
    fn membership_change_replaces_payload_membership() {
        let current = Membership::new_with_defaults(vec![btreeset! {1}], []);
        let membership_state = membership_state(current);

        let input_membership = Membership::new_with_defaults(vec![btreeset! {9}], []);
        let payload = TestPayload {
            normal: Some(7),
            membership: Some(input_membership),
        };

        let payloads = MembershipPayloads::<TestConfig>::Uniform(payload);
        let changes = ChangeMembers::AddNodes(btreemap! {2 => ()});
        let result = apply_membership_to_payload::<TestConfig>(&membership_state, changes, false, payloads, |_| Ok(()));
        let actual = result.unwrap();

        let expected_membership = Membership::new_with_defaults(vec![btreeset! {1}], btreeset! {2});
        let expected = TestPayload {
            normal: Some(7),
            membership: Some(expected_membership),
        };
        assert_eq!(expected, actual);
    }

    #[test]
    fn membership_change_from_blank_payload_creates_membership_payload() {
        let current = Membership::new_with_defaults(vec![btreeset! {1}], []);
        let membership_state = membership_state(current);

        let payloads = MembershipPayloads::<TestConfig>::Uniform(TestPayload::blank());
        let changes = ChangeMembers::AddNodes(btreemap! {2 => ()});
        let result = apply_membership_to_payload::<TestConfig>(&membership_state, changes, false, payloads, |_| Ok(()));
        let actual = result.unwrap();

        let expected_membership = Membership::new_with_defaults(vec![btreeset! {1}], btreeset! {2});
        let expected = TestPayload {
            normal: None,
            membership: Some(expected_membership),
        };
        assert_eq!(expected, actual);
    }

    /// Replacing the voters computes a joint membership, so the joint payload carries it and the
    /// uniform payload goes back to the caller with the exact target membership.
    #[test]
    fn joint_membership_selects_joint_payload() {
        let current = Membership::new_with_defaults(vec![btreeset! {1, 2, 3}], btreeset! {4, 5});
        let membership_state = membership_state(current);

        let (unused_tx, mut unused_rx) = TestConfig::oneshot();
        let payloads = MembershipPayloads::<TestConfig>::JointOrUniform {
            joint: TestPayload::normal(1),
            uniform: TestPayload::normal(2),
            unused_tx,
        };

        let changes = ChangeMembers::ReplaceAllVoters(btreeset! {3, 4, 5});
        let result = apply_membership_to_payload::<TestConfig>(&membership_state, changes, false, payloads, |_| Ok(()));
        let actual = result.unwrap();

        let joint_membership = Membership::new_with_defaults(vec![btreeset! {1, 2, 3}, btreeset! {3, 4, 5}], []);
        let expected = TestPayload {
            normal: Some(1),
            membership: Some(joint_membership),
        };
        assert_eq!(expected, actual);

        let returned = unused_rx.try_recv().unwrap();
        let target = Membership::new_with_defaults(vec![btreeset! {3, 4, 5}], []);
        let expected = TestPayload {
            normal: Some(2),
            membership: Some(target),
        };
        let expected = Some(expected);
        assert_eq!(expected, returned);
    }

    /// Adding a node moves no voter, so the computed membership is uniform and the uniform
    /// payload carries it. The caller gets `None` back, because no second step follows.
    #[test]
    fn uniform_membership_selects_uniform_payload() {
        let current = Membership::new_with_defaults(vec![btreeset! {1}], []);
        let membership_state = membership_state(current);

        let (unused_tx, mut unused_rx) = TestConfig::oneshot();
        let payloads = MembershipPayloads::<TestConfig>::JointOrUniform {
            joint: TestPayload::normal(1),
            uniform: TestPayload::normal(2),
            unused_tx,
        };

        let changes = ChangeMembers::AddNodes(btreemap! {2 => ()});
        let result = apply_membership_to_payload::<TestConfig>(&membership_state, changes, false, payloads, |_| Ok(()));
        let actual = result.unwrap();

        let expected_membership = Membership::new_with_defaults(vec![btreeset! {1}], btreeset! {2});
        let expected = TestPayload {
            normal: Some(2),
            membership: Some(expected_membership),
        };
        assert_eq!(expected, actual);

        let returned = unused_rx.try_recv().unwrap();
        assert_eq!(None, returned);
    }

    /// A timed-out Vote or Pre-Vote request names its own RPC.
    #[test]
    fn vote_request_timeout_names_its_rpc() {
        let timeout = |kind: VoteRequestKind| {
            let err = Timeout::<TestConfig> {
                action: kind.rpc_type(),
                id: 1,
                target: 2,
                timeout: Duration::from_millis(5),
            };
            err.to_string()
        };

        assert_eq!(timeout(VoteRequestKind::Vote), "timeout after 5ms when Vote 1->2");
        assert_eq!(timeout(VoteRequestKind::PreVote), "timeout after 5ms when PreVote 1->2");
    }
}

#[cfg(test)]
mod command_test;
