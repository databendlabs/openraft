use std::fmt::Debug;
use std::io;
use std::ops::RangeBounds;
use std::sync::Arc;
use std::sync::Mutex as StdMutex;
use std::sync::atomic::AtomicBool;
use std::sync::mpsc;
use std::time::Duration;

use super::StreamState;
use crate::Config;
use crate::OptionalSend;
use crate::RaftLogReader;
use crate::StorageError;
use crate::async_runtime::MpscSender;
use crate::async_runtime::Mutex;
use crate::async_runtime::WatchReceiver;
use crate::async_runtime::WatchSender;
use crate::core::SharedReplicateBatch;
use crate::core::notification::Notification;
use crate::engine::quorum_loss_probe::QuorumLossProbe;
use crate::engine::testing::UTConfig;
use crate::engine::testing::log_id;
use crate::entry::RaftEntry;
use crate::errors::ReplicationClosed;
use crate::log_id_range::LogIdRange;
use crate::progress::inflight_id::InflightId;
use crate::progress::stream_id::StreamId;
use crate::raft::AppendEntriesRequest;
use crate::raft_state::IOId;
use crate::replication::backoff_state::BackoffState;
use crate::replication::event_watcher::EventWatcher;
use crate::replication::inflight_append_queue::InflightAppendQueue;
use crate::replication::payload::Payload;
use crate::replication::replicate::Replicate;
use crate::replication::replication_context::ReplicationContext;
use crate::storage::IOCompletionKind;
use crate::storage::IOCompletionReceiver;
use crate::storage::IOCompletionSender;
use crate::storage::IOFlushed;
use crate::storage::LogState;
use crate::storage::RaftLogStorage;
use crate::type_config::TypeConfigExt;
use crate::type_config::alias::EntryOf;
use crate::type_config::alias::InstantOf;
use crate::type_config::alias::LogIdOf;
use crate::type_config::alias::MpscReceiverOf;
use crate::type_config::alias::VoteOf;
use crate::type_config::alias::WatchReceiverOf;
use crate::type_config::alias::WatchSenderOf;
use crate::vote::raft_vote::RaftVoteExt;

/// Returns one entry per read, optionally preceded by an empty read.
struct PrefixStore {
    empty_first: bool,
    reads: Vec<(u64, u64)>,
    /// Runs inside the next read, standing for what RaftCore does while the read is running. It is
    /// given the index the read starts at and returns the index of the first entry the read finds,
    /// which is greater once a purge has removed entries.
    during_read: Option<Box<dyn FnOnce(u64) -> u64 + Send + Sync>>,
    read_error: Option<io::Error>,
}

impl RaftLogReader<UTConfig> for PrefixStore {
    async fn limited_get_log_entries(&mut self, start: u64, end: u64) -> Result<Vec<EntryOf<UTConfig>>, io::Error> {
        self.reads.push((start, end));
        if let Some(error) = self.read_error.take() {
            return Err(error);
        }
        if std::mem::take(&mut self.empty_first) {
            return Ok(vec![]);
        }
        let first = match self.during_read.take() {
            Some(during_read) => during_read(start),
            None => start,
        };
        if first >= end {
            return Ok(vec![]);
        }
        Ok(vec![EntryOf::<UTConfig>::new_blank(log_id(1, 1, first))])
    }

    async fn try_get_log_entries<R>(&mut self, _range: R) -> Result<Vec<EntryOf<UTConfig>>, io::Error>
    where R: RangeBounds<u64> + Clone + Debug + OptionalSend {
        unreachable!("replication should use limited_get_log_entries")
    }

    async fn read_vote(&mut self) -> Result<Option<VoteOf<UTConfig>>, io::Error> {
        unreachable!()
    }
}

impl RaftLogStorage<UTConfig> for PrefixStore {
    type LogReader = Self;

    async fn get_log_state(&mut self) -> Result<LogState<UTConfig>, io::Error> {
        unreachable!()
    }

    async fn get_log_reader(&mut self) -> Self::LogReader {
        unreachable!()
    }

    async fn save_vote(&mut self, _vote: &VoteOf<UTConfig>) -> Result<(), io::Error> {
        unreachable!()
    }

    async fn append<I>(&mut self, _entries: I, _callback: IOFlushed<UTConfig>) -> Result<(), io::Error>
    where
        I: IntoIterator<Item = EntryOf<UTConfig>> + OptionalSend,
        I::IntoIter: OptionalSend,
    {
        unreachable!()
    }

    async fn truncate_after(&mut self, _last_log_id: Option<LogIdOf<UTConfig>>) -> Result<(), io::Error> {
        unreachable!()
    }

