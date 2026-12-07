use std::future::Future;
use std::io;
use std::ops::RangeBounds;

use futures_util::poll;

use super::*;
use crate::core::io_flush_tracking::IoProgressWatcher;
use crate::core::sm::command_receiver::CommandReceiver;
use crate::core::sm::worker::Worker;
use crate::engine::testing::UTConfig;
use crate::engine::testing::log_id;
use crate::network::RaftNetworkV2;
use crate::raft::AppendResult;
use crate::raft::SnapshotResponse;
use crate::storage::IOCompletionKind;
use crate::storage::IOCompletionSender;
use crate::storage::LogState;
use crate::storage::RaftStateMachine;
use crate::testing::blank_ent;
use crate::type_config::alias::EntryOf;
use crate::type_config::alias::OneshotReceiverOf;
use crate::type_config::alias::OneshotSenderOf;
use crate::type_config::alias::SnapshotMetaOf;
use crate::type_config::alias::SnapshotOf;
use crate::type_config::alias::StoredMembershipOf;

type C = UTConfig;
type Core = RaftCore<C, NoNetwork, TestLog, TestStateMachine>;

const NOTIFICATION_CAPACITY: usize = 8;

// Hold the worker in an external function while the core admits its next command. A snapshot
// response produced earlier is delivered during that send; no network request runs.
struct NoNetwork;

impl RaftNetworkFactory<C> for NoNetwork {
    type Network = Self;

    async fn new_client(&mut self, _target: u64, _node: &()) -> Self {
        unreachable!()
    }
}

impl RaftNetworkV2<C> for NoNetwork {
    type SnapshotData = ();

    async fn append_entries(
        &mut self,
        _rpc: AppendEntriesRequest<C>,
        _option: RPCOption,
    ) -> Result<AppendResult<C>, crate::errors::RPCError<C>> {
        unreachable!()
    }

    async fn vote(
        &mut self,
        _rpc: VoteRequest<C>,
        _option: RPCOption,
    ) -> Result<VoteResponse<C>, crate::errors::RPCError<C>> {
        unreachable!()
    }

    async fn full_snapshot(
        &mut self,
        _vote: VoteOf<C>,
        _snapshot: SnapshotOf<C, ()>,
        _cancel: impl Future<Output = crate::errors::ReplicationClosed> + OptionalSend + 'static,
        _option: RPCOption,
    ) -> Result<SnapshotResponse<C>, crate::errors::StreamingError<C>> {
        unreachable!()
    }
}

#[derive(Clone, Default)]
struct TestLog {
    vote: Option<VoteOf<C>>,
    fail_vote: bool,
}

impl crate::RaftLogReader<C> for TestLog {
    async fn try_get_log_entries<R>(&mut self, _range: R) -> Result<Vec<EntryOf<C>>, io::Error>
    where R: RangeBounds<u64> + Clone + Debug + OptionalSend {
        Ok((0..=2).filter(|i| _range.contains(i)).map(|i| blank_ent::<C>(1, 1, i)).collect())
    }

    async fn read_vote(&mut self) -> Result<Option<VoteOf<C>>, io::Error> {
        Ok(self.vote)
    }
}

impl RaftLogStorage<C> for TestLog {
    type LogReader = Self;

    async fn get_log_state(&mut self) -> Result<LogState<C>, io::Error> {
        unreachable!()
    }
    async fn get_log_reader(&mut self) -> Self {
        self.clone()
    }
    async fn save_vote(&mut self, vote: &VoteOf<C>) -> Result<(), io::Error> {
        if self.fail_vote {
            return Err(io::Error::other("vote save failed"));
        }
        self.vote = Some(*vote);
        Ok(())
    }
    async fn append<I>(&mut self, _entries: I, _callback: IOFlushed<C>) -> Result<(), io::Error>
    where
        I: IntoIterator<Item = EntryOf<C>> + OptionalSend,
        I::IntoIter: OptionalSend,
    {
        // The test reports completion through the local I/O watch.
        Ok(())
    }
    async fn truncate_after(&mut self, _last: Option<LogIdOf<C>>) -> Result<(), io::Error> {
        unreachable!()
    }
    async fn purge(&mut self, _upto: LogIdOf<C>) -> Result<(), io::Error> {
        Ok(())
    }
}

