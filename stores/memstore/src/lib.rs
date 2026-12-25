#![deny(unused_crate_dependencies)]
#![deny(unused_qualifications)]
#![allow(clippy::uninlined_format_args)]
mod operation_gate;
#[cfg(test)]
mod test;

use std::collections::BTreeMap;
use std::collections::HashMap;
use std::fmt::Debug;
use std::io;
use std::io::Cursor;
use std::ops::RangeBounds;
use std::sync::Arc;
use std::sync::Mutex;
use std::sync::OnceLock;
use std::sync::atomic::AtomicBool;
use std::sync::atomic::AtomicU64;
use std::sync::atomic::Ordering;
use std::time::Duration;

use futures::Stream;
use openraft::EntryPayload;
use openraft::OptionalSend;
use openraft::Vote;
use openraft::alias::AtLogPositionOf;
use openraft::alias::EntryOf;
use openraft::alias::LogIdOf;
use openraft::alias::MembershipOf;
use openraft::alias::SnapshotMetaOf;
use openraft::alias::SnapshotOf;
use openraft::storage::AppliedState;
use openraft::storage::EntryResponder;
use openraft::storage::IOFlushed;
use openraft::storage::LogState;
use openraft::storage::RaftLogReader;
use openraft::storage::RaftLogStorage;
use openraft::storage::RaftSnapshotBuilder;
use openraft::storage::RaftStateMachine;
use openraft::testing::unstamped_snapshot_fields;
use openraft::type_config::TypeConfigExt;
use openraft_legacy::network_v1::SnapshotReceiverFactory;
pub use operation_gate::OperationGate;
use serde::Deserialize;
use serde::Serialize;
use tokio::sync::RwLock;

/// The application data request type which the `MemStore` works with.
///
/// Conceptually, for demo purposes, this represents an update to a client's status info,
/// returning the previously recorded status.
#[derive(Serialize, Deserialize, Debug, Clone)]
#[derive(derive_more::Display)]
#[display("ClientRequest{{client:{}, serial:{}, status:{}}}", client, serial, status)]
pub struct ClientRequest {
    /// The ID of the client which has sent the request.
    pub client: String,

    /// The serial number of this request.
    pub serial: u64,

    /// A string describing the status of the client. For a real application, this should probably
    /// be an enum representing all of the various types of requests / operations which a client
    /// can perform.
    pub status: String,
}

/// Helper trait to build `ClientRequest` for `MemStore` in generic test code.
pub trait IntoMemClientRequest<T> {
    fn make_request(client_id: impl ToString, serial: u64) -> T;
}

impl IntoMemClientRequest<ClientRequest> for ClientRequest {
    fn make_request(client_id: impl ToString, serial: u64) -> Self {
        Self {
            client: client_id.to_string(),
            serial,
            status: format!("request-{}", serial),
        }
    }
}

/// The application data response type which the `MemStore` works with.
#[derive(Serialize, Deserialize, Debug, Clone, PartialEq)]
pub struct ClientResponse(pub Option<String>);

pub type MemNodeId = u64;

/// Choose a LeaderId implementation by feature flag.
mod leader_id_mode {
    #[cfg(not(feature = "single-term-leader"))]
    pub use openraft::impls::leader_id_adv::LeaderId;
    #[cfg(feature = "single-term-leader")]
    pub use openraft::impls::leader_id_std::LeaderId;
}

#[cfg(not(feature = "rt-sim"))]
type Runtime = openraft_rt_tokio::TokioRuntime;

#[cfg(feature = "rt-sim")]
type Runtime = openraft_rt_sim::SimRuntime;

// Cargo cannot drop `openraft-rt-tokio` when `rt-sim` is on; this keeps it a used dependency.
#[cfg(feature = "rt-sim")]
use openraft_rt_tokio as _;

openraft::declare_raft_types!(
    /// Declare the type configuration for `MemStore`.
    pub TypeConfig:
        D = ClientRequest,
        R = ClientResponse,
        Node = (),
        LeaderId = leader_id_mode::LeaderId<Self::Term, Self::NodeId>,
        AsyncRuntime = Runtime,
);