    async fn purge(&mut self, _log_id: LogIdOf<UTConfig>) -> Result<(), io::Error> {
        unreachable!()
    }
}

impl StreamState<UTConfig, PrefixStore> {
    /// Exercise the plan and task lifetime with an open transport session, which ends after the
    /// request.
    async fn next_request_in_session(&mut self) -> Result<Option<AppendEntriesRequest<UTConfig>>, ReplicationClosed> {
        let (_session_tx, session_rx) = UTConfig::<()>::watch_channel(false);
        self.session_rx = session_rx;
        self.next_request().await
    }

    /// The reads that the log has run, as `(start, end)`.
    async fn reads(&self) -> Vec<(u64, u64)> {
        self.log_reader.lock().await.reads.clone()
    }
}

/// A session that has ended, which a test replaces before it generates a request.
fn ended_session() -> WatchReceiverOf<UTConfig, bool> {
    let (_session_tx, session_rx) = UTConfig::<()>::watch_channel(true);
    session_rx
}

#[test]
fn probe_stops_after_storage_limited_prefix() {
    UTConfig::<()>::run(async {
        for empty_first in [false, true] {
            tracing::info!(
                empty_first,
                "--- probe (52, 60] with storage returning one entry at a time"
            );
            // The stream ends once its cancel sender drops, as when RaftCore closes it: keep it.
            let (mut state, _cancel_tx) = {
                let vote = VoteOf::<UTConfig>::new_committed(1, 1).to_committed();
                let range = LogIdRange::new(Some(log_id(1, 1, 52)), Some(log_id(1, 1, 60)));
                let inflight_id = InflightId::new(1);
                let (_replicate_tx, replicate_rx) =
                    UTConfig::<()>::watch_channel(Some(Replicate::new_probe(range, inflight_id)));
                let (_committed_tx, committed_rx) = UTConfig::<()>::watch_channel(None);
                let (_io_tx, io_rx) = UTConfig::<()>::watch_channel(IOId::new_log_io(vote.clone(), range.last));
                let (cancel_tx, cancel_rx) = UTConfig::<()>::watch_channel(());
                let (backoff_reset_tx, backoff_reset_rx) = UTConfig::<()>::watch_channel(());
                let (_probe_tx, quorum_loss_probe_rx) = UTConfig::<()>::watch_channel(None);
                let (tx_notify, _rx_notify) = UTConfig::<()>::mpsc(1);
                let _backoff_state = BackoffState::<UTConfig>::new(backoff_reset_tx.clone());
                let backoff_consumer = _backoff_state.consumer(backoff_reset_rx, cancel_rx.clone());

                let state = StreamState::<UTConfig, PrefixStore> {
                    session_rx: ended_session(),
                    replication_context: ReplicationContext {
                        local_io_completion_tx: IOCompletionSender::channel().0,
                        id: 1,
                        target: 2,
                        leader_vote: vote,
                        stream_id: StreamId::new(1),
                        config: Arc::new(Config {
                            max_payload_entries: 8,
                            ..Default::default()
                        }),
                        tx_notify,
                        cancel_rx,
                        backoff_reset_tx,
                        replicate_batch: SharedReplicateBatch::new(),
                        quorum_loss_probe_rx,
                    },
                    event_watcher: EventWatcher {
                        replicate_rx,
                        committed_rx,
                        io_accepted_rx: io_rx.clone(),
                        io_submitted_rx: io_rx,
                    },
                    log_reader: Arc::new(UTConfig::<()>::mutex(PrefixStore {
                        empty_first,
                        reads: vec![],
                        during_read: None,
                        read_error: None,
                    })),
                    payload: Some(Payload::Probe { log_id_range: range }),
                    inflight_id: Some(inflight_id),
                    backoff_consumer,
                    inflight_append_queue: Arc::new(StdMutex::new(InflightAppendQueue::new())),
                    fatal_error: Arc::new(UTConfig::<()>::mutex(None)),
                    ended: Arc::new(AtomicBool::new(false)),
                    has_yielded_request: true,
                    after_leader_check: None,
                };
                (state, cancel_tx)
            };

            tracing::info!("--- the first generated request completes the probe payload");
            {
                let request = state.next_request_in_session().await.unwrap().unwrap();
                assert_eq!(Some(log_id(1, 1, 52)), request.prev_log_id);
                let expected_entries = if empty_first {
                    vec![]
                } else {
                    vec![EntryOf::<UTConfig>::new_blank(log_id(1, 1, 53))]
                };
                assert_eq!(expected_entries, request.entries);
                assert_eq!(vec![(53, 61)], state.reads().await);
                assert_eq!(None, state.payload.as_ref());
            }

            tracing::info!("--- the stream ends after one request");
            {
                let reads = state.reads().await.len();
                assert!(state.next_request_in_session().await.unwrap().is_none());
                assert_eq!(reads, state.reads().await.len());
            }
        }
    });
}

