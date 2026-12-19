//! Property tests of the membership changes of this crate, walked the way OpenRaft walks them.
//!
//! OpenRaft trusts `supports_direct_transition_to()`: when it returns `true`, OpenRaft appends the
//! target right after the current membership, without a joint config. Each test applies generated
//! changes in turn, as `MembershipState::next_membership()` does: it skips a goal that OpenRaft
//! rejects, moves directly to a goal that `supports_direct_transition_to()` allows, and otherwise
//! moves through the joint of the two. Some walks stay in a joint, so that the next change starts
//! from it, as after a leader stops between the two steps. Every claim that OpenRaft trusts is
//! checked on every split of the IDs, and every membership keeps the invariants of
//! `RaftMembership`.

use std::collections::BTreeMap;
use std::collections::BTreeSet;
use std::fmt::Debug;
use std::ops::RangeInclusive;

use openraft::membership::NodeRole;
use openraft::membership::RaftMembership;
use openraft::membership::RaftMembershipEdit;
use proptest::arbitrary::any;
use proptest::bool::weighted;
use proptest::collection::btree_map;
use proptest::collection::btree_set;
use proptest::collection::vec;
use proptest::option;
use proptest::prop_assert;
use proptest::prop_assert_eq;
use proptest::prop_oneof;
use proptest::proptest;
use proptest::strategy::Just;
use proptest::strategy::Strategy;
use proptest::test_runner::TestCaseError;

use crate::ExplicitChange;
use crate::ExplicitMembership;
use crate::GridChange;
use crate::GridMembership;
use crate::HierarchicalChange;
use crate::HierarchicalMembership;
use crate::NodeChange;
use crate::ThresholdChange;
use crate::ThresholdMembership;
use crate::WeightedChange;
use crate::WeightedMembership;
use crate::quorum::Group;
use crate::quorum::QuorumSet;
use crate::testing::assert_claims_hold;
use crate::testing::assert_quorum_sets_are_valid;

/// The voter IDs.
const IDS: RangeInclusive<u64> = 1..=6;

/// The node IDs: the voter IDs, and one more that only a learner can have.
const NODE_IDS: RangeInclusive<u64> = 1..=7;

/// One change of a walk.
#[derive(Debug, Clone)]
struct Step<E> {
    change: E,
    /// Whether the change keeps the voters it removes, as learners.
    retain: bool,
    /// Whether a walk through a joint stays in the joint.
    stop_in_joint: bool,
}

fn steps<E>(change: impl Strategy<Value = E>) -> impl Strategy<Value = Vec<Step<E>>>
where E: Debug + Clone {
    let step = (change, any::<bool>(), weighted(0.5));
    let step = step.prop_map(|(change, retain, stop_in_joint)| Step {
        change,
        retain,
        stop_in_joint,
    });
    vec(step, 1..=5)
}

/// Returns whether OpenRaft accepts `membership` as the goal of a change, with the checks of
/// `MembershipState::next_membership()`: each quorum set has a quorum but not the empty set,
/// every voter has a node, every write voter receives logs, and every read quorum is proven to
/// meet every write quorum.
fn is_accepted_goal<M>(membership: &M) -> bool
where M: RaftMembership<NodeId = u64> {
    let read = membership.read_quorum_set();
    let write = membership.write_quorum_set();

    let none: [u64; 0] = [];
    let read_ids = read.ids().collect::<Vec<_>>();
    let write_ids = write.ids().collect::<Vec<_>>();
    let usable = !read.is_quorum(none.iter())
        && !write.is_quorum(none.iter())
        && read.is_quorum(read_ids.iter())
        && write.is_quorum(write_ids.iter());

    let voters_have_nodes = read_ids.iter().chain(&write_ids).all(|id| membership.get_node(id).is_some());
    let receives_logs =
        |id: &u64| membership.get_node(id).is_some_and(|node| node.role.contains(NodeRole::ReceiveLogs));
    let write_voters_receive_logs = write_ids.iter().all(receives_logs);

    let proven = membership.read_write_quorums_intersect() == Some(true);
    usable && voters_have_nodes && write_voters_receive_logs && proven
}

