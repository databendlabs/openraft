use super::ReplicationSessionId;
use crate::engine::testing::UTConfig;
use crate::engine::testing::log_id;
use crate::type_config::alias::VoteOf;
use crate::vote::raft_vote::RaftVoteExt;

#[test]
fn test_display() {
    let vote = VoteOf::<UTConfig>::new_committed(1, 2).to_committed();

    let session_id = ReplicationSessionId::<UTConfig>::new(vote.clone(), Some(log_id(1, 2, 3)));
    assert_eq!(
        "(leader_vote:<T1-N2:Q>, membership_log_id:T1-N2.3)",
        session_id.to_string()
    );

    let session_id = ReplicationSessionId::<UTConfig>::new(vote, None);
    assert_eq!(
        "(leader_vote:<T1-N2:Q>, membership_log_id:None)",
        session_id.to_string()
    );
}
