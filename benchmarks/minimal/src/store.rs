//! A minimized store with least cost for benchmarking Openraft.

use std::collections::BTreeMap;
use std::collections::HashMap;
use std::collections::VecDeque;
use std::fmt;
use std::fmt::Debug;
use std::io;
#[cfg(not(feature = "realistic-profiles"))]
use std::io::Cursor;
use std::ops::RangeBounds;
use std::sync::Arc;
use std::sync::OnceLock;
use std::time::Duration;
use std::time::Instant;

use futures::Stream;
use openraft::OptionalSend;
use openraft::RaftTypeConfig;
use openraft::alias::AtLogPositionOf;
use openraft::alias::EntryOf;
use openraft::alias::LogIdOf;
use openraft::alias::MembershipOf;
use openraft::alias::SnapshotMetaOf;
use openraft::alias::SnapshotOf;
use openraft::impls::EntryPayload;
use openraft::impls::Vote;
use openraft::storage::AppliedState;
use openraft::storage::EntryResponder;
use openraft::storage::IOFlushed;
use openraft::storage::LogState;
use openraft::storage::RaftLogReader;
use openraft::storage::RaftLogStorage;
use openraft::storage::RaftSnapshotBuilder;
use openraft::storage::RaftStateMachine;
use openraft::testing::unstamped_snapshot_fields;
use serde::Deserialize;
use serde::Serialize;
use tokio::sync::RwLock;

use crate::delays::DelayKind;
use crate::delays::Delays;
use crate::profile::Profile;
use crate::profile_value::ProfileValue;

#[derive(Serialize, Deserialize, Debug, Default, Clone, PartialEq)]
#[openraft::macros::since(version = "0.10.1", change = "application data behind realistic-profiles")]
pub struct ClientRequest {
    #[cfg(feature = "realistic-profiles")]
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub payload: Option<Arc<crate::profile_request::ProfileRequest>>,
}

impl ClientRequest {
    pub(crate) fn with_payload(_payload: Arc<crate::profile_request::ProfileRequest>) -> anyhow::Result<Self> {
        #[cfg(feature = "realistic-profiles")]
        {
            Ok(Self {
                payload: Some(_payload),
            })
        }
        #[cfg(not(feature = "realistic-profiles"))]
        {
            anyhow::bail!("application payloads require the realistic-profiles Cargo feature")
        }
    }

    pub(crate) fn profile_payload(&self) -> Option<&Arc<crate::profile_request::ProfileRequest>> {
        #[cfg(feature = "realistic-profiles")]
        {
            self.payload.as_ref()
        }
        #[cfg(not(feature = "realistic-profiles"))]
        {
            None
        }
    }

    pub(crate) fn into_profile_payload(self) -> Option<Arc<crate::profile_request::ProfileRequest>> {
        #[cfg(feature = "realistic-profiles")]
        {
            self.payload
        }
        #[cfg(not(feature = "realistic-profiles"))]
        {
            None
        }
    }
}

impl fmt::Display for ClientRequest {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "ClientRequest {{}}")
    }
}

#[derive(Serialize, Deserialize, Debug, Clone)]
pub struct ClientResponse {}

pub type NodeId = u64;
#[cfg(not(feature = "realistic-profiles"))]
pub type SnapshotData = Cursor<Vec<u8>>;
#[cfg(feature = "realistic-profiles")]
#[openraft::macros::since(
    version = "0.10.2",
    change = "share snapshot bytes with independent copy-on-write cursors"
)]
pub type SnapshotData = crate::snapshot_data::SnapshotData;

#[cfg(not(feature = "realistic-profiles"))]
type SnapshotBytes = Vec<u8>;
#[cfg(feature = "realistic-profiles")]
type SnapshotBytes = Arc<Vec<u8>>;

/// Choose a LeaderId implementation by feature flag.
mod leader_id_mode {
    #[cfg(not(feature = "single-term-leader"))]
    pub use openraft::impls::leader_id_adv::LeaderId;
    #[cfg(feature = "single-term-leader")]
    pub use openraft::impls::leader_id_std::LeaderId;
}

type LeaderId = leader_id_mode::LeaderId<u64, u64>;

#[derive(Debug, Clone, Copy, Default, Eq, PartialEq, Ord, PartialOrd)]
pub struct TypeConfig;

impl RaftTypeConfig for TypeConfig {
    type D = ClientRequest;
    type R = ClientResponse;
    type NodeId = u64;
    type Node = ();
    type Term = u64;
    type LeaderId = LeaderId;
    type Vote = Vote<Self::LeaderId>;
    type Membership = openraft::impls::Membership<Self::NodeId, Self::Node>;
    type MembershipEdit = openraft::impls::ChangeMembers<Self::NodeId, Self::Node>;
    type Timestamp = openraft::impls::NoTimestamp;
    type Payload = EntryPayload<Self::D, Self::Membership>;
    type Responder<T>
        = openraft::impls::OneshotResponder<Self, T>
    where T: Send + 'static;
    type Batch<T>
        = openraft::impls::InlineBatch<T>
    where T: Send + 'static;
    type AsyncRuntime = openraft::impls::TokioRuntime;
    type ErrorSource = openraft::AnyError;
}

