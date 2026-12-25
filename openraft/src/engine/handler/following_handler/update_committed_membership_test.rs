use std::sync::Arc;
use std::time::Duration;

use maplit::btreeset;

use crate::Membership;
use crate::MembershipState;
use crate::Vote;
use crate::core::ServerState;
use crate::engine::Engine;
use crate::engine::testing::UTConfig;
use crate::engine::testing::log_id;
use crate::storage::AtLogPosition;
use crate::type_config::TypeConfigExt;
use crate::type_config::alias::StoredMembershipOf;
use crate::utime::Leased;

fn m01() -> Membership<u64, ()> {
    Membership::<u64, ()>::new_with_defaults(vec![btreeset! {0,1}], [])
}

fn m23() -> Membership<u64, ()> {
    Membership::<u64, ()>::new_with_defaults(vec![btreeset! {2,3}], [])
}

fn m34() -> Membership<u64, ()> {
    Membership::<u64, ()>::new_with_defaults(vec![btreeset! {3,4}], [])
}

fn eng() -> Engine<UTConfig> {
    let mut eng = Engine::testing_default(0);
    eng.config.id = 2;
    eng.state.vote = Leased::new(
        UTConfig::<()>::now(),
        Duration::from_millis(500),
        Vote::new_committed(2, 1),
    );
    eng.state.membership_state = MembershipState::new(
        Arc::new(StoredMembershipOf::<UTConfig>::new(Some(log_id(1, 1, 1)), m01())),
        Arc::new(StoredMembershipOf::<UTConfig>::new(Some(log_id(2, 1, 3)), m23())),
    );

    eng.state.server_state = eng.calc_server_state();
    eng
}

#[test]
fn test_update_committed_membership_at_index_4() -> anyhow::Result<()> {
    // replace effective membership
    let mut eng = eng();

    let last_log = AtLogPosition::new(log_id(3, 1, 4), ());
    let membership = AtLogPosition::new(log_id(3, 1, 4), m34());
    eng.following_handler().membership_install_snapshot(&last_log, Some(&membership));

    assert_eq!(
        MembershipState::new(
            Arc::new(StoredMembershipOf::<UTConfig>::new(Some(log_id(3, 1, 4)), m34())),
            Arc::new(StoredMembershipOf::<UTConfig>::new(Some(log_id(3, 1, 4)), m34()))
        ),
        eng.state.membership_state
    );
    assert_eq!(ServerState::Learner, eng.state.server_state);
    assert_eq!(true, eng.output.take_commands().is_empty());

    Ok(())
}

#[test]
fn test_install_snapshot_without_membership_clears_covered_effective() {
    let mut eng = eng();
    let effective = eng.state.membership_state.effective().clone();
    eng.state.membership_state = MembershipState::new(Default::default(), effective);
    assert_eq!(ServerState::Follower, eng.state.server_state);

    tracing::info!(index = 3, "Install without membership at the effective entry's index");
    {
        let last_log = AtLogPosition::new(log_id(2, 1, 3), ());
        eng.following_handler().membership_install_snapshot(&last_log, None);

        assert_eq!(MembershipState::default(), eng.state.membership_state);
        assert_eq!(ServerState::Learner, eng.state.server_state);
    }
}
