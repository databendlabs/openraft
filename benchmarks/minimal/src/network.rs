//! A minimized network implementation for benchmarking Openraft.

use std::collections::BTreeMap;
use std::collections::BTreeSet;
use std::fmt;
use std::future::Future;
use std::sync::Arc;
use std::sync::Mutex;
use std::time::Duration;

use futures::Stream;
use futures::StreamExt;
use futures::future;
use futures::stream;
use openraft::Config;
use openraft::OptionalSend;
use openraft::Raft;
use openraft::alias::SnapshotOf;
use openraft::alias::VoteOf;
use openraft::base::BoxFuture;
use openraft::base::BoxStream;
use openraft::error::RPCError;
use openraft::error::ReplicationClosed;
use openraft::error::StreamingError;
use openraft::error::Unreachable;
use openraft::network::RPCOption;
use openraft::network::RaftNetworkFactory;
use openraft::network::v2::RaftNetworkV2;
use openraft::raft::AppendEntriesRequest;
use openraft::raft::AppendResult;
use openraft::raft::SnapshotResponse;
use openraft::raft::TransferLeaderRequest;
use openraft::raft::TransferLeaderResponse;
use openraft::raft::VoteRequest;
use openraft::raft::VoteResponse;
use tokio::sync::watch;

use crate::delays::DelayKind;
use crate::delays::Delays;
use crate::delays::LinkKind;
use crate::profile::Profile;
use crate::store::LogStore;
use crate::store::NodeId;
use crate::store::SnapshotData;
use crate::store::StateMachineStore;
use crate::store::TypeConfig;
use crate::store::snapshot_bytes;
use crate::store::snapshot_data;
use crate::wire_append::WireAppend;
use crate::wire_link::WireLink;

pub type BenchRaft = Raft<TypeConfig, Arc<StateMachineStore>>;

type Links = BTreeMap<(u64, u64), Arc<WireLink>>;

/// Requests, or responses, that one direction of a pipelined `stream_append()` holds in flight.
///
/// It matches the responses that `Raft::stream_append()` keeps pending on the follower.
const PIPELINE_CAPACITY: usize = 64;

/// The node that [`Router::new_cluster`] initializes the cluster on.
const BOOTSTRAP_NODE: NodeId = 0;

/// The largest node ID that the cut-off set of [`Router::cut_off`] holds, one bit per ID.
const MAX_NODE_ID: NodeId = u64::BITS as NodeId - 1;

#[derive(Clone)]
#[openraft::macros::since(version = "0.10.1", change = "optional application and directed-link profiles")]
pub struct Router {
    pub table: Arc<Mutex<BTreeMap<NodeId, BenchRaft>>>,
    append_delay: Duration,
    flush_delay: Duration,
    network_delay: Duration,
    replication_read_delay: Duration,
    apply_read_delay: Duration,
    apply_io_delay: Duration,
    apply_entry_delay: Duration,
    apply_background_io: usize,
    profile: Option<Arc<Profile>>,
    source: u64,
    links: Arc<Mutex<Links>>,
    stores: Arc<Mutex<BTreeMap<u64, Arc<LogStore>>>>,
    machines: Arc<Mutex<BTreeMap<u64, Arc<StateMachineStore>>>>,
    /// The nodes cut off from every other node, one bit per node ID.
    cut: Arc<watch::Sender<u64>>,
    /// The time each simulated delay of every node and link took.
    delays: Arc<Delays>,
}

impl Router {
    pub fn new() -> Self {
        Router {
            table: Default::default(),
            append_delay: Duration::ZERO,
            flush_delay: Duration::ZERO,
            network_delay: Duration::ZERO,
            replication_read_delay: Duration::ZERO,
            apply_read_delay: Duration::ZERO,
            apply_io_delay: Duration::ZERO,
            apply_entry_delay: Duration::ZERO,
            apply_background_io: 0,
            profile: None,
            source: 0,
            links: Arc::new(Mutex::new(BTreeMap::new())),
            stores: Arc::new(Mutex::new(BTreeMap::new())),
            machines: Arc::new(Mutex::new(BTreeMap::new())),
            cut: Arc::new(watch::Sender::new(0)),
            delays: Arc::default(),
        }
    }

    /// The time each simulated delay took since the router started, by what it stands for: its
    /// count, and the mean, p50 and p99 of the requested delay, of the parts of its actual time and
    /// of that time. Each stream link also reports the time from taking an item to yielding it.
    #[openraft::macros::since(version = "0.10.3")]
    pub fn delay_report(&self) -> serde_json::Value {
        self.delays.report()
    }

    /// [`Self::delay_report`] as one line per kind of delay, in µs.
    #[openraft::macros::since(version = "0.10.3")]
    pub fn delay_summary(&self) -> String {
        self.delays.summary()
    }

    /// Create a router with simulated log submission, flush, and one-way network delays.
    pub fn with_delays(append_delay: Duration, flush_delay: Duration, network_delay: Duration) -> Self {
        let mut router = Self::new();
        router.append_delay = append_delay;
        router.flush_delay = flush_delay;
        router.network_delay = network_delay;
        router
    }

    /// Set the simulated delay of every log read the leader issues for replication.
    pub fn with_replication_read_delay(mut self, delay: Duration) -> Self {
        self.replication_read_delay = delay;
        self
    }