#[derive(Debug)]
#[openraft::macros::since(version = "0.10.2", change = "share compact encoded data with realistic-profiles")]
pub struct StoredSnapshot {
    pub meta: SnapshotMetaOf<TypeConfig>,
    pub data: SnapshotBytes,
}

#[derive(Serialize, Deserialize, Debug, Default, Clone)]
#[openraft::macros::since(
    version = "0.10.3",
    change = "stores the applied log and membership as `AtLogPosition` values"
)]
#[openraft::macros::since(version = "0.10.1", change = "profile KV state and bounded duplicate observations")]
pub struct StateMachine {
    #[serde(default, with = "unstamped_snapshot_fields::log_id")]
    pub last_applied_log: Option<AtLogPositionOf<TypeConfig, ()>>,
    #[serde(with = "unstamped_snapshot_fields::membership")]
    pub last_membership: Option<AtLogPositionOf<TypeConfig, MembershipOf<TypeConfig>>>,
    #[serde(default)]
    pub applied_writes: u64,
    #[serde(default)]
    pub values: BTreeMap<u64, ProfileValue>,
    #[serde(default)]
    pub seen: HashMap<u64, u64>,
    #[serde(default)]
    pub recent: VecDeque<u64>,
    #[serde(default)]
    pub duplicates: u64,
    #[serde(default)]
    pub evicted_ids: u64,
}

impl StateMachine {
    /// Get the log ID of the applied boundary.
    #[openraft::macros::since(version = "0.10.3")]
    pub fn last_applied_log_id(&self) -> Option<LogIdOf<TypeConfig>> {
        self.last_applied_log.as_ref().map(|position| position.log_id)
    }
}

#[openraft::macros::since(version = "0.10.1", change = "optional cached and byte-costed reads")]
pub struct LogStore {
    vote: RwLock<Option<Vote<LeaderId>>>,
    log: RwLock<BTreeMap<u64, EntryOf<TypeConfig>>>,
    last_purged_log_id: RwLock<Option<LogIdOf<TypeConfig>>>,
    append_delay: Duration,
    flush_delay: Duration,
    /// Delay before each log read issued by the state-machine apply path.
    apply_read_delay: Duration,
    /// Delay before each log read issued by replication.
    replication_read_delay: Duration,
    /// The fixed delay that each `try_get_log_entries()` and `limited_get_log_entries()` call
    /// requested, in call order, so that tests check the delay routing without timing reads.
    #[cfg(test)]
    requested_read_delays: std::sync::Mutex<Vec<Duration>>,
    profile: Option<Arc<Profile>>,
    node: u64,
    reads: std::sync::Mutex<store_profile::ReadStats>,
    read_bandwidth: crate::byte_rate::ByteRate,
    /// Where the append, flush and read delays record the time they took.
    delays: Arc<Delays>,
    #[cfg(feature = "apply-pipeline")]
    pub(crate) pipeline_observer: OnceLock<Arc<crate::apply_pipeline::Observer>>,
}

impl LogStore {
    pub fn new() -> Self {
        let log = RwLock::new(BTreeMap::new());

        Self {
            vote: RwLock::new(None),
            log,
            last_purged_log_id: RwLock::new(None),
            append_delay: Duration::ZERO,
            flush_delay: Duration::ZERO,
            apply_read_delay: Duration::ZERO,
            replication_read_delay: Duration::ZERO,
            #[cfg(test)]
            requested_read_delays: std::sync::Mutex::new(Vec::new()),
            profile: None,
            node: 0,
            reads: std::sync::Mutex::new(store_profile::ReadStats::default()),
            read_bandwidth: crate::byte_rate::ByteRate::default(),
            delays: Arc::default(),
            #[cfg(feature = "apply-pipeline")]
            pipeline_observer: OnceLock::new(),
        }
    }

    /// Record the time of every delay of this store in `delays`.
    pub(crate) fn with_delay_record(mut self, delays: Arc<Delays>) -> Self {
        self.delays = delays;
        self
    }

    /// Create a store that delays append submission and completes flushing asynchronously.
    pub fn with_delays(append_delay: Duration, flush_delay: Duration) -> Self {
        let mut store = Self::new();
        store.append_delay = append_delay;
        store.flush_delay = flush_delay;
        store
    }

    /// Delay every `try_get_log_entries()` call, through which the state-machine worker reads the
    /// entries to apply, one call per chunk of up to 1,024 entries; startup replay pays it too.
    ///
    /// Replication reads go through `limited_get_log_entries()` and are not delayed.
    pub fn with_apply_read_delay(mut self, delay: Duration) -> Self {
        self.apply_read_delay = delay;
        self
    }