/// An old stream must keep its old commit when leadership advances mid-poll (#2245).
#[test]
fn stale_stream_does_not_mix_votes_and_later_commits() {
    const PAUSE_TIMEOUT: Duration = Duration::from_secs(5);

    UTConfig::<()>::run(async {
        for advance_leadership in [false, true] {
            let old_vote = VoteOf::<UTConfig>::new_committed(1, 1);
            let prefix_end = log_id(1, 1, 8);
            let old_entry = log_id(1, 1, 9);
            let later_commit = log_id(3, 1, 13);
            tracing::info!(
                advance_leadership,
                "--- prepare the term-1 stream with an uncommitted entry at index 9"
            );
            let (mut state, publisher, _channels) = {
                let range = LogIdRange::new(Some(prefix_end), Some(old_entry));
                let inflight_id = InflightId::new(1);
                let replicate = Replicate::new_probe(range, inflight_id);
                let (_replicate_tx, replicate_rx) = UTConfig::<()>::watch_channel(Some(replicate));
                let (committed_tx, committed_rx) = UTConfig::<()>::watch_channel(Some(prefix_end));
                let accepted = IOId::new_log_io(old_vote.to_committed(), Some(old_entry));
                let (io_tx, io_rx) = UTConfig::<()>::watch_channel(accepted);
                let (cancel_tx, cancel_rx) = UTConfig::<()>::watch_channel(());
                let mut cancel_tx = Some(cancel_tx);
                let (backoff_reset_tx, backoff_reset_rx) = UTConfig::<()>::watch_channel(());
                let (_probe_tx, quorum_loss_probe_rx) = UTConfig::<()>::watch_channel(None);
                let (tx_notify, _rx_notify) = UTConfig::<()>::mpsc(1);
                let (paused_tx, paused_rx) = mpsc::channel();
                let (resume_tx, resume_rx) = mpsc::channel();
                let _backoff_state = BackoffState::<UTConfig>::new(backoff_reset_tx.clone());
                let backoff_consumer = _backoff_state.consumer(backoff_reset_rx, cancel_rx.clone());

                let state = StreamState::<UTConfig, PrefixStore> {
                    session_rx: ended_session(),
                    replication_context: ReplicationContext {
                        local_io_completion_tx: IOCompletionSender::channel().0,
                        id: 1,
                        target: 4,
                        leader_vote: old_vote.to_committed(),
                        stream_id: StreamId::new(1),
                        config: Arc::new(Config::default()),
                        tx_notify,
                        cancel_rx,
                        backoff_reset_tx,
                        replicate_batch: SharedReplicateBatch::new(),
                        quorum_loss_probe_rx,
                    },
                    event_watcher: EventWatcher {
                        replicate_rx,
                        committed_rx,
                        io_accepted_rx: io_rx.clone(),
                        io_submitted_rx: io_rx,
                    },
                    log_reader: Arc::new(UTConfig::<()>::mutex(PrefixStore {
                        empty_first: false,
                        reads: vec![],
                        during_read: None,
                        read_error: None,
                    })),
                    payload: Some(Payload::Probe { log_id_range: range }),
                    inflight_id: Some(inflight_id),
                    backoff_consumer,
                    inflight_append_queue: Arc::new(StdMutex::new(InflightAppendQueue::new())),
                    fatal_error: Arc::new(UTConfig::<()>::mutex(None)),
                    ended: Arc::new(AtomicBool::new(false)),
                    has_yielded_request: true,
                    after_leader_check: Some(Box::new(move || {
                        paused_tx.send(()).unwrap();
                        resume_rx.recv_timeout(PAUSE_TIMEOUT).expect("publisher must release the paused stream");
                    })),
                };

                let publisher = std::thread::spawn(move || {
                    paused_rx.recv_timeout(PAUSE_TIMEOUT).expect("next_request must reach the leadership check");
                    tracing::info!(
                        advance_leadership,
                        "--- publish accepted IO before the later leader commit"
                    );
                    {
                        if advance_leadership {
                            let vote = VoteOf::<UTConfig>::new_committed(2, 2).to_committed();
                            let log_id = log_id(2, 2, 9);
                            let accepted = IOId::new_log_io(vote, Some(log_id));
                            let published = io_tx.send_if_greater(accepted);
                            assert!(published);
                            drop(cancel_tx.take());

                            let vote = VoteOf::<UTConfig>::new_committed(3, 1).to_committed();
                            let accepted = IOId::new_log_io(vote, Some(later_commit));
                            let published = io_tx.send_if_greater(accepted);
                            assert!(published);
                            let published = committed_tx.send_if_greater(Some(later_commit));
                            assert!(published);
                        }
                        resume_tx.send(()).unwrap();
                        (cancel_tx, io_tx, committed_tx)
                    }
                });
                let channels = (_replicate_tx, _backoff_state, _probe_tx, _rx_notify);
                (state, publisher, channels)
            };

            let result = state.next_request_in_session().await;
            let _publishers = publisher.join().unwrap();
            let generated = result.unwrap();

            tracing::info!(
                advance_leadership,
                ?generated,
                "--- inspect the request produced by the leader's stream"
            );
            {
                let Some(request) = generated else {
                    assert!(advance_leadership, "an unchanged leader must produce a request");
                    continue;
                };
                assert_eq!(old_vote, request.vote);
                let expected_prev = Some(prefix_end);
                assert_eq!(expected_prev, request.prev_log_id);
                let expected_entries = vec![EntryOf::<UTConfig>::new_blank(old_entry)];
                assert_eq!(expected_entries, request.entries);
                let expected_commit = Some(prefix_end);
                assert_eq!(
                    expected_commit, request.leader_commit,
                    "next_request produced {request}"
                );
            }
        }
    });
}

