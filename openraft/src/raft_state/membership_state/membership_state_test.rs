use std::sync::Arc;

use maplit::btreemap;
use maplit::btreeset;

use crate::BasicNode;
use crate::Membership;
use crate::StoredMembership;
use crate::engine::testing::UTConfig;
use crate::engine::testing::UtClid;
use crate::engine::testing::log_id;
use crate::errors::ChangeMembershipError;
use crate::errors::InProgress;
use crate::errors::NodeMetadataChanged;
use crate::errors::UnsupportedMembershipTransition;
use crate::raft_state::MembershipState;
use crate::type_config::alias::MembershipStateOf;
use crate::type_config::alias::StoredMembershipOf;

/// Create an Arc<StoredMembership>
fn effmem(term: u64, index: u64, m: Membership<u64, ()>) -> Arc<StoredMembershipOf<UTConfig>> {
    let lid = Some(log_id(term, 1, index));
    Arc::new(StoredMembershipOf::<UTConfig>::new(lid, m))
}

fn m1() -> Membership<u64, ()> {
    Membership::new_with_defaults(vec![btreeset! {1}], [])
}

fn m12() -> Membership<u64, ()> {
    Membership::new_with_defaults(vec![btreeset! {1,2}], [])
}

fn m123() -> Membership<u64, ()> {
    Membership::new_with_defaults(vec![btreeset! {1,2,3}], [])
}

fn m123_345() -> Membership<u64, ()> {
    Membership::new_with_defaults(vec![btreeset! {1,2,3}, btreeset! {3,4,5}], [])
}

#[test]
fn test_membership_state_roles_use_effective_config() {
    let committed = Membership::new_with_defaults(vec![btreeset! {1,7,8}], [6]);
    let effective = Membership::new_with_defaults(vec![btreeset! {1,2,3}, btreeset! {3,4,5}], [6, 7]);
    let state = MembershipStateOf::<UTConfig>::new(effmem(1, 1, committed), effmem(3, 4, effective));

    let campaigners = (0..=9).filter(|id| state.is_campaigner(id)).collect::<Vec<_>>();
    assert_eq!(vec![1, 2, 3, 4, 5], campaigners);
    let membership = state.effective().membership();
    let read_voters = (0..=9).filter(|id| membership.is_read_voter(id)).collect::<Vec<_>>();
    assert_eq!(vec![1, 2, 3, 4, 5], read_voters);
    let write_voters = (0..=9).filter(|id| membership.is_write_voter(id)).collect::<Vec<_>>();
    assert_eq!(vec![1, 2, 3, 4, 5], write_voters);
    let eligible_campaigners =
        (0..=9).filter(|id| state.is_campaigner_in_effective_or_committed(id)).collect::<Vec<_>>();
    assert_eq!(vec![1, 2, 3, 4, 5, 7, 8], eligible_campaigners);
}

