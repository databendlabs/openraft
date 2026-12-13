use std::fmt;

use openraft_macros::since;

use crate::entry::RaftEntry;
use crate::entry::RaftPayload;
use crate::log_id::LogId;
use crate::timestamp::Timestamped;
use crate::vote::RaftCommittedLeaderId;

/// A Raft log entry.
#[since(version = "0.10.0", change = "from `Entry<CLID, D, NID, N>` to `Entry<CLID, P>`")]
#[since(version = "0.10.0", change = "from `Entry<C>` to `Entry<CLID, D, NID, N>`")]
#[cfg_attr(feature = "serde", derive(serde::Deserialize, serde::Serialize), serde(bound = ""))]
pub struct Entry<CLID, P>
where
    CLID: RaftCommittedLeaderId,
    P: RaftPayload,
{
    /// The log ID uniquely identifying this entry.
    pub log_id: LogId<CLID>,

    /// This entry's payload.
    pub payload: P,
}

impl<CLID, P> Clone for Entry<CLID, P>
where
    CLID: RaftCommittedLeaderId,
    P: RaftPayload + Clone,
{
    fn clone(&self) -> Self {
        Self {
            log_id: self.log_id.clone(),
            payload: self.payload.clone(),
        }
    }
}

impl<CLID, P> fmt::Debug for Entry<CLID, P>
where
    CLID: RaftCommittedLeaderId,
    P: RaftPayload,
{
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Entry").field("log_id", &self.log_id).field("payload", &self.payload).finish()
    }
}

impl<CLID, P> PartialEq for Entry<CLID, P>
where
    CLID: RaftCommittedLeaderId,
    P: RaftPayload + PartialEq,
{
    fn eq(&self, other: &Self) -> bool {
        self.log_id == other.log_id && self.payload == other.payload
    }
}

impl<CLID, P> AsRef<Entry<CLID, P>> for Entry<CLID, P>
where
    CLID: RaftCommittedLeaderId,
    P: RaftPayload,
{
    fn as_ref(&self) -> &Entry<CLID, P> {
        self
    }
}

impl<CLID, P> fmt::Display for Entry<CLID, P>
where
    CLID: RaftCommittedLeaderId,
    P: RaftPayload,
{
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}:{}", self.log_id, self.payload)
    }
}

impl<CLID, P> RaftEntry for Entry<CLID, P>
where
    CLID: RaftCommittedLeaderId,
    P: RaftPayload,
{
    type CommittedLeaderId = CLID;
    type Payload = P;

    fn new(log_id: LogId<CLID>, payload: P) -> Self {
        Self { log_id, payload }
    }

    fn log_id_parts(&self) -> (&CLID, u64) {
        (&self.log_id.leader_id, self.log_id.index)
    }

    fn get_membership(&self) -> Option<P::Membership> {
        self.payload.get_membership()
    }
}

/// An entry stores its timestamp in its payload.
impl<CLID, P> Timestamped for Entry<CLID, P>
where
    CLID: RaftCommittedLeaderId,
    P: RaftPayload + Timestamped,
{
    type Timestamp = P::Timestamp;

    fn set_timestamp(&mut self, timestamp: P::Timestamp) {
        self.payload.set_timestamp(timestamp)
    }

    fn get_timestamp(&self) -> Option<P::Timestamp> {
        self.payload.get_timestamp()
    }
}

#[cfg(test)]
mod tests {
    use std::fmt;

    use crate::Membership;
    use crate::engine::testing::UTConfig;
    use crate::engine::testing::log_id;
    use crate::entry::Entry;
    use crate::entry::RaftEntry;
    use crate::entry::RaftPayload;
    use crate::timestamp::Timestamped;
    use crate::type_config::alias::CommittedLeaderIdOf;

    /// A payload that stores normal data and a `u64` timestamp.
    #[derive(Debug)]
    #[cfg_attr(feature = "serde", derive(serde::Deserialize, serde::Serialize))]
    struct StampedPayload {
        normal: Option<u64>,
        membership: Option<Membership<u64, ()>>,
        timestamp: Option<u64>,
    }

    impl fmt::Display for StampedPayload {
        fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
            write!(f, "normal={:?}, timestamp={:?}", self.normal, self.timestamp)
        }
    }

    impl RaftPayload for StampedPayload {
        type D = u64;
        type Membership = Membership<u64, ()>;

        fn blank() -> Self {
            Self {
                normal: None,
                membership: None,
                timestamp: None,
            }
        }

        fn with_normal(mut self, data: u64) -> Self {
            self.normal = Some(data);
            self
        }

        fn with_membership(mut self, membership: Membership<u64, ()>) -> Self {
            self.membership = Some(membership);
            self
        }

        fn get_membership(&self) -> Option<Membership<u64, ()>> {
            self.membership.clone()
        }
    }

    impl Timestamped for StampedPayload {
        type Timestamp = u64;

        fn set_timestamp(&mut self, timestamp: u64) {
            self.timestamp = Some(timestamp);
        }

        fn get_timestamp(&self) -> Option<u64> {
            self.timestamp
        }
    }

    type Clid = CommittedLeaderIdOf<UTConfig>;

    #[test]
    fn test_timestamped_entry_forwards_to_its_payload() {
        let mut entry = Entry::<Clid, _>::new(log_id(1, 2, 5), StampedPayload::normal(3));
        assert_eq!(None, entry.get_timestamp());

        entry.set_timestamp(1_000);
        assert_eq!(Some(1_000), entry.get_timestamp());
        assert_eq!(Some(1_000), entry.payload.timestamp, "the payload stores it");
        assert_eq!(Some(3), entry.payload.normal, "set_timestamp() keeps the data");

        entry.set_timestamp(2_000);
        assert_eq!(Some(2_000), entry.get_timestamp(), "a later timestamp replaces it");
    }
}