/// The application snapshot type which the `MemStore` works with.
#[derive(Debug)]
pub struct MemStoreSnapshot {
    pub meta: SnapshotMetaOf<TypeConfig>,

    /// The data of the state machine at the time of this snapshot.
    pub data: Vec<u8>,
}

/// The state machine of the `MemStore`.
#[openraft::macros::since(
    version = "0.10.3",
    change = "stores the applied log and membership as `AtLogPosition` values"
)]
#[derive(Serialize, Deserialize, Debug, Default, Clone)]
pub struct MemStoreStateMachine {
    #[serde(default, with = "unstamped_snapshot_fields::log_id")]
    pub last_applied_log: Option<AtLogPositionOf<TypeConfig, ()>>,

    #[serde(with = "unstamped_snapshot_fields::membership")]
    pub last_membership: Option<AtLogPositionOf<TypeConfig, MembershipOf<TypeConfig>>>,

    /// The current status of a client by ID.
    pub client_status: HashMap<String, String>,
}

impl MemStoreStateMachine {
    /// Get the ID of the last applied log, if any.
    #[openraft::macros::since(version = "0.10.3")]
    pub fn last_applied_log_id(&self) -> Option<LogIdOf<TypeConfig>> {
        self.last_applied_log.as_ref().map(|position| position.log_id)
    }

    /// Return an `InvalidData` error unless this state has the applied log ID and the stored
    /// membership that the snapshot metadata states.
    ///
    /// Installing a snapshot whose data and metadata disagree would make `applied_state()` and
    /// `get_current_snapshot()` describe different log prefixes.
    fn check_snapshot_meta(&self, meta: &SnapshotMetaOf<TypeConfig>) -> Result<(), io::Error> {
        if self.last_applied_log.as_ref() != meta.last_log() {
            let message = format!(
                "snapshot data is applied through {:?}, but its metadata states {:?}",
                self.last_applied_log_id(),
                meta.last_log_id()
            );
            return Err(io::Error::new(io::ErrorKind::InvalidData, message));
        }
        if self.last_membership.as_ref() != meta.last_membership() {
            let message = format!(
                "snapshot data stores membership {:?}, but its metadata states {:?}",
                self.last_membership,
                meta.last_membership()
            );
            return Err(io::Error::new(io::ErrorKind::InvalidData, message));
        }
        Ok(())
    }
}

#[openraft::macros::since]
#[derive(Debug, Clone)]
#[derive(PartialEq, Eq)]
#[derive(PartialOrd, Ord)]
pub enum BlockOperation {
    /// Block building a snapshot but does not hold a lock on the state machine.
    /// This will prevent building snapshot returning but should not block applying entries.
    DelayBuildingSnapshot,
    BuildSnapshot,
    PurgeLog,

    /// Block a built snapshot before it is published as the current snapshot.
    ///
    /// The builder has serialized the state machine and holds no lock while it waits, so applying
    /// entries and installing a snapshot go on.
    #[openraft::macros::since(version = "0.10.3")]
    PublishSnapshot,
}

/// Block operations for testing purposes.
#[openraft::macros::since(version = "0.10.0", change = "add explicit operation gates")]
#[derive(Clone, Debug, Default)]
pub struct BlockConfig {
    inner: Arc<Mutex<BTreeMap<BlockOperation, Duration>>>,
    gates: Arc<Mutex<BTreeMap<BlockOperation, OperationGate>>>,
}

impl BlockConfig {
    /// Hold an operation at its blocking point until the returned gate is released.
    pub fn pause(&self, operation: BlockOperation) -> OperationGate {
        let gate = OperationGate::default();
        let mut gates = self.gates.lock().unwrap();
        gates.insert(operation, gate.clone());
        gate
    }

