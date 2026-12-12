use std::fmt;

use openraft::AnyError;
use openraft::EntryPayload;
use openraft::alias::LogIdOf;
use openraft::entry::RaftEntry;
use openraft::errors::NodeNotFound;
use openraft::impls::NoTimestamp;

use crate::NodeId;
use crate::TypeConfig;
use crate::protobuf as pb;
use crate::typ;

impl fmt::Display for pb::Entry {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "Entry{{term={},index={}}}", self.term, self.index)
    }
}

impl pb::Entry {
    /// Returns an error if this entry holds both `app_data` and `membership`.
    ///
    /// An entry holds at most one payload: `app_data` for a normal entry, `membership` for a
    /// membership change, or neither for a blank entry. [`RaftEntry::new`] sets at most one, but
    /// protobuf lets a peer send an entry that holds both. Raft would take such an entry for a
    /// membership change, through [`RaftEntry::get_membership`], while the state machine would
    /// apply its `app_data` and ignore the membership. A receiver rejects it before Raft sees it.
    pub fn check_payload(&self) -> Result<(), AnyError> {
        if self.app_data.is_some() && self.membership.is_some() {
            return Err(AnyError::error(format!(
                "{} holds both `app_data` and `membership`",
                self
            )));
        }
        Ok(())
    }

    pub(crate) fn try_membership(&self) -> Result<Option<typ::Membership>, NodeNotFound<NodeId>> {
        self.membership.clone().map(typ::Membership::try_from).transpose()
    }
}

/// Maps each [`EntryPayload`] to at most one of `app_data` and `membership`, as
/// [`pb::Entry::check_payload`] requires.
impl RaftEntry for pb::Entry {
    type CommittedLeaderId = u64;
    type Payload = EntryPayload<pb::SetRequest, typ::Membership>;

    fn new(log_id: LogIdOf<TypeConfig>, payload: Self::Payload) -> Self {
        let mut app_data = None;
        let mut membership = None;
        match payload {
            EntryPayload::Blank => {}
            EntryPayload::Normal(data) => app_data = Some(data),
            EntryPayload::Membership(m) => membership = Some(m.into()),
        }

        Self {
            term: log_id.leader_id,
            index: log_id.index,
            app_data,
            membership,
        }
    }

    fn log_id_parts(&self) -> (&u64, u64) {
        (&self.term, self.index)
    }

    fn get_membership(&self) -> Option<typ::Membership> {
        // Locally built entries start with a typed membership. AppendEntries checks wire entries
        // before passing them to Raft.
        self.try_membership().expect("Raft entries must carry a validated membership")
    }

    fn timestamp(&self) -> Option<NoTimestamp> {
        // The payload type, `EntryPayload`, stores no timestamp, so the protobuf entry has no field
        // for one.
        None
    }
}

#[cfg(test)]
mod tests {
    use maplit::btreemap;
    use maplit::btreeset;
    use openraft::entry::RaftEntry;

    use crate::pb;
    use crate::typ::LogId;
    use crate::typ::Membership;

    /// `new` sets at most one payload field, so each entry it builds passes `check_payload`, and
    /// only a membership entry has a membership.
    #[test]
    fn new_sets_at_most_one_payload() {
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

        let blank = pb::Entry::new_blank(log_id);
        let normal = pb::Entry::new_normal(log_id, set.clone());
        let member = pb::Entry::new_membership(log_id, membership.clone());

        for entry in [&blank, &normal, &member] {
            entry.check_payload().unwrap();
        }

        assert_eq!((None, None), (blank.app_data.as_ref(), blank.get_membership()));
        assert_eq!((Some(&set), None), (normal.app_data.as_ref(), normal.get_membership()));
        assert_eq!(
            (None, Some(membership)),
            (member.app_data.as_ref(), member.get_membership())
        );
    }

    /// An entry that holds both `app_data` and `membership` fails `check_payload` with an error
    /// that names the entry.
    #[test]
    fn check_payload_rejects_two_payloads() {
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

        let err = entry.check_payload().unwrap_err();
        assert_eq!(
            "Entry{term=3,index=7} holds both `app_data` and `membership`",
            err.to_string()
        );
    }
}
