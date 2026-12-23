use std::collections::VecDeque;
use std::future::Future;
use std::sync::Arc;
use std::sync::Mutex;
use std::time::Duration;

use display_more::DisplayOptionExt;

use super::SnapshotReader;
use crate::Config;
use crate::OptionalSend;
use crate::RaftNetworkFactory;
use crate::async_runtime::MpscReceiver;
use crate::async_runtime::MpscSender;
use crate::async_runtime::watch::WatchSender;
use crate::core::SharedReplicateBatch;
use crate::core::notification::Notification;
use crate::core::sm::Command;
use crate::engine::quorum_loss_probe::QuorumLossProbe;
use crate::engine::testing::UTConfig;
use crate::engine::testing::log_id;
use crate::engine::testing::run_paused;
use crate::errors::NetworkError;
use crate::errors::RPCError;
use crate::errors::ReplicationClosed;
use crate::errors::StreamingError;
use crate::errors::Timeout;
use crate::errors::Unreachable;
use crate::network::Backoff;
use crate::network::RPCOption;
use crate::network::RPCTypes;
use crate::network::RaftNetworkV2;
use crate::progress::inflight_id::InflightId;
use crate::progress::stream_id::StreamId;
use crate::raft::AppendEntriesRequest;
use crate::raft::AppendResult;
use crate::raft::SnapshotResponse;
use crate::raft::VoteRequest;
use crate::raft::VoteResponse;
use crate::replication::replication_context::ReplicationContext;
use crate::replication::response::ReplicationResult;
use crate::replication::snapshot_transmitter::SnapshotTransmitter;
use crate::replication::snapshot_transmitter_handle::SnapshotTransmitterHandle;
use crate::storage::IOCompletionSender;
use crate::type_config::OneshotSender;
use crate::type_config::TypeConfigExt;
use crate::type_config::alias::InstantOf;
use crate::type_config::alias::LogIdOf;
use crate::type_config::alias::MpscReceiverOf;
use crate::type_config::alias::MpscSenderOf;
use crate::type_config::alias::OneshotSenderOf;
use crate::type_config::alias::SmSnapshotOf;
use crate::type_config::alias::SnapshotMetaOf;
use crate::type_config::alias::SnapshotOf;
use crate::type_config::alias::StoredMembershipOf;
use crate::type_config::alias::VoteOf;
use crate::type_config::alias::WatchSenderOf;
use crate::type_config::async_runtime::hook_runtime::HookRuntime;
use crate::vote::raft_vote::RaftVoteExt;

type C = UTConfig;

const TEST_TIMEOUT: Duration = Duration::from_secs(1);

/// [`UTConfig`] on [`HookRuntime`]: Tokio, with an mpsc sender that can run a hook when a send
/// returns `Pending`, to cancel a snapshot acquisition only after its request waits on a full
/// command queue.
type HookConfig = UTConfig<(), HookRuntime>;

struct UnusedNetwork;

impl RaftNetworkFactory<HookConfig> for UnusedNetwork {
    type Network = Self;

    async fn new_client(&mut self, _target: u64, _node: &()) -> Self {
        unreachable!("snapshot acquisition must be canceled before networking")
    }
}

impl RaftNetworkV2<HookConfig> for UnusedNetwork {
    type SnapshotData = ();

    async fn append_entries(
        &mut self,
        _rpc: AppendEntriesRequest<HookConfig>,
        _option: RPCOption,
    ) -> Result<AppendResult<HookConfig>, RPCError<HookConfig>> {
        unreachable!("snapshot acquisition must be canceled before networking")
    }

    async fn vote(
        &mut self,
        _rpc: VoteRequest<HookConfig>,
        _option: RPCOption,
    ) -> Result<VoteResponse<HookConfig>, RPCError<HookConfig>> {
        unreachable!("snapshot acquisition must be canceled before networking")
    }

    async fn full_snapshot(
        &mut self,
        _vote: VoteOf<HookConfig>,
        _snapshot: SnapshotOf<HookConfig, ()>,
        _cancel: impl Future<Output = ReplicationClosed> + OptionalSend + 'static,
        _option: RPCOption,
    ) -> Result<SnapshotResponse<HookConfig>, StreamingError<HookConfig>> {
        unreachable!("snapshot acquisition must be canceled before networking")
    }
}

