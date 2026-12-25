use std::fmt;

use openraft::AnyError;
use openraft::EntryPayload;
use openraft::macros::since;

use crate::protobuf as pb;
use crate::typ::Entry;
use crate::typ::LogId;
use crate::typ::Membership;

impl fmt::Display for pb::Entry {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "Entry{{term={},index={}}}", self.term, self.index)
    }
}

/// Encodes an entry for the wire: `app_data` holds the data of a normal entry, `membership` the
/// membership of a membership entry, and a blank entry sets neither.
#[since(version = "0.10.3", change = "replaced `RaftEntry for pb::Entry`")]
impl From<Entry> for pb::Entry {
    fn from(entry: Entry) -> Self {
        let (app_data, membership) = match entry.payload {
            EntryPayload::Blank => (None, None),
            EntryPayload::Normal(data) => (Some(data), None),
            EntryPayload::Membership(m) => (None, Some(m.into())),
        };

        Self {
            term: entry.log_id.leader_id,
            index: entry.log_id.index,
            app_data,
            membership,
        }
    }
}

/// Decodes an entry from the wire.
///
/// Protobuf lets a peer send an entry that holds both `app_data` and `membership`, which no
/// [`EntryPayload`] represents, or a membership without node metadata for a voter. Decoding such
/// an entry is an error that names it.
#[since(version = "0.10.3", change = "replaced `RaftEntry for pb::Entry`")]
impl TryFrom<pb::Entry> for Entry {
    type Error = AnyError;

    fn try_from(mut entry: pb::Entry) -> Result<Self, Self::Error> {
        // `take()` keeps `entry` whole, so that an error can name it.
        let payload = match (entry.app_data.take(), entry.membership.take()) {
            (None, None) => EntryPayload::Blank,
            (Some(data), None) => EntryPayload::Normal(data),
            (None, Some(membership)) => {
                let membership = Membership::try_from(membership)
                    .map_err(|e| AnyError::new(&e).add_context(|| format!("decoding membership of {}", entry)))?;
                EntryPayload::Membership(membership)
            }
            (Some(_), Some(_)) => {
                return Err(AnyError::error(format!(
                    "{} holds both `app_data` and `membership`",
                    entry
                )));
            }
        };

        Ok(Entry {
            log_id: LogId::new(entry.term, entry.index),
            payload,
            timestamp: Default::default(),
        })
    }
}

#[cfg(test)]
mod tests {
    use maplit::btreemap;
    use maplit::btreeset;

    use crate::pb;
    use crate::typ::Entry;
    use crate::typ::LogId;
    use crate::typ::Membership;

    /// Blank, normal, and membership entries keep their log ID and payload across the wire, each
    /// in the protobuf field of its payload.
    #[test]
    fn round_trip() {
        let node = |node_id| pb::Node {
            rpc_addr: format!("127.0.0.1:{}", 5050 + node_id),
            node_id,
        };
        let membership = Membership::new(vec![btreeset! {1, 2}], btreemap! {1 => node(1), 2 => node(2)}).unwrap();
        let set = pb::SetRequest {
            key: "k".to_string(),
            value: "v".to_string(),
        };
        let log_id = LogId::new(3, 7);

        let cases = [
            (Entry::new_blank(log_id), None, None),
            (Entry::new_normal(log_id, set.clone()), Some(set), None),
            (
                Entry::new_membership(log_id, membership.clone()),
                None,
                Some(pb::Membership::from(membership)),
            ),
        ];
        for (entry, app_data, membership) in cases {
            let encoded = pb::Entry::from(entry.clone());
            let expected = pb::Entry {
                term: 3,
                index: 7,
                app_data,
                membership,
            };
            assert_eq!(expected, encoded);

            let decoded = Entry::try_from(encoded).unwrap();
            assert_eq!(entry, decoded);
        }
    }

    /// An entry that holds both `app_data` and `membership` fails to decode with an error that
    /// names the entry.
    #[test]
    fn two_payloads() {
        let entry = pb::Entry {
            term: 3,
            index: 7,
            app_data: Some(pb::SetRequest {
                key: "k".to_string(),
                value: "v".to_string(),
            }),
            membership: Some(pb::Membership {
                configs: vec![pb::NodeIdSet {
                    node_ids: btreemap! {1 => ()},
                }],
                nodes: btreemap! {1 => pb::Node { node_id: 1, rpc_addr: "127.0.0.1:5051".to_string() }},
            }),
        };

        let err = Entry::try_from(entry).unwrap_err();
        assert_eq!(
            "Entry{term=3,index=7} holds both `app_data` and `membership`",
            err.to_string()
        );
    }
}
