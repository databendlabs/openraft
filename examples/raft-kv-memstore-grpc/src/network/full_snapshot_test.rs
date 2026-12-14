//! `NetworkConnection::full_snapshot()` against a local gRPC server or a peer that never answers.

use std::future::pending;
use std::io;
use std::net::TcpListener;
use std::pin::Pin;
use std::thread;
use std::time::Duration;

use futures::Stream;
use futures::StreamExt;
use futures::channel::mpsc;
use futures::channel::oneshot;
use maplit::btreemap;
use maplit::btreeset;
use openraft::errors::ReplicationClosed;
use openraft::errors::Timeout;
use openraft::network::NetSnapshot;
use openraft::network::RPCOption;
use openraft::network::RPCTypes;
use openraft::type_config::TypeConfigExt;
use openraft::vote::RaftLeaderId;
use openraft::vote::RaftVote;
use tonic::Request;
use tonic::Response;
use tonic::Status;
use tonic::Streaming;
use tonic::transport::Server;
use tonic::transport::server::TcpIncoming;

use super::MAX_SNAPSHOT_CHUNK_SIZE;
use super::NetworkConnection;
use crate::TypeConfig;
use crate::grpc::raft_service::MAX_MESSAGE_SIZE;
use crate::protobuf as pb;
use crate::protobuf::raft_service_server::RaftService;
use crate::protobuf::raft_service_server::RaftServiceServer;
use crate::typ::*;

/// The vote, meta, and data of a snapshot that [`SnapshotReceiver`] received.
type Received = (Vote, SnapshotMeta, Vec<u8>);

/// A Raft service that only receives snapshots.
///
/// It decodes each snapshot stream as `RaftServiceImpl::snapshot()` does, sends the snapshot to
/// `received`, and answers with `vote`.
struct SnapshotReceiver {
    vote: Vote,
    received: mpsc::UnboundedSender<Received>,
}

#[tonic::async_trait]
impl RaftService for SnapshotReceiver {
    async fn vote(&self, _: Request<pb::VoteRequest>) -> Result<Response<pb::VoteResponse>, Status> {
        Err(Status::unimplemented("vote"))
    }

    async fn pre_vote(&self, _: Request<pb::VoteRequest>) -> Result<Response<pb::VoteResponse>, Status> {
        Err(Status::unimplemented("pre_vote"))
    }

    async fn append_entries(
        &self,
        _: Request<pb::AppendEntriesRequest>,
    ) -> Result<Response<pb::AppendEntriesResponse>, Status> {
        Err(Status::unimplemented("append_entries"))
    }

    async fn snapshot(
        &self,
        request: Request<Streaming<pb::SnapshotRequest>>,
    ) -> Result<Response<pb::SnapshotResponse>, Status> {
        let mut stream = request.into_inner();

        let first = stream.next().await.ok_or_else(|| Status::invalid_argument("empty snapshot stream"))??;
        let meta = first.into_meta().ok_or_else(|| Status::invalid_argument("first request is not meta"))?;
        let snapshot_meta = SnapshotMeta {
            last_log_id: meta.last_log_id.map(Into::into),
            last_membership: StoredMembership::new(
                meta.last_membership_log_id.map(Into::into),
                Membership::try_from(meta.last_membership.unwrap()).unwrap(),
            ),
            last_timestamp: Default::default(),
        };

        let mut data = Vec::new();
        while let Some(request) = stream.next().await {
            let chunk = request?.into_data_chunk().ok_or_else(|| Status::invalid_argument("request is not data"))?;
            data.extend_from_slice(&chunk);
        }

        self.received.unbounded_send((meta.vote.unwrap(), snapshot_meta, data)).unwrap();
        Ok(Response::new(pb::SnapshotResponse { vote: Some(self.vote) }))
    }

    type StreamAppendStream = Pin<Box<dyn Stream<Item = Result<pb::AppendEntriesResponse, Status>> + Send>>;

    async fn stream_append(
        &self,
        _: Request<Streaming<pb::AppendEntriesRequest>>,
    ) -> Result<Response<Self::StreamAppendStream>, Status> {
        Err(Status::unimplemented("stream_append"))
    }
}

/// Starts a peer that accepts one connection, reads what the sender writes, and never answers.
///
/// Returns the peer as target node 2, a receiver that resolves once the peer accepted the
/// connection, and one that resolves once the sender closed it.
fn silent_peer() -> (Node, oneshot::Receiver<()>, oneshot::Receiver<()>) {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let target = pb::Node {
        node_id: 2,
        rpc_addr: listener.local_addr().unwrap().to_string(),
    };

    let (accepted_tx, accepted_rx) = oneshot::channel();
    let (closed_tx, closed_rx) = oneshot::channel();
    thread::spawn(move || {
        let (mut connection, _) = listener.accept().unwrap();
        accepted_tx.send(()).ok();

        // `copy()` returns when the sender closes the connection.
        io::copy(&mut connection, &mut io::sink()).ok();
        closed_tx.send(()).ok();
    });

    (target, accepted_rx, closed_rx)
}

/// The vote of node 1, the leader that sends the snapshots.
fn leader_vote() -> Vote {
    pb::Vote::from_leader_id(pb::LeaderId::new(3, 1), true)
}

