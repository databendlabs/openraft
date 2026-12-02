use std::collections::BTreeSet;

use crate::Membership;
use crate::node::Node;
use crate::node::NodeId;
use crate::quorum::QuorumSet;

impl<NID, N> QuorumSet for Membership<NID, N>
where
    NID: NodeId,
    N: Node,
{
    type Id = NID;
    type Iter = std::collections::btree_set::IntoIter<NID>;

    /// Returns `true` when `ids` holds a majority of every config.
    ///
    /// A membership without a config accepts no candidate set, like the quorum sets that
    /// [`read_quorum_set()`](crate::membership::RaftMembership::read_quorum_set) and
    /// [`write_quorum_set()`](crate::membership::RaftMembership::write_quorum_set) return.
    fn is_quorum<'a, I>(&self, ids: I) -> bool
    where I: Iterator<Item = &'a NID> + Clone {
        self.configs.is_quorum(ids)
    }

    fn ids(&self) -> Self::Iter {
        let mut ids = BTreeSet::new();
        for config in &self.configs {
            ids.extend(config.iter().cloned());
        }
        ids.into_iter()
    }
}

#[cfg(test)]
mod tests {
    use maplit::btreemap;
    use maplit::btreeset;

    use crate::Membership;
    use crate::engine::testing::UTConfig;
    use crate::membership::RaftMembership;
    use crate::quorum::QuorumSet;
    use crate::type_config::alias::StoredMembershipOf;

    // `Membership` is the joint of its `configs`. `is_quorum`/`ids` read only `configs`,
    // so the tests below leave `nodes` empty unless learners are part of the case.

    #[test]
    fn test_membership_is_quorum() -> anyhow::Result<()> {
        // Single config: simple majority.
        {
            let m12345 = Membership::<u64, ()> {
                configs: vec![btreeset! {1,2,3,4,5}],
                nodes: btreemap! {},
            };

            assert!(!m12345.is_quorum([0].iter()));
            assert!(!m12345.is_quorum([0, 1, 2].iter()));
            assert!(!m12345.is_quorum([6, 7, 8].iter()));
            assert!(m12345.is_quorum([1, 2, 3].iter()));
            assert!(m12345.is_quorum([3, 4, 5].iter()));
            assert!(m12345.is_quorum([1, 3, 4, 5].iter()));
        }

        // Joint config: must be a majority in every config.
        {
            let m12345_678 = Membership::<u64, ()> {
                configs: vec![btreeset! {1,2,3,4,5}, btreeset! {6,7,8}],
                nodes: btreemap! {},
            };

            assert!(!m12345_678.is_quorum([0].iter()));
            assert!(!m12345_678.is_quorum([0, 1, 2].iter()));
            assert!(!m12345_678.is_quorum([6, 7, 8].iter()));
            assert!(!m12345_678.is_quorum([1, 2, 3].iter()));
            assert!(m12345_678.is_quorum([1, 2, 3, 6, 7].iter()));
            assert!(m12345_678.is_quorum([1, 2, 3, 4, 7, 8].iter()));
        }

        Ok(())
    }

    /// `Membership`, `StoredMembership`, and the read and write quorum sets of `RaftMembership`
    /// accept the same candidate sets, and a membership without a voter accepts none.
    #[test]
    fn test_membership_is_quorum_matches_read_write_quorum_sets() {
        // The candidates repeat a voter, include learner 4, and include unknown node 9.
        let candidates: Vec<&[u64]> = vec![&[], &[1], &[1, 1], &[1, 2], &[1, 3, 3], &[1, 4], &[1, 9], &[1, 2, 4, 5]];

        // Each membership with the candidates it accepts.
        let cases: Vec<(Membership<u64, ()>, Vec<&[u64]>)> = vec![
            (Membership::default(), vec![]),
            (Membership::new_with_defaults(vec![], [1, 2]), vec![]),
            (Membership::new_with_defaults(vec![btreeset! {}], [1, 2]), vec![]),
            (
                Membership::new_with_defaults(vec![btreeset! {1, 2, 3}, btreeset! {}], []),
                vec![],
            ),
            (Membership::new_with_defaults(vec![btreeset! {1, 2, 3}], [4]), vec![
                &[1, 2],
                &[1, 3, 3],
                &[1, 2, 4, 5],
            ]),
            (
                Membership::new_with_defaults(vec![btreeset! {1, 2, 3}, btreeset! {3, 4, 5}], []),
                vec![&[1, 2, 4, 5]],
            ),
        ];

        for (membership, quorums) in cases {
            let stored = StoredMembershipOf::<UTConfig>::new(None, membership.clone());
            let read = membership.read_quorum_set();
            let write = membership.write_quorum_set();

            for ids in &candidates {
                let want = quorums.contains(ids);
                let ctx = format!("membership: {}, candidate: {:?}", membership, ids);
                assert_eq!(want, membership.is_quorum(ids.iter()), "Membership, {}", ctx);
                assert_eq!(want, stored.is_quorum(ids.iter()), "StoredMembership, {}", ctx);
                assert_eq!(want, read.is_quorum(ids.iter()), "read quorum set, {}", ctx);
                assert_eq!(want, write.is_quorum(ids.iter()), "write quorum set, {}", ctx);
            }
        }
    }

    #[test]
    fn test_membership_ids() -> anyhow::Result<()> {
        let m12345_678 = Membership::<u64, ()> {
            configs: vec![btreeset! {1,2,3,4,5}, btreeset! {4,5,6,7,8}],
            nodes: btreemap! {},
        };

        // Collect into a `Vec`, not a set, so a voter yielded twice fails the check: voters 4 and
        // 5 are in both configs and must appear once.
        assert_eq!(vec![1, 2, 3, 4, 5, 6, 7, 8], m12345_678.ids().collect::<Vec<_>>());

        Ok(())
    }
}