#[test]
fn cancel_snapshot_acquisition_before_delivery_or_response() {
    run_paused(async {
        for deliver_request in [false, true] {
            tracing::info!(
                deliver_request,
                "cancel acquisition while the state machine cannot return a snapshot"
            );
            let (cmd_tx, mut cmd_rx) = HookConfig::mpsc(1);
            let request_blocked = if deliver_request {
                None
            } else {
                cmd_tx.send(Command::BuildSnapshot).await.unwrap();
                let (blocked_tx, blocked_rx) = HookConfig::oneshot();
                cmd_tx.on_send_pending(move || {
                    blocked_tx.send(()).ok();
                });
                Some(blocked_rx)
            };
            let snapshot_reader = SnapshotReader {
                cmd_tx: cmd_tx.downgrade(),
            };
            let (cancel_tx, cancel_rx) = HookConfig::watch_channel(());
            let (backoff_reset_tx, _) = HookConfig::watch_channel(());
            let (_probe_tx, quorum_loss_probe_rx) = HookConfig::watch_channel(None);
            let (tx_notify, mut rx_notify) = HookConfig::mpsc(1);
            let vote = VoteOf::<HookConfig>::new(1, 0);
            let context = ReplicationContext {
                local_io_completion_tx: IOCompletionSender::channel().0,
                id: 0,
                target: 1,
                leader_vote: vote.to_committed(),
                stream_id: StreamId::new(1),
                config: Arc::new(Config::default()),
                tx_notify,
                cancel_rx,
                backoff_reset_tx,
                replicate_batch: SharedReplicateBatch::new(),
                quorum_loss_probe_rx,
            };
            let handle = SnapshotTransmitter::<HookConfig, UnusedNetwork>::spawn(
                context,
                UnusedNetwork,
                snapshot_reader,
                InflightId::new(1),
                cancel_tx,
            );
            let response_tx = match request_blocked {
                None => {
                    let command = HookConfig::timeout(TEST_TIMEOUT, cmd_rx.recv()).await.unwrap();
                    let Some(Command::GetSnapshot { tx }) = command else {
                        panic!("expected a snapshot acquisition command");
                    };
                    Some(tx)
                }
                Some(request_blocked) => {
                    tracing::info!("wait until the snapshot request blocks on the full command queue");
                    let blocked = HookConfig::timeout(TEST_TIMEOUT, request_blocked).await.unwrap();
                    blocked.unwrap();
                    None
                }
            };

            let SnapshotTransmitterHandle {
                _join_handle: join,
                _tx_cancel: cancel,
            } = handle;
            drop(cancel);
            let joined = HookConfig::timeout(TEST_TIMEOUT, join).await.unwrap();
            joined.unwrap();
            let notification = HookConfig::timeout(TEST_TIMEOUT, rx_notify.recv()).await.unwrap();
            let closed = notification.is_none();
            assert!(
                closed,
                "cancellation must release the transmitter without reporting a storage failure"
            );

            if let Some(tx) = response_tx {
                let response = tx.send(None);
                let waiter_dropped = response.is_err();
                assert!(waiter_dropped, "the accepted command must outlive its canceled waiter");
            } else {
                let command = cmd_rx.recv().await;
                assert_eq!(Some(Command::BuildSnapshot), command);
            }
            drop(cmd_tx);
            let command = HookConfig::timeout(TEST_TIMEOUT, cmd_rx.recv()).await.unwrap();
            assert_eq!(None, command);
        }
    });
}

/// A network whose snapshot transfers return the scripted results in order. It records the last
/// log id of each snapshot it is handed.
struct ScriptedNetwork {
    results: VecDeque<Result<SnapshotResponse<C>, StreamingError<C>>>,
    sent: Arc<Mutex<Vec<Option<LogIdOf<C>>>>>,

    /// The delays of this network's backoff policy, or `None` to leave the policy to `Config`.
    backoff: Option<Vec<Duration>>,
}

impl RaftNetworkFactory<C> for ScriptedNetwork {
    type Network = Self;

    async fn new_client(&mut self, _target: u64, _node: &()) -> Self {
        unreachable!("the test hands the network to the transmitter")
    }
}

impl RaftNetworkV2<C> for ScriptedNetwork {
    type SnapshotData = ();

    async fn append_entries(
        &mut self,
        _rpc: AppendEntriesRequest<C>,
        _option: RPCOption,
    ) -> Result<AppendResult<C>, RPCError<C>> {
        unreachable!("a snapshot transmitter sends no logs")
    }

