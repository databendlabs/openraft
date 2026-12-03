//! `RaftServiceImpl` called directly or through a local gRPC server.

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