    /// Set the simulated delays of the state-machine apply path: the log read that loads each
    /// apply batch, the state-machine I/O of each `apply()` call, and the processing of each
    /// applied entry.
    pub fn with_apply_delays(mut self, read_delay: Duration, io_delay: Duration, entry_delay: Duration) -> Self {
        self.apply_read_delay = read_delay;
        self.apply_io_delay = io_delay;
        self.apply_entry_delay = entry_delay;
        self
    }

    /// Pay the I/O delay of each `apply()` call in background tasks, with at most `limit` pending
    /// per node; 0 pays it inside `apply()`. See [`StateMachineStore::with_apply_background_io`].
    #[openraft::macros::since(version = "0.10.3")]
    pub fn with_apply_background_io(mut self, limit: usize) -> Self {
        self.apply_background_io = limit;
        self
    }

    /// The background I/O tasks each node observed, or `null` without background I/O.
    #[openraft::macros::since(version = "0.10.3")]
    pub fn apply_background_io_report(&self) -> serde_json::Value {
        let machines = self.machines.lock().unwrap();
        let nodes: BTreeMap<_, _> =
            machines.iter().filter_map(|(id, machine)| Some((*id, machine.background_io_report()?))).collect();
        if nodes.is_empty() {
            return serde_json::Value::Null;
        }
        serde_json::json!(nodes)
    }

    /// Enable application/transport profiles while retaining the direct empty control.
    #[openraft::macros::since(version = "0.10.1")]
    pub fn with_profile(mut self, profile: Profile) -> Self {
        if profile.profile {
            self.profile = Some(Arc::new(profile));
        }
        self
    }

    fn link(&self, source: u64, target: u64) -> Option<Arc<WireLink>> {
        let profile = self.profile.as_ref()?;
        if !profile.serialized_transport {
            return None;
        }
        let mut links = self.links.lock().unwrap();
        let key = (source, target);
        let link = links
            .entry(key)
            .or_insert_with(|| Arc::new(WireLink::new(profile.clone(), self.network_delay, source, target)));
        Some(link.clone())
    }

    /// Verify all profile state after drained work, and report bounded model observations.
    #[openraft::macros::since(version = "0.10.1")]
    pub async fn verify_profile(&self, drained: bool) -> anyhow::Result<serde_json::Value> {
        if !drained {
            let stores = self.stores.lock().unwrap();
            let machines = self.machines.lock().unwrap();
            let nodes: BTreeMap<_, _> = stores
                .iter()
                .map(|(id, store)| {
                    (
                        *id,
                        serde_json::json!({
                "log_reads":store.profile_report(),"transaction_delay":machines[id].profile_report()}),
                    )
                })
                .collect();
            return Ok(
                serde_json::json!({"verification":"pending_or_uncertain_writes","nodes":nodes,"links":self.link_report(),"profile":self.profile}),
            );
        }
        let rafts: Vec<_> = self.table.lock().unwrap().iter().map(|(id, raft)| (*id, raft.clone())).collect();
        let current = rafts[0]
            .1
            .current_leader()
            .await
            .ok_or_else(|| anyhow::anyhow!("no leader for final verification"))?;
        let leader = self.get_raft(current);
        let machine = leader.with_state_machine(|sm| Box::pin(async move { sm.clone() })).await?;
        let expected = machine.profile_state().await;
        let applied = expected.last_applied_log_id().map(|log| log.index());
        let mut nodes = BTreeMap::new();
        for (id, raft) in rafts {
            raft.wait(Some(Duration::from_secs(10))).applied_index_at_least(applied, "profile drain").await?;
            let machine = raft.with_state_machine(|sm| Box::pin(async move { sm.clone() })).await?;
            let actual = machine.profile_state().await;
            anyhow::ensure!(actual.values == expected.values, "profile values differ across nodes");
            let store = self.stores.lock().unwrap().get(&id).cloned().expect("node log store");
            nodes.insert(id, serde_json::json!({"keys":actual.values.len(),"applied":actual.last_applied_log_id(),
                "duplicate_logical_ids":actual.duplicates,"dedup_evicted_ids":actual.evicted_ids,
                "dedup_retained_ids":actual.seen.len(),"log_reads":store.profile_report(),"transaction_delay":machine.profile_report()}));
        }
        Ok(
            serde_json::json!({"verification":"all_node_values_agree","nodes":nodes,"links":self.link_report(),
            "profile":self.profile,"duplicate_detection_scope":"bounded_recent_logical_id_window"}),
        )
    }

    /// Inspect a node's published application state without queueing behind apply work.
    #[openraft::macros::since(version = "0.10.1")]
    pub fn profile_state(&self, node: u64) -> Option<crate::store::StateMachine> {
        let machines = self.machines.lock().unwrap();
        machines.get(&node)?.try_profile_state()
    }

    fn link_report(&self) -> BTreeMap<String, serde_json::Value> {
        self.links
            .lock()
            .unwrap()
            .iter()
            .map(|((source, target), link)| (format!("{source}->{target}"), link.report()))
            .collect()
    }

    pub fn get_raft(&self, id: NodeId) -> BenchRaft {
        self.table.lock().unwrap().get(&id).unwrap().clone()
    }

    /// Cut `node` off from every other node, like a network partition around it.
    ///
    /// Every RPC from or to `node` fails as unreachable, and an open append stream between it and
    /// another node ends at once: the requests and responses still in flight are lost. Only the
    /// direct link of the empty control is cut; a serialized link of `--profile` is not.
    #[openraft::macros::since(version = "0.10.2")]
    pub fn cut_off(&self, node: NodeId) {
        self.cut.send_modify(|cut| *cut |= cut_bit(node));
    }

