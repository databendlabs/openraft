use std::collections::BTreeMap;
use std::collections::BTreeSet;
use std::sync::Arc;

use maplit::btreemap;
use maplit::btreeset;
use openraft::Node;
use openraft::errors::EmptyMembership;
use openraft::errors::MembershipError;
use openraft::errors::NodeNotFound;
use openraft::errors::Operation;
use openraft::membership::NodeRef;
use openraft::membership::NodeRole;
use openraft::membership::RaftMembership;
use openraft::membership::RaftMembershipEdit;
use openraft::membership::RaftMembershipEditOps;
use openraft::type_config::alias::MembershipOf;

use crate::ThresholdChange;
use crate::ThresholdMembership;
use crate::errors::InvalidThresholds;
use crate::errors::ThresholdMembershipError;
use crate::quorum::Joint;
use crate::quorum::QuorumIntersection;
use crate::quorum::QuorumSet;
use crate::quorum::ThresholdQuorumSet;
use crate::quorum::testing::all_subsets;

/// Returns a membership whose only config holds `voters` with this write size and `()` nodes.
fn threshold(voters: BTreeSet<u64>, write_size: u64) -> ThresholdMembership<u64, ()> {
    let nodes = voters.clone();
    ThresholdMembership::new(voters, write_size, nodes).unwrap()
}

/// Builds a joint membership for tests from both sets of quorum rules and nodes.
fn joint_membership(
    left: &ThresholdMembership<u64, ()>,
    right: &ThresholdMembership<u64, ()>,
) -> ThresholdMembership<u64, ()> {
    let read = left.read.joint_with(&right.read);
    let write = left.write.joint_with(&right.write);
    let mut nodes = left.nodes.clone();
    nodes.extend(right.nodes.clone());
    ThresholdMembership { read, write, nodes }
}

/// Returns the error that `ThresholdMembership` returns for sizes that do not fit its voters.
fn invalid_thresholds(voter_count: u64, write_size: u64) -> ThresholdMembershipError<u64> {
    let invalid = InvalidThresholds {
        voter_count,
        write_size,
    };
    ThresholdMembershipError::InvalidThresholds(invalid)
}

/// Returns the sets in `subsets` that `quorum_set` accepts, in their order.
fn accepted(quorum_set: &Joint<ThresholdQuorumSet<u64>>, subsets: &[BTreeSet<u64>]) -> Vec<BTreeSet<u64>> {
    let mut accepted = vec![];
    for subset in subsets {
        let is_quorum = quorum_set.is_quorum(subset.iter());
        if is_quorum {
            accepted.push(subset.clone());
        }
    }
    accepted
}

/// Returns whether the read rule and the write rule of each config share one voter set.
fn shares_voter_sets<N>(membership: &ThresholdMembership<u64, N>) -> bool
where N: Node {
    for (read, write) in membership.configs() {
        let shared = Arc::ptr_eq(read.id_set(), write.id_set());
        if !shared {
            return false;
        }
    }
    true
}

#[test]
fn test_new() {
    let voters = btreeset! {1, 2, 3, 4, 5};

    // Each write size determines the minimum intersecting read size.
    for (read_size, write_size) in [(4, 2), (2, 4), (3, 3), (5, 1)] {
        let membership = threshold(voters.clone(), write_size);

        let got = membership.to_string();
        let want =
            format!("{{voters:[{{1:(),2:(),3:(),4:(),5:()}} read={read_size} write={write_size}], learners:[]}}");
        assert_eq!(want, got);

        let shared = shares_voter_sets(&membership);
        assert!(shared);
    }

    for write_size in [0, 6, u64::MAX] {
        let res = ThresholdMembership::<u64, ()>::new(voters.clone(), write_size, voters.clone());
        let want = Err(invalid_thresholds(5, write_size));
        assert_eq!(want, res);
    }

    let res = ThresholdMembership::<u64, ()>::new(BTreeSet::new(), 1, BTreeSet::new());
    let want = Err(invalid_thresholds(0, 1));
    assert_eq!(want, res);

    // Voter 3 has no node.
    let res = ThresholdMembership::<u64, ()>::new(btreeset! {1, 2, 3}, 2, btreeset! {1, 2});
    let want = Err(ThresholdMembershipError::NodeNotFound(NodeNotFound::new(
        3,
        Operation::None,
    )));
    assert_eq!(want, res);
}

