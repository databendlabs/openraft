//! Property tests of the serde decoders of this crate, in `serde_json` and in `bincode`.
//!
//! Each quorum rule decodes from its fields exactly when its `new()` accepts them, to the rule that
//! `new()` builds. A config of `ExplicitMembership`, `GridMembership`, `HierarchicalMembership` or
//! `WeightedMembership` decodes only when it keeps the invariants that their constructors keep,
//! which the test checks by brute force: every voter has a node, each rule accepts some set, and
//! every read quorum meets every write quorum. A config that a constructor builds decodes. A
//! `ThresholdMembership` decodes exactly when its write sizes fit and its voters have nodes.

use std::collections::BTreeMap;
use std::collections::BTreeSet;
use std::fmt::Debug;

use openraft::membership::NodeRole;
use proptest::arbitrary::any;
use proptest::collection::btree_map;
use proptest::collection::btree_set;
use proptest::collection::vec;
use proptest::prop_assert;
use proptest::prop_assert_eq;
use proptest::prop_oneof;
use proptest::proptest;
use proptest::sample::select;
use proptest::strategy::Just;
use proptest::strategy::Strategy;
use proptest::test_runner::TestCaseError;
use serde::Serialize;
use serde::de::DeserializeOwned;

use crate::ExplicitMembership;
use crate::GridMembership;
use crate::ThresholdMembership;
use crate::WeightedMembership;
use crate::quorum::ExplicitQuorumSet;
use crate::quorum::GridQuorumSet;
use crate::quorum::GridRule;
use crate::quorum::Group;
use crate::quorum::HierarchicalQuorumSet;
use crate::quorum::Joint;
use crate::quorum::QuorumIntersection;
use crate::quorum::QuorumSet;
use crate::quorum::ThresholdQuorumSet;
use crate::quorum::WeightedQuorumSet;

/// The IDs that the generated rules and nodes are drawn from, few enough to enumerate every set.
const IDS: std::ops::Range<u64> = 0..5;

/// The fields of an encoded `Joint`.
#[derive(Serialize)]
#[serde(rename = "Joint")]
struct JointFields<T> {
    parts: Vec<T>,
}

/// The fields of an encoded membership `Config`, whatever they are.
#[derive(Serialize)]
#[serde(rename = "Config")]
struct ConfigFields<'a, Q> {
    read: &'a Q,
    write: &'a Q,
    nodes: BTreeMap<u64, ((), Option<NodeRole>)>,
}

/// The fields of an encoded `ThresholdMembership`, whatever they are.
#[derive(Serialize)]
#[serde(rename = "ThresholdMembership")]
struct ThresholdMembershipFields<'a> {
    write: JointFields<ThresholdQuorumSetFields<'a>>,
    nodes: BTreeMap<u64, ()>,
}

/// The fields of an encoded `ThresholdQuorumSet`, with any quorum size.
#[derive(Serialize)]
#[serde(rename = "ThresholdQuorumSet")]
struct ThresholdQuorumSetFields<'a> {
    ids: &'a BTreeSet<u64>,
    quorum_size: u64,
}

/// Decodes a `T` from the JSON and from the bincode encoding of `value`, `None` where it fails.
fn decode<S: Serialize, T: DeserializeOwned>(value: &S) -> [Option<T>; 2] {
    let json = serde_json::to_vec(value).expect("JSON encodes every generated value");
    let binary = bincode::serialize(value).expect("bincode encodes every generated value");
    [serde_json::from_slice(&json).ok(), bincode::deserialize(&binary).ok()]
}

/// Checks that `fields` decode as a `T`, in both formats, exactly to `want`.
fn check_decode<S, T>(fields: &S, want: Option<T>) -> Result<(), TestCaseError>
where
    S: Serialize,
    T: Serialize + DeserializeOwned + PartialEq + Debug + Clone,
{
    prop_assert_eq!(decode::<_, T>(fields), [want.clone(), want.clone()]);
    if let Some(built) = want {
        prop_assert_eq!(decode::<_, T>(&built), [Some(built.clone()), Some(built)]);
    }
    Ok(())
}

/// Returns every set of [`IDS`].
fn all_sets() -> Vec<BTreeSet<u64>> {
    let ids = IDS.collect::<Vec<_>>();
    let set_of = |bits: u32| ids.iter().filter(|id| bits & (1 << **id) != 0).copied().collect();
    (0..1 << ids.len()).map(set_of).collect()
}