    async fn wait(&self, operation: BlockOperation) {
        let gate = {
            let gates = self.gates.lock().unwrap();
            gates.get(&operation).cloned()
        };
        if let Some(gate) = gate {
            gate.block().await;
        }
        if let Some(duration) = self.get_blocking(&operation) {
            TypeConfig::sleep(duration).await;
        }
    }

    /// Block an operation for testing purposes.
    pub fn set_blocking(&self, block: BlockOperation, d: Duration) {
        self.inner.lock().unwrap().insert(block, d);
    }

    /// Get the blocking flag for an operation.
    pub fn get_blocking(&self, block: &BlockOperation) -> Option<Duration> {
        self.inner.lock().unwrap().get(block).cloned()
    }

    /// Clear a blocking flag for an operation.
    pub fn clear_blocking(&mut self, block: BlockOperation) {
        self.inner.lock().unwrap().remove(&block);
        let gate = self.gates.lock().unwrap().remove(&block);
        if let Some(gate) = gate {
            gate.release();
        }
    }
}

/// An in-memory log storage implementing the `RaftLogStorage` trait.
pub struct MemLogStore {
    last_purged_log_id: RwLock<Option<LogIdOf<TypeConfig>>>,

    /// Enable saving committed log id to support transient state machines.
    ///
    /// When enabled, on restart Openraft detects that committed > applied and
    /// automatically re-applies logs to restore the in-memory state machine.
    pub enable_saving_committed: AtomicBool,

    committed: RwLock<Option<LogIdOf<TypeConfig>>>,

    /// The Raft log. Logs are stored in serialized json.
    log: RwLock<BTreeMap<u64, String>>,

    /// Block operations for testing purposes.
    block: BlockConfig,

    /// The current hard state.
    vote: RwLock<Option<Vote<leader_id_mode::LeaderId<u64, u64>>>>,

    /// When set to true, `limited_get_log_entries` will return empty result.
    /// This is for testing graceful handling of faulty storage implementations.
    pub return_empty_limited_get: AtomicBool,

    /// When set to true, the next `limited_get_log_entries` call will return an IO error.
    pub fail_next_limited_get: AtomicBool,

    /// Holds `limited_get_log_entries()` calls that start at or below an index; see
    /// [`Self::pause_reads_up_to`].
    read_gate: Mutex<Option<(u64, OperationGate)>>,
}

impl MemLogStore {
    pub fn new(block: BlockConfig) -> Self {
        let log = RwLock::new(BTreeMap::new());

        Self {
            last_purged_log_id: RwLock::new(None),
            enable_saving_committed: AtomicBool::new(true),
            committed: RwLock::new(None),
            log,
            block,
            vote: RwLock::new(None),
            return_empty_limited_get: AtomicBool::new(false),
            fail_next_limited_get: AtomicBool::new(false),
            read_gate: Mutex::new(None),
        }
    }

    /// Set whether `limited_get_log_entries` should return empty results.
    /// This is for testing graceful handling of faulty storage implementations.
    pub fn set_return_empty_limited_get(&self, value: bool) {
        self.return_empty_limited_get.store(value, Ordering::Relaxed);
    }

    /// Make the next `limited_get_log_entries` call fail with an IO error.
    pub fn set_fail_next_limited_get(&self, value: bool) {
        self.fail_next_limited_get.store(value, Ordering::Relaxed);
    }

    /// Hold each `limited_get_log_entries()` call that starts at or below index `max_start` until
    /// the returned gate is released.
    ///
    /// A held read fails if logs it reads were purged while it waited, as a read fails in a store
    /// whose purge removes what a running read still uses.
    #[openraft::macros::since(version = "0.10.2")]
    pub fn pause_reads_up_to(&self, max_start: u64) -> OperationGate {
        let gate = OperationGate::default();
        *self.read_gate.lock().unwrap() = Some((max_start, gate.clone()));
        gate
    }
}

/// An in-memory key-value storage implementing the `RaftStateMachine` trait.
pub struct MemStateMachine {
    /// The Raft state machine.
    sm: RwLock<MemStoreStateMachine>,