#[test]
fn test_every_write_size_derives_minimum_intersecting_read_quorums() {
    for voter_count in 1..=6 {
        let voters: BTreeSet<u64> = (1..=voter_count).collect();
        let subsets = all_subsets(&voters);
        for write_size in 1..=voter_count {
            let membership = threshold(voters.clone(), write_size);
            let minimum_read = (voter_count - write_size + 1) as usize;
            let read_subsets = subsets.iter().filter(|ids| ids.len() >= minimum_read);
            let expected_reads: Vec<_> = read_subsets.cloned().collect();
            let actual_reads = accepted(&membership.read_quorum_set(), &subsets);
            assert_eq!(
                expected_reads, actual_reads,
                "voters={voter_count}, write_size={write_size}"
            );
            let write_subsets = subsets.iter().filter(|ids| ids.len() >= write_size as usize);
            let expected_writes: Vec<_> = write_subsets.cloned().collect();
            let actual_writes = accepted(&membership.write_quorum_set(), &subsets);
            assert_eq!(
                expected_writes, actual_writes,
                "voters={voter_count}, write_size={write_size}"
            );
        }
    }
}

#[test]
fn test_quorum_sets_accept_read_size_and_write_size_voters() {
    let voters = btreeset! {1, 2, 3, 4, 5};
    let subsets = all_subsets(&voters);
    let membership = threshold(voters, 2);

    // 5 subsets hold 4 voters, and 1 holds all 5.
    let read_accepted = accepted(&membership.read_quorum_set(), &subsets);
    let want = subsets.iter().filter(|subset| subset.len() >= 4).cloned().collect::<Vec<_>>();
    assert_eq!(6, want.len());
    assert_eq!(want, read_accepted);

    // Only the empty set and the 5 single voters are not write quorums.
    let write_accepted = accepted(&membership.write_quorum_set(), &subsets);
    let want = subsets.iter().filter(|subset| subset.len() >= 2).cloned().collect::<Vec<_>>();
    assert_eq!(26, want.len());
    assert_eq!(want, write_accepted);
}

#[test]
fn test_read_quorums_may_be_disjoint() {
    let membership = threshold(btreeset! {1, 2, 3, 4, 5}, 4);

    // A read quorum must intersect only the write quorums, so the disjoint {1,2} and {3,4} are
    // both read quorums.
    let first = membership.read_quorum_set().is_quorum([1, 2].iter());
    assert!(first);
    let second = membership.read_quorum_set().is_quorum([3, 4].iter());
    assert!(second);
}

#[test]
fn test_transition_between_sizes() {
    let voters = btreeset! {1, 2, 3, 4, 5};
    let subsets = all_subsets(&voters);
    let m42 = threshold(voters.clone(), 2);
    let m33 = threshold(voters.clone(), 3);
    let m24 = threshold(voters, 4);

    // Increasing the write size lowers the read size, so the old writes may miss new reads.
    for target in [&m33, &m24] {
        let read = m42.read_quorum_set();
        let write = target.write_quorum_set();
        let intersects = read.intersects_with(&write);
        assert_eq!(Some(true), intersects);

        let write = m42.write_quorum_set();
        let read = target.read_quorum_set();
        let intersects = write.intersects_with(&read);
        assert_eq!(Some(false), intersects);
    }

    // A quorum of the joint is a quorum of both configs, so it needs 4 voters for reads and for
    // writes.
    let joint = joint_membership(&m42, &m24);
    let want = subsets.iter().filter(|subset| subset.len() >= 4).cloned().collect::<Vec<_>>();
    let read_accepted = accepted(&joint.read_quorum_set(), &subsets);
    assert_eq!(want, read_accepted);
    let write_accepted = accepted(&joint.write_quorum_set(), &subsets);
    assert_eq!(want, write_accepted);
}

