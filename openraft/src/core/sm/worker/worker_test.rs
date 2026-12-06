use std::collections::BTreeMap;
use std::collections::BTreeSet;
use std::io;
use std::ops::Bound;
use std::ops::RangeBounds;
use std::pin::Pin;
use std::sync::Arc;
use std::sync::Mutex;
use std::sync::atomic::AtomicU64;
use std::sync::atomic::Ordering;
use std::time::Duration;

use futures_util::Stream;
use futures_util::TryStreamExt;

use crate::OptionalSend;
use crate::RaftLogReader;
use crate::RaftTypeConfig;
use crate::StorageError;
use crate::async_runtime::MpscReceiver;
use crate::async_runtime::MpscSender;
use crate::async_runtime::OneshotSender;
use crate::async_runtime::WatchReceiver;
use crate::core::ApplyResult;
use crate::core::notification::Notification;
use crate::core::sm::Command;
use crate::core::sm::Response;
use crate::core::sm::apply_batch::ApplyBatch;
use crate::core::sm::command_receiver::CommandReceiver;
use crate::core::sm::handle::Handle;
use crate::core::sm::worker::Worker;
use crate::core::sm::worker::work::Work;
use crate::engine::testing::UTConfig;
use crate::engine::testing::log_id;
use crate::entry::RaftEntry;
use crate::impls::OneshotResponder;
use crate::raft::ClientWriteResult;
use crate::raft::responder::core_responder::CoreResponder;
use crate::storage::EntryResponder;
use crate::storage::IOCompletionReceiver;
use crate::storage::IOCompletionSender;
use crate::storage::RaftStateMachine;
use crate::type_config::TypeConfigExt;
use crate::type_config::alias::EntryOf;
use crate::type_config::alias::LogIdOf;
use crate::type_config::alias::MpscReceiverOf;
use crate::type_config::alias::MpscSenderOf;
use crate::type_config::alias::OneshotReceiverOf;
use crate::type_config::alias::OneshotSenderOf;
use crate::type_config::alias::SnapshotMetaOf;
use crate::type_config::alias::SnapshotOf;
use crate::type_config::alias::StoredMembershipOf;

type Events = Arc<Mutex<Vec<String>>>;

const WAIT_TIMEOUT: Duration = Duration::from_secs(5);

/// Gates that hold an `apply()` or a read until the test releases them.
///
/// A gate is keyed by the stage and the first index of its range, such as `apply 2` or `read 2`.
/// It also lists the entries that reads leave out, as a store that loses an entry would.
#[derive(Clone, Default)]
struct Gates {
    gates: Arc<Mutex<BTreeMap<String, OneshotReceiverOf<UTConfig, ()>>>>,
    failures: Arc<Mutex<BTreeSet<String>>>,
    omitted: Arc<Mutex<BTreeSet<u64>>>,
}

impl Gates {
    /// Make the stage starting at `index` wait until the returned sender is dropped.
    fn gate(&self, stage: &str, index: u64) -> OneshotSenderOf<UTConfig, ()> {
        let (tx, rx) = UTConfig::<()>::oneshot();
        self.gates.lock().unwrap().insert(format!("{stage} {index}"), rx);
        tx
    }

    /// Wait for the gate of the stage starting at `index`, if the test set one.
    async fn pass(&self, stage: &str, index: u64) -> io::Result<()> {
        let gate = self.gates.lock().unwrap().remove(&format!("{stage} {index}"));
        if let Some(gate) = gate {
            let _released = gate.await;
        }
        let fail = self.failures.lock().unwrap().remove(&format!("{stage} {index}"));
        if fail {
            return Err(io::Error::other(format!("injected {stage} {index} failure")));
        }
        Ok(())
    }

    fn fail(&self, stage: &str, index: u64) {
        self.failures.lock().unwrap().insert(format!("{stage} {index}"));
    }

    /// Make every read leave out the entry at `index`.
    fn omit(&self, index: u64) {
        self.omitted.lock().unwrap().insert(index);
    }

    fn omits(&self, index: u64) -> bool {
        self.omitted.lock().unwrap().contains(&index)
    }
}

/// The log ids of the entries that each `apply()` call consumed, one list per call, in the order
/// the calls ran and the entries arrived.
type Applied = Arc<Mutex<Vec<Vec<LogIdOf<UTConfig>>>>>;

/// Records `apply [first,last]` once `apply()` has consumed its entries, and `done [first,last]`
/// when it returns; `ExternalFunc` commands record `func`.
///
/// Each `apply()` call also appends the log id of every entry it consumed to `applied`. The `n`th
/// list belongs to the `n`th `apply` event, so the events place each list relative to barriers.
///
/// An `apply()` with an `apply` gate on its first index waits for the gate before it returns. After
/// it takes an entry, it records the entry's index in `taken`, and waits for a `take` gate on it.
#[derive(Clone, Default)]
struct RecordingStateMachine {
    events: Events,
    applied: Applied,
    gates: Gates,
    taken: Arc<AtomicU64>,
}

impl RaftStateMachine<UTConfig> for RecordingStateMachine {
    type SnapshotData = ();
    type SnapshotBuilder = ();

    async fn applied_state(&mut self) -> Result<(Option<LogIdOf<UTConfig>>, StoredMembershipOf<UTConfig>), io::Error> {
        Ok((None, StoredMembershipOf::<UTConfig>::default()))
    }

    async fn apply<Strm>(&mut self, mut entries: Strm) -> Result<(), io::Error>
    where Strm: Stream<Item = Result<EntryResponder<UTConfig>, io::Error>> + Unpin + OptionalSend {
        let mut log_ids = Vec::new();
        while let Some((entry, responder)) = entries.try_next().await? {
            log_ids.push(entry.log_id());
            self.taken.store(entry.index(), Ordering::Relaxed);
            self.gates.pass("take", entry.index()).await?;
            if let Some(responder) = responder {
                responder.send(());
            }
        }
        let first = log_ids[0].index();
        let range = format!("[{},{}]", first, log_ids[log_ids.len() - 1].index());
        self.events.lock().unwrap().push(format!("apply {range}"));
        self.applied.lock().unwrap().push(log_ids);

        self.gates.pass("apply", first).await?;
        self.events.lock().unwrap().push(format!("done {range}"));
        Ok(())
    }

    async fn get_snapshot_builder(&mut self) -> Self::SnapshotBuilder {}

    async fn install_snapshot(&mut self, _meta: &SnapshotMetaOf<UTConfig>, _snapshot: ()) -> Result<(), io::Error> {
        Err(io::Error::from(io::ErrorKind::Unsupported))
    }

    async fn get_current_snapshot(&mut self) -> Result<Option<SnapshotOf<UTConfig, ()>>, io::Error> {
        let event = "snapshot".to_string();
        let mut events = self.events.lock().unwrap();
        events.push(event);
        Ok(None)
    }
}

/// Returns a blank entry of term 1 for every index in the requested range, and records each
/// read as `read [first,last]`.
///
/// A read with a `read` gate on its first index waits for the gate before it returns.
struct BlankLogReader {
    events: Events,
    gates: Gates,
}

impl RaftLogReader<UTConfig> for BlankLogReader {
    async fn try_get_log_entries<RB>(&mut self, range: RB) -> Result<Vec<EntryOf<UTConfig>>, io::Error>
    where RB: RangeBounds<u64> + Clone + std::fmt::Debug + OptionalSend {
        let start = match range.start_bound() {
            Bound::Included(start) => *start,
            Bound::Excluded(start) => start + 1,
            Bound::Unbounded => 0,
        };
        let end = match range.end_bound() {
            Bound::Included(end) => end + 1,
            Bound::Excluded(end) => *end,
            Bound::Unbounded => unreachable!("the worker reads bounded ranges"),
        };
        let event = format!("read [{},{}]", start, end - 1);
        self.events.lock().unwrap().push(event);
        self.gates.pass("read", start).await?;
        let indexes = (start..end).filter(|index| !self.gates.omits(*index));
        let entries = indexes.map(|index| EntryOf::<UTConfig>::new_blank(log_id(1, 0, index)));
        Ok(entries.collect())
    }

    async fn read_vote(&mut self) -> Result<Option<<UTConfig as RaftTypeConfig>::Vote>, io::Error> {
        Ok(None)
    }
}

