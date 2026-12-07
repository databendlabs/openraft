use openraft::AnyError;

use crate::pb;
use crate::typ::VoteRequest;

impl From<VoteRequest> for pb::VoteRequest {
    fn from(vote_req: VoteRequest) -> Self {
        pb::VoteRequest {
            vote: Some(vote_req.vote),
            last_log_id: vote_req.last_log_id.map(|log_id| log_id.into()),
            leadership_transfer_from: vote_req.leadership_transfer_from,
        }
    }
}

/// Decodes a vote or pre-vote request, including the optional leadership-transfer vote.
impl TryFrom<pb::VoteRequest> for VoteRequest {
    type Error = AnyError;

    fn try_from(proto_vote_req: pb::VoteRequest) -> Result<Self, Self::Error> {
        let vote = pb::Vote::require_wire_vote(proto_vote_req.vote, "VoteRequest")?;
        if let Some(from) = &proto_vote_req.leadership_transfer_from {
            from.check_leader_id("leadership_transfer_from", "VoteRequest")?;
        }

        Ok(VoteRequest {
            vote,
            last_log_id: proto_vote_req.last_log_id.map(|log_id| log_id.into()),
            leadership_transfer_from: proto_vote_req.leadership_transfer_from,
        })
    }
}
