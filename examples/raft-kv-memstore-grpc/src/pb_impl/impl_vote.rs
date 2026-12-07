use std::fmt;

use openraft::AnyError;
use openraft::vote::RaftVote;

use crate::pb;
use crate::typ::LeaderId;

impl pb::Vote {
    /// Decodes the required `vote` field of a protobuf message.
    pub(crate) fn require_wire_vote(vote: Option<Self>, message: &str) -> Result<Self, AnyError> {
        let vote = vote.ok_or_else(|| AnyError::error(format!("Missing `vote` in {}", message)))?;
        vote.check_leader_id("vote", message)?;
        Ok(vote)
    }

    /// Checks that a vote decoded from protobuf satisfies the `RaftVote` invariant.
    pub(crate) fn check_leader_id(&self, field: &str, message: &str) -> Result<(), AnyError> {
        if self.leader_id.is_none() {
            return Err(AnyError::error(format!("Missing `{}.leader_id` in {}", field, message)));
        }
        Ok(())
    }
}

impl RaftVote for pb::Vote {
    type LeaderId = LeaderId;

    fn from_leader_id(leader_id: LeaderId, committed: bool) -> Self {
        pb::Vote {
            leader_id: Some(leader_id),
            committed,
        }
    }

    fn leader_id(&self) -> &LeaderId {
        self.leader_id.as_ref().expect("Vote must have a leader_id")
    }

    fn is_committed(&self) -> bool {
        self.committed
    }
}

impl fmt::Display for pb::Vote {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(
            f,
            "<{}:{}>",
            self.leader_id(),
            if self.is_committed() { "Q" } else { "-" }
        )
    }
}