fn apply_cmd(
    first: u64,
    last: u64,
) -> (
    Command<UTConfig, RecordingStateMachine>,
    OneshotReceiverOf<UTConfig, ClientWriteResult<UTConfig>>,
) {
    let (responder, rx) = OneshotResponder::new_pair();
    let responders = vec![(last, CoreResponder::UserDefined(responder))];
    let cmd = Command::apply(log_id(1, 0, first), log_id(1, 0, last), responders);
    (cmd, rx)
}

/// The log ids of the entries that `apply_cmd(first, last)` submits, in log order.
fn log_ids(first: u64, last: u64) -> Vec<LogIdOf<UTConfig>> {
    (first..=last).map(|index| log_id(1, 0, index)).collect()
}

fn record_func(name: &'static str) -> Command<UTConfig, RecordingStateMachine> {
    Command::ExternalFunc {
        func: Box::new(move |sm: &mut RecordingStateMachine| {
            let events = sm.events.clone();
            Box::pin(async move { events.lock().unwrap().push(name.to_string()) })
        }),
    }
}

/// Spawn a worker on `sm` with a log reader that records into `sm.events`.
///
/// The handle keeps the command channel open. The completion watch reports storage failures.
fn spawn_worker(
    sm: RecordingStateMachine,
    cmd_tx: MpscSenderOf<UTConfig, Command<UTConfig, RecordingStateMachine>>,
    cmd_rx: MpscReceiverOf<UTConfig, Command<UTConfig, RecordingStateMachine>>,
    resp_tx: MpscSenderOf<UTConfig, Notification<UTConfig>>,
) -> (Handle<UTConfig, RecordingStateMachine>, IOCompletionReceiver<UTConfig>) {
    let log_reader = BlankLogReader {
        events: sm.events.clone(),
        gates: sm.gates.clone(),
    };
    let cmd_rx = CommandReceiver::new(cmd_rx, false);
    let span = tracing::Span::none();
    let (local_io_completion_tx, rx) = IOCompletionSender::channel();
    let handle = Worker::spawn(
        0,
        sm,
        log_reader,
        resp_tx,
        local_io_completion_tx,
        (cmd_tx, cmd_rx),
        span,
    );
    (handle, rx)
}

/// Receive the next `Apply` response of the worker as `(since, end, last_applied)`.
async fn recv_applied(
    resp_rx: &mut MpscReceiverOf<UTConfig, Notification<UTConfig>>,
) -> anyhow::Result<(u64, u64, LogIdOf<UTConfig>)> {
    let notification = resp_rx.recv().await.expect("the worker sends one response per batch");
    let Notification::StateMachine {
        response: Response::Apply(result),
    } = notification
    else {
        anyhow::bail!("expected an apply response, got {}", notification);
    };
    Ok((result.since, result.end, result.last_applied))
}

async fn recv_storage_error(rx: &mut IOCompletionReceiver<UTConfig>) -> anyhow::Result<StorageError<UTConfig>> {
    let wait = rx.wait_until(Result::is_err);
    let result = UTConfig::<()>::timeout(WAIT_TIMEOUT, wait).await??;
    Ok(result.unwrap_err())
}

/// Wait until `events` contains `event`.
async fn wait_event(events: &Events, event: &str) {
    for _ in 0..5_000 {
        if events.lock().unwrap().iter().any(|e| e == event) {
            return;
        }
        UTConfig::<()>::sleep(Duration::from_millis(1)).await;
    }
    panic!("timed out waiting for {event:?}, got: {:?}", events.lock().unwrap());
}

/// Poll a worker that this task drives itself until `events` contains `event`.
///
/// Each poll must return `Pending`. When this returns, the poll that recorded `event` has
/// finished, so the worker has already run on to its next await point after the event. Sleeping
/// between polls lets the runtime restore the cooperative budget that channel operations consume.
async fn drive_until<W>(worker: &mut Pin<Box<W>>, events: &Events, event: &str)
where W: Future<Output = Result<(), StorageError<UTConfig>>> {
    for _ in 0..5_000 {
        let polled = futures_util::poll!(worker.as_mut());
        let pending = polled.is_pending();
        assert!(pending, "the worker runs until its commands end: {polled:?}");
        if events.lock().unwrap().iter().any(|e| e == event) {
            return;
        }
        UTConfig::<()>::sleep(Duration::from_millis(1)).await;
    }
    panic!("timed out driving to {event:?}, got: {:?}", events.lock().unwrap());
}

/// Contiguous queued `Apply` commands run as one `apply()` call, and merging stops at the first
/// other command, which keeps its place in the order.
///
/// `UTConfig::run()` provides the `LocalSet` that spawning needs with the `single-threaded`
/// feature.
#[test]
fn merge_queued_apply_commands() -> anyhow::Result<()> {
    UTConfig::<()>::run(merge_queued_apply_commands_async())
}

async fn merge_queued_apply_commands_async() -> anyhow::Result<()> {
    let sm = RecordingStateMachine::default();
    let events = sm.events.clone();
    let applied = sm.applied.clone();
    let (cmd_tx, cmd_rx) = UTConfig::<()>::mpsc(16);
    let (resp_tx, mut resp_rx) = UTConfig::<()>::mpsc(16);

    tracing::info!("--- queue Apply [1,2], [3,3], ExternalFunc, Apply [4,4] before the worker starts");
    let client_rxs = {
        let (cmd_1, rx_1) = apply_cmd(1, 2);
        let (cmd_2, rx_2) = apply_cmd(3, 3);
        let (cmd_3, rx_3) = apply_cmd(4, 4);
        for cmd in [cmd_1, cmd_2, record_func("func"), cmd_3] {
            let sent = cmd_tx.send(cmd).await;
            assert!(sent.is_ok(), "the channel has room for every command");
        }
        [rx_1, rx_2, rx_3]
    };

    tracing::info!("--- start the worker and collect its Apply responses");
    {
        let _handle = spawn_worker(sm, cmd_tx, cmd_rx, resp_tx);

        let mut results = Vec::new();
        for _ in 0..2 {
            results.push(recv_applied(&mut resp_rx).await?);
        }
        let want = vec![(1, 4, log_id(1, 0, 3)), (4, 5, log_id(1, 0, 4))];
        assert_eq!(want, results);

        let got = events.lock().unwrap().clone();
        let want = vec![
            "read [1,3]",
            "apply [1,3]",
            "done [1,3]",
            "func",
            "read [4,4]",
            "apply [4,4]",
            "done [4,4]",
        ];
        assert_eq!(want, got);

        let got = applied_snapshot(&applied);
        let want = vec![[log_ids(1, 2), log_ids(3, 3)].concat(), log_ids(4, 4)];
        assert_eq!(want, got);
    }

    tracing::info!("--- every client of a merged command receives its response");
    {
        let mut responded = Vec::new();
        for rx in client_rxs {
            let response = rx.await??;
            responded.push(response.log_id);
        }
        let want = vec![log_id(1, 0, 2), log_id(1, 0, 3), log_id(1, 0, 4)];
        assert_eq!(want, responded);
    }

    Ok(())
}

/// The reader fills the loaded channel while an earlier apply is held. The applier coalesces
/// that queued prefix without waiting for a later read, and preserves the function barrier.
#[test]
fn read_next_batch_while_applying() -> anyhow::Result<()> {
    UTConfig::<()>::run(read_next_batch_while_applying_async())
}