    /// Reconnect `node` after [`Self::cut_off`].
    #[openraft::macros::since(version = "0.10.2")]
    pub fn reconnect(&self, node: NodeId) {
        self.cut.send_modify(|cut| *cut &= !cut_bit(node));
    }

    /// Start one node for each of `voter_ids`, initialize the cluster on node 0, and wait until
    /// every node applies the initial membership.
    ///
    /// It fails before it starts any node when `voter_ids` lacks node 0 or holds an ID above 63,
    /// which [`Self::cut_off`] cannot represent.
    #[openraft::macros::since(
        version = "0.10.3",
        change = "fail before starting nodes when node 0 is absent or an ID is above 63"
    )]
    #[tracing::instrument(level = "debug", skip_all)]
    pub async fn new_cluster(&mut self, config: Arc<Config>, voter_ids: BTreeSet<NodeId>) -> anyhow::Result<()> {
        anyhow::ensure!(
            voter_ids.contains(&BOOTSTRAP_NODE),
            "voter IDs {voter_ids:?} lack the bootstrap node {BOOTSTRAP_NODE}"
        );
        if let Some(id) = voter_ids.last().filter(|id| **id > MAX_NODE_ID) {
            anyhow::bail!("voter ID {id} is above {MAX_NODE_ID}, the largest ID the cut-off set holds");
        }

        let mut rafts = BTreeMap::new();

        for id in voter_ids.iter() {
            let log_store = LogStore::with_delays(self.append_delay, self.flush_delay);
            let log_store = log_store.with_apply_read_delay(self.apply_read_delay);
            let log_store = log_store.with_replication_read_delay(self.replication_read_delay);
            let log_store = log_store.with_delay_record(self.delays.clone());
            let log_store = match &self.profile {
                Some(profile) => log_store.with_profile(profile.clone(), *id),
                None => log_store,
            };
            let log_store = Arc::new(log_store);
            self.stores.lock().unwrap().insert(*id, log_store.clone());
            let sm = StateMachineStore::new().with_apply_io_delay(self.apply_io_delay);
            let sm = sm.with_apply_entry_delay(self.apply_entry_delay);
            let sm = sm.with_apply_background_io(self.apply_background_io);
            let sm = sm.with_delay_record(self.delays.clone());
            let sm = match &self.profile {
                Some(profile) => sm.with_profile(profile.clone(), *id),
                None => sm,
            };
            let sm = Arc::new(sm);
            self.machines.lock().unwrap().insert(*id, sm.clone());
            let mut network = self.clone();
            network.source = *id;
            let raft = Raft::new(*id, config.clone(), network, log_store, sm).await?;

            rafts.insert(*id, raft);
        }

        {
            let mut t = self.table.lock().unwrap();
            *t = rafts.clone();
        }

        tracing::info!("--- initializing single node cluster: {}", BOOTSTRAP_NODE);
        rafts.get_mut(&BOOTSTRAP_NODE).unwrap().initialize(voter_ids.clone()).await?;
        let log_index = 1; // log 0: initial membership log

        tracing::info!(log_index, "--- wait for init node to become leader");

        for (id, s) in rafts.iter_mut() {
            tracing::info!(log_index, "--- wait init log: {}, index: {}", id, log_index);
            s.wait(timeout()).applied_index(Some(log_index), "init").await?;
        }

        Ok(())
    }

    /// Install store observers at a state-machine command boundary, after previous reads and
    /// applies.
    #[cfg(feature = "apply-pipeline")]
    #[openraft::macros::since(version = "0.10.1")]
    pub async fn observe_apply_pipeline(
        &self,
        node: u64,
        observer: Arc<crate::apply_pipeline::Observer>,
    ) -> anyhow::Result<()> {
        let store = self.stores.lock().unwrap().get(&node).cloned();
        let store = store.ok_or_else(|| anyhow::anyhow!("unknown pipeline node {node}"))?;
        let raft = self.get_raft(node);
        let installed = raft
            .with_state_machine(move |machine| {
                Box::pin(async move {
                    if store.pipeline_observer.get().is_some() || machine.pipeline_observer.get().is_some() {
                        return Err("pipeline observer already installed");
                    }
                    let installed = store.pipeline_observer.set(observer.clone());
                    installed.map_err(|_| "read observer already installed")?;
                    let installed = machine.pipeline_observer.set(observer);
                    installed.map_err(|_| "apply observer already installed")
                })
            })
            .await?;
        installed.map_err(anyhow::Error::msg)
    }
}

impl Default for Router {
    fn default() -> Self {
        Self::new()
    }
}

impl RaftNetworkFactory<TypeConfig> for Router {
    type Network = Network;

    async fn new_client(&mut self, target: NodeId, _node: &()) -> Self::Network {
        Network {
            source: self.source,
            target,
            target_raft: self.table.lock().unwrap().get(&target).unwrap().clone(),
            delay: self.network_delay,
            request_link: self.link(self.source, target),
            response_link: self.link(target, self.source),
            capacity: self.profile.as_ref().map_or(PIPELINE_CAPACITY, |profile| profile.link_capacity),
            cut: self.cut.subscribe(),
            delays: self.delays.clone(),
        }
    }
}