#[test]
fn test_apply() {
    let voters = btreeset! {1, 2, 3, 4, 5};
    let m42 = threshold(voters.clone(), 2);

    // A change of the sizes keeps the voters.
    let change = ThresholdChange::write_size(4);
    let res = change.apply(&m42, true);
    let want = Ok(threshold(voters.clone(), 4));
    assert_eq!(want, res);

    // A change of the voters keeps the write size and derives the new read size.
    let change = ThresholdChange::voters(btreeset! {1, 2, 3, 4});
    let res = change.apply(&m42, true);
    let want = ThresholdMembership::new(btreeset! {1, 2, 3, 4}, 2, voters.clone());
    let want = want.map_err(MembershipError::from);
    assert_eq!(want, res);

    let change = <ThresholdChange<u64, ()> as RaftMembershipEditOps<ThresholdMembership<u64, ()>>>::add_learner(6, ());
    let res = change.apply(&m42, true);
    let want = ThresholdMembership::new(voters.clone(), 2, btreeset! {1, 2, 3, 4, 5, 6});
    let want = want.map_err(MembershipError::from);
    assert_eq!(want, res);

    // Removing a learner drops its node. Removing a voter fails, because every voter needs a node.
    let m42_with_six = ThresholdMembership::<u64, ()>::new(voters.clone(), 2, btreeset! {1, 2, 3, 4, 5, 6}).unwrap();
    let change = ThresholdChange {
        remove_nodes: btreeset! {6},
        ..ThresholdChange::default()
    };
    let res = change.apply(&m42_with_six, true);
    let want = Ok(m42.clone());
    assert_eq!(want, res);

    let change = ThresholdChange {
        remove_nodes: btreeset! {5},
        ..ThresholdChange::default()
    };
    let res = change.apply(&m42, true);
    let want = Err(MembershipError::from(NodeNotFound::new(5, Operation::None)));
    assert_eq!(want, res);

    // Growing the voter set keeps the write size and raises the read size automatically.
    let m22 = ThresholdMembership::<u64, ()>::new(btreeset! {1, 2, 3}, 2, voters.clone()).unwrap();
    let add_four_five = ThresholdChange::voters(voters.clone());

    let change = add_four_five.clone();
    let res = change.apply(&m22, true);
    let want = Ok(threshold(voters.clone(), 2));
    assert_eq!(want, res);

    let change = add_four_five.with_write_size(3);
    let res = change.apply(&m22, true);
    let want = Ok(threshold(voters.clone(), 3));
    assert_eq!(want, res);

    // Removing too many voters needs an explicit reduction in the write size.
    let m24 = threshold(voters.clone(), 4);
    let remove = ThresholdChange::voters(btreeset! {1, 2, 3});
    let change = remove.clone();
    let res = change.apply(&m24, true);
    let want = Err(MembershipError::from(invalid_thresholds(3, 4)));
    assert_eq!(want, res);
    let change = remove.with_write_size(3);
    let res = change.apply(&m24, true);
    let want = ThresholdMembership::new(btreeset! {1, 2, 3}, 3, voters.clone());
    let want = want.map_err(MembershipError::from);
    assert_eq!(want, res);

    // An edit of a joint membership keeps its target's write size unless it changes it.
    let joint = joint_membership(&m42, &threshold(voters.clone(), 4));
    let remaining = btreeset! {1, 2, 3, 4};
    let change = ThresholdChange::voters(remaining.clone());
    let res = change.apply(&joint, true);
    let want = ThresholdMembership::new(remaining, 4, voters);
    let want = want.map_err(MembershipError::from);
    assert_eq!(want, res);

    // A membership with no config has no target to change.
    let empty = ThresholdMembership::<u64, ()>::default();
    let change = ThresholdChange::write_size(1);
    let res = change.apply(&empty, true);
    let want = Err(MembershipError::EmptyMembership(EmptyMembership {}));
    assert_eq!(want, res);
}

#[test]
fn test_apply_keeps_metadata_and_removes_added_nodes() {
    let nodes = btreemap! {1 => 10, 2 => 20, 3 => 30, 4 => 40};
    let membership = ThresholdMembership::<u64, u64>::new(btreeset! {1, 2, 3}, 2, nodes).unwrap();
    let change = ThresholdChange {
        add_nodes: btreemap! {1 => 11, 4 => 41, 5 => 51, 6 => 61},
        remove_nodes: btreeset! {4, 5},
        ..ThresholdChange::default()
    };
    let got = change.apply(&membership, true);
    let nodes = btreemap! {1 => 10, 2 => 20, 3 => 30, 6 => 61};
    let want = ThresholdMembership::new(btreeset! {1, 2, 3}, 2, nodes);
    let want = want.map_err(MembershipError::from);
    assert_eq!(want, got);
}