    /// Delay every `limited_get_log_entries()` call, which only replication issues.
    ///
    /// The apply path reads through `try_get_log_entries()` and is not delayed.
    pub fn with_replication_read_delay(mut self, delay: Duration) -> Self {
        self.replication_read_delay = delay;
        self
    }

    /// Clone the stored entries of `range`, without any delay.
    async fn read_entries<RB>(&self, range: RB) -> Vec<EntryOf<TypeConfig>>
    where RB: RangeBounds<u64> {
        let log = self.log.read().await;
        log.range(range).map(|(_, entry)| entry.clone()).collect()
    }

    pub async fn new_async() -> Arc<Self> {
        Arc::new(Self::new())
    }
}

impl Default for LogStore {
    fn default() -> Self {
        Self::new()
    }
}

type ApplyObserver = dyn Fn(u64, u64, Instant) + Send + Sync;

#[openraft::macros::since(version = "0.10.2", change = "share compact profile snapshots")]
#[openraft::macros::since(version = "0.10.1", change = "optional transactional KV publication")]
pub struct StateMachineStore {
    sm: RwLock<StateMachine>,
    current_snapshot: RwLock<Option<StoredSnapshot>>,
    /// Simulated I/O time of each `apply()` call; responses are sent after it elapses.
    apply_io_delay: Duration,
    /// Simulated processing time of each applied entry, paid inside `apply()`.
    apply_entry_delay: Duration,
    /// Pay `apply_io_delay` in background tasks instead of inside `apply()`; see
    /// [`Self::with_apply_background_io`].
    background_io: Option<BackgroundIo>,
    apply_observer: OnceLock<Arc<ApplyObserver>>,
    profile: Option<Arc<Profile>>,
    node: u64,
    transactions: std::sync::Mutex<store_profile::DelayStats>,
    /// Where the apply delays record the time they took.
    delays: Arc<Delays>,
    #[cfg(test)]
    publication_gate: std::sync::Mutex<Option<tokio::sync::oneshot::Receiver<()>>>,
    /// Hold a built snapshot before it is published as the current snapshot; the builder holds
    /// no lock while it waits.
    #[cfg(test)]
    snapshot_publication_gate: std::sync::Mutex<Option<tokio::sync::oneshot::Receiver<()>>>,
    #[cfg(feature = "apply-pipeline")]
    pub(crate) pipeline_observer: OnceLock<Arc<crate::apply_pipeline::Observer>>,
    #[cfg(all(test, feature = "apply-pipeline"))]
    apply_started: std::sync::Mutex<Option<tokio::sync::oneshot::Sender<()>>>,
}

impl StateMachineStore {
    pub fn new() -> Self {
        Self {
            sm: RwLock::new(StateMachine::default()),
            current_snapshot: RwLock::new(None),
            apply_io_delay: Duration::ZERO,
            apply_entry_delay: Duration::ZERO,
            background_io: None,
            apply_observer: OnceLock::new(),
            profile: None,
            node: 0,
            transactions: std::sync::Mutex::new(store_profile::DelayStats::default()),
            delays: Arc::default(),
            #[cfg(test)]
            publication_gate: std::sync::Mutex::new(None),
            #[cfg(test)]
            snapshot_publication_gate: std::sync::Mutex::new(None),
            #[cfg(feature = "apply-pipeline")]
            pipeline_observer: OnceLock::new(),
            #[cfg(all(test, feature = "apply-pipeline"))]
            apply_started: std::sync::Mutex::new(None),
        }
    }

    /// Record the time of every delay of this state machine in `delays`.
    pub(crate) fn with_delay_record(mut self, delays: Arc<Delays>) -> Self {
        self.delays = delays;
        self
    }

    /// Sample a write counter and its applied log ID under the same state-machine read lock.
    pub async fn read(&self) -> (Option<LogIdOf<TypeConfig>>, u64) {
        let sm = self.sm.read().await;
        (sm.last_applied_log_id(), sm.applied_writes)
    }

    /// Sample the same counter and report when its read lock was acquired.
    #[openraft::macros::since(version = "0.10.1")]
    pub async fn read_timed(&self) -> ((Option<LogIdOf<TypeConfig>>, u64), Instant) {
        let sm = self.sm.read().await;
        let locked = Instant::now();
        let value = (sm.last_applied_log_id(), sm.applied_writes);
        (value, locked)
    }

    /// Delay the end of every `apply()` call, after its entries are consumed, and send the
    /// client responses only after the delay.
    pub fn with_apply_io_delay(mut self, delay: Duration) -> Self {
        self.apply_io_delay = delay;
        self
    }

    /// Add `delay` per entry to the end of every `apply()` call, so a call of `n` entries waits
    /// `n * delay` more before it sends the client responses.
    ///
    /// The cost is paid as one sleep, together with the I/O delay, rather than one sleep per
    /// entry: the total is the same, and one short sleep per entry would mostly measure the
    /// wakeup cost of the blocking pool. With [`Self::with_apply_background_io`], the entry delay
    /// is still paid inside `apply()`, and only the I/O delay moves to a task.
    pub fn with_apply_entry_delay(mut self, delay: Duration) -> Self {
        self.apply_entry_delay = delay;
        self
    }

