//! `RaftServiceImpl` called directly or through a local gRPC server.

use std::sync::Arc;

use futures::StreamExt;
use maplit::btreemap;
use openraft::Config;
use openraft::async_runtime::WatchReceiver;
use openraft::type_config::TypeConfigExt;
use openraft::vote::RaftLeaderId;
use openraft::vote::RaftVote;
use tonic::Code;
use tonic::Request;
use tonic::transport::Server;
use tonic::transport::server::TcpIncoming;

use super::MAX_MESSAGE_SIZE;
use super::RaftServiceImpl;
use crate::Raft;
use crate::TypeConfig;
use crate::network::Network;
use crate::protobuf as pb;
use crate::protobuf::raft_service_client::RaftServiceClient;
use crate::protobuf::raft_service_server::RaftService;
use crate::protobuf::raft_service_server::RaftServiceServer;
use crate::protobuf::snapshot_request::Payload;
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

/// A request that node 1 fails to decode ends the response stream with the decode error, after
/// the response to the request before it, so the leader cannot take the short stream for a
/// complete one.
#[test]
fn stream_append_ends_with_the_input_error() {
    TypeConfig::run(async {
        let mut client = {
            tracing::info!("--- serve node 1 with the message limit of start_raft_app");

            let config = Arc::new(Config::default().validate().unwrap());
            let state_machine = Arc::new(StateMachineStore::default());
            let raft = Raft::new(1, config, Network { id: 1 }, LogStore::default(), state_machine).await.unwrap();

            let incoming = TcpIncoming::bind("127.0.0.1:0".parse().unwrap()).unwrap();
            let addr = incoming.local_addr().unwrap();
            let service =
                RaftServiceServer::new(RaftServiceImpl::new(raft)).max_decoding_message_size(MAX_MESSAGE_SIZE);
            TypeConfig::spawn(Server::builder().add_service(service).serve_with_incoming(incoming));

            RaftServiceClient::connect(format!("http://{}", addr)).await.unwrap()
        };

        tracing::info!(
            limit = MAX_MESSAGE_SIZE,
            "--- send a heartbeat, then a request over the limit"
        );
        {
            let heartbeat = pb::AppendEntriesRequest {
                vote: Some(pb::Vote::from_leader_id(pb::LeaderId::new(1, 2), true)),
                prev_log_id: None,
                entries: vec![],
                leader_commit: None,
            };
            let entry = pb::Entry {
                term: 1,
                index: 1,
                app_data: Some(pb::SetRequest {
                    key: "k".repeat(MAX_MESSAGE_SIZE),
                    value: String::new(),
                }),
                membership: None,
            };
            let oversized = pb::AppendEntriesRequest {
                entries: vec![entry],
                ..heartbeat.clone()
            };

            let input = futures::stream::iter([heartbeat, oversized]);
            let mut output = client.stream_append(input).await.unwrap().into_inner();

            let accepted = pb::AppendEntriesResponse {
                rejected_by: None,
                conflict: false,
                last_log_id: None,
                hint: None,
            };
            assert_eq!(accepted, output.next().await.unwrap().unwrap());

            let status = output.next().await.unwrap().unwrap_err();
            assert_eq!(Code::OutOfRange, status.code(), "{}", status);
            assert!(output.next().await.is_none());
        }
    });
}