async fn read_next_batch_while_applying_async() -> anyhow::Result<()> {
    let sm = RecordingStateMachine::default();
    let events = sm.events.clone();
    let applied = sm.applied.clone();
    let gates = sm.gates.clone();
    let (cmd_tx, cmd_rx) = UTConfig::<()>::mpsc(16);
    let (resp_tx, mut resp_rx) = UTConfig::<()>::mpsc(16);
    let apply_1 = gates.gate("apply", 1);
    let apply_2 = gates.gate("apply", 2);
    let read_5 = gates.gate("read", 5);
    let _handle = spawn_worker(sm, cmd_tx.clone(), cmd_rx, resp_tx);

    tracing::info!("--- hold A applying, then read and queue B and C in the loaded channel");
    {
        let (command, _client) = apply_cmd(1, 1);
        let sent = cmd_tx.send(command).await;
        let accepted = sent.is_ok();
        assert!(accepted);
        wait_event(&events, "apply [1,1]").await;
        let (command, _client) = apply_cmd(2, 3);
        let sent = cmd_tx.send(command).await;
        let accepted = sent.is_ok();
        assert!(accepted);
        wait_event(&events, "read [2,3]").await;
        let (command, _client) = apply_cmd(4, 4);
        let sent = cmd_tx.send(command).await;
        let accepted = sent.is_ok();
        assert!(accepted);
        wait_event(&events, "read [4,4]").await;
    }

    tracing::info!("--- reader D starts only after B and C were forwarded; hold D before the FIFO barrier");
    {
        let (command, _client) = apply_cmd(5, 5);
        let sent = cmd_tx.send(command).await;
        let accepted = sent.is_ok();
        assert!(accepted);
        wait_event(&events, "read [5,5]").await;
        let (tail, _client) = apply_cmd(6, 6);
        for command in [record_func("func"), tail] {
            let sent = cmd_tx.send(command).await;
            let accepted = sent.is_ok();
            assert!(accepted);
        }
        drop(apply_1);
        let first = recv_applied(&mut resp_rx).await?;
        let last = log_id(1, 0, 1);
        let expected = (1, 2, last);
        assert_eq!(expected, first);
        wait_event(&events, "apply [2,4]").await;
    }

    tracing::info!("--- apply the already-queued loaded prefix before releasing D");
    {
        drop(apply_2);
        let next = recv_applied(&mut resp_rx).await?;
        let last = log_id(1, 0, 4);
        let expected = (2, 5, last);
        assert_eq!(expected, next);
        let actual = event_snapshot(&events);
        let expected = vec![
            "read [1,1]",
            "apply [1,1]",
            "read [2,3]",
            "read [4,4]",
            "read [5,5]",
            "done [1,1]",
            "apply [2,4]",
            "done [2,4]",
        ];
        assert_eq!(expected, actual);
        let actual = applied_snapshot(&applied);
        let expected = vec![log_ids(1, 1), [log_ids(2, 3), log_ids(4, 4)].concat()];
        assert_eq!(expected, actual);
        drop(read_5);
    }

    tracing::info!("--- D applies before the function permits the final log read");
    {
        let next = recv_applied(&mut resp_rx).await?;
        let last = log_id(1, 0, 5);
        let expected = (5, 6, last);
        assert_eq!(expected, next);
        let tail = recv_applied(&mut resp_rx).await?;
        let last = log_id(1, 0, 6);
        let expected = (6, 7, last);
        assert_eq!(expected, tail);
        let actual = event_snapshot(&events);
        let expected = vec![
            "read [1,1]",
            "apply [1,1]",
            "read [2,3]",
            "read [4,4]",
            "read [5,5]",
            "done [1,1]",
            "apply [2,4]",
            "done [2,4]",
            "apply [5,5]",
            "done [5,5]",
            "func",
            "read [6,6]",
            "apply [6,6]",
            "done [6,6]",
        ];
        assert_eq!(expected, actual);
        let actual = applied_snapshot(&applied);
        let expected = vec![
            log_ids(1, 1),
            [log_ids(2, 3), log_ids(4, 4)].concat(),
            log_ids(5, 5),
            log_ids(6, 6),
        ];
        assert_eq!(expected, actual);
    }
    Ok(())
}

/// A completed apply is published while the following read remains gated, and later commands
/// retain their order after the read resumes.
#[test]
fn publish_apply_before_next_read_finishes() -> anyhow::Result<()> {
    UTConfig::<()>::run(publish_apply_before_next_read_finishes_async())
}

async fn publish_apply_before_next_read_finishes_async() -> anyhow::Result<()> {
    let sm = RecordingStateMachine::default();
    let events = sm.events.clone();
    let gates = sm.gates.clone();
    let (cmd_tx, cmd_rx) = UTConfig::<()>::mpsc(16);
    let (resp_tx, mut resp_rx) = UTConfig::<()>::mpsc(16);
    let read_2 = gates.gate("read", 2);
    let apply_1 = gates.gate("apply", 1);
    let _handle = spawn_worker(sm, cmd_tx.clone(), cmd_rx, resp_tx);

    tracing::info!("--- start read [1,1], then queue a separate read-ahead batch [2,2]");
    {
        let (cmd, _rx) = apply_cmd(1, 1);
        let sent = cmd_tx.send(cmd).await;
        assert!(sent.is_ok(), "the worker is running");
        wait_event(&events, "apply [1,1]").await;
        let (cmd, _rx) = apply_cmd(2, 2);
        let sent = cmd_tx.send(cmd).await;
        assert!(sent.is_ok(), "the worker is running");
        wait_event(&events, "read [2,2]").await;
    }

    tracing::info!("--- complete apply [1,1] while read [2,2] stays held");
    {
        let cmd = record_func("func");
        let sent = cmd_tx.send(cmd).await;
        assert!(sent.is_ok(), "the worker is running");
        let (cmd, _rx) = apply_cmd(3, 3);
        let sent = cmd_tx.send(cmd).await;
        assert!(sent.is_ok(), "the worker is running");
        drop(apply_1);
        let applied = UTConfig::<()>::timeout(WAIT_TIMEOUT, recv_applied(&mut resp_rx)).await??;
        assert_eq!((1, 2, log_id(1, 0, 1)), applied);
        let got = events.lock().unwrap().clone();
        let want = vec!["read [1,1]", "apply [1,1]", "read [2,2]", "done [1,1]"];
        assert_eq!(want, got);
    }

    tracing::info!("--- release read [2,2]; apply [2,2], the function and apply [3,3] retain FIFO order");
    {
        drop(read_2);
        let applied = UTConfig::<()>::timeout(WAIT_TIMEOUT, recv_applied(&mut resp_rx)).await??;
        assert_eq!((2, 3, log_id(1, 0, 2)), applied);
        let applied = UTConfig::<()>::timeout(WAIT_TIMEOUT, recv_applied(&mut resp_rx)).await??;
        assert_eq!((3, 4, log_id(1, 0, 3)), applied);
        let got = events.lock().unwrap().clone();
        let want = vec![
            "read [1,1]",
            "apply [1,1]",
            "read [2,2]",
            "done [1,1]",
            "apply [2,2]",
            "done [2,2]",
            "func",
            "read [3,3]",
            "apply [3,3]",
            "done [3,3]",
        ];
        assert_eq!(want, got);
    }
    Ok(())
}

/// An apply failure cancels a later read instead of waiting for that read to finish.
#[test]
fn apply_error_cancels_next_read() -> anyhow::Result<()> {
    UTConfig::<()>::run(apply_error_cancels_next_read_async())
}

async fn apply_error_cancels_next_read_async() -> anyhow::Result<()> {
    let sm = RecordingStateMachine::default();
    let events = sm.events.clone();
    let gates = sm.gates.clone();
    let (cmd_tx, cmd_rx) = UTConfig::<()>::mpsc(16);
    let (resp_tx, _resp_rx) = UTConfig::<()>::mpsc(16);
    let read_2 = gates.gate("read", 2);
    let apply_1 = gates.gate("apply", 1);
    gates.fail("apply", 1);
    let (_handle, mut io) = spawn_worker(sm, cmd_tx.clone(), cmd_rx, resp_tx);

    tracing::info!("--- hold apply [1,1] and the later read [2,2]");
    {
        let (cmd, _rx) = apply_cmd(1, 1);
        let sent = cmd_tx.send(cmd).await;
        assert!(sent.is_ok(), "the worker is running");
        wait_event(&events, "apply [1,1]").await;
        let (cmd, _rx) = apply_cmd(2, 2);
        let sent = cmd_tx.send(cmd).await;
        assert!(sent.is_ok(), "the worker is running");
        wait_event(&events, "read [2,2]").await;
    }

    tracing::info!("--- fail apply [1,1] without releasing read [2,2]");
    {
        drop(apply_1);
        let error = recv_storage_error(&mut io).await?;
        let source = io::Error::other("injected apply 1 failure");
        let source = UTConfig::<()>::err_from_error(&source);
        let expected = StorageError::apply(log_id(1, 0, 1), source);
        assert_eq!(expected, error);
        let released = read_2.send(());
        assert_eq!(Err(()), released);
        let got = events.lock().unwrap().clone();
        let want = vec!["read [1,1]", "apply [1,1]", "read [2,2]"];
        assert_eq!(want, got);
    }
    Ok(())
}

