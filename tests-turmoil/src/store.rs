//! In-memory storage for turmoil tests, with the faults of a real disk.
//!
//! The log store keeps two copies of everything it holds: `live`, what a
//! reader sees, and `durable`, what survives a power loss. Under
//! [`StorageModel::baseline`] both move together, as in the harness before
//! these faults existed. With `async_flush`, each write lands in `live` at
//! once and joins a queue; a flush task moves the queue to `durable` in
//! submission order and only then reports the appends flushed. See
//! [`StorageModel`] for what the openraft storage contract allows.

use std::collections::BTreeMap;
use std::collections::VecDeque;
use std::fmt::Debug;
use std::io;
use std::io::Cursor;
use std::ops::RangeBounds;
use std::sync::Arc;
use std::sync::Mutex;
#[cfg(test)]
use std::sync::atomic::AtomicBool;
#[cfg(test)]
use std::sync::atomic::Ordering;
use std::time::Duration;

use futures::Stream;
use openraft::EntryPayload;
use openraft::OptionalSend;
use openraft::alias::AtLogPositionOf;
use openraft::alias::LogIdListOf;
use openraft::storage::AppliedState;
use openraft::storage::EntryResponder;
use openraft::storage::IOFlushed;
use openraft::storage::LogState;
use openraft::storage::RaftLogReader;
use openraft::storage::RaftLogStorage;
use openraft::storage::RaftSnapshotBuilder;
use openraft::storage::RaftStateMachine;
use openraft::testing::unstamped_snapshot_fields;
use rand::RngExt;
use rand::SeedableRng;
use rand::rngs::StdRng;
use serde::Deserialize;
use serde::Serialize;

use crate::entry_history::EntryHistory;
use crate::storage_model::StorageModel;
use crate::typ::*;

/// A versioned value in the KV store.
///
/// `log_id` is the id of the log entry that last wrote the key. It exposes the
/// key's position in the total log order, which is what the client oracle
/// compares to detect stale or non-monotonic reads.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct ValueMeta {
    pub value: String,
    /// Serial of the client write that produced this value.
    pub serial: u64,
    /// Log id of the entry that last wrote this key.
    pub log_id: LogId,
}

/// State machine data.
///
/// `data` is a `BTreeMap` (not `HashMap`) so snapshot bytes serialize in a
/// deterministic order.
#[openraft::macros::since(
    version = "0.10.3",
    change = "stores the applied log and membership as `AtLogPosition` values"
)]
#[derive(Debug, Default, Clone, Serialize, Deserialize, PartialEq)]
pub struct StateMachineData {
    #[serde(default, with = "unstamped_snapshot_fields::log_id")]
    pub last_applied: Option<AtLogPositionOf<TypeConfig, ()>>,
    #[serde(with = "unstamped_snapshot_fields::membership")]
    pub last_membership: Option<AtLogPositionOf<TypeConfig, Membership>>,
    /// Key-value store.
    pub data: BTreeMap<String, ValueMeta>,
}

impl StateMachineData {
    pub(crate) fn last_applied_log_id(&self) -> Option<LogId> {
        self.last_applied.as_ref().map(|position| position.log_id)
    }
}

/// Everything a log store holds, as one copy: what a reader sees, or what is
/// on disk.
#[derive(Debug, Clone, Default)]
struct LogDisk {
    vote: Option<Vote>,
    committed: Option<LogId>,
    last_purged: Option<LogId>,
    log: BTreeMap<u64, Entry>,
}

/// One write to a log store, kept until it is flushed.
enum LogWrite {
    Append(Vec<Entry>),
    /// Keep entries up to and including this log id.
    Truncate(Option<LogId>),
    Purge(LogId),
    Vote(Vote),
    Committed(Option<LogId>),
}

/// Who waits for a write to be flushed.
enum FlushWaiter {
    None,
    Append(IOFlushed<TypeConfig>),
    Vote(tokio::sync::oneshot::Sender<()>),
}