#[openraft::macros::since(version = "0.10.1", change = "optional bounded serialized transport")]
pub struct Network {
    source: NodeId,
    target: NodeId,
    target_raft: BenchRaft,
    /// One-way delay of every AppendEntries request and response.
    delay: Duration,
    request_link: Option<Arc<WireLink>>,
    response_link: Option<Arc<WireLink>>,
    capacity: usize,
    /// The nodes cut off by [`Router::cut_off`].
    cut: watch::Receiver<u64>,
    /// Where the network delays record the time they took.
    delays: Arc<Delays>,
}

impl RaftNetworkV2<TypeConfig> for Network {
    type SnapshotData = SnapshotData;

    /// Pass the request stream to the target's `Raft::stream_append()`, like a streaming
    /// transport.
    ///
    /// The leader reads the log for request k+1 while request k is on the wire or being
    /// appended, and the follower handles requests as they arrive. Each request and each
    /// response arrives one network delay after it was sent, without waiting for the others in
    /// flight.
    fn stream_append<'s, S>(
        &'s mut self,
        input: S,
        _option: RPCOption,
    ) -> BoxFuture<
        's,
        Result<BoxStream<'s, Result<AppendResult<TypeConfig>, RPCError<TypeConfig>>>, RPCError<TypeConfig>>,
    >
    where
        S: Stream<Item = AppendEntriesRequest<TypeConfig>> + OptionalSend + Unpin + 'static,
    {
        if let Err(error) = self.check_cut() {
            return Box::pin(future::ready(Err(RPCError::Unreachable(error))));
        }
        if let (Some(request), Some(response)) = (&self.request_link, &self.response_link) {
            let request = request.clone();
            let response = response.clone();
            let target = self.target;
            let capacity = self.capacity;
            let (requests_tx, requests_rx) = tokio::sync::mpsc::channel(capacity);
            let (cancel_tx, mut cancel_rx) = tokio::sync::oneshot::channel::<()>();
            let error = Arc::new(Mutex::new(None));
            let producer_error = error.clone();
            let requests = input.map(move |item| {
                let request = request.clone();
                async move { request.transmit(item).await }
            });
            tokio::spawn(async move {
                let mut requests = Box::pin(requests.buffered(capacity));
                loop {
                    let result = tokio::select! {
                        _ = &mut cancel_rx => return,
                        result = requests.next() => result,
                    };
                    let Some(result) = result else {
                        return;
                    };
                    match result {
                        Ok(item) => {
                            let sent = tokio::select! {
                                _ = &mut cancel_rx => return,
                                sent = requests_tx.send(item) => sent,
                            };
                            if sent.is_err() {
                                return;
                            }
                        }
                        Err(error) => {
                            *producer_error.lock().unwrap() = Some(error);
                            return;
                        }
                    }
                }
            });
            let requests = stream::unfold(requests_rx, |mut rx| async move {
                let item = rx.recv().await?;
                Some((item, rx))
            });
            let requests = Box::pin(requests);
            let responses = self.target_raft.stream_append(requests).map(move |result| {
                let response = response.clone();
                async move {
                    let reply = result.map_err(|error| RPCError::Unreachable(unreachable(target, error)))?;
                    let reply = response
                        .transmit(WireAppend::from(reply))
                        .await
                        .map_err(|error| RPCError::Unreachable(unreachable(target, error)))?;
                    Ok(reply.into())
                }
            });
            let tail = stream::once(async move {
                drop(cancel_tx);
                let error = error.lock().unwrap().take();
                error.map(|error| Err(RPCError::Unreachable(unreachable(target, error))))
            });
            let tail = tail.filter_map(future::ready);
            let responses = responses.buffered(capacity).chain(tail);
            let responses: BoxStream<'s, _> = Box::pin(responses);
            return Box::pin(future::ready(Ok(responses)));
        }
        let link = (self.source, self.target);
        // A cut drops the requests on the wire and ends the follower's stream.
        let request_delay = LinkDelay::new(self.delay, LinkKind::Request, &self.delays);
        let requests = until_cut(delayed(input, request_delay), self.cut.clone(), link);
        let response_delay = LinkDelay::new(self.delay, LinkKind::Response, &self.delays);
        let responses = delayed(self.target_raft.stream_append(requests), response_delay);
        let target = self.target;
        let responses =
            responses.map(move |result| result.map_err(|fatal| RPCError::Unreachable(unreachable(target, fatal))));
        // A cut drops the responses on the wire, and the leader sees the stream fail at once.
        let responses = fail_on_cut(responses, self.cut.clone(), link);
        let responses: BoxStream<'s, _> = Box::pin(responses);
        Box::pin(future::ready(Ok(responses)))
    }

    /// Required by `RaftNetworkV2`, but Openraft calls it only from the default
    /// `stream_append()`, which [`Self::stream_append`] replaces, so replication never uses it.
    async fn append_entries(
        &mut self,
        rpc: AppendEntriesRequest<TypeConfig>,
        _option: RPCOption,
    ) -> Result<AppendResult<TypeConfig>, RPCError<TypeConfig>> {
        self.check_cut()?;
        let rpc = self.send(rpc).await?;
        let result = self
            .target_raft
            .append_entries(rpc)
            .await
            .map_err(|error| RPCError::Unreachable(self.unreachable(error)))?;
        let reply = self.receive(WireAppend::from(result)).await?;
        Ok(reply.into())
    }

    async fn full_snapshot(
        &mut self,
        vote: VoteOf<TypeConfig>,
        snapshot: SnapshotOf<TypeConfig, SnapshotData>,
        cancel: impl Future<Output = ReplicationClosed> + OptionalSend + 'static,
        _option: RPCOption,
    ) -> Result<SnapshotResponse<TypeConfig>, StreamingError<TypeConfig>> {
        self.check_cut()?;
        let cut_off = wait_for_cut(self.cut.clone(), (self.source, self.target));
        let transfer = async {
            let data = snapshot_bytes(snapshot.snapshot);
            let request = (vote, snapshot.meta, data);
            let (vote, meta, data) = self.send(request).await?;
            let snapshot = SnapshotOf::<TypeConfig, SnapshotData> {
                meta,
                snapshot: snapshot_data(data),
            };
            let resp = self.target_raft.install_full_snapshot(vote, snapshot).await.map_err(|e| self.unreachable(e))?;
            Ok(self.receive(resp).await?)
        };
        tokio::pin!(cancel);
        tokio::select! {
            closed = &mut cancel => Err(StreamingError::Closed(closed)),
            _ = cut_off => Err(StreamingError::Unreachable(self.cut_error())),
            result = transfer => result,
        }
    }

    async fn vote(
        &mut self,
        rpc: VoteRequest<TypeConfig>,
        _option: RPCOption,
    ) -> Result<VoteResponse<TypeConfig>, RPCError<TypeConfig>> {
        self.check_cut()?;
        let rpc = self.send(rpc).await?;
        let resp = self.target_raft.vote(rpc).await.map_err(|e| self.unreachable(e))?;
        self.receive(resp).await
    }

    async fn pre_vote(
        &mut self,
        rpc: VoteRequest<TypeConfig>,
        _option: RPCOption,
    ) -> Result<VoteResponse<TypeConfig>, RPCError<TypeConfig>> {
        self.check_cut()?;
        let rpc = self.send(rpc).await?;
        let resp = self.target_raft.pre_vote(rpc).await.map_err(|e| self.unreachable(e))?;
        self.receive(resp).await
    }

    async fn transfer_leader(
        &mut self,
        req: TransferLeaderRequest<TypeConfig>,
        _option: RPCOption,
    ) -> Result<TransferLeaderResponse<TypeConfig>, RPCError<TypeConfig>> {
        self.check_cut()?;
        let req = self.send(req).await?;
        let resp = self.target_raft.handle_transfer_leader(req).await.map_err(|e| self.unreachable(e))?;
        self.receive(resp).await
    }
}

