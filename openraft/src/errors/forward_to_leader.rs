use openraft_macros::since;

use crate::RaftTypeConfig;
use crate::errors::ForwardReason;

/// Routing information for a request this node cannot accept or finish.
///
/// This type does not describe whether a mutating request was accepted. See [`ClientWriteError`]
/// for write outcome semantics.
///
/// [`ClientWriteError`]: crate::errors::ClientWriteError
#[since(version = "0.10.0", change = "added `reason`")]
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
#[cfg_attr(feature = "serde", derive(serde::Deserialize, serde::Serialize), serde(bound = ""))]
#[error("has to forward request to: {leader_id:?}, {leader_node:?}, reason: {reason:?}")]
pub struct ForwardToLeader<C>
where C: RaftTypeConfig
{
    /// The node ID of the current leader, if known.
    pub leader_id: Option<C::NodeId>,
    /// The node information of the current leader, if known.
    pub leader_node: Option<C::Node>,
    /// Why the request must be forwarded or retried.
    ///
    /// For [`ForwardReason::LeadershipTransfer`], `leader_id` and `leader_node` identify the
    /// transfer target, which may not have established leadership yet.
    ///
    /// Adding this field is not backward compatible with Serde formats that encode structs
    /// positionally, such as bincode and postcard. Formats that encode structs by field name can
    /// deserialize older data because a missing field defaults to [`ForwardReason::NotLeader`].
    #[since(version = "0.10.0")]
    #[cfg_attr(feature = "serde", serde(default))]
    pub reason: ForwardReason,
}

impl<C> ForwardToLeader<C>
where C: RaftTypeConfig
{
    /// Create a ForwardToLeader error with no known leader information.
    pub const fn empty() -> Self {
        Self {
            leader_id: None,
            leader_node: None,
            reason: ForwardReason::NotLeader,
        }
    }

    /// Create a ForwardToLeader error with known leader information.
    pub fn new(leader_id: C::NodeId, node: C::Node) -> Self {
        Self {
            leader_id: Some(leader_id),
            leader_node: Some(node),
            reason: ForwardReason::NotLeader,
        }
    }

    /// Set why the request was rejected.
    #[since(version = "0.10.0")]
    #[must_use]
    pub const fn with_reason(mut self, reason: ForwardReason) -> Self {
        self.reason = reason;
        self
    }
}

#[cfg(test)]
mod tests {
    use super::ForwardToLeader;
    use crate::engine::testing::UTConfig;
    use crate::errors::ForwardReason;

    type C = UTConfig;

    /// The message of `ForwardToLeader` says why the node refused the request, which matters most
    /// when it knows no leader to forward to.
    #[test]
    fn test_forward_to_leader_message_names_the_reason() {
        let forward = ForwardToLeader::<C>::empty().with_reason(ForwardReason::LeaseExpired);
        assert_eq!(
            "has to forward request to: None, None, reason: LeaseExpired",
            forward.to_string()
        );
    }
}