/// A read-ahead error stays behind the earlier apply's successful notification.
#[test]
fn next_read_error_follows_apply_success() -> anyhow::Result<()> {
    UTConfig::<()>::run(next_read_error_follows_apply_success_async())
}

async fn next_read_error_follows_apply_success_async() -> anyhow::Result<()> {
    let sm = RecordingStateMachine::default();
    let events = sm.events.clone();
    let gates = sm.gates.clone();
    let (cmd_tx, cmd_rx) = UTConfig::<()>::mpsc(16);
    let (resp_tx, mut resp_rx) = UTConfig::<()>::mpsc(16);
    let apply_1 = gates.gate("apply", 1);
    gates.fail("read", 2);
    let (_handle, mut io) = spawn_worker(sm, cmd_tx.clone(), cmd_rx, resp_tx);

    tracing::info!("--- finish the failing read [2,2] while apply [1,1] stays held");
    {
        let (cmd, _rx) = apply_cmd(1, 1);
        let sent = cmd_tx.send(cmd).await;
        assert!(sent.is_ok(), "the worker is running");
        wait_event(&events, "apply [1,1]").await;
        let (cmd, _rx) = apply_cmd(2, 2);
        let sent = cmd_tx.send(cmd).await;
        assert!(sent.is_ok(), "the worker is running");
        wait_event(&events, "read [2,2]").await;
        let mut response = std::pin::pin!(resp_rx.recv());
        let polled = futures_util::poll!(response.as_mut());
        let pending = polled.is_pending();
        assert!(pending, "the held apply has not completed");
        let reported = io.borrow_watched().clone();
        let expected = Ok(Default::default());
        assert_eq!(expected, reported, "the held apply precedes the read error");
    }

    tracing::info!("--- release apply [1,1] and receive its success before the read [2,2] error");
    {
        drop(apply_1);
        let applied = UTConfig::<()>::timeout(WAIT_TIMEOUT, recv_applied(&mut resp_rx)).await??;
        assert_eq!((1, 2, log_id(1, 0, 1)), applied);
        let error = recv_storage_error(&mut io).await?;
        let source = io::Error::other("injected read 2 failure");
        let source = UTConfig::<()>::err_from_error(&source);
        let expected = StorageError::read_log_at_index(2, source);
        assert_eq!(expected, error, "the worker reports the read error, not an apply error");
        let got = events.lock().unwrap().clone();
        let want = vec!["read [1,1]", "apply [1,1]", "read [2,2]", "done [1,1]"];
        assert_eq!(want, got);
    }
    Ok(())
}

/// While the applier waits for notification capacity, the reader still finishes a held read,
/// forwards it, and starts the next one; then both bounded queues drain in command order.
///
/// The test polls the worker future itself until the notification send is pending, so the
/// held read is released only after the applier is blocked on that send.
#[test]
fn full_notification_channel_keeps_read_progress() -> anyhow::Result<()> {
    UTConfig::<()>::run(full_notification_channel_keeps_read_progress_async())
}

async fn full_notification_channel_keeps_read_progress_async() -> anyhow::Result<()> {
    let sm = RecordingStateMachine::default();
    let events = sm.events.clone();
    let gates = sm.gates.clone();
    let (cmd_tx, cmd_rx) = UTConfig::<()>::mpsc(1);
    let (resp_tx, mut resp_rx) = UTConfig::<()>::mpsc(1);
    let apply_1 = gates.gate("apply", 1);
    let read_2 = gates.gate("read", 2);
    let read_3 = gates.gate("read", 3);

    tracing::info!("--- fill the only notification slot before starting the worker");
    {
        let applied = ApplyResult {
            since: 0,
            end: 1,
            last_applied: log_id(1, 0, 0),
        };
        let response = Response::Apply(applied);
        let notification = Notification::sm(response);
        let sent = resp_tx.send(notification).await;
        assert!(sent.is_ok(), "the notification slot is empty");
    }
    let mut worker = {
        let log_reader = BlankLogReader {
            events: events.clone(),
            gates: gates.clone(),
        };
        let cmd_rx = CommandReceiver::new(cmd_rx, false);
        let (local_io_completion_tx, _) = IOCompletionSender::channel();
        let worker = Worker {
            local_io_completion_tx,
            id: 0,
            state_machine: sm,
            resp_tx,
        };
        Box::pin(worker.worker_loop(log_reader, cmd_rx))
    };

    tracing::info!("--- poll the worker in this task until apply [1,1] and read [2,2] are both held");
    {
        let (cmd, _rx) = apply_cmd(1, 1);
        let sent = cmd_tx.send(cmd).await;
        assert!(sent.is_ok(), "the command slot is empty");
        drive_until(&mut worker, &events, "apply [1,1]").await;
        let (cmd, _rx) = apply_cmd(2, 2);
        let sent = cmd_tx.send(cmd).await;
        assert!(sent.is_ok(), "the worker took apply [1,1] from the command slot");
        drive_until(&mut worker, &events, "read [2,2]").await;
    }

    tracing::info!("--- release apply [1,1]; the poll recording done [1,1] then waits in the notification send");
    {
        drop(apply_1);
        drive_until(&mut worker, &events, "done [1,1]").await;
        let got = event_snapshot(&events);
        let want = vec!["read [1,1]", "apply [1,1]", "read [2,2]", "done [1,1]"];
        assert_eq!(want, got);
    }

    tracing::info!(
        "--- spawn the blocked worker and queue apply [3,3]; the feeder takes no command while read [2,2] is held"
    );
    let _running = UTConfig::<()>::spawn(worker);
    let func_send = {
        let (cmd, _rx) = apply_cmd(3, 3);
        let sent = cmd_tx.send(cmd).await;
        assert!(sent.is_ok(), "the worker took apply [2,2] from the command slot");
        let mut send = Box::pin(cmd_tx.send(record_func("func")));
        let polled = futures_util::poll!(send.as_mut());
        assert!(polled.is_pending(), "apply [3,3] occupies the only command slot");
        send
    };

    tracing::info!("--- release read [2,2]; the feeder forwards it, takes apply [3,3] and starts read [3,3]");
    let send = {
        drop(read_2);
        wait_event(&events, "read [3,3]").await;
        let got = event_snapshot(&events);
        let want = vec!["read [1,1]", "apply [1,1]", "read [2,2]", "done [1,1]", "read [3,3]"];
        assert_eq!(want, got);
        let sent = UTConfig::<()>::timeout(WAIT_TIMEOUT, func_send).await?;
        assert!(sent.is_ok(), "the feeder took apply [3,3] and freed command capacity");
        let (cmd, _rx) = apply_cmd(4, 4);
        let mut send = Box::pin(cmd_tx.send(cmd));
        let polled = futures_util::poll!(send.as_mut());
        assert!(
            polled.is_pending(),
            "the function occupies the only command slot while read [3,3] is held"
        );
        send
    };

    tracing::info!("--- drain the notifications while read [3,3] stays held; the applier then applies [2,2]");
    {
        let applied = UTConfig::<()>::timeout(WAIT_TIMEOUT, recv_applied(&mut resp_rx)).await??;
        assert_eq!((0, 1, log_id(1, 0, 0)), applied);
        let applied = UTConfig::<()>::timeout(WAIT_TIMEOUT, recv_applied(&mut resp_rx)).await??;
        assert_eq!((1, 2, log_id(1, 0, 1)), applied);
        let applied = UTConfig::<()>::timeout(WAIT_TIMEOUT, recv_applied(&mut resp_rx)).await??;
        assert_eq!((2, 3, log_id(1, 0, 2)), applied);
        let got = event_snapshot(&events);
        let want = vec![
            "read [1,1]",
            "apply [1,1]",
            "read [2,2]",
            "done [1,1]",
            "read [3,3]",
            "apply [2,2]",
            "done [2,2]",
        ];
        assert_eq!(want, got);
    }

    tracing::info!("--- release read [3,3] and finish every command in FIFO order");
    {
        drop(read_3);
        let sent = UTConfig::<()>::timeout(WAIT_TIMEOUT, send).await?;
        assert!(sent.is_ok(), "the feeder takes the function and frees command capacity");
        let send = cmd_tx.send(record_func("tail_func"));
        let sent = UTConfig::<()>::timeout(WAIT_TIMEOUT, send).await?;
        assert!(sent.is_ok(), "the feeder takes apply [4,4] after the function runs");
        let applied = UTConfig::<()>::timeout(WAIT_TIMEOUT, recv_applied(&mut resp_rx)).await??;
        assert_eq!((3, 4, log_id(1, 0, 3)), applied);
        let applied = UTConfig::<()>::timeout(WAIT_TIMEOUT, recv_applied(&mut resp_rx)).await??;
        assert_eq!((4, 5, log_id(1, 0, 4)), applied);
        wait_event(&events, "tail_func").await;
        let got = event_snapshot(&events);
        let want = vec![
            "read [1,1]",
            "apply [1,1]",
            "read [2,2]",
            "done [1,1]",
            "read [3,3]",
            "apply [2,2]",
            "done [2,2]",
            "apply [3,3]",
            "done [3,3]",
            "func",
            "read [4,4]",
            "apply [4,4]",
            "done [4,4]",
            "tail_func",
        ];
        assert_eq!(want, got);
    }
    Ok(())
}