impl Network {
    /// Fail an RPC between two nodes when [`Router::cut_off`] has cut one of them off.
    fn check_cut(&self) -> Result<(), Unreachable<TypeConfig>> {
        if is_cut(*self.cut.borrow(), (self.source, self.target)) {
            return Err(self.cut_error());
        }
        Ok(())
    }

    fn cut_error(&self) -> Unreachable<TypeConfig> {
        cut_error((self.source, self.target))
    }

    async fn send<T>(&self, value: T) -> Result<T, RPCError<TypeConfig>>
    where T: serde::Serialize + serde::de::DeserializeOwned {
        let Some(link) = &self.request_link else {
            let delayed = self.delays.wait(DelayKind::NetworkRequest, self.delay).await;
            delayed.map_err(|error| RPCError::Unreachable(self.unreachable(error)))?;
            return Ok(value);
        };
        link.transmit(value).await.map_err(|error| RPCError::Unreachable(self.unreachable(error)))
    }

    async fn receive<T>(&self, value: T) -> Result<T, RPCError<TypeConfig>>
    where T: serde::Serialize + serde::de::DeserializeOwned {
        let Some(link) = &self.response_link else {
            let delayed = self.delays.wait(DelayKind::NetworkResponse, self.delay).await;
            delayed.map_err(|error| RPCError::Unreachable(self.unreachable(error)))?;
            return Ok(value);
        };
        link.transmit(value).await.map_err(|error| RPCError::Unreachable(self.unreachable(error)))
    }

    /// The target returns an error only after a fatal error stopped it: report it as unreachable.
    fn unreachable<E>(&self, error: E) -> Unreachable<TypeConfig>
    where E: fmt::Display {
        unreachable(self.target, error)
    }
}

fn unreachable<E>(target: NodeId, error: E) -> Unreachable<TypeConfig>
where E: fmt::Display {
    Unreachable::from_string(format!("target={}: {}", target, error))
}

/// The bit of `node` in the cut-off set of [`Router::cut_off`].
fn cut_bit(node: NodeId) -> u64 {
    assert!(
        node <= MAX_NODE_ID,
        "node {node} cannot be cut off: only nodes 0 to 63 can"
    );
    1 << node
}

/// Whether the link between the two nodes of `link` crosses a cut, as when one of them is cut off.
fn is_cut(cut: u64, link: (NodeId, NodeId)) -> bool {
    let (source, target) = link;
    cut & (cut_bit(source) | cut_bit(target)) != 0
}

fn cut_error(link: (NodeId, NodeId)) -> Unreachable<TypeConfig> {
    let (source, target) = link;
    unreachable(target, format!("the link {source}->{target} is cut"))
}