impl LogDisk {
    fn apply(&mut self, write: &LogWrite) {
        match write {
            LogWrite::Append(entries) => {
                for entry in entries {
                    self.log.insert(entry.log_id.index, entry.clone());
                }
            }
            LogWrite::Truncate(last_log_id) => match last_log_id {
                Some(log_id) => {
                    if let Some(start_index) = log_id.index.checked_add(1) {
                        self.log.split_off(&start_index);
                    }
                }
                None => self.log.clear(),
            },
            LogWrite::Purge(log_id) => {
                self.last_purged = Some(*log_id);
                if let Some(start_index) = log_id.index.checked_add(1) {
                    self.log = self.log.split_off(&start_index);
                } else {
                    self.log.clear();
                }
            }
            LogWrite::Vote(vote) => self.vote = Some(*vote),
            LogWrite::Committed(committed) => self.committed = *committed,
        }
    }

    fn log_id_list(&self) -> LogIdListOf<TypeConfig> {
        LogIdListOf::<TypeConfig>::new(self.last_purged, self.log.values().map(|entry| entry.log_id))
    }
}

impl FlushWaiter {
    /// Tell the waiter its write is durable. An append's callback comes
    /// `callback_delay_ms` later: only the report is late, and it may
    /// overtake the report of a later append.
    fn notify(self, callback_delay_ms: u64) {
        let callback = match self {
            FlushWaiter::None => return,
            FlushWaiter::Vote(tx) => {
                let _ = tx.send(());
                return;
            }
            FlushWaiter::Append(callback) => callback,
        };
        if callback_delay_ms == 0 {
            callback.io_completed(Ok(()));
        } else {
            tokio::spawn(async move {
                tokio::time::sleep(Duration::from_millis(callback_delay_ms)).await;
                callback.io_completed(Ok(()));
            });
        }
    }
}

struct LogStoreInner {
    /// What a reader sees: every write submitted so far.
    live: LogDisk,
    /// What survives a power loss: every write flushed so far.
    durable: LogDisk,
    /// Writes submitted but not flushed, oldest first.
    unflushed: VecDeque<(LogWrite, FlushWaiter)>,
    /// Bumped by every crash, so a flush task left from before it stops.
    epoch: u64,
    /// Whether a flush task is running for the current epoch.
    flushing: bool,
    #[cfg(test)]
    flush_paused: bool,
    rng: StdRng,
}

/// In-memory log store.
pub struct LogStore {
    model: StorageModel,
    inner: Mutex<LogStoreInner>,
    node_id: NodeId,
    entry_history: Arc<Mutex<EntryHistory>>,
    #[cfg(test)]
    stop: StopHook,
}

impl LogStore {
    pub fn new(model: StorageModel, seed: u64) -> Self {
        model.validate();
        Self {
            model,
            inner: Mutex::new(LogStoreInner {
                live: LogDisk::default(),
                durable: LogDisk::default(),
                unflushed: VecDeque::new(),
                epoch: 0,
                flushing: false,
                #[cfg(test)]
                flush_paused: false,
                rng: StdRng::seed_from_u64(seed),
            }),
            node_id: 0,
            entry_history: Arc::new(Mutex::new(EntryHistory::default())),
            #[cfg(test)]
            stop: StopHook::default(),
        }
    }

    /// Stop the next call at `point`, which is a point in `save_vote` or `truncate_after`; see
    /// [`StateMachine::stop_at`].
    #[cfg(test)]
    pub(crate) fn stop_at(&self, point: StopPoint) -> Arc<AtomicBool> {
        self.stop.arm(point)
    }

    /// Record every entry appended to this store in `history`, as appended by `node_id`.
    pub(crate) fn with_history(mut self, node_id: NodeId, history: Arc<Mutex<EntryHistory>>) -> Self {
        self.node_id = node_id;
        self.entry_history = history;
        self
    }

    /// Stop or resume flushing: while paused, writes stay readable but none becomes durable.
    #[cfg(test)]
    pub(crate) fn pause_flush(&self, paused: bool) {
        self.inner.lock().unwrap().flush_paused = paused;
    }

