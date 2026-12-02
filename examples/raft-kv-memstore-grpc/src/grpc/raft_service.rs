use std::pin::Pin;

use futures::Stream;
use futures::StreamExt;
use tonic::Request;
use tonic::Response;
use tonic::Status;
use tonic::Streaming;
use tracing::debug;

use crate::protobuf as pb;
use crate::protobuf::VoteRequest;
use crate::protobuf::VoteResponse;
use crate::protobuf::raft_service_server::RaftService;
use crate::typ::*;

/// The largest encoded message, in bytes, that [`start_raft_app`] lets the Raft service decode.
///
/// The service rejects a larger message. The snapshot sender splits snapshot data into chunks that
/// fit, and sends the snapshot meta, which holds the membership, as one message.
///
/// [`start_raft_app`]: crate::app::start_raft_app
pub const MAX_MESSAGE_SIZE: usize = 1024;

/// Internal gRPC service implementation for Raft protocol communications.
/// This service handles the core Raft consensus protocol operations between cluster nodes.
///
/// # Responsibilities
/// - Vote requests/responses during leader election
/// - Log replication between nodes
/// - Snapshot installation for state synchronization
///
/// # Protocol Safety
/// This service implements critical consensus protocol operations and should only be
/// exposed to other trusted Raft cluster nodes, never to external clients.
pub struct RaftServiceImpl {
    /// The local Raft node instance that this service operates on
    raft_node: Raft,
}

impl RaftServiceImpl {
    /// Creates a new instance of the internal service
    ///
    /// # Arguments
    /// * `raft_node` - The Raft node instance this service will operate on
    pub fn new(raft_node: Raft) -> Self {
        RaftServiceImpl { raft_node }
    }
}

#[tonic::async_trait]
impl RaftService for RaftServiceImpl {
    /// Handles vote requests during leader election.
    ///
    /// # Arguments
    /// * `request` - The vote request containing candidate information
    ///
    /// # Returns
    /// * `Ok(Response)` - Vote response indicating whether the vote was granted
    /// * `Err(Status)` - Error status if the vote operation fails
    ///
    /// # Protocol Details
    /// This implements the RequestVote RPC from the Raft protocol.
    /// Nodes vote for candidates based on log completeness and term numbers.
    async fn vote(&self, request: Request<VoteRequest>) -> Result<Response<VoteResponse>, Status> {
        debug!("Processing vote request");

        let vote_resp = self
            .raft_node
            .vote(request.into_inner().into())
            .await
            .map_err(|e| Status::internal(format!("Vote operation failed: {}", e)))?;

        debug!("Vote request processed successfully");
        Ok(Response::new(vote_resp.into()))
    }

    /// Handles pre-vote requests without changing the node's term or persisted vote.
    ///
    /// Returns whether this node would grant the proposed vote in a real election.
    async fn pre_vote(&self, request: Request<VoteRequest>) -> Result<Response<VoteResponse>, Status> {
        debug!("Processing pre-vote request");

        let vote_resp = self
            .raft_node
            .pre_vote(request.into_inner().into())
            .await
            .map_err(|e| Status::internal(format!("Pre-vote operation failed: {}", e)))?;

        debug!("PreVote request processed successfully");
        Ok(Response::new(vote_resp.into()))
    }

    /// Handles append entries requests for log replication.
    ///
    /// # Arguments
    /// * `request` - The append entries request containing log entries to replicate
    ///
    /// # Returns
    /// * `Ok(Response)` - Response indicating success/failure of the append operation
    /// * `Err(Status)` - Error status if the append operation fails
    ///
    /// # Protocol Details
    /// This implements the AppendEntries RPC from the Raft protocol.
    /// Used for both log replication and as heartbeat mechanism.
    async fn append_entries(
        &self,
        request: Request<pb::AppendEntriesRequest>,
    ) -> Result<Response<pb::AppendEntriesResponse>, Status> {
        debug!("Processing append entries request");

        let result = self
            .raft_node
            .append_entries(request.into_inner().into())
            .await
            .map_err(|e| Status::internal(format!("Append entries operation failed: {}", e)))?;

        debug!("Append entries request processed successfully");
        // Encoded like a StreamAppend reply, so a conflict keeps its hint.
        Ok(Response::new(result.into()))
    }

