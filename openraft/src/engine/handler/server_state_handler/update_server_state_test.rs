use std::sync::Arc;
use std::time::Duration;

use maplit::btreeset;
use pretty_assertions::assert_eq;

use crate::Membership;
use crate::MembershipState;
use crate::ServerState;
use crate::Vote;
use crate::engine::Engine;
use crate::engine::testing::UTConfig;
use crate::engine::testing::log_id;
use crate::type_config::TypeConfigExt;
use crate::type_config::alias::StoredMembershipOf;
use crate::utime::Leased;

fn m01() -> Membership<u64, ()> {
    Membership::<u64, ()>::new_with_defaults(vec![btreeset! {0,1}], [])
}

fn m123() -> Membership<u64, ()> {
    Membership::<u64, ()>::new_with_defaults(vec![btreeset! {1,2,3}], [])
}

fn eng() -> Engine<UTConfig> {
    let mut eng = Engine::testing_default(0);
    eng.state.enable_validation(false); // Disable validation for incomplete state

    eng.config.id = 2;
    eng.state.vote = Leased::new(
        UTConfig::<()>::now(),
        Duration::from_millis(500),
        Vote::new_committed(2, 2),
    );
    eng.state.membership_state = MembershipState::new(
        Arc::new(StoredMembershipOf::<UTConfig>::new(Some(log_id(1, 1, 1)), m01())),
        Arc::new(StoredMembershipOf::<UTConfig>::new(Some(log_id(2, 1, 3)), m123())),
    );
    eng.state.server_state = eng.state.calc_server_state(&eng.config.id);

    eng
}
#[test]
fn test_update_server_state_if_changed() -> anyhow::Result<()> {
    //
    let mut eng = eng();
    let mut ssh = eng.server_state_handler();

    // Leader become follower
    {
        assert_eq!(ServerState::Leader, ssh.state.server_state);

        ssh.state.vote = Leased::new(UTConfig::<()>::now(), Duration::from_millis(500), Vote::new(2, 100));
        ssh.update_server_state_if_changed();

        assert_eq!(ServerState::Follower, ssh.state.server_state);
    }

    // A stale cached role is recalculated: the cached role starts as `Follower`, as the previous
    // phase left it, and node 2 gets a committed vote for itself while the new effective
    // membership lists it only as a learner. A learner that owns a committed vote is a leader,
    // so the cached role changes to `Leader`. An incumbent leader that keeps its role is tested
    // by `test_refresh_server_state_learner_leader`.
    {
        let effective = Arc::new(StoredMembershipOf::<UTConfig>::new(
            Some(log_id(3, 1, 4)),
            Membership::new_with_defaults(vec![btreeset! {1, 3}], [2]),
        ));
        ssh.state.vote = Leased::new(
            UTConfig::<()>::now(),
            Duration::from_millis(500),
            Vote::new_committed(2, 2),
        );
        ssh.state.server_state = ServerState::Follower;
        ssh.state.membership_state.set_effective(effective.clone());
        ssh.update_server_state_if_changed();

        assert_eq!(
            (ServerState::Leader, &Vote::new_committed(2, 2), effective.as_ref(),),
            (
                ssh.state.server_state,
                ssh.state.vote_ref(),
                ssh.state.membership_state.effective().as_ref(),
            )
        );
    }

    Ok(())
}
