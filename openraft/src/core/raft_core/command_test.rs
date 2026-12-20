use std::future::Future;
use std::io;
use std::ops::RangeBounds;

use futures_util::poll;

use super::*;
use crate::core::io_flush_tracking::IoProgressWatcher;
use crate::core::sm::command_receiver::CommandReceiver;
use crate::core::sm::worker::Worker;
use crate::engine::EntryStamper;
use crate::engine::LogIdList;
use crate::engine::testing::UTConfig;
use crate::engine::testing::log_id;
use crate::engine::testing::run_paused;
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

/// Install a snapshot and take its real worker response without giving it to the core yet.
async fn pending_snapshot(core: &mut Core) -> (OneshotReceiverOf<C, SnapshotResponse<C>>, Notification<C>) {
    let vote = crate::Vote::new_committed(1, 1);
    let (tx, mut appended) = C::oneshot();
    core.handle_api_msg(RaftMsg::AppendEntries {
        rpc: AppendEntriesRequest {
            vote,
            prev_log_id: None,
            entries: (0..=2).map(|i| blank_ent::<C>(1, 1, i)).collect(),
            leader_commit: None,
        },
        tx,
    });
    core.run_engine_commands().await.unwrap();
    core.local_io_completion_tx.complete(
        IOId::new_log_io(vote.to_committed(), Some(log_id(1, 1, 2))),
        IOCompletionKind::AppendEntries,
    );
    core.handle_io_completed().unwrap();
    core.run_engine_commands().await.unwrap();
    assert_eq!(Ok(Ok(Some(log_id(1, 1, 2)))), appended.try_recv());

    let (tx, mut response) = C::oneshot();
    core.handle_install_full_snapshot_request(InstallFullSnapshotRequest {
        vote,
        snapshot: SnapshotOf::<C, ()> {
            meta: SnapshotMetaOf::<C> {
                last_log_id: Some(log_id(1, 1, 1)),
                last_membership: StoredMembershipOf::<C>::default(),
                last_timestamp: Default::default(),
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
fn process_raft_msg_runs_commands_at_max_log_index() {
    run_paused(async {
        let (mut core, _control) = core(0);
        let last = log_id(1, 1, u64::MAX);
        core.engine.state.extend_log_ids([last]);
        let vote = crate::Vote::new_committed(1, 1);

        tracing::info!(%last, %vote, "--- process a heartbeat at the terminal log index and persist its vote");
        {
            let (tx, _rx) = C::oneshot();
            core.tx_api
                .send(RaftMsg::AppendEntries {
                    rpc: AppendEntriesRequest {
                        vote,
                        prev_log_id: Some(last),
                        entries: vec![],
                        leader_commit: None,
                    },
                    tx,
                })
                .await
                .unwrap();

            let processed = core.process_raft_msg(1).await.unwrap();
            assert_eq!(1, processed);
            assert_eq!(Some(vote), core.log_store.vote);
        }
    });
}

/// Consuming a completion in the entry flush must trigger another response drain.
#[test]
fn responds_satisfied_while_flushing_notifications() {
    run_paused(async {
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
fn blocked_send_retries_commands_and_replies() {
    run_paused(check_blocked_send(false));
}

#[test]
fn blocked_send_reports_failed_vote_save() {
    run_paused(check_blocked_send(true));
}

async fn check_blocked_send(fail_vote: bool) {
    let (mut core, _control) = core(1);
    let (mut response, notification) = pending_snapshot(&mut core).await;
    let vote = crate::Vote::new_committed(2, 1);
    let higher = crate::Vote::new(3, 2);
    let upto = log_id(1, 1, 2);

    tracing::info!(%vote, %upto, "--- set up a single-voter leader with a blocked apply send");
    let (release, _queued_release) = {
        core.engine.state.vote.update(C::now(), Duration::from_millis(500), vote);
        core.log_store.vote = Some(vote);
        let membership = Arc::new(crate::StoredMembership::new(
            None,
            crate::Membership::new_with_defaults(vec![maplit::btreeset! {1}], []),
        ));
        core.engine.state.membership_state = crate::MembershipState::new(membership.clone(), membership);
        core.engine.testing_new_leader();
        core.engine.try_leader_handler().unwrap().leader_append_entries(vec![PayloadOf::<C>::blank()]);
        core.run_engine_commands().await.unwrap();
        core.engine.state.update_committed(LogIOId::new(vote.to_committed(), Some(upto)));
        core.log_store.fail_vote = fail_vote;
        fill_worker(&core).await
    };

    tracing::info!(%higher, "--- deliver the snapshot completion and higher vote during the send");
    let result = {
        let notify = core.notifications.sender();
        let mut run = std::pin::pin!(core.run_engine_commands());
        assert!(poll!(run.as_mut()).is_pending());
        notify.send(notification).await.unwrap();
        assert!(poll!(run.as_mut()).is_pending());
        notify
            .send(Notification::HigherVote {
                target: 2,
                higher,
                leader_vote: vote.to_committed(),
            })
            .await
            .unwrap();
        assert!(poll!(run.as_mut()).is_pending());
        release.send(()).unwrap();
        C::timeout(Duration::from_secs(5), run).await.unwrap()
    };

    tracing::info!(%higher, fail_vote, "--- check that the runner saves the higher vote or returns its error");
    {
        if fail_vote {
            assert!(matches!(result, Err(Fatal::StorageError(_))));
            // The completed snapshot's reply carries the installing vote and does not depend
            // on saving the higher vote.
        } else {
            result.unwrap();
            assert_eq!(Some(higher), core.log_store.vote);
            assert_eq!(
                Ok(SnapshotResponse::new(crate::Vote::new_committed(1, 1))),
                response.try_recv()
            );
            assert!(core.engine.output.postponed_commands.is_empty());
        }
    }
}

/// What [`ObservingStamper`] was shown.
#[derive(Debug, Clone, PartialEq, Eq)]
enum Observed {
    Snapshot(Option<LogIdOf<C>>),
    Entry(LogIdOf<C>),
}

/// An [`EntryStamper`] that records what it observes, and stamps nothing.
#[derive(Debug)]
struct ObservingStamper {
    observed: Arc<std::sync::Mutex<Vec<Observed>>>,
}

impl EntryStamper<C> for ObservingStamper {
    fn stamp_first(&mut self, _entry: &mut EntryOf<C>) {
        unreachable!("the test stamps no entry")
    }

    fn stamp_next(&mut self, _entry: &mut EntryOf<C>) {
        unreachable!("the test stamps no entry")
    }

    fn observe(&mut self, entry: &EntryOf<C>) {
        self.observed.lock().unwrap().push(Observed::Entry(entry.log_id()));
    }

    fn observe_snapshot(&mut self, meta: &SnapshotMetaOf<C>) {
        self.observed.lock().unwrap().push(Observed::Snapshot(meta.last_log_id));
    }

    fn assert_ascending(&self, _entries: &[EntryOf<C>]) {}
}

/// Before startup, the core shows the stamper its snapshot and its last log entry, unless the log
/// is purged up to that entry.
#[test]
fn observe_last_timestamp_reads_the_snapshot_and_the_last_entry() {
    run_paused(async {
        let (mut core, _control) = core(1);
        // The test sets the log and the snapshot, but no committed log ID that includes them.
        core.engine.state.enable_validation(false);
        let observed = Arc::<std::sync::Mutex<Vec<Observed>>>::default();
        core.engine.stamper = Some(Box::new(ObservingStamper {
            observed: observed.clone(),
        }));
        let snapshot_meta = |last_log_id| SnapshotMetaOf::<C> {
            last_log_id: Some(last_log_id),
            last_membership: StoredMembershipOf::<C>::default(),
            last_timestamp: Default::default(),
        };

        tracing::info!("--- the snapshot includes index 1, and the log holds entries 0 to 2");
        {
            core.engine.state.snapshot_meta = snapshot_meta(log_id(1, 1, 1));
            core.engine.state.log_ids = LogIdList::new(None, [log_id(1, 1, 0), log_id(1, 1, 2)]);
            core.observe_last_timestamp().await.unwrap();

            let want = vec![
                Observed::Snapshot(Some(log_id(1, 1, 1))),
                Observed::Entry(log_id(1, 1, 2)),
            ];
            assert_eq!(want, std::mem::take(&mut *observed.lock().unwrap()));
        }

        tracing::info!("--- the log is purged up to its last entry, 3, which only the snapshot includes");
        {
            core.engine.state.snapshot_meta = snapshot_meta(log_id(1, 1, 3));
            core.engine.state.log_ids = LogIdList::new(Some(log_id(1, 1, 3)), []);
            core.observe_last_timestamp().await.unwrap();

            let want = vec![Observed::Snapshot(Some(log_id(1, 1, 3)))];
            assert_eq!(want, std::mem::take(&mut *observed.lock().unwrap()));
        }
    });
}

/// A follower refreshes `last_leader_contact` on every accepted AppendEntries. The field lives in
/// the data metrics, so the server metrics, which the step-down watcher waits on, do not change.
#[test]
fn report_metrics_keeps_leader_contact_out_of_the_server_metrics() {
    use futures_util::FutureExt;

    run_paused(async {
        let (mut core, _control) = core(0);
        let mut rx_data = core.metrics.data.subscribe();
        let mut rx_server = core.metrics.server.subscribe();

        tracing::info!("--- publish the initial metrics and mark them seen");
        {
            core.report_metrics(None, None);
            rx_data.borrow_and_update();
            rx_server.borrow_and_update();
        }

        tracing::info!("--- a contact with the leader changes the data metrics only");
        {
            let contact = C::now();
            core.engine.state.last_leader_contact = Some(contact);
            core.report_metrics(None, None);

            assert!(rx_data.changed().now_or_never().is_some(), "the data metrics change");
            assert_eq!(
                Some(contact),
                rx_data.borrow_watched().last_leader_contact.map(|t| t.into_inner())
            );
            assert!(
                rx_server.changed().now_or_never().is_none(),
                "the server metrics do not change"
            );
        }

        tracing::info!("--- a server state transition changes the server metrics");
        {
            core.engine.state.server_state = ServerState::Candidate;
            core.report_metrics(None, None);

            assert!(
                rx_server.changed().now_or_never().is_some(),
                "the server metrics change"
            );
            assert_eq!(ServerState::Candidate, rx_server.borrow_watched().state);
        }
    });
}