    async fn vote(&mut self, _rpc: VoteRequest<C>, _option: RPCOption) -> Result<VoteResponse<C>, RPCError<C>> {
        unreachable!("a snapshot transmitter sends no votes")
    }

    async fn full_snapshot(
        &mut self,
        _vote: VoteOf<C>,
        snapshot: SnapshotOf<C, ()>,
        _cancel: impl Future<Output = ReplicationClosed> + OptionalSend + 'static,
        _option: RPCOption,
    ) -> Result<SnapshotResponse<C>, StreamingError<C>> {
        self.sent.lock().unwrap().push(snapshot.meta.last_log_id);
        self.results.pop_front().expect("every transfer has a scripted result")
    }

    fn backoff(&self) -> Option<Backoff> {
        let delays = self.backoff.clone()?;
        Some(Backoff::new(delays.into_iter()))
    }
}

/// The vote of the leader that sends the snapshot: node 0 in term 1.
fn leader_vote() -> VoteOf<C> {
    VoteOf::<C>::new_committed(1, 0)
}

/// A snapshot of the logs through `index`.
fn snapshot(index: u64) -> SmSnapshotOf<C, ()> {
    SmSnapshotOf::<C, ()> {
        meta: SnapshotMetaOf::<C> {
            last_log_id: Some(log_id(1, 0, index)),
            last_membership: StoredMembershipOf::<C>::default(),
            last_timestamp: Default::default(),
        },
        snapshot: (),
    }
}

/// The channels a test drives and watches a snapshot transmitter through, and the transmitter
/// task itself.
struct Harness {
    cmd_rx: MpscReceiverOf<C, Command<C>>,
    rx_notify: MpscReceiverOf<C, Notification<C>>,
    sent: Arc<Mutex<Vec<Option<LogIdOf<C>>>>>,

    /// The transmitter task, with the cancellation sender that keeps it running.
    transmitter: SnapshotTransmitterHandle<C>,

    /// The command and quorum-loss probe senders, held open so that the transmitter exits only on
    /// its own.
    senders: (
        MpscSenderOf<C, Command<C>>,
        WatchSenderOf<C, Option<QuorumLossProbe<InstantOf<C>>>>,
    ),
}

impl Harness {
    /// Wait for the transmitter to ask the state machine for the snapshot to send.
    async fn snapshot_request(&mut self) -> OneshotSenderOf<C, Option<SmSnapshotOf<C, ()>>> {
        let command = C::timeout(TEST_TIMEOUT, self.cmd_rx.recv()).await.unwrap();
        let Some(Command::GetSnapshot { tx }) = command else {
            panic!("expect a snapshot acquisition command");
        };
        tx
    }

    /// Wait for the next notification to RaftCore, or `None` once the transmitter has ended,
    /// whether it returned or panicked.
    async fn next_notification(&mut self) -> Option<Notification<C>> {
        C::timeout(TEST_TIMEOUT, self.rx_notify.recv()).await.unwrap()
    }

    /// The last log id of each snapshot that the transmitter handed to the network, in order.
    fn sent(&self) -> Vec<Option<LogIdOf<C>>> {
        self.sent.lock().unwrap().clone()
    }

    /// Wait for the transmitter task to end, and require that it returned rather than panicked.
    ///
    /// Every channel of the transmitter stays open until the task has ended, so the task must
    /// exit on its own: dropping the cancellation sender first would end it by cancellation.
    async fn join(self) {
        let SnapshotTransmitterHandle {
            _join_handle: join,
            _tx_cancel: cancel,
        } = self.transmitter;
        let joined = C::timeout(TEST_TIMEOUT, join).await;
        let returned = joined.expect("the transmitter must end within the test timeout");
        returned.expect("the transmitter must return without panicking");
        drop((cancel, self.senders));
    }
}