/// Checks the invariants that OpenRaft relies on: `node_ids()` lists each node once, in order,
/// and exactly the nodes that `get_node()` knows. Every voter is a node, and the voter flags of
/// each node match the quorum sets. Every write voter receives logs. Both quorum sets keep the
/// `QuorumSet` contract, and every read quorum meets every write quorum.
fn check_invariants<M>(membership: &M) -> Result<(), TestCaseError>
where M: RaftMembership<NodeId = u64> {
    let node_ids = membership.node_ids().collect::<Vec<_>>();
    prop_assert!(
        node_ids.is_sorted_by(|a, b| a < b),
        "{} lists {:?}",
        membership,
        node_ids
    );

    let read_ids = membership.read_quorum_set().ids().collect::<BTreeSet<_>>();
    let write_ids = membership.write_quorum_set().ids().collect::<BTreeSet<_>>();
    for id in 0..=*NODE_IDS.end() + 1 {
        let node = membership.get_node(&id);
        prop_assert_eq!(node.is_some(), node_ids.contains(&id), "{}: node {}", membership, id);
        let Some(node) = node else {
            let is_voter = read_ids.contains(&id) || write_ids.contains(&id);
            prop_assert!(!is_voter, "{}: voter {} has no node", membership, id);
            continue;
        };
        prop_assert_eq!(
            node.is_read_voter,
            read_ids.contains(&id),
            "{}: node {}",
            membership,
            id
        );
        prop_assert_eq!(
            node.is_write_voter,
            write_ids.contains(&id),
            "{}: node {}",
            membership,
            id
        );
        if node.is_write_voter {
            let receives_logs = node.role.contains(NodeRole::ReceiveLogs);
            prop_assert!(receives_logs, "{}: write voter {} receives no logs", membership, id);
        }
    }

    assert_quorum_sets_are_valid(membership);
    Ok(())
}

/// Applies `steps` from `start` as OpenRaft does, and checks every membership and every claim on
/// the way.
fn walk<M, E>(start: M, steps: Vec<Step<E>>) -> Result<(), TestCaseError>
where
    M: RaftMembership<NodeId = u64>,
    E: RaftMembershipEdit<M>,
{
    let mut membership = start;
    check_invariants(&membership)?;

    for Step {
        change,
        retain,
        stop_in_joint,
    } in steps
    {
        let Ok(goal) = change.apply(&membership, retain) else {
            continue;
        };
        if !is_accepted_goal(&goal) {
            continue;
        }
        check_invariants(&goal)?;

        // A direct transition is safe when claimed, and the steps into and out of the joint are
        // always allowed and safe.
        assert_claims_hold(&membership, &goal);

        if membership.supports_direct_transition_to(&goal) {
            membership = goal;
            continue;
        }
        let joint = membership.joint_with(&goal);
        check_invariants(&joint)?;
        membership = if stop_in_joint { joint } else { goal };
    }
    Ok(())
}

/// Returns a node map of `voters` and `learners`.
fn nodes(voters: impl IntoIterator<Item = u64>, learners: &BTreeSet<u64>) -> BTreeMap<u64, ()> {
    voters.into_iter().chain(learners.iter().copied()).map(|id| (id, ())).collect()
}

/// A change of the nodes that adds a node for each of `voters`, the voters of the new rules, and
/// for some other IDs, removes some nodes outside them, and may set a role of one node it adds.
/// The role may lack `ReceiveLogs`, which OpenRaft rejects for a write voter.
fn node_change(voters: BTreeSet<u64>) -> impl Strategy<Value = NodeChange<u64, ()>> {
    let role = prop_oneof![
        Just(NodeRole::ReceiveLogs),
        Just(NodeRole::Campaigner | NodeRole::ReceiveLogs),
        Just(NodeRole::Campaigner),
        Just(NodeRole::Empty),
    ];
    let set_role = option::of((NODE_IDS, role));
    (btree_set(NODE_IDS, 0..=2), btree_set(NODE_IDS, 0..=2), set_role).prop_map(move |(extra, remove, set_role)| {
        let mut add = voters.clone();
        add.extend(extra);
        let mut roles = BTreeMap::new();
        if let Some((node_id, role)) = set_role {
            add.insert(node_id);
            roles.insert(node_id, role);
        }
        NodeChange {
            remove_nodes: remove.difference(&add).copied().collect(),
            add_nodes: nodes(add, &BTreeSet::new()),
            roles,
        }
    })
}

/// Returns the nodes to add and to remove for a change whose new rules have `voters`: a node for
/// each of them and for some other IDs, and some nodes outside them.
fn added_and_removed(voters: BTreeSet<u64>) -> impl Strategy<Value = (BTreeMap<u64, ()>, BTreeSet<u64>)> {
    (btree_set(NODE_IDS, 0..=2), btree_set(NODE_IDS, 0..=2)).prop_map(move |(extra, remove)| {
        let mut add = voters.clone();
        add.extend(extra);
        let remove = remove.difference(&add).copied().collect();
        (nodes(add, &BTreeSet::new()), remove)
    })
}

