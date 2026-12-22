use std::collections::BTreeMap;
use std::fmt;

use display_more::DisplayDebugOptionExt;
use openraft::Node;
use openraft::NodeId;
use openraft::errors::EmptyMembership;
use openraft::errors::MembershipError;
use openraft::membership::NodeRole;
use openraft::membership::RaftMembershipEdit;
use openraft::membership::RaftMembershipEditOps;
use openraft_macros::since;

use crate::GridMembership;
use crate::NodeChange;
use crate::errors::InvalidGrid;

/// A change to a [`GridMembership`]. [`apply()`](RaftMembershipEdit::apply) adds
/// `node_change.add_nodes`, sets the grid, removes `node_change.remove_nodes`, then sets
/// `node_change.roles`.
///
/// A change keeps the grid unless it sets one, and keeps the roles that the last config sets for
/// the nodes that remain. A new grid can move voters to other cells, change the dimensions, or
/// both. An invalid grid makes `apply()` return [`MembershipError::UserDefined`]. A voter without a
/// node makes `apply()` return [`MembershipError::NodeNotFound`].
///
/// A change that sets a grid gives the result one config. A change that sets no grid, such as the
/// one from [`add_learner()`], changes only nodes and roles, and keeps every config of a joint
/// membership with its grid: it demotes no voter, so `retain` has no effect. It adds a new node to
/// the last config, removes a node from every config, and sets each role of `node_change.roles` in
/// every config that holds the node, so the node takes that role in the result.
///
/// A node of a result with one config takes the role that `node_change.roles` or the last config
/// sets for it, and otherwise the default for its status in the result: [`NodeRole::Campaigner`]
/// `|` [`NodeRole::ReceiveLogs`] for a voter, and [`NodeRole::ReceiveLogs`] for every other node. A
/// set role stays until a change sets another one: a voter with only [`NodeRole::ReceiveLogs`] that
/// becomes a learner, and later a voter again, still does not campaign. A role of
/// `node_change.roles` equal to the default for the node's status clears the set role. A node of
/// `node_change.roles` that the result lacks makes `apply()` return
/// [`MembershipError::NodeNotFound`]. The result keeps a role as given, even one without
/// [`NodeRole::ReceiveLogs`] for a write voter: OpenRaft rejects such a result with
/// [`MembershipError::WriteVoterWithoutReceiveLogs`] when it is proposed. When OpenRaft moves to
/// the result through a joint config, the joint gives each node its role in the result, joined with
/// its old role if it is an old voter. Appending the target restores the roles of the result.
///
/// # Examples
///
/// ```
/// use std::collections::BTreeSet;
///
/// use openraft::membership::RaftMembershipEdit;
/// use openraft_membership::{GridChange, GridMembership};
///
/// let grid = vec![vec![1, 2], vec![3, 4]];
/// let nodes = BTreeSet::from([1, 2, 3, 4, 5, 6]);
/// let membership = GridMembership::<u64, ()>::new(grid, nodes).unwrap();
///
/// // Learners 5 and 6 become a third column.
/// let change = GridChange::grid(vec![vec![1, 2, 5], vec![3, 4, 6]]);
/// let wider = change.apply(&membership, true).unwrap();
/// let want = "{configs: [Config { read: GridQuorumSet { grid: [[1, 2, 5], [3, 4, 6]], rule: \
///             FullRow }, write: GridQuorumSet { grid: [[1, 2, 5], [3, 4, 6]], rule: OnePerRow }, \
///             nodes: {1: ((), None), 2: ((), None), 3: ((), None), 4: ((), None), 5: ((), None), \
///             6: ((), None)} }]}";
/// let got = wider.to_string();
/// assert_eq!(want, got);
/// ```
///
/// [`MembershipError::UserDefined`]: openraft::errors::MembershipError::UserDefined
/// [`MembershipError::NodeNotFound`]: openraft::errors::MembershipError::NodeNotFound
/// [`MembershipError::WriteVoterWithoutReceiveLogs`]: openraft::errors::MembershipError::WriteVoterWithoutReceiveLogs
/// [`add_learner()`]: RaftMembershipEditOps::add_learner
#[since(
    version = "0.10.3",
    change = "a change that sets no grid keeps every config of a joint membership"
)]
#[since(version = "0.10.0")]
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct GridChange<NID, N>
where
    NID: NodeId,
    N: Node,
{
    /// The node additions, removals and role assignments to apply.
    pub node_change: NodeChange<NID, N>,

    /// The new grid, as its rows of voters; `None` keeps the grid.
    pub grid: Option<Vec<Vec<NID>>>,
}