    /// Pay the I/O delay of each `apply()` call in a background task instead of inside the call,
    /// with at most `limit` tasks pending at once; 0 pays it inside the call.
    ///
    /// `apply()` then applies its entries under the state-machine lock, pays their entry delay,
    /// and releases the lock, which publishes them; it returns once a task slot is free. The task
    /// pays the I/O delay and then sends the call's responses, after every earlier task has sent
    /// its own. A task never changes the state machine: snapshots, which read the published
    /// state, and snapshot installation need no coordination with it. A failed task makes the next
    /// `apply()` call fail.
    #[openraft::macros::since(version = "0.10.3")]
    pub fn with_apply_background_io(mut self, limit: usize) -> Self {
        self.background_io = (limit > 0).then(|| BackgroundIo::new(limit));
        self
    }

    /// The pending background tasks observed so far, or `None` without background I/O.
    #[openraft::macros::since(version = "0.10.3")]
    pub fn background_io_report(&self) -> Option<serde_json::Value> {
        self.background_io.as_ref().map(BackgroundIo::report)
    }

    fn notify_applied(&self, applied: Option<LogIdOf<TypeConfig>>, count: u32) {
        #[cfg(feature = "apply-pipeline")]
        if self.pipeline_observer.get().is_none() && self.apply_observer.get().is_none() {
            return;
        }
        #[cfg(feature = "apply-pipeline")]
        let published_at = Instant::now();
        #[cfg(feature = "apply-pipeline")]
        if let Some(observer) = self.pipeline_observer.get()
            && let Some(applied) = applied
        {
            observer(crate::apply_pipeline::PipelineEvent::Applied {
                at: published_at,
                index: applied.index(),
                entries: u64::from(count),
            });
        }
        let Some(observer) = self.apply_observer.get() else {
            return;
        };
        let Some(applied) = applied else {
            return;
        };
        #[cfg(not(feature = "apply-pipeline"))]
        observer(applied.index(), u64::from(count), Instant::now());
        #[cfg(feature = "apply-pipeline")]
        observer(applied.index(), u64::from(count), published_at);
    }

    /// Observe a batch's applied index, entry count, and publication time after its lock is
    /// released.
    #[openraft::macros::since(version = "0.10.1")]
    pub fn observe_applies(&self, observer: Arc<ApplyObserver>) -> Result<(), &'static str> {
        self.apply_observer.set(observer).map_err(|_| "an apply observer is already installed")
    }
}

impl Default for StateMachineStore {
    fn default() -> Self {
        Self::new()
    }
}

impl RaftLogReader<TypeConfig> for Arc<LogStore> {
    /// Read the entries of `range` after the apply read delay: the state-machine worker reads the
    /// entries to apply through this method, one call per chunk.
    async fn try_get_log_entries<RB: RangeBounds<u64> + Clone + Debug + OptionalSend>(
        &mut self,
        range: RB,
    ) -> Result<Vec<EntryOf<TypeConfig>>, io::Error> {
        #[cfg(feature = "apply-pipeline")]
        let mut pipeline = crate::apply_pipeline::Span::read(self.pipeline_observer.get(), &range);
        let delay = self.apply_read_delay;
        #[cfg(test)]
        self.requested_read_delays.lock().unwrap().push(delay);
        let result = if cfg!(feature = "realistic-profiles") && self.profile.is_some() {
            self.profiled_read(range, delay).await
        } else {
            match self.delays.wait(DelayKind::ApplyRead, delay).await {
                Ok(()) => Ok(self.read_entries(range).await),
                Err(error) => Err(error),
            }
        };
        #[cfg(feature = "apply-pipeline")]
        pipeline.finish_read(&result);
        result
    }

    async fn limited_get_log_entries(&mut self, start: u64, end: u64) -> Result<Vec<EntryOf<TypeConfig>>, io::Error> {
        let delay = self.replication_read_delay;
        #[cfg(test)]
        self.requested_read_delays.lock().unwrap().push(delay);
        if cfg!(feature = "realistic-profiles") && self.profile.is_some() {
            return self.profiled_read(start..end, delay).await;
        }
        self.delays.wait(DelayKind::ReplicationRead, delay).await?;
        Ok(self.read_entries(start..end).await)
    }

    async fn read_vote(&mut self) -> Result<Option<Vote<LeaderId>>, io::Error> {
        Ok(*self.vote.read().await)
    }
}

impl RaftSnapshotBuilder<TypeConfig> for Arc<StateMachineStore> {
    type SnapshotData = SnapshotData;

