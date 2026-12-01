use std::future::Future;
use std::time::Duration;

use futures::Stream;
use futures::StreamExt;
use openraft::AnyError;
use openraft::OptionalSend;
use openraft::RaftNetworkFactory;
use openraft::async_runtime::Select2;
use openraft::base::BoxFuture;
use openraft::base::BoxStream;
use openraft::errors::NetworkError;
use openraft::errors::ReplicationClosed;
use openraft::errors::Timeout;
use openraft::errors::Unreachable;
use openraft::network::Backoff;
use openraft::network::NetBackoff;
use openraft::network::NetSnapshot;
use openraft::network::NetStreamAppend;
use openraft::network::NetTransferLeader;
use openraft::network::NetVote;
use openraft::network::RPCOption;
use openraft::network::RPCTypes;
use openraft::raft::AppendError;
use openraft::raft::TransferLeaderRequest;
use openraft::raft::TransferLeaderResponse;
use openraft::type_config::TypeConfigExt;
use tonic::transport::Channel;

use crate::NodeId;
use crate::TypeConfig;
use crate::protobuf as pb;
use crate::protobuf::VoteRequest as PbVoteRequest;
use crate::protobuf::VoteResponse as PbVoteResponse;
use crate::protobuf::raft_service_client::RaftServiceClient;
use crate::typ::*;

#[cfg(test)]
mod full_snapshot_test;

/// Network implementation for gRPC-based Raft communication.
/// Provides the networking layer for Raft nodes to communicate with each other.
pub struct Network {
    /// The ID of the local node, which a [`Timeout`] error names as the sender.
    pub id: NodeId,
}

impl Network {}

/// Implementation of the RaftNetworkFactory trait for creating new network connections.
/// This factory creates gRPC client connections to other Raft nodes.
impl RaftNetworkFactory<TypeConfig> for Network {
    type Network = NetworkConnection;

    #[tracing::instrument(level = "debug", skip_all)]
    async fn new_client(&mut self, _: NodeId, node: &Node) -> Self::Network {
        NetworkConnection::new(self.id, node.clone())
    }
}

/// Represents an active network connection to a remote Raft node.
/// Handles serialization and deserialization of Raft messages over gRPC.
pub struct NetworkConnection {
    /// The ID of the local node.
    id: NodeId,
    target_node: pb::Node,
}

impl NetworkConnection {
    /// Creates a connection from the local node `id` to `target_node`.
    pub fn new(id: NodeId, target_node: Node) -> Self {
        NetworkConnection { id, target_node }
    }

    /// Creates a gRPC client to the target node.
    async fn make_client(&self) -> Result<RaftServiceClient<Channel>, RPCError> {
        let server_addr = &self.target_node.rpc_addr;
        let channel = Channel::builder(format!("http://{}", server_addr).parse().unwrap())
            .connect()
            .await
            .map_err(|e| RPCError::Unreachable(Unreachable::<TypeConfig>::new(&e)))?;
        Ok(RaftServiceClient::new(channel))
    }

    /// Convert pb::AppendEntriesResponse to AppendResult.
    ///
    /// A conflict is encoded as `conflict = true` plus a required `last_log_id` carrying the
    /// conflict log id, and an optional `hint`.
    fn pb_to_stream_result(resp: pb::AppendEntriesResponse) -> Result<AppendResult, RPCError> {
        if let Some(higher_vote) = resp.rejected_by {
            return Ok(Err(AppendError::HigherVote(higher_vote)));
        }

        if resp.conflict {
            let conflict_log_id = resp.last_log_id.ok_or_else(|| {
                RPCError::Network(NetworkError::<TypeConfig>::new(&AnyError::error(
                    "Missing `last_log_id` in conflict stream-append response",
                )))
            })?;
            let conflict = AppendError::Conflict {
                log_id: conflict_log_id.into(),
                hint: resp.hint.map(Into::into),
            };
            return Ok(Err(conflict));
        }

        Ok(Ok(resp.last_log_id.map(Into::into)))
    }