#[test]
fn test_joint_with_keeps_new_nodes_and_old_voters() {
    // Learner 4 replaces voter 1, and the new config no longer holds learner 5.
    let old = ThresholdMembership::<u64, ()>::new(btreeset! {1, 2, 3}, 2, btreeset! {1, 2, 3, 4, 5}).unwrap();
    let new = ThresholdMembership::<u64, ()>::new(btreeset! {2, 3, 4}, 1, btreeset! {2, 3, 4}).unwrap();

    let joint = old.joint_with(&new);
    let want = ThresholdMembership {
        read: old.read.joint_with(&new.read),
        write: old.write.joint_with(&new.write),
        nodes: btreemap! {1 => (), 2 => (), 3 => (), 4 => ()},
    };
    assert_eq!(want, joint);
    let shared = shares_voter_sets(&joint);
    assert!(shared);

    // The edit drops voter 1 when it does not retain removed voters, and keeps existing learner 5.
    let change = ThresholdChange::voters(btreeset! {2, 3, 4}).with_write_size(1);
    let dropped = change.apply(&old, false).unwrap();
    let want = ThresholdMembership::<u64, ()>::new(btreeset! {2, 3, 4}, 1, btreeset! {2, 3, 4, 5}).unwrap();
    assert_eq!(want, dropped);
}

#[test]
fn test_get_node() {
    let membership = ThresholdMembership::<u64, ()>::new(btreeset! {1, 2, 3}, 2, btreeset! {1, 2, 3, 4}).unwrap();

    let voter = membership.get_node(&3);
    let want = Some(NodeRef {
        node: &(),
        role: NodeRole::Campaigner | NodeRole::ReceiveLogs,
        is_read_voter: true,
        is_write_voter: true,
    });
    assert_eq!(want, voter);

    let learner = membership.get_node(&4);
    let want = Some(NodeRef {
        node: &(),
        role: NodeRole::ReceiveLogs,
        is_read_voter: false,
        is_write_voter: false,
    });
    assert_eq!(want, learner);

    let absent = membership.get_node(&5);
    assert_eq!(None, absent);

    let ids = membership.node_ids().collect::<Vec<_>>();
    assert_eq!(vec![1, 2, 3, 4], ids);
}

#[test]
fn test_edit_of_joint_respects_retention_and_preserves_learner_metadata() {
    let nodes = btreemap! {1 => 10, 2 => 20, 3 => 30, 4 => 40, 5 => 50, 6 => 60};
    let old = ThresholdMembership::<u64, u64>::new(btreeset! {1, 2, 3}, 2, nodes.clone()).unwrap();
    let target = ThresholdMembership::new(btreeset! {3, 4, 5}, 2, nodes.clone()).unwrap();
    let joint = old.joint_with(&target);
    for retain in [true, false] {
        let change = ThresholdChange::voters(btreeset! {4, 5});
        let got = change.apply(&joint, retain).unwrap();
        let target_nodes = if retain {
            nodes.clone()
        } else {
            btreemap! {4 => 40, 5 => 50, 6 => 60}
        };
        let want = ThresholdMembership::new(btreeset! {4, 5}, 2, target_nodes).unwrap();
        assert_eq!(want, got);
    }
}

#[test]
fn test_node_change_of_joint_keeps_every_config() {
    type Change = ThresholdChange<u64, u64>;
    let add_learner = <Change as RaftMembershipEditOps<ThresholdMembership<u64, u64>>>::add_learner;

    // The two configs have distinct write sizes: (read=2, write=2) and (read=1, write=3).
    let nodes = btreemap! {1 => 10, 2 => 20, 3 => 30, 4 => 40, 5 => 50, 6 => 60};
    let old = ThresholdMembership::<u64, u64>::new(btreeset! {1, 2, 3}, 2, nodes.clone()).unwrap();
    let goal = ThresholdMembership::new(btreeset! {3, 4, 5}, 3, nodes).unwrap();
    let joint = old.joint_with(&goal);
    let want = "{voters:[{1:10,2:20,3:30} read=2 write=2,{3:30,4:40,5:50} read=1 write=3], learners:[6:60]}";
    assert_eq!(want, joint.to_string());

    // Adding learner 7 keeps both configs, so voters 1 and 2 of the earlier config stay voters.
    for retain in [true, false] {
        let got = add_learner(7, 70).apply(&joint, retain).unwrap();
        let mut want = joint.clone();
        want.nodes.insert(7, 70);
        assert_eq!(want, got, "retain={retain}");
        let shared = shares_voter_sets(&got);
        assert!(shared);
    }

    // Adding a voter of the earlier config, or an existing learner, keeps its role and metadata.
    for node_id in [1, 6] {
        let got = add_learner(node_id, 0).apply(&joint, true);
        assert_eq!(Ok(joint.clone()), got, "node_id={node_id}");
    }

    // Removing a learner keeps both configs. Removing a voter of the earlier config fails.
    let change = Change {
        remove_nodes: btreeset! {6},
        ..Change::default()
    };
    let got = change.apply(&joint, true).unwrap();
    let mut want = joint.clone();
    want.nodes.remove(&6);
    assert_eq!(want, got);

    let change = Change {
        remove_nodes: btreeset! {1},
        ..Change::default()
    };
    let got = change.apply(&joint, true);
    let want = Err(MembershipError::from(NodeNotFound::new(1, Operation::None)));
    assert_eq!(want, got);

    // A change of the write size still gives the target only the last config.
    let got = Change::write_size(2).apply(&joint, true).unwrap();
    let want = "{voters:[{3:30,4:40,5:50} read=2 write=2], learners:[1:10,2:20,6:60]}";
    assert_eq!(want, got.to_string());
}

