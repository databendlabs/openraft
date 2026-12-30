use openraft_macros::since;

use crate::RaftTypeConfig;
use crate::errors::ChangeMembershipError;
use crate::errors::ForwardToLeader;
use crate::errors::PreconditionFailed;
use crate::try_as_ref::TryAsRef;
use crate::type_config::alias::CommittedLeaderIdOf;

/// An error related to a client write request.
#[since(version = "0.10.0", change = "added `LogEntryDiscarded`")]
#[derive(Debug, Clone, thiserror::Error, derive_more::TryInto)]
#[derive(PartialEq, Eq)]
#[cfg_attr(feature = "serde", derive(serde::Deserialize, serde::Serialize), serde(bound = ""))]
pub enum ClientWriteError<C>
where C: RaftTypeConfig
{
    /// This proposal was rejected before its entry was appended; use this error for routing.
    #[error(transparent)]
    ForwardToLeader(#[from] ForwardToLeader<C>),

    /// The proposal's local log entry was discarded while this node adopted another leader's log.
    ///
    /// The contained [`ForwardToLeader`] provides the latest known leader information. Retrying
    /// requires application-level deduplication because the entry may have committed or may still
    /// commit through another leader.
    #[since(version = "0.10.0")]
    #[error("log entry discarded on leader change; commit status unknown; application must deduplicate retries; {0}")]
    #[try_into(ignore)]
    LogEntryDiscarded(ForwardToLeader<C>),

    /// When writing a change-membership entry.
    #[error(transparent)]
    ChangeMembershipError(#[from] ChangeMembershipError<CommittedLeaderIdOf<C>, C::NodeId, C::ErrorSource>),

    /// A [`Precondition`] attached to the request, or the last log id its [`WriteOption`]
    /// expects, is not satisfied.
    ///
    /// [`Precondition`]: `crate::raft::Precondition`
    /// [`WriteOption`]: `crate::raft::WriteOption`
    #[since(version = "0.10.0")]
    #[error(transparent)]
    PreconditionFailed(#[from] PreconditionFailed<C>),
}

impl<C> TryAsRef<ForwardToLeader<C>> for ClientWriteError<C>
where C: RaftTypeConfig
{
    fn try_as_ref(&self) -> Option<&ForwardToLeader<C>> {
        match self {
            Self::ForwardToLeader(f) | Self::LogEntryDiscarded(f) => Some(f),
            _ => None,
        }
    }
}
