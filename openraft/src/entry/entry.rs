use std::fmt;

use openraft_macros::since;

use crate::entry::RaftEntry;
use crate::entry::RaftPayload;
use crate::log_id::LogId;
use crate::log_id::ref_log_id::RefLogId;
use crate::timestamp::RaftTimestamp;
use crate::vote::RaftCommittedLeaderId;

/// A Raft log entry: a log ID, a timestamp and a payload.
///
/// # Compatibility with 0.10.2
///
/// `T`, the timestamp type of the config, and `timestamp` were added in 0.10.3. `T` defaults to
/// [`NoTimestamp`], so `Entry<CLID, P>` names the entry of a config without timestamps.
///
/// With [`NoTimestamp`], `timestamp` takes no space and is not serialized, so the serialized form
/// is that of 0.10.2 in every format. With any other timestamp type, `timestamp` is serialized
/// last, after `payload`, though it is declared before it. A named format, such as JSON, and a
/// positional format that records the field count, such as `rmp_serde::to_vec`, read a record
/// without it as the default; a positional format without the count, such as bincode, cannot.
///
/// [`NoTimestamp`]: crate::impls::NoTimestamp
#[since(
    version = "0.10.3",
    change = "added the timestamp type `T`, which defaults to `NoTimestamp`, and `timestamp`"
)]
#[since(version = "0.10.3", change = "added the methods of `RaftEntry` as inherent methods")]
#[since(version = "0.10.0", change = "from `Entry<CLID, D, NID, N>` to `Entry<CLID, P>`")]
#[since(version = "0.10.0", change = "from `Entry<C>` to `Entry<CLID, D, NID, N>`")]
#[cfg_attr(
    feature = "serde",
    derive(serde::Deserialize),
    serde(bound = "", from = "EntryWire<CLID, P, T>")
)]
pub struct Entry<CLID, P, T = crate::impls::NoTimestamp>
where
    CLID: RaftCommittedLeaderId,
    P: RaftPayload,
    T: RaftTimestamp,
{
    /// The log ID uniquely identifying this entry.
    pub log_id: LogId<CLID>,

    /// The timestamp that the leader stored when it appended this entry, the default if it
    /// stored none.
    pub timestamp: T,

    /// This entry's payload.
    pub payload: P,
}

/// The serialized layout of [`Entry`]: the two fields of 0.10.2, then `timestamp`.
///
/// A record without `timestamp` reads it as the default: the record of a config whose timestamp
/// type is [`NoTimestamp`](crate::impls::NoTimestamp) has none, and a positional format reads a
/// `NoTimestamp` from no bytes.
///
/// Renamed to `Entry`, the name the serializer writes and 0.10.2 derived, so that a format that
/// checks struct names on read, such as RON with `struct_names`, accepts the record.
#[cfg(feature = "serde")]
#[derive(serde::Deserialize)]
#[serde(bound = "", rename = "Entry")]
struct EntryWire<CLID, P, T>
where
    CLID: RaftCommittedLeaderId,
    P: RaftPayload,
    T: RaftTimestamp,
{
    log_id: LogId<CLID>,

    payload: P,

    #[serde(default)]
    timestamp: T,
}

#[cfg(feature = "serde")]
impl<CLID, P, T> From<EntryWire<CLID, P, T>> for Entry<CLID, P, T>
where
    CLID: RaftCommittedLeaderId,
    P: RaftPayload,
    T: RaftTimestamp,
{
    fn from(wire: EntryWire<CLID, P, T>) -> Self {
        Entry {
            log_id: wire.log_id,
            timestamp: wire.timestamp,
            payload: wire.payload,
        }
    }
}