#[test]
fn test_campaign_eligibility_ends_when_removal_commits() {
    let joint = Membership::new_with_defaults(vec![btreeset! {1,2,5}, btreeset! {2}], [3]);
    let final_membership = Membership::new_with_defaults(vec![btreeset! {2}], [1, 3]);
    let mut state = MembershipStateOf::<UTConfig>::new(effmem(1, 1, joint), effmem(1, 2, final_membership));

    tracing::info!("--- final keeps voter 2; committed joint still allows removed voters 1 and 5 to campaign");
    {
        let campaigners = (0..=6).filter(|id| state.is_campaigner(id)).collect::<Vec<_>>();
        assert_eq!(vec![2], campaigners);
        let membership = state.effective().membership();
        let read_voters = (0..=6).filter(|id| membership.is_read_voter(id)).collect::<Vec<_>>();
        assert_eq!(vec![2], read_voters);
        let write_voters = (0..=6).filter(|id| membership.is_write_voter(id)).collect::<Vec<_>>();
        assert_eq!(vec![2], write_voters);
        let eligible_campaigners =
            (0..=6).filter(|id| state.is_campaigner_in_effective_or_committed(id)).collect::<Vec<_>>();
        assert_eq!(vec![1, 2, 5], eligible_campaigners);
    }

    tracing::info!("--- committing the final membership ends only the removed voters' eligibility");
    {
        let committed = Some(log_id(1, 1, 2));
        state.commit(&committed);

        let campaigners = (0..=6).filter(|id| state.is_campaigner(id)).collect::<Vec<_>>();
        assert_eq!(vec![2], campaigners);
        let membership = state.effective().membership();
        let read_voters = (0..=6).filter(|id| membership.is_read_voter(id)).collect::<Vec<_>>();
        assert_eq!(vec![2], read_voters);
        let write_voters = (0..=6).filter(|id| membership.is_write_voter(id)).collect::<Vec<_>>();
        assert_eq!(vec![2], write_voters);
        let eligible_campaigners =
            (0..=6).filter(|id| state.is_campaigner_in_effective_or_committed(id)).collect::<Vec<_>>();
        assert_eq!(vec![2], eligible_campaigners);
    }
}

#[test]
fn test_membership_roles_revert_when_pending_config_is_truncated() {
    let committed = Membership::new_with_defaults(vec![btreeset! {1,2}], [3, 4]);
    let effective = Membership::new_with_defaults(vec![btreeset! {2,3}], [1, 4]);
    let mut state = MembershipStateOf::<UTConfig>::new(effmem(1, 1, committed), effmem(1, 2, effective));

    let reverted = state.truncate(2);
    let expected = Some(state.committed().clone());
    assert_eq!(expected, reverted);
    let campaigners = (0..=5).filter(|id| state.is_campaigner(id)).collect::<Vec<_>>();
    assert_eq!(vec![1, 2], campaigners);
    let membership = state.effective().membership();
    let read_voters = (0..=5).filter(|id| membership.is_read_voter(id)).collect::<Vec<_>>();
    assert_eq!(vec![1, 2], read_voters);
    let write_voters = (0..=5).filter(|id| membership.is_write_voter(id)).collect::<Vec<_>>();
    assert_eq!(vec![1, 2], write_voters);
    let eligible_campaigners =
        (0..=5).filter(|id| state.is_campaigner_in_effective_or_committed(id)).collect::<Vec<_>>();
    assert_eq!(vec![1, 2], eligible_campaigners);
}

#[test]
fn test_membership_state_update_committed() -> anyhow::Result<()> {
    let new = || {
        MembershipStateOf::<UTConfig>::new(
            Arc::new(StoredMembershipOf::<UTConfig>::new(Some(log_id(2, 1, 2)), m1())),
            Arc::new(StoredMembershipOf::<UTConfig>::new(Some(log_id(3, 1, 4)), m123_345())),
        )
    };
    let stored = |log_id, membership| Arc::new(StoredMembershipOf::<UTConfig>::new(Some(log_id), membership));

    // Smaller new committed won't take effect.
    {
        let mut x = new();
        x.install_membership_snapshot(stored(log_id(1, 1, 1), m12()), 1);
        assert_eq!(&Some(log_id(2, 1, 2)), x.committed().log_id());
        assert_eq!(&Some(log_id(3, 1, 4)), x.effective().log_id());
    }

    // Update committed, not effective.
    {
        let mut x = new();
        x.install_membership_snapshot(stored(log_id(2, 1, 3), m12()), 3);
        assert_eq!(&Some(log_id(2, 1, 3)), x.committed().log_id());
        assert_eq!(&Some(log_id(3, 1, 4)), x.effective().log_id());
    }

    // Update both: the snapshot holds the local effective entry, which a log ID identifies with
    // its membership, so that entry becomes committed without new contents.
    {
        let mut x = new();
        let local_effective = x.effective().clone();
        x.install_membership_snapshot(stored(log_id(3, 1, 4), m123_345()), 4);
        assert_eq!(
            MembershipStateOf::<UTConfig>::new(local_effective.clone(), local_effective),
            x
        );
    }

    // Update both, greater log_id.index should update the effective.
    // Because leader may have a smaller log_id that is committed.
    {
        let mut x = new();
        x.install_membership_snapshot(stored(log_id(2, 1, 5), m12()), 5);
        assert_eq!(&Some(log_id(2, 1, 5)), x.committed().log_id());
        assert_eq!(&Some(log_id(2, 1, 5)), x.effective().log_id());
        assert_eq!(&m12(), x.effective().membership());
    }

    Ok(())
}

