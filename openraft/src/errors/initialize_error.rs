use openraft_macros::since;

use crate::RaftTypeConfig;
use crate::errors::MembershipError;
use crate::errors::NotAllowed;
use crate::errors::NotInMembers;

/// The set of errors which may take place when initializing a pristine Raft node.
#[since(version = "0.10.0", change = "added `InvalidMembership` variant")]
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error, derive_more::TryInto)]
#[cfg_attr(feature = "serde", derive(serde::Deserialize, serde::Serialize), serde(bound = ""))]
pub enum InitializeError<C>
where C: RaftTypeConfig
{
    /// Initialization operation is not allowed in the current state.
    #[error(transparent)]
    NotAllowed(#[from] NotAllowed<C>),

    /// This node cannot campaign in the initial membership configuration: it is absent from it,
    /// or only a learner in it.
    ///
    /// The initializing node starts an election right after initialization, so it has to be a
    /// [`NodeRole::Campaigner`], such as a voter of a default membership.
    ///
    /// [`NodeRole::Campaigner`]: crate::membership::NodeRole::Campaigner
    #[error(transparent)]
    NotInMembers(#[from] NotInMembers<C>),

    /// The initial membership configuration defines no quorum, a quorum ID has no node, a write
    /// voter does not have [`NodeRole::ReceiveLogs`], or OpenRaft cannot prove that its read
    /// quorums intersect its write quorums.
    ///
    /// [`NodeRole::ReceiveLogs`]: crate::membership::NodeRole::ReceiveLogs
    #[since(version = "0.10.0")]
    #[error(transparent)]
    InvalidMembership(#[from] MembershipError<C::NodeId, C::ErrorSource>),
}