#[test]
fn test_from_node_map() {
    // Four voters default to write=3, with the minimum intersecting read=2.
    let nodes: BTreeMap<u64, ()> = btreemap! {1 => (), 2 => (), 3 => (), 4 => ()};
    let membership = ThresholdMembership::from(nodes);

    let want = threshold(btreeset! {1, 2, 3, 4}, 3);
    assert_eq!(want, membership);

    let empty = ThresholdMembership::<u64, ()>::from(BTreeMap::new());
    let want = ThresholdMembership::default();
    assert_eq!(want, empty);
}

#[test]
fn test_display() {
    let voters = btreeset! {1, 2, 3, 4, 5};
    let nodes = btreeset! {1, 2, 3, 4, 5, 6};
    let m42 = ThresholdMembership::<u64, ()>::new(voters.clone(), 2, nodes.clone()).unwrap();

    let got = m42.to_string();
    assert_eq!(
        "{voters:[{1:(),2:(),3:(),4:(),5:()} read=4 write=2], learners:[6:()]}",
        got
    );

    // Config i pairs read rule i with write rule i, so the two configs print different sizes.
    let m24 = ThresholdMembership::<u64, ()>::new(voters, 4, nodes).unwrap();
    let joint = joint_membership(&m42, &m24);
    let got = joint.to_string();
    let want = "{voters:[{1:(),2:(),3:(),4:(),5:()} read=4 write=2,{1:(),2:(),3:(),4:(),5:()} read=2 write=4], \
                learners:[6:()]}";
    assert_eq!(want, got);

    let change = ThresholdChange::<u64, ()>::write_size(4);
    let got = change.to_string();
    assert_eq!("{add_nodes: {}, voters: None, write_size: 4, remove_nodes: {}}", got);
}

#[cfg(feature = "serde")]
#[test]
fn test_serde() {
    let membership = threshold(btreeset! {1, 2, 3, 4, 5}, 2);

    let json = serde_json::to_string(&membership).unwrap();
    let want = r#"{"write":{"parts":[{"ids":[1,2,3,4,5],"quorum_size":2}]},"nodes":{"1":null,"2":null,"3":null,"4":null,"5":null}}"#;
    assert_eq!(want, json);

    // Decoding gives the two rules of a config one voter set again.
    let decoded = serde_json::from_str::<ThresholdMembership<u64, ()>>(&json).unwrap();
    assert_eq!(membership, decoded);
    let shared = shares_voter_sets(&decoded);
    assert!(shared);

    let empty = r#"{"write":{"parts":[]},"nodes":{}}"#;
    let decoded = serde_json::from_str::<ThresholdMembership<u64, ()>>(empty).unwrap();
    let want = ThresholdMembership::default();
    assert_eq!(want, decoded);
}

#[cfg(feature = "serde")]
#[test]
fn test_binary_roundtrip_rebuilds_joint_read_rules() {
    let first = threshold(btreeset! {1, 2, 3, 4}, 3);
    let second = threshold(btreeset! {2, 3, 4, 5, 6}, 2);
    let joint = joint_membership(&first, &second);
    let binary = bincode::serialize(&joint).unwrap();
    let decoded = bincode::deserialize::<ThresholdMembership<u64, ()>>(&binary).unwrap();
    assert_eq!(joint, decoded);
    let shared = shares_voter_sets(&decoded);
    assert!(shared);
}