/// The senders through which a test publishes RaftCore's commits and submitted logs to a stream of
/// [`new_stream()`], and the stream's other channels, which must stay open.
struct StreamInputs {
    committed_tx: WatchSenderOf<UTConfig, Option<LogIdOf<UTConfig>>>,
    io_tx: WatchSenderOf<UTConfig, IOId<UTConfig>>,
    _backoff_state: BackoffState<UTConfig>,
    _probe_tx: WatchSenderOf<UTConfig, Option<QuorumLossProbe<InstantOf<UTConfig>>>>,
    _rx_notify: MpscReceiverOf<UTConfig, Notification<UTConfig>>,
    _completed_rx: IOCompletionReceiver<UTConfig>,
}

/// Build a stream to node 2 that runs `payload` as `inflight_id`, while RaftCore's current plan for
/// node 2 has the inflight id `current`, or is dropped if `current` is `None`. The log is submitted
/// through index 20. Next to the stream, it returns the sender that publishes RaftCore's plan, the
/// sender whose drop closes the stream, and the stream's other inputs.
fn new_stream(
    payload: Payload<UTConfig>,
    inflight_id: Option<InflightId>,
    current: Option<InflightId>,
) -> (
    StreamState<UTConfig, PrefixStore>,
    WatchSenderOf<UTConfig, Option<Replicate<UTConfig>>>,
    WatchSenderOf<UTConfig, ()>,
    StreamInputs,
) {
    let vote = VoteOf::<UTConfig>::new_committed(1, 1).to_committed();
    let current = current.map(|id| Replicate::new_logs_since(Some(log_id(1, 1, 1)), id));
    let (replicate_tx, replicate_rx) = UTConfig::<()>::watch_channel(current);
    let (committed_tx, committed_rx) = UTConfig::<()>::watch_channel(None);
    let submitted = IOId::new_log_io(vote.clone(), Some(log_id(1, 1, 20)));
    let (io_tx, io_rx) = UTConfig::<()>::watch_channel(submitted);
    let (cancel_tx, cancel_rx) = UTConfig::<()>::watch_channel(());
    let (backoff_reset_tx, backoff_reset_rx) = UTConfig::<()>::watch_channel(());
    let (probe_tx, quorum_loss_probe_rx) = UTConfig::<()>::watch_channel(None);
    let (tx_notify, rx_notify) = UTConfig::<()>::mpsc(1);
    let (local_io_completion_tx, completed_rx) = IOCompletionSender::channel();
    let backoff_state = BackoffState::<UTConfig>::new(backoff_reset_tx.clone());
    let backoff_consumer = backoff_state.consumer(backoff_reset_rx, cancel_rx.clone());

    let state = StreamState::<UTConfig, PrefixStore> {
        session_rx: ended_session(),
        replication_context: ReplicationContext {
            local_io_completion_tx,
            id: 1,
            target: 2,
            leader_vote: vote,
            stream_id: StreamId::new(1),
            config: Arc::new(Config::default()),
            tx_notify,
            cancel_rx,
            backoff_reset_tx,
            replicate_batch: SharedReplicateBatch::new(),
            quorum_loss_probe_rx,
        },
        event_watcher: EventWatcher {
            replicate_rx,
            committed_rx,
            io_accepted_rx: io_rx.clone(),
            io_submitted_rx: io_rx,
        },
        log_reader: Arc::new(UTConfig::<()>::mutex(PrefixStore {
            empty_first: false,
            reads: vec![],
            during_read: None,
            read_error: None,
        })),
        payload: Some(payload),
        inflight_id,
        backoff_consumer,
        inflight_append_queue: Arc::new(StdMutex::new(InflightAppendQueue::new())),
        fatal_error: Arc::new(UTConfig::<()>::mutex(None)),
        ended: Arc::new(AtomicBool::new(false)),
        has_yielded_request: true,
        after_leader_check: None,
    };

    let inputs = StreamInputs {
        committed_tx,
        io_tx,
        _backoff_state: backoff_state,
        _probe_tx: probe_tx,
        _rx_notify: rx_notify,
        _completed_rx: completed_rx,
    };
    (state, replicate_tx, cancel_tx, inputs)
}

