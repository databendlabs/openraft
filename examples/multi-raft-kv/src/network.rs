use std::future::Future;

use openraft::OptionalSend;
use openraft::alias::SnapshotOf;
use openraft::async_runtime::Select2;
use openraft::error::RPCError;
use openraft::error::ReplicationClosed;
use openraft::error::StreamingError;
use openraft::network::Backoff;
use openraft::network::RPCOption;
use openraft::network::RaftNetworkFactory;
use openraft::raft::AppendEntriesRequest;
use openraft::raft::AppendResult;
use openraft::raft::SnapshotResponse;
use openraft::raft::TransferLeaderRequest;
use openraft::raft::TransferLeaderResponse;
use openraft::raft::VoteRequest;
use openraft::raft::VoteResponse;
use openraft::type_config::TypeConfigExt;
use openraft_multi::GroupNetworkAdapter;
use openraft_multi::GroupNetworkFactory;
use openraft_multi::GroupRouter;

use crate::GroupId;
use crate::NodeId;
use crate::TypeConfig;
use crate::append_batcher::AppendBatcher;
use crate::append_reply::AppendReply;
use crate::router::Router;
use crate::typ;

/// The network that all groups of one node send through.
///
/// AppendEntries requests without entries, mostly heartbeats, go through the node's
/// [`AppendBatcher`], and every other request goes through the [`Router`] on its own.
#[derive(Clone)]
pub struct NodeNetwork {
    router: Router,
    batcher: AppendBatcher,
}

impl NodeNetwork {
    pub fn new(router: Router, batcher: AppendBatcher) -> Self {
        Self { router, batcher }
    }
}

impl GroupRouter<TypeConfig, GroupId> for NodeNetwork {
    type SnapshotData = typ::SnapshotData;

    async fn append_entries(
        &self,
        target: NodeId,
        group_id: GroupId,
        rpc: AppendEntriesRequest<TypeConfig>,
        _option: RPCOption,
    ) -> Result<AppendResult<TypeConfig>, RPCError<TypeConfig>> {
        let reply: AppendReply<TypeConfig> = if rpc.entries.is_empty() {
            self.batcher.append(target, group_id, rpc).await
        } else {
            self.router.send(target, &group_id, "/raft/append", rpc).await
        }
        .map_err(RPCError::Unreachable)?;
        Ok(AppendResult::from(reply))
    }

    async fn vote(
        &self,
        target: NodeId,
        group_id: GroupId,
        rpc: VoteRequest<TypeConfig>,
        _option: RPCOption,
    ) -> Result<VoteResponse<TypeConfig>, RPCError<TypeConfig>> {
        self.router.send(target, &group_id, "/raft/vote", rpc).await.map_err(RPCError::Unreachable)
    }

    async fn pre_vote(
        &self,
        target: NodeId,
        group_id: GroupId,
        rpc: VoteRequest<TypeConfig>,
        _option: RPCOption,
    ) -> Result<VoteResponse<TypeConfig>, RPCError<TypeConfig>> {
        self.router.send(target, &group_id, "/raft/pre-vote", rpc).await.map_err(RPCError::Unreachable)
    }

    /// Returns `Closed` as soon as `cancel` resolves, and stops waiting for room in the target's
    /// inbox or for its reply. The target may still install a snapshot that it already received.
    async fn full_snapshot(
        &self,
        target: NodeId,
        group_id: GroupId,
        vote: typ::Vote,
        snapshot: SnapshotOf<TypeConfig, typ::SnapshotData>,
        cancel: impl Future<Output = ReplicationClosed> + OptionalSend + 'static,
        _option: RPCOption,
    ) -> Result<SnapshotResponse<TypeConfig>, StreamingError<TypeConfig>> {
        // Extract inner Vec<u8> from Cursor for serialization
        let data: Vec<u8> = snapshot.snapshot.into_inner();
        let send = self.router.send(target, &group_id, "/raft/snapshot", (vote, snapshot.meta, data));

        match TypeConfig::select2(cancel, send).await {
            Select2::First(closed) => Err(StreamingError::Closed(closed)),
            Select2::Second(resp) => resp.map_err(StreamingError::Unreachable),
        }
    }

    async fn transfer_leader(
        &self,
        target: NodeId,
        group_id: GroupId,
        req: TransferLeaderRequest<TypeConfig>,
        _option: RPCOption,
    ) -> Result<TransferLeaderResponse<TypeConfig>, RPCError<TypeConfig>> {
        self.router
            .send(target, &group_id, "/raft/transfer_leader", req)
            .await
            .map_err(RPCError::Unreachable)
    }

    fn backoff(&self) -> Option<Backoff> {
        Some(Backoff::new(std::iter::repeat(std::time::Duration::from_millis(500))))
    }
}

/// Network factory that creates `GroupNetworkAdapter` instances.
pub type NetworkFactory = GroupNetworkFactory<NodeNetwork, GroupId>;

impl RaftNetworkFactory<TypeConfig> for NetworkFactory {
    /// The network type is `GroupNetworkAdapter` binding (NodeNetwork, target, group_id).
    type Network = GroupNetworkAdapter<TypeConfig, GroupId, NodeNetwork>;

    async fn new_client(&mut self, target: NodeId, _node: &openraft::BasicNode) -> Self::Network {
        GroupNetworkAdapter::new(self.factory.clone(), target, self.group_id.clone())
    }
}
