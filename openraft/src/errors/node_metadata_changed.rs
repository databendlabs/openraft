use openraft_macros::since;

use crate::node::NodeId;

/// The proposed membership changes the `Node` of a node id that the cluster already knows.
///
/// A direct membership append refuses to update node metadata, because replacing the address of a
/// node that is already a voter can split the cluster into two groups that talk to different
/// machines under one node id. Adding a new node id and removing an existing one stay allowed.
///
/// A voter promotion also refuses to change that node's metadata: its replication progress
/// describes the old endpoint. Use a separate [`ChangeMembers::SetNodes`] operation and let the
/// node replicate that entry before promoting it.
///
/// [`ChangeMembers::SetNodes`]: crate::impls::ChangeMembers::SetNodes
#[since(
    version = "0.10.3",
    change = "also returned when a promotion changes the node metadata"
)]
#[since(version = "0.10.0")]
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
#[cfg_attr(feature = "serde", derive(serde::Deserialize, serde::Serialize), serde(bound = ""))]
#[error("proposed membership changes the metadata of existing node {node_id}")]
pub struct NodeMetadataChanged<NID>
where NID: NodeId
{
    /// The node id whose proposed `Node` differs from the one in the current membership.
    pub node_id: NID,
}