/// Return once `link` crosses a cut.
async fn wait_for_cut(mut cut: watch::Receiver<u64>, link: (NodeId, NodeId)) {
    // The returned `Ref` must not live across the await below.
    let cut_off = cut.wait_for(|cut| is_cut(*cut, link)).await.is_ok();
    if !cut_off {
        // The router is gone, and no cut can come.
        future::pending::<()>().await;
    }
}

/// Yield the items of `input` until `link` crosses a cut, then end: the items still on the wire
/// are lost.
fn until_cut<T>(
    input: impl Stream<Item = T> + Send + 'static,
    cut: watch::Receiver<u64>,
    link: (NodeId, NodeId),
) -> BoxStream<'static, T>
where
    T: Send + 'static,
{
    Box::pin(input.take_until(wait_for_cut(cut, link)))
}

/// Yield the responses of `responses` until `link` crosses a cut, then fail with
/// [`Unreachable`] and end, as a transport does when its connection drops.
fn fail_on_cut<T>(
    responses: impl Stream<Item = Result<T, RPCError<TypeConfig>>> + Send + 'static,
    cut: watch::Receiver<u64>,
    link: (NodeId, NodeId),
) -> BoxStream<'static, Result<T, RPCError<TypeConfig>>>
where
    T: Send + 'static,
{
    let responses: BoxStream<'static, _> = Box::pin(responses);
    let cut_off: BoxFuture<'static, ()> = Box::pin(wait_for_cut(cut, link));
    let state = Some((responses, cut_off));
    let output = stream::unfold(state, move |state| async move {
        let (mut responses, mut cut_off) = state?;
        tokio::select! {
            biased;
            _ = &mut cut_off => Some((Err(RPCError::Unreachable(cut_error(link))), None)),
            response = responses.next() => {
                let response = response?;
                Some((response, Some((responses, cut_off))))
            }
        }
    });
    Box::pin(output)
}

/// The delay of one direction of a streaming link, and where it records the time it took.
struct LinkDelay {
    delay: Duration,
    kind: LinkKind,
    delays: Arc<Delays>,
}

impl LinkDelay {
    fn new(delay: Duration, kind: LinkKind, delays: &Arc<Delays>) -> Self {
        Self {
            delay,
            kind,
            delays: delays.clone(),
        }
    }

    fn wait_kind(&self) -> DelayKind {
        match self.kind {
            LinkKind::Request => DelayKind::NetworkRequest,
            LinkKind::Response => DelayKind::NetworkResponse,
        }
    }
}

/// Deliver every item of `input` `delay` after `input` yields it, like one direction of a
/// network link with that latency.
///
/// A spawned task pulls `input` as soon as the link has room, up to [`PIPELINE_CAPACITY`] items
/// in flight, so an item does not wait for the delivery of the items before it. Dropping the
/// output stops the task, which drops `input`, also while `input` has no item to yield.
///
/// The blocking wait for each item's remaining delay is recorded as a network delay, and the time
/// from taking each item from `input` until yielding it as a link delay.
fn delayed<T>(input: impl Stream<Item = T> + Send + 'static, link: LinkDelay) -> BoxStream<'static, T>
where T: Send + 'static {
    let delay = link.delay;
    if delay.is_zero() {
        return Box::pin(input);
    }

    let (tx, rx) = tokio::sync::mpsc::channel(PIPELINE_CAPACITY);
    tokio::spawn(async move {
        let mut input = std::pin::pin!(input);
        loop {
            let item = tokio::select! {
                biased;
                _ = tx.closed() => return,
                item = input.next() => item,
            };
            let Some(item) = item else {
                return;
            };
            let taken = std::time::Instant::now();
            // Wait for room before stamping, so a full link does not shorten the delay.
            let Ok(permit) = tx.reserve().await else {
                return;
            };
            permit.send((tokio::time::Instant::now() + delay, taken, item));
        }
    });

    let output = stream::unfold((rx, link), |(mut rx, link)| async move {
        let (deliver_at, taken, item) = rx.recv().await?;
        let remaining = deliver_at.saturating_duration_since(tokio::time::Instant::now());
        // The wait fails only when the runtime is shutting down; end the link then.
        link.delays.wait(link.wait_kind(), remaining).await.ok()?;
        link.delays.record_link(link.kind, taken, remaining.is_zero());
        Some((item, (rx, link)))
    });
    Box::pin(output)
}

fn timeout() -> Option<Duration> {
    Some(Duration::from_millis(5_000))
}

#[cfg(test)]
mod tests {
    use std::task::Poll;

    use futures::FutureExt;
    use openraft::async_runtime::WatchReceiver;
    use tokio::time::Instant;

    use super::*;
    use crate::store::ClientRequest;

    /// A cut-off follower receives nothing, the other two nodes keep committing, and after the
    /// reconnection the follower catches up under the same leader.
    #[tokio::test(flavor = "multi_thread", worker_threads = 4)]
    async fn a_cut_off_follower_catches_up_after_it_is_reconnected() -> anyhow::Result<()> {
        let config = Config {
            enable_pre_vote: Some(true),
            ..Config::default()
        };
        let mut router = Router::new();
        router.new_cluster(Arc::new(config.validate()?), BTreeSet::from([0, 1, 2])).await?;
        let leader = router.get_raft(0);
        let follower = router.get_raft(2);

        router.cut_off(2);
        let mut last = None;
        for _ in 0..100 {
            let response = leader.client_write(ClientRequest::default()).await?;
            last = Some(response.log_id.index());
        }
        let follower_log = follower.metrics().borrow_watched().last_log_index;
        assert!(follower_log < last, "a cut-off follower received {follower_log:?}");

        router.reconnect(2);
        follower.wait(timeout()).applied_index_at_least(last, "the follower catches up").await?;
        assert_eq!(Some(0), follower.metrics().borrow_watched().current_leader);
        assert_eq!(Some(0), leader.metrics().borrow_watched().current_leader);

        for raft in [leader, router.get_raft(1), follower] {
            raft.shutdown().await?;
        }
        Ok(())
    }