    #[tracing::instrument(level = "trace", skip(self))]
    async fn build_snapshot(&mut self) -> Result<SnapshotOf<TypeConfig, SnapshotData>, io::Error> {
        let (meta, data) = {
            let sm = self.sm.read().await;
            let data = serde_json::to_vec(&*sm).map_err(io::Error::other)?;
            let meta = SnapshotMetaOf::<TypeConfig>::new(sm.last_applied_log.clone(), sm.last_membership.clone());
            (meta, data)
        };
        let data = compact_snapshot_bytes(data);
        let snapshot_size = data.len();

        let snapshot = StoredSnapshot {
            meta: meta.clone(),
            data: data.clone(),
        };

        #[cfg(test)]
        {
            let gate = self.snapshot_publication_gate.lock().unwrap().take();
            if let Some(gate) = gate {
                gate.await.map_err(io::Error::other)?;
            }
        }

        {
            let mut current_snapshot = self.current_snapshot.write().await;

            // An installation may have selected a newer snapshot after the state machine lock was
            // released. Compare under the lock that installation takes to select its snapshot, so
            // that no installation lands between the comparison and the selection.
            let newer_selected = current_snapshot
                .as_ref()
                .is_some_and(|current| current.meta.last_log_id().cloned() > meta.last_log_id().cloned());

            if newer_selected {
                tracing::info!(
                    "a newer snapshot is selected, keep it instead of the built one: {}",
                    meta
                );
            } else {
                *current_snapshot = Some(snapshot);
            }
        }

        tracing::info!(snapshot_size, "log compaction complete");

        Ok(SnapshotOf::<TypeConfig, SnapshotData> {
            meta,
            snapshot: snapshot_data(data),
        })
    }
}

impl RaftLogStorage<TypeConfig> for Arc<LogStore> {
    async fn get_log_state(&mut self) -> Result<LogState<TypeConfig>, io::Error> {
        let log = self.log.read().await;
        let last = log.iter().next_back().map(|(_, ent)| ent.log_id());

        let last_purged = *self.last_purged_log_id.read().await;

        let last = last.or(last_purged);

        Ok(LogState {
            last_purged_log_id: last_purged,
            last_log_id: last,
        })
    }

    #[tracing::instrument(level = "trace", skip(self))]
    async fn save_vote(&mut self, vote: &Vote<LeaderId>) -> Result<(), io::Error> {
        let mut v = self.vote.write().await;
        *v = Some(*vote);
        Ok(())
    }

    #[tracing::instrument(level = "debug", skip(self))]
    async fn truncate_after(&mut self, last_log_id: Option<LogIdOf<TypeConfig>>) -> Result<(), io::Error> {
        let start_index = match last_log_id {
            Some(log_id) => log_id.index() + 1,
            None => 0,
        };

        let mut log = self.log.write().await;
        log.split_off(&start_index);

        Ok(())
    }

    #[tracing::instrument(level = "debug", skip_all)]
    async fn purge(&mut self, log_id: LogIdOf<TypeConfig>) -> Result<(), io::Error> {
        {
            let mut p = self.last_purged_log_id.write().await;
            *p = Some(log_id);
        }

        let mut log = self.log.write().await;
        *log = log.split_off(&(log_id.index() + 1));

        Ok(())
    }

    #[tracing::instrument(level = "trace", skip_all)]
    async fn append<I>(&mut self, entries: I, callback: IOFlushed<TypeConfig>) -> Result<(), io::Error>
    where I: IntoIterator<Item = EntryOf<TypeConfig>> + Send {
        {
            let mut log = self.log.write().await;
            log.extend(entries.into_iter().map(|entry| (entry.index(), entry)));
        }
        self.delays.wait(DelayKind::Append, self.append_delay).await?;
        if self.flush_delay.is_zero() {
            callback.io_completed(Ok(()));
        } else {
            let deadline = tokio::time::Instant::now() + self.flush_delay;
            let delays = self.delays.clone();
            tokio::spawn(async move {
                let remaining = deadline.saturating_duration_since(tokio::time::Instant::now());
                let flushed = delays.wait(DelayKind::Flush, remaining).await;
                callback.io_completed(flushed);
            });
        }
        Ok(())
    }

    type LogReader = Self;

    async fn get_log_reader(&mut self) -> Self::LogReader {
        self.clone()
    }
}

impl RaftStateMachine<TypeConfig> for Arc<StateMachineStore> {
    type SnapshotData = SnapshotData;

    async fn applied_state(&mut self) -> Result<AppliedState<TypeConfig>, io::Error> {
        let sm = self.sm.read().await;
        Ok(AppliedState {
            last_applied: sm.last_applied_log.clone(),
            last_membership: sm.last_membership.clone(),
        })
    }