    allow_build_snapshot: Arc<AtomicBool>,

    /// The current snapshot.
    current_snapshot: RwLock<Option<MemStoreSnapshot>>,

    /// Block operations for testing purposes.
    pub block: BlockConfig,

    /// Counter for testing: tracks how many times `try_create_snapshot_builder` is called.
    pub try_create_snapshot_builder_count: Arc<AtomicU64>,

    /// When set, [`apply`](RaftStateMachine::apply) panics, simulating the state-machine worker
    /// task dying mid-apply while RaftCore keeps running.
    panic_on_apply: AtomicBool,

    apply_error: Mutex<Option<io::Error>>,

    apply_observer: OnceLock<Box<dyn Fn(LogIdOf<TypeConfig>) + Send + Sync>>,
}

impl MemStateMachine {
    pub fn new(block: BlockConfig) -> Self {
        let sm = RwLock::new(MemStoreStateMachine::default());
        let current_snapshot = RwLock::new(None);

        Self {
            sm,
            allow_build_snapshot: Arc::new(AtomicBool::new(true)),
            current_snapshot,
            block,
            try_create_snapshot_builder_count: Arc::new(AtomicU64::new(0)),
            panic_on_apply: AtomicBool::new(false),
            apply_error: Mutex::new(None),
            apply_observer: OnceLock::new(),
        }
    }

    /// Observe each entry after it is applied, in apply order, for testing.
    ///
    /// Install the observer once, before submitting the entries of interest. It runs under
    /// the state machine's write lock and must not block or call back into the state machine.
    ///
    /// # Panics
    ///
    /// Panics if an observer is already installed.
    #[openraft::macros::since(version = "0.10.3")]
    pub fn set_apply_observer<F>(&self, observer: F)
    where F: Fn(LogIdOf<TypeConfig>) + Send + Sync + 'static {
        let installed = self.apply_observer.set(Box::new(observer)).is_ok();
        assert!(installed, "an apply observer is already installed");
    }

    pub fn allow_build_snapshot(&self, allowed: bool) {
        self.allow_build_snapshot.store(allowed, Ordering::Relaxed);
    }

    /// Arm the state machine to panic on the next `apply`, simulating a crash of the state-machine
    /// worker task while RaftCore keeps running.
    pub fn panic_on_apply(&self, panic: bool) {
        self.panic_on_apply.store(panic, Ordering::Relaxed);
    }

    /// Make the next `apply` return `error` before changing the state machine.
    #[openraft::macros::since(version = "0.10.0")]
    pub fn fail_next_apply(&self, error: io::Error) {
        let mut apply_error = self.apply_error.lock().unwrap();
        *apply_error = Some(error);
    }

    /// Get and reset the counter for `try_create_snapshot_builder` calls.
    pub fn take_try_create_snapshot_builder_count(&self) -> u64 {
        self.try_create_snapshot_builder_count.swap(0, Ordering::Relaxed)
    }

    /// Remove the current snapshot.
    ///
    /// This method is only used for testing purposes.
    pub async fn drop_snapshot(&self) {
        let mut current = self.current_snapshot.write().await;
        *current = None;
    }

    /// Get a handle to the state machine for testing purposes.
    pub async fn get_state_machine(&self) -> MemStoreStateMachine {
        self.sm.write().await.clone()
    }

    /// Clear the state machine for testing purposes.
    pub async fn clear_state_machine(&self) {
        let mut sm = self.sm.write().await;
        *sm = MemStoreStateMachine::default();
    }
}

pub fn new_mem_store() -> (Arc<MemLogStore>, Arc<MemStateMachine>) {
    let block = BlockConfig::default();
    (
        Arc::new(MemLogStore::new(block.clone())),
        Arc::new(MemStateMachine::new(block)),
    )
}