    /// Splits snapshot data into data chunk requests.
    ///
    /// Each chunk must fit in one gRPC message, and `start_raft_app` limits a message of the Raft
    /// service to 1 KiB.
    fn snapshot_chunks(snapshot_data: &[u8]) -> impl Iterator<Item = pb::SnapshotRequest> + '_ {
        let chunk_size = 512;
        snapshot_data.chunks(chunk_size).map(|chunk| pb::SnapshotRequest {
            payload: Some(pb::snapshot_request::Payload::Chunk(chunk.to_vec())),
        })
    }

    /// Sends a snapshot in one snapshot call and returns the target's response.
    async fn send_snapshot(&self, vote: Vote, snapshot: Snapshot) -> Result<SnapshotResponse, StreamingError> {
        let mut client = self.make_client().await?;

        // 1. Meta chunk
        let meta = &snapshot.meta;

        let meta_request = pb::SnapshotRequest {
            payload: Some(pb::snapshot_request::Payload::Meta(pb::SnapshotRequestMeta {
                vote: Some(vote),
                last_log_id: meta.last_log_id.map(|log_id| log_id.into()),
                last_membership_log_id: meta.last_membership.log_id().map(|log_id| log_id.into()),
                last_membership: Some(meta.last_membership.membership().clone().into()),
            })),
        };

        // 2. Data chunks
        let requests: Vec<_> = std::iter::once(meta_request).chain(Self::snapshot_chunks(&snapshot.snapshot)).collect();

        // 3. Send the requests and receive the response.
        // The call returns only after the server answers, and the server answers only after the
        // request stream ends. So the stream given to the call already holds every request.
        let response = client
            .snapshot(futures::stream::iter(requests))
            .await
            .map_err(|e| NetworkError::<TypeConfig>::new(&e))?;
        let message = response.into_inner();

        Ok(SnapshotResponse {
            vote: message.vote.ok_or_else(|| {
                NetworkError::<TypeConfig>::new(&AnyError::error("Missing `vote` in snapshot response"))
            })?,
        })
    }
}

// =============================================================================
// Sub-trait implementations for NetworkConnection
// =============================================================================
//
// Instead of implementing RaftNetworkV2 as a monolithic trait, this example
// demonstrates implementing individual sub-traits directly. This approach:
// - Shows exactly which network capabilities are provided
// - Each impl is focused on a single concern
// - gRPC's native bidirectional streaming maps naturally to NetStreamAppend

impl NetStreamAppend<TypeConfig> for NetworkConnection {
    fn stream_append<'s, S>(
        &'s mut self,
        input: S,
        _option: RPCOption,
    ) -> BoxFuture<'s, Result<BoxStream<'s, Result<AppendResult, RPCError>>, RPCError>>
    where
        S: Stream<Item = AppendEntriesRequest> + OptionalSend + Unpin + 'static,
    {
        let fu = async move {
            let mut client = self.make_client().await?;

            let response = client
                .stream_append(input.map(pb::AppendEntriesRequest::from))
                .await
                .map_err(|e| RPCError::Network(NetworkError::<TypeConfig>::new(&e)))?;

            let output = response.into_inner().map(|result| {
                let resp = result.map_err(|e| RPCError::Network(NetworkError::<TypeConfig>::new(&e)))?;
                Self::pb_to_stream_result(resp)
            });

            Ok(Box::pin(output) as BoxStream<'s, _>)
        };

        Box::pin(fu)
    }
}

impl NetVote<TypeConfig> for NetworkConnection {
    async fn vote(&mut self, req: VoteRequest, _option: RPCOption) -> Result<VoteResponse, RPCError> {
        let mut client = self.make_client().await?;

        let proto_vote_req: PbVoteRequest = req.into();
        let response = client
            .vote(proto_vote_req)
            .await
            .map_err(|e| RPCError::Network(NetworkError::<TypeConfig>::new(&e)))?;

        let proto_vote_resp: PbVoteResponse = response.into_inner();
        Ok(proto_vote_resp.into())
    }

