//! Tests of the access to the leader state of an engine: `Engine::leader_mut()`,
//! `Engine::try_replication_handler()`, `EstablishHandler::establish()` and
//! `LeaderHandler::is_lease_valid()`.

use std::collections::BTreeSet;
use std::sync::Arc;
use std::time::Duration;

use maplit::btreeset;

use crate::Membership;
use crate::MembershipState;
use crate::Vote;
use crate::engine::Engine;
use crate::engine::testing::UTConfig;
use crate::engine::testing::log_id;
use crate::type_config::TypeConfigExt;
use crate::type_config::alias::StoredMembershipOf;
use crate::utime::Leased;

/// An engine for node 1, which holds the committed vote `(term, 1)`, in a membership of `voters`.
fn eng(term: u64, voters: BTreeSet<u64>) -> Engine<UTConfig> {
    let mut eng = Engine::testing_default(0);
    eng.state.enable_validation(false); // Disable validation for incomplete state
    eng.config.id = 1;
    eng.state.vote = Leased::new(
        UTConfig::<()>::now(),
        Duration::from_millis(500),
        Vote::new_committed(term, 1),
    );
    eng.state.log_ids.append(log_id(0, 1, 1));
    let membership = Membership::<u64, ()>::new_with_defaults(vec![voters], []);
    let stored = Arc::new(StoredMembershipOf::<UTConfig>::new(Some(log_id(0, 1, 1)), membership));
    eng.state.membership_state = MembershipState::new(stored.clone(), stored);
    eng
}

/// `leader_mut()` and `try_replication_handler()` give access only on a leader.
#[test]
fn test_leader_mut_and_replication_handler_need_a_leader() {
    let mut eng = eng(1, btreeset! {1, 2, 3});
    assert!(eng.leader_mut().is_none());
    assert!(eng.try_replication_handler().is_none());

    eng.testing_new_leader();
    assert!(eng.leader_mut().is_some());
    assert!(eng.try_replication_handler().is_some());
}

/// A candidate replaces a leader of a smaller vote, but not one of its own leader ID: that leader's
/// vote is committed, and so greater than the candidate's.
#[test]
fn test_establish_replaces_only_a_smaller_leader() {
    tracing::info!("--- an existing leader of the candidate's leader ID stays");
    {
        let mut eng = eng(2, btreeset! {1, 2, 3});
        eng.testing_new_leader();
        eng.new_candidate(Vote::new(2, 1));
        let candidate = eng.candidate.take().unwrap();

        assert!(eng.establish_handler().establish(candidate).is_none());
    }

    tracing::info!("--- an existing leader of a smaller vote is replaced");
    {
        let mut eng = eng(1, btreeset! {1, 2, 3});
        eng.testing_new_leader();
        eng.new_candidate(Vote::new(2, 1));
        let candidate = eng.candidate.take().unwrap();

        let leader = eng.establish_handler().establish(candidate).expect("a greater vote establishes");
        assert_eq!(
            Vote::new_committed(2, 1),
            leader.committed_vote_ref().clone().into_vote()
        );
    }
}

/// A leader that alone is a write quorum always holds its lease. Any other leader holds it only
/// for `leader_lease` after a quorum acknowledges it.
#[test]
fn test_is_lease_valid() -> anyhow::Result<()> {
    tracing::info!("--- a single voter holds its lease");
    {
        let mut eng = eng(1, btreeset! {1});
        eng.testing_new_leader();

        assert!(eng.try_leader_handler()?.is_lease_valid());
    }

    tracing::info!("--- a leader of three voters, with a lease of zero, does not");
    {
        let mut eng = eng(1, btreeset! {1, 2, 3});
        eng.config.timer_config.leader_lease = Duration::ZERO;
        eng.testing_new_leader();

        assert!(!eng.try_leader_handler()?.is_lease_valid());
    }

    Ok(())
}
