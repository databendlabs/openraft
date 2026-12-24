use openraft::AnyError;

use crate::pb;
use crate::typ::AppendEntriesRequest;
use crate::typ::Entry;

/// Decodes an append-entries request from the wire.
///
/// Protobuf lets a message omit any field, so a request without the `vote` that
/// [`AppendEntriesRequest`] requires, or whose vote lacks its `leader_id`, is an error that names
/// the missing field. `prev_log_id` and `leader_commit` stay optional.
///
/// Each entry is decoded as [`Entry::try_from`] describes, so a request with an entry that holds
/// both `app_data` and `membership`, or a membership without node metadata for a voter, is an
/// error that names the entry. A blank entry, which holds neither, is valid.
impl TryFrom<pb::AppendEntriesRequest> for AppendEntriesRequest {
    type Error = AnyError;

    fn try_from(proto_req: pb::AppendEntriesRequest) -> Result<Self, Self::Error> {
        let vote = pb::Vote::require_wire_vote(proto_req.vote, "AppendEntriesRequest")?;
        let entries = proto_req
            .entries
            .into_iter()
            .map(|entry| Entry::try_from(entry).map_err(|e| e.add_context(|| "decoding AppendEntriesRequest")))
            .collect::<Result<_, _>>()?;

        Ok(AppendEntriesRequest {
            vote,
            prev_log_id: proto_req.prev_log_id.map(|log_id| log_id.into()),
            entries,
            leader_commit: proto_req.leader_commit.map(|log_id| log_id.into()),
        })
    }
}

impl From<AppendEntriesRequest> for pb::AppendEntriesRequest {
    fn from(value: AppendEntriesRequest) -> Self {
        pb::AppendEntriesRequest {
            vote: Some(value.vote),
            prev_log_id: value.prev_log_id.map(|log_id| log_id.into()),
            entries: value.entries.into_iter().map(pb::Entry::from).collect(),
            leader_commit: value.leader_commit.map(|log_id| log_id.into()),
        }
    }
}

#[cfg(test)]
mod tests {
    use maplit::btreemap;
    use maplit::btreeset;
    use openraft::entry::RaftEntry;
    use openraft::vote::RaftLeaderId;
    use openraft::vote::RaftVote;
    use prost::Message;

    use crate::pb;
    use crate::typ::AppendEntriesRequest;
    use crate::typ::Entry;
    use crate::typ::LogId;
    use crate::typ::Membership;

    /// A request keeps its fields across the wire, with or without the optional log ids, and with
    /// blank, normal, and membership entries.
    #[test]
    fn round_trip() -> Result<(), prost::DecodeError> {
        let vote = pb::Vote::from_leader_id(pb::LeaderId::new(3, 1), true);
        let entry = Entry::new_normal(LogId::new(3, 6), pb::SetRequest {
            key: "k".to_string(),
            value: "v".to_string(),
        });
        let blank = Entry::new_blank(LogId::new(3, 7));
        let node = pb::Node {
            node_id: 1,
            rpc_addr: "127.0.0.1:5051".to_string(),
        };
        let membership = Membership::new(vec![btreeset! {1}], btreemap! {1 => node}).unwrap();
        let membership = Entry::new_membership(LogId::new(3, 8), membership);

        let cases = [
            (None, vec![], None),
            (Some(LogId::new(2, 5)), vec![entry], Some(LogId::new(2, 4))),
            (Some(LogId::new(3, 6)), vec![blank, membership], None),
        ];
        for (prev_log_id, entries, leader_commit) in cases {
            let request = AppendEntriesRequest {
                vote,
                prev_log_id,
                entries,
                leader_commit,
            };

            let bytes = pb::AppendEntriesRequest::from(request.clone()).encode_to_vec();
            let decoded = pb::AppendEntriesRequest::decode(bytes.as_slice())?;
            let actual = AppendEntriesRequest::try_from(decoded).unwrap();

            assert_eq!(request.vote, actual.vote);
            assert_eq!(request.prev_log_id, actual.prev_log_id);
            assert_eq!(request.entries, actual.entries);
            assert_eq!(request.leader_commit, actual.leader_commit);
        }
        Ok(())
    }

    /// A request without a vote, or with a vote that lacks its leader ID, fails to decode with an
    /// error that names the field.
    #[test]
    fn missing_vote() {
        let complete = pb::AppendEntriesRequest {
            vote: Some(pb::Vote::from_leader_id(pb::LeaderId::new(3, 1), true)),
            prev_log_id: Some(LogId::new(2, 5).into()),
            entries: vec![],
            leader_commit: Some(LogId::new(2, 4).into()),
        };
        let no_leader_id = pb::Vote {
            leader_id: None,
            committed: true,
        };
        let incomplete = [
            ("vote", pb::AppendEntriesRequest {
                vote: None,
                ..complete.clone()
            }),
            ("vote.leader_id", pb::AppendEntriesRequest {
                vote: Some(no_leader_id),
                ..complete
            }),
        ];

        for (field, request) in incomplete {
            let err = AppendEntriesRequest::try_from(request).unwrap_err();
            assert_eq!(format!("Missing `{}` in AppendEntriesRequest", field), err.to_string());
        }
    }

    /// A request with an entry that holds both `app_data` and `membership` fails to decode with an
    /// error that names the entry, even after a valid entry.
    #[test]
    fn entry_with_two_payloads() {
        let normal = pb::Entry {
            term: 3,
            index: 6,
            app_data: Some(pb::SetRequest {
                key: "k".to_string(),
                value: "v".to_string(),
            }),
            membership: None,
        };
        let both = pb::Entry {
            index: 7,
            membership: Some(pb::Membership {
                configs: vec![pb::NodeIdSet {
                    node_ids: btreemap! {1 => ()},
                }],
                nodes: btreemap! {1 => pb::Node { node_id: 1, rpc_addr: "127.0.0.1:5051".to_string() }},
            }),
            ..normal.clone()
        };
        let request = pb::AppendEntriesRequest {
            vote: Some(pb::Vote::from_leader_id(pb::LeaderId::new(3, 1), true)),
            prev_log_id: Some(LogId::new(3, 5).into()),
            entries: vec![normal, both],
            leader_commit: None,
        };

        let err = AppendEntriesRequest::try_from(request).unwrap_err();
        assert_eq!(
            "Entry{term=3,index=7} holds both `app_data` and `membership` while: decoding AppendEntriesRequest",
            err.to_string()
        );
    }
}