#[test]
fn late_commands_continue_prefetch_before_apply_finishes() -> anyhow::Result<()> {
    UTConfig::<()>::run(late_commands_continue_prefetch_before_apply_finishes_async())
}

async fn late_commands_continue_prefetch_before_apply_finishes_async() -> anyhow::Result<()> {
    let sm = RecordingStateMachine::default();
    let events = sm.events.clone();
    let applied = sm.applied.clone();
    let gates = sm.gates.clone();
    let (cmd_tx, cmd_rx) = UTConfig::<()>::mpsc(16);
    let (resp_tx, mut resp_rx) = UTConfig::<()>::mpsc(16);
    let apply_1 = gates.gate("apply", 1);
    let read_2 = gates.gate("read", 2);
    let read_4 = gates.gate("read", 4);
    let _handle = spawn_worker(sm, cmd_tx.clone(), cmd_rx, resp_tx);
    let mut clients = Vec::new();

    tracing::info!("--- start an apply without an initial prefetch, then admit work during a held read");
    {
        let (command, client) = apply_cmd(1, 1);
        clients.push(client);
        let sent = cmd_tx.send(command).await;
        let accepted = sent.is_ok();
        assert!(accepted);
        wait_event(&events, "apply [1,1]").await;
        let (command, client) = apply_cmd(2, 2);
        clients.push(client);
        let sent = cmd_tx.send(command).await;
        let accepted = sent.is_ok();
        assert!(accepted);
        wait_event(&events, "read [2,2]").await;
        let (command, client) = apply_cmd(3, 3);
        clients.push(client);
        let sent = cmd_tx.send(command).await;
        let accepted = sent.is_ok();
        assert!(accepted);
        drop(read_2);
        wait_event(&events, "read [3,3]").await;
    }

    tracing::info!("--- the next read proves B and C were enqueued before the original apply finishes");
    {
        let (command, client) = apply_cmd(4, 4);
        clients.push(client);
        let sent = cmd_tx.send(command).await;
        let accepted = sent.is_ok();
        assert!(accepted);
        wait_event(&events, "read [4,4]").await;
        let (tail, client) = apply_cmd(5, 5);
        clients.push(client);
        for command in [record_func("func"), tail] {
            let sent = cmd_tx.send(command).await;
            let accepted = sent.is_ok();
            assert!(accepted);
        }
        let actual = event_snapshot(&events);
        let expected = vec!["read [1,1]", "apply [1,1]", "read [2,2]", "read [3,3]", "read [4,4]"];
        assert_eq!(expected, actual);
        drop(apply_1);
        let first = recv_applied(&mut resp_rx).await?;
        let last = log_id(1, 0, 1);
        let expected = (1, 2, last);
        assert_eq!(expected, first);
        let next = recv_applied(&mut resp_rx).await?;
        let last = log_id(1, 0, 3);
        let expected = (2, 4, last);
        assert_eq!(expected, next);
    }

    tracing::info!("--- release the last read and verify the barrier and every client response");
    {
        drop(read_4);
        let fourth = recv_applied(&mut resp_rx).await?;
        let last = log_id(1, 0, 4);
        let expected = (4, 5, last);
        assert_eq!(expected, fourth);
        let fifth = recv_applied(&mut resp_rx).await?;
        let last = log_id(1, 0, 5);
        let expected = (5, 6, last);
        assert_eq!(expected, fifth);
        let actual = event_snapshot(&events);
        let expected = vec![
            "read [1,1]",
            "apply [1,1]",
            "read [2,2]",
            "read [3,3]",
            "read [4,4]",
            "done [1,1]",
            "apply [2,3]",
            "done [2,3]",
            "apply [4,4]",
            "done [4,4]",
            "func",
            "read [5,5]",
            "apply [5,5]",
            "done [5,5]",
        ];
        assert_eq!(expected, actual);
        let actual = applied_snapshot(&applied);
        let expected = vec![
            log_ids(1, 1),
            [log_ids(2, 2), log_ids(3, 3)].concat(),
            log_ids(4, 4),
            log_ids(5, 5),
        ];
        assert_eq!(expected, actual);
        let mut responses = Vec::new();
        for client in clients {
            let response = client.await??;
            responses.push(response.log_id);
        }
        let expected = vec![
            log_id(1, 0, 1),
            log_id(1, 0, 2),
            log_id(1, 0, 3),
            log_id(1, 0, 4),
            log_id(1, 0, 5),
        ];
        assert_eq!(expected, responses);
    }
    Ok(())
}

#[test]
fn snapshot_command_stops_late_prefetch() -> anyhow::Result<()> {
    UTConfig::<()>::run(snapshot_command_stops_late_prefetch_async())
}

async fn snapshot_command_stops_late_prefetch_async() -> anyhow::Result<()> {
    let sm = RecordingStateMachine::default();
    let events = sm.events.clone();
    let gates = sm.gates.clone();
    let (cmd_tx, cmd_rx) = UTConfig::<()>::mpsc(16);
    let (resp_tx, mut resp_rx) = UTConfig::<()>::mpsc(16);
    let apply_1 = gates.gate("apply", 1);
    let _handle = spawn_worker(sm, cmd_tx.clone(), cmd_rx, resp_tx);

    tracing::info!("--- queue a snapshot between late apply commands while the first apply remains held");
    let (snapshot_tx, snapshot_rx) = UTConfig::<()>::oneshot();
    {
        let (cmd, _client) = apply_cmd(1, 1);
        let sent = cmd_tx.send(cmd).await;
        let accepted = sent.is_ok();
        assert!(accepted, "the worker is running");
        wait_event(&events, "apply [1,1]").await;
        let (next, _client) = apply_cmd(2, 2);
        let (last, _client) = apply_cmd(3, 3);
        for cmd in [next, Command::get_snapshot(snapshot_tx), last] {
            let sent = cmd_tx.send(cmd).await;
            let accepted = sent.is_ok();
            assert!(accepted, "the worker is running");
        }
        wait_event(&events, "read [2,2]").await;
        drop(apply_1);
    }

    tracing::info!("--- finish the prefetched prefix, execute the snapshot, and only then read its successor");
    {
        let mut applied = Vec::new();
        for _ in 0..3 {
            let result = recv_applied(&mut resp_rx).await?;
            applied.push(result);
        }
        let expected = vec![
            (1, 2, log_id(1, 0, 1)),
            (2, 3, log_id(1, 0, 2)),
            (3, 4, log_id(1, 0, 3)),
        ];
        assert_eq!(expected, applied);
        let snapshot = snapshot_rx.await?;
        let absent = snapshot.is_none();
        assert!(absent);
        let actual = event_snapshot(&events);
        let expected = vec![
            "read [1,1]",
            "apply [1,1]",
            "read [2,2]",
            "done [1,1]",
            "apply [2,2]",
            "done [2,2]",
            "snapshot",
            "read [3,3]",
            "apply [3,3]",
            "done [3,3]",
        ];
        assert_eq!(expected, actual);
    }
    Ok(())
}

#[test]
fn closed_command_channel_finishes_the_current_apply() -> anyhow::Result<()> {
    UTConfig::<()>::run(closed_command_channel_finishes_the_current_apply_async())
}

