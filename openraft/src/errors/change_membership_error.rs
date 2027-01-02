use anyerror::AnyError;
use openraft_macros::since;

use crate::errors::EmptyMembership;
use crate::errors::ErrorSource;
use crate::errors::InProgress;
use crate::errors::LearnerNotFound;
use crate::errors::NodeMetadataChanged;
use crate::errors::UncommittedLeaderLog;
use crate::errors::UnprovenReadWriteIntersection;
use crate::errors::UnsupportedMembershipTransition;
use crate::errors::VoterPromotionError;
use crate::errors::WriteVoterWithoutReceiveLogs;
use crate::node::NodeId;
use crate::vote::RaftCommittedLeaderId;

/// The set of errors which may take place when requesting to propose a config change.
#[since(version = "0.10.3", change = "added `VoterPromotion` variant")]
#[since(version = "0.10.0", change = "added `WriteVoterWithoutReceiveLogs` variant")]
#[since(
    version = "0.10.0",
    change = "added `UserDefined` variant and configurable error source `E`"
)]
#[since(version = "0.10.0", change = "added `UnprovenReadWriteIntersection` variant")]
#[since(
    version = "0.10.0",
    change = "added `UnsupportedMembershipTransition`, `UncommittedLeaderLog` and `NodeMetadataChanged` variants"
)]
#[since(
    version = "0.10.0",
    change = "from `ChangeMembershipError<C>` to `ChangeMembershipError<CLID, NID>`"
)]
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
#[cfg_attr(feature = "serde", derive(serde::Deserialize, serde::Serialize), serde(bound = ""))]
pub enum ChangeMembershipError<CLID, NID, E = AnyError>
where
    CLID: RaftCommittedLeaderId,
    NID: NodeId,
    E: ErrorSource,
{
    /// A membership change is already in progress.
    #[error(transparent)]
    InProgress(#[from] InProgress<CLID>),

    /// The proposed membership change would result in an empty membership.
    #[error(transparent)]
    EmptyMembership(#[from] EmptyMembership),

    /// The target membership has no node for one of its voters, or for a node ID that the
    /// membership edit refers to. See [`LearnerNotFound`].
    #[error(transparent)]
    LearnerNotFound(#[from] LearnerNotFound<NID>),

    /// The proposed membership is not a transition a direct membership append supports.
    #[since(version = "0.10.0")]
    #[error(transparent)]
    UnsupportedMembershipTransition(#[from] UnsupportedMembershipTransition),

    /// The leader has not yet committed a log entry proposed in its own term.
    #[since(version = "0.10.0")]
    #[error(transparent)]
    UncommittedLeaderLog(#[from] UncommittedLeaderLog<CLID>),

    /// The proposed membership changes the metadata of a node id the cluster already knows.
    #[since(version = "0.10.0")]
    #[error(transparent)]
    NodeMetadataChanged(#[from] NodeMetadataChanged<NID>),

    /// OpenRaft cannot prove that every read quorum of the proposed membership intersects every
    /// write quorum.
    #[since(version = "0.10.0")]
    #[error(transparent)]
    UnprovenReadWriteIntersection(#[from] UnprovenReadWriteIntersection),

    /// A write voter of the proposed membership does not have [`NodeRole::ReceiveLogs`], so it
    /// never acknowledges a log.
    ///
    /// [`NodeRole::ReceiveLogs`]: crate::membership::NodeRole::ReceiveLogs
    #[since(version = "0.10.0")]
    #[error(transparent)]
    WriteVoterWithoutReceiveLogs(#[from] WriteVoterWithoutReceiveLogs<NID>),

    /// A node has not been admitted or is not ready for a new quorum role.
    #[since(version = "0.10.3")]
    #[error(transparent)]
    VoterPromotion(#[from] VoterPromotionError<NID>),

    /// The [`RaftMembership`] implementation rejected the change for a reason of its own.
    ///
    /// [`RaftMembership`]: crate::membership::RaftMembership
    #[since(version = "0.10.2", change = "exposes `E` as the error source")]
    #[since(version = "0.10.0")]
    #[error("user-defined membership error: {0}")]
    UserDefined(#[source] E),
}

#[cfg(test)]
mod tests {
    use std::error::Error;
    use std::fmt;

    use anyerror::AnyError;

    use super::ChangeMembershipError;
    use crate::RaftTypeConfig;
    use crate::engine::testing::UTConfig;
    use crate::errors::ClientWriteError;
    use crate::errors::RaftError;
    use crate::type_config::alias::CommittedLeaderIdOf;

    type C = UTConfig;

    #[derive(Debug, thiserror::Error)]
    #[error("edit rejected")]
    struct EditRejected(#[source] fmt::Error);

    /// A user-defined membership error is the source of the errors that wrap it, and its own
    /// causes follow it in the chain.
    #[test]
    fn test_user_defined_membership_error_is_the_source() {
        let user = AnyError::new(&EditRejected(fmt::Error));
        let err = ChangeMembershipError::<CommittedLeaderIdOf<C>, u64, <C as RaftTypeConfig>::ErrorSource>::UserDefined(
            user.clone(),
        );
        let write_err = ClientWriteError::<C>::ChangeMembershipError(err.clone());
        let raft_err = RaftError::<C, ClientWriteError<C>>::APIError(write_err.clone());

        let sources: [&dyn Error; 3] = [&err, &write_err, &raft_err];
        for wrapper in sources {
            let source = wrapper.source().and_then(|s| s.downcast_ref::<AnyError>());
            assert_eq!(Some(&user), source, "the source of: {}", wrapper);

            let cause = source.and_then(|s| s.source()).map(|s| s.to_string());
            assert_eq!(Some(fmt::Error.to_string()), cause, "the cause of: {}", wrapper);
        }
    }
}
