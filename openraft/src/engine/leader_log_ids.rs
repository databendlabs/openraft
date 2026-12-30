use std::fmt;

use crate::LogId;
use crate::engine::leader_log_ids_iter::LeaderLogIdsIter;
#[cfg(any(feature = "runtime-stats", test))]
use crate::log_id::ref_log_id::RefLogId;
use crate::vote::RaftCommittedLeaderId;

/// A non-empty range of log IDs belonging to a Leader.
///
/// This struct stores one committed leader ID for the whole range and
/// produces individual log IDs when iterated.
///
/// The range is `[first, last]` (both inclusive).
/// This struct always represents a non-empty range; use `Option<LeaderLogIds>`
/// when an empty range is needed.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct LeaderLogIds<CLID>
where CLID: RaftCommittedLeaderId
{
    committed_leader_id: CLID,

    /// First index (inclusive).
    first: u64,

    /// Last index (inclusive).
    last: u64,
}

impl<CLID> fmt::Display for LeaderLogIds<CLID>
where CLID: RaftCommittedLeaderId
{
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}:[{}, {}]", self.committed_leader_id, self.first, self.last)
    }
}

impl<CLID> LeaderLogIds<CLID>
where CLID: RaftCommittedLeaderId
{
    /// Create a new log ID range `[first, last]`.
    ///
    /// The caller must pass `first <= last`. Only a build with debug assertions checks it, and
    /// panics when it does not hold.
    pub(crate) fn new(committed_leader_id: CLID, first: u64, last: u64) -> Self {
        debug_assert!(first <= last, "first {} must be <= last {}", first, last);
        Self {
            committed_leader_id,
            first,
            last,
        }
    }

    /// Returns a reference to the last log ID in the range.
    #[cfg(any(feature = "runtime-stats", test))]
    pub(crate) fn last_ref(&self) -> RefLogId<'_, CLID> {
        RefLogId::new(&self.committed_leader_id, self.last)
    }
}

impl<CLID> IntoIterator for LeaderLogIds<CLID>
where CLID: RaftCommittedLeaderId
{
    type Item = LogId<CLID>;
    type IntoIter = LeaderLogIdsIter<CLID>;

    /// # Panics
    ///
    /// Panics if the last index is `u64::MAX`, which has no successor to end the half-open
    /// iterator range `[first, last + 1)`.
    fn into_iter(self) -> Self::IntoIter {
        let end = self.last.checked_add(1);
        let end = end.unwrap_or_else(|| panic!("{} can not be iterated: its last index has no successor", self));
        LeaderLogIdsIter::new(self.committed_leader_id, self.first, end)
    }
}

#[cfg(test)]
mod leader_log_ids_test;