impl<NID, N> GridChange<NID, N>
where
    NID: NodeId,
    N: Node,
{
    /// Returns a change of the grid that keeps the nodes.
    pub fn grid(grid: Vec<Vec<NID>>) -> Self {
        Self {
            grid: Some(grid),
            ..Self::default()
        }
    }

    /// Returns this change with `roles` as the roles that it sets.
    pub fn with_roles(mut self, roles: BTreeMap<NID, NodeRole>) -> Self {
        self.node_change = self.node_change.with_roles(roles);
        self
    }
}

impl<NID, N> Default for GridChange<NID, N>
where
    NID: NodeId,
    N: Node,
{
    /// Returns the empty change, which keeps the grid and the nodes.
    fn default() -> Self {
        Self {
            node_change: NodeChange::default(),
            grid: None,
        }
    }
}

impl<NID, N> fmt::Display for GridChange<NID, N>
where
    NID: NodeId,
    N: Node,
{
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(
            f,
            "{{add_nodes: {:?}, grid: {}, remove_nodes: {:?}, roles: {:?}}}",
            self.node_change.add_nodes,
            self.grid.display_debug(),
            self.node_change.remove_nodes,
            self.node_change.roles
        )
    }
}

/// `add_learner()` adds one node and keeps every config with its grid.
impl<NID, N> RaftMembershipEdit<GridMembership<NID, N>> for GridChange<NID, N>
where
    NID: NodeId,
    N: Node,
{
    type Error = InvalidGrid<NID>;

    fn apply(
        self,
        membership: &GridMembership<NID, N>,
        retain: bool,
    ) -> Result<GridMembership<NID, N>, MembershipError<NID, Self::Error>> {
        tracing::debug!("GridChange::apply: change: {}", self);

        if membership.parts.is_empty() {
            return Err(EmptyMembership {}.into());
        }

        // Only a change of the grid replaces the configs. A change of only nodes and roles keeps
        // all of them, so it demotes no voter of an earlier config of a joint membership.
        let Some(grid) = self.grid else {
            let target = membership.edit_nodes(self.node_change)?;
            tracing::debug!("target membership: {}", target);
            return Ok(target);
        };
        let (read, write) = GridMembership::<NID, N>::rules_from_grid(grid)?;

        let target = membership.replace_config((read, write), self.node_change, retain)?;
        tracing::debug!("target membership: {}", target);
        Ok(target)
    }
}

impl<NID, N> RaftMembershipEditOps<GridMembership<NID, N>> for GridChange<NID, N>
where
    NID: NodeId,
    N: Node,
{
    fn add_learner(node_id: NID, node: N) -> Self {
        let node_change = NodeChange::add_node(node_id, node);
        Self {
            node_change,
            ..Self::default()
        }
    }
}

#[cfg(test)]
mod tests {
    use maplit::btreemap;
    use maplit::btreeset;

    use super::GridChange;
    use crate::NodeChange;

    #[test]
    fn test_display() {
        let change = GridChange::<u64, ()> {
            node_change: NodeChange {
                add_nodes: btreemap! {4 => ()},
                remove_nodes: btreeset! {5},
                ..Default::default()
            },
            grid: Some(vec![vec![1, 2], vec![3, 4]]),
        };
        assert_eq!(
            "{add_nodes: {4: ()}, grid: [[1, 2], [3, 4]], remove_nodes: {5}, roles: {}}",
            change.to_string()
        );
    }
}
