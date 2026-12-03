use std::cmp::Ordering;
use std::fmt;

use openraft::impls::leader_id_std::LeaderId;
use openraft::vote::RaftLeaderId;
use openraft::vote::RaftVote;

use super::MsgPackVote;

openraft::declare_raft_types!(
    /// A type config with standard Raft leader IDs and [`MetaVote`] as its vote.
    MetaVoteConfig:
        LeaderId = LeaderId<u64, u64>,
        Vote = MetaVote,
);

/// A custom vote whose equality also compares `meta`, a field the Raft
/// protocol ignores, such as storage metadata.
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
struct MetaVote {
    leader_id: LeaderId<u64, u64>,
    committed: bool,
    meta: u64,
}

impl MetaVote {
    /// Builds a vote for the leader ID `(term, node_id)` that carries `meta`.
    fn new(term: u64, node_id: u64, committed: bool, meta: u64) -> Self {
        Self {
            leader_id: LeaderId::new(term, node_id),
            committed,
            meta,
        }
    }
}

impl fmt::Display for MetaVote {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let committed = if self.committed { "Q" } else { "-" };
        write!(f, "<{}:{}, meta={}>", self.leader_id, committed, self.meta)
    }
}

impl RaftVote for MetaVote {
    type LeaderId = LeaderId<u64, u64>;

    fn from_leader_id(leader_id: Self::LeaderId, committed: bool) -> Self {
        Self {
            leader_id,
            committed,
            meta: 0,
        }
    }

    fn leader_id(&self) -> &Self::LeaderId {
        &self.leader_id
    }

    fn is_committed(&self) -> bool {
        self.committed
    }
}

/// Votes that differ only in a field of the custom vote type are equal as
/// wrappers, as their comparison returns `Equal`.
#[test]
fn test_vote_eq_ignores_custom_vote_fields() {
    let a = MetaVote::new(2, 1, true, 7);
    let b = MetaVote::new(2, 1, true, 8);
    assert_ne!(a, b, "the custom vote type compares `meta` too");

    let a = MsgPackVote::<MetaVoteConfig>(a);
    let b = MsgPackVote::<MetaVoteConfig>(b);
    assert_eq!(a.partial_cmp(&b), Some(Ordering::Equal));
    assert_eq!(b.partial_cmp(&a), Some(Ordering::Equal));
    assert_eq!(a, b);
    assert_eq!(b, a);
}

/// Wrappers are equal exactly when their comparison returns `Equal`.
#[test]
fn test_vote_eq_agrees_with_partial_cmp() {
    let base = MsgPackVote::<MetaVoteConfig>(MetaVote::new(2, 1, false, 7));

    let cases = [
        ("other meta", MetaVote::new(2, 1, false, 8), Some(Ordering::Equal)),
        ("higher term", MetaVote::new(3, 1, false, 7), Some(Ordering::Less)),
        ("lower term", MetaVote::new(1, 1, false, 7), Some(Ordering::Greater)),
        ("committed", MetaVote::new(2, 1, true, 7), Some(Ordering::Less)),
        ("same term, other node", MetaVote::new(2, 2, false, 7), None),
        (
            "same term, other node, committed",
            MetaVote::new(2, 2, true, 7),
            Some(Ordering::Less),
        ),
    ];

    for (change, other, ordering) in cases {
        let other = MsgPackVote::<MetaVoteConfig>(other);
        let want_eq = ordering == Some(Ordering::Equal);

        assert_eq!(base.partial_cmp(&other), ordering, "{change}");
        assert_eq!(other.partial_cmp(&base), ordering.map(Ordering::reverse), "{change}");
        assert_eq!(base == other, want_eq, "{change}");
        assert_eq!(other == base, want_eq, "{change}");
    }
}
