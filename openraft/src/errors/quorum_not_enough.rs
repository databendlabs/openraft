use std::collections::BTreeSet;

use openraft_macros::since;

use crate::RaftTypeConfig;

/// Error indicating that not enough nodes responded to form a quorum.
#[since(
    version = "0.10.0",
    change = "`cluster` from a membership description to the write quorum set formatted with `Debug`"
)]
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
#[cfg_attr(feature = "serde", derive(serde::Deserialize, serde::Serialize), serde(bound = ""))]
#[error("not enough for a quorum, write quorum set: {cluster}, got: {got:?}")]
pub struct QuorumNotEnough<C>
where C: RaftTypeConfig
{
    /// The write quorum set, formatted with `Debug`.
    pub cluster: String,
    /// The set of nodes that responded.
    pub got: BTreeSet<C::NodeId>,
}