/// Hand-written, so that `timestamp` follows `payload` and is left out for
/// [`NoTimestamp`](crate::impls::NoTimestamp), which keeps the layout of 0.10.2.
#[cfg(feature = "serde")]
impl<CLID, P, T> serde::Serialize for Entry<CLID, P, T>
where
    CLID: RaftCommittedLeaderId,
    P: RaftPayload,
    T: RaftTimestamp,
{
    fn serialize<S>(&self, serializer: S) -> Result<S::Ok, S::Error>
    where S: serde::Serializer {
        use serde::ser::SerializeStruct;

        let with_timestamp = !crate::timestamp::is_no_timestamp(&self.timestamp);
        let len = if with_timestamp { 3 } else { 2 };

        let mut s = serializer.serialize_struct("Entry", len)?;
        s.serialize_field("log_id", &self.log_id)?;
        s.serialize_field("payload", &self.payload)?;
        if with_timestamp {
            s.serialize_field("timestamp", &self.timestamp)?;
        }
        s.end()
    }
}

impl<CLID, P, T> Clone for Entry<CLID, P, T>
where
    CLID: RaftCommittedLeaderId,
    P: RaftPayload + Clone,
    T: RaftTimestamp,
{
    fn clone(&self) -> Self {
        Self {
            log_id: self.log_id.clone(),
            timestamp: self.timestamp.clone(),
            payload: self.payload.clone(),
        }
    }
}

impl<CLID, P, T> fmt::Debug for Entry<CLID, P, T>
where
    CLID: RaftCommittedLeaderId,
    P: RaftPayload,
    T: RaftTimestamp,
{
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Entry")
            .field("log_id", &self.log_id)
            .field("timestamp", &self.timestamp)
            .field("payload", &self.payload)
            .finish()
    }
}

impl<CLID, P, T> PartialEq for Entry<CLID, P, T>
where
    CLID: RaftCommittedLeaderId,
    P: RaftPayload + PartialEq,
    T: RaftTimestamp,
{
    fn eq(&self, other: &Self) -> bool {
        self.log_id == other.log_id && self.timestamp == other.timestamp && self.payload == other.payload
    }
}

impl<CLID, P, T> AsRef<Entry<CLID, P, T>> for Entry<CLID, P, T>
where
    CLID: RaftCommittedLeaderId,
    P: RaftPayload,
    T: RaftTimestamp,
{
    fn as_ref(&self) -> &Entry<CLID, P, T> {
        self
    }
}

/// Shows the timestamp only when it is not the default, so an entry without one displays as
/// before.
impl<CLID, P, T> fmt::Display for Entry<CLID, P, T>
where
    CLID: RaftCommittedLeaderId,
    P: RaftPayload,
    T: RaftTimestamp,
{
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}", self.log_id)?;
        if self.timestamp != T::default() {
            write!(f, "@{}", self.timestamp)?;
        }
        write!(f, ":{}", self.payload)
    }
}

impl<CLID, P, T> Entry<CLID, P, T>
where
    CLID: RaftCommittedLeaderId,
    P: RaftPayload,
    T: RaftTimestamp,
{
    /// Create a new log entry with a log ID and payload, and the default timestamp.
    #[since(version = "0.10.3", change = "moved from `RaftEntry`")]
    pub fn new(log_id: LogId<CLID>, payload: P) -> Self {
        Self {
            log_id,
            timestamp: T::default(),
            payload,
        }
    }

    /// Create a new blank log entry.
    #[since(version = "0.10.3", change = "moved from `RaftEntry`")]
    pub fn new_blank(log_id: LogId<CLID>) -> Self {
        Self::new(log_id, P::blank())
    }

    /// Create a new normal log entry that contains application data.
    #[since(version = "0.10.3", change = "moved from `RaftEntry`")]
    pub fn new_normal(log_id: LogId<CLID>, data: P::D) -> Self {
        Self::new(log_id, P::normal(data))
    }

    /// Create a new membership log entry.
    #[since(version = "0.10.3", change = "moved from `RaftEntry`")]
    pub fn new_membership(log_id: LogId<CLID>, membership: P::Membership) -> Self {
        Self::new(log_id, P::membership(membership))
    }

    /// Returns the committed leader ID and the index of this entry's log ID, without cloning the
    /// leader ID.
    #[since(version = "0.10.3", change = "moved from `RaftEntry`")]
    pub fn log_id_parts(&self) -> (&CLID, u64) {
        (&self.log_id.leader_id, self.log_id.index)
    }

    /// Returns the log ID of this entry.
    #[since(version = "0.10.3", change = "moved from `RaftEntry`")]
    pub fn log_id(&self) -> LogId<CLID> {
        self.log_id.clone()
    }

    /// Returns the index of this entry.
    #[since(version = "0.10.3", change = "moved from `RaftEntry`")]
    pub fn index(&self) -> u64 {
        self.log_id.index
    }

    /// Returns `Some(Membership)` if this entry's payload contains a membership.
    #[since(version = "0.10.3", change = "moved from `RaftEntry`")]
    pub fn get_membership(&self) -> Option<P::Membership> {
        self.payload.get_membership()
    }

    /// Returns a [`RefLogId`] that borrows this entry's log ID.
    pub(crate) fn ref_log_id(&self) -> RefLogId<'_, CLID> {
        RefLogId::new(&self.log_id.leader_id, self.log_id.index)
    }
}