#[test]
fn test_install_membership_snapshot_resets_purged_effective() -> anyhow::Result<()> {
    let snapshot_membership = effmem(5, 4, m12());
    let mut ms = MembershipStateOf::<UTConfig>::new(effmem(2, 2, m1()), effmem(4, 8, m123_345()));

    ms.install_membership_snapshot(snapshot_membership.clone(), 9);

    assert_eq!(
        MembershipStateOf::<UTConfig>::new(snapshot_membership.clone(), snapshot_membership),
        ms
    );

    Ok(())
}

#[test]
fn test_install_membership_snapshot_resets_effective_at_purge_boundary() -> anyhow::Result<()> {
    let snapshot_membership = effmem(5, 4, m12());
    let mut ms = MembershipStateOf::<UTConfig>::new(effmem(2, 2, m1()), effmem(4, 8, m123_345()));

    ms.install_membership_snapshot(snapshot_membership.clone(), 8);

    assert_eq!(
        MembershipStateOf::<UTConfig>::new(snapshot_membership.clone(), snapshot_membership),
        ms
    );

    Ok(())
}

#[test]
fn test_install_membership_snapshot_keeps_uncovered_effective() -> anyhow::Result<()> {
    let snapshot_membership = effmem(2, 4, m12());
    let local_effective = effmem(4, 8, m123_345());
    let mut ms = MembershipStateOf::<UTConfig>::new(snapshot_membership.clone(), local_effective.clone());

    ms.install_membership_snapshot(snapshot_membership.clone(), 7);

    assert_eq!(
        MembershipStateOf::<UTConfig>::new(snapshot_membership, local_effective),
        ms
    );

    Ok(())
}

#[test]
fn test_membership_state_append() -> anyhow::Result<()> {
    let new = || MembershipStateOf::<UTConfig>::new(effmem(2, 2, m1()), effmem(3, 4, m123_345()));

    let mut ms = new();
    ms.append(effmem(4, 5, m12()));

    assert_eq!(&Some(log_id(3, 1, 4)), ms.committed().log_id());
    assert_eq!(&Some(log_id(4, 1, 5)), ms.effective().log_id());
    assert_eq!(&m12(), ms.effective().membership());

    Ok(())
}