    /// The link takes in all three items before it releases the first, and once the last
    /// item's delay has passed, the second and third leave without a delay of their own.
    ///
    /// Signals from the input, not bounds on the wall time, show this, so a slow executor does
    /// not fail the test.
    #[tokio::test]
    async fn delayed_items_in_flight_do_not_wait_for_each_other() {
        let delay = Duration::from_millis(50);
        let admitted = Arc::new(Mutex::new(Vec::new()));
        let drained = Arc::new(Mutex::new(None));
        let input = {
            let admitted = admitted.clone();
            let drained = drained.clone();
            stream::iter([1, 2, 3])
                .inspect(move |item| admitted.lock().unwrap().push((*item, Instant::now())))
                .chain(stream::poll_fn(move |_| {
                    // The link polls for a fourth item only after it stamped the third.
                    *drained.lock().unwrap() = Some(Instant::now());
                    Poll::Ready(None)
                }))
        };
        let mut output = delayed(input, LinkDelay::new(delay, LinkKind::Request, &Arc::default()));
        let mut released = Vec::new();

        tracing::info!(
            ?delay,
            "--- the first item leaves only after the link has taken in all three"
        );
        {
            let item = output.next().await;
            released.push((item, Instant::now()));
            let admitted = admitted.lock().unwrap();
            assert!(
                drained.lock().unwrap().is_some(),
                "the first item left before the link took in the rest: {admitted:?}"
            );
        }

        let deadline = drained.lock().unwrap().unwrap() + delay;
        tracing::info!(
            ?deadline,
            "--- after the last deadline, the other items leave without waiting"
        );
        {
            while Instant::now() < deadline {
                tokio::time::sleep_until(deadline).await;
            }
            for _ in 0..2 {
                let item = output.next().now_or_never();
                let item = item.expect("an item waited for its own delay after the one before it");
                released.push((item, Instant::now()));
            }
            assert_eq!(None, output.next().await);
        }

        tracing::info!(?delay, "--- the link keeps the order and holds each item for the delay");
        {
            let admitted = admitted.lock().unwrap();
            let items: Vec<_> = released.iter().map(|(item, _)| *item).collect();
            assert_eq!(vec![Some(1), Some(2), Some(3)], items);
            for ((item, admitted_at), (_, released_at)) in admitted.iter().zip(&released) {
                let held = *released_at - *admitted_at;
                assert!(held >= delay, "item {item} left the link after {held:?}");
            }
        }
    }

    /// A voter set without node 0 or with an ID above 63 fails before any node starts, and
    /// noncontiguous IDs from 0 to 63 form a cluster.
    #[tokio::test]
    async fn new_cluster_rejects_unsupported_voter_ids_before_starting_nodes() -> anyhow::Result<()> {
        let config = Config {
            enable_tick: false,
            enable_heartbeat: false,
            enable_elect: false,
            ..Config::default()
        };
        let config = Arc::new(config.validate()?);

        let unsupported = [
            (BTreeSet::new(), "lack the bootstrap node 0"),
            (BTreeSet::from([1, 2]), "lack the bootstrap node 0"),
            (BTreeSet::from([0, 64]), "voter ID 64 is above 63"),
        ];
        for (voter_ids, reason) in unsupported {
            tracing::info!(
                ?voter_ids,
                "--- an unsupported voter set fails and leaves the router empty"
            );
            {
                let mut router = Router::new();
                let error = router.new_cluster(config.clone(), voter_ids.clone()).await.unwrap_err();
                assert!(error.to_string().contains(reason), "{voter_ids:?}: {error}");
                assert!(router.table.lock().unwrap().is_empty());
                assert!(router.stores.lock().unwrap().is_empty());
                assert!(router.machines.lock().unwrap().is_empty());
            }
        }

        let voter_ids = BTreeSet::from([0, 5, 63]);
        tracing::info!(
            ?voter_ids,
            "--- noncontiguous IDs up to 63 form a cluster, and each can be cut off"
        );
        {
            let mut router = Router::new();
            router.new_cluster(config, voter_ids.clone()).await?;
            let started: BTreeSet<_> = router.table.lock().unwrap().keys().copied().collect();
            assert_eq!(voter_ids, started);
            for id in voter_ids.iter().copied() {
                router.cut_off(id);
                router.reconnect(id);
            }
            for id in voter_ids {
                router.get_raft(id).shutdown().await?;
            }
        }
        Ok(())
    }
}

#[cfg(test)]
mod cancellation_tests {
    use std::pin::Pin;
    use std::sync::atomic::AtomicBool;
    use std::sync::atomic::Ordering;
    use std::task::Context;
    use std::task::Poll;

    use openraft::async_runtime::WatchReceiver;

    use super::*;

    struct Input {
        request: Option<AppendEntriesRequest<TypeConfig>>,
        dropped: Arc<AtomicBool>,
    }

