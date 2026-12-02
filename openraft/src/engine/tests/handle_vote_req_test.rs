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
    // By default expire the leader lease so that the vote can be overridden in these tests.
    eng.state.vote = Leased::new(UTConfig::<()>::now(), Duration::from_millis(0), Vote::new(2, 1));
    eng.state.server_state = ServerState::Candidate;
    eng.state.membership_state.set_effective(Arc::new(StoredMembershipOf::<UTConfig>::new(
        Some(log_id(1, 1, 1)),
        m01(),
    )));
    eng.new_candidate(*eng.state.vote_ref());
    eng.output.take_commands();

    eng
}

#[test]
fn test_handle_vote_req_rejected_by_leader_lease() -> anyhow::Result<()> {
    let mut eng = eng();
    eng.state.vote.update(
        UTConfig::<()>::now(),
        Duration::from_millis(500),
        Vote::new_committed(2, 1),
    );

    let resp = eng.handle_vote_req(VoteRequest {
        vote: Vote::new(3, 2),
        last_log_id: Some(log_id(2, 1, 3)),
        leadership_transfer_from: None,
    });

    assert_eq!(VoteResponse::new(Vote::new_committed(2, 1), None, false), resp);

    assert_eq!(Vote::new_committed(2, 1), *eng.state.vote_ref());
    assert!(eng.leader.is_none());
    assert_eq!(eng.candidate_ref().unwrap().vote_ref(), &Vote::new(2, 1));

    assert_eq!(ServerState::Candidate, eng.state.server_state);
    assert_eq!(0, eng.output.take_commands().len());

    Ok(())
}

#[test]
fn test_handle_vote_req_leadership_transfer_overrides_leader_lease() -> anyhow::Result<()> {
    // An election authorized by the current Leader (leadership transfer) is granted
    // even when the leader lease has not expired.
    // See: Raft dissertation, section 4.2.3.
    let mut eng = eng();
    eng.state.vote.update(
        UTConfig::<()>::now(),
        Duration::from_millis(500),
        Vote::new_committed(2, 1),
    );

    let resp = eng.handle_vote_req(VoteRequest {
        vote: Vote::new(3, 2),
        last_log_id: Some(log_id(2, 1, 3)),
        leadership_transfer_from: Some(Vote::new_committed(2, 1)),
    });

    assert_eq!(VoteResponse::new(Vote::new(3, 2), None, true), resp);

    assert_eq!(Vote::new(3, 2), *eng.state.vote_ref());
    assert!(eng.leader.is_none());
    assert!(eng.candidate_ref().is_none(), "candidate yields to the new candidate");

    assert_eq!(ServerState::Follower, eng.state.server_state);
    assert_eq!(
        vec![
            Command::FailPendingReads,
            Command::SaveVote { vote: Vote::new(3, 2) },
            Command::CloseReplicationStreams,
        ],
        eng.output.take_commands()
    );

    Ok(())
}

#[test]
fn test_handle_vote_req_leadership_transfer_rejected_by_smaller_last_log_id() -> anyhow::Result<()> {
    // A leadership transfer overrides only the leader lease, not the log check. Same lease and
    // transfer as the granted transfer above, but the local log is ahead of the candidate's.
    let mut eng = eng();
    eng.state.vote.update(
        UTConfig::<()>::now(),
        Duration::from_millis(500),
        Vote::new_committed(2, 1),
    );
    eng.state.log_ids = LogIdList::new(None, vec![log_id(1, 1, 4)]);

    let resp = eng.handle_vote_req(VoteRequest {
        vote: Vote::new(3, 2),
        last_log_id: Some(log_id(1, 1, 3)),
        leadership_transfer_from: Some(Vote::new_committed(2, 1)),
    });

    assert_eq!(
        VoteResponse::new(Vote::new_committed(2, 1), Some(log_id(1, 1, 4)), false),
        resp
    );

    assert_eq!(Vote::new_committed(2, 1), *eng.state.vote_ref());
    assert!(eng.leader.is_none());
    assert_eq!(eng.candidate_ref().unwrap().vote_ref(), &Vote::new(2, 1));

    assert_eq!(ServerState::Candidate, eng.state.server_state);
    assert_eq!(0, eng.output.take_commands().len());

    Ok(())
}

