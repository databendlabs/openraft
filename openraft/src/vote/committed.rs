use std::cmp::Ordering;
use std::fmt;

use crate::vote::RaftLeaderId;
use crate::vote::RaftVote;
use crate::vote::Vote;
use crate::vote::leader_id::raft_leader_id::RaftLeaderIdExt;
use crate::vote::ref_vote::RefVote;

/// A committed vote: a leader ID with an implicit `committed = true`.
///
/// It stores only the leader ID. [`RaftVote::is_committed()`] always returns `true`, and
/// [`into_vote()`](Self::into_vote) and [`into_internal_vote()`](Self::into_internal_vote) build a
/// vote with `committed` set.
///
/// Neither [`new()`](Self::new) nor [`RaftVoteExt::to_committed()`] checks that a quorum granted
/// the leader ID; the caller establishes it. A `CommittedVote` normally holds the vote of an
/// elected leader, which [`Candidate::into_leader()`] commits, or a committed vote that a leader
/// sent to this node. [`Engine::initialize()`] is the exception: it commits a default-term vote
/// for this node without an election, and uses it to append the membership log at index 0.
///
/// [`RaftVoteExt::to_committed()`]: crate::vote::raft_vote::RaftVoteExt::to_committed
/// [`Candidate::into_leader()`]: crate::proposer::Candidate::into_leader
/// [`Engine::initialize()`]: crate::engine::Engine::initialize
#[derive(Debug, Clone)]
#[derive(PartialEq, Eq)]
#[derive(PartialOrd)]
#[cfg_attr(feature = "serde", derive(serde::Deserialize, serde::Serialize), serde(bound = ""))]
pub(crate) struct CommittedVote<LID>
where LID: RaftLeaderId
{
    leader_id: LID,
}

impl<LID> Default for CommittedVote<LID>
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

/// Committed votes are ordered by their leader IDs.
///
/// `cmp()` panics if the two leader IDs are incomparable, so the protocol must keep the committed
/// votes it compares comparable. [`Candidate::new()`] picks the election rule from
/// [`RaftLeaderId::TOTALLY_ORDERED`], and each rule keeps the votes of elected leaders comparable
/// in its own way, as [election quorum](crate::docs::protocol::election_quorum) explains:
///
/// - Totally ordered leader IDs, such as advanced leader IDs, need no quorum overlap. A candidate
///   wins with a read quorum alone, and two read quorums may share no voter: with read quorums
///   `{1,2}` and `{3,4}`, nodes 1 and 4 can both win one term. Their advanced leader IDs still
///   compare by `(term, node_id)`.
/// - Standard leader IDs of one term and different nodes are incomparable. A candidate wins only
///   with a vote set that is both a read quorum and a write quorum. Every read quorum intersects
///   every write quorum, so any two winning vote sets share a voter. A voter grants only a vote
///   that is at least the vote it holds, so it grants one standard leader ID per term, and at most
///   one candidate wins a term.
///
/// The vote that [`Engine::initialize()`] commits has no quorum behind it, so neither rule covers
/// it. It has the default term, and every elected leader has a greater term, so it compares less
/// than the vote of every elected leader.
///
/// [`Candidate::new()`]: crate::proposer::Candidate::new
/// [`Engine::initialize()`]: crate::engine::Engine::initialize
#[allow(clippy::derive_ord_xor_partial_ord)]
impl<LID> Ord for CommittedVote<LID>
where LID: RaftLeaderId
{
    fn cmp(&self, other: &Self) -> Ordering {
        let self_ref = RefVote::new(&self.leader_id, true);
        let other_ref = RefVote::new(&other.leader_id, true);
        self_ref.partial_cmp(&other_ref).unwrap()
    }
}

impl<LID> CommittedVote<LID>
where LID: RaftLeaderId
{
    pub(crate) fn new(leader_id: LID) -> Self {
        Self { leader_id }
    }

    pub(crate) fn committed_leader_id(&self) -> LID::Committed {
        self.leader_id().to_committed()
    }

    #[allow(dead_code)]
    pub(crate) fn node_id(&self) -> &LID::NodeId {
        self.leader_id.node_id()
    }

    /// Convert to the user-facing vote type.
    pub(crate) fn into_vote<V: RaftVote<LeaderId = LID>>(self) -> V {
        V::from_leader_id(self.leader_id, true)
    }

    pub(crate) fn into_internal_vote(self) -> Vote<LID> {
        Vote::from_leader_id(self.leader_id, true)
    }
}

impl<LID> fmt::Display for CommittedVote<LID>
where LID: RaftLeaderId
{
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let ref_vote = RefVote::new(&self.leader_id, true);
        ref_vote.fmt(f)
    }
}

impl<LID> RaftVote for CommittedVote<LID>
where LID: RaftLeaderId
{
    type LeaderId = LID;

    fn from_leader_id(_leader_id: LID, _committed: bool) -> Self {
        unreachable!("CommittedVote should only be built from a Vote")
    }

    fn leader_id(&self) -> &LID {
        &self.leader_id
    }

    fn is_committed(&self) -> bool {
        true
    }
}

#[cfg(test)]
mod committed_test;