fn learners() -> impl Strategy<Value = BTreeSet<u64>> {
    btree_set(NODE_IDS, 0..=2)
}

fn threshold_membership() -> impl Strategy<Value = ThresholdMembership<u64, ()>> {
    (btree_set(IDS, 1..=5), any::<u64>(), learners()).prop_map(|(voters, seed, learners)| {
        let write_size = 1 + seed % voters.len() as u64;
        let nodes = nodes(voters.iter().copied(), &learners);
        ThresholdMembership::new(voters, write_size, nodes).expect("a write size within the voter count")
    })
}

/// New voters with a write size within their count, or a write size of 1 or 2 for the voters of
/// the last config, or neither, and nodes for the new voters.
fn threshold_change() -> impl Strategy<Value = ThresholdChange<u64, ()>> {
    let voters = option::of((btree_set(IDS, 1..=5), any::<u64>()));
    (voters, option::of(1u64..=2)).prop_flat_map(|(voters, write_size)| {
        let (voters, write_size) = match voters {
            Some((voters, seed)) => {
                let write_size = 1 + seed % voters.len() as u64;
                (Some(voters), Some(write_size))
            }
            None => (None, write_size),
        };
        let new_voters = voters.clone().unwrap_or_default();
        added_and_removed(new_voters).prop_map(move |(add_nodes, remove_nodes)| ThresholdChange {
            add_nodes,
            voters: voters.clone(),
            write_size,
            remove_nodes,
        })
    })
}

fn weights() -> impl Strategy<Value = BTreeMap<u64, u64>> {
    btree_map(IDS, 1u64..=3, 1..=5)
}

fn weighted_membership() -> impl Strategy<Value = WeightedMembership<u64, ()>> {
    (weights(), any::<u64>(), learners()).prop_map(|(weights, seed, learners)| {
        let total = weights.values().sum::<u64>();
        let nodes = nodes(weights.keys().copied(), &learners);
        WeightedMembership::new(weights, 1 + seed % total, nodes).expect("a write weight within the total")
    })
}

/// New weights with a write weight within their total, or a write weight of 1 or 2 for the
/// weights of the last config, or neither, and nodes for the new voters.
fn weighted_change() -> impl Strategy<Value = WeightedChange<u64, ()>> {
    let weights = option::of((weights(), any::<u64>()));
    (weights, option::of(1u64..=2)).prop_flat_map(|(weights, write_weight)| {
        let (weights, write_weight) = match weights {
            Some((weights, seed)) => {
                let total = weights.values().sum::<u64>();
                (Some(weights), Some(1 + seed % total))
            }
            None => (None, write_weight),
        };
        let voters = weights.iter().flat_map(|weights| weights.keys().copied()).collect();
        node_change(voters).prop_map(move |node_change| WeightedChange {
            node_change,
            weights: weights.clone(),
            write_weight,
        })
    })
}

/// One to three lists of one to three voter IDs.
fn quorum_lists() -> impl Strategy<Value = Vec<BTreeSet<u64>>> {
    vec(btree_set(IDS, 1..=3), 1..=3)
}

/// Read and write lists in which every read quorum meets every write quorum. Write lists that do
/// not meet a read list give way to one write quorum of every voter, which meets each of them.
fn meeting_lists() -> impl Strategy<Value = (Vec<BTreeSet<u64>>, Vec<BTreeSet<u64>>)> {
    (quorum_lists(), quorum_lists()).prop_map(|(read, write)| {
        let meet = read.iter().all(|r| write.iter().all(|w| !r.is_disjoint(w)));
        if meet {
            return (read, write);
        }
        let voters = read.iter().flatten().copied().collect::<BTreeSet<_>>();
        (read, vec![voters])
    })
}

/// Returns the IDs in `lists`.
fn list_voters(lists: &(Vec<BTreeSet<u64>>, Vec<BTreeSet<u64>>)) -> BTreeSet<u64> {
    let (read, write) = lists;
    read.iter().chain(write).flatten().copied().collect()
}

fn explicit_membership() -> impl Strategy<Value = ExplicitMembership<u64, ()>> {
    (meeting_lists(), learners()).prop_map(|(lists, learners)| {
        let nodes = nodes(list_voters(&lists), &learners);
        let (read, write) = lists;
        ExplicitMembership::new(read, write, nodes).expect("lists that meet")
    })
}