#[test]
fn test_handle_vote_req_leased_leader_campaigns_again() -> anyhow::Result<()> {
    // The Leader this node follows campaigns again, for example after it restarts. It has given up
    // the leadership that the lease protects, so the lease does not reject its vote request.
    let mut eng = eng();
    eng.state.vote.update(
        UTConfig::<()>::now(),
        Duration::from_millis(500),
        Vote::new_committed(2, 0),
    );

    let resp = eng.handle_vote_req(VoteRequest::new(Vote::new(3, 0), Some(log_id(2, 0, 3))));

    assert_eq!(VoteResponse::new(Vote::new(3, 0), None, true), resp);

    assert_eq!(Vote::new(3, 0), *eng.state.vote_ref());
    assert!(eng.leader.is_none());
    assert!(eng.candidate_ref().is_none(), "candidate yields to the new candidate");

    assert_eq!(ServerState::Follower, eng.state.server_state);
    assert_eq!(
        vec![
            Command::FailPendingReads,
            Command::SaveVote { vote: Vote::new(3, 0) },
            Command::CloseReplicationStreams,
        ],
        eng.output.take_commands()
    );

    Ok(())
}

#[test]
fn test_handle_vote_req_transfer_by_another_leader_rejected_by_leader_lease() -> anyhow::Result<()> {
    // A leadership transfer authorized by a Leader this node does not follow, such as a delayed one
    // from an older Leader, does not override the lease of the Leader it follows.
    let mut eng = eng();
    eng.state.vote.update(
        UTConfig::<()>::now(),
        Duration::from_millis(500),
        Vote::new_committed(2, 1),
    );

    let resp = eng.handle_vote_req(VoteRequest {
        vote: Vote::new(3, 2),
        last_log_id: Some(log_id(2, 1, 3)),
        leadership_transfer_from: Some(Vote::new_committed(1, 0)),
    });

    assert_eq!(VoteResponse::new(Vote::new_committed(2, 1), None, false), resp);

    assert_eq!(Vote::new_committed(2, 1), *eng.state.vote_ref());
    assert_eq!(0, eng.output.take_commands().len());

    Ok(())
}

#[test]
fn test_handle_vote_req_rejected_by_quorum_ack_lease() -> anyhow::Result<()> {
    // A Leader never renews the lease on its own `state.vote`, so that lease is expired here.
    // A quorum keeps acking it, and the quorum-ack lease alone rejects the vote.
    let mut eng = eng();
    eng.state.vote = Leased::new(
        UTConfig::<()>::now() - Duration::from_secs(1),
        Duration::from_millis(500),
        Vote::new_committed(2, 1),
    );
    let acked_at = SendStamp::new(UTConfig::<()>::now(), 0);
    eng.testing_new_leader().update_clock(&0, acked_at);

    let resp = eng.handle_vote_req(VoteRequest {
        vote: Vote::new(3, 2),
        last_log_id: Some(log_id(2, 1, 3)),
        leadership_transfer_from: None,
    });

    assert_eq!(VoteResponse::new(Vote::new_committed(2, 1), None, false), resp);

    assert_eq!(Vote::new_committed(2, 1), *eng.state.vote_ref());
    assert!(eng.leader.is_some(), "the Leader stays");
    assert_eq!(0, eng.output.take_commands().len());

    Ok(())
}

#[test]
fn test_handle_vote_req_leadership_transfer_overrides_quorum_ack_lease() -> anyhow::Result<()> {
    // Same quorum-acked Leader as above, but the election is authorized by this very Leader
    // (leadership transfer), so it is granted.
    let mut eng = eng();
    eng.state.vote = Leased::new(
        UTConfig::<()>::now() - Duration::from_secs(1),
        Duration::from_millis(500),
        Vote::new_committed(2, 1),
    );
    let acked_at = SendStamp::new(UTConfig::<()>::now(), 0);
    eng.testing_new_leader().update_clock(&0, acked_at);

    let resp = eng.handle_vote_req(VoteRequest {
        vote: Vote::new(3, 2),
        last_log_id: Some(log_id(2, 1, 3)),
        leadership_transfer_from: Some(Vote::new_committed(2, 1)),
    });

    assert_eq!(VoteResponse::new(Vote::new(3, 2), None, true), resp);

    assert_eq!(Vote::new(3, 2), *eng.state.vote_ref());
    assert!(eng.leader.is_none(), "voting for another node steps the Leader down");

    Ok(())
}