async fn closed_command_channel_finishes_the_current_apply_async() -> anyhow::Result<()> {
    let sm = RecordingStateMachine::default();
    let events = sm.events.clone();
    let gates = sm.gates.clone();
    let (cmd_tx, cmd_rx) = UTConfig::<()>::mpsc(1);
    let (resp_tx, mut resp_rx) = UTConfig::<()>::mpsc(1);
    let apply_1 = gates.gate("apply", 1);
    let (handle, _io) = spawn_worker(sm, cmd_tx.clone(), cmd_rx, resp_tx);
    let Handle {
        cmd_tx: handle_tx,
        join_handle,
    } = handle;

    tracing::info!("--- close the command channel while the current apply remains held and no prefetch is available");
    {
        let (cmd, _client) = apply_cmd(1, 1);
        let sent = cmd_tx.send(cmd).await;
        let accepted = sent.is_ok();
        assert!(accepted, "the worker is running");
        wait_event(&events, "apply [1,1]").await;
        drop(cmd_tx);
        drop(handle_tx);
        drop(apply_1);
    }

    tracing::info!("--- publish the final apply before the worker closes its notification channel");
    {
        let receiving = recv_applied(&mut resp_rx);
        let applied = UTConfig::<()>::timeout(WAIT_TIMEOUT, receiving).await??;
        let expected = (1, 2, log_id(1, 0, 1));
        assert_eq!(expected, applied);
        let receiving = resp_rx.recv();
        let next = UTConfig::<()>::timeout(WAIT_TIMEOUT, receiving).await?;
        let closed = next.is_none();
        assert!(closed);
        let actual = event_snapshot(&events);
        let expected = vec!["read [1,1]", "apply [1,1]", "done [1,1]"];
        assert_eq!(expected, actual);
    }

    tracing::info!("--- join the worker: a panic would also close the notification channel");
    {
        let joining = UTConfig::<()>::timeout(WAIT_TIMEOUT, join_handle);
        let joined = joining.await?;
        let returned = joined.is_ok();
        assert!(returned, "the worker task returns without panicking: {joined:?}");
    }
    Ok(())
}

#[test]
fn ready_prefix_applies_while_next_read_is_pending() -> anyhow::Result<()> {
    let test = ready_prefix_applies_while_next_read_is_pending_async();
    UTConfig::<()>::run(test)
}

async fn ready_prefix_applies_while_next_read_is_pending_async() -> anyhow::Result<()> {
    let sm = RecordingStateMachine::default();
    let events = sm.events.clone();
    let gates = sm.gates.clone();
    let (cmd_tx, cmd_rx) = UTConfig::<()>::mpsc(16);
    let (resp_tx, mut resp_rx) = UTConfig::<()>::mpsc(1);
    let apply_1 = gates.gate("apply", 1);
    let apply_2 = gates.gate("apply", 2);
    let read_3 = gates.gate("read", 3);

    tracing::info!("--- fill notification capacity, then hold A applying with B loaded and C reading");
    {
        let last_applied = log_id(1, 0, 0);
        let applied = ApplyResult {
            since: 0,
            end: 1,
            last_applied,
        };
        let response = Response::Apply(applied);
        let notification = Notification::sm(response);
        let sent = resp_tx.send(notification).await;
        let accepted = sent.is_ok();
        assert!(accepted, "notification capacity is available");
    }
    let _handle = spawn_worker(sm, cmd_tx.clone(), cmd_rx, resp_tx);
    let clients = {
        let mut clients = Vec::new();
        let (command, client) = apply_cmd(1, 1);
        clients.push(client);
        let sent = cmd_tx.send(command).await;
        let accepted = sent.is_ok();
        assert!(accepted, "the worker is running");
        wait_event(&events, "apply [1,1]").await;
        let (command, client) = apply_cmd(2, 2);
        clients.push(client);
        let sent = cmd_tx.send(command).await;
        let accepted = sent.is_ok();
        assert!(accepted, "the worker is running");
        wait_event(&events, "read [2,2]").await;
        let (command, client) = apply_cmd(3, 3);
        clients.push(client);
        let sent = cmd_tx.send(command).await;
        let accepted = sent.is_ok();
        assert!(accepted, "the worker is running");
        wait_event(&events, "read [3,3]").await;
        let command = record_func("func");
        let sent = cmd_tx.send(command).await;
        let accepted = sent.is_ok();
        assert!(accepted, "the worker is running");
        let (command, client) = apply_cmd(4, 4);
        clients.push(client);
        let sent = cmd_tx.send(command).await;
        let accepted = sent.is_ok();
        assert!(accepted, "the worker is running");
        clients
    };

    tracing::info!("--- publishing A releases the SM for B while the generic read of C stays held");
    {
        drop(apply_1);
        wait_event(&events, "done [1,1]").await;
        let actual = event_snapshot(&events);
        let expected = vec!["read [1,1]", "apply [1,1]", "read [2,2]", "read [3,3]", "done [1,1]"];
        assert_eq!(expected, actual);
        let dummy = recv_applied(&mut resp_rx).await?;
        let expected_last = log_id(1, 0, 0);
        let expected = (0, 1, expected_last);
        assert_eq!(expected, dummy);
        let first = recv_applied(&mut resp_rx).await?;
        let expected_last = log_id(1, 0, 1);
        let expected = (1, 2, expected_last);
        assert_eq!(expected, first);
        wait_event(&events, "apply [2,2]").await;
        drop(apply_2);
        let second = recv_applied(&mut resp_rx).await?;
        let expected_last = log_id(1, 0, 2);
        let expected = (2, 3, expected_last);
        assert_eq!(expected, second);
        let actual = event_snapshot(&events);
        let expected = vec![
            "read [1,1]",
            "apply [1,1]",
            "read [2,2]",
            "read [3,3]",
            "done [1,1]",
            "apply [2,2]",
            "done [2,2]",
        ];
        assert_eq!(expected, actual);
    }

    tracing::info!("--- C completes before the FIFO function barrier permits the final read");
    {
        drop(read_3);
        let third = recv_applied(&mut resp_rx).await?;
        let expected_last = log_id(1, 0, 3);
        let expected = (3, 4, expected_last);
        assert_eq!(expected, third);
        let last = recv_applied(&mut resp_rx).await?;
        let expected_last = log_id(1, 0, 4);
        let expected = (4, 5, expected_last);
        assert_eq!(expected, last);
        let actual = event_snapshot(&events);
        let expected = vec![
            "read [1,1]",
            "apply [1,1]",
            "read [2,2]",
            "read [3,3]",
            "done [1,1]",
            "apply [2,2]",
            "done [2,2]",
            "apply [3,3]",
            "done [3,3]",
            "func",
            "read [4,4]",
            "apply [4,4]",
            "done [4,4]",
        ];
        assert_eq!(expected, actual);
        let mut responses = Vec::new();
        for client in clients {
            let response = client.await??;
            responses.push(response.log_id);
        }
        let expected = vec![log_id(1, 0, 1), log_id(1, 0, 2), log_id(1, 0, 3), log_id(1, 0, 4)];
        assert_eq!(expected, responses);
    }
    Ok(())
}

#[test]
fn queued_loaded_prefix_coalesces_before_barrier() -> anyhow::Result<()> {
    let test = queued_loaded_prefix_coalesces_before_barrier_async();
    UTConfig::<()>::run(test)
}