#[test]
fn test_membership_state_commit() -> anyhow::Result<()> {
    let new = || MembershipStateOf::<UTConfig>::new(effmem(2, 2, m1()), effmem(3, 4, m123_345()));

    // Less than committed
    {
        let mut ms = new();
        ms.commit(&Some(log_id(1, 1, 1)));
        assert_eq!(&Some(log_id(2, 1, 2)), ms.committed().log_id());
        assert_eq!(&Some(log_id(3, 1, 4)), ms.effective().log_id());
    }

    // Equal committed
    {
        let mut ms = new();
        ms.commit(&Some(log_id(2, 1, 2)));
        assert_eq!(&Some(log_id(2, 1, 2)), ms.committed().log_id());
        assert_eq!(&Some(log_id(3, 1, 4)), ms.effective().log_id());
    }

    // Greater than committed, smaller than effective
    {
        let mut ms = new();
        ms.commit(&Some(log_id(2, 1, 3)));
        assert_eq!(&Some(log_id(2, 1, 2)), ms.committed().log_id());
        assert_eq!(&Some(log_id(3, 1, 4)), ms.effective().log_id());
    }

    // Greater than committed, equal effective
    {
        let mut ms = new();
        ms.commit(&Some(log_id(3, 1, 4)));
        assert_eq!(&Some(log_id(3, 1, 4)), ms.committed().log_id());
        assert_eq!(&Some(log_id(3, 1, 4)), ms.effective().log_id());
    }

    // Greater than effective
    {
        let mut ms = new();
        ms.commit(&Some(log_id(3, 1, 5)));
        assert_eq!(&Some(log_id(3, 1, 4)), ms.committed().log_id());
        assert_eq!(&Some(log_id(3, 1, 4)), ms.effective().log_id());
    }

    // Commit again: the effective membership is already committed; committed stays unchanged.
    {
        let mut ms = new();
        ms.commit(&Some(log_id(3, 1, 4)));
        ms.commit(&Some(log_id(3, 1, 5)));
        assert_eq!(&Some(log_id(3, 1, 4)), ms.committed().log_id());
        assert_eq!(&Some(log_id(3, 1, 4)), ms.effective().log_id());
    }

    // Initial state: both log ids are None; committed stays None.
    {
        let mut ms = MembershipStateOf::<UTConfig>::default();
        ms.commit(&Some(log_id(1, 1, 1)));
        assert_eq!(&None, ms.committed().log_id());
        assert_eq!(&None, ms.effective().log_id());
    }

    Ok(())
}

#[test]
fn test_membership_state_truncate() -> anyhow::Result<()> {
    let new = || MembershipStateOf::<UTConfig>::new(effmem(2, 2, m1()), effmem(3, 4, m123_345()));

    {
        let mut ms = new();
        let res = ms.truncate(5);
        assert!(res.is_none());
        assert_eq!(&Some(log_id(2, 1, 2)), ms.committed().log_id());
        assert_eq!(&Some(log_id(3, 1, 4)), ms.effective().log_id());
    }

    {
        let mut ms = new();
        let res = ms.truncate(4);
        assert_eq!(&Some(log_id(2, 1, 2)), res.unwrap().log_id());
        assert_eq!(&Some(log_id(2, 1, 2)), ms.committed().log_id());
        assert_eq!(&Some(log_id(2, 1, 2)), ms.effective().log_id());
    }

    {
        let mut ms = new();
        let res = ms.truncate(3);
        assert_eq!(&Some(log_id(2, 1, 2)), res.unwrap().log_id());
        assert_eq!(&Some(log_id(2, 1, 2)), ms.committed().log_id());
        assert_eq!(&Some(log_id(2, 1, 2)), ms.effective().log_id());
    }

    Ok(())
}

/// A `MembershipState` whose effective membership is committed, so that
/// `validate_append_membership()` gets past its `ensure_committed()` check.
fn committed_state(m: Membership<u64, ()>) -> MembershipStateOf<UTConfig> {
    let stored = effmem(3, 4, m);
    MembershipStateOf::<UTConfig>::new(stored.clone(), stored)
}

/// The same as [`committed_state`], for a `Node` type that carries metadata.
fn committed_node_state(m: Membership<u64, BasicNode>) -> MembershipState<UtClid, Membership<u64, BasicNode>> {
    let stored = Arc::new(StoredMembership::new(Some(log_id(3, 1, 4)), m));
    MembershipState::new(stored.clone(), stored)
}

#[test]
fn test_validate_append_membership_in_progress() -> anyhow::Result<()> {
    let ms = MembershipStateOf::<UTConfig>::new(effmem(2, 2, m1()), effmem(3, 4, m123()));

    let got = ms.validate_append_membership::<anyerror::AnyError>(&m123()).unwrap_err();

    let want = ChangeMembershipError::InProgress(InProgress {
        committed: Some(log_id(2, 1, 2)),
        membership_log_id: Some(log_id(3, 1, 4)),
    });
    assert_eq!(want, got);

    Ok(())
}

