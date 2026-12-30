use openraft_macros::since;

use crate::RaftTypeConfig;

/// Error indicating that the initializing node cannot campaign in the initial membership: it is
/// absent from it, or only a learner in it.
///
/// See [`InitializeError::NotInMembers`].
///
/// [`InitializeError::NotInMembers`]: crate::errors::InitializeError::NotInMembers
#[since(
    version = "0.10.2",
    change = "the message says that the node has to be able to campaign, not only to be a member"
)]
#[since(version = "0.10.0", change = "`membership` field has type `C::Membership`")]
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
#[cfg_attr(feature = "serde", derive(serde::Deserialize, serde::Serialize), serde(bound = ""))]
#[error("node {node_id} has to be able to campaign in the initial membership, as a voter does: {membership:?}")]
pub struct NotInMembers<C>
where C: RaftTypeConfig
{
    /// The ID of the node that initializes the cluster.
    pub node_id: C::NodeId,
    /// The initial membership configuration passed to `initialize()`.
    pub membership: C::Membership,
}