    /// Handles snapshot installation requests for state transfer using streaming.
    ///
    /// # Arguments
    /// * `request` - Stream of snapshot chunks with metadata
    ///
    /// # Returns
    /// * `Ok(Response)` - Response indicating success/failure of snapshot installation
    /// * `Err(Status)` - Error status if the snapshot operation fails
    async fn snapshot(
        &self,
        request: Request<Streaming<pb::SnapshotRequest>>,
    ) -> Result<Response<pb::SnapshotResponse>, Status> {
        debug!("Processing streaming snapshot installation request");
        let mut stream = request.into_inner();

        // Get the first chunk which contains metadata
        let first_chunk = stream.next().await.ok_or_else(|| Status::invalid_argument("Empty snapshot stream"))??;

        let vote;
        let snapshot_meta;
        {
            let meta = first_chunk
                .into_meta()
                .ok_or_else(|| Status::invalid_argument("First snapshot chunk must be metadata"))?;

            debug!("Received snapshot metadata chunk: {:?}", meta);

            vote = meta.vote.unwrap();

            snapshot_meta = SnapshotMeta {
                last_log_id: meta.last_log_id.map(|log_id| log_id.into()),
                last_membership: StoredMembership::new(
                    meta.last_membership_log_id.map(|x| x.into()),
                    meta.last_membership.unwrap().into(),
                ),
            };
        }

        // Collect snapshot data
        let mut snapshot_data_bytes = Vec::new();

        while let Some(chunk) = stream.next().await {
            let data =
                chunk?.into_data_chunk().ok_or_else(|| Status::invalid_argument("Snapshot chunk must be data"))?;
            snapshot_data_bytes.extend_from_slice(&data);
        }

        let snapshot = Snapshot {
            meta: snapshot_meta,
            snapshot: snapshot_data_bytes,
        };

        // Install the full snapshot
        let snapshot_resp = self
            .raft_node
            .install_full_snapshot(vote, snapshot)
            .await
            .map_err(|e| Status::internal(format!("Snapshot installation failed: {}", e)))?;

        debug!("Streaming snapshot installation request processed successfully");
        Ok(Response::new(pb::SnapshotResponse {
            vote: Some(snapshot_resp.vote),
        }))
    }

    type StreamAppendStream = Pin<Box<dyn Stream<Item = Result<pb::AppendEntriesResponse, Status>> + Send>>;

    /// Handles streaming append entries requests for pipeline replication.
    ///
    /// This enables efficient pipelining of log replication where multiple
    /// AppendEntries requests can be in-flight simultaneously.
    async fn stream_append(
        &self,
        request: Request<Streaming<pb::AppendEntriesRequest>>,
    ) -> Result<Response<Self::StreamAppendStream>, Status> {
        debug!("Processing stream_append request");

        let input = request.into_inner();

        // Convert pb stream to openraft AppendEntriesRequest stream
        let input_stream = input.filter_map(|r| async move { r.ok().map(Into::into) });

        // Call Raft::stream_append
        let output = self.raft_node.stream_append(input_stream);

        // Convert Result<AppendResult, Fatal> to pb::AppendEntriesResponse, keeping the hint
        #[allow(clippy::result_large_err)]
        let output_stream = output.map(|result| match result {
            Ok(stream_result) => Ok(stream_result.into()),
            Err(fatal) => Err(Status::internal(format!("Fatal Raft error: {}", fatal))),
        });

        Ok(Response::new(Box::pin(output_stream)))
    }
}

#[cfg(test)]
mod tests {
    use std::sync::Arc;

    use openraft::Config;
    use openraft::type_config::TypeConfigExt;
    use openraft::vote::RaftLeaderId;
    use openraft::vote::RaftVote;
    use tonic::Request;

    use super::RaftServiceImpl;
    use crate::Raft;
    use crate::TypeConfig;
    use crate::network::Network;
    use crate::protobuf as pb;
    use crate::protobuf::raft_service_server::RaftService;
    use crate::store::LogStore;
    use crate::store::StateMachineStore;
    use crate::typ::LogId;

    /// A unary conflict reply carries the conflict log id and the follower's hint, which is empty
    /// for an empty log.
    #[test]
    fn unary_conflict_reply_carries_hint() {
        TypeConfig::run(async {
            let config = Arc::new(Config::default().validate().unwrap());
            let state_machine = Arc::new(StateMachineStore::default());
            let raft = Raft::new(1, config, Network { id: 1 }, LogStore::default(), state_machine).await.unwrap();
            let service = RaftServiceImpl::new(raft);

            let prev_log_id = LogId::new(1, 5);
            let request = pb::AppendEntriesRequest {
                vote: Some(pb::Vote::from_leader_id(pb::LeaderId::new(1, 2), true)),
                prev_log_id: Some(prev_log_id.into()),
                entries: vec![],
                leader_commit: None,
            };
            let response = service.append_entries(Request::new(request)).await.unwrap().into_inner();

            let expected = pb::AppendEntriesResponse {
                rejected_by: None,
                conflict: true,
                last_log_id: Some(prev_log_id.into()),
                hint: Some(pb::ConflictHint { log_ids: vec![] }),
            };
            assert_eq!(expected, response);
        });
    }
}