    /// The log ids a reader sees.
    pub fn log_id_list(&self) -> LogIdListOf<TypeConfig> {
        self.inner.lock().unwrap().live.log_id_list()
    }

    /// The log ids that survive a power loss.
    #[openraft::macros::since(version = "0.10.0", change = "Expose durable log IDs")]
    pub fn durable_log_id_list(&self) -> LogIdListOf<TypeConfig> {
        self.inner.lock().unwrap().durable.log_id_list()
    }

    /// The process holding this store crashed. Its flush task is gone and
    /// nobody waits for the unflushed writes any more. A power loss drops
    /// them; otherwise the page cache still reaches the disk. Either way, the
    /// restarted process reads what is on disk.
    pub fn crash(&self, power_loss: bool) {
        let mut inner = self.inner.lock().unwrap();
        inner.epoch += 1;
        inner.flushing = false;
        let unflushed = std::mem::take(&mut inner.unflushed);
        if !power_loss {
            for (write, _) in &unflushed {
                inner.durable.apply(write);
            }
        } else if !unflushed.is_empty() {
            // Only queued appends can disappear here. Ignore entries already
            // removed from the live log, and unflushed copies of durable entries.
            let mut history = self.entry_history.lock().unwrap();
            for (write, _) in &unflushed {
                if let LogWrite::Append(entries) = write {
                    for entry in entries {
                        let index = entry.log_id.index;
                        if inner.live.log.get(&index) == Some(entry) && inner.durable.log.get(&index) != Some(entry) {
                            history.record_loss(self.node_id, entry);
                        }
                    }
                }
            }
        }
        inner.live = inner.durable.clone();
    }

    /// Submit one write: readable at once, durable now or once flushed.
    ///
    /// Without `async_flush` the write is durable before this returns, and
    /// `waiter` is notified after its callback delay.
    fn submit(self: &Arc<Self>, write: LogWrite, waiter: FlushWaiter) {
        let mut inner = self.inner.lock().unwrap();
        if let LogWrite::Append(entries) = &write {
            let mut history = self.entry_history.lock().unwrap();
            for entry in entries {
                history.record(self.node_id, entry);
            }
        }
        inner.live.apply(&write);

        if !self.model.async_flush {
            inner.durable.apply(&write);
            let max = self.model.callback_jitter_ms;
            let delay = if max == 0 { 0 } else { inner.rng.random_range(0..=max) };
            drop(inner);
            waiter.notify(delay);
            return;
        }

        inner.unflushed.push_back((write, waiter));
        if !inner.flushing {
            inner.flushing = true;
            let epoch = inner.epoch;
            tokio::spawn(self.clone().flush_loop(epoch));
        }
    }

    /// Flush in rounds, like `fsync`: a round covers the writes submitted
    /// when it started and completes one flush latency later.
    async fn flush_loop(self: Arc<Self>, epoch: u64) {
        loop {
            let (round, delay) = {
                let mut inner = self.inner.lock().unwrap();
                let (lo, hi) = self.model.flush_delay_ms;
                let stall = self.model.flush_stall_chance;
                let delay = if stall > 0.0 && inner.rng.random_bool(stall) {
                    inner.rng.random_range(hi..=self.model.flush_stall_ms)
                } else {
                    inner.rng.random_range(lo..=hi)
                };
                (inner.unflushed.len(), delay)
            };
            tokio::time::sleep(Duration::from_millis(delay)).await;

            let mut flushed = Vec::with_capacity(round);
            let jitter: Vec<u64>;
            {
                let mut inner = self.inner.lock().unwrap();
                if inner.epoch != epoch {
                    return;
                }
                #[cfg(test)]
                if inner.flush_paused {
                    continue;
                }
                for _ in 0..round {
                    let (write, waiter) = inner.unflushed.pop_front().expect("only a crash shrinks the queue");
                    inner.durable.apply(&write);
                    flushed.push(waiter);
                }
                let max = self.model.callback_jitter_ms;
                jitter = flushed.iter().map(|_| if max == 0 { 0 } else { inner.rng.random_range(0..=max) }).collect();
                if inner.unflushed.is_empty() {
                    inner.flushing = false;
                }
            }

            for (waiter, delay) in flushed.into_iter().zip(jitter) {
                waiter.notify(delay);
            }

            if !self.inner.lock().unwrap().flushing {
                return;
            }
        }
    }
}