async fn queued_loaded_prefix_coalesces_before_barrier_async() -> anyhow::Result<()> {
    let sm = RecordingStateMachine::default();
    let events = sm.events.clone();
    let applied = sm.applied.clone();
    let (work_tx, work_rx) = UTConfig::<()>::mpsc(4);
    let (chunk_tx, chunk_rx) = UTConfig::<()>::mpsc(4);
    let (resp_tx, mut resp_rx) = UTConfig::<()>::mpsc(16);

    tracing::info!(
        "--- queue two read batches, a function barrier, and a separate read tail before starting the applier"
    );
    {
        for index in [2, 3, 4] {
            let entry = EntryOf::<UTConfig>::new_blank(log_id(1, 0, index));
            let sent = chunk_tx.send(Ok(vec![entry])).await;
            assert!(sent.is_ok());
        }
        for index in [2, 3] {
            let first = log_id(1, 0, index);
            let batch = ApplyBatch::new(first, first, Vec::new());
            let sent = work_tx.send(Work::Apply(batch)).await;
            assert!(sent.is_ok());
        }
        let (finished, acknowledged) = UTConfig::<()>::oneshot();
        let command = record_func("func");
        let barrier = Work::Barrier { command, finished };
        let sent = work_tx.send(barrier).await;
        assert!(sent.is_ok());
        let first = log_id(1, 0, 4);
        let batch = ApplyBatch::new(first, first, Vec::new());
        let sent = work_tx.send(Work::Apply(batch)).await;
        assert!(sent.is_ok());
        drop(work_tx);

        let (local_io_completion_tx, _) = IOCompletionSender::channel();
        let worker = Worker {
            local_io_completion_tx,
            id: 0,
            state_machine: sm,
            resp_tx,
        };
        let applying = worker.apply_loop(work_rx, chunk_rx);
        let handle = UTConfig::<()>::spawn(applying);
        let merged = recv_applied(&mut resp_rx).await?;
        let expected_last = log_id(1, 0, 3);
        let expected = (2, 4, expected_last);
        assert_eq!(expected, merged);
        let tail = recv_applied(&mut resp_rx).await?;
        let expected_last = log_id(1, 0, 4);
        let expected = (4, 5, expected_last);
        assert_eq!(expected, tail);
        let acknowledged = acknowledged.await;
        assert_eq!(Ok(()), acknowledged);
        let joined = handle.await?;
        assert_eq!(Ok(()), joined);
        let actual = event_snapshot(&events);
        let expected = vec!["apply [2,3]", "done [2,3]", "func", "apply [4,4]", "done [4,4]"];
        assert_eq!(expected, actual);
        let actual = applied_snapshot(&applied);
        let expected = vec![[log_ids(2, 2), log_ids(3, 3)].concat(), log_ids(4, 4)];
        assert_eq!(expected, actual);
    }
    Ok(())
}

fn event_snapshot(events: &Events) -> Vec<String> {
    let events = events.lock().unwrap();
    events.clone()
}

fn applied_snapshot(applied: &Applied) -> Vec<Vec<LogIdOf<UTConfig>>> {
    let applied = applied.lock().unwrap();
    applied.clone()
}

/// Wait until `apply()` has taken the entry at `index`.
async fn wait_taken(taken: &AtomicU64, index: u64) {
    for _ in 0..5_000 {
        if taken.load(Ordering::Relaxed) == index {
            return;
        }
        UTConfig::<()>::sleep(Duration::from_millis(1)).await;
    }
    panic!(
        "timed out waiting for apply() to take entry {index}, got: {}",
        taken.load(Ordering::Relaxed)
    );
}

/// A batch is read in chunks of up to 1,024 entries, and a batch of fewer entries takes one read.
#[test]
fn batch_reads_take_up_to_1024_entries() -> anyhow::Result<()> {
    UTConfig::<()>::run(batch_reads_take_up_to_1024_entries_async())
}

async fn batch_reads_take_up_to_1024_entries_async() -> anyhow::Result<()> {
    let sm = RecordingStateMachine::default();
    let events = sm.events.clone();
    let applied = sm.applied.clone();
    let (cmd_tx, cmd_rx) = UTConfig::<()>::mpsc(16);
    let (resp_tx, mut resp_rx) = UTConfig::<()>::mpsc(16);
    let _handle = spawn_worker(sm, cmd_tx.clone(), cmd_rx, resp_tx);

    tracing::info!("--- apply entries 1 to 3000 in one batch");
    {
        let (cmd, _client) = apply_cmd(1, 3000);
        let sent = cmd_tx.send(cmd).await;
        assert!(sent.is_ok(), "the worker is running");
        let applied = UTConfig::<()>::timeout(WAIT_TIMEOUT, recv_applied(&mut resp_rx)).await??;
        assert_eq!((1, 3001, log_id(1, 0, 3000)), applied);
    }

    tracing::info!("--- apply entries 3001 to 3100, which take one read");
    {
        let (cmd, _client) = apply_cmd(3001, 3100);
        let sent = cmd_tx.send(cmd).await;
        assert!(sent.is_ok(), "the worker is running");
        let applied = UTConfig::<()>::timeout(WAIT_TIMEOUT, recv_applied(&mut resp_rx)).await??;
        assert_eq!((3001, 3101, log_id(1, 0, 3100)), applied);
    }

    let want = vec![
        "read [1,1024]",
        "read [1025,2048]",
        "read [2049,3000]",
        "apply [1,3000]",
        "done [1,3000]",
        "read [3001,3100]",
        "apply [3001,3100]",
        "done [3001,3100]",
    ];
    assert_eq!(want, event_snapshot(&events));
    assert_eq!(vec![log_ids(1, 3000), log_ids(3001, 3100)], applied_snapshot(&applied));
    Ok(())
}

/// `apply()` takes the entries of the first chunk while the second chunk of its batch is still
/// being read.
#[test]
fn apply_takes_entries_before_its_batch_is_read() -> anyhow::Result<()> {
    UTConfig::<()>::run(apply_takes_entries_before_its_batch_is_read_async())
}

async fn apply_takes_entries_before_its_batch_is_read_async() -> anyhow::Result<()> {
    let sm = RecordingStateMachine::default();
    let events = sm.events.clone();
    let taken = sm.taken.clone();
    let read_1025 = sm.gates.gate("read", 1025);
    let (cmd_tx, cmd_rx) = UTConfig::<()>::mpsc(16);
    let (resp_tx, mut resp_rx) = UTConfig::<()>::mpsc(16);
    let _handle = spawn_worker(sm, cmd_tx.clone(), cmd_rx, resp_tx);

    tracing::info!("--- hold the second read of entries 1 to 2000; apply() takes the first 1,024 entries");
    {
        let (cmd, _client) = apply_cmd(1, 2000);
        let sent = cmd_tx.send(cmd).await;
        assert!(sent.is_ok(), "the worker is running");
        wait_taken(&taken, 1024).await;
        assert_eq!(vec!["read [1,1024]", "read [1025,2000]"], event_snapshot(&events));
    }

    tracing::info!("--- release the second read; apply() takes the rest of the batch");
    {
        drop(read_1025);
        let applied = UTConfig::<()>::timeout(WAIT_TIMEOUT, recv_applied(&mut resp_rx)).await??;
        assert_eq!((1, 2001, log_id(1, 0, 2000)), applied);
        let want = vec!["read [1,1024]", "read [1025,2000]", "apply [1,2000]", "done [1,2000]"];
        assert_eq!(want, event_snapshot(&events));
    }
    Ok(())
}

/// While `apply()` takes no entry, the feeder stops reading once the chunk channel is full: the
/// worker holds a bounded number of chunks, however long the batch is.
#[test]
fn reads_stop_while_apply_takes_no_entry() -> anyhow::Result<()> {
    UTConfig::<()>::run(reads_stop_while_apply_takes_no_entry_async())
}

async fn reads_stop_while_apply_takes_no_entry_async() -> anyhow::Result<()> {
    let sm = RecordingStateMachine::default();
    let events = sm.events.clone();
    let take_1 = sm.gates.gate("take", 1);
    let (cmd_tx, cmd_rx) = UTConfig::<()>::mpsc(16);
    let (resp_tx, mut resp_rx) = UTConfig::<()>::mpsc(16);
    let mut worker = {
        let log_reader = BlankLogReader {
            events: events.clone(),
            gates: sm.gates.clone(),
        };
        let cmd_rx = CommandReceiver::new(cmd_rx, false);
        let (local_io_completion_tx, _) = IOCompletionSender::channel();
        let worker = Worker {
            local_io_completion_tx,
            id: 0,
            state_machine: sm,
            resp_tx,
        };
        Box::pin(worker.worker_loop(log_reader, cmd_rx))
    };
    let first_reads = vec![
        "read [1,1024]",
        "read [1025,2048]",
        "read [2049,3072]",
        "read [3073,4096]",
        "read [4097,5120]",
        "read [5121,6144]",
    ];

    tracing::info!("--- apply() holds entry 1 of 10,000: one chunk taken, four queued, one waiting to be sent");
    {
        let (cmd, _client) = apply_cmd(1, 10_000);
        let sent = cmd_tx.send(cmd).await;
        assert!(sent.is_ok(), "the worker is running");
        drive_until(&mut worker, &events, "read [5121,6144]").await;
        let polled = futures_util::poll!(worker.as_mut());
        assert!(polled.is_pending());
        assert_eq!(
            first_reads,
            event_snapshot(&events),
            "no read starts while the chunks wait"
        );
    }

    tracing::info!("--- release entry 1; the feeder reads the rest of the batch");
    {
        drop(take_1);
        let _running = UTConfig::<()>::spawn(worker);
        let applied = UTConfig::<()>::timeout(WAIT_TIMEOUT, recv_applied(&mut resp_rx)).await??;
        assert_eq!((1, 10_001, log_id(1, 0, 10_000)), applied);
        let events = event_snapshot(&events);
        let reads = events.iter().filter(|event| event.starts_with("read ")).count();
        assert_eq!(10, reads, "10 reads of up to 1,024 entries: {events:?}");
        assert_eq!(&first_reads[..], &events[..6]);
        assert_eq!(&["apply [1,10000]", "done [1,10000]"][..], &events[10..]);
    }
    Ok(())
}

