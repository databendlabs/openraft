use std::fmt;

use openraft_macros::since;

use crate::entry::RaftEntry;
use crate::entry::RaftPayload;
use crate::log_id::LogId;
use crate::log_id::ref_log_id::RefLogId;
use crate::storage::AtLogPosition;
use crate::timestamp::RaftTimestamp;
use crate::vote::RaftCommittedLeaderId;

/// A Raft log entry: a log ID, a timestamp and a payload.
///
/// In a log entry, `P` is the configured [`RaftPayload`], which the methods that build or inspect
/// a payload require. `P` can be another type, such as a membership, to record a value with the log
/// ID and timestamp of the entry that holds it.
///
/// # Compatibility with 0.10.2
///
/// `T`, the timestamp type of the config, and `timestamp` were added in 0.10.3. `T` defaults to
/// [`NoTimestamp`], so `Entry<CLID, P>` names the entry of a config without timestamps.
///
/// With [`NoTimestamp`], `timestamp` takes no space and is not serialized, so the serialized form
/// is that of 0.10.2 in every format. With any other timestamp type, `timestamp` is serialized
/// last, after `payload`. A named format, such as JSON, and a positional format that records the
/// field count, such as `rmp_serde::to_vec`, read a record without it as the default; a positional
/// format without the count, such as bincode, cannot.
///
/// [`NoTimestamp`]: crate::impls::NoTimestamp
#[since(version = "0.10.3", change = "implements `Eq` when the payload does")]
#[since(version = "0.10.3", change = "`P` need not implement `RaftPayload`")]
#[since(version = "0.10.3", change = "removed `AsRef<Entry>`")]
#[since(
    version = "0.10.3",
    change = "added the timestamp type `T`, which defaults to `NoTimestamp`, and `timestamp`"
)]
#[since(version = "0.10.3", change = "added the methods of `RaftEntry` as inherent methods")]
#[since(version = "0.10.0", change = "from `Entry<CLID, D, NID, N>` to `Entry<CLID, P>`")]
#[since(version = "0.10.0", change = "from `Entry<C>` to `Entry<CLID, D, NID, N>`")]
#[cfg_attr(
    feature = "serde",
    derive(serde::Serialize, serde::Deserialize),
    serde(bound(serialize = "P: serde::Serialize", deserialize = "P: serde::Deserialize<'de>"))
)]
pub struct Entry<CLID, P, T = crate::impls::NoTimestamp>
where
    CLID: RaftCommittedLeaderId,
    T: RaftTimestamp,
{
    /// The log ID uniquely identifying this entry.
    pub log_id: LogId<CLID>,

    /// This entry's payload.
    pub payload: P,

    /// The timestamp that the leader stored when it appended this entry, the default if it
    /// stored none.
    ///
    /// A record without it reads it as the default, and it is not written when it is
    /// [`NoTimestamp`](crate::impls::NoTimestamp), which keeps the layout of 0.10.2.
    #[cfg_attr(
        feature = "serde",
        serde(default, skip_serializing_if = "crate::timestamp::is_no_timestamp")
    )]
    pub timestamp: T,
}

impl<CLID, P, T> Clone for Entry<CLID, P, T>
where
    CLID: RaftCommittedLeaderId,
    P: Clone,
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
    P: fmt::Debug,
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
    P: PartialEq,
    T: RaftTimestamp,
{
    fn eq(&self, other: &Self) -> bool {
        self.log_id == other.log_id && self.timestamp == other.timestamp && self.payload == other.payload
    }
}

impl<CLID, P, T> Eq for Entry<CLID, P, T>
where
    CLID: RaftCommittedLeaderId,
    P: Eq,
    T: RaftTimestamp,
{
}

/// Shows the timestamp only when it is not the default, so an entry without one displays as
/// before.
impl<CLID, P, T> fmt::Display for Entry<CLID, P, T>
where
    CLID: RaftCommittedLeaderId,
    P: fmt::Display,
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

    /// Returns a [`RefLogId`] that borrows this entry's log ID.
    pub(crate) fn ref_log_id(&self) -> RefLogId<'_, CLID> {
        RefLogId::new(&self.log_id.leader_id, self.log_id.index)
    }
}

impl<CLID, P, T> Entry<CLID, P, T>
where
    CLID: RaftCommittedLeaderId,
    P: RaftPayload,
    T: RaftTimestamp,
{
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

    /// Returns `Some(Membership)` if this entry's payload contains a membership.
    #[since(version = "0.10.3", change = "moved from `RaftEntry`")]
    pub fn get_membership(&self) -> Option<P::Membership> {
        self.payload.get_membership()
    }

    pub(crate) fn membership_position(&self) -> Option<AtLogPosition<CLID, P::Membership, T>> {
        let payload = self.get_membership()?;
        Some(AtLogPosition {
            log_id: self.log_id(),
            payload,
            timestamp: self.timestamp.clone(),
        })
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
mod entry_test;