/// A snapshot that holds `data`, up to log index 10, with nodes 1 and 2 as voters.
fn snapshot(data: Vec<u8>) -> Snapshot {
    let node = |node_id: u64| pb::Node {
        node_id,
        rpc_addr: format!("127.0.0.1:{}", 5000 + node_id),
    };
    let membership = Membership::new(vec![btreeset! {1, 2}], btreemap! {1 => node(1), 2 => node(2)}).unwrap();

    Snapshot {
        meta: SnapshotMeta {
            last_log_id: Some(LogId::new(3, 10)),
            last_membership: StoredMembership::new(Some(LogId::new(2, 4)), membership),
            last_timestamp: Default::default(),
        },
        snapshot: data,
    }
}

/// A target receives the exact vote, meta, and data, and the sender returns the target's vote.
#[test]
fn full_snapshot_delivers_the_snapshot() {
    TypeConfig::run(async {
        let receiver_vote = pb::Vote::from_leader_id(pb::LeaderId::new(4, 3), false);

        let incoming = TcpIncoming::bind("127.0.0.1:0".parse().unwrap()).unwrap();
        let target = pb::Node {
            node_id: 2,
            rpc_addr: incoming.local_addr().unwrap().to_string(),
        };
        let (received_tx, mut received_rx) = mpsc::unbounded();
        let receiver = SnapshotReceiver {
            vote: receiver_vote,
            received: received_tx,
        };
        // Limit a message as `start_raft_app` does.
        let service = RaftServiceServer::new(receiver).max_decoding_message_size(MAX_MESSAGE_SIZE);
        TypeConfig::spawn(Server::builder().add_service(service).serve_with_incoming(incoming));

        let mut connection = NetworkConnection::new(1, target);

        // 1100 chunks are more than a channel of 1024 holds, so this also fails a sender that
        // queues every chunk before the call reads them. The service rejects a message larger
        // than `MAX_MESSAGE_SIZE`, so this also checks that the meta and every chunk fit.
        for size in [0, 1100 * MAX_SNAPSHOT_CHUNK_SIZE] {
            tracing::info!(size, "--- send a snapshot of {} bytes to node 2", size);
            {
                let data: Vec<u8> = (0..size).map(|i| i as u8).collect();
                let snapshot = snapshot(data.clone());
                let meta = snapshot.meta.clone();

                let option = RPCOption::new(Duration::from_secs(10));
                let response = connection.full_snapshot(leader_vote(), snapshot, pending(), option).await.unwrap();

                assert_eq!(receiver_vote, response.vote);
                assert_eq!(Some((leader_vote(), meta, data)), received_rx.next().await);
            }
        }
    });
}

#[test]
fn full_snapshot_rejects_a_reply_without_a_leader_id() {
    TypeConfig::run(async {
        let (mut connection, _received) = {
            tracing::info!(node = 2, "--- serve a snapshot receiver with an incomplete reply vote");
            let incoming = TcpIncoming::bind("127.0.0.1:0".parse().unwrap()).unwrap();
            let target = pb::Node {
                node_id: 2,
                rpc_addr: incoming.local_addr().unwrap().to_string(),
            };
            let (received, received_rx) = mpsc::unbounded();
            let service = RaftServiceServer::new(SnapshotReceiver {
                vote: pb::Vote::default(),
                received,
            });
            TypeConfig::spawn(Server::builder().add_service(service).serve_with_incoming(incoming));
            (NetworkConnection::new(1, target), received_rx)
        };

        tracing::info!(node = 2, "--- reject the snapshot reply as a network error");
        {
            let option = RPCOption::new(Duration::from_secs(10));
            let result = connection.full_snapshot(leader_vote(), snapshot(vec![]), pending(), option).await;
            let err = result.unwrap_err();
            assert!(matches!(err, StreamingError::Network(_)), "{err}");
            assert!(err.to_string().contains("Missing `vote.leader_id` in snapshot response"));
        }
    });
}

/// A canceled transfer returns `Closed` and closes the connection.
#[test]
fn full_snapshot_stops_when_canceled() {
    TypeConfig::run(async {
        let (target, accepted, closed) = silent_peer();
        let mut connection = NetworkConnection::new(1, target);

        tracing::info!("--- cancel the transfer to node 2 once node 2 accepted the connection");
        {
            let cancel = async move {
                accepted.await.ok();
                ReplicationClosed::new("canceled by the test")
            };
            let option = RPCOption::new(Duration::from_secs(60));

            let result = connection.full_snapshot(leader_vote(), snapshot(vec![7; 1 << 20]), cancel, option).await;

            let expected = StreamingError::Closed(ReplicationClosed::new("canceled by the test"));
            assert_eq!(expected, result.unwrap_err());
        }

        tracing::info!("--- node 1 closes the connection, so nothing keeps sending");
        TypeConfig::timeout(Duration::from_secs(10), closed).await.unwrap().unwrap();
    });
}

/// A transfer that does not finish within `soft_ttl()` returns `Timeout` and closes the
/// connection.
#[test]
fn full_snapshot_times_out() {
    TypeConfig::run(async {
        let (target, _accepted, closed) = silent_peer();
        let mut connection = NetworkConnection::new(1, target);

        let option = RPCOption::new(Duration::from_millis(400));
        tracing::info!(soft_ttl = ?option.soft_ttl(), "--- send to node 2, which never answers");
        {
            let result = connection.full_snapshot(leader_vote(), snapshot(vec![7; 1 << 20]), pending(), option).await;

            let timeout = Timeout {
                action: RPCTypes::InstallSnapshot,
                id: 1,
                target: 2,
                timeout: Duration::from_millis(300),
            };
            assert_eq!(StreamingError::Timeout(timeout), result.unwrap_err());
        }

        tracing::info!("--- node 1 closes the connection, so nothing keeps sending");
        TypeConfig::timeout(Duration::from_secs(10), closed).await.unwrap().unwrap();
    });
}