    impl Stream for Input {
        type Item = AppendEntriesRequest<TypeConfig>;

        fn poll_next(mut self: Pin<&mut Self>, _: &mut Context<'_>) -> Poll<Option<Self::Item>> {
            let Some(request) = self.request.take() else {
                return Poll::Pending;
            };
            Poll::Ready(Some(request))
        }
    }

    impl Drop for Input {
        fn drop(&mut self) {
            self.dropped.store(true, Ordering::SeqCst);
        }
    }

    #[tokio::test]
    async fn dropping_output_cancels_a_producer_waiting_on_the_link() -> anyhow::Result<()> {
        let profile = Profile {
            profile: true,
            serialized_transport: true,
            ..Profile::default()
        };
        let mut router = Router::new().with_profile(profile);
        let config = Config {
            enable_tick: false,
            enable_heartbeat: false,
            enable_elect: false,
            ..Config::default()
        };
        router.new_cluster(Arc::new(config), BTreeSet::from([0])).await?;
        let mut network = router.new_client(0, &()).await;
        let profile = router.profile.as_ref().unwrap().clone();
        let link = Arc::new(WireLink::new(profile, Duration::from_secs(30), 0, 0));
        network.request_link = Some(link.clone());
        let dropped = Arc::new(AtomicBool::new(false));
        let request = AppendEntriesRequest {
            vote: openraft::impls::Vote::new_committed(1, 0),
            prev_log_id: None,
            entries: vec![],
            leader_commit: None,
        };
        let input = Input {
            request: Some(request),
            dropped: dropped.clone(),
        };
        let output = network.stream_append(input, RPCOption::new(Duration::from_secs(30))).await?;
        tokio::time::timeout(Duration::from_secs(1), async {
            while link.report()["messages"] == 0 {
                tokio::task::yield_now().await;
            }
        })
        .await?;
        drop(output);
        tokio::time::timeout(Duration::from_secs(1), async {
            while !dropped.load(Ordering::SeqCst) {
                tokio::task::yield_now().await;
            }
        })
        .await?;
        let report = link.report();
        assert_eq!(0, report["current_encoded_buffer_bytes"]);
        router.get_raft(0).shutdown().await?;
        Ok(())
    }

    /// Dropping the output of a delayed link drops its input, also while the input has no item.
    #[tokio::test]
    async fn dropping_delayed_output_drops_an_idle_input() -> anyhow::Result<()> {
        let dropped = Arc::new(AtomicBool::new(false));
        let request = AppendEntriesRequest {
            vote: openraft::impls::Vote::new_committed(1, 0),
            prev_log_id: None,
            entries: vec![],
            leader_commit: None,
        };
        let input = Input {
            request: Some(request),
            dropped: dropped.clone(),
        };
        let link = LinkDelay::new(Duration::from_millis(10), LinkKind::Request, &Arc::default());
        let mut output = delayed(input, link);

        tracing::info!("--- deliver the only item: the producer then waits on the idle input");
        {
            let item = tokio::time::timeout(Duration::from_secs(1), output.next()).await?;
            assert!(item.is_some(), "the link ended before its first item");
            assert!(!dropped.load(Ordering::SeqCst));
        }

        tracing::info!("--- drop the output: the producer must drop the input without another item");
        {
            drop(output);
            tokio::time::timeout(Duration::from_secs(1), async {
                while !dropped.load(Ordering::SeqCst) {
                    tokio::task::yield_now().await;
                }
            })
            .await?;
        }
        Ok(())
    }

    /// Dropping the responses of the delayed `stream_append()` drops the follower's stream, which
    /// drops the idle request stream, through both delayed links.
    #[tokio::test]
    async fn dropping_delayed_responses_drops_an_idle_request_stream() -> anyhow::Result<()> {
        let config = Config {
            enable_tick: false,
            enable_heartbeat: false,
            enable_elect: false,
            ..Config::default()
        };
        let mut router = Router::with_delays(Duration::ZERO, Duration::ZERO, Duration::from_millis(10));
        router.new_cluster(Arc::new(config.validate()?), BTreeSet::from([0, 1])).await?;
        let vote = router.get_raft(0).metrics().borrow_watched().vote;
        let mut network = router.new_client(1, &()).await;
        let dropped = Arc::new(AtomicBool::new(false));
        let request = AppendEntriesRequest {
            vote,
            prev_log_id: None,
            entries: vec![],
            leader_commit: None,
        };
        let input = Input {
            request: Some(request),
            dropped: dropped.clone(),
        };
        let mut output = network.stream_append(input, RPCOption::new(Duration::from_secs(30))).await?;

        tracing::info!("--- receive the only response: both links' producers then wait on idle input");
        {
            let response = tokio::time::timeout(Duration::from_secs(1), output.next()).await?;
            assert!(matches!(response, Some(Ok(Ok(_)))), "{response:?}");
            assert!(!dropped.load(Ordering::SeqCst));
        }

        tracing::info!("--- drop the responses: the request stream must be dropped without another item");
        {
            drop(output);
            tokio::time::timeout(Duration::from_secs(1), async {
                while !dropped.load(Ordering::SeqCst) {
                    tokio::task::yield_now().await;
                }
            })
            .await?;
        }

        for id in [0, 1] {
            router.get_raft(id).shutdown().await?;
        }
        Ok(())
    }
}