impl<CLID, P, T> RaftEntry for Entry<CLID, P, T>
where
    CLID: RaftCommittedLeaderId,
    P: RaftPayload,
    T: RaftTimestamp,
{
}

#[cfg(test)]
mod tests {
    use crate::engine::testing::UTConfig;
    use crate::engine::testing::log_id;
    use crate::impls::Entry;
    use crate::type_config::alias::CommittedLeaderIdOf;
    use crate::type_config::alias::EntryOf;
    use crate::type_config::alias::PayloadOf;

    /// The entry of `UTConfig` with a `u64` timestamp.
    type StampedEntry = Entry<CommittedLeaderIdOf<UTConfig>, PayloadOf<UTConfig>, u64>;

    /// A `u64` timestamp is written after the payload, in JSON and in bincode, and reads back.
    #[cfg(feature = "serde")]
    #[test]
    fn test_entry_serializes_its_timestamp_last() {
        let mut entry = StampedEntry::new_normal(log_id(1, 2, 3), 7);
        entry.timestamp = 1_000;

        let want =
            r#"{"log_id":{"leader_id":{"term":1,"node_id":2},"index":3},"payload":{"Normal":7},"timestamp":1000}"#;
        assert_eq!(want, serde_json::to_string(&entry).unwrap());
        assert_eq!(entry, serde_json::from_str::<StampedEntry>(want).unwrap());

        let without = bincode::serialize(&(&entry.log_id, &entry.payload)).unwrap();
        let bytes = bincode::serialize(&entry).unwrap();
        assert_eq!([without, bincode::serialize(&1_000_u64).unwrap()].concat(), bytes);
        assert_eq!(entry, bincode::deserialize::<StampedEntry>(&bytes).unwrap());
    }

    /// A named format reads an entry written without a timestamp, such as by 0.10.2, with the
    /// default timestamp.
    #[cfg(feature = "serde")]
    #[test]
    fn test_entry_reads_a_record_without_a_timestamp_as_the_default() {
        let old = r#"{"log_id":{"leader_id":{"term":1,"node_id":2},"index":3},"payload":{"Normal":7}}"#;

        let entry = serde_json::from_str::<StampedEntry>(old).unwrap();
        assert_eq!(StampedEntry::new_normal(log_id(1, 2, 3), 7), entry);
        assert_eq!(0, entry.timestamp);
    }

    /// The timestamp shows only when it is not the default, so an entry without one displays as
    /// before.
    #[test]
    fn test_entry_displays_its_timestamp_when_it_has_one() {
        let entry = EntryOf::<UTConfig>::new_blank(log_id(1, 2, 3));
        assert_eq!(format!("{}:blank", entry.log_id), entry.to_string());

        let mut stamped = StampedEntry::new_blank(log_id(1, 2, 3));
        assert_eq!(format!("{}:blank", stamped.log_id), stamped.to_string());

        stamped.timestamp = 1_000;
        assert_eq!(format!("{}@1000:blank", stamped.log_id), stamped.to_string());
    }
}