/// Returns the sets that `rule` accepts.
fn quorums<Q: QuorumSet<Id = u64>>(rule: &Q) -> Vec<BTreeSet<u64>> {
    all_sets().into_iter().filter(|set| rule.is_quorum(set.iter())).collect()
}

/// Checks that a config with the rules `read` and `write` and a node for each of `nodes` decodes
/// only when it keeps the invariants of the memberships, found by enumerating every set: every
/// voter has a node, each rule accepts some set, and every read quorum meets every write quorum.
/// When `built` and every voter has a node, the config is one that a constructor builds, and it
/// must decode.
fn check_config<Q>(read: Q, write: Q, nodes: BTreeSet<u64>, built: bool) -> Result<(), TestCaseError>
where Q: QuorumSet<Id = u64> + QuorumIntersection<Q> + Clone + Debug + Eq + Serialize + DeserializeOwned {
    let voters = read.ids().chain(write.ids()).collect::<BTreeSet<_>>();
    let voters_have_nodes = voters.is_subset(&nodes);
    let read_quorums = quorums(&read);
    let write_quorums = quorums(&write);
    let quorums_meet = read_quorums.iter().all(|r| write_quorums.iter().all(|w| !r.is_disjoint(w)));
    let keeps_invariants = voters_have_nodes && !read_quorums.is_empty() && !write_quorums.is_empty() && quorums_meet;

    let config = ConfigFields {
        read: &read,
        write: &write,
        nodes: nodes.iter().map(|node_id| (*node_id, ((), None))).collect(),
    };
    let membership = JointFields { parts: vec![config] };
    for decoded in decode::<_, Joint<crate::Config<(), Q>>>(&membership) {
        if decoded.is_some() {
            prop_assert!(keeps_invariants, "decoded {:?} {:?}, nodes {:?}", read, write, nodes);
        }
        if built && voters_have_nodes {
            prop_assert!(
                decoded.is_some(),
                "rejected built {:?} {:?}, nodes {:?}",
                read,
                write,
                nodes
            );
        }
    }
    Ok(())
}

fn nodes() -> impl Strategy<Value = BTreeSet<u64>> {
    prop_oneof![Just(IDS.collect()), btree_set(IDS, 0..=5)]
}

/// Up to three lists of up to three IDs, some of them empty.
fn lists() -> impl Strategy<Value = Vec<BTreeSet<u64>>> {
    vec(btree_set(IDS, 0..=3), 0..=3)
}

/// A list of quorums that `ExplicitQuorumSet::new()` accepts, possibly empty.
fn explicit_rule() -> impl Strategy<Value = ExplicitQuorumSet<u64>> {
    vec(btree_set(IDS, 1..=3), 0..=3).prop_map(|quorums| ExplicitQuorumSet::new(quorums).expect("no empty quorum"))
}

/// A grid of distinct IDs, one or two rows of one or two columns.
fn grid() -> impl Strategy<Value = Vec<Vec<u64>>> {
    let ids = Just(IDS.collect::<Vec<_>>()).prop_shuffle();
    (1usize..=2, 1usize..=2, ids)
        .prop_map(|(rows, columns, ids)| ids.chunks(columns).take(rows).map(|row| row.to_vec()).collect::<Vec<_>>())
}

fn grid_rule() -> impl Strategy<Value = GridQuorumSet<u64>> {
    (grid(), select(vec![GridRule::FullRow, GridRule::OnePerRow]))
        .prop_map(|(grid, rule)| GridQuorumSet::new(grid, rule).expect("a rectangle of distinct IDs"))
}

/// Weights of 1 to 3 for one to four IDs.
fn weights() -> impl Strategy<Value = BTreeMap<u64, u64>> {
    btree_map(IDS, 1u64..=3, 1..=4)
}

/// A weighted rule whose threshold is from 1 to one above the total weight.
fn weighted_rule() -> impl Strategy<Value = WeightedQuorumSet<u64>> {
    (weights(), any::<u64>()).prop_map(|(weights, n)| {
        let total = weights.values().sum::<u64>();
        WeightedQuorumSet::new(1 + n % (total + 1), weights).expect("nonzero weights and threshold")
    })
}

