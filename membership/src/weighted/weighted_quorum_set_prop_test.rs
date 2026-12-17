//! Property tests of [`WeightedQuorumSet`] against sums of its weights, computed in `u128`.

use std::collections::BTreeMap;
use std::collections::BTreeSet;

use proptest::collection;
use proptest::option;
use proptest::prop_assert;
use proptest::prop_assert_eq;
use proptest::prop_oneof;
use proptest::proptest;
use proptest::strategy::Just;
use proptest::strategy::Strategy;

use crate::quorum::QuorumIntersection;
use crate::quorum::QuorumSet;
use crate::quorum::WeightedQuorumSet;

/// An ID that no generated rule weighs. Generated rules weigh some of the IDs 1 to 6.
const UNWEIGHED: u64 = 9;

/// Where a threshold sits relative to the total weight of its rule.
#[derive(Debug, Clone, Copy)]
enum Threshold {
    Small(u64),
    /// Half the total weight, plus an offset.
    Half(i8),
    /// The total weight, plus an offset.
    Total(i8),
    Max,
}

impl Threshold {
    /// Returns the threshold for a rule of total weight `total`, at least 1 and at most
    /// `u64::MAX`.
    fn resolve(self, total: u128) -> u64 {
        let value = match self {
            Self::Small(threshold) => i128::from(threshold),
            Self::Half(offset) => (total / 2) as i128 + i128::from(offset),
            Self::Total(offset) => total as i128 + i128::from(offset),
            Self::Max => i128::from(u64::MAX),
        };
        value.clamp(1, i128::from(u64::MAX)) as u64
    }
}

fn threshold_strategy() -> impl Strategy<Value = Threshold> {
    prop_oneof![
        (1u64..=4).prop_map(Threshold::Small),
        (-2i8..=2).prop_map(Threshold::Half),
        (-2i8..=2).prop_map(Threshold::Total),
        Just(Threshold::Max),
    ]
}

/// Returns weights for 0 to 6 of the IDs 1 to 6, each small, next to `u64::MAX`, or any.
fn weights_strategy() -> impl Strategy<Value = BTreeMap<u64, u64>> {
    let weight = prop_oneof![1u64..=4, (u64::MAX - 3)..=u64::MAX, 1u64..=u64::MAX];
    collection::btree_map(1u64..=6, weight, 0..=6)
}

/// Returns the sum of the weights of the distinct IDs in `ids` that `rule` weighs.
fn weight_of<'a, I>(rule: &WeightedQuorumSet<u64>, ids: I) -> u128
where I: IntoIterator<Item = &'a u64> {
    let distinct = ids.into_iter().collect::<BTreeSet<_>>();
    distinct.into_iter().filter_map(|id| rule.weights().get(id)).map(|weight| u128::from(*weight)).sum()
}

/// Builds a rule with `weights`, whose threshold sits where `threshold` says.
fn rule(weights: BTreeMap<u64, u64>, threshold: Threshold) -> WeightedQuorumSet<u64> {
    let total = weights.values().map(|weight| u128::from(*weight)).sum();
    let threshold = threshold.resolve(total);
    WeightedQuorumSet::new(threshold, weights).expect("the threshold and every weight are at least 1")
}

proptest! {
    /// `is_quorum()` accepts an ID set exactly when its distinct IDs that the rule weighs reach the
    /// threshold together. Repeated and unweighed IDs add nothing, and the sum never overflows.
    #[test]
    fn prop_is_quorum_matches_weight_sum(
        weights in weights_strategy(),
        threshold in threshold_strategy(),
        ids in collection::vec(prop_oneof![1u64..=6, Just(UNWEIGHED)], 0..=10),
    ) {
        let rule = rule(weights, threshold);

        let want = weight_of(&rule, &ids) >= u128::from(rule.threshold());
        prop_assert_eq!(rule.is_quorum(ids.iter()), want, "rule: {:?}", rule);
    }

    /// `intersects_with()` returns `Some(true)` exactly when both rules hold the same weights and
    /// their thresholds sum to more than the total weight, and `None` otherwise. When it returns
    /// `Some(true)`, no quorum of one rule is disjoint from a quorum of the other.
    #[test]
    fn prop_intersects_with_is_exact_and_sound(
        weights in weights_strategy(),
        other_weights in option::weighted(0.3, weights_strategy()),
        threshold in threshold_strategy(),
        other_threshold in threshold_strategy(),
    ) {
        let other_weights = other_weights.unwrap_or_else(|| weights.clone());
        let a = rule(weights, threshold);
        let b = rule(other_weights, other_threshold);

        let total = weight_of(&a, a.weights().keys());
        let thresholds = u128::from(a.threshold()) + u128::from(b.threshold());
        let want = (a.weights() == b.weights() && thresholds > total).then_some(true);
        let got = a.intersects_with(&b);
        prop_assert_eq!(got, want, "a: {:?}, b: {:?}", a, b);

        if got == Some(true) {
            // Both rules accept supersets of their quorums, so a quorum of `a` and a disjoint quorum
            // of `b` exist exactly when some split of their IDs gives each rule a quorum.
            let ids = a.weights().keys().chain(b.weights().keys()).copied().collect::<BTreeSet<_>>();
            let ids = ids.into_iter().collect::<Vec<_>>();
            for split in 0u32..1 << ids.len() {
                let in_a = |i: usize| split & (1 << i) != 0;
                let a_side = ids.iter().enumerate().filter(|(i, _)| in_a(*i)).map(|(_, id)| *id).collect::<Vec<_>>();
                let b_side = ids.iter().enumerate().filter(|(i, _)| !in_a(*i)).map(|(_, id)| *id).collect::<Vec<_>>();

                let a_quorum = weight_of(&a, &a_side) >= u128::from(a.threshold());
                let b_quorum = weight_of(&b, &b_side) >= u128::from(b.threshold());
                prop_assert!(!(a_quorum && b_quorum), "disjoint quorums {:?} and {:?} of a: {:?}, b: {:?}", a_side, b_side, a, b);
            }
        }
    }
}