impl RaftLogReader<TypeConfig> for Arc<MemLogStore> {
    async fn try_get_log_entries<RB: RangeBounds<u64> + Clone + Debug + OptionalSend>(
        &mut self,
        range: RB,
    ) -> Result<Vec<EntryOf<TypeConfig>>, io::Error> {
        let mut entries = vec![];
        {
            let log = self.log.read().await;
            for (_, serialized) in log.range(range.clone()) {
                let ent = serde_json::from_str(serialized)
                    .map_err(|e| io::Error::new(io::ErrorKind::InvalidData, e.to_string()))?;
                entries.push(ent);
            }
        };

        Ok(entries)
    }

    async fn read_vote(&mut self) -> Result<Option<Vote<leader_id_mode::LeaderId<u64, u64>>>, io::Error> {
        Ok(*self.vote.read().await)
    }

    async fn limited_get_log_entries(&mut self, start: u64, end: u64) -> Result<Vec<EntryOf<TypeConfig>>, io::Error> {
        let gate = self.read_gate.lock().unwrap().clone();
        if let Some((max_start, gate)) = gate
            && start <= max_start
        {
            gate.block().await;

            let purged = *self.last_purged_log_id.read().await;
            if purged.is_some_and(|log_id| log_id.index() >= start) {
                return Err(io::Error::other(format!(
                    "logs from index {} were purged while the read waited",
                    start
                )));
            }
        }

        if self.fail_next_limited_get.swap(false, Ordering::Relaxed) {
            tracing::info!(
                "limited_get_log_entries({}, {}): returning io::Error for testing",
                start,
                end
            );
            return Err(io::Error::other("injected limited_get_log_entries error"));
        }

        if self.return_empty_limited_get.load(Ordering::Relaxed) {
            tracing::info!(
                "limited_get_log_entries({}, {}): returning empty for testing",
                start,
                end
            );
            return Ok(vec![]);
        }
        self.try_get_log_entries(start..end).await
    }
}

impl RaftSnapshotBuilder<TypeConfig> for Arc<MemStateMachine> {
    type SnapshotData = Cursor<Vec<u8>>;

    #[tracing::instrument(level = "trace", skip(self))]
    async fn build_snapshot(&mut self) -> Result<SnapshotOf<TypeConfig, Cursor<Vec<u8>>>, io::Error> {
        self.block.wait(BlockOperation::DelayBuildingSnapshot).await;

        let (meta, data) = {
            let sm = self.sm.read().await;
            let data =
                serde_json::to_vec(&*sm).map_err(|e| io::Error::new(io::ErrorKind::InvalidData, e.to_string()))?;
            let meta = SnapshotMetaOf::<TypeConfig>::new(sm.last_applied_log.clone(), sm.last_membership.clone());

            self.block.wait(BlockOperation::BuildSnapshot).await;
            (meta, data)
        };

        let snapshot_size = data.len();

        let snapshot = MemStoreSnapshot {
            meta: meta.clone(),
            data: data.clone(),
        };

        self.block.wait(BlockOperation::PublishSnapshot).await;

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

        Ok(SnapshotOf::<TypeConfig, Cursor<Vec<u8>>> {
            meta,
            snapshot: Cursor::new(data),
        })
    }
}

impl RaftLogStorage<TypeConfig> for Arc<MemLogStore> {
    type LogReader = Self;

    async fn get_log_state(&mut self) -> Result<LogState<TypeConfig>, io::Error> {
        let log = self.log.read().await;
        let last_serialized = log.iter().next_back().map(|(_, ent)| ent);

        let last = match last_serialized {
            None => None,
            Some(serialized) => {
                let ent: EntryOf<TypeConfig> = serde_json::from_str(serialized)
                    .map_err(|e| io::Error::new(io::ErrorKind::InvalidData, e.to_string()))?;
                Some(ent.log_id())
            }
        };

        let last_purged = *self.last_purged_log_id.read().await;

        let last = match last {
            None => last_purged,
            Some(x) => Some(x),
        };

        Ok(LogState {
            last_purged_log_id: last_purged,
            last_log_id: last,
        })
    }