impl RaftLogReader<TypeConfig> for Arc<LogStore> {
    async fn try_get_log_entries<RB: RangeBounds<u64> + Clone + Debug + OptionalSend>(
        &mut self,
        range: RB,
    ) -> Result<Vec<Entry>, io::Error> {
        let inner = self.inner.lock().unwrap();
        let entries: Vec<Entry> = inner.live.log.range(range).map(|(_, e)| e.clone()).collect();
        Ok(entries)
    }

    async fn read_vote(&mut self) -> Result<Option<Vote>, io::Error> {
        Ok(self.inner.lock().unwrap().live.vote)
    }

    async fn limited_get_log_entries(&mut self, start: u64, end: u64) -> Result<Vec<Entry>, io::Error> {
        self.try_get_log_entries(start..end).await
    }
}

impl RaftLogStorage<TypeConfig> for Arc<LogStore> {
    type LogReader = Self;

    async fn get_log_state(&mut self) -> Result<LogState<TypeConfig>, io::Error> {
        let inner = self.inner.lock().unwrap();
        let last_purged = inner.live.last_purged;
        let last = inner.live.log.iter().next_back().map(|(_, e)| e.log_id);

        Ok(LogState {
            last_purged_log_id: last_purged,
            last_log_id: last.or(last_purged),
        })
    }

    async fn get_log_reader(&mut self) -> Self::LogReader {
        self.clone()
    }

    /// Durable before it returns, and so is every write before it.
    async fn save_vote(&mut self, vote: &Vote) -> Result<(), io::Error> {
        #[cfg(test)]
        self.stop.reach(StopPoint::BeforeSaveVote).await;

        let (tx, rx) = tokio::sync::oneshot::channel();
        self.submit(LogWrite::Vote(*vote), FlushWaiter::Vote(tx));
        if self.model.async_flush {
            rx.await.map_err(|_| io::Error::other("the log store crashed before flushing the vote"))?;
        }
        Ok(())
    }

    /// Needs no flush, as in the example stores: losing it only re-applies
    /// some entries at startup.
    async fn save_committed(&mut self, committed: Option<LogId>) -> Result<(), io::Error> {
        self.submit(LogWrite::Committed(committed), FlushWaiter::None);
        Ok(())
    }

    async fn read_committed(&mut self) -> Result<Option<LogId>, io::Error> {
        Ok(self.inner.lock().unwrap().live.committed)
    }

    /// Returns once the entries are readable; the callback reports persistence.
    async fn append<I>(&mut self, entries: I, callback: IOFlushed<TypeConfig>) -> Result<(), io::Error>
    where I: IntoIterator<Item = Entry> + OptionalSend {
        let write = LogWrite::Append(entries.into_iter().collect());
        self.submit(write, FlushWaiter::Append(callback));
        Ok(())
    }

    /// Needs no flush: after a crash openraft truncates again.
    async fn truncate_after(&mut self, last_log_id: Option<LogId>) -> Result<(), io::Error> {
        #[cfg(test)]
        self.stop.reach(StopPoint::BeforeTruncate).await;

        self.submit(LogWrite::Truncate(last_log_id), FlushWaiter::None);

        #[cfg(test)]
        self.stop.reach(StopPoint::AfterTruncate).await;

        Ok(())
    }

    /// Needs no flush: after a crash openraft purges again.
    async fn purge(&mut self, log_id: LogId) -> Result<(), io::Error> {
        self.submit(LogWrite::Purge(log_id), FlushWaiter::None);
        Ok(())
    }
}