/// A `LogsSince` stream ends at its next request once RaftCore clears its plan, although entries
/// are left to send and no other plan is published. A transport that polls the stream on a task of
/// its own may still poll it after the session ended.
#[test]
fn logs_since_ends_once_its_plan_is_cleared() {
    UTConfig::<()>::run(async {
        let inflight_id = InflightId::new(1);
        let clear = Replicate::new_clear(InflightId::new(2));

        tracing::info!("--- with its plan current, the stream sends entry 6 after prev 5");
        let payload = Payload::LogsSince {
            prev: Some(log_id(1, 1, 5)),
        };
        let (mut state, replicate_tx, _cancel_tx, _channels) =
            new_stream(payload, Some(inflight_id), Some(inflight_id));
        let reads = {
            let request = state.next_request_in_session().await.unwrap().unwrap();
            assert_eq!(Some(log_id(1, 1, 5)), request.prev_log_id);
            assert_eq!(vec![EntryOf::<UTConfig>::new_blank(log_id(1, 1, 6))], request.entries);
            state.reads().await.len()
        };

        tracing::info!("--- RaftCore clears the plan while entries 7 to 20 are left: the stream ends");
        {
            replicate_tx.send(Some(clear.clone())).unwrap();

            let request = state.next_request_in_session().await.unwrap();
            assert!(request.is_none(), "expect no request, got {:?}", request);
            assert_eq!(reads, state.reads().await.len(), "no read after the plan is cleared");
        }

        tracing::info!("--- a stream waiting for entries after 20 ends once RaftCore clears its plan");
        {
            let payload = Payload::LogsSince {
                prev: Some(log_id(1, 1, 20)),
            };
            let (mut state, replicate_tx, _cancel_tx, _channels) =
                new_stream(payload, Some(inflight_id), Some(inflight_id));

            let clear_plan = async {
                replicate_tx.send(Some(clear)).unwrap();
            };
            let (request, ()) = futures_util::future::join(state.next_request_in_session(), clear_plan).await;
            let request = request.unwrap();
            assert!(request.is_none(), "expect no request, got {:?}", request);
            assert!(state.reads().await.is_empty());
        }
    });
}

/// A `LogsSince` stream ends at its next request once RaftCore publishes another plan, although
/// entries are left to send.
#[test]
fn logs_since_ends_once_its_plan_is_replaced() {
    UTConfig::<()>::run(async {
        let payload = Payload::LogsSince {
            prev: Some(log_id(1, 1, 5)),
        };
        let (mut state, _replicate_tx, _cancel_tx, _channels) =
            new_stream(payload, Some(InflightId::new(1)), Some(InflightId::new(2)));

        let request = state.next_request_in_session().await.unwrap();
        assert!(request.is_none(), "expect no request, got {:?}", request);
        assert!(state.reads().await.is_empty());
    });
}