    async fn pre_vote(&mut self, req: VoteRequest, _option: RPCOption) -> Result<VoteResponse, RPCError> {
        let mut client = self.make_client().await?;

        let proto_vote_req: PbVoteRequest = req.into();
        let response = client
            .pre_vote(proto_vote_req)
            .await
            .map_err(|e| RPCError::Network(NetworkError::<TypeConfig>::new(&e)))?;

        let proto_vote_resp: PbVoteResponse = response.into_inner();
        Ok(proto_vote_resp.into())
    }
}

impl NetSnapshot<TypeConfig> for NetworkConnection {
    type SnapshotData = SnapshotData;

    async fn full_snapshot(
        &mut self,
        vote: Vote,
        snapshot: Snapshot,
        cancel: impl Future<Output = ReplicationClosed> + OptionalSend + 'static,
        option: RPCOption,
    ) -> Result<SnapshotResponse, StreamingError> {
        // The timeout covers connecting, sending the snapshot, and the target installing it.
        let timeout = option.soft_ttl();
        let send = TypeConfig::timeout(timeout, self.send_snapshot(vote, snapshot));

        // `send` owns the connection and the request stream: dropping it on cancel or timeout
        // closes the connection and stops sending.
        match TypeConfig::select2(cancel, send).await {
            Select2::First(closed) => Err(StreamingError::Closed(closed)),
            Select2::Second(Ok(result)) => result,
            Select2::Second(Err(_elapsed)) => Err(StreamingError::Timeout(Timeout {
                action: RPCTypes::InstallSnapshot,
                id: self.id,
                target: self.target_node.node_id,
                timeout,
            })),
        }
    }
}

impl NetBackoff<TypeConfig> for NetworkConnection {
    fn backoff(&self) -> Option<Backoff> {
        Some(Backoff::new(std::iter::repeat(Duration::from_millis(200))))
    }
}

impl NetTransferLeader<TypeConfig> for NetworkConnection {
    async fn transfer_leader(
        &mut self,
        _req: TransferLeaderRequest<TypeConfig>,
        _option: RPCOption,
    ) -> Result<TransferLeaderResponse<TypeConfig>, RPCError> {
        Err(RPCError::Unreachable(Unreachable::new(&AnyError::error(
            "transfer_leader not implemented",
        ))))
    }
}

#[cfg(test)]
mod tests {
    use openraft::raft::AppendError;
    use openraft::raft::ConflictHint;
    use prost::Message;

    use super::NetworkConnection;
    use crate::protobuf as pb;
    use crate::typ::AppendResult;
    use crate::typ::LogId;

    /// A stream conflict keeps its hint across the wire.
    #[test]
    fn stream_conflict_hint_round_trip() -> Result<(), prost::DecodeError> {
        let committed = LogId::new(1, 2);
        let tail = LogId::new(2, 5);
        for log_ids in [vec![], vec![tail], vec![committed, tail]] {
            let conflict = AppendError::Conflict {
                log_id: LogId::new(2, 7),
                hint: Some(ConflictHint::new(log_ids)),
            };
            let expected: AppendResult = Err(conflict);

            let bytes = pb::AppendEntriesResponse::from(expected.clone()).encode_to_vec();
            let decoded = pb::AppendEntriesResponse::decode(bytes.as_slice())?;
            let actual = NetworkConnection::pb_to_stream_result(decoded).unwrap();

            assert_eq!(expected, actual);
        }
        Ok(())
    }

    /// A conflict from a peer that sends no hint decodes without one.
    #[test]
    fn stream_conflict_without_hint_decodes() {
        let response = pb::AppendEntriesResponse {
            rejected_by: None,
            conflict: true,
            last_log_id: Some(LogId::new(2, 7).into()),
            hint: None,
        };

        let actual = NetworkConnection::pb_to_stream_result(response).unwrap();

        let conflict = AppendError::Conflict {
            log_id: LogId::new(2, 7),
            hint: None,
        };
        let expected: AppendResult = Err(conflict);
        assert_eq!(expected, actual);
    }
}
