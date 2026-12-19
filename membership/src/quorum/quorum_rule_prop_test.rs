//! Property tests of the quorum rules of this crate, over generated rules of up to seven voters:
//! larger grids and deeper group trees than the example tests enumerate, and joints of rules whose
//! intersection check can answer `None`.
//!
//! Each rule keeps the `QuorumSet` contract and accepts the sets that its definition describes.
//! Every `Some` answer of `intersects_with()` matches the exact relation, which
//! `verify_intersection()` computes from every split of the IDs, and each rule answers `Some`
//! where its docs promise an answer.

use std::collections::BTreeMap;
use std::collections::BTreeSet;
use std::fmt::Debug;
use std::ops::RangeInclusive;

use proptest::arbitrary::any;
use proptest::collection::btree_set;
use proptest::collection::vec;
use proptest::prop_assert;
use proptest::prop_assert_eq;
use proptest::prop_oneof;
use proptest::proptest;
use proptest::strategy::Just;
use proptest::strategy::Strategy;
use proptest::test_runner::TestCaseError;
use quorum_set::verify_intersection;

use crate::quorum::ExplicitQuorumSet;
use crate::quorum::GridQuorumSet;
use crate::quorum::GridRule;
use crate::quorum::Group;
use crate::quorum::HierarchicalQuorumSet;
use crate::quorum::Joint;
use crate::quorum::QuorumIntersection;
use crate::quorum::QuorumSet;
use crate::quorum::testing::all_subsets;
use crate::quorum::testing::assert_quorum_set_contract;

/// The IDs of the generated rules, few enough to enumerate every set of them.
const IDS: RangeInclusive<u64> = 1..=7;

/// Returns every set of [`IDS`].
fn all_sets() -> Vec<BTreeSet<u64>> {
    all_subsets(&IDS.collect())
}

/// Checks that every `Some` answer of `a.intersects_with(b)` is exact, and returns the answer.
fn checked_answer<Q>(a: &Q, b: &Q) -> Result<Option<bool>, TestCaseError>
where Q: QuorumSet<Id = u64> + QuorumIntersection<Q> + Debug {
    let answer = a.intersects_with(b);
    if let Some(intersects) = answer {
        let exact = verify_intersection(a, b);
        prop_assert_eq!(intersects, exact, "{:?} vs {:?}", a, b);
    }
    Ok(answer)
}

/// Up to four lists of one to four IDs, which may repeat and hold one another.
fn quorum_lists() -> impl Strategy<Value = Vec<BTreeSet<u64>>> {
    vec(btree_set(IDS, 1..=4), 0..=4)
}

/// The rows of a grid of up to seven distinct IDs: 1 to 4 rows of as many columns as fit.
fn grid() -> impl Strategy<Value = Vec<Vec<u64>>> {
    let ids = Just(IDS.collect::<Vec<_>>()).prop_shuffle();
    let shape = (1usize..=4).prop_flat_map(|rows| (Just(rows), 1..=IDS.count() / rows));
    (shape, ids).prop_map(|((rows, columns), ids)| ids.chunks(columns).take(rows).map(<[u64]>::to_vec).collect())
}

fn grid_rule() -> impl Strategy<Value = GridQuorumSet<u64>> {
    let rule = prop_oneof![Just(GridRule::FullRow), Just(GridRule::OnePerRow)];
    (grid(), rule).prop_map(|(grid, rule)| GridQuorumSet::new(grid, rule).expect("a rectangle of distinct IDs"))
}

/// Returns one of `0..n`, as the next of `choices` selects; 0 once they run out.
fn choose(choices: &mut impl Iterator<Item = u8>, n: usize) -> usize {
    choices.next().map_or(0, |choice| usize::from(choice) % n)
}