/// A `LogsSince` stream that has sent every log, and has every request answered, holds a new commit
/// for `Config::commit_linger`, so that a log submitted meanwhile carries it. Without one, the
/// commit goes out alone once the linger has passed. A zero linger, or a request still unanswered,
/// sends it at once.
#[test]
fn held_commit_goes_out_with_the_next_log() {
    UTConfig::<()>::run(async {
        let id = InflightId::new(1);
        let vote = VoteOf::<UTConfig>::new_committed(1, 1).to_committed();
        let payload = Payload::LogsSince {
            prev: Some(log_id(1, 1, 20)),
        };
        let with_linger = |linger| {
            Arc::new(Config {
                commit_linger: Some(linger),
                ..Default::default()
            })
        };

        tracing::info!("--- with a 10 s linger, entry 21 submitted 5 ms after commit 20 carries it");
        {
            let (mut state, _replicate_tx, _cancel_tx, inputs) = new_stream(payload.clone(), Some(id), Some(id));
            state.replication_context.config = with_linger(Duration::from_secs(10));

            let started = UTConfig::<()>::now();
            let publish = async {
                inputs.committed_tx.send(Some(log_id(1, 1, 20))).unwrap();
                UTConfig::<()>::sleep(Duration::from_millis(5)).await;
                inputs.io_tx.send(IOId::new_log_io(vote.clone(), Some(log_id(1, 1, 21)))).unwrap();
            };
            let (request, ()) = futures_util::future::join(state.next_request_in_session(), publish).await;
            let request = request.unwrap().unwrap();

            assert_eq!(Some(log_id(1, 1, 20)), request.prev_log_id);
            assert_eq!(vec![EntryOf::<UTConfig>::new_blank(log_id(1, 1, 21))], request.entries);
            assert_eq!(Some(log_id(1, 1, 20)), request.leader_commit);
            let waited = UTConfig::<()>::now() - started;
            assert!(
                waited < Duration::from_secs(10),
                "sent before the linger ends, after {:?}",
                waited
            );
        }

        tracing::info!("--- with no new entry, commit 20 goes out alone once a 20 ms linger has passed");
        {
            let (mut state, _replicate_tx, _cancel_tx, inputs) = new_stream(payload.clone(), Some(id), Some(id));
            let linger = Duration::from_millis(20);
            state.replication_context.config = with_linger(linger);

            let started = UTConfig::<()>::now();
            inputs.committed_tx.send(Some(log_id(1, 1, 20))).unwrap();
            let request = state.next_request_in_session().await.unwrap().unwrap();

            assert_eq!(Some(log_id(1, 1, 20)), request.prev_log_id);
            assert!(request.entries.is_empty());
            assert_eq!(Some(log_id(1, 1, 20)), request.leader_commit);
            let waited = UTConfig::<()>::now() - started;
            assert!(waited >= linger, "held for the linger, but sent after {:?}", waited);
        }

        tracing::info!("--- with a zero linger, commit 20 goes out alone at once");
        {
            let (mut state, _replicate_tx, _cancel_tx, inputs) = new_stream(payload.clone(), Some(id), Some(id));
            state.replication_context.config = with_linger(Duration::ZERO);

            inputs.committed_tx.send(Some(log_id(1, 1, 20))).unwrap();
            let request = state.next_request_in_session().await.unwrap().unwrap();

            assert!(request.entries.is_empty());
            assert_eq!(Some(log_id(1, 1, 20)), request.leader_commit);
        }

        tracing::info!("--- with entry 20 unanswered, commit 19 goes out alone at once despite a 10 s linger");
        {
            let (mut state, _replicate_tx, _cancel_tx, inputs) = new_stream(payload, Some(id), Some(id));
            state.replication_context.config = with_linger(Duration::from_secs(10));
            state.inflight_append_queue.lock().unwrap().push(Some(log_id(1, 1, 19)), Some(log_id(1, 1, 20)));

            let started = UTConfig::<()>::now();
            inputs.committed_tx.send(Some(log_id(1, 1, 19))).unwrap();
            let request = state.next_request_in_session().await.unwrap().unwrap();

            assert!(request.entries.is_empty());
            assert_eq!(Some(log_id(1, 1, 19)), request.leader_commit);
            let waited = UTConfig::<()>::now() - started;
            assert!(
                waited < Duration::from_secs(10),
                "sent before the linger ends, after {:?}",
                waited
            );
        }
    });
}

/// A one-shot probe sends its only request while RaftCore has no current plan, as the entry-less
/// probe that delivers a commit after a dropped plan does.
#[test]
fn one_shot_probe_sends_without_a_current_plan() {
    UTConfig::<()>::run(async {
        let matching = Some(log_id(1, 1, 3));
        let payload = Payload::Probe {
            log_id_range: LogIdRange::new(matching, matching),
        };
        let (mut state, _replicate_tx, _cancel_tx, _channels) = new_stream(payload, None, None);

        let request = state.next_request_in_session().await.unwrap().unwrap();
        assert_eq!(matching, request.prev_log_id);
        assert!(request.entries.is_empty());
        assert!(state.next_request_in_session().await.unwrap().is_none());
    });
}