/// Spawn the transmitter of inflight operation 7, which sends a snapshot from the leader of
/// [`leader_vote()`] to node 1 over a network whose transfers return `results` in order. The
/// network's backoff policy returns the delays of `backoff`, or leaves the policy to `Config`.
fn spawn_transmitter(
    results: impl IntoIterator<Item = Result<SnapshotResponse<C>, StreamingError<C>>>,
    backoff: Option<Vec<Duration>>,
) -> Harness {
    let (cmd_tx, cmd_rx) = C::mpsc(1);
    let snapshot_reader = SnapshotReader {
        cmd_tx: cmd_tx.downgrade(),
    };
    let (cancel_tx, cancel_rx) = C::watch_channel(());
    let (backoff_reset_tx, _) = C::watch_channel(());
    let (probe_tx, quorum_loss_probe_rx) = C::watch_channel(None);
    let (tx_notify, rx_notify) = C::mpsc(8);
    let context = ReplicationContext {
        local_io_completion_tx: IOCompletionSender::channel().0,
        id: 0,
        target: 1,
        leader_vote: leader_vote().to_committed(),
        stream_id: StreamId::new(1),
        config: Arc::new(Config::default()),
        tx_notify,
        cancel_rx,
        backoff_reset_tx,
        replicate_batch: SharedReplicateBatch::new(),
        quorum_loss_probe_rx,
    };
    let sent = Arc::new(Mutex::new(vec![]));
    let network = ScriptedNetwork {
        results: results.into_iter().collect(),
        sent: sent.clone(),
        backoff,
    };
    let transmitter = SnapshotTransmitter::<C, ScriptedNetwork>::spawn(
        context,
        network,
        snapshot_reader,
        InflightId::new(7),
        cancel_tx,
    );

    Harness {
        cmd_rx,
        rx_notify,
        sent,
        transmitter,
        senders: (cmd_tx, probe_tx),
    }
}

/// Unwrap `notification`, which must be the progress that credits node 1 with a matching log
/// id, into that log id and the inflight id it answers. The progress also carries the send time
/// of the transfer, which reports node 1 reachable, so no `HeartbeatProgress` comes with it.
fn expect_matching(notification: Option<Notification<C>>) -> (Option<LogIdOf<C>>, Option<InflightId>) {
    let Some(Notification::ReplicationProgress {
        progress,
        inflight_id,
        sending_time,
        ..
    }) = notification
    else {
        panic!("expect a replication progress, got: {}", notification.display());
    };
    assert_eq!(1, progress.target);
    let Some(sending_time) = sending_time else {
        panic!("expect the transfer's send time with its progress");
    };
    assert_eq!(0, sending_time.heartbeat_round);
    let Ok(ReplicationResult(Ok(matching))) = progress.result else {
        panic!("expect a matching log id, got: {:?}", progress.result);
    };
    (matching, inflight_id)
}

/// A transfer that the target answers with success credits the target with the last log id of
/// the snapshot that the transmitter sent, for the transmitter's inflight id.
#[test]
fn successful_transfer_credits_the_sent_snapshot() {
    run_paused(async {
        let mut h = spawn_transmitter([Ok(SnapshotResponse::new(leader_vote()))], None);

        tracing::info!("--- the state machine hands over its snapshot through log 5, and node 1 installs it");
        {
            h.snapshot_request().await.send(Some(snapshot(5))).unwrap();
        }

        tracing::info!("--- the transmitter credits node 1 with log 5 and the transfer's send time");
        {
            let (matching, inflight_id) = expect_matching(h.next_notification().await);
            assert_eq!(Some(log_id(1, 0, 5)), matching);
            assert_eq!(Some(InflightId::new(7)), inflight_id);
        }

        tracing::info!("--- the transmitter exits after one transfer");
        {
            let notification = h.next_notification().await;
            assert!(
                notification.is_none(),
                "expect no more notifications, got: {}",
                notification.display()
            );
            assert_eq!(vec![Some(log_id(1, 0, 5))], h.sent());
            h.join().await;
        }
    });
}

/// A transfer that fails credits nothing: the transmitter reports nothing for it and sends the
/// snapshot again. The state machine hands over a newer snapshot for each transfer, and the
/// transfer that succeeds credits the snapshot it sent.
#[test]
fn failed_transfer_credits_nothing() {
    run_paused(async {
        let timeout = StreamingError::Timeout(Timeout {
            action: RPCTypes::InstallSnapshot,
            id: 0,
            target: 1,
            timeout: Duration::from_millis(10),
        });
        let network = StreamingError::Network(NetworkError::from_string("connection reset"));
        let succeed = Ok(SnapshotResponse::new(leader_vote()));
        let mut h = spawn_transmitter([Err(timeout), Err(network), succeed], None);

        tracing::info!("--- the transfers of the snapshots through logs 5 and 6 fail");
        {
            h.snapshot_request().await.send(Some(snapshot(5))).unwrap();
            h.snapshot_request().await.send(Some(snapshot(6))).unwrap();
        }

        tracing::info!("--- the transmitter asks for a snapshot again, having reported neither failure");
        {
            let tx = h.snapshot_request().await;
            // It asks only after it has handled the second failure, so a report of either failure
            // would already be in the channel.
            let reported = h.rx_notify.try_recv();
            assert!(reported.is_err(), "expect no report of a failed transfer");
            tx.send(Some(snapshot(8))).unwrap();
        }

        tracing::info!("--- the transfer of the snapshot through log 8 succeeds and credits log 8");
        {
            let (matching, inflight_id) = expect_matching(h.next_notification().await);
            assert_eq!(Some(log_id(1, 0, 8)), matching);
            assert_eq!(Some(InflightId::new(7)), inflight_id);

            let notification = h.next_notification().await;
            assert!(
                notification.is_none(),
                "expect no more notifications, got: {}",
                notification.display()
            );
            let expected = vec![Some(log_id(1, 0, 5)), Some(log_id(1, 0, 6)), Some(log_id(1, 0, 8))];
            assert_eq!(expected, h.sent());
            h.join().await;
        }
    });
}