    async fn get_log_reader(&mut self) -> Self::LogReader {
        self.clone()
    }

    #[tracing::instrument(level = "trace", skip(self))]
    async fn save_vote(&mut self, vote: &Vote<leader_id_mode::LeaderId<u64, u64>>) -> Result<(), io::Error> {
        tracing::debug!(?vote, "save_vote");
        let mut h = self.vote.write().await;

        *h = Some(*vote);
        Ok(())
    }

    async fn save_committed(&mut self, committed: Option<LogIdOf<TypeConfig>>) -> Result<(), io::Error> {
        let enabled = self.enable_saving_committed.load(Ordering::Relaxed);
        tracing::debug!(?committed, "save_committed, enabled: {}", enabled);
        if !enabled {
            return Ok(());
        }
        let mut c = self.committed.write().await;
        *c = committed;
        Ok(())
    }

    async fn read_committed(&mut self) -> Result<Option<LogIdOf<TypeConfig>>, io::Error> {
        let enabled = self.enable_saving_committed.load(Ordering::Relaxed);
        tracing::debug!("read_committed, enabled: {}", enabled);
        if !enabled {
            return Ok(None);
        }

        Ok(*self.committed.read().await)
    }

    #[tracing::instrument(level = "trace", skip_all)]
    async fn append<I>(&mut self, entries: I, callback: IOFlushed<TypeConfig>) -> Result<(), io::Error>
    where I: IntoIterator<Item = EntryOf<TypeConfig>> + OptionalSend {
        let mut log = self.log.write().await;
        for entry in entries {
            let s =
                serde_json::to_string(&entry).map_err(|e| io::Error::new(io::ErrorKind::InvalidData, e.to_string()))?;
            log.insert(entry.index(), s);
        }

        callback.io_completed(Ok(()));
        Ok(())
    }

    #[tracing::instrument(level = "debug", skip(self))]
    async fn truncate_after(&mut self, last_log_id: Option<LogIdOf<TypeConfig>>) -> Result<(), io::Error> {
        tracing::debug!("truncate_after: ({:?}, +oo)", last_log_id);

        let start_index = match last_log_id {
            Some(log_id) => log_id.index() + 1,
            None => 0,
        };

        {
            let mut log = self.log.write().await;

            let keys = log.range(start_index..).map(|(k, _v)| *k).collect::<Vec<_>>();
            for key in keys {
                log.remove(&key);
            }
        }

        Ok(())
    }

    #[tracing::instrument(level = "debug", skip_all)]
    async fn purge(&mut self, log_id: LogIdOf<TypeConfig>) -> Result<(), io::Error> {
        tracing::debug!("purge_log_upto: {:?}", log_id);

        self.block.wait(BlockOperation::PurgeLog).await;

        {
            let mut ld = self.last_purged_log_id.write().await;
            assert!(*ld <= Some(log_id));
            *ld = Some(log_id);
        }

        {
            let mut log = self.log.write().await;

            let keys = log.range(..=log_id.index()).map(|(k, _v)| *k).collect::<Vec<_>>();
            for key in keys {
                log.remove(&key);
            }
        }

        Ok(())
    }
}

impl RaftStateMachine<TypeConfig> for Arc<MemStateMachine> {
    type SnapshotData = Cursor<Vec<u8>>;

    type SnapshotBuilder = Self;

    async fn applied_state(&mut self) -> Result<AppliedState<TypeConfig>, io::Error> {
        let sm = self.sm.read().await;
        Ok(AppliedState {
            last_applied: sm.last_applied_log.clone(),
            last_membership: sm.last_membership.clone(),
        })
    }

