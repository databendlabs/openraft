use std::sync::Arc;
use std::time::Duration;

use maplit::btreeset;
use pretty_assertions::assert_eq;

use crate::Membership;
use crate::Vote;
use crate::core::ServerState;
use crate::engine::Command;
use crate::engine::Engine;
use crate::engine::LogIdList;
use crate::engine::testing::UTConfig;
use crate::engine::testing::log_id;
use crate::proposer::SendStamp;
use crate::raft::VoteRequest;
use crate::raft::VoteResponse;
use crate::type_config::TypeConfigExt;
use crate::type_config::alias::StoredMembershipOf;
use crate::utime::Leased;

fn m01() -> Membership<u64, ()> {
    Membership::<u64, ()>::new_with_defaults(vec![btreeset! {0,1}], [])
}

fn eng() -> Engine<UTConfig> {
    let mut eng = Engine::testing_default(0);
    eng.state.enable_validation(false); // Disable validation for incomplete state

    eng.config.id = 1;
    // By default expire the leader lease so that a pre-vote can be granted in these tests.
    eng.state.vote = Leased::new(UTConfig::<()>::now(), Duration::from_millis(0), Vote::new(2, 1));
    eng.state.server_state = ServerState::Follower;
    eng.state.log_ids = LogIdList::new(None, [log_id(1, 1, 1)]);
    eng.state.membership_state.set_effective(Arc::new(StoredMembershipOf::<UTConfig>::new(
        Some(log_id(1, 1, 1)),
        m01(),
    )));
    eng.output.take_commands();

    eng
}

#[test]
fn test_handle_pre_vote_req_rejected_by_leader_lease() -> anyhow::Result<()> {
    let mut eng = eng();
    // An established Leader whose lease has not expired.
    eng.state.vote.update(
        UTConfig::<()>::now(),
        Duration::from_millis(500),
        Vote::new_committed(2, 1),
    );
    let vote_before = *eng.state.vote_ref();

    let resp = eng.handle_pre_vote_req(VoteRequest {
        vote: Vote::new(3, 2),
        last_log_id: Some(log_id(2, 1, 3)),
        leadership_transfer_from: None,
    });

    assert_eq!(
        VoteResponse::new(Vote::new_committed(2, 1), Some(log_id(1, 1, 1)), false),
        resp
    );
    // A pre-vote must not mutate any state.
    assert_eq!(vote_before, *eng.state.vote_ref());
    assert_eq!(ServerState::Follower, eng.state.server_state);
    assert_eq!(0, eng.output.take_commands().len());

    Ok(())
}

#[test]
fn test_handle_pre_vote_req_rejected_by_quorum_ack_lease() -> anyhow::Result<()> {
    // A Leader never renews the lease on its own `state.vote`, so that lease is expired here.
    // A quorum keeps acking it, and the quorum-ack lease alone rejects the pre-vote.
    let mut eng = eng();
    eng.state.vote = Leased::new(
        UTConfig::<()>::now() - Duration::from_secs(1),
        Duration::from_millis(500),
        Vote::new_committed(2, 1),
    );
    let acked_at = SendStamp::new(UTConfig::<()>::now(), 0);
    eng.testing_new_leader().update_clock(&0, acked_at);
    let vote_before = *eng.state.vote_ref();

    let resp = eng.handle_pre_vote_req(VoteRequest {
        vote: Vote::new(3, 2),
        last_log_id: Some(log_id(2, 1, 3)),
        leadership_transfer_from: None,
    });

    assert_eq!(
        VoteResponse::new(Vote::new_committed(2, 1), Some(log_id(1, 1, 1)), false),
        resp
    );
    // A pre-vote must not mutate any state.
    assert_eq!(vote_before, *eng.state.vote_ref());
    assert!(eng.leader.is_some(), "the Leader stays");
    assert_eq!(0, eng.output.take_commands().len());

    Ok(())
}

/// Only a committed vote holds a leader lease: a vote this node granted to a candidate, however
/// recent, does not stop it from granting a pre-vote.
#[test]
fn test_handle_pre_vote_req_granted_within_the_lease_of_a_non_committed_vote() -> anyhow::Result<()> {
    let mut eng = eng();
    eng.state.vote = Leased::new(UTConfig::<()>::now(), Duration::from_millis(500), Vote::new(2, 1));

    let resp = eng.handle_pre_vote_req(VoteRequest::new(Vote::new(3, 0), Some(log_id(1, 1, 1))));

    assert_eq!(VoteResponse::new(Vote::new(2, 1), Some(log_id(1, 1, 1)), true), resp);
    Ok(())
}

#[test]
fn test_handle_pre_vote_req_reject_smaller_last_log_id() -> anyhow::Result<()> {
    let mut eng = eng();
    let vote_before = *eng.state.vote_ref();

    // Local last_log_id is (1,1,1); the candidate has none → reject.
    let resp = eng.handle_pre_vote_req(VoteRequest {
        vote: Vote::new(3, 0),
        last_log_id: None,
        leadership_transfer_from: None,
    });

    assert_eq!(VoteResponse::new(Vote::new(2, 1), Some(log_id(1, 1, 1)), false), resp);
    assert_eq!(vote_before, *eng.state.vote_ref());
    assert_eq!(0, eng.output.take_commands().len());

    Ok(())
}

#[test]
fn test_handle_pre_vote_req_compares_requested_vote() -> anyhow::Result<()> {
    // The lease is expired (default) and every request carries the local last log id, so only the
    // comparison of the requested vote with the local vote (2,1) decides whether it is granted.
    let mut eng = eng();
    // The whole leased vote, so that a pre-vote that renews the lease is caught too.
    let vote_before = eng.state.vote.clone();

    tracing::info!("--- reject vote (2,0): same term as the local vote (2,1), ordered below it by node id");
    {
        let resp = eng.handle_pre_vote_req(VoteRequest::new(Vote::new(2, 0), Some(log_id(1, 1, 1))));

        assert_eq!(VoteResponse::new(Vote::new(2, 1), Some(log_id(1, 1, 1)), false), resp);
        assert_eq!(vote_before, eng.state.vote);
        assert_eq!(ServerState::Follower, eng.state.server_state);
        assert_eq!(Vec::<Command<UTConfig>>::new(), eng.output.take_commands());
    }

    tracing::info!("--- grant vote (2,1): equal to the local vote");
    {
        let resp = eng.handle_pre_vote_req(VoteRequest::new(Vote::new(2, 1), Some(log_id(1, 1, 1))));

        assert_eq!(VoteResponse::new(Vote::new(2, 1), Some(log_id(1, 1, 1)), true), resp);
        assert_eq!(vote_before, eng.state.vote);
        assert_eq!(ServerState::Follower, eng.state.server_state);
        assert_eq!(Vec::<Command<UTConfig>>::new(), eng.output.take_commands());
    }

    tracing::info!("--- grant vote (3,0): greater than the local vote (2,1), without adopting it");
    {
        let resp = eng.handle_pre_vote_req(VoteRequest::new(Vote::new(3, 0), Some(log_id(1, 1, 1))));

        assert_eq!(VoteResponse::new(Vote::new(2, 1), Some(log_id(1, 1, 1)), true), resp);
        assert_eq!(vote_before, eng.state.vote);
        assert_eq!(ServerState::Follower, eng.state.server_state);
        assert_eq!(Vec::<Command<UTConfig>>::new(), eng.output.take_commands());
    }

    Ok(())
}