    async fn apply<Strm>(&mut self, mut entries: Strm) -> Result<(), io::Error>
    where Strm: Stream<Item = Result<EntryResponder<TypeConfig>, io::Error>> + Unpin + OptionalSend {
        use futures::TryStreamExt;

        #[cfg(feature = "apply-pipeline")]
        let mut pipeline = crate::apply_pipeline::Span::apply(self.pipeline_observer.get());
        #[cfg(feature = "apply-pipeline")]
        let mut entries = (&mut entries).inspect_ok(|(entry, _)| pipeline.consume(entry));
        #[cfg(all(test, feature = "apply-pipeline"))]
        if let Some(started) = self.apply_started.lock().unwrap().take() {
            started.send(()).expect("apply-start receiver remains alive");
        }
        if cfg!(feature = "realistic-profiles") && self.profile.is_some() {
            return self.apply_profile(entries).await;
        }
        if let Some(background) = &self.background_io {
            background.check()?;
        }
        let delayed =
            !self.apply_io_delay.is_zero() || !self.apply_entry_delay.is_zero() || self.background_io.is_some();
        let mut delayed_responders = Vec::new();
        let mut entry_count: u32 = 0;
        let mut sm = self.sm.write().await;

        while let Some((entry, responder)) = entries.try_next().await? {
            entry_count += 1;
            sm.last_applied_log = Some(AtLogPositionOf::<TypeConfig, ()>::new(entry.log_id, ()));

            match entry.payload {
                EntryPayload::Blank => {}
                EntryPayload::Normal(_) => sm.applied_writes += 1,
                EntryPayload::Membership(mem) => {
                    sm.last_membership = Some(AtLogPositionOf::<TypeConfig, _>::new(entry.log_id, mem));
                }
            };

            if let Some(responder) = responder {
                if delayed {
                    delayed_responders.push(responder);
                } else {
                    responder.send(ClientResponse {});
                }
            }
        }

        if let Some(background) = &self.background_io {
            self.delays.wait(DelayKind::ApplyEntry, self.apply_entry_delay * entry_count).await?;
            let last_applied = sm.last_applied_log_id();
            drop(sm);
            self.notify_applied(last_applied, entry_count);
            let (delays, io_delay) = (self.delays.clone(), self.apply_io_delay);
            let persist = async move { delays.wait(DelayKind::ApplyIo, io_delay).await };
            let respond = move || {
                for responder in delayed_responders {
                    responder.send(ClientResponse {});
                }
            };
            return background.submit(u64::from(entry_count), persist, respond).await;
        }

        if delayed {
            let delay = self.apply_io_delay + self.apply_entry_delay * entry_count;
            self.delays.wait(DelayKind::ApplyIo, delay).await?;
            for responder in delayed_responders {
                responder.send(ClientResponse {});
            }
        }
        let last_applied = sm.last_applied_log_id();
        drop(sm);
        self.notify_applied(last_applied, entry_count);
        Ok(())
    }

    #[tracing::instrument(level = "trace", skip(self, snapshot))]
    async fn install_snapshot(
        &mut self,
        meta: &SnapshotMetaOf<TypeConfig>,
        snapshot: Self::SnapshotData,
    ) -> Result<(), io::Error> {
        let mut data = snapshot_bytes(snapshot);

        // Update the state machine.
        {
            let mut new_sm: StateMachine =
                serde_json::from_slice(&data).map_err(|e| io::Error::new(io::ErrorKind::InvalidData, e))?;
            check_snapshot_meta(&new_sm, meta)?;
            let trimmed = match &self.profile {
                Some(profile) => new_sm.trim_profile_ids(profile.duplicate_capacity),
                None => false,
            };
            if trimmed {
                // Cache the history this state machine retained, the one its own build would
                // encode, so that a forwarded snapshot and a rebuilt one carry the same IDs.
                let encoded = serde_json::to_vec(&new_sm).map_err(io::Error::other)?;
                data = compact_snapshot_bytes(encoded);
            }
            let mut sm = self.sm.write().await;
            *sm = new_sm;
        }

        // Update current snapshot.
        let new_snapshot = StoredSnapshot {
            meta: meta.clone(),
            data,
        };
        let mut current_snapshot = self.current_snapshot.write().await;
        *current_snapshot = Some(new_snapshot);
        Ok(())
    }

    #[tracing::instrument(level = "trace", skip(self))]
    async fn get_current_snapshot(&mut self) -> Result<Option<SnapshotOf<TypeConfig, Self::SnapshotData>>, io::Error> {
        match &*self.current_snapshot.read().await {
            Some(snapshot) => {
                let data = snapshot.data.clone();
                Ok(Some(SnapshotOf::<TypeConfig, Self::SnapshotData> {
                    meta: snapshot.meta.clone(),
                    snapshot: snapshot_data(data),
                }))
            }
            None => Ok(None),
        }
    }

    type SnapshotBuilder = Self;

    async fn get_snapshot_builder(&mut self) -> Self::SnapshotBuilder {
        self.clone()
    }
}

/// Occupy a blocking-pool thread for `delay`, like synchronous storage I/O.
///
/// Unlike `tokio::time::sleep()`, which rounds up to the 1 ms timer tick, this keeps
/// sub-millisecond delays accurate. [`Delays::wait`] does the same and records the time it took;
/// the delays of realistic profiles use this one.
pub(crate) async fn blocking_delay(delay: Duration) -> Result<(), io::Error> {
    if delay.is_zero() {
        return Ok(());
    }
    let sleep = tokio::task::spawn_blocking(move || std::thread::sleep(delay));
    sleep.await.map_err(io::Error::other)
}