/// A read can overlap the end of the plan it reads for, and its entries are then not sent.
///
/// Here the read finds its first entry at index 9, as if logs through 8 had been purged, and a
/// request with `prev_log_id` 5 must not carry it. RaftCore keeps the entries of a plan that it
/// clears, replaces or closes until the replication task no longer reads for it, so the read finds
/// them, but they belong to a plan RaftCore no longer runs.
#[test]
fn read_that_outlives_its_plan_is_not_sent() {
    #[derive(Clone, Copy, Debug)]
    enum PlanEnd {
        Clear,
        Replace,
        Close,
    }

    UTConfig::<()>::run(async {
        let inflight_id = InflightId::new(1);
        let prev = Some(log_id(1, 1, 5));
        let logs_since = Payload::LogsSince { prev };
        let probe = Payload::Probe {
            log_id_range: LogIdRange::new(prev, Some(log_id(1, 1, 9))),
        };

        for payload in [logs_since, probe] {
            for end in [PlanEnd::Clear, PlanEnd::Replace, PlanEnd::Close] {
                tracing::info!(%payload, ?end, "--- the plan of the stream ends during its read");
                {
                    let (mut state, replicate_tx, cancel_tx, _channels) =
                        new_stream(payload.clone(), Some(inflight_id), Some(inflight_id));
                    let during_read: Box<dyn FnOnce(u64) -> u64 + Send + Sync> = match end {
                        PlanEnd::Clear => Box::new(move |start| {
                            replicate_tx.send(Some(Replicate::new_clear(InflightId::new(2)))).unwrap();
                            start
                        }),
                        PlanEnd::Replace => Box::new(move |start| {
                            let next = Replicate::new_logs_since(Some(log_id(1, 1, 8)), InflightId::new(2));
                            replicate_tx.send(Some(next)).unwrap();
                            start
                        }),
                        PlanEnd::Close => Box::new(move |_start| {
                            drop(cancel_tx);
                            9
                        }),
                    };
                    state.log_reader.lock().await.during_read = Some(during_read);

                    let request = state.next_request_in_session().await.unwrap();
                    assert!(request.is_none(), "expect no request, got {:?}", request);
                    assert_eq!(1, state.reads().await.len());
                }
            }
        }
    });
}

/// The async cancellation poll can yield even after the session is retired.
#[test]
fn retired_session_reads_nothing_when_cancellation_yields() {
    use futures_util::FutureExt;

    use crate::async_runtime::WatchReceiver;

    UTConfig::<()>::run(async {
        UTConfig::<()>::spawn(async {
            let id = InflightId::new(1);
            let payload = Payload::LogsSince {
                prev: Some(log_id(1, 1, 5)),
            };
            let (mut state, _replicate_tx, _cancel_tx, _channels) = new_stream(payload.clone(), Some(id), Some(id));
            let (session_tx, mut session_rx) = UTConfig::<()>::watch_channel(false);
            session_tx.send(true).unwrap();
            drop(session_tx);

            tracing::info!(
                ?id,
                "--- poll a retired session against an installed payload with no task budget"
            );
            {
                while tokio::task::coop::has_budget_remaining() {
                    let _ = tokio::task::coop::consume_budget().now_or_never();
                }
                assert!(session_rx.changed().now_or_never().is_none());

                state.session_rx = session_rx;
                let request = state.next_request().now_or_never();
                assert!(
                    state.log_reader.lock().await.reads.is_empty(),
                    "a retired session read the log"
                );
                assert_eq!(Some(payload), state.payload);
                assert!(matches!(request, Some(Ok(None))), "expected EOF, got {request:?}");
            }
        })
        .await
        .unwrap();
    });
}

/// Session EOF can interrupt the wait between reading a request and sending it.
#[test]
fn session_end_interrupts_backoff() {
    use futures_util::FutureExt;

    use crate::network::Backoff;

    UTConfig::<()>::run(async {
        let id = InflightId::new(1);
        let payload = Payload::LogsSince {
            prev: Some(log_id(1, 1, 5)),
        };
        let (mut state, _replicate_tx, _cancel_tx, _channels) = new_stream(payload, Some(id), Some(id));
        let (session_tx, session_rx) = UTConfig::<()>::watch_channel(false);
        state.session_rx = session_rx;
        let (reset_tx, reset_rx) = UTConfig::<()>::watch_channel(());
        let mut backoff_state = BackoffState::<UTConfig>::new(reset_tx);
        backoff_state.on_error(100);
        backoff_state.reconcile(|| Backoff::new(std::iter::repeat(Duration::from_secs(60))));
        let (_backoff_cancel_tx, backoff_cancel_rx) = UTConfig::<()>::watch_channel(());
        state.backoff_consumer = backoff_state.consumer(reset_rx, backoff_cancel_rx);

        tracing::info!("--- end the session while the generated request waits for retry backoff");
        {
            let mut next = Box::pin(state.next_request());
            let pending = next.as_mut().now_or_never();
            assert!(pending.is_none(), "the request should wait in backoff");

            session_tx.send(true).unwrap();
            let stopped = UTConfig::<()>::timeout(Duration::from_secs(1), next).await;
            assert!(
                matches!(stopped, Ok(Ok(None))),
                "the canceled request yielded {stopped:?}"
            );
        }

        assert_eq!(vec![(6, 21)], state.reads().await);
    });
}

