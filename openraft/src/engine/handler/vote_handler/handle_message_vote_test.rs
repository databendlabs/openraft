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
use crate::errors::RejectVote;
use crate::proposer::Candidate;
use crate::type_config::TypeConfigExt;
use crate::type_config::alias::StoredMembershipOf;
use crate::utime::Leased;
use crate::vote::raft_vote::RaftVoteExt;

fn m01() -> Membership<u64, ()> {
    Membership::<u64, ()>::new_with_defaults(vec![btreeset! {0,1}], [])
}

fn eng() -> Engine<UTConfig> {
    let mut eng = Engine::testing_default(0);
    eng.state.enable_validation(false); // Disable validation for incomplete state

    eng.config.id = 0;
    eng.state.vote = Leased::new(UTConfig::<()>::now(), Duration::from_millis(500), Vote::new(2, 1));
    eng.state.server_state = ServerState::Candidate;
    eng.state.membership_state.set_effective(Arc::new(StoredMembershipOf::<UTConfig>::new(
        Some(log_id(1, 1, 1)),
        m01(),
    )));

    eng.output.take_commands();
    eng
}

fn assert_no_leading_state(eng: &Engine<UTConfig>) {
    assert!(eng.leader.is_none());
    assert!(eng.candidate.is_none());
    assert!(eng.pre_candidate.is_none());
}

#[test]
fn test_handle_message_vote_reject_smaller_vote() -> anyhow::Result<()> {
    let mut eng = eng();
    eng.state.vote = Leased::new(
        UTConfig::<()>::now(),
        Duration::from_millis(500),
        Vote::new_committed(2, 0),
    );
    eng.testing_new_leader();
    eng.state.server_state = eng.calc_server_state();
    assert_eq!(ServerState::Leader, eng.state.server_state);

    let resp = eng.vote_handler().update_vote(&Vote::new(1, 2));

    assert_eq!(
        Err(RejectVote {
            higher: Vote::new_committed(2, 0),
        }),
        resp
    );

    assert_eq!(Vote::new_committed(2, 0), *eng.state.vote_ref());

    let leader = eng.leader.as_ref().unwrap();
    assert_eq!(Vote::new(2, 0).to_committed(), *leader.committed_vote_ref());
    assert!(eng.candidate.is_none());
    assert!(eng.pre_candidate.is_none());

    assert_eq!(ServerState::Leader, eng.state.server_state);

    assert_eq!(0, eng.output.take_commands().len());

    Ok(())
}

#[test]
fn test_handle_message_vote_committed_vote() -> anyhow::Result<()> {
    let mut eng = eng();
    eng.state.log_ids = LogIdList::new(None, vec![log_id(2, 1, 3)]);
    // Seed the old timestamp before `before`, so a vote that is not refreshed fails the check.
    eng.state.vote = Leased::new(
        UTConfig::<()>::now() - Duration::from_secs(1),
        Duration::from_millis(500),
        Vote::new(2, 1),
    );

    let before = UTConfig::<()>::now();
    let resp = eng.vote_handler().update_vote(&Vote::new_committed(3, 2));
    let after = UTConfig::<()>::now();

    assert_eq!(Ok(()), resp);

    assert_eq!(Vote::new_committed(3, 2), *eng.state.vote_ref());
    assert!(eng.leader.is_none());

    assert_eq!(ServerState::Follower, eng.state.server_state);

    let last_modified = eng.state.vote_last_modified();
    assert!(Some(before) <= last_modified);
    assert!(last_modified <= Some(after));
    assert_eq!(
        vec![Command::FailPendingReads, Command::SaveVote {
            vote: Vote::new_committed(3, 2)
        },],
        eng.output.take_commands()
    );

    Ok(())
}

#[test]
fn test_handle_message_vote_granted_equal_vote() -> anyhow::Result<()> {
    // Equal vote should not emit a SaveVote command.

    let mut eng = eng();
    eng.state.log_ids = LogIdList::new(None, vec![log_id(2, 1, 3)]);
    // Seed the old timestamp before `before`, so a vote that is not refreshed fails the check.
    eng.state.vote = Leased::new(
        UTConfig::<()>::now() - Duration::from_secs(1),
        Duration::from_millis(500),
        Vote::new(2, 1),
    );

    let before = UTConfig::<()>::now();
    let resp = eng.vote_handler().update_vote(&Vote::new(2, 1));
    let after = UTConfig::<()>::now();

    assert_eq!(Ok(()), resp);

    assert_eq!(Vote::new(2, 1), *eng.state.vote_ref());
    assert!(eng.leader.is_none());

    assert_eq!(ServerState::Follower, eng.state.server_state);

    let last_modified = eng.state.vote_last_modified();
    assert!(Some(before) <= last_modified);
    assert!(last_modified <= Some(after));

    assert_eq!(vec![Command::FailPendingReads], eng.output.take_commands());
    Ok(())
}

