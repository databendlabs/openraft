//! Implement [`RaftLeaderId`] for protobuf defined LeaderId, so that it can be used in OpenRaft

use std::cmp::Ordering;
use std::fmt;

use openraft::vote::LeaderIdCompare;
use openraft::vote::RaftLeaderId;

use crate::protobuf as pb;

/// Implements PartialOrd for LeaderId to enforce the standard Raft behavior of at most one leader
/// per term.
///
/// In standard Raft, each term can have at most one leader. This is enforced by making leader IDs
/// with the same term incomparable (returning None), unless they refer to the same node.
///
/// This differs from the [`PartialOrd`] default implementation which would allow multiple leaders
/// in the same term by comparing node IDs.
impl PartialOrd for pb::LeaderId {
    #[inline]
    fn partial_cmp(&self, other: &Self) -> Option<Ordering> {
        LeaderIdCompare::std(self, other)
    }
}

/// A leader ID is never equal to a committed leader ID, which is just a term.
impl PartialEq<u64> for pb::LeaderId {
    fn eq(&self, _other: &u64) -> bool {
        false
    }
}

/// Compares a leader ID with a committed leader ID, as
/// [`leader_id_std::LeaderId`](openraft::impls::leader_id_std::LeaderId) does.
///
/// For the same term, the committed leader ID is greater, so the result is never `Equal`, in
/// agreement with `PartialEq<u64>`.
impl PartialOrd<u64> for pb::LeaderId {
    fn partial_cmp(&self, other: &u64) -> Option<Ordering> {
        if self.term == *other {
            Some(Ordering::Less)
        } else {
            self.term.partial_cmp(other)
        }
    }
}

impl fmt::Display for pb::LeaderId {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "T{}-N{}", self.term, self.node_id)
    }
}

impl RaftLeaderId for pb::LeaderId {
    type Term = u64;
    type NodeId = u64;
    type Committed = u64;

    fn new(term: u64, node_id: u64) -> Self {
        Self { term, node_id }
    }

    fn term(&self) -> u64 {
        self.term
    }

    fn node_id(&self) -> &u64 {
        &self.node_id
    }

    fn to_committed(&self) -> Self::Committed {
        self.term
    }
}

#[cfg(test)]
mod tests {
    use std::cmp::Ordering;

    use openraft::impls::leader_id_std;
    use openraft::vote::RaftLeaderId;

    use crate::protobuf as pb;

    /// Comparing a leader ID with a committed term gives the same result as the standard leader
    /// ID, and `partial_cmp` returns `Equal` exactly when `eq` returns true.
    #[test]
    fn test_partial_cmp_committed_matches_std() {
        let lid = pb::LeaderId::new(2, 3);
        let std_lid = leader_id_std::LeaderId::<u64, u64>::new(2, 3);

        for committed in [1u64, 2, 3] {
            let std_committed = leader_id_std::LeaderId::<u64, u64>::new(committed, 5).to_committed();

            let got = lid.partial_cmp(&committed);
            assert_eq!(std_lid.partial_cmp(&std_committed), got, "term {committed}");
            assert_eq!(lid == committed, got == Some(Ordering::Equal), "term {committed}");
        }

        assert_eq!(Some(Ordering::Greater), lid.partial_cmp(&1u64));
        assert_eq!(Some(Ordering::Less), lid.partial_cmp(&2u64));
        assert_eq!(Some(Ordering::Less), lid.partial_cmp(&3u64));
    }

    /// Two leaders of the same term on different nodes stay incomparable.
    #[test]
    fn test_partial_cmp_same_term_competing_leaders() {
        let a = pb::LeaderId::new(2, 3);
        let b = pb::LeaderId::new(2, 4);

        assert_eq!(None, a.partial_cmp(&b));
        assert_eq!(None, b.partial_cmp(&a));
        assert_eq!(Some(Ordering::Equal), a.partial_cmp(&a.clone()));
        assert_eq!(Some(Ordering::Less), a.partial_cmp(&pb::LeaderId::new(3, 1)));
    }
}
