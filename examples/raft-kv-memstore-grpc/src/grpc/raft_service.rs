use std::future::ready;
use std::pin::Pin;

use futures::Stream;
use futures::StreamExt;
use futures::channel::oneshot;
use prost::Message;
use tonic::Request;
use tonic::Response;
use tonic::Status;
use tonic::Streaming;
use tracing::debug;

use crate::protobuf as pb;
use crate::protobuf::raft_service_server::RaftService;
use crate::store::check_snapshot_meta;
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
    async fn vote(&self, request: Request<pb::VoteRequest>) -> Result<Response<pb::VoteResponse>, Status> {
        debug!("Processing vote request");

        let req = VoteRequest::try_from(request.into_inner()).map_err(|e| Status::invalid_argument(e.to_string()))?;
        let vote_resp = self
            .raft_node
            .vote(req)
            .await
            .map_err(|e| Status::internal(format!("Vote operation failed: {}", e)))?;

        debug!("Vote request processed successfully");
        Ok(Response::new(vote_resp.into()))
    }

    /// Handles pre-vote requests without changing the node's term or persisted vote.
    ///
    /// Returns whether this node would grant the proposed vote in a real election.
    async fn pre_vote(&self, request: Request<pb::VoteRequest>) -> Result<Response<pb::VoteResponse>, Status> {
        debug!("Processing pre-vote request");

        let req = VoteRequest::try_from(request.into_inner()).map_err(|e| Status::invalid_argument(e.to_string()))?;
        let vote_resp = self
            .raft_node
            .pre_vote(req)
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
    /// A request that lacks `vote` or `vote.leader_id`, or holds an entry with an invalid
    /// membership or conflicting payloads, fails with `InvalidArgument` before it reaches Raft.
    ///
    /// # Protocol Details
    /// This implements the AppendEntries RPC from the Raft protocol.
    /// Used for both log replication and as heartbeat mechanism.
    async fn append_entries(
        &self,
        request: Request<pb::AppendEntriesRequest>,
    ) -> Result<Response<pb::AppendEntriesResponse>, Status> {
        debug!("Processing append entries request");

        let req = AppendEntriesRequest::try_from(request.into_inner())
            .map_err(|e| Status::invalid_argument(e.to_string()))?;

        let result = self
            .raft_node
            .append_entries(req)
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
    ///
    /// A stream whose first message is not a meta, or whose meta lacks the vote, the vote's leader
    /// ID, or a valid membership, fails with `InvalidArgument` before the service reads the data.
    /// The decoded snapshot data must also agree with the metadata before it reaches Raft.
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

            // Protobuf lets a message omit any field, but Raft needs these.
            vote = pb::Vote::require_wire_vote(meta.vote, "snapshot meta")
                .map_err(|e| Status::invalid_argument(e.to_string()))?;
            debug!("Received snapshot metadata chunk: {:?}", meta);
            let last_membership = meta
                .last_membership
                .ok_or_else(|| Status::invalid_argument("Missing `last_membership` in snapshot meta"))?;

            snapshot_meta = SnapshotMeta::from_applied_state(
                meta.last_log_id.map(|log_id| log_id.into()),
                StoredMembership::new(
                    meta.last_membership_log_id.map(|x| x.into()),
                    Membership::try_from(last_membership).map_err(|e| {
                        Status::invalid_argument(format!("Invalid `last_membership` in snapshot meta: {}", e))
                    })?,
                ),
            )
            .map_err(|e| Status::invalid_argument(e.to_string()))?;
        }

        // Collect snapshot data
        let mut snapshot_data_bytes = Vec::new();

        while let Some(chunk) = stream.next().await {
            let data =
                chunk?.into_data_chunk().ok_or_else(|| Status::invalid_argument("Snapshot chunk must be data"))?;
            snapshot_data_bytes.extend_from_slice(&data);
        }

        // Reject malformed snapshot data before Raft can change its vote or membership. The
        // store also validates the data for callers that do not go through this service.
        {
            let state = pb::StateMachineData::decode(snapshot_data_bytes.as_slice())
                .map_err(|e| Status::invalid_argument(format!("Invalid snapshot data: {}", e)))?;
            check_snapshot_meta(&state, &snapshot_meta)
                .map_err(|e| Status::invalid_argument(format!("Invalid snapshot data: {}", e)))?;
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
    ///
    /// The input ends at the first request that the service fails to receive, such as one larger
    /// than [`MAX_MESSAGE_SIZE`], or that fails the same validation as [`Self::append_entries`]
    /// with `InvalidArgument` and never reaches Raft.
    /// The response stream then ends with that error, after the responses to the requests before
    /// it.
    async fn stream_append(
        &self,
        request: Request<Streaming<pb::AppendEntriesRequest>>,
    ) -> Result<Response<Self::StreamAppendStream>, Status> {
        debug!("Processing stream_append request");

        let input = request.into_inner();

        // Convert pb stream to openraft AppendEntriesRequest stream, ending it at the first failed
        // receive or invalid request, whose error goes to `input_error_rx`. `Streaming` is not
        // safe to poll past an error: after a message over the size limit, it reads the rest of
        // that message as new messages, then returns an EOF error on every poll.
        let (input_error_tx, input_error_rx) = oneshot::channel::<Status>();
        let input_stream = futures::stream::unfold((input, input_error_tx), |(mut input, input_error_tx)| async move {
            let received = input.next().await?.and_then(|req| {
                AppendEntriesRequest::try_from(req).map_err(|e| Status::invalid_argument(e.to_string()))
            });
            match received {
                Ok(req) => Some((req, (input, input_error_tx))),
                Err(status) => {
                    input_error_tx.send(status).ok();
                    None
                }
            }
        });

        // Call Raft::stream_append
        let output = self.raft_node.stream_append(input_stream);

        // Convert Result<AppendResult, Fatal> to pb::AppendEntriesResponse, keeping the hint
        #[allow(clippy::result_large_err)]
        let output_stream = output.map(|result| match result {
            Ok(stream_result) => Ok(stream_result.into()),
            Err(fatal) => Err(Status::internal(format!("Fatal Raft error: {}", fatal))),
        });

        // The sender is dropped without sending when the input ends without an error.
        let input_error = futures::stream::once(input_error_rx).filter_map(|received| ready(received.ok().map(Err)));

        Ok(Response::new(Box::pin(output_stream.chain(input_error))))
    }
}

#[cfg(test)]
mod raft_service_test;
