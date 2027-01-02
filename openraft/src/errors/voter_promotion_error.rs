use openraft_macros::since;

use crate::node::NodeId;

/// A node cannot take on a new quorum role yet. The rejected proposal writes no log entry.
#[since(version = "0.10.3")]
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
#[cfg_attr(feature = "serde", derive(serde::Deserialize, serde::Serialize), serde(bound = ""))]
pub enum VoterPromotionError<NID>
where NID: NodeId
{
    /// The node is absent from the current membership. Add it as a learner first.
    #[error("node {node_id} is not in the current membership: add it as a learner first")]
    NotAdmitted {
        /// The node being promoted.
        node_id: NID,
    },

    /// The leader has no recent acknowledgement from this node.
    #[error("node {node_id} has not acknowledged a recent RPC from the leader")]
    NotReachable {
        /// The node being promoted.
        node_id: NID,
    },

    /// The node has not replicated enough log entries.
    #[error("node {node_id} has matched {matched_index:?}, but promotion requires log index {required_index}")]
    NotCaughtUp {
        /// The node being promoted.
        node_id: NID,
        /// The last log index the node has acknowledged, if any.
        matched_index: Option<u64>,
        /// The minimum matched index needed for promotion.
        required_index: u64,
    },
}
