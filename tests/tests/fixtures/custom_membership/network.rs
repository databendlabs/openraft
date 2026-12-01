use std::collections::BTreeMap;
use std::collections::BTreeSet;
use std::future::Future;
use std::sync::Arc;
use std::sync::Mutex;
use std::sync::atomic::AtomicU64;
use std::sync::atomic::Ordering;

use openraft::OptionalSend;
use openraft::RaftNetworkFactory;
use openraft::RaftTypeConfig;
use openraft::alias::SnapshotOf;
use openraft::alias::VoteOf;
use openraft::errors::RPCError;
use openraft::errors::ReplicationClosed;
use openraft::errors::StreamingError;
use openraft::errors::Unreachable;
use openraft::network::RPCOption;
use openraft::network::v2::RaftNetworkV2;
use openraft::raft::AppendEntriesRequest;
use openraft::raft::AppendResult;
use openraft::raft::SnapshotResponse;
use openraft::raft::TransferLeaderRequest;
use openraft::raft::TransferLeaderResponse;
use openraft::raft::VoteRequest;
use openraft::raft::VoteResponse;

use crate::fixtures::custom_membership::test_cluster::TestConfig;
use crate::fixtures::custom_membership::test_cluster::TestRaft;
use crate::fixtures::events::Events;
use crate::fixtures::network_delay::apply_send_delay;

/// One network client that a node created: `(source, target, factory method, target node)`.
///
/// The factory method is `"new_client"` or `"new_heartbeat_client"`.
pub type ClientRecord<C> = (u64, u64, &'static str, <C as RaftTypeConfig>::Node);

/// One Pre-Vote response that a node received: `(source, target, response)`.
pub type PreVoteRecord<C> = (u64, u64, VoteResponse<C>);

/// Delivers RPCs among the nodes of one test, except between the two nodes of a cut link, and
/// through a closed endpoint.
pub struct Router<C>
where C: TestConfig
{
    pub(super) nodes: BTreeMap<u64, TestRaft<C>>,
    pub(super) cut_links: BTreeSet<(u64, u64)>,
    pub(super) send_delay: Arc<AtomicU64>,

    /// Every client that a node created, in creation order.
    pub(super) clients: Vec<ClientRecord<C>>,

    /// `(target, node)` pairs whose clients fail every RPC, as an address that no longer accepts
    /// connections.
    pub(super) closed_endpoints: Vec<(u64, C::Node)>,

    /// Every Pre-Vote response that the router delivered back to its requester, in arrival order.
    pub(super) pre_vote_responses: Events<PreVoteRecord<C>>,
}

/// The network that node `source` sends its RPCs through.
pub struct Network<C>
where C: TestConfig
{
    pub(super) source: u64,
    pub(super) router: Arc<Mutex<Router<C>>>,
}

impl<C> Network<C>
where C: TestConfig
{
    /// Creates a connection to `target` at `node`, and records it as created by `method`.
    fn connect(&self, target: u64, node: &C::Node, method: &'static str) -> Connection<C> {
        let mut router = self.router.lock().unwrap();
        router.clients.push((self.source, target, method, node.clone()));
        Connection {
            source: self.source,
            target,
            node: node.clone(),
            router: self.router.clone(),
        }
    }
}

impl<C> RaftNetworkFactory<C> for Network<C>
where C: TestConfig
{
    type Network = Connection<C>;

    async fn new_client(&mut self, target: u64, node: &C::Node) -> Self::Network {
        self.connect(target, node, "new_client")
    }

    async fn new_heartbeat_client(&mut self, target: u64, node: &C::Node) -> Self::Network {
        self.connect(target, node, "new_heartbeat_client")
    }
}

pub struct Connection<C>
where C: TestConfig
{
    source: u64,
    target: u64,
    /// The node metadata that this connection was created from, such as an address.
    node: C::Node,
    router: Arc<Mutex<Router<C>>>,
}

impl<C> Connection<C>
where C: TestConfig
{
    /// Returns the target node, or `Unreachable` if the link to it is cut or this connection's
    /// endpoint is closed.
    fn target(&self) -> Result<TestRaft<C>, RPCError<C>> {
        let router = self.router.lock().unwrap();
        let is_closed =
            router.closed_endpoints.iter().any(|(target, node)| *target == self.target && *node == self.node);
        if is_closed {
            let message = format!("endpoint {:?} of node {} is closed", self.node, self.target);
            return Err(RPCError::Unreachable(Unreachable::from_string(message)));
        }

        let link = (self.source, self.target);
        let reversed = (self.target, self.source);
        let is_cut = router.cut_links.contains(&link) || router.cut_links.contains(&reversed);
        if is_cut {
            let error = Unreachable::from_string(format!("link {}-{} is cut", self.source, self.target));
            return Err(RPCError::Unreachable(error));
        }

        let Some(raft) = router.nodes.get(&self.target) else {
            let error = Unreachable::from_string(format!("node {} is not running", self.target));
            return Err(RPCError::Unreachable(error));
        };
        Ok(raft.clone())
    }

    async fn delay_send(&self) {
        let delay_ms = {
            let router = self.router.lock().unwrap();
            router.send_delay.load(Ordering::Relaxed)
        };
        apply_send_delay::<C>(delay_ms).await;
    }
}

impl<C> RaftNetworkV2<C> for Connection<C>
where C: TestConfig
{
    type SnapshotData = ();

    async fn append_entries(
        &mut self,
        request: AppendEntriesRequest<C>,
        _option: RPCOption,
    ) -> Result<AppendResult<C>, RPCError<C>> {
        self.delay_send().await;
        let target = self.target()?;
        let response = target.append_entries(request).await;
        response.map_err(|error| RPCError::Unreachable(Unreachable::new(&error)))
    }

    async fn vote(&mut self, request: VoteRequest<C>, _option: RPCOption) -> Result<VoteResponse<C>, RPCError<C>> {
        self.delay_send().await;
        let target = self.target()?;
        let response = target.vote(request).await;
        response.map_err(|error| RPCError::Unreachable(Unreachable::new(&error)))
    }

    async fn pre_vote(&mut self, request: VoteRequest<C>, _option: RPCOption) -> Result<VoteResponse<C>, RPCError<C>> {
        self.delay_send().await;
        let target = self.target()?;
        let response = target.pre_vote(request).await;
        let response = response.map_err(|error| RPCError::Unreachable(Unreachable::new(&error)))?;

        let responses = {
            let router = self.router.lock().unwrap();
            router.pre_vote_responses.clone()
        };
        responses.push((self.source, self.target, response.clone()));
        Ok(response)
    }

    async fn transfer_leader(
        &mut self,
        request: TransferLeaderRequest<C>,
        _option: RPCOption,
    ) -> Result<TransferLeaderResponse<C>, RPCError<C>> {
        self.delay_send().await;
        let target = self.target()?;
        let response = target.handle_transfer_leader(request).await;
        response.map_err(|error| RPCError::Unreachable(Unreachable::new(&error)))
    }

    async fn full_snapshot(
        &mut self,
        _vote: VoteOf<C>,
        _snapshot: SnapshotOf<C, ()>,
        _cancel: impl Future<Output = ReplicationClosed> + OptionalSend + 'static,
        _option: RPCOption,
    ) -> Result<SnapshotResponse<C>, StreamingError<C>> {
        self.delay_send().await;
        unimplemented!("the test sends no snapshot")
    }
}