/// Returns a group tree over `ids`, of at most `levels` levels, with every quorum size 1. Each
/// group holds some of its IDs as voters, and splits the rest into child groups of consecutive
/// IDs, as `choices` select. So every group holds a member, and every ID is in one group.
fn tree(ids: &[u64], levels: u32, choices: &mut impl Iterator<Item = u8>) -> Group<u64> {
    let voter_count = if levels == 1 {
        ids.len()
    } else {
        choose(choices, ids.len() + 1)
    };
    let (voters, mut rest) = ids.split_at(voter_count);

    let mut groups = BTreeMap::new();
    while !rest.is_empty() {
        let (child, tail) = rest.split_at(1 + choose(choices, rest.len()));
        groups.insert(format!("g{}", groups.len()), tree(child, levels - 1, choices));
        rest = tail;
    }

    Group {
        quorum_size: 1,
        voters: voters.iter().copied().collect(),
        groups,
    }
}

/// Returns `group` with each quorum size from 1 to the member count of its group, as `choices`
/// select.
fn sized(group: &Group<u64>, choices: &mut impl Iterator<Item = u8>) -> Group<u64> {
    let member_count = group.voters.len() + group.groups.len();
    let groups = group.groups.iter().map(|(id, child)| (id.clone(), sized(child, choices))).collect();
    Group {
        quorum_size: 1 + choose(choices, member_count) as u64,
        voters: group.voters.clone(),
        groups,
    }
}

/// Two rules over one group tree of up to three levels, with independent quorum sizes. The tree
/// holds 1 to 7 of the IDs.
fn rules_over_one_tree() -> impl Strategy<Value = (HierarchicalQuorumSet<u64>, HierarchicalQuorumSet<u64>)> {
    let ids = Just(IDS.collect::<Vec<_>>()).prop_shuffle();
    let choices = || vec(any::<u8>(), 24);
    (ids, 1..=IDS.count(), choices(), choices(), choices()).prop_map(|(ids, len, shape, a, b)| {
        let tree = tree(&ids[..len], 3, &mut shape.into_iter());
        let rule = |sizes: Vec<u8>| HierarchicalQuorumSet::new(sized(&tree, &mut sizes.into_iter()));
        (rule(a).expect("a valid tree"), rule(b).expect("a valid tree"))
    })
}

fn hierarchical_rule() -> impl Strategy<Value = HierarchicalQuorumSet<u64>> {
    rules_over_one_tree().prop_map(|(rule, _)| rule)
}

/// Returns whether `a` and `b` hold the same voters and child group IDs in every group, with
/// two quorum sizes that sum to more than the member count of each group.
fn sizes_exceed_member_counts(a: &Group<u64>, b: &Group<u64>) -> bool {
    let member_count = (a.voters.len() + a.groups.len()) as u64;
    let same_members = a.voters == b.voters && a.groups.keys().eq(b.groups.keys());
    let mut children = a.groups.values().zip(b.groups.values());
    same_members
        && a.quorum_size + b.quorum_size > member_count
        && children.all(|(a, b)| sizes_exceed_member_counts(a, b))
}

/// Checks that a joint of `a` and a joint of `b` accept exactly the sets that every one of their
/// rules accepts, none when they hold no rule, and that every `Some` answer of the intersection
/// check is exact. An empty joint answers `Some(true)`, and two joints of one rule each answer as
/// the rules do.
fn check_joints<Q>(a: Vec<Q>, b: Vec<Q>) -> Result<(), TestCaseError>
where Q: QuorumSet<Id = u64> + QuorumIntersection<Q> + Clone + Debug {
    let joint_a = Joint::from_rules(a.clone());
    let joint_b = Joint::from_rules(b.clone());
    assert_quorum_set_contract(&joint_a);

    for set in all_sets() {
        let every_rule_accepts = !a.is_empty() && a.iter().all(|rule| rule.is_quorum(set.iter()));
        prop_assert_eq!(
            joint_a.is_quorum(set.iter()),
            every_rule_accepts,
            "{:?} on {:?}",
            joint_a,
            set
        );
    }

    let answer = checked_answer(&joint_a, &joint_b)?;
    if a.is_empty() || b.is_empty() {
        prop_assert_eq!(answer, Some(true));
    }
    if let ([rule_a], [rule_b]) = (a.as_slice(), b.as_slice()) {
        prop_assert_eq!(answer, rule_a.intersects_with(rule_b));
    }
    Ok(())
}