/// A target that answers with a vote greater than the leader's has rejected the snapshot: the
/// transmitter reports the higher vote and credits nothing.
#[test]
fn transfer_answered_with_a_higher_vote_credits_nothing() {
    run_paused(async {
        let higher = VoteOf::<C>::new_committed(2, 1);
        let mut h = spawn_transmitter([Ok(SnapshotResponse::new(higher))], None);

        tracing::info!("--- node 1 has voted for a newer leader, and rejects the snapshot through log 5");
        {
            h.snapshot_request().await.send(Some(snapshot(5))).unwrap();
        }

        tracing::info!("--- the transmitter reports only the higher vote, then exits");
        {
            let notification = h.next_notification().await;
            let Some(Notification::HigherVote {
                target, higher: seen, ..
            }) = notification
            else {
                panic!("expect a higher vote, got: {}", notification.display());
            };
            assert_eq!(1, target);
            assert_eq!(higher, seen);

            let notification = h.next_notification().await;
            assert!(
                notification.is_none(),
                "expect no progress, got: {}",
                notification.display()
            );
            h.join().await;
        }
    });
}

/// A transfer that finds the target unreachable holds back the next transfer for the delay that
/// the network's backoff policy chooses, and cancellation during that delay ends the transmitter.
#[test]
fn unreachable_transfer_waits_for_the_network_backoff() {
    run_paused(async {
        // Longer than the 200 ms of the default `Config::backoff`, so a wait this long shows that
        // the network's policy applies.
        let first_delay = Duration::from_millis(300);
        // Longer than any test timeout, so only cancellation can end this wait.
        let second_delay = Duration::from_secs(3600);
        let unreachable = StreamingError::Unreachable(Unreachable::from_string("node 1 is down"));
        let backoff = Some(vec![first_delay, second_delay]);
        let mut h = spawn_transmitter([Err(unreachable.clone()), Err(unreachable)], backoff);

        tracing::info!(
            ?first_delay,
            "--- the transfer of the snapshot through log 5 finds node 1 unreachable"
        );
        let handed_at = {
            let tx = h.snapshot_request().await;
            let handed_at = C::now();
            tx.send(Some(snapshot(5))).unwrap();
            handed_at
        };

        tracing::info!("--- the transmitter asks for the next snapshot only after the first delay");
        {
            let tx = h.snapshot_request().await;
            let waited = C::now() - handed_at;
            assert!(
                waited >= first_delay,
                "expect a wait of at least {:?}, waited: {:?}",
                first_delay,
                waited
            );
            tx.send(Some(snapshot(6))).unwrap();
        }

        tracing::info!(
            ?second_delay,
            "--- cancel the transmitter after node 1 is unreachable again, during the second delay"
        );
        let Harness {
            mut cmd_rx,
            mut rx_notify,
            sent,
            transmitter,
            senders,
        } = h;
        {
            let second_transfer = async {
                while sent.lock().unwrap().len() < 2 {
                    C::sleep(Duration::from_millis(1)).await;
                }
            };
            C::timeout(TEST_TIMEOUT, second_transfer).await.unwrap();

            let SnapshotTransmitterHandle {
                _join_handle: join,
                _tx_cancel: cancel,
            } = transmitter;
            drop(cancel);
            let joined = C::timeout(TEST_TIMEOUT, join).await;
            let returned = joined.expect("cancellation must end the backoff delay");
            returned.expect("the transmitter must return without panicking");
        }

        tracing::info!("--- the canceled transmitter reports nothing and asks for no more snapshots");
        {
            let notification = C::timeout(TEST_TIMEOUT, rx_notify.recv()).await.unwrap();
            assert!(
                notification.is_none(),
                "expect no notification, got: {}",
                notification.display()
            );
            let requested = cmd_rx.try_recv();
            assert!(requested.is_err(), "expect no more snapshot requests");
            let expected = vec![Some(log_id(1, 0, 5)), Some(log_id(1, 0, 6))];
            assert_eq!(expected, *sent.lock().unwrap());
            drop(senders);
        }
    });
}