#[test]
fn test_handle_vote_req_transfer_from_quorum_acked_leader_rejected_by_smaller_last_log_id() -> anyhow::Result<()> {
    // Same quorum-acked Leader and transfer as above, but the local log is ahead of the
    // candidate's: the transfer overrides only the lease, so the log check still rejects the vote.
    let mut eng = eng();
    eng.state.vote = Leased::new(
        UTConfig::<()>::now() - Duration::from_secs(1),
        Duration::from_millis(500),
        Vote::new_committed(2, 1),
    );
    eng.state.log_ids = LogIdList::new(None, vec![log_id(1, 1, 4)]);
    let acked_at = SendStamp::new(UTConfig::<()>::now(), 0);
    eng.testing_new_leader().update_clock(&0, acked_at);

    let resp = eng.handle_vote_req(VoteRequest {
        vote: Vote::new(3, 2),
        last_log_id: Some(log_id(1, 1, 3)),
        leadership_transfer_from: Some(Vote::new_committed(2, 1)),
    });

    assert_eq!(
        VoteResponse::new(Vote::new_committed(2, 1), Some(log_id(1, 1, 4)), false),
        resp
    );

    assert_eq!(Vote::new_committed(2, 1), *eng.state.vote_ref());
    assert!(eng.leader.is_some(), "the Leader stays");
    assert_eq!(0, eng.output.take_commands().len());

    Ok(())
}

#[test]
fn test_handle_vote_req_transfer_by_another_leader_rejected_by_quorum_ack_lease() -> anyhow::Result<()> {
    // Same quorum-acked Leader as above, but the transfer is authorized by another Leader, so the
    // quorum-ack lease still rejects the vote.
    let mut eng = eng();
    eng.state.vote = Leased::new(
        UTConfig::<()>::now() - Duration::from_secs(1),
        Duration::from_millis(500),
        Vote::new_committed(2, 1),
    );
    let acked_at = SendStamp::new(UTConfig::<()>::now(), 0);
    eng.testing_new_leader().update_clock(&0, acked_at);

    let resp = eng.handle_vote_req(VoteRequest {
        vote: Vote::new(3, 2),
        last_log_id: Some(log_id(2, 1, 3)),
        leadership_transfer_from: Some(Vote::new_committed(1, 0)),
    });

    assert_eq!(VoteResponse::new(Vote::new_committed(2, 1), None, false), resp);

    assert_eq!(Vote::new_committed(2, 1), *eng.state.vote_ref());
    assert!(eng.leader.is_some(), "the Leader stays");
    assert_eq!(0, eng.output.take_commands().len());

    Ok(())
}

#[test]
fn test_handle_vote_req_reject_smaller_vote() -> anyhow::Result<()> {
    let mut eng = eng();

    let resp = eng.handle_vote_req(VoteRequest {
        vote: Vote::new(1, 2),
        last_log_id: None,
        leadership_transfer_from: None,
    });

    assert_eq!(VoteResponse::new(Vote::new(2, 1), None, false), resp);

    assert_eq!(Vote::new(2, 1), *eng.state.vote_ref());
    assert!(eng.leader.is_none());
    assert_eq!(eng.candidate_ref().unwrap().vote_ref(), &Vote::new(2, 1));

    assert_eq!(ServerState::Candidate, eng.state.server_state);
    assert_eq!(0, eng.output.take_commands().len());

    Ok(())
}

