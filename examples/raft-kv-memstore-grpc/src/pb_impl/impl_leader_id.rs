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

impl PartialEq<u64> for pb::LeaderId {
    fn eq(&self, _other: &u64) -> bool {
        false
    }
}

impl PartialOrd<u64> for pb::LeaderId {
    fn partial_cmp(&self, other: &u64) -> Option<Ordering> {
        self.term.partial_cmp(other)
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

    fn recover_vote(committed: &Self::Committed, local_id: Option<&u64>) -> Option<(Self, bool)> {
        Some((Self::new(committed.checked_add(1)?, *local_id?), false))
    }
}
