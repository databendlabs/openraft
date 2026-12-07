use openraft::AnyError;

use crate::pb;
use crate::typ::VoteResponse;

impl From<VoteResponse> for pb::VoteResponse {
    fn from(vote_resp: VoteResponse) -> Self {
        pb::VoteResponse {
            vote: Some(vote_resp.vote),
            vote_granted: vote_resp.vote_granted,
            last_log_id: vote_resp.last_log_id.map(|log_id| log_id.into()),
        }
    }
}

/// Decodes a vote or pre-vote response from the wire.
///
/// A response without `vote` or `vote.leader_id` is an error that names the missing field.
impl TryFrom<pb::VoteResponse> for VoteResponse {
    type Error = AnyError;

    fn try_from(proto_vote_resp: pb::VoteResponse) -> Result<Self, Self::Error> {
        let vote = pb::Vote::require_wire_vote(proto_vote_resp.vote, "VoteResponse")?;
        let last_log_id = proto_vote_resp.last_log_id.map(|log_id| log_id.into());
        Ok(VoteResponse::new(vote, last_log_id, proto_vote_resp.vote_granted))
    }
}

#[cfg(test)]
mod tests {
    use openraft::vote::RaftLeaderId;
    use openraft::vote::RaftVote;
    use prost::Message;

    use crate::pb;
    use crate::typ::LogId;
    use crate::typ::VoteResponse;

    /// A response keeps its fields across the wire, with or without a last log id.
    #[test]
    fn round_trip() -> Result<(), prost::DecodeError> {
        let vote = pb::Vote::from_leader_id(pb::LeaderId::new(3, 1), false);

        for (last_log_id, granted) in [(None, false), (Some(LogId::new(2, 5)), true)] {
            let response = VoteResponse::new(vote, last_log_id, granted);

            let bytes = pb::VoteResponse::from(response.clone()).encode_to_vec();
            let decoded = pb::VoteResponse::decode(bytes.as_slice())?;
            let actual = VoteResponse::try_from(decoded).unwrap();

            assert_eq!(response, actual);
        }
        Ok(())
    }

    /// A response without a vote fails to decode with an error that names the field.
    #[test]
    fn missing_vote() {
        let no_vote = pb::VoteResponse {
            vote: None,
            vote_granted: true,
            last_log_id: Some(LogId::new(2, 5).into()),
        };

        let err = VoteResponse::try_from(no_vote).unwrap_err();
        assert_eq!("Missing `vote` in VoteResponse", err.to_string());
    }

    #[test]
    fn vote_without_leader_id() {
        tracing::info!("--- reject a vote response whose vote has no leader ID");
        {
            let response = pb::VoteResponse {
                vote: Some(pb::Vote::default()),
                vote_granted: false,
                last_log_id: None,
            };
            let err = VoteResponse::try_from(response).unwrap_err();
            assert_eq!("Missing `vote.leader_id` in VoteResponse", err.to_string());
        }
    }
}