/// Return an `InvalidData` error unless the decoded snapshot state has the applied log ID and the
/// stored membership that the snapshot metadata states.
///
/// Installing a snapshot whose data and metadata disagree would make `applied_state()` and
/// `get_current_snapshot()` describe different states.
fn check_snapshot_meta(state: &StateMachine, meta: &SnapshotMetaOf<TypeConfig>) -> Result<(), io::Error> {
    if state.last_applied_log.as_ref() != meta.last_log() {
        let message = format!(
            "snapshot data is applied through {:?}, but its metadata states {:?}",
            state.last_applied_log_id(),
            meta.last_log_id()
        );
        return Err(io::Error::new(io::ErrorKind::InvalidData, message));
    }
    if state.last_membership.as_ref() != meta.last_membership() {
        let message = format!(
            "snapshot data stores membership {:?}, but its metadata states {:?}",
            state.last_membership,
            meta.last_membership()
        );
        return Err(io::Error::new(io::ErrorKind::InvalidData, message));
    }
    Ok(())
}

fn compact_snapshot_bytes(data: Vec<u8>) -> SnapshotBytes {
    #[cfg(feature = "realistic-profiles")]
    {
        let compact = data.into_boxed_slice();
        let data = compact.into_vec();
        Arc::new(data)
    }
    #[cfg(not(feature = "realistic-profiles"))]
    {
        data
    }
}

pub(crate) fn snapshot_data(data: SnapshotBytes) -> SnapshotData {
    #[cfg(feature = "realistic-profiles")]
    {
        SnapshotData::from_shared(data)
    }
    #[cfg(not(feature = "realistic-profiles"))]
    {
        Cursor::new(data)
    }
}

pub(crate) fn snapshot_bytes(data: SnapshotData) -> SnapshotBytes {
    #[cfg(feature = "realistic-profiles")]
    {
        data.into_shared()
    }
    #[cfg(not(feature = "realistic-profiles"))]
    {
        data.into_inner()
    }
}

#[cfg(test)]
mod tests {
    use futures::stream;
    use openraft::type_config::TypeConfigExt;
    use openraft::vote::RaftLeaderIdExt;

    use super::*;

    #[tokio::test]
    async fn entries_are_readable_before_delayed_flush() -> anyhow::Result<()> {
        let store = LogStore::with_delays(Duration::ZERO, Duration::from_millis(2));
        let mut store = Arc::new(store);
        let leader_id = LeaderId::new_committed(1, 0);
        let log_id = LogIdOf::<TypeConfig>::new(leader_id, 0);
        let entry = EntryOf::<TypeConfig>::new_blank(log_id);
        let expected = vec![entry];
        let (tx, mut rx) = TypeConfig::oneshot();
        let callback = IOFlushed::signal(tx);
        store.append(expected.clone(), callback).await?;
        let pending = rx.try_recv();
        let error = pending.unwrap_err();
        assert_eq!(tokio::sync::oneshot::error::TryRecvError::Empty, error);
        let entries = store.try_get_log_entries(0..1).await?;
        assert_eq!(expected, entries);
        let timeout = Duration::from_secs(5);
        let flushed = tokio::time::timeout(timeout, rx).await?;
        flushed??;
        Ok(())
    }

    /// `try_get_log_entries()` requests the apply read delay, and `limited_get_log_entries()`
    /// requests none.
    ///
    /// The requested delays, not an upper bound on the wall time, show the routing, so the OS
    /// may pause the undelayed read for any duration.
    #[tokio::test]
    async fn apply_read_delay_delays_only_try_get_log_entries() -> anyhow::Result<()> {
        let delay = Duration::from_millis(20);
        let store = LogStore::new().with_apply_read_delay(delay);
        let mut store = Arc::new(store);
        let leader_id = LeaderId::new_committed(1, 0);
        let log_id = LogIdOf::<TypeConfig>::new(leader_id, 0);
        let entry = EntryOf::<TypeConfig>::new_blank(log_id);
        let expected = vec![entry];
        let (tx, rx) = TypeConfig::oneshot();
        let callback = IOFlushed::signal(tx);
        store.append(expected.clone(), callback).await?;
        rx.await??;

        tracing::info!("--- a replication read requests no delay");
        {
            let entries = store.limited_get_log_entries(0, 1).await?;
            assert_eq!(expected, entries);
            let requested = std::mem::take(&mut *store.requested_read_delays.lock().unwrap());
            assert_eq!(vec![Duration::ZERO], requested);
        }

        tracing::info!(?delay, "--- an apply read requests and pays the apply read delay");
        {
            let started = tokio::time::Instant::now();
            let entries = store.try_get_log_entries(0..1).await?;
            let delayed = started.elapsed();
            assert_eq!(expected, entries);
            let requested = std::mem::take(&mut *store.requested_read_delays.lock().unwrap());
            assert_eq!(vec![delay], requested);
            assert!(delayed >= delay, "try_get_log_entries() took {delayed:?}");
        }
        Ok(())
    }