struct TestStateMachine;

impl RaftStateMachine<C> for TestStateMachine {
    type SnapshotData = ();
    type SnapshotBuilder = ();

    async fn applied_state(&mut self) -> Result<(Option<LogIdOf<C>>, StoredMembershipOf<C>), io::Error> {
        Ok((None, StoredMembershipOf::<C>::default()))
    }

    async fn apply<S>(&mut self, mut entries: S) -> Result<(), io::Error>
    where S: futures_util::Stream<Item = Result<crate::storage::EntryResponder<C>, io::Error>> + Unpin + OptionalSend
    {
        use futures_util::TryStreamExt;
        while let Some((_entry, responder)) = entries.try_next().await? {
            if let Some(responder) = responder {
                responder.send(());
            }
        }
        Ok(())
    }

    async fn get_snapshot_builder(&mut self) -> Self::SnapshotBuilder {}

    async fn install_snapshot(&mut self, _meta: &SnapshotMetaOf<C>, _snapshot: ()) -> Result<(), io::Error> {
        Ok(())
    }

    async fn get_current_snapshot(&mut self) -> Result<Option<SnapshotOf<C, ()>>, io::Error> {
        Ok(None)
    }
}

fn core(id: u64) -> (Core, WatchSenderOf<C, ()>) {
    let config = Arc::new(Config {
        enable_tick: false,
        enable_heartbeat: false,
        enable_elect: false,
        ..Default::default()
    });
    let (tx_api, rx_api) = C::mpsc(8);
    let (tx_install_snapshot, rx_install_snapshot) = C::mpsc(8);
    let (tx_notify, rx_notify) = C::mpsc(NOTIFICATION_CAPACITY);
    let (tx_control, rx_control) = C::watch_channel(());
    let (lease_tx, _) = C::watch_channel(None);
    let initial = IOId::<C>::new(&crate::Vote::new(0, 0));
    let (local_io_completion_tx, local_io_completion_rx) = IOCompletionSender::<C>::channel();
    let (accepted, _) = C::watch_channel(initial.clone());
    let (submitted, _) = C::watch_channel(initial);
    let (committed, _) = C::watch_channel(None);
    let (quorum_loss_probe_tx, _) = C::watch_channel(None);
    let (all, _) = C::watch_channel(RaftMetrics::new_initial(id));
    let (data, _) = C::watch_channel(RaftDataMetrics::default());
    let (server, _) = C::watch_channel(RaftServerMetrics::new_initial(id));
    let (progress, _) = IoProgressWatcher::new();
    let (sm_tx, sm_rx) = C::mpsc(1);
    let log_store = TestLog::default();
    let sm_handle = Worker::spawn(
        id,
        TestStateMachine,
        log_store.clone(),
        tx_notify.clone(),
        local_io_completion_tx.clone(),
        (sm_tx, CommandReceiver::new(sm_rx, false)),
        Span::none(),
    );
    let core = RaftCore {
        id,
        config: config.clone(),
        runtime_config: Arc::new(RuntimeConfig::new(&config)),
        core_state: Default::default(),
        network_factory: Arc::new(C::mutex(NoNetwork)),
        log_store,
        sm_handle,
        engine: Engine::new(RaftState::new(id), crate::engine::EngineConfig::new_default(id)),
        lease_read_state_publisher: LeaseReadStatePublisher::new(lease_tx),
        client_responders: ClientResponderQueue::new(),
        pending_reads: PendingReadQueue::default(),
        pending_read_deadline_notifier: DeadlineNotifier::spawn(tx_notify.clone(), |_| {
            Notification::PendingReadDeadlineReached
        }),
        election_deadline_notifier: DeadlineNotifier::spawn(tx_notify.clone(), |_| {
            Notification::ElectionDeadlineReached
        }),
        heartbeat_deadline_notifier: DeadlineNotifier::spawn(tx_notify.clone(), |i| Notification::Tick { i }),
        replications: Default::default(),
        lingering_replications: Default::default(),
        heartbeat_handle: HeartbeatWorkersHandle::new(id, config.clone()),
        tx_api,
        rx_api: BatchingReceiver::new(rx_api, 8, Duration::ZERO),
        tx_install_snapshot,
        rx_install_snapshot,
        rx_control,
        notifications: NotificationChannel::new(tx_notify, rx_notify),
        local_io_completion_tx,
        local_io_completion_rx,
        io_broadcast: IoBroadcast {
            accepted,
            submitted,
            committed,
        },
        quorum_loss_probe_tx,
        metrics: MetricsChannels {
            all,
            data,
            server,
            progress,
        },
        runtime_stats: RuntimeStats::new(&config, 0),
        shared_replicate_batch: SharedReplicateBatch::new(),
        metrics_recorder: None,
        span: Span::none(),
    };
    (core, tx_control)
}

