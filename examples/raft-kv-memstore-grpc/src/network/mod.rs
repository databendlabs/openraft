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
use crate::grpc::raft_service::MAX_MESSAGE_SIZE;
use crate::protobuf as pb;
use crate::protobuf::VoteRequest as PbVoteRequest;
use crate::protobuf::VoteResponse as PbVoteResponse;
use crate::protobuf::raft_service_client::RaftServiceClient;
use crate::typ::*;

#[cfg(test)]
mod full_snapshot_test;

/// Bytes that encoding a data chunk as a `pb::SnapshotRequest` adds to the chunk: one tag byte and
/// a length varint of at most 10 bytes.
const CHUNK_ENCODING_OVERHEAD: usize = 11;

/// The largest snapshot data chunk that fits in one message of the Raft service.
///
/// The snapshot meta is sent in one message too, and it holds the membership, so the membership
/// of a cluster must also fit in [`MAX_MESSAGE_SIZE`].
const MAX_SNAPSHOT_CHUNK_SIZE: usize = MAX_MESSAGE_SIZE - CHUNK_ENCODING_OVERHEAD;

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
    ///
    /// Returns [`Unreachable`] when the target's `rpc_addr` does not form a valid URI, because no
    /// retry reaches the node until its address changes, or when the connection fails.
    async fn make_client(&self) -> Result<RaftServiceClient<Channel>, RPCError> {
        let server_addr = &self.target_node.rpc_addr;
        let endpoint = Channel::from_shared(format!("http://{}", server_addr)).map_err(|e| {
            let e = AnyError::new(&e).add_context(|| {
                format!(
                    "parse the rpc_addr {:?} of node {}",
                    server_addr, self.target_node.node_id
                )
            });
            RPCError::Unreachable(Unreachable::<TypeConfig>::new(&e))
        })?;
        let channel =
            endpoint.connect().await.map_err(|e| RPCError::Unreachable(Unreachable::<TypeConfig>::new(&e)))?;
        Ok(RaftServiceClient::new(channel))
    }

    /// Convert pb::AppendEntriesResponse to AppendResult.
    ///
    /// A conflict is encoded as `conflict = true` plus a required `last_log_id` carrying the
    /// conflict log id, and an optional `hint`.
    fn pb_to_stream_result(resp: pb::AppendEntriesResponse) -> Result<AppendResult, RPCError> {
        if let Some(higher_vote) = resp.rejected_by {
            higher_vote
                .check_leader_id("rejected_by", "AppendEntriesResponse")
                .map_err(|e| RPCError::Network(NetworkError::<TypeConfig>::new(&e)))?;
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

    /// Returns the size of the data chunks to send a snapshot in.
    ///
    /// It is `hint`, the chunk size that the RPC option suggests, but at most
    /// [`MAX_SNAPSHOT_CHUNK_SIZE`], so that every chunk fits in one message of the Raft service.
    /// It is at least 1, because `<[u8]>::chunks()` panics on 0.
    fn snapshot_chunk_size(hint: Option<usize>) -> usize {
        hint.unwrap_or(MAX_SNAPSHOT_CHUNK_SIZE).clamp(1, MAX_SNAPSHOT_CHUNK_SIZE)
    }

    /// Splits snapshot data into data chunk requests of at most `chunk_size` bytes.
    fn snapshot_chunks(snapshot_data: &[u8], chunk_size: usize) -> impl Iterator<Item = pb::SnapshotRequest> + '_ {
        snapshot_data.chunks(chunk_size).map(|chunk| pb::SnapshotRequest {
            payload: Some(pb::snapshot_request::Payload::Chunk(chunk.to_vec())),
        })
    }

    /// Sends a snapshot in one snapshot call, in data chunks of `chunk_size` bytes, and returns the
    /// target's response.
    async fn send_snapshot(
        &self,
        vote: Vote,
        snapshot: Snapshot,
        chunk_size: usize,
    ) -> Result<SnapshotResponse, StreamingError> {
        let mut client = self.make_client().await?;

        // 1. Meta chunk
        let meta = &snapshot.meta;

        let meta_request = pb::SnapshotRequest {
            payload: Some(pb::snapshot_request::Payload::Meta(pb::SnapshotRequestMeta {
                vote: Some(vote),
                last_log_id: meta.last_log_id().cloned().map(|log_id| log_id.into()),
                last_membership_log_id: meta.stored_membership().log_id().map(|log_id| log_id.into()),
                last_membership: Some(meta.stored_membership().membership().clone().into()),
            })),
        };

        // 2. Data chunks
        let chunks = Self::snapshot_chunks(&snapshot.snapshot, chunk_size);
        let requests: Vec<_> = std::iter::once(meta_request).chain(chunks).collect();

        // 3. Send the requests and receive the response.
        // The call returns only after the server answers, and the server answers only after the
        // request stream ends. So the stream given to the call already holds every request.
        let response = client
            .snapshot(futures::stream::iter(requests))
            .await
            .map_err(|e| NetworkError::<TypeConfig>::new(&e))?;
        let message = response.into_inner();

        let vote = pb::Vote::require_wire_vote(message.vote, "snapshot response")
            .map_err(|e| NetworkError::<TypeConfig>::new(&e))?;
        Ok(SnapshotResponse { vote })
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
    async fn vote(&mut self, req: VoteRequest, option: RPCOption) -> Result<VoteResponse, RPCError> {
        // The timeout covers connecting and waiting for the response.
        let timeout = option.soft_ttl();
        let call = async {
            let mut client = self.make_client().await?;

            let proto_vote_req: PbVoteRequest = req.into();
            let response = client
                .vote(proto_vote_req)
                .await
                .map_err(|e| RPCError::Network(NetworkError::<TypeConfig>::new(&e)))?;

            let proto_vote_resp: PbVoteResponse = response.into_inner();
            VoteResponse::try_from(proto_vote_resp).map_err(|e| RPCError::Network(NetworkError::<TypeConfig>::new(&e)))
        };

        TypeConfig::timeout(timeout, call).await.map_err(|_elapsed| {
            RPCError::Timeout(Timeout {
                action: RPCTypes::Vote,
                id: self.id,
                target: self.target_node.node_id,
                timeout,
            })
        })?
    }

    async fn pre_vote(&mut self, req: VoteRequest, option: RPCOption) -> Result<VoteResponse, RPCError> {
        // The timeout covers connecting and waiting for the response.
        let timeout = option.soft_ttl();
        let call = async {
            let mut client = self.make_client().await?;

            let proto_vote_req: PbVoteRequest = req.into();
            let response = client
                .pre_vote(proto_vote_req)
                .await
                .map_err(|e| RPCError::Network(NetworkError::<TypeConfig>::new(&e)))?;

            let proto_vote_resp: PbVoteResponse = response.into_inner();
            VoteResponse::try_from(proto_vote_resp).map_err(|e| RPCError::Network(NetworkError::<TypeConfig>::new(&e)))
        };

        TypeConfig::timeout(timeout, call).await.map_err(|_elapsed| {
            RPCError::Timeout(Timeout {
                action: RPCTypes::PreVote,
                id: self.id,
                target: self.target_node.node_id,
                timeout,
            })
        })?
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
        let chunk_size = Self::snapshot_chunk_size(option.snapshot_chunk_size());
        let send = TypeConfig::timeout(timeout, self.send_snapshot(vote, snapshot, chunk_size));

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
    use std::net::TcpListener;

    use openraft::raft::AppendError;
    use openraft::raft::ConflictHint;
    use openraft::type_config::TypeConfigExt;
    use prost::Message;

    use super::MAX_SNAPSHOT_CHUNK_SIZE;
    use super::NetworkConnection;
    use crate::TypeConfig;
    use crate::grpc::raft_service::MAX_MESSAGE_SIZE;
    use crate::protobuf as pb;
    use crate::typ::AppendResult;
    use crate::typ::LogId;
    use crate::typ::RPCError;

    /// A peer address that does not form a URI returns `Unreachable`, which names the address and
    /// the node, instead of panicking.
    #[test]
    fn make_client_rejects_an_invalid_address() {
        TypeConfig::run(async {
            let target = pb::Node {
                node_id: 2,
                rpc_addr: "127.0.0.1:5002 bad".to_string(),
            };
            let connection = NetworkConnection::new(1, target);

            let result = connection.make_client().await;

            let Err(RPCError::Unreachable(unreachable)) = result else {
                panic!("expected Unreachable, got: {:?}", result.err());
            };
            let message = unreachable.to_string();
            assert!(
                message.contains(r#"parse the rpc_addr "127.0.0.1:5002 bad" of node 2"#),
                "{message}"
            );
        });
    }

    /// A valid peer address whose connection is refused still returns `Unreachable`.
    ///
    /// The address is the port of a listener that is already closed.
    #[test]
    fn make_client_returns_unreachable_when_connect_fails() {
        TypeConfig::run(async {
            let rpc_addr = {
                let listener = TcpListener::bind("127.0.0.1:0").unwrap();
                listener.local_addr().unwrap().to_string()
            };
            let connection = NetworkConnection::new(1, pb::Node { node_id: 2, rpc_addr });

            let result = connection.make_client().await;

            assert!(
                matches!(result, Err(RPCError::Unreachable(_))),
                "expected Unreachable, got: {:?}",
                result.err()
            );
        });
    }

    /// A snapshot chunk follows the RPC hint but stays small enough for one Raft-service message.
    #[test]
    fn snapshot_chunk_size_fits_a_message() {
        assert_eq!(MAX_SNAPSHOT_CHUNK_SIZE, NetworkConnection::snapshot_chunk_size(None));
        assert_eq!(100, NetworkConnection::snapshot_chunk_size(Some(100)));
        assert_eq!(
            MAX_SNAPSHOT_CHUNK_SIZE,
            NetworkConnection::snapshot_chunk_size(Some(3 << 20))
        );
        assert_eq!(1, NetworkConnection::snapshot_chunk_size(Some(0)));

        let request = pb::SnapshotRequest {
            payload: Some(pb::snapshot_request::Payload::Chunk(vec![0; MAX_SNAPSHOT_CHUNK_SIZE])),
        };
        assert!(request.encoded_len() <= MAX_MESSAGE_SIZE);
    }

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

    #[test]
    fn stream_rejection_requires_a_leader_id() {
        tracing::info!("--- reject a higher-vote reply whose vote lacks a leader ID");
        {
            let response = pb::AppendEntriesResponse {
                rejected_by: Some(pb::Vote::default()),
                ..Default::default()
            };

            let err = NetworkConnection::pb_to_stream_result(response).unwrap_err();
            assert!(matches!(err, RPCError::Network(_)), "{err}");
            assert!(err.to_string().contains("Missing `rejected_by.leader_id` in AppendEntriesResponse"));
        }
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
