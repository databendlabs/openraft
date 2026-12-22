use std::fmt;

use crate::vote::RaftLeaderId;
use crate::vote::RaftVote;
use crate::vote::Vote;
use crate::vote::leader_id::raft_leader_id::RaftLeaderIdExt;
use crate::vote::ref_vote::RefVote;

/// A vote for a leader ID whose `committed` flag is always `false`.
///
/// It stores only the leader ID. [`is_committed`](RaftVote::is_committed) returns `false`, and
/// [`into_vote`](Self::into_vote) and [`into_internal_vote`](Self::into_internal_vote) build a
/// vote with `committed = false`.
///
/// This type does not prove that no quorum granted the leader ID.
/// [`to_non_committed`](crate::vote::raft_vote::RaftVoteExt::to_non_committed) builds it from
/// any vote, committed or not, and callers use it to clear the commitment on purpose:
/// - On startup, a former leader demotes its committed vote to this form in memory, without saving
///   it, so that it restarts as a follower.
/// - The Vote and Pre-Vote response handlers adopt a greater vote from a reply in this form, so
///   that a committed vote in a reply cannot make this node a leader.
#[derive(Debug, Clone)]
#[derive(PartialEq, Eq)]
#[derive(PartialOrd)]
#[cfg_attr(feature = "serde", derive(serde::Deserialize, serde::Serialize), serde(bound = ""))]
pub(crate) struct UncommittedVote<LID>
where LID: RaftLeaderId
{
    leader_id: LID,
}

impl<LID> Default for UncommittedVote<LID>
where
    LID: RaftLeaderId,
    LID::NodeId: Default,
{
    fn default() -> Self {
        Self {
            leader_id: LID::new_with_default_term(LID::NodeId::default()),
        }
    }
}

impl<LID> UncommittedVote<LID>
where LID: RaftLeaderId
{
    pub(crate) fn new(leader_id: LID) -> Self {
        Self { leader_id }
    }

    /// Convert to the user-facing vote type.
    pub(crate) fn into_vote<V: RaftVote<LeaderId = LID>>(self) -> V {
        V::from_leader_id(self.leader_id, false)
    }

    pub(crate) fn into_internal_vote(self) -> Vote<LID> {
        Vote::from_leader_id(self.leader_id, false)
    }
}

impl<LID> RaftVote for UncommittedVote<LID>
where LID: RaftLeaderId
{
    type LeaderId = LID;

    fn from_leader_id(leader_id: LID, _committed: bool) -> Self {
        Self { leader_id }
    }

    fn leader_id(&self) -> &LID {
        &self.leader_id
    }

    fn is_committed(&self) -> bool {
        false
    }
}

impl<LID> fmt::Display for UncommittedVote<LID>
where LID: RaftLeaderId
{
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let ref_vote = RefVote::new(&self.leader_id, false);
        ref_vote.fmt(f)
    }
}

#[cfg(test)]
mod tests {
    use super::UncommittedVote;
    use crate::vote::RaftLeaderId;
    use crate::vote::leader_id_adv;

    #[test]
    fn test_display() {
        let vote = UncommittedVote::new(leader_id_adv::LeaderId::<u64, u64>::new(1, 2));
        assert_eq!("<T1-N2:->", vote.to_string());
    }
}