proptest! {
    /// An `ExplicitQuorumSet` keeps the contract and accepts exactly the sets that hold one of the
    /// listed quorums, minimal or not. Its intersection check is exact.
    #[test]
    fn prop_explicit_rule_accepts_the_sets_holding_a_listed_quorum(a in quorum_lists(), b in quorum_lists()) {
        let rule_a = ExplicitQuorumSet::new(a.clone()).expect("no empty quorum");
        let rule_b = ExplicitQuorumSet::new(b).expect("no empty quorum");
        assert_quorum_set_contract(&rule_a);

        for set in all_sets() {
            let holds_a_quorum = a.iter().any(|quorum| quorum.is_subset(&set));
            prop_assert_eq!(rule_a.is_quorum(set.iter()), holds_a_quorum, "{:?} on {:?}", a, set);
        }

        prop_assert!(checked_answer(&rule_a, &rule_b)?.is_some());
    }

    /// A `GridQuorumSet` keeps the contract and accepts exactly the sets that hold a full row, or
    /// meet every row, as its `GridRule` selects. Its intersection check is exact unless both rules
    /// are `OnePerRow`, when it answers `None`.
    #[test]
    fn prop_grid_rule_accepts_the_sets_its_rows_describe(a in grid_rule(), b in grid_rule()) {
        assert_quorum_set_contract(&a);

        for set in all_sets() {
            let mut rows = a.grid().iter();
            let accepts = match a.rule() {
                GridRule::FullRow => rows.any(|row| row.iter().all(|id| set.contains(id))),
                GridRule::OnePerRow => rows.all(|row| row.iter().any(|id| set.contains(id))),
            };
            prop_assert_eq!(a.is_quorum(set.iter()), accepts, "{:?} on {:?}", a, set);
        }

        let both_one_per_row = a.rule() == GridRule::OnePerRow && b.rule() == GridRule::OnePerRow;
        prop_assert_eq!(checked_answer(&a, &b)?.is_none(), both_one_per_row);
    }

    /// A `HierarchicalQuorumSet` keeps the contract and accepts the set of all its voters. Its
    /// intersection check never answers `Some(false)`, and answers `Some(true)` exactly for rules
    /// over one tree whose quorum sizes sum to more than the member count of every group.
    #[test]
    fn prop_hierarchical_rule_proves_only_true_intersections(
        (a, b) in rules_over_one_tree(),
        other in hierarchical_rule(),
    ) {
        assert_quorum_set_contract(&a);
        let all_voters = a.ids().collect::<Vec<_>>();
        prop_assert!(a.is_quorum(all_voters.iter()), "{:?}", a);

        for (x, y) in [(&a, &b), (&b, &a), (&a, &other)] {
            let answer = checked_answer(x, y)?;
            let proved = sizes_exceed_member_counts(x.root(), y.root());
            prop_assert_eq!(answer, proved.then_some(true), "{:?} vs {:?}", x, y);
        }
    }

    /// A `Joint` of grid rules, which may answer `None` for two `OnePerRow` rules, accepts exactly
    /// the sets that every rule accepts, and proves only true intersections.
    #[test]
    fn prop_joint_of_grid_rules_proves_only_true_intersections(
        a in vec(grid_rule(), 0..=3),
        b in vec(grid_rule(), 0..=3),
    ) {
        check_joints(a, b)?;
    }

    /// A `Joint` of hierarchical rules, which answer `None` for rules over different trees, accepts
    /// exactly the sets that every rule accepts, and proves only true intersections.
    #[test]
    fn prop_joint_of_hierarchical_rules_proves_only_true_intersections(
        (a, b) in rules_over_one_tree(),
        others in vec(hierarchical_rule(), 0..=2),
        other in hierarchical_rule(),
    ) {
        let mut rules = vec![a];
        rules.extend(others);
        check_joints(rules, vec![b.clone()])?;
        check_joints(vec![b], vec![other])?;
    }
}
