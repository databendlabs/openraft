use std::cmp::Ordering;
use std::fmt;

use crate::vote::RaftLeaderId;
use crate::vote::Vote;
use crate::vote::raft_vote::RaftVote;

/// Similar to [`Vote`] but with a reference to the `LeaderId`,
/// and provide ordering and display implementation.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct RefVote<'a, LID>
where LID: RaftLeaderId
{
    pub(crate) leader_id: &'a LID,
    pub(crate) committed: bool,
}

impl<'a, LID> RefVote<'a, LID>
where LID: RaftLeaderId
{
    pub(crate) fn new(leader_id: &'a LID, committed: bool) -> Self {
        Self { leader_id, committed }
    }

    pub(crate) fn is_committed(&self) -> bool {
        self.committed
    }

    #[allow(dead_code)]
    pub(crate) fn to_owned(&self) -> Vote<LID> {
        Vote::from_leader_id(self.leader_id.clone(), self.committed)
    }
}

// Votes compare by leader ID first, and `committed` decides only when leader IDs do not:
// - Leader IDs that compare as less or greater decide the order; `committed` is ignored.
// - Equal leader IDs: a committed vote is greater than an uncommitted one.
// - Incomparable leader IDs, such as standard leader IDs of two nodes in one term: a committed vote
//   is greater than an uncommitted one, and two votes with the same `committed` flag are
//   incomparable.
//
// In a correct cluster, at most one of two incomparable leader IDs wins an election, so their
// votes are never both committed. That is a protocol invariant, not a property of this
// comparison: `RefVote::new` accepts any leader ID and flag, and two committed votes with
// incomparable leader IDs compare as `None`.
impl<'a, LID> PartialOrd for RefVote<'a, LID>
where LID: RaftLeaderId
{
    #[inline]
    fn partial_cmp(&self, other: &RefVote<'a, LID>) -> Option<Ordering> {
        match PartialOrd::partial_cmp(&self.leader_id, &other.leader_id) {
            Some(Ordering::Equal) => PartialOrd::partial_cmp(&self.committed, &other.committed),
            None => {
                // A committed vote is greater, to minimize election conflict: a node that voted
                // for a candidate accepts the leader elected with an incomparable leader ID, and
                // a node that has accepted that leader rejects the candidate.
                // Matching flags stay incomparable, including two committed votes, which a
                // correct election never produces.
                match (self.committed, other.committed) {
                    (false, false) => None,
                    (true, false) => Some(Ordering::Greater),
                    (false, true) => Some(Ordering::Less),
                    (true, true) => None,
                }
            }
            // Some(non-equal)
            cmp => cmp,
        }
    }
}

impl<LID> fmt::Display for RefVote<'_, LID>
where LID: RaftLeaderId
{
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(
            f,
            "<{}:{}>",
            self.leader_id,
            if self.is_committed() { "Q" } else { "-" }
        )
    }
}