/// A point in a store call where a scenario test stops the node, to crash it there.
#[cfg(test)]
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum StopPoint {
    /// In [`StateMachine::install_snapshot`], after the snapshot is received and checked, before
    /// the state machine takes its data: the new snapshot is not durable.
    BeforeInstall,
    /// In [`StateMachine::install_snapshot`], after the state machine took the snapshot's data,
    /// before it returns: the new snapshot is durable, and openraft has not purged the logs that it
    /// covers.
    AfterInstall,
    /// In `save_vote` of [`LogStore`], before the vote is written.
    BeforeSaveVote,
    /// In `truncate_after` of [`LogStore`], before the truncation is submitted.
    BeforeTruncate,
    /// In `truncate_after` of [`LogStore`], after the truncation is submitted: it is readable, and
    /// durable once flushed.
    AfterTruncate,
}

/// The stop that a scenario test arms in a store: the call that reaches its point sets the flag,
/// and never returns, so that the scenario crashes the node there. It stops only once.
#[cfg(test)]
#[derive(Default)]
struct StopHook(Mutex<Option<(StopPoint, Arc<AtomicBool>)>>);

#[cfg(test)]
impl StopHook {
    fn arm(&self, point: StopPoint) -> Arc<AtomicBool> {
        let reached = Arc::new(AtomicBool::new(false));
        *self.0.lock().unwrap() = Some((point, reached.clone()));
        reached
    }

    /// Stop here if the scenario stops at `point`.
    async fn reach(&self, point: StopPoint) {
        let armed = self.0.lock().unwrap().take_if(|(armed, _)| *armed == point);
        if let Some((_, reached)) = armed {
            tracing::info!(?point, "stop the store call for a crash");
            reached.store(true, Ordering::SeqCst);
            std::future::pending::<()>().await;
        }
    }
}

/// In-memory state machine, durable when `apply` returns.
pub struct StateMachine {
    data: Mutex<StateMachineData>,
    snapshot: Mutex<Option<(SnapshotMeta, Vec<u8>)>>,
    /// Upper bound of the delay before each apply batch, in ms.
    apply_delay_ms: u64,
    rng: Mutex<StdRng>,
    #[cfg(test)]
    stop: StopHook,
}

impl StateMachine {
    pub fn new(model: &StorageModel, seed: u64) -> Self {
        Self {
            data: Mutex::new(StateMachineData::default()),
            snapshot: Mutex::new(None),
            apply_delay_ms: model.apply_delay_ms,
            rng: Mutex::new(StdRng::seed_from_u64(seed)),
            #[cfg(test)]
            stop: StopHook::default(),
        }
    }

    /// Stop the next install at `point`, which is [`StopPoint::BeforeInstall`] or
    /// [`StopPoint::AfterInstall`]: the install sets the returned flag there and never returns,
    /// so that the scenario crashes the node at that point. It stops only once.
    #[cfg(test)]
    pub(crate) fn stop_at(&self, point: StopPoint) -> Arc<AtomicBool> {
        self.stop.arm(point)
    }

    /// Get a clone of the current state machine data.
    pub fn get_data(&self) -> StateMachineData {
        self.data.lock().unwrap().clone()
    }

    /// Read a single key without cloning the whole map.
    pub fn get_key(&self, key: &str) -> Option<ValueMeta> {
        self.data.lock().unwrap().data.get(key).cloned()
    }
}

impl RaftSnapshotBuilder<TypeConfig> for Arc<StateMachine> {
    type SnapshotData = SnapshotData;

    async fn build_snapshot(&mut self) -> Result<Snapshot, io::Error> {
        let data = self.data.lock().unwrap();
        let snapshot_data = serde_json::to_vec(&*data).map_err(|e| io::Error::new(io::ErrorKind::InvalidData, e))?;

        let meta = SnapshotMeta::new(data.last_applied.clone(), data.last_membership.clone());

        *self.snapshot.lock().unwrap() = Some((meta.clone(), snapshot_data.clone()));

        Ok(Snapshot {
            meta,
            snapshot: Cursor::new(snapshot_data),
        })
    }
}

