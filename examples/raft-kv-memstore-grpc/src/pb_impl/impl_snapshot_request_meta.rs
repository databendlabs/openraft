use openraft::AnyError;
use openraft::macros::since;
use openraft::storage::AtLogPosition;

use crate::pb;
use crate::typ::Membership;
use crate::typ::SnapshotMeta;

impl pb::SnapshotRequestMeta {
    /// Encode a snapshot header from its vote and positioned metadata.
    #[since(version = "0.10.3")]
    pub fn new(vote: pb::Vote, meta: &SnapshotMeta) -> Self {
        let membership = meta.last_membership();
        Self {
            vote: Some(vote),
            last_log_id: meta.last_log_id().cloned().map(Into::into),
            last_membership_log_id: membership.map(|position| position.log_id.into()),
            last_membership: Some(
                membership.map_or_else(Membership::default, |position| position.payload.clone()).into(),
            ),
        }
    }

    /// Decode the vote and metadata, rejecting an incomplete vote or membership.
    #[since(version = "0.10.3")]
    pub fn into_parts(self) -> Result<(pb::Vote, SnapshotMeta), AnyError> {
        let vote = pb::Vote::require_wire_vote(self.vote, "snapshot meta")?;
        let last_membership =
            self.last_membership.ok_or_else(|| AnyError::error("Missing `last_membership` in snapshot meta"))?;
        let membership = Membership::try_from(last_membership)
            .map_err(|e| AnyError::error(format!("Invalid `last_membership` in snapshot meta: {}", e)))?;
        let last_membership = match self.last_membership_log_id {
            Some(log_id) => Some(AtLogPosition::new(log_id.into(), membership)),
            None if membership == Membership::default() => None,
            None => return Err(AnyError::error("non-default membership is missing its log ID")),
        };
        let last_log = self.last_log_id.map(|log_id| AtLogPosition::new(log_id.into(), ()));
        Ok((vote, SnapshotMeta::new(last_log, last_membership)))
    }
}