    /// `limited_get_log_entries()` requests the replication read delay, and
    /// `try_get_log_entries()` requests none.
    ///
    /// The requested delays, not an upper bound on the wall time, show the routing, so the OS
    /// may pause the undelayed read for any duration.
    #[tokio::test]
    async fn replication_read_delay_delays_only_limited_get_log_entries() -> anyhow::Result<()> {
        let delay = Duration::from_millis(20);
        let store = LogStore::new().with_replication_read_delay(delay);
        let mut store = Arc::new(store);
        let leader_id = LeaderId::new_committed(1, 0);
        let log_id = LogIdOf::<TypeConfig>::new(leader_id, 0);
        let entry = EntryOf::<TypeConfig>::new_blank(log_id);
        let expected = vec![entry];
        let (tx, rx) = TypeConfig::oneshot();
        let callback = IOFlushed::signal(tx);
        store.append(expected.clone(), callback).await?;
        rx.await??;

        tracing::info!("--- an apply read requests no delay");
        {
            let entries = store.try_get_log_entries(0..1).await?;
            assert_eq!(expected, entries);
            let requested = std::mem::take(&mut *store.requested_read_delays.lock().unwrap());
            assert_eq!(vec![Duration::ZERO], requested);
        }

        tracing::info!(
            ?delay,
            "--- a replication read requests and pays the replication read delay"
        );
        {
            let started = tokio::time::Instant::now();
            let entries = store.limited_get_log_entries(0, 1).await?;
            let delayed = started.elapsed();
            assert_eq!(expected, entries);
            let requested = std::mem::take(&mut *store.requested_read_delays.lock().unwrap());
            assert_eq!(vec![delay], requested);
            assert!(delayed >= delay, "limited_get_log_entries() took {delayed:?}");
        }
        Ok(())
    }

    #[tokio::test]
    async fn apply_entry_delay_is_paid_per_entry() -> anyhow::Result<()> {
        let delay = Duration::from_millis(10);
        let sm = StateMachineStore::new().with_apply_entry_delay(delay);
        let mut sm = Arc::new(sm);
        let leader_id = LeaderId::new_committed(1, 0);
        let entries: Vec<_> = (1..=3)
            .map(|index| {
                let log_id = LogIdOf::<TypeConfig>::new(leader_id, index);
                let entry = EntryOf::<TypeConfig>::new_blank(log_id);
                Ok((entry, None))
            })
            .collect();

        let started = tokio::time::Instant::now();
        sm.apply(stream::iter(entries)).await?;
        let elapsed = started.elapsed();
        assert!(elapsed >= delay * 3, "apply() of 3 entries took {elapsed:?}");
        Ok(())
    }

    #[tokio::test]
    async fn background_io_publishes_and_returns_before_the_io_delay() -> anyhow::Result<()> {
        let delay = Duration::from_millis(500);
        let sm = StateMachineStore::new().with_apply_io_delay(delay).with_apply_background_io(2);
        let mut sm = Arc::new(sm);
        let leader_id = LeaderId::new_committed(1, 0);
        let log_id = LogIdOf::<TypeConfig>::new(leader_id, 3);
        let entries: Vec<_> = (1..=3)
            .map(|index| {
                let log_id = LogIdOf::<TypeConfig>::new(leader_id, index);
                let entry = EntryOf::<TypeConfig>::new_blank(log_id);
                Ok((entry, None))
            })
            .collect();

        sm.apply(stream::iter(entries)).await?;

        let (applied, _) = sm.read().await;
        assert_eq!(Some(log_id), applied);
        let report = sm.background_io_report().expect("background I/O is on");
        assert_eq!(
            1, report["pending_batches_at_report"],
            "the I/O delay ended before apply() returned"
        );
        assert_eq!(3, report["max_pending_entries"]);
        Ok(())
    }

    #[test]
    #[cfg(not(feature = "realistic-profiles"))]
    fn empty_request_keeps_its_zero_sized_drop_free_representation() -> anyhow::Result<()> {
        let bytes = size_of::<ClientRequest>();
        assert_eq!(0, bytes);
        let needs_drop = std::mem::needs_drop::<ClientRequest>();
        assert!(!needs_drop);
        let request = ClientRequest::default();
        let encoded = serde_json::to_string(&request)?;
        assert_eq!("{}", encoded);
        let decoded: ClientRequest = serde_json::from_str(&encoded)?;
        assert_eq!(request, decoded);
        Ok(())
    }
}

#[path = "store_profile.rs"]
mod store_profile;

mod background_io;

use self::background_io::BackgroundIo;

#[cfg(all(test, feature = "apply-pipeline"))]
mod pipeline_tests;

#[cfg(test)]
mod snapshot_test;
