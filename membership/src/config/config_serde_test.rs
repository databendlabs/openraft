//! Tests of what decoding a [`Config`] checks.

use std::fmt::Debug;

use maplit::btreemap;
use maplit::btreeset;
use serde::Serialize;
use serde::de::DeserializeOwned;

use crate::config::Config;
use crate::quorum::ExplicitQuorumSet;
use crate::quorum::GridQuorumSet;
use crate::quorum::GridRule;
use crate::quorum::Group;
use crate::quorum::HierarchicalQuorumSet;
use crate::quorum::Joint;
use crate::quorum::QuorumIntersection;
use crate::quorum::QuorumSet;
use crate::quorum::WeightedQuorumSet;

const NOT_PROVEN: &str = "the read rule is not proven to meet the write rule";

/// Encodes a membership of one config with the rules `read` and `write` and a node for each of
/// `nodes`, and decodes it.
fn decode<Q>(read: Q, write: Q, nodes: impl IntoIterator<Item = u64>) -> Result<Joint<Config<(), Q>>, String>
where Q: QuorumSet<Id = u64> + QuorumIntersection<Q> + Clone + Debug + Eq + Serialize + DeserializeOwned {
    let nodes = nodes.into_iter().map(|node_id| (node_id, ((), None))).collect();
    let membership = Joint {
        parts: vec![Config { read, write, nodes }],
    };
    let json = serde_json::to_string(&membership).unwrap();
    serde_json::from_str(&json).map_err(|e| e.to_string())
}

/// Returns the error of `decoded`, which must have failed.
fn error<T: Debug>(decoded: Result<T, String>) -> String {
    decoded.unwrap_err()
}

/// Decoding rejects a voter without a node, as the constructors do.
#[test]
fn test_deserialize_rejects_a_voter_without_a_node() {
    let rule = ExplicitQuorumSet::new([btreeset! {1, 2}]).unwrap();

    let decoded = decode(rule.clone(), rule.clone(), [1]);
    assert!(error(decoded).contains("Node 2 not found"));

    let decoded = decode(rule.clone(), rule, [1, 2, 3]);
    assert!(decoded.is_ok(), "{decoded:?}");
}

/// Decoding rejects a read or write rule that accepts no set, which no constructor builds: an
/// empty list of quorums, or a threshold above the total weight.
#[test]
fn test_deserialize_rejects_a_rule_that_accepts_no_set() {
    let empty = ExplicitQuorumSet::<u64>::new([]).unwrap();
    let one = ExplicitQuorumSet::new([btreeset! {1}]).unwrap();
    assert!(error(decode(empty.clone(), one.clone(), [1])).contains("the read rule accepts no set"));
    assert!(error(decode(one, empty, [1])).contains("the write rule accepts no set"));

    let weights = btreemap! {1 => 1, 2 => 1};
    let unreachable = WeightedQuorumSet::new(3, weights.clone()).unwrap();
    let all = WeightedQuorumSet::new(2, weights).unwrap();
    assert!(error(decode(all, unreachable, [1, 2])).contains("the write rule accepts no set"));
}

/// Decoding rejects a read rule that misses a write quorum, and one whose intersection with the
/// write rule the check cannot prove. It accepts the pair that the constructor builds.
#[test]
fn test_deserialize_rejects_rules_not_proven_to_meet() {
    let read = ExplicitQuorumSet::new([btreeset! {1}]).unwrap();
    let write = ExplicitQuorumSet::new([btreeset! {2}]).unwrap();
    assert!(error(decode(read, write, [1, 2])).contains(NOT_PROVEN));

    // Two rows share no voter, and the check gives no answer for two `OnePerRow` rules.
    let grid = vec![vec![1, 2], vec![3, 4]];
    let full_row = GridQuorumSet::new(grid.clone(), GridRule::FullRow).unwrap();
    let one_per_row = GridQuorumSet::new(grid, GridRule::OnePerRow).unwrap();
    assert!(error(decode(full_row.clone(), full_row.clone(), 1..=4)).contains(NOT_PROVEN));
    assert!(error(decode(one_per_row.clone(), one_per_row.clone(), 1..=4)).contains(NOT_PROVEN));
    let decoded = decode(full_row, one_per_row, 1..=4);
    assert!(decoded.is_ok(), "{decoded:?}");

    // Thresholds that do not sum to more than the total weight.
    let weights = btreemap! {1 => 1, 2 => 1};
    let one = WeightedQuorumSet::new(1, weights.clone()).unwrap();
    let two = WeightedQuorumSet::new(2, weights).unwrap();
    assert!(error(decode(one.clone(), one.clone(), [1, 2])).contains(NOT_PROVEN));
    let decoded = decode(two, one, [1, 2]);
    assert!(decoded.is_ok(), "{decoded:?}");

    // Quorum sizes that do not sum to more than the member count of the group.
    let any_one = HierarchicalQuorumSet::new(Group::of_voters(1, [1, 2, 3])).unwrap();
    assert!(error(decode(any_one.clone(), any_one.clone(), [1, 2, 3])).contains(NOT_PROVEN));
    let decoded = decode(any_one.dual(), any_one, [1, 2, 3]);
    assert!(decoded.is_ok(), "{decoded:?}");
}