    #[tracing::instrument(level = "trace", skip(self, entries))]
    async fn apply<Strm>(&mut self, mut entries: Strm) -> Result<(), io::Error>
    where Strm: Stream<Item = Result<EntryResponder<TypeConfig>, io::Error>> + Unpin + OptionalSend {
        use futures::TryStreamExt;

        let apply_error = {
            let mut apply_error = self.apply_error.lock().unwrap();
            apply_error.take()
        };
        if let Some(error) = apply_error {
            return Err(error);
        }

        let mut sm = self.sm.write().await;
        let apply_observer = self.apply_observer.get();

        while let Some((entry, responder)) = entries.try_next().await? {
            if self.panic_on_apply.load(Ordering::Relaxed) {
                panic!("injected state-machine worker panic during apply");
            }

            tracing::debug!(%entry.log_id, "replicate to sm");

            sm.last_applied_log = Some(AtLogPositionOf::<TypeConfig, ()>::new(entry.log_id, ()));

            let response = match entry.payload {
                EntryPayload::Blank => ClientResponse(None),
                EntryPayload::Normal(ref data) => {
                    let previous = sm.client_status.insert(data.client.clone(), data.status.clone());
                    ClientResponse(previous)
                }
                EntryPayload::Membership(mem) => {
                    sm.last_membership = Some(AtLogPositionOf::<TypeConfig, _>::new(entry.log_id, mem));
                    ClientResponse(None)
                }
            };

            if let Some(observe) = apply_observer {
                observe(entry.log_id);
            }

            if let Some(responder) = responder {
                responder.send(response);
            }
        }
        Ok(())
    }

    async fn try_create_snapshot_builder(&mut self, force: bool) -> Option<Self::SnapshotBuilder> {
        self.try_create_snapshot_builder_count.fetch_add(1, Ordering::Relaxed);

        if force || self.allow_build_snapshot.load(Ordering::Relaxed) {
            Some(self.get_snapshot_builder().await)
        } else {
            None
        }
    }

    async fn get_snapshot_builder(&mut self) -> Self::SnapshotBuilder {
        self.clone()
    }

    #[tracing::instrument(level = "trace", skip(self, snapshot))]
    async fn install_snapshot(
        &mut self,
        meta: &SnapshotMetaOf<TypeConfig>,
        snapshot: Self::SnapshotData,
    ) -> Result<(), io::Error> {
        tracing::info!(
            { snapshot_size = snapshot.get_ref().len() },
            "decoding snapshot for installation"
        );
        tracing::debug!("SNAP META:{:?}", meta);

        let data = snapshot.into_inner();
        let new_sm: MemStoreStateMachine =
            serde_json::from_slice(&data).map_err(|e| io::Error::new(io::ErrorKind::InvalidData, e.to_string()))?;
        new_sm.check_snapshot_meta(meta)?;

        // Replace the state and the current snapshot under both guards, so that no reader sees one
        // replaced without the other. No other path holds `current_snapshot` while it waits for
        // `sm`, so taking `sm` first cannot deadlock.
        let mut sm = self.sm.write().await;
        let mut current_snapshot = self.current_snapshot.write().await;
        *sm = new_sm;
        *current_snapshot = Some(MemStoreSnapshot {
            meta: meta.clone(),
            data,
        });
        Ok(())
    }

    #[tracing::instrument(level = "trace", skip(self))]
    async fn get_current_snapshot(&mut self) -> Result<Option<SnapshotOf<TypeConfig, Self::SnapshotData>>, io::Error> {
        match &*self.current_snapshot.read().await {
            Some(snapshot) => {
                let data = snapshot.data.clone();
                Ok(Some(SnapshotOf::<TypeConfig, Self::SnapshotData> {
                    meta: snapshot.meta.clone(),
                    snapshot: Cursor::new(data),
                }))
            }
            None => Ok(None),
        }
    }
}

/// Supports snapshot reception through the legacy v1 network protocol.
impl SnapshotReceiverFactory<TypeConfig> for Arc<MemStateMachine> {
    type SnapshotReceiver = Cursor<Vec<u8>>;

    async fn begin_receiving_snapshot(&mut self) -> Result<Self::SnapshotReceiver, io::Error> {
        Ok(Cursor::new(Vec::new()))
    }
}