#[test]
fn test_handle_message_vote_granted_greater_vote() -> anyhow::Result<()> {
    // A greater vote should emit a SaveVote command.

    let mut eng = eng();
    eng.state.log_ids = LogIdList::new(None, vec![log_id(2, 1, 3)]);

    let resp = eng.vote_handler().update_vote(&Vote::new(3, 1));

    assert_eq!(Ok(()), resp);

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
fn test_handle_message_vote_granted_follower_learner_does_not_emit_update_server_state_cmd() -> anyhow::Result<()> {
    // A greater vote should emit a SaveVote command.

    // Learner
    {
        let st = ServerState::Learner;

        let mut eng = eng();
        eng.config.id = 100; // make it a non-voter
        eng.vote_handler().become_following();
        eng.state.server_state = st;
        eng.output.clear_commands();

        let resp = eng.vote_handler().update_vote(&Vote::new(3, 1));

        assert_eq!(Ok(()), resp);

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

        let resp = eng.vote_handler().update_vote(&Vote::new(3, 1));

        assert_eq!(Ok(()), resp);

        assert_eq!(st, eng.state.server_state);
        assert_eq!(
            vec![Command::FailPendingReads, Command::SaveVote { vote: Vote::new(3, 1) },],
            eng.output.take_commands()
        );
    }
    Ok(())
}

#[test]
fn test_become_following_with_no_leading_state_only_fails_pending_reads() -> anyhow::Result<()> {
    let mut eng = eng();

    eng.vote_handler().become_following();

    assert_eq!(ServerState::Follower, eng.state.server_state);
    assert_eq!(vec![Command::FailPendingReads], eng.output.take_commands());

    Ok(())
}

#[test]
fn test_become_following_with_no_leading_state_and_membership_demotion() -> anyhow::Result<()> {
    let mut eng = eng();
    eng.config.id = 2;
    eng.state.server_state = ServerState::Follower;
    eng.state.membership_state.set_effective(Arc::new(StoredMembershipOf::<UTConfig>::new(
        Some(log_id(2, 1, 3)),
        Membership::<u64, ()>::new_with_defaults(vec![btreeset! {1, 3}], vec![1, 2, 3]),
    )));

    eng.vote_handler().become_following();

    assert_eq!(ServerState::Learner, eng.state.server_state);
    assert_eq!(vec![Command::FailPendingReads], eng.output.take_commands());

    Ok(())
}

#[test]
fn test_become_following_active_leader_emits_close() -> anyhow::Result<()> {
    let mut eng = eng();
    eng.testing_new_leader();
    eng.state.server_state = ServerState::Leader;

    eng.vote_handler().become_following();

    assert_eq!(ServerState::Follower, eng.state.server_state);
    assert_no_leading_state(&eng);
    assert_eq!(
        vec![Command::FailPendingReads, Command::CloseReplicationStreams],
        eng.output.take_commands()
    );

    Ok(())
}

#[test]
fn test_become_following_active_candidate_emits_close() -> anyhow::Result<()> {
    let mut eng = eng();
    eng.candidate = Some(Candidate::new(
        UTConfig::<()>::now(),
        Vote::new(3, 0),
        None,
        m01(),
        eng.state.progress_id_gen.clone(),
    ));
    eng.state.server_state = ServerState::Candidate;

    eng.vote_handler().become_following();

    assert_eq!(ServerState::Follower, eng.state.server_state);
    assert_no_leading_state(&eng);
    assert_eq!(
        vec![Command::FailPendingReads, Command::CloseReplicationStreams],
        eng.output.take_commands()
    );

    Ok(())
}

#[test]
fn test_become_following_active_pre_candidate_emits_close() -> anyhow::Result<()> {
    let mut eng = eng();
    eng.pre_candidate = Some(Candidate::new(
        UTConfig::<()>::now(),
        Vote::new(3, 0),
        None,
        m01(),
        eng.state.progress_id_gen.clone(),
    ));
    eng.state.server_state = ServerState::Candidate;

    eng.vote_handler().become_following();

    assert_eq!(ServerState::Follower, eng.state.server_state);
    assert_no_leading_state(&eng);
    assert_eq!(
        vec![Command::FailPendingReads, Command::CloseReplicationStreams],
        eng.output.take_commands()
    );

    Ok(())
}

#[test]
fn test_become_following_invalid_role_combination_emits_single_close() -> anyhow::Result<()> {
    let mut eng = eng();
    eng.testing_new_leader();
    eng.candidate = Some(Candidate::new(
        UTConfig::<()>::now(),
        Vote::new(3, 0),
        None,
        m01(),
        eng.state.progress_id_gen.clone(),
    ));
    eng.state.server_state = ServerState::Leader;

    eng.vote_handler().become_following();

    assert_eq!(ServerState::Follower, eng.state.server_state);
    assert_no_leading_state(&eng);
    assert_eq!(
        vec![Command::FailPendingReads, Command::CloseReplicationStreams],
        eng.output.take_commands()
    );

    Ok(())
}

#[test]
fn test_become_following_twice_emits_one_close() -> anyhow::Result<()> {
    let mut eng = eng();
    eng.testing_new_leader();
    eng.state.server_state = ServerState::Leader;

    eng.vote_handler().become_following();
    eng.vote_handler().become_following();

    assert_eq!(ServerState::Follower, eng.state.server_state);
    assert_no_leading_state(&eng);
    assert_eq!(
        vec![
            Command::FailPendingReads,
            Command::FailPendingReads,
            Command::CloseReplicationStreams,
        ],
        eng.output.take_commands()
    );

    Ok(())
}