#[test]
fn test_validate_append_membership_accepts_one_voter_change() -> anyhow::Result<()> {
    let ms = committed_state(m123());

    let proposed = Membership::new_with_defaults(vec![btreeset! {1,2,3,4}], []);
    assert_eq!(Ok(()), ms.validate_append_membership::<anyerror::AnyError>(&proposed));

    Ok(())
}

#[test]
fn test_validate_append_membership_unsupported_transition() -> anyhow::Result<()> {
    let ms = committed_state(m123());
    let before = ms.clone();

    let proposed = Membership::new_with_defaults(vec![btreeset! {2,3,4}], []);
    let got = ms.validate_append_membership::<anyerror::AnyError>(&proposed).unwrap_err();

    let want = ChangeMembershipError::UnsupportedMembershipTransition(UnsupportedMembershipTransition {
        previous: "{voters:[{1:(),2:(),3:()}], learners:[]}".to_string(),
        proposed: "{voters:[{2:(),3:(),4:()}], learners:[]}".to_string(),
    });
    assert_eq!(want, got);
    assert_eq!(before, ms);

    Ok(())
}

#[test]
fn test_validate_append_membership_node_metadata() -> anyhow::Result<()> {
    let node = |addr: &str| BasicNode::new(addr);
    let voters = || vec![btreeset! {1,2}];
    let previous = Membership::new(voters(), btreemap! {1=>node("a"), 2=>node("b"), 3=>node("c")})?;

    let ms = committed_node_state(previous);
    let before = ms.clone();

    let unchanged = Membership::new(voters(), btreemap! {1=>node("a"), 2=>node("b"), 3=>node("c")})?;
    assert_eq!(Ok(()), ms.validate_append_membership::<anyerror::AnyError>(&unchanged));

    // Node 4 is new to this cluster, so its metadata is not a change.
    let added = Membership::new(
        voters(),
        btreemap! {1=>node("a"), 2=>node("b"), 3=>node("c"), 4=>node("d")},
    )?;
    assert_eq!(Ok(()), ms.validate_append_membership::<anyerror::AnyError>(&added));

    let voter_changed = Membership::new(voters(), btreemap! {1=>node("a"), 2=>node("b2"), 3=>node("c")})?;
    let got = ms.validate_append_membership::<anyerror::AnyError>(&voter_changed).unwrap_err();
    assert_eq!(
        ChangeMembershipError::NodeMetadataChanged(NodeMetadataChanged { node_id: 2 }),
        got
    );

    let learner_changed = Membership::new(voters(), btreemap! {1=>node("a"), 2=>node("b"), 3=>node("c3")})?;
    let got = ms.validate_append_membership::<anyerror::AnyError>(&learner_changed).unwrap_err();
    assert_eq!(
        ChangeMembershipError::NodeMetadataChanged(NodeMetadataChanged { node_id: 3 }),
        got
    );

    assert_eq!(before, ms);

    Ok(())
}

#[test]
fn test_membership_state_display() {
    let state = MembershipState::new(effmem(1, 1, m1()), effmem(2, 2, m12()));
    assert_eq!(
        "MembershipState{committed: {log_id:T1-N1.1, {voters:[{1:()}], learners:[]}}, \
         effective: {log_id:T2-N1.2, {voters:[{1:(),2:()}], learners:[]}}}",
        state.to_string()
    );
}

/// The committed membership cannot be after the effective one.
#[test]
fn test_membership_state_validate_rejects_committed_after_effective() {
    let m = || Membership::<u64, ()>::new_with_defaults(vec![btreeset! {1, 2}], []);
    let committed = Arc::new(StoredMembership::new(Some(log_id(1, 0, 3)), m()));
    let effective = Arc::new(StoredMembership::new(Some(log_id(1, 0, 2)), m()));

    let state = MembershipState::<UtClid, Membership<u64, ()>>::new(committed, effective);

    assert!(validit::Validate::validate(&state).is_err());
}
