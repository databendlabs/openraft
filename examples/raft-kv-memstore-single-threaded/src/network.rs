use std::future::Future;

use openraft::BasicNode;
use openraft::OptionalSend;
use openraft::RaftNetworkFactory;
use openraft::async_runtime::Select2;
use openraft::errors::ReplicationClosed;
use openraft::network::RPCOption;
use openraft::network::v2::RaftNetworkV2;
use openraft::type_config::TypeConfigExt;

use crate::NodeId;
use crate::TypeConfig;
use crate::append_reply::AppendReply;
use crate::router::Router;
use crate::typ::*;

pub struct Connection {
    router: Router,
    target: NodeId,
}

impl RaftNetworkFactory<TypeConfig> for Router {
    type Network = Connection;

    async fn new_client(&mut self, target: NodeId, _node: &BasicNode) -> Self::Network {
        Connection {
            router: self.clone(),
            target,
        }
    }
}

impl RaftNetworkV2<TypeConfig> for Connection {
    type SnapshotData = crate::SnapshotData;

    async fn append_entries(
        &mut self,
        req: AppendEntriesRequest,
        _option: RPCOption,
    ) -> Result<AppendResult, RPCError> {
        let reply: AppendReply<TypeConfig> = self.router.send(self.target, "/raft/append", req).await?;
        Ok(AppendResult::from(reply))
    }

    /// A real application should replace this method with customized implementation.
    ///
    /// Returns `Closed` as soon as `cancel` resolves, without waiting for the target's reply. The
    /// target may still be installing the snapshot it received.
    async fn full_snapshot(
        &mut self,
        vote: Vote,
        snapshot: Snapshot,
        cancel: impl Future<Output = ReplicationClosed> + OptionalSend + 'static,
        _option: RPCOption,
    ) -> Result<SnapshotResponse, StreamingError> {
        let req = (vote, snapshot.meta, snapshot.snapshot.into_inner());
        let send = self.router.send(self.target, "/raft/snapshot", req);

        match TypeConfig::select2(cancel, send).await {
            Select2::First(closed) => Err(StreamingError::Closed(closed)),
            Select2::Second(resp) => Ok(resp?),
        }
    }

    async fn vote(&mut self, req: VoteRequest, _option: RPCOption) -> Result<VoteResponse, RPCError> {
        let resp = self.router.send(self.target, "/raft/vote", req).await?;
        Ok(resp)
    }

    async fn pre_vote(&mut self, req: VoteRequest, _option: RPCOption) -> Result<VoteResponse, RPCError> {
        let resp = self.router.send(self.target, "/raft/pre-vote", req).await?;
        Ok(resp)
    }
}