/// An append request that lacks `vote` or `vote.leader_id` fails with `InvalidArgument`, unary or
/// streamed, before it reaches Raft, so node 1 keeps serving complete requests.
#[test]
fn append_rejects_an_incomplete_request() {
    TypeConfig::run(async {
        let mut client = {
            tracing::info!("--- serve node 1");

            let config = Arc::new(Config::default().validate().unwrap());
            let state_machine = Arc::new(StateMachineStore::default());
            let raft = Raft::new(1, config, Network { id: 1 }, LogStore::default(), state_machine).await.unwrap();

            let incoming = TcpIncoming::bind("127.0.0.1:0".parse().unwrap()).unwrap();
            let addr = incoming.local_addr().unwrap();
            let service = RaftServiceServer::new(RaftServiceImpl::new(raft));
            TypeConfig::spawn(Server::builder().add_service(service).serve_with_incoming(incoming));

            RaftServiceClient::connect(format!("http://{}", addr)).await.unwrap()
        };

        let complete = pb::AppendEntriesRequest {
            vote: Some(pb::Vote::from_leader_id(pb::LeaderId::new(1, 2), true)),
            prev_log_id: None,
            entries: vec![],
            leader_commit: None,
        };
        let accepted = pb::AppendEntriesResponse {
            rejected_by: None,
            conflict: false,
            last_log_id: None,
            hint: None,
        };
        let no_leader_id = pb::Vote {
            leader_id: None,
            committed: true,
        };
        let incomplete = [
            ("vote", pb::AppendEntriesRequest {
                vote: None,
                ..complete.clone()
            }),
            ("vote.leader_id", pb::AppendEntriesRequest {
                vote: Some(no_leader_id),
                ..complete.clone()
            }),
        ];

        for (field, request) in incomplete {
            let message = format!("Missing `{}` in AppendEntriesRequest", field);

            tracing::info!(field, "--- send a unary append whose request lacks the field");
            {
                let status = client.append_entries(request.clone()).await.unwrap_err();
                assert_eq!(Code::InvalidArgument, status.code(), "{}", status);
                assert_eq!(message, status.message());
            }

            tracing::info!(
                field,
                "--- stream a request that lacks the field between two complete ones"
            );
            {
                let input = futures::stream::iter([complete.clone(), request, complete.clone()]);
                let mut output = client.stream_append(input).await.unwrap().into_inner();

                assert_eq!(accepted, output.next().await.unwrap().unwrap());

                let status = output.next().await.unwrap().unwrap_err();
                assert_eq!(Code::InvalidArgument, status.code(), "{}", status);
                assert_eq!(message, status.message());
                assert!(output.next().await.is_none());
            }
        }

        tracing::info!("--- node 1 still accepts a complete request");
        {
            let response = client.append_entries(complete).await.unwrap().into_inner();
            assert_eq!(accepted, response);
        }
    });
}

/// A snapshot meta that lacks a field Raft needs fails with `InvalidArgument`, and node 1
/// installs nothing.
#[test]
fn snapshot_rejects_an_incomplete_meta() {
    TypeConfig::run(async {
        let (raft, mut client) = {
            tracing::info!("--- serve node 1");

            let config = Arc::new(Config::default().validate().unwrap());
            let state_machine = Arc::new(StateMachineStore::default());
            let raft = Raft::new(1, config, Network { id: 1 }, LogStore::default(), state_machine).await.unwrap();

            let incoming = TcpIncoming::bind("127.0.0.1:0".parse().unwrap()).unwrap();
            let addr = incoming.local_addr().unwrap();
            let service = RaftServiceServer::new(RaftServiceImpl::new(raft.clone()));
            TypeConfig::spawn(Server::builder().add_service(service).serve_with_incoming(incoming));

            let client = RaftServiceClient::connect(format!("http://{}", addr)).await.unwrap();
            (raft, client)
        };

        let complete = pb::SnapshotRequestMeta {
            vote: Some(pb::Vote::from_leader_id(pb::LeaderId::new(1, 2), true)),
            last_log_id: Some(LogId::new(1, 5).into()),
            last_membership_log_id: Some(LogId::new(1, 1).into()),
            last_membership: Some(pb::Membership {
                configs: vec![pb::NodeIdSet {
                    node_ids: btreemap! {2 => ()},
                }],
                nodes: btreemap! {2 => pb::Node { node_id: 2, rpc_addr: "127.0.0.1:5052".to_string() }},
            }),
        };
        let no_leader_id = pb::Vote {
            leader_id: None,
            committed: true,
        };
        let incomplete = [
            ("vote", pb::SnapshotRequestMeta {
                vote: None,
                ..complete.clone()
            }),
            ("vote.leader_id", pb::SnapshotRequestMeta {
                vote: Some(no_leader_id),
                ..complete.clone()
            }),
            ("last_membership", pb::SnapshotRequestMeta {
                last_membership: None,
                ..complete.clone()
            }),
        ];

        for (field, meta) in incomplete {
            tracing::info!(field, "--- send a snapshot whose meta lacks the field");

            let requests = [Payload::Meta(meta), Payload::Chunk(b"data".to_vec())]
                .map(|payload| pb::SnapshotRequest { payload: Some(payload) });
            let status = client.snapshot(futures::stream::iter(requests)).await.unwrap_err();

            assert_eq!(Code::InvalidArgument, status.code(), "{}", status);
            assert_eq!(format!("Missing `{}` in snapshot meta", field), status.message());
        }

        tracing::info!("--- node 1 installed no snapshot");
        assert_eq!(None, raft.metrics().borrow_watched().snapshot);
    });
}
