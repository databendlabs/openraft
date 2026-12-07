use std::collections::BTreeMap;
use std::collections::BTreeSet;
use std::sync::Arc;
use std::sync::Mutex;
use std::sync::atomic::AtomicU64;
use std::sync::atomic::Ordering;
use std::time::Duration;

use anyhow::Result;
use openraft::Config;
use openraft::Raft;
use openraft::RaftTypeConfig;
use openraft::SnapshotPolicy;
use openraft::StorageError;
use openraft::alias::EntryOf;
use openraft::entry::RaftEntry;
use openraft::errors::Fatal;
use openraft::errors::RPCError;
use openraft::network::RPCOption;
use openraft::network::RaftNetworkFactory;
use openraft::network::v2::RaftNetworkV2;
use openraft::raft::VoteRequest;
use openraft::raft::VoteResponse;
use openraft::storage::RaftLogStorageExt;
use openraft::testing::log_id;

use crate::fixtures::custom_membership::log_store::LogStore;
use crate::fixtures::custom_membership::network::ClientRecord;
use crate::fixtures::custom_membership::network::Network;
use crate::fixtures::custom_membership::network::PreVoteRecord;
use crate::fixtures::custom_membership::network::Router;
use crate::fixtures::custom_membership::state_machine::StateMachine;
use crate::fixtures::events::Events;
use crate::fixtures::harness::record_network_delay;
use crate::fixtures::network_delay::configured_network_send_delay;

/// A type config that [`TestCluster`] can run.
pub trait TestConfig
where Self: RaftTypeConfig<NodeId = u64, Term = u64, R = ()>
{
}

impl<C> TestConfig for C where C: RaftTypeConfig<NodeId = u64, Term = u64, R = ()> {}

pub type TestRaft<C> = Raft<C, StateMachine<C>>;

/// A config that leaves the cluster idle until the test campaigns.
pub fn cluster_config(snapshot_policy: SnapshotPolicy) -> Config {
    Config {
        enable_tick: false,
        enable_elect: false,
        snapshot_policy,
        ..Default::default()
    }
}

/// Nodes of one membership, connected through one router.
pub struct TestCluster<C>
where C: TestConfig
{
    router: Arc<Mutex<Router<C>>>,
    state_machines: BTreeMap<u64, StateMachine<C>>,
}

impl<C> TestCluster<C>
where
    C: TestConfig,
    EntryOf<C>: Clone,
{
    /// Starts one node per id in `node_ids` with `config`.
    ///
    /// Each node holds only `membership`, at log index 0, and no vote, so no node leads until the
    /// test triggers an election. `config` is validated and kept as given.
    ///
    /// The fixture does not support snapshots. Use [`SnapshotPolicy::Never`] and do not trigger
    /// snapshots manually.
    pub async fn start(
        config: Config,
        node_ids: impl IntoIterator<Item = u64>,
        membership: C::Membership,
    ) -> Result<Self>
    where
        StorageError<C>: Send + Sync,
        Fatal<C>: Send + Sync,
    {
        let config = config.validate()?;
        anyhow::ensure!(
            config.snapshot_policy == SnapshotPolicy::Never,
            "custom-membership clusters do not support snapshots; set snapshot_policy to SnapshotPolicy::Never"
        );
        let config = Arc::new(config);
        let delay_ms = configured_network_send_delay(0);
        let send_delay = Arc::new(AtomicU64::new(delay_ms));
        record_network_delay(&send_delay);
        let router = Arc::new(Mutex::new(Router {
            nodes: BTreeMap::new(),
            cut_links: BTreeSet::new(),
            send_delay,
            clients: Vec::new(),
            closed_endpoints: Vec::new(),
            pre_vote_responses: Events::default(),
        }));
        let mut state_machines = BTreeMap::new();

        for node_id in node_ids {
            let mut log_store = LogStore::<C>::default();
            let initial_log_id = log_id::<C>(0, 0, 0);
            let membership_entry = EntryOf::<C>::new_membership(initial_log_id, membership.clone());
            log_store.blocking_append([membership_entry]).await?;

            let state_machine = StateMachine::<C>::default();
            let network = Network {
                source: node_id,
                router: router.clone(),
            };
            let raft = Raft::new(node_id, config.clone(), network, log_store, state_machine.clone()).await?;

            let mut locked_router = router.lock().unwrap();
            locked_router.nodes.insert(node_id, raft);
            drop(locked_router);

            state_machines.insert(node_id, state_machine);
        }

        Ok(Self { router, state_machines })
    }

    pub fn raft(&self, node_id: u64) -> TestRaft<C> {
        let router = self.router.lock().unwrap();
        router.nodes[&node_id].clone()
    }

    /// Set the delay before each RPC, in milliseconds.
    ///
    /// The value replaces the delay read from `OPENRAFT_NETWORK_SEND_DELAY` at start.
    pub fn network_send_delay(&self, ms: u64) {
        tracing::info!(send_delay_ms = ms, "router network delay changed");
        let router = self.router.lock().unwrap();
        router.send_delay.store(ms, Ordering::Relaxed);
    }

    /// Deliver one vote RPC from `source` to `target` through this cluster's network.
    pub async fn send_vote(
        &self,
        source: u64,
        target: u64,
        request: VoteRequest<C>,
    ) -> Result<VoteResponse<C>, RPCError<C>>
    where
        C::Node: Default,
    {
        let mut network = Network {
            source,
            router: self.router.clone(),
        };
        let mut connection = network.new_client(target, &C::Node::default()).await;
        let option = RPCOption::new(Duration::from_secs(1));
        connection.vote(request, option).await
    }

    /// Every network client that a node created so far, in creation order.
    pub fn clients(&self) -> Vec<ClientRecord<C>> {
        let router = self.router.lock().unwrap();
        router.clients.clone()
    }

    /// Every Pre-Vote response that a node received through this cluster's network, in arrival
    /// order. A Pre-Vote that fails before it reaches its target records nothing.
    pub fn pre_vote_responses(&self) -> Events<PreVoteRecord<C>> {
        let router = self.router.lock().unwrap();
        router.pre_vote_responses.clone()
    }

    /// Fails every RPC through a client created for `target` at `node`, as an address that no
    /// longer accepts connections. Clients created for `target` at another node still deliver.
    pub fn close_endpoint(&self, target: u64, node: C::Node) {
        let mut router = self.router.lock().unwrap();
        router.closed_endpoints.push((target, node));
    }

    /// Fails every RPC between the two nodes of each link in `links`, and delivers all others.
    pub fn cut_links(&self, links: BTreeSet<(u64, u64)>) {
        let mut router = self.router.lock().unwrap();
        router.cut_links = links;
    }

    pub fn applied(&self, node_id: u64) -> Vec<EntryOf<C>> {
        self.state_machines[&node_id].applied()
    }
}