#[test]
fn test_handle_vote_req_reject_smaller_last_log_id() -> anyhow::Result<()> {
    let mut eng = eng();
    eng.state.log_ids = LogIdList::new(None, vec![log_id(2, 1, 3)]);

    let resp = eng.handle_vote_req(VoteRequest {
        vote: Vote::new(3, 2),
        last_log_id: Some(log_id(1, 1, 3)),
        leadership_transfer_from: None,
    });

    assert_eq!(VoteResponse::new(Vote::new(2, 1), Some(log_id(2, 1, 3)), false), resp);

    assert_eq!(Vote::new(2, 1), *eng.state.vote_ref());
    assert!(eng.leader.is_none());
    assert_eq!(eng.candidate_ref().unwrap().vote_ref(), &Vote::new(2, 1));

    assert_eq!(ServerState::Candidate, eng.state.server_state);
    assert_eq!(0, eng.output.take_commands().len());
    Ok(())
}

#[test]
fn test_handle_vote_req_granted_equal_vote_and_last_log_id() -> anyhow::Result<()> {
    // Equal vote should not emit a SaveVote command.

    let mut eng = eng();
    eng.config.id = 0;
    eng.vote_handler().update_internal_server_state();
    eng.state.log_ids = LogIdList::new(None, vec![log_id(2, 1, 3)]);

    eng.output.clear_commands();

    let resp = eng.handle_vote_req(VoteRequest {
        vote: Vote::new(2, 1),
        last_log_id: Some(log_id(2, 1, 3)),
        leadership_transfer_from: None,
    });

    assert_eq!(VoteResponse::new(Vote::new(2, 1), Some(log_id(2, 1, 3)), true), resp);

    assert_eq!(Vote::new(2, 1), *eng.state.vote_ref());
    assert!(eng.leader.is_none());

    assert_eq!(ServerState::Follower, eng.state.server_state);
    assert_eq!(vec![Command::FailPendingReads], eng.output.take_commands());
    Ok(())
}

#[test]
fn test_handle_vote_req_granted_greater_vote() -> anyhow::Result<()> {
    // A greater vote should emit a SaveVote command.

    let mut eng = eng();
    eng.config.id = 0;
    eng.vote_handler().update_internal_server_state();
    eng.state.log_ids = LogIdList::new(None, vec![log_id(2, 1, 3)]);

    eng.output.clear_commands();

    let resp = eng.handle_vote_req(VoteRequest {
        vote: Vote::new(3, 1),
        last_log_id: Some(log_id(2, 1, 3)),
        leadership_transfer_from: None,
    });

    // respond the updated vote.
    assert_eq!(VoteResponse::new(Vote::new(3, 1), Some(log_id(2, 1, 3)), true), resp);

    assert_eq!(Vote::new(3, 1), *eng.state.vote_ref());
    assert!(eng.leader.is_none());

    assert_eq!(ServerState::Follower, eng.state.server_state);
    assert_eq!(
        vec![Command::FailPendingReads, Command::SaveVote { vote: Vote::new(3, 1) },],
        eng.output.take_commands()
    );
    Ok(())
}

#[test]
fn test_handle_vote_req_granted_follower_learner_does_not_emit_update_server_state_cmd() -> anyhow::Result<()> {
    // A greater vote should emit a SaveVote command.

    // Learner
    {
        let st = ServerState::Learner;

        let mut eng = eng();
        eng.config.id = 100; // make it a non-voter
        eng.vote_handler().become_following();
        eng.state.server_state = st;
        eng.output.clear_commands();

        eng.handle_vote_req(VoteRequest {
            vote: Vote::new(3, 1),
            last_log_id: Some(log_id(2, 1, 3)),
            leadership_transfer_from: None,
        });

        assert_eq!(st, eng.state.server_state);
        assert_eq!(
            vec![Command::FailPendingReads, Command::SaveVote { vote: Vote::new(3, 1) },],
            eng.output.take_commands()
        );
    }
    // Follower
    {
        let st = ServerState::Follower;

        let mut eng = eng();
        eng.config.id = 0; // make it a voter
        eng.vote_handler().become_following();
        eng.state.server_state = st;
        eng.output.clear_commands();

        eng.handle_vote_req(VoteRequest {
            vote: Vote::new(3, 1),
            last_log_id: Some(log_id(2, 1, 3)),
            leadership_transfer_from: None,
        });

        assert_eq!(st, eng.state.server_state);
        assert_eq!(
            vec![Command::FailPendingReads, Command::SaveVote { vote: Vote::new(3, 1) },],
            eng.output.take_commands()
        );
    }
    Ok(())
}