impl RaftStateMachine<TypeConfig> for Arc<StateMachine> {
    type SnapshotData = SnapshotData;

    type SnapshotBuilder = Self;

    async fn applied_state(&mut self) -> Result<AppliedState<TypeConfig>, io::Error> {
        let data = self.data.lock().unwrap();
        Ok(AppliedState {
            last_applied: data.last_applied.clone(),
            last_membership: data.last_membership.clone(),
        })
    }

    async fn apply<Strm>(&mut self, mut entries: Strm) -> Result<(), io::Error>
    where Strm: Stream<Item = Result<EntryResponder<TypeConfig>, io::Error>> + Unpin + OptionalSend {
        use futures::TryStreamExt;

        // Collect all entries first to avoid holding lock across await
        let mut collected = vec![];
        while let Some(entry_responder) = entries.try_next().await? {
            collected.push(entry_responder);
        }

        tracing::info!("Applying {} entries to state machine", collected.len());

        if self.apply_delay_ms > 0 {
            let delay = self.rng.lock().unwrap().random_range(0..=self.apply_delay_ms);
            tokio::time::sleep(Duration::from_millis(delay)).await;
        }

        // Now apply all entries while holding the lock
        let mut data = self.data.lock().unwrap();

        for (entry, responder) in collected {
            data.last_applied = Some(AtLogPositionOf::<TypeConfig, ()>::new(entry.log_id, ()));

            let response = match entry.payload {
                EntryPayload::Blank => Response { prev: None },
                EntryPayload::Normal(ref req) => {
                    let prev = data.data.insert(req.key.clone(), ValueMeta {
                        value: req.value.clone(),
                        serial: req.serial,
                        log_id: entry.log_id,
                    });
                    Response { prev }
                }
                EntryPayload::Membership(mem) => {
                    data.last_membership = Some(AtLogPositionOf::<TypeConfig, _>::new(entry.log_id, mem));
                    Response { prev: None }
                }
            };

            if let Some(responder) = responder {
                responder.send(response);
            }
        }

        Ok(())
    }

    async fn get_snapshot_builder(&mut self) -> Self::SnapshotBuilder {
        self.clone()
    }

    async fn install_snapshot(&mut self, meta: &SnapshotMeta, snapshot: SnapshotData) -> Result<(), io::Error> {
        let new_data: StateMachineData =
            serde_json::from_slice(snapshot.get_ref()).map_err(|e| io::Error::new(io::ErrorKind::InvalidData, e))?;
        if new_data.last_applied.as_ref() != meta.last_log() {
            let message = format!(
                "snapshot data is applied through {:?}, but its metadata states {:?}",
                new_data.last_applied_log_id(),
                meta.last_log_id()
            );
            return Err(io::Error::new(io::ErrorKind::InvalidData, message));
        }
        if new_data.last_membership.as_ref() != meta.last_membership() {
            let message = format!(
                "snapshot data stores membership {:?}, but its metadata states {:?}",
                new_data.last_membership,
                meta.last_membership()
            );
            return Err(io::Error::new(io::ErrorKind::InvalidData, message));
        }

        #[cfg(test)]
        self.stop.reach(StopPoint::BeforeInstall).await;

        {
            // Match build_snapshot's lock order and hold both locks across publication.
            let mut data = self.data.lock().unwrap();
            let mut current_snapshot = self.snapshot.lock().unwrap();
            *data = new_data;
            *current_snapshot = Some((meta.clone(), snapshot.into_inner()));
        }

        #[cfg(test)]
        self.stop.reach(StopPoint::AfterInstall).await;

        Ok(())
    }

    async fn get_current_snapshot(&mut self) -> Result<Option<Snapshot>, io::Error> {
        let snap = self.snapshot.lock().unwrap();
        match &*snap {
            Some((meta, data)) => Ok(Some(Snapshot {
                meta: meta.clone(),
                snapshot: Cursor::new(data.clone()),
            })),
            None => Ok(None),
        }
    }
}

#[cfg(test)]
mod store_test;
