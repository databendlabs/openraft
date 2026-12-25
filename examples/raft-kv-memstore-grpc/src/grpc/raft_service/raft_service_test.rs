//! `RaftServiceImpl` called directly or through a local gRPC server.

use std::sync::Arc;

use futures::StreamExt;
use maplit::btreemap;
use openraft::Config;
use openraft::async_runtime::WatchReceiver;
use openraft::type_config::TypeConfigExt;
use openraft::vote::RaftLeaderId;
use openraft::vote::RaftVote;
use prost::Message;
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

/// Both election RPCs reject missing vote identities at their boundary.
#[test]
fn election_rejects_missing_vote_fields() {
    TypeConfig::run(async {
        let (raft, service) = {
            tracing::info!(node = 1, "--- create a follower without ticking");
            let config = Arc::new(Config {
                enable_tick: false,
                ..Config::default()
            });
            let state_machine = Arc::new(StateMachineStore::default());
            let raft = Raft::new(1, config, Network { id: 1 }, LogStore::default(), state_machine).await.unwrap();
            let service = RaftServiceImpl::new(raft.clone());
            (raft, service)
        };
        let initial_vote = raft.metrics().borrow_watched().vote;
        let complete = pb::VoteRequest {
            vote: Some(pb::Vote::from_leader_id(pb::LeaderId::new(2, 2), false)),
            last_log_id: None,
            leadership_transfer_from: None,
        };
        let no_leader_id = pb::Vote::default();

        for (field, request) in [
            ("vote", pb::VoteRequest { vote: None, ..complete }),
            ("vote.leader_id", pb::VoteRequest {
                vote: Some(no_leader_id),
                ..complete
            }),
            ("leadership_transfer_from.leader_id", pb::VoteRequest {
                leadership_transfer_from: Some(no_leader_id),
                ..complete
            }),
        ] {
            tracing::info!(field, "--- reject the incomplete vote and pre-vote requests");
            {
                let vote = service.vote(Request::new(request)).await.unwrap_err();
                let pre_vote = service.pre_vote(Request::new(request)).await.unwrap_err();
                let expected = format!("Missing `{}` in VoteRequest", field);
                for status in [vote, pre_vote] {
                    assert_eq!(Code::InvalidArgument, status.code());
                    assert_eq!(expected, status.message());
                }
            }
        }

        tracing::info!("--- the rejected requests leave the follower's vote unchanged");
        {
            assert_eq!(initial_vote, raft.metrics().borrow_watched().vote);
        }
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

/// Missing vote fields and invalid membership entries fail with `InvalidArgument`, unary or
/// streamed, before they reach Raft, so node 1 keeps serving valid requests.
#[test]
fn append_rejects_an_invalid_request() {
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

        tracing::info!("--- reject an entry whose voter 2 has no node metadata");
        {
            let request = pb::AppendEntriesRequest {
                entries: vec![pb::Entry {
                    term: 1,
                    index: 1,
                    membership: Some(pb::Membership {
                        configs: vec![pb::NodeIdSet {
                            node_ids: btreemap! {2 => ()},
                        }],
                        nodes: btreemap! {},
                    }),
                    ..Default::default()
                }],
                ..complete.clone()
            };

            let unary = client.append_entries(request.clone()).await.unwrap_err();
            assert_eq!(Code::InvalidArgument, unary.code());
            assert!(unary.message().contains("Node 2 not found"), "{unary}");
            assert!(unary.message().contains("Entry{term=1,index=1}"), "{unary}");

            let input = futures::stream::iter([complete.clone(), request, complete.clone()]);
            let mut output = client.stream_append(input).await.unwrap().into_inner();
            assert_eq!(accepted, output.next().await.unwrap().unwrap());
            let streamed = output.next().await.unwrap().unwrap_err();
            assert_eq!(unary.code(), streamed.code());
            assert_eq!(unary.message(), streamed.message());
            assert!(output.next().await.is_none());
        }

        tracing::info!("--- node 1 still accepts a complete request");
        {
            let response = client.append_entries(complete).await.unwrap().into_inner();
            assert_eq!(accepted, response);
        }
    });
}

/// Missing metadata fields and invalid memberships in the header or data fail with
/// `InvalidArgument`, and node 1 installs nothing.
#[test]
fn snapshot_rejects_invalid_membership_or_incomplete_meta() {
    TypeConfig::run(async {
        let (raft, mut client) = {
            tracing::info!("--- serve node 1");

            let config = Arc::new(
                Config {
                    enable_tick: false,
                    ..Default::default()
                }
                .validate()
                .unwrap(),
            );
            let state_machine = Arc::new(StateMachineStore::default());
            let raft = Raft::new(1, config, Network { id: 1 }, LogStore::default(), state_machine).await.unwrap();

            let incoming = TcpIncoming::bind("127.0.0.1:0".parse().unwrap()).unwrap();
            let addr = incoming.local_addr().unwrap();
            let service = RaftServiceServer::new(RaftServiceImpl::new(raft.clone()));
            TypeConfig::spawn(Server::builder().add_service(service).serve_with_incoming(incoming));

            let client = RaftServiceClient::connect(format!("http://{}", addr)).await.unwrap();
            (raft, client)
        };

        let initial_vote = raft.metrics().borrow_watched().vote;
        let complete = pb::SnapshotRequestMeta {
            vote: Some(pb::Vote::from_leader_id(pb::LeaderId::new(1, 2), true)),
            last_log: Some(LogId::new(1, 5).into()),
            last_membership: Some(pb::MembershipAtLogPosition {
                log_id: Some(LogId::new(1, 1).into()),
                membership: Some(pb::Membership {
                    configs: vec![pb::NodeIdSet {
                        node_ids: btreemap! {2 => ()},
                    }],
                    nodes: btreemap! {2 => pb::Node { node_id: 2, rpc_addr: "127.0.0.1:5052".to_string() }},
                }),
            }),
        };
        let membership = complete.last_membership.clone().unwrap();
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
            ("last_membership.log_id", pb::SnapshotRequestMeta {
                last_membership: Some(pb::MembershipAtLogPosition {
                    log_id: None,
                    ..membership.clone()
                }),
                ..complete.clone()
            }),
            ("last_membership.membership", pb::SnapshotRequestMeta {
                last_membership: Some(pb::MembershipAtLogPosition {
                    membership: None,
                    ..membership.clone()
                }),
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

        let bad_membership = pb::Membership {
            configs: vec![pb::NodeIdSet {
                node_ids: btreemap! {2 => ()},
            }],
            nodes: btreemap! {},
        };
        let bad_position = pb::MembershipAtLogPosition {
            membership: Some(bad_membership),
            ..membership
        };
        let bad_meta = pb::SnapshotRequestMeta {
            last_membership: Some(bad_position.clone()),
            ..complete.clone()
        };
        let bad_state = pb::StateMachineData {
            last_applied: complete.last_log,
            last_membership: Some(bad_position),
            ..Default::default()
        };
        for (meta, data, context) in [
            (bad_meta, vec![], "snapshot meta"),
            (complete, bad_state.encode_to_vec(), "snapshot data"),
        ] {
            tracing::info!(context, "--- reject a snapshot whose voter 2 has no node metadata");
            {
                let requests = [Payload::Meta(meta), Payload::Chunk(data)]
                    .map(|payload| pb::SnapshotRequest { payload: Some(payload) });
                let status = client.snapshot(futures::stream::iter(requests)).await.unwrap_err();
                assert_eq!(Code::InvalidArgument, status.code(), "{status}");
                assert!(status.message().contains(context), "{status}");
                assert!(status.message().contains("Node 2 not found"), "{status}");
            }
        }

        tracing::info!("--- node 1 installed no snapshot and did not accept the sender's vote");
        {
            let metrics = raft.metrics();
            let metrics = metrics.borrow_watched();
            assert_eq!(None, metrics.snapshot);
            assert_eq!(initial_vote, metrics.vote);
        }
    });
}
