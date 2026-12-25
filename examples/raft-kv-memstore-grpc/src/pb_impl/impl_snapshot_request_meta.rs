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
        Self {
            vote: Some(vote),
            last_log: meta.last_log().map(|position| position.log_id.into()),
            last_membership: meta.last_membership().map(|position| pb::MembershipAtLogPosition {
                log_id: Some(position.log_id.into()),
                membership: Some(position.payload.clone().into()),
            }),
        }
    }

    /// Decode the vote and metadata, rejecting an incomplete vote or membership.
    #[since(version = "0.10.3")]
    pub fn into_parts(self) -> Result<(pb::Vote, SnapshotMeta), AnyError> {
        let vote = pb::Vote::require_wire_vote(self.vote, "snapshot meta")?;
        let last_log = self.last_log.map(|log_id| AtLogPosition::new(log_id.into(), ()));
        let last_membership = match self.last_membership {
            None => None,
            Some(position) => {
                let log_id = position
                    .log_id
                    .ok_or_else(|| AnyError::error("Missing `last_membership.log_id` in snapshot meta"))?;
                let membership = position
                    .membership
                    .ok_or_else(|| AnyError::error("Missing `last_membership.membership` in snapshot meta"))?;
                let membership = Membership::try_from(membership)
                    .map_err(|e| AnyError::error(format!("Invalid `last_membership` in snapshot meta: {}", e)))?;
                Some(AtLogPosition::new(log_id.into(), membership))
            }
        };
        Ok((vote, SnapshotMeta::new(last_log, last_membership)))
    }
}

#[cfg(test)]
mod tests {
    use std::collections::BTreeMap;
    use std::collections::BTreeSet;

    use openraft::storage::AtLogPosition;
    use openraft::vote::RaftLeaderId;
    use openraft::vote::RaftVote;
    use prost::Message;

    use crate::pb;
    use crate::typ::LogId;
    use crate::typ::Membership;
    use crate::typ::SnapshotMeta;

    #[test]
    fn snapshot_meta_round_trips_both_positions() {
        let vote = pb::Vote::from_leader_id(pb::LeaderId::new(2, 2), true);
        let membership = Membership::new(
            vec![BTreeSet::from([2])],
            BTreeMap::from([(2, pb::Node {
                node_id: 2,
                rpc_addr: "127.0.0.1:5052".to_string(),
            })]),
        )
        .unwrap();
        let meta = SnapshotMeta::new(
            Some(AtLogPosition::new(LogId::new(2, 5), ())),
            Some(AtLogPosition::new(LogId::new(1, 2), membership)),
        );

        let bytes = pb::SnapshotRequestMeta::new(vote, &meta).encode_to_vec();
        let header = pb::SnapshotRequestMeta::decode(bytes.as_slice()).unwrap();
        assert_eq!((vote, meta), header.into_parts().unwrap());
    }

    #[test]
    fn snapshot_meta_round_trips_without_membership() {
        let vote = pb::Vote::from_leader_id(pb::LeaderId::new(1, 2), true);
        for last_log in [None, Some(AtLogPosition::new(LogId::new(1, 5), ()))] {
            let meta = SnapshotMeta::new(last_log, None);
            let header = pb::SnapshotRequestMeta::new(vote, &meta);
            assert!(header.last_membership.is_none());

            let bytes = header.encode_to_vec();
            let header = pb::SnapshotRequestMeta::decode(bytes.as_slice()).unwrap();
            assert_eq!((vote, meta), header.into_parts().unwrap());
        }
    }
}