/// A group tree over a shuffle of the IDs: voters of the root, and up to two child groups of the
/// next voters. Each quorum size is `size_seed` reduced into `1..=member_count`, so the tree is one
/// that `HierarchicalQuorumSet::new()` accepts.
fn group() -> impl Strategy<Value = Group<u64>> {
    let ids = Just(IDS.collect::<Vec<_>>()).prop_shuffle();
    (ids, 0usize..=2, 0usize..=2, 0usize..=2, [
        any::<u64>(),
        any::<u64>(),
        any::<u64>(),
    ])
        .prop_map(|(ids, root_voters, first, second, sizes)| {
            let size = |seed: u64, members: usize| 1 + seed % u64::try_from(members).unwrap();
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

fn hierarchical_rule() -> impl Strategy<Value = HierarchicalQuorumSet<u64>> {
    group().prop_map(|root| HierarchicalQuorumSet::new(root).expect("a valid tree"))
}

/// Any group tree: up to two levels, with sizes and voters that may break the rules of
/// `HierarchicalQuorumSet::new()`.
fn any_group() -> impl Strategy<Value = Group<u64>> {
    let leaf = (0u64..=3, btree_set(IDS, 0..=3)).prop_map(|(quorum_size, voters)| Group {
        quorum_size,
        voters,
        groups: BTreeMap::new(),
    });
    (
        0u64..=4,
        btree_set(IDS, 0..=3),
        btree_map(select(vec!["a", "b"]), leaf, 0..=2),
    )
        .prop_map(|(quorum_size, voters, groups)| Group {
            quorum_size,
            voters,
            groups: groups.into_iter().map(|(name, group)| (name.to_string(), group)).collect(),
        })
}

proptest! {
    /// An `ExplicitQuorumSet` decodes from any lists, empty ones included, exactly when `new()`
    /// accepts them, to the rule that it builds.
    #[test]
    fn prop_explicit_quorum_set_decodes_what_new_builds(quorums in lists()) {
        #[derive(Serialize)]
        struct Fields<'a> { quorums: &'a [BTreeSet<u64>] }

        check_decode(&Fields { quorums: &quorums }, ExplicitQuorumSet::new(quorums.clone()))?;
    }

    /// A `GridQuorumSet` decodes from any rows, ragged, empty or with repeated IDs, exactly when
    /// `new()` accepts them, to the rule that it builds.
    #[test]
    fn prop_grid_quorum_set_decodes_what_new_builds(
        grid in vec(vec(IDS, 0..=3), 0..=3),
        rule in select(vec![GridRule::FullRow, GridRule::OnePerRow]),
    ) {
        #[derive(Serialize)]
        struct Fields<'a> { grid: &'a [Vec<u64>], rule: GridRule }

        check_decode(&Fields { grid: &grid, rule }, GridQuorumSet::new(grid.clone(), rule).ok())?;
    }

    /// A `WeightedQuorumSet` decodes from any weights and threshold, zeros included, exactly when
    /// `new()` accepts them, to the rule that it builds.
    #[test]
    fn prop_weighted_quorum_set_decodes_what_new_builds(
        weights in btree_map(IDS, 0u64..=3, 0..=4),
        threshold in 0u64..=13,
    ) {
        #[derive(Serialize)]
        struct Fields<'a> { weights: &'a BTreeMap<u64, u64>, threshold: u64 }

        let want = WeightedQuorumSet::new(threshold, weights.clone()).ok();
        check_decode(&Fields { weights: &weights, threshold }, want)?;
    }

    /// A `HierarchicalQuorumSet` decodes from any group tree exactly when `new()` accepts it, to the
    /// rule that it builds.
    #[test]
    fn prop_hierarchical_quorum_set_decodes_what_new_builds(root in prop_oneof![any_group(), group()]) {
        #[derive(Serialize)]
        struct Fields<'a> { root: &'a Group<u64> }

        check_decode(&Fields { root: &root }, HierarchicalQuorumSet::new(root.clone()).ok())?;
    }

    /// A `ThresholdQuorumSet` decodes from any IDs and quorum size but 0.
    #[test]
    fn prop_threshold_quorum_set_decodes_a_positive_quorum_size(ids in btree_set(IDS, 0..=5), quorum_size in 0u64..=6) {
        let want = std::num::NonZeroU64::new(quorum_size).map(|size| ThresholdQuorumSet::new(size, ids.clone()));
        check_decode(&ThresholdQuorumSetFields { ids: &ids, quorum_size }, want)?;
    }

    /// A `ThresholdMembership` decodes from its write rules and nodes exactly when every write size
    /// is from 1 to the voter count of its config and every voter has a node. One config decodes to
    /// the membership that `ThresholdMembership::new()` builds.
    #[test]
    fn prop_threshold_membership_decodes_valid_write_rules(
        configs in vec((btree_set(IDS, 0..=4), 0u64..=5), 0..=2),
        nodes in nodes(),
    ) {
        let parts = configs.iter().map(|(ids, quorum_size)| ThresholdQuorumSetFields { ids, quorum_size: *quorum_size });
        let fields = ThresholdMembershipFields {
            write: JointFields { parts: parts.collect() },
            nodes: nodes.iter().map(|node_id| (*node_id, ())).collect(),
        };

        let sizes_fit = configs.iter().all(|(ids, size)| (1..=ids.len() as u64).contains(size));
        let voters_have_nodes = configs.iter().all(|(ids, _)| ids.is_subset(&nodes));
        let decoded = decode::<_, ThresholdMembership<u64, ()>>(&fields);
        prop_assert_eq!(decoded.clone().map(|m| m.is_some()), [sizes_fit && voters_have_nodes; 2]);

        if let [(voters, write_size)] = configs.as_slice() {
            let want = ThresholdMembership::new(voters.clone(), *write_size, nodes.clone()).ok();
            prop_assert_eq!(decoded, [want.clone(), want]);
        }
    }

    /// A config of explicit rules decodes only when it keeps the invariants, and a pair of rules
    /// that `ExplicitMembership::new()` accepts decodes.
    #[test]
    fn prop_explicit_config_decodes_only_with_the_invariants(
        pair in prop_oneof![(explicit_rule(), explicit_rule()), explicit_rule().prop_map(|rule| (rule.clone(), rule))],
        nodes in nodes(),
    ) {
        let (read, write) = pair;
        let built = ExplicitMembership::<u64, ()>::check_rules(&read, &write).is_ok();
        check_config(read, write, nodes, built)?;
    }

    /// A config of grid rules decodes only when it keeps the invariants, and the pair that
    /// `GridMembership::new()` builds decodes.
    #[test]
    fn prop_grid_config_decodes_only_with_the_invariants(
        pair in prop_oneof![
            (grid_rule(), grid_rule()),
            grid().prop_map(|grid| GridMembership::<u64, ()>::rules_from_grid(grid).expect("a valid grid")),
        ],
        nodes in nodes(),
    ) {
        let (read, write) = pair;
        let built = GridMembership::<u64, ()>::rules_from_grid(write.grid().to_vec()).ok() == Some((read.clone(), write.clone()));
        check_config(read, write, nodes, built)?;
    }

    /// A config of weighted rules decodes only when it keeps the invariants, and the pair that
    /// `WeightedMembership::new()` builds decodes.
    #[test]
    fn prop_weighted_config_decodes_only_with_the_invariants(
        pair in prop_oneof![
            (weighted_rule(), weighted_rule()),
            (weights(), any::<u64>()).prop_filter_map("a write weight above the total", |(weights, n)| {
                let total = weights.values().sum::<u64>();
                WeightedMembership::<u64, ()>::rules_from_weights(weights, 1 + n % total).ok()
            }),
        ],
        nodes in nodes(),
    ) {
        let (read, write) = pair;
        let rebuilt = WeightedMembership::<u64, ()>::rules_from_weights(write.weights().clone(), write.threshold());
        let built = rebuilt.ok() == Some((read.clone(), write.clone()));
        check_config(read, write, nodes, built)?;
    }

    /// A config of hierarchical rules decodes only when it keeps the invariants, and the pair that
    /// `HierarchicalMembership::new()` builds, the write rule and its dual, decodes.
    #[test]
    fn prop_hierarchical_config_decodes_only_with_the_invariants(
        pair in prop_oneof![
            (hierarchical_rule(), hierarchical_rule()),
            hierarchical_rule().prop_map(|write| (write.dual(), write)),
        ],
        nodes in nodes(),
    ) {
        let (read, write) = pair;
        let built = write.dual() == read;
        check_config(read, write, nodes, built)?;
    }
}