/// Hold the worker and fill its only command slot with another held external function.
async fn fill_worker(core: &Core) -> (OneshotSenderOf<C, ()>, OneshotSenderOf<C, ()>) {
    let (started_tx, started) = C::oneshot();
    let (release, wait) = C::oneshot::<()>();
    core.sm_handle
        .send(sm::Command::ExternalFunc {
            func: Box::new(move |_| {
                Box::pin(async move {
                    started_tx.send(()).ok();
                    wait.await.ok();
                })
            }),
        })
        .await
        .unwrap();
    started.await.unwrap();
    let (queued_release, queued_wait) = C::oneshot::<()>();
    core.sm_handle
        .send(sm::Command::ExternalFunc {
            func: Box::new(move |_| {
                Box::pin(async move {
                    queued_wait.await.ok();
                })
            }),
        })
        .await
        .unwrap();
    (release, queued_release)
}

fn append(core: &mut Core, committed: bool) -> OneshotReceiverOf<C, AppendResult<C>> {
    let (tx, rx) = C::oneshot();
    core.handle_api_msg(RaftMsg::AppendEntries {
        rpc: AppendEntriesRequest {
            vote: crate::Vote::new_committed(1, 1),
            prev_log_id: None,
            entries: (0..=2).map(|i| blank_ent::<C>(1, 1, i)).collect(),
            leader_commit: committed.then(|| log_id(1, 1, 1)),
        },
        tx,
    });
    rx
}

/// Install a snapshot and take its real worker response without giving it to the core yet.
async fn pending_snapshot(core: &mut Core) -> (OneshotReceiverOf<C, SnapshotResponse<C>>, Notification<C>) {
    let mut appended = append(core, false);
    core.run_engine_commands().await.unwrap();
    core.local_io_completion_tx.complete(
        IOId::new_log_io(crate::Vote::new_committed(1, 1).to_committed(), Some(log_id(1, 1, 2))),
        IOCompletionKind::AppendEntries,
    );
    core.handle_io_completed().unwrap();
    core.run_engine_commands().await.unwrap();
    assert_eq!(Ok(Ok(Some(log_id(1, 1, 2)))), appended.try_recv());

    let (tx, mut response) = C::oneshot();
    core.handle_install_full_snapshot_request(InstallFullSnapshotRequest {
        vote: crate::Vote::new_committed(1, 1),
        snapshot: SnapshotOf::<C, ()> {
            meta: SnapshotMetaOf::<C> {
                last_log_id: Some(log_id(1, 1, 1)),
                last_membership: StoredMembershipOf::<C>::default(),
            },
            snapshot: (),
        },
        tx,
    });
    core.run_engine_commands().await.unwrap();
    let notification = C::timeout(Duration::from_secs(5), core.notifications.recv()).await.unwrap().unwrap();
    assert!(matches!(notification, Notification::StateMachine {
        response: sm::Response::InstallSnapshot(_)
    }));
    assert!(response.try_recv().is_err());
    assert_eq!(1, core.engine.output.pending_responds.on_snapshot.len());
    (response, notification)
}