/// A read ends at most `max_payload_entries` past its start, and at the end of the range when the
/// cap reaches beyond it, even when the cap is `u64::MAX` and the sum would overflow.
#[test]
fn read_log_entries_caps_the_end_without_overflow() {
    UTConfig::<()>::run(async {
        let id = InflightId::new(1);
        let prev = Some(log_id(1, 1, 5));
        let payload = Payload::LogsSince { prev };

        for (max_payload_entries, want_end) in [(u64::MAX, 9), (2, 8), (3, 9)] {
            tracing::info!(
                max_payload_entries,
                want_end,
                "--- read the range (5, 8], which leaves the entries 6 to 8"
            );
            {
                let (mut state, _replicate_tx, _cancel_tx, _channels) = new_stream(payload.clone(), Some(id), Some(id));
                state.replication_context.config = Arc::new(Config {
                    max_payload_entries,
                    ..Default::default()
                });
                let (_session_tx, session_rx) = UTConfig::<()>::watch_channel(false);
                state.session_rx = session_rx;

                let range = LogIdRange::new(prev, Some(log_id(1, 1, 8)));
                let (entries, read) = state.read_log_entries(range).await.unwrap().unwrap();

                assert_eq!(vec![(6, want_end)], state.reads().await);
                assert_eq!(vec![EntryOf::<UTConfig>::new_blank(log_id(1, 1, 6))], entries);
                assert_eq!(LogIdRange::new(prev, Some(log_id(1, 1, 6))), read);
            }
        }

        tracing::info!("--- with the cap at u64::MAX, an empty range (5, 5] is a heartbeat that reads nothing");
        {
            let (mut state, _replicate_tx, _cancel_tx, _channels) = new_stream(payload, Some(id), Some(id));
            state.replication_context.config = Arc::new(Config {
                max_payload_entries: u64::MAX,
                ..Default::default()
            });
            let (_session_tx, session_rx) = UTConfig::<()>::watch_channel(false);
            state.session_rx = session_rx;

            let range = LogIdRange::new(prev, prev);
            let (entries, read) = state.read_log_entries(range).await.unwrap().unwrap();

            assert!(state.reads().await.is_empty());
            assert!(entries.is_empty());
            assert_eq!(LogIdRange::new(prev, prev), read);
        }
    });
}

#[test]
fn log_read_error_survives_a_dropped_stream_and_a_later_vote() {
    use futures_util::StreamExt;

    UTConfig::<()>::run(async {
        let range = LogIdRange::new(Some(log_id(1, 1, 5)), Some(log_id(1, 1, 6)));
        let payload = Payload::Probe { log_id_range: range };
        let (mut state, _plan, _cancel, _channels) = new_stream(payload, None, None);
        let (_session, session_rx) = UTConfig::<()>::watch_channel(false);
        state.session_rx = session_rx;

        tracing::info!("--- fill the notification queue before node 1 reads log (1, 1, 6) for node 2");
        let tick = Notification::Tick { i: 1 };
        state.replication_context.tx_notify.send(tick).await.unwrap();
        let (completed, completed_rx) = IOCompletionSender::channel();
        state.replication_context.local_io_completion_tx = completed.clone();
        let failure = io::Error::other("replication read failed");
        let source = UTConfig::<()>::err_from_error(&failure);
        let reader = state.log_reader.clone();
        reader.lock().await.read_error = Some(failure);

        tracing::info!("--- drop the stream after the read fails, while it waits to record its close reason");
        {
            let close_reason = state.fatal_error.clone();
            let _held = close_reason.lock().await;
            let mut input = state.into_request_stream();
            let next = input.next();
            let polled = futures_util::poll!(next);
            assert!(
                polled.is_pending(),
                "the stream must still be waiting to record its close reason"
            );
            drop(input);
        }
        let reads = reader.lock().await.reads.clone();
        assert_eq!(vec![(6, 7)], reads);

        let expected = Some(StorageError::read_logs(source));
        let reported = completed_rx.borrow_watched().as_ref().err().cloned();
        assert_eq!(expected, reported);

        tracing::info!("--- node 1 saves its term-2 vote before RaftCore drains the queue");
        {
            let vote = VoteOf::<UTConfig>::new(2, 1);
            let io_id = IOId::new(&vote);
            completed.complete(io_id, IOCompletionKind::UpdateIOProgress);
            let reported = completed_rx.borrow_watched().as_ref().err().cloned();
            assert_eq!(expected, reported);
        }
    });
}
