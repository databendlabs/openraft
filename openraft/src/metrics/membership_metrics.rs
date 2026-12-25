use std::sync::Arc;

use openraft_macros::since;

use crate::RaftTypeConfig;
use crate::type_config::alias::AtLogPositionOf;
use crate::type_config::alias::LogIdOf;

/// The last and last committed membership entries known to a Raft node.
///
/// Each position records the entry's log ID, timestamp, and membership configuration.
#[since(version = "0.10.3")]
#[derive(Clone, Debug, Default, PartialEq, Eq)]
#[cfg_attr(feature = "serde", derive(serde::Deserialize, serde::Serialize), serde(bound = ""))]
pub struct MembershipMetrics<C>
where C: RaftTypeConfig
{
    /// The effective membership: the last membership entry, whether committed or not.
    /// It is `None` before this node knows a membership entry.
    pub last: Option<Arc<AtLogPositionOf<C, C::Membership>>>,

    /// The last membership entry this node knows to be committed, or `None` if it knows none.
    ///
    /// It lags behind [`last`](Self::last) while that entry is uncommitted. Equality does not
    /// mean a membership change has finished: both can hold an intermediate joint config.
    /// [`Raft::change_membership()`](crate::Raft::change_membership) returns `Ok` only after the
    /// target config is committed and applied. To observe this in a node's metrics, wait until
    /// the committed membership's log ID reaches the response's `log_id`.
    pub committed: Option<Arc<AtLogPositionOf<C, C::Membership>>>,
}

impl<C> MembershipMetrics<C>
where C: RaftTypeConfig
{
    /// Returns the last membership entry's log ID, if any.
    #[since(version = "0.10.3")]
    pub fn last_log_id(&self) -> Option<&LogIdOf<C>> {
        self.last.as_ref().map(|entry| &entry.log_id)
    }

    /// Returns the last committed membership entry's log ID, if any.
    #[since(version = "0.10.3")]
    pub fn committed_log_id(&self) -> Option<&LogIdOf<C>> {
        self.committed.as_ref().map(|entry| &entry.log_id)
    }
}