#[test]
fn responds_satisfied_during_progress_command() {
    C::run(async {
        responds_satisfied_during_command(true, false).await;
    });
}

#[test]
fn responds_satisfied_during_queued_command() {
    C::run(async {
        responds_satisfied_during_command(false, false).await;
    });
}

/// A progress-only pass must release a reply parked by an earlier pass.
#[test]
fn responds_satisfied_during_progress_only_command() {
    C::run(async {
        responds_satisfied_during_command(true, true).await;
    });
}

async fn responds_satisfied_during_command(progress_driven: bool, progress_only: bool) {
    let (mut core, _control) = core(0);
    let (mut response, notification) = pending_snapshot(&mut core).await;
    if progress_driven {
        // Accept the leader's next commit, as handle_append_entries_request does after the logs.
        core.engine.state.update_committed(LogIOId::new(
            crate::Vote::new_committed(1, 1).to_committed(),
            Some(log_id(1, 1, 2)),
        ));
        if !progress_only {
            core.engine.output.push_command(Command::FailPendingReads);
        }
    } else {
        core.handle_api_msg(RaftMsg::ExternalCommand {
            cmd: ExternalCommand::Snapshot,
        });
    }
    if progress_only {
        assert_eq!(0, core.engine.output.len());
    }
    let (release, _queued_release) = fill_worker(&core).await;
    let notify = core.notifications.sender();
    {
        let run = core.run_engine_commands();
        let mut run = std::pin::pin!(run);
        assert!(poll!(run.as_mut()).is_pending());
        notify.send(notification).await.unwrap();
        assert!(poll!(run.as_mut()).is_pending());
        release.send(()).unwrap();
        C::timeout(Duration::from_secs(5), run).await.unwrap().unwrap();
    }
    assert_eq!(
        Ok(SnapshotResponse::new(crate::Vote::new_committed(1, 1))),
        response.try_recv(),
        "the satisfied snapshot reply must be sent before the command runner returns"
    );
    assert!(
        core.engine.output.postponed_commands.is_empty(),
        "the purge made ready during the send must run before return"
    );
}

/// Establish the elected single-voter state without starting replication tasks.
fn elect(core: &mut Core, term: u64) {
    let vote = crate::Vote::new_committed(term, 1);
    core.engine.state.vote.update(C::now(), Duration::from_millis(500), vote);
    core.log_store.vote = Some(vote);
    let membership = Arc::new(crate::StoredMembership::new(
        None,
        crate::Membership::new_with_defaults(vec![maplit::btreeset! {1}], []),
    ));
    core.engine.state.membership_state = crate::MembershipState::new(membership.clone(), membership);
    core.engine.testing_new_leader();
}

/// A higher-vote notification consumed during the final apply send must persist its vote before
/// the command runner returns to the idle wait.
#[test]
fn commands_enqueued_during_progress_command() {
    C::run(async {
        let (mut core, _control) = core(1);
        let (release, _queued_release) = fill_worker(&core).await;
        elect(&mut core, 1);
        let vote = crate::Vote::new_committed(1, 1);
        core.engine.try_leader_handler().unwrap().leader_append_entries(vec![PayloadOf::<C>::blank(); 3]);
        core.run_engine_commands().await.unwrap();
        core.local_io_completion_tx.complete(
            IOId::new_log_io(vote.to_committed(), Some(log_id(1, 1, 2))),
            IOCompletionKind::AppendEntries,
        );
        core.handle_io_completed().unwrap();
        let notify = core.notifications.sender();
        let higher = crate::Vote::new(2, 2);
        {
            let run = core.run_engine_commands();
            let mut run = std::pin::pin!(run);
            assert!(poll!(run.as_mut()).is_pending());
            notify
                .send(Notification::HigherVote {
                    target: 2,
                    higher,
                    leader_vote: crate::Vote::new_committed(1, 1).to_committed(),
                })
                .await
                .unwrap();
            assert!(poll!(run.as_mut()).is_pending());
            release.send(()).unwrap();
            C::timeout(Duration::from_secs(5), run).await.unwrap().unwrap();
        }
        assert_eq!(
            Some(higher),
            core.log_store.vote,
            "the higher vote must be persisted before the command runner returns"
        );
        assert_eq!(0, core.engine.output.len());
    });
}