/// New read and write lists that meet, or none, and nodes for the new voters.
fn explicit_change() -> impl Strategy<Value = ExplicitChange<u64, ()>> {
    option::of(meeting_lists()).prop_flat_map(|lists| {
        let voters = lists.iter().flat_map(list_voters).collect();
        node_change(voters).prop_map(move |node_change| {
            let (read, write) = lists.clone().unzip();
            ExplicitChange {
                node_change,
                read,
                write,
            }
        })
    })
}

/// The rows of a grid of distinct voter IDs: one to three rows of one or two columns.
fn grid() -> impl Strategy<Value = Vec<Vec<u64>>> {
    let ids = Just(IDS.collect::<Vec<_>>()).prop_shuffle();
    (1usize..=3, 1usize..=2, ids).prop_map(|(rows, columns, ids)| {
        let rows = ids.chunks(columns).take(rows);
        rows.map(<[u64]>::to_vec).collect()
    })
}

fn grid_membership() -> impl Strategy<Value = GridMembership<u64, ()>> {
    (grid(), learners()).prop_map(|(grid, learners)| {
        let nodes = nodes(grid.iter().flatten().copied(), &learners);
        GridMembership::new(grid, nodes).expect("a rectangle of distinct IDs")
    })
}

/// A new grid, or none, and nodes for the new voters.
fn grid_change() -> impl Strategy<Value = GridChange<u64, ()>> {
    option::of(grid()).prop_flat_map(|grid| {
        let voters = grid.iter().flatten().flatten().copied().collect();
        node_change(voters).prop_map(move |node_change| GridChange {
            node_change,
            grid: grid.clone(),
        })
    })
}

/// A group tree over a shuffle of the voter IDs: voters of the root, and up to two child groups
/// of the next voters, with each quorum size from 1 to the member count of its group.
fn groups() -> impl Strategy<Value = Group<u64>> {
    let ids = Just(IDS.collect::<Vec<_>>()).prop_shuffle();
    let sizes = [any::<u64>(), any::<u64>(), any::<u64>()];
    (ids, 0usize..=2, 0usize..=2, 0usize..=2, sizes).prop_map(|(ids, root_voters, first, second, sizes)| {
        let size = |seed: u64, members: usize| 1 + seed % members as u64;
        let mut rest = ids.into_iter();
        let mut root = Group::of_voters(1, rest.by_ref().take(root_voters.max(1)));
        for (name, count, seed) in [("a", first, sizes[1]), ("b", second, sizes[2])] {
            let voters = rest.by_ref().take(count).collect::<Vec<_>>();
            if !voters.is_empty() {
                let quorum_size = size(seed, voters.len());
                root.groups.insert(name.to_string(), Group::of_voters(quorum_size, voters));
            }
        }
        root.quorum_size = size(sizes[0], root.voters.len() + root.groups.len());
        root
    })
}

/// Returns the voters of `group` and of every group below it.
fn group_voters(group: &Group<u64>) -> Vec<u64> {
    let below = group.groups.values().flat_map(group_voters);
    group.voters.iter().copied().chain(below).collect()
}

fn hierarchical_membership() -> impl Strategy<Value = HierarchicalMembership<u64, ()>> {
    (groups(), learners()).prop_map(|(groups, learners)| {
        let nodes = nodes(group_voters(&groups), &learners);
        HierarchicalMembership::new(groups, nodes).expect("a valid tree")
    })
}

/// A new group tree, or none, and nodes for the new voters.
fn hierarchical_change() -> impl Strategy<Value = HierarchicalChange<u64, ()>> {
    option::of(groups()).prop_flat_map(|groups| {
        let voters = groups.iter().flat_map(group_voters).collect();
        node_change(voters).prop_map(move |node_change| HierarchicalChange {
            node_change,
            groups: groups.clone(),
        })
    })
}

proptest! {
    #[test]
    fn prop_threshold_changes_keep_the_claims(start in threshold_membership(), steps in steps(threshold_change())) {
        walk(start, steps)?;
    }

    #[test]
    fn prop_weighted_changes_keep_the_claims(start in weighted_membership(), steps in steps(weighted_change())) {
        walk(start, steps)?;
    }

    #[test]
    fn prop_explicit_changes_keep_the_claims(start in explicit_membership(), steps in steps(explicit_change())) {
        walk(start, steps)?;
    }

    #[test]
    fn prop_grid_changes_keep_the_claims(start in grid_membership(), steps in steps(grid_change())) {
        walk(start, steps)?;
    }

    #[test]
    fn prop_hierarchical_changes_keep_the_claims(
        start in hierarchical_membership(),
        steps in steps(hierarchical_change()),
    ) {
        walk(start, steps)?;
    }
}