/// The first 10 network errors in a row retry the transfer at once: only the 11th starts the
/// network's backoff.
#[test]
fn network_errors_back_off_after_ten_immediate_retries() {
    run_paused(async {
        let delay = Duration::from_millis(300);
        let network = StreamingError::Network(NetworkError::from_string("connection reset"));
        let mut results = vec![Err(network); 11];
        results.push(Ok(SnapshotResponse::new(leader_vote())));
        let mut h = spawn_transmitter(results, Some(vec![delay; 2]));
        let start = C::now();

        tracing::info!("--- 11 transfers fail with a network error, then the 12th succeeds");
        let mut asked_at = vec![];
        for index in 1..=12 {
            let tx = h.snapshot_request().await;
            asked_at.push(C::now() - start);
            tx.send(Some(snapshot(index))).unwrap();
        }

        tracing::info!("--- only the transfer after the 11th error waited for the backoff");
        {
            assert_eq!(vec![Duration::ZERO; 11], asked_at[..11].to_vec());
            assert!(
                asked_at[11] >= delay,
                "expect a wait of {:?}, waited: {:?}",
                delay,
                asked_at[11]
            );

            let (matching, _) = expect_matching(h.next_notification().await);
            assert_eq!(Some(log_id(1, 0, 12)), matching);
            assert!(h.next_notification().await.is_none());
            h.join().await;
        }
    });
}

/// A timeout retries the transfer at once: unlike an unreachable target, it starts no backoff.
#[test]
fn timeout_retries_without_backoff() {
    run_paused(async {
        let timeout = StreamingError::Timeout(Timeout {
            action: RPCTypes::InstallSnapshot,
            id: 0,
            target: 1,
            timeout: Duration::from_millis(10),
        });
        let succeed = Ok(SnapshotResponse::new(leader_vote()));
        let mut h = spawn_transmitter([Err(timeout), succeed], Some(vec![Duration::from_millis(300)]));
        let start = C::now();

        tracing::info!("--- the first transfer times out, and the second is asked for at once");
        {
            h.snapshot_request().await.send(Some(snapshot(5))).unwrap();
            let tx = h.snapshot_request().await;
            assert_eq!(Duration::ZERO, C::now() - start);
            tx.send(Some(snapshot(6))).unwrap();
        }

        tracing::info!("--- the second transfer credits log 6");
        {
            let (matching, _) = expect_matching(h.next_notification().await);
            assert_eq!(Some(log_id(1, 0, 6)), matching);
            assert!(h.next_notification().await.is_none());
            h.join().await;
        }
    });
}

/// A leader that has lost its quorum sends nothing in a quiet period: the transmitter asks for the
/// snapshot only once the period ends.
#[test]
fn quiet_period_holds_back_the_transfer() {
    run_paused(async {
        let quiet = Duration::from_millis(600);
        let mut h = spawn_transmitter([Ok(SnapshotResponse::new(leader_vote()))], None);
        let start = C::now();
        let probe = QuorumLossProbe {
            quorum_acked_at: start,
            leader_lease: Duration::ZERO,
            interval: quiet,
        };
        h.senders.1.send(Some(probe)).unwrap();

        tracing::info!(?quiet, "--- the snapshot is asked for after the quiet period");
        {
            let tx = h.snapshot_request().await;
            let waited = C::now() - start;
            assert!(waited >= quiet, "expect a wait of {:?}, waited: {:?}", quiet, waited);
            tx.send(Some(snapshot(5))).unwrap();
        }

        tracing::info!("--- the transfer credits log 5");
        {
            let (matching, _) = expect_matching(h.next_notification().await);
            assert_eq!(Some(log_id(1, 0, 5)), matching);
            assert!(h.next_notification().await.is_none());
            h.join().await;
        }
    });
}