/// Waiting for previous log I/O must not spin or let the following reply pass the barrier.
#[test]
fn postponed_command_returns_without_spinning() {
    C::run(async {
        let (mut core, _control) = core(0);
        let mut first = append(&mut core, false);
        core.run_engine_commands().await.unwrap();
        assert!(first.try_recv().is_err());

        let (tx, mut second) = C::oneshot();
        core.handle_api_msg(RaftMsg::AppendEntries {
            rpc: AppendEntriesRequest {
                vote: crate::Vote::new_committed(2, 1),
                prev_log_id: Some(log_id(1, 1, 2)),
                entries: vec![],
                leader_commit: None,
            },
            tx,
        });
        core.run_engine_commands().await.unwrap();
        assert!(matches!(
            core.engine.output.iter_commands().next(),
            Some(Command::UpdateIOProgress { .. })
        ));
        assert!(second.try_recv().is_err());

        // Processing the vote-save notifications also flushes the preceding log writes. Only then
        // may UpdateIOProgress and the append replies run.
        core.process_notification(8).await.unwrap();
        assert_eq!(Ok(Ok(Some(log_id(1, 1, 2)))), first.try_recv());
        core.process_notification(8).await.unwrap();
        assert_eq!(Ok(Ok(Some(log_id(1, 1, 2)))), second.try_recv());
        assert_eq!(0, core.engine.output.len());
        core.run_engine_commands().await.unwrap();

        // After the barrier is gone, a successful apply must also stop with no queued work.
        let (tx, mut response) = C::oneshot();
        core.handle_api_msg(RaftMsg::AppendEntries {
            rpc: AppendEntriesRequest {
                vote: crate::Vote::new_committed(2, 1),
                prev_log_id: Some(log_id(1, 1, 2)),
                entries: vec![],
                leader_commit: Some(log_id(1, 1, 2)),
            },
            tx,
        });
        core.run_engine_commands().await.unwrap();
        assert_eq!(Ok(Ok(Some(log_id(1, 1, 2)))), response.try_recv());
        assert_eq!(
            Some(&log_id(1, 1, 2)),
            core.engine.state.io_state().apply_progress.submitted()
        );
        assert!(core.engine.next_progress_driven_command().is_none());
        let notification = C::timeout(Duration::from_secs(5), core.notifications.recv()).await.unwrap().unwrap();
        assert!(matches!(notification, Notification::StateMachine {
            response: sm::Response::Apply(_)
        }));
        core.handle_notification(notification).unwrap();
        core.run_engine_commands().await.unwrap();
    });
}

#[test]
fn responds_satisfied_while_flushing_notifications() {
    C::run(async {
        let (mut core, _control) = core(0);
        let (mut response, notification) = pending_snapshot(&mut core).await;
        let notify = core.notifications.sender();
        notify.send(notification).await.unwrap();
        for i in 1..NOTIFICATION_CAPACITY {
            notify.send(Notification::Tick { i: i as u64 }).await.unwrap();
        }
        core.notifications.enqueue(Notification::Tick { i: 0 });
        C::timeout(Duration::from_secs(5), core.run_engine_commands()).await.unwrap().unwrap();
        assert_eq!(
            Ok(SnapshotResponse::new(crate::Vote::new_committed(1, 1))),
            response.try_recv(),
            "the snapshot reply satisfied during notification flush must be sent before runner return"
        );
    });
}