/// With debug assertions, a read that leaves out a committed entry fails the worker with a read
/// error at that index, after `apply()` took the entries before it.
#[test]
#[cfg_attr(not(debug_assertions), ignore = "only builds with debug assertions check a read")]
fn missing_entry_fails_with_a_read_error_at_its_index() -> anyhow::Result<()> {
    UTConfig::<()>::run(missing_entry_fails_with_a_read_error_at_its_index_async())
}

async fn missing_entry_fails_with_a_read_error_at_its_index_async() -> anyhow::Result<()> {
    let sm = RecordingStateMachine::default();
    let events = sm.events.clone();
    let taken = sm.taken.clone();
    sm.gates.omit(1100);
    let (cmd_tx, cmd_rx) = UTConfig::<()>::mpsc(16);
    let (resp_tx, _resp_rx) = UTConfig::<()>::mpsc(16);
    let (_handle, mut io) = spawn_worker(sm, cmd_tx.clone(), cmd_rx, resp_tx);

    tracing::info!("--- apply entries 1 to 2000, whose second read leaves out entry 1100");
    {
        let (cmd, _client) = apply_cmd(1, 2000);
        let sent = cmd_tx.send(cmd).await;
        assert!(sent.is_ok(), "the worker is running");
        let error = recv_storage_error(&mut io).await?;
        let source = UTConfig::<()>::err_from_string(
            "reading the committed log entries 1025..2001 returned 975 entries, without the entry at index 1100",
        );
        assert_eq!(StorageError::read_log_at_index(1100, source), error);
        assert_eq!(1024, taken.load(Ordering::Relaxed), "apply() took the first chunk");
        assert_eq!(vec!["read [1,1024]", "read [1025,2000]"], event_snapshot(&events));
    }
    Ok(())
}

/// An I/O error from a later chunk of a batch reaches `apply()` after the entries of the earlier
/// chunks, and the worker reports it as a read error at the chunk's first index.
#[test]
fn later_chunk_read_error_fails_with_a_read_error() -> anyhow::Result<()> {
    UTConfig::<()>::run(later_chunk_read_error_fails_with_a_read_error_async())
}

async fn later_chunk_read_error_fails_with_a_read_error_async() -> anyhow::Result<()> {
    let sm = RecordingStateMachine::default();
    let events = sm.events.clone();
    let taken = sm.taken.clone();
    sm.gates.fail("read", 1025);
    let (cmd_tx, cmd_rx) = UTConfig::<()>::mpsc(16);
    let (resp_tx, _resp_rx) = UTConfig::<()>::mpsc(16);
    let (_handle, mut io) = spawn_worker(sm, cmd_tx.clone(), cmd_rx, resp_tx);

    tracing::info!("--- apply entries 1 to 2000, whose second read, of 1025 to 2000, fails");
    {
        let (cmd, _client) = apply_cmd(1, 2000);
        let sent = cmd_tx.send(cmd).await;
        assert!(sent.is_ok(), "the worker is running");
        let error = recv_storage_error(&mut io).await?;
        let source = io::Error::other("injected read 1025 failure");
        let source = UTConfig::<()>::err_from_error(&source);
        let expected = StorageError::read_log_at_index(1025, source);
        assert_eq!(expected, error, "the worker reports the read error, not an apply error");
        assert_eq!(1024, taken.load(Ordering::Relaxed), "apply() took the first chunk");
        assert_eq!(vec!["read [1,1024]", "read [1025,2000]"], event_snapshot(&events));
    }
    Ok(())
}

/// Takes only the first `take` entries of each `apply()` stream, then returns `Ok`.
struct EarlyReturnStateMachine {
    take: usize,
}

impl RaftStateMachine<UTConfig> for EarlyReturnStateMachine {
    type SnapshotData = ();
    type SnapshotBuilder = ();

    async fn applied_state(&mut self) -> Result<(Option<LogIdOf<UTConfig>>, StoredMembershipOf<UTConfig>), io::Error> {
        Ok((None, StoredMembershipOf::<UTConfig>::default()))
    }

    async fn apply<Strm>(&mut self, mut entries: Strm) -> Result<(), io::Error>
    where Strm: Stream<Item = Result<EntryResponder<UTConfig>, io::Error>> + Unpin + OptionalSend {
        for _ in 0..self.take {
            entries.try_next().await?;
        }
        Ok(())
    }

    async fn get_snapshot_builder(&mut self) -> Self::SnapshotBuilder {}

    async fn install_snapshot(&mut self, _meta: &SnapshotMetaOf<UTConfig>, _snapshot: ()) -> Result<(), io::Error> {
        Err(io::Error::from(io::ErrorKind::Unsupported))
    }

    async fn get_current_snapshot(&mut self) -> Result<Option<SnapshotOf<UTConfig, ()>>, io::Error> {
        Ok(None)
    }
}

/// An `apply()` that returns `Ok` before it took every entry of its batch fails the worker, which
/// does not report the entries it did not take as applied.
#[test]
fn apply_returning_ok_early_fails_the_worker() -> anyhow::Result<()> {
    UTConfig::<()>::run(apply_returning_ok_early_fails_the_worker_async())
}

async fn apply_returning_ok_early_fails_the_worker_async() -> anyhow::Result<()> {
    let (cmd_tx, cmd_rx) = UTConfig::<()>::mpsc(16);
    let (resp_tx, _resp_rx) = UTConfig::<()>::mpsc(16);
    let log_reader = BlankLogReader {
        events: Events::default(),
        gates: Gates::default(),
    };
    let cmd_rx = CommandReceiver::new(cmd_rx, false);
    let sm = EarlyReturnStateMachine { take: 5 };
    let (local_io_completion_tx, mut io) = IOCompletionSender::channel();
    let _handle = Worker::spawn(
        0,
        sm,
        log_reader,
        resp_tx,
        local_io_completion_tx,
        (cmd_tx.clone(), cmd_rx),
        tracing::Span::none(),
    );

    tracing::info!("--- apply entries 1 to 10 with an apply() that takes only 5");
    {
        let (responder, _client) = OneshotResponder::new_pair();
        let responders = vec![(10, CoreResponder::UserDefined(responder))];
        let sent = cmd_tx.send(Command::apply(log_id(1, 0, 1), log_id(1, 0, 10), responders)).await;
        assert!(sent.is_ok(), "the worker is running");
        let error = recv_storage_error(&mut io).await?;
        let source =
            UTConfig::<()>::err_from_string("apply() returned Ok before it took the entries from index 6 to 10");
        assert_eq!(StorageError::apply(log_id(1, 0, 10), source), error);
    }
    Ok(())
}

#[test]
fn snapshot_build_error_reaches_the_completion_watch() {
    UTConfig::<()>::run(async {
        let (cmd_tx, cmd_rx) = UTConfig::<()>::mpsc(1);
        let (resp_tx, _resp_rx) = UTConfig::<()>::mpsc(1);
        let tick = Notification::Tick { i: 1 };
        resp_tx.send(tick).await.unwrap();
        let sm = RecordingStateMachine::default();
        let (_handle, mut io) = spawn_worker(sm, cmd_tx.clone(), cmd_rx, resp_tx);

        tracing::info!("--- build a snapshot with the unsupported unit builder while the notification queue is full");
        let sent = cmd_tx.send(Command::BuildSnapshot).await;
        assert!(sent.is_ok(), "the worker accepts the snapshot command");
        let error = recv_storage_error(&mut io).await.unwrap();
        let cause = io::Error::new(
            io::ErrorKind::Unsupported,
            "unit type does not implement a usable state machine",
        );
        let source = UTConfig::<()>::err_from_error(&cause);
        let expected = StorageError::write_snapshot(None, source);
        assert_eq!(expected, error);
    });
}
