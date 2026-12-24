use std::fmt;

use openraft_macros::since;

use crate::entry::RaftPayload;
use crate::log_id::LogId;
use crate::log_id::ref_log_id::RefLogId;
use crate::vote::RaftCommittedLeaderId;

/// A Raft log entry.
#[since(
    version = "0.10.3",
    change = "the methods of the removed `RaftEntry` trait are inherent methods"
)]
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

impl<CLID, P> Entry<CLID, P>
where
    CLID: RaftCommittedLeaderId,
    P: RaftPayload,
{
    /// Create a new log entry with a log ID and payload.
    #[since(version = "0.10.3", change = "moved from the removed `RaftEntry` trait")]
    pub fn new(log_id: LogId<CLID>, payload: P) -> Self {
        Self { log_id, payload }
    }

    /// Create a new blank log entry.
    #[since(version = "0.10.3", change = "moved from the removed `RaftEntry` trait")]
    pub fn new_blank(log_id: LogId<CLID>) -> Self {
        Self::new(log_id, P::blank())
    }

    /// Create a new normal log entry that contains application data.
    #[since(version = "0.10.3", change = "moved from the removed `RaftEntry` trait")]
    pub fn new_normal(log_id: LogId<CLID>, data: P::D) -> Self {
        Self::new(log_id, P::normal(data))
    }

    /// Create a new membership log entry.
    #[since(version = "0.10.3", change = "moved from the removed `RaftEntry` trait")]
    pub fn new_membership(log_id: LogId<CLID>, membership: P::Membership) -> Self {
        Self::new(log_id, P::membership(membership))
    }

    /// Returns the committed leader ID and the index of this entry's log ID, without cloning the
    /// leader ID.
    #[since(version = "0.10.3", change = "moved from the removed `RaftEntry` trait")]
    pub fn log_id_parts(&self) -> (&CLID, u64) {
        (&self.log_id.leader_id, self.log_id.index)
    }

    /// Returns the log ID of this entry.
    #[since(version = "0.10.3", change = "moved from the removed `RaftEntry` trait")]
    pub fn log_id(&self) -> LogId<CLID> {
        self.log_id.clone()
    }

    /// Returns the index of this entry.
    #[since(version = "0.10.3", change = "moved from the removed `RaftEntry` trait")]
    pub fn index(&self) -> u64 {
        self.log_id.index
    }

    /// Returns `Some(Membership)` if this entry's payload contains a membership.
    #[since(version = "0.10.3", change = "moved from the removed `RaftEntry` trait")]
    pub fn get_membership(&self) -> Option<P::Membership> {
        self.payload.get_membership()
    }

    /// Returns a [`RefLogId`] that borrows this entry's log ID.
    pub(crate) fn ref_log_id(&self) -> RefLogId<'_, CLID> {
        RefLogId::new(&self.log_id.leader_id, self.log_id.index)
    }
}