#[test]
fn failed_send_does_not_release_pending_response() {
    C::run(async {
        let (mut core, control) = core(0);
        let (mut response, notification) = pending_snapshot(&mut core).await;
        core.engine.state.update_committed(LogIOId::new(
            crate::Vote::new_committed(1, 1).to_committed(),
            Some(log_id(1, 1, 2)),
        ));
        let (_active, _queued) = fill_worker(&core).await;
        let notify = core.notifications.sender();
        let result = {
            let run = core.run_engine_commands();
            let mut run = std::pin::pin!(run);
            assert!(poll!(run.as_mut()).is_pending());
            notify.send(notification).await.unwrap();
            assert!(poll!(run.as_mut()).is_pending());
            drop(control);
            C::timeout(Duration::from_secs(5), run).await.unwrap()
        };
        assert!(matches!(result, Err(Fatal::Stopped)));
        assert!(
            response.try_recv().is_err(),
            "a failed send must not release the parked snapshot reply"
        );
        assert_eq!(1, core.engine.output.pending_responds.on_snapshot.len());
    });
}

/// Purging a ready snapshot flushes LogPurged; receiving a higher vote to free that channel
/// must not leave SaveVote queued just because no progress-driven command is ready.
#[test]
fn commands_enqueued_during_postponed_command() {
    C::run(async {
        let (mut core, _control) = core(1);
        let (_response, notification) = pending_snapshot(&mut core).await;
        elect(&mut core, 2);
        core.engine.try_leader_handler().unwrap().leader_append_entries(vec![PayloadOf::<C>::blank()]);
        core.run_engine_commands().await.unwrap();
        core.handle_notification(notification).unwrap();
        let notify = core.notifications.sender();
        let higher = crate::Vote::new(3, 2);
        notify
            .send(Notification::HigherVote {
                target: 2,
                higher,
                leader_vote: crate::Vote::new_committed(2, 1).to_committed(),
            })
            .await
            .unwrap();
        for i in 1..NOTIFICATION_CAPACITY {
            notify.send(Notification::Tick { i: i as u64 }).await.unwrap();
        }
        assert_eq!(0, core.engine.output.len());
        assert_eq!(1, core.engine.output.postponed_commands.len());
        assert!(core.engine.next_progress_driven_command().is_none());
        C::timeout(Duration::from_secs(5), core.run_engine_commands()).await.unwrap().unwrap();
        assert_eq!(
            Some(higher),
            core.log_store.vote,
            "the higher vote received during purge must be persisted before return"
        );
        assert_eq!(0, core.engine.output.len());
        assert!(core.engine.output.postponed_commands.is_empty());
    });
}

#[test]
fn failed_generated_vote_does_not_release_pending_response() {
    C::run(async {
        let (mut core, _control) = core(1);
        let (mut response, notification) = pending_snapshot(&mut core).await;
        elect(&mut core, 2);
        core.engine.try_leader_handler().unwrap().leader_append_entries(vec![PayloadOf::<C>::blank()]);
        core.run_engine_commands().await.unwrap();
        core.engine.state.update_committed(LogIOId::new(
            crate::Vote::new_committed(2, 1).to_committed(),
            Some(log_id(1, 1, 2)),
        ));
        core.log_store.fail_vote = true;
        let (release, _queued_release) = fill_worker(&core).await;
        let notify = core.notifications.sender();
        let result = {
            let run = core.run_engine_commands();
            let mut run = std::pin::pin!(run);
            assert!(poll!(run.as_mut()).is_pending());
            notify.send(notification).await.unwrap();
            assert!(poll!(run.as_mut()).is_pending());
            notify
                .send(Notification::HigherVote {
                    target: 2,
                    higher: crate::Vote::new(3, 2),
                    leader_vote: crate::Vote::new_committed(2, 1).to_committed(),
                })
                .await
                .unwrap();
            assert!(poll!(run.as_mut()).is_pending());
            release.send(()).unwrap();
            C::timeout(Duration::from_secs(5), run).await.unwrap()
        };
        assert!(
            matches!(result, Err(Fatal::StorageError(_))),
            "the generated vote-save error must be returned"
        );
        assert!(
            response.try_recv().is_err(),
            "a failed vote save must not release the parked snapshot reply"
        );
        assert_eq!(1, core.engine.output.pending_responds.on_snapshot.len());
    });
}