#[cfg(feature = "serde")]
#[test]
fn test_serde_rejects_invalid_configs() {
    // serde_json appends the position of the error to the message of the decoder.
    let decode_error = |json: &str| {
        let err = serde_json::from_str::<ThresholdMembership<u64, ()>>(json).unwrap_err();
        err.to_string()
    };

    // The write size exceeds the number of voters.
    let large_size = r#"{"write":{"parts":[{"ids":[1,2,3],"quorum_size":4}]},"nodes":{"1":null,"2":null,"3":null}}"#;
    let message = decode_error(large_size);
    let invalid = InvalidThresholds {
        voter_count: 3,
        write_size: 4,
    };
    let reports_sizes = message.starts_with(&invalid.to_string());
    assert!(reports_sizes, "{message}");

    // A separately supplied read size must not be silently ignored.
    let explicit_read = r#"{"read":{"parts":[]},"write":{"parts":[]},"nodes":{}}"#;
    let message = decode_error(explicit_read);
    let reports_read = message.starts_with("unknown field `read`");
    assert!(reports_read, "{message}");

    // Voter 3 has no node.
    let missing_node = r#"{"write":{"parts":[{"ids":[1,2,3],"quorum_size":2}]},"nodes":{"1":null,"2":null}}"#;
    let message = decode_error(missing_node);
    let node_not_found = NodeNotFound::new(3, Operation::None);
    let reports_node = message.starts_with(&node_not_found.to_string());
    assert!(reports_node, "{message}");
}

#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
#[error("{0}")]
struct TestErrorSource(String);

impl openraft::errors::ErrorSource for TestErrorSource {
    fn from_error<E>(error: &E) -> Self
    where E: std::error::Error + 'static {
        Self(format!("wrapped: {error}"))
    }

    fn from_string(message: impl ToString) -> Self {
        Self(message.to_string())
    }
}

openraft::declare_raft_types!(
    CustomErrorConfig:
        D = u64,
        R = (),
        Node = (),
        Membership = ThresholdMembership<Self::NodeId, Self::Node>,
        MembershipEdit = ThresholdChange<Self::NodeId, Self::Node>,
        ErrorSource = TestErrorSource,
        AsyncRuntime = openraft_rt_tokio::TokioRuntime,
);

openraft::declare_raft_types!(
    DefaultMembershipConfig:
        D = u64,
        R = (),
        Node = (),
        ErrorSource = TestErrorSource,
        AsyncRuntime = openraft_rt_tokio::TokioRuntime,
);

#[test]
fn constructor_returns_concrete_validation_error() {
    type Membership = MembershipOf<CustomErrorConfig>;
    let voters = btreeset! {1, 2, 3};
    let result = Membership::new(voters.clone(), 4, voters);
    let expected = Err(invalid_thresholds(3, 4));
    assert_eq!(expected, result);
}

#[test]
fn edit_returns_native_error() {
    type Membership = MembershipOf<CustomErrorConfig>;
    let membership = Membership::from(btreemap! {1 => (), 2 => (), 3 => ()});
    let change = ThresholdChange::write_size(4);
    let result = change.apply(&membership, true);
    let invalid = InvalidThresholds {
        voter_count: 3,
        write_size: 4,
    };
    let error = MembershipError::UserDefined(invalid);
    let expected = Err(error);
    assert_eq!(expected, result);
}

#[test]
fn default_constructor_returns_missing_node() {
    type Membership = MembershipOf<DefaultMembershipConfig>;
    let result = Membership::new(vec![btreeset! {1, 2}], btreemap! {1 => ()});
    let expected = NodeNotFound::new(2, Operation::None);
    let expected = Err(expected);
    assert_eq!(expected, result);
}

#[cfg(feature = "serde")]
#[test]
fn configured_error_source_preserves_error_serialization() {
    let source = TestErrorSource("custom".into());
    let error: MembershipError<u64, TestErrorSource> = MembershipError::UserDefined(source);
    let json = serde_json::to_string(&error).unwrap();
    let decoded = serde_json::from_str::<MembershipError<u64, TestErrorSource>>(&json).unwrap();
    assert_eq!(error, decoded);
}

#[test]
fn edit_preserves_structural_errors() {
    let membership = ThresholdMembership::<u64, ()>::default();
    let change = ThresholdChange::write_size(1);
    let result = change.apply(&membership, true);
    let expected = Err(MembershipError::EmptyMembership(EmptyMembership {}));
    assert_eq!(expected, result);

    let result = ThresholdMembership::<u64, ()>::new(btreeset! {1, 2}, 1, btreeset! {1});
    let error = result.unwrap_err();
    let actual: MembershipError<u64, InvalidThresholds> = error.into();
    let missing = NodeNotFound::new(2, Operation::None);
    let expected = MembershipError::NodeNotFound(missing);
    assert_eq!(expected, actual);
}
