//! Membership change operations and types.
//!
//! This module defines the various types of membership changes that can be performed
//! on a Raft cluster, such as adding voters, removing voters, or replacing the entire membership.

use std::collections::BTreeMap;
use std::collections::BTreeSet;
use std::convert::Infallible;
use std::fmt;

use display_more::DisplayBTreeSetExt;
use display_more::DisplaySliceExt;
use openraft_macros::since;

use crate::Membership;
use crate::display_ext::DisplayBTreeMapDebugValueExt;
use crate::errors::EmptyMembership;
use crate::errors::MembershipError;
use crate::membership::RaftMembershipEdit;
use crate::membership::RaftMembershipEditOps;
use crate::node::Node;
use crate::node::NodeId;

/// Defines various actions to change the membership, including adding or removing learners or
/// voters.
///
/// A voter edit, `AddVoterIds`, `AddVoters`, `RemoveVoters` or `ReplaceAllVoters`, gives the
/// target one voter set: the last voter set with the voters added or removed, or the given set. A
/// node edit, `AddNodes`, `SetNodes`, `RemoveNodes` or `ReplaceAllNodes`, changes only nodes. An
/// edit with no voter edit, such as a `Batch` of node edits, keeps every voter set of a joint
/// membership and demotes no voter.
#[since(version = "0.10.2", change = "node edits keep every voter set of a joint membership")]
#[since(
    version = "0.10.0",
    change = "replaced `C: RaftTypeConfig` with `NID: NodeId, N: Node`"
)]
#[since(version = "0.8.0")]
#[derive(Debug, Clone)]
#[derive(PartialEq, Eq)]
#[cfg_attr(feature = "serde", derive(serde::Deserialize, serde::Serialize), serde(bound = ""))]
pub enum ChangeMembers<NID, N>
where
    NID: NodeId,
    N: Node,
{
    /// Upgrade learners to voters.
    ///
    /// The learners have to present or [`error::LearnerNotFound`](`crate::error::LearnerNotFound`)
    /// error will be returned.
    AddVoterIds(BTreeSet<NID>),

    /// Add voters with corresponding nodes.
    ///
    /// By default, the leader rejects voter IDs not already in the committed membership, even if
    /// this edit supplies their metadata. Use [`Self::AddNodes`] first, then [`Self::AddVoterIds`].
    /// Insertion in one step requires [`Config::allow_unvalidated_voters`](crate::Config::allow_unvalidated_voters).
    #[since(version = "0.10.3", change = "gate insertion of new node IDs behind an opt-out")]
    AddVoters(BTreeMap<NID, N>),

    /// Remove voters, leave removed voters as learner or not.
    RemoveVoters(BTreeSet<NID>),

    /// Replace voter ids with a new set. The node of every new voter has to already be a learner.
    ReplaceAllVoters(BTreeSet<NID>),

    /// Add absent node IDs as learners without touching existing metadata.
    ///
    /// An ID already present, whether voter or learner, keeps its metadata and role.
    /// For a single learner, use [`Raft::add_learner()`](crate::Raft::add_learner).
    AddNodes(BTreeMap<NID, N>),

    /// Add absent IDs as learners and overwrite metadata for the specified existing IDs.
    ///
    /// Voter sets stay the same. When metadata changes for a remote voter or learner, the
    /// leader replaces that peer's replication and heartbeat clients. The new metadata must
    /// still point to the same node with the same log. Use [`Self::AddNodes`] to avoid replacing
    /// live peer metadata. See [Updating Node Metadata][update-node].
    ///
    /// [update-node]: crate::docs::cluster_control::dynamic_membership#updating-node-metadata
    SetNodes(BTreeMap<NID, N>),

    /// Remove the given IDs from the node map, stopping replication to removed learners.
    ///
    /// This does not demote voters. The final membership must keep metadata for every voter
    /// in every voter set, or the edit fails with [`LearnerNotFound`](crate::error::LearnerNotFound).
    RemoveNodes(BTreeSet<NID>),

    /// Replace the entire node map without changing the voter sets.
    ///
    /// This removes omitted learners and changes live peer metadata in the same way as
    /// [`Self::SetNodes`]. The map must contain every voter in every final voter set, or the
    /// edit fails with [`LearnerNotFound`](crate::error::LearnerNotFound).
    ReplaceAllNodes(BTreeMap<NID, N>),

    /// Apply multiple changes to membership config.
    ///
    /// The changes are applied in the order they are given, each to the result of the one before,
    /// and together they produce one target membership.
    ///
    /// [`Raft::change_membership()`] appends this target as it appends the target of any other
    /// edit. It appends the target directly when it can prove that every quorum of the current
    /// membership intersects every quorum of the target, such as when the batch changes only
    /// nodes. Otherwise it first appends the joint membership of the two, and then the target once
    /// the joint commits. The whole batch thus writes one or two log entries, whatever the number
    /// of its changes.
    ///
    /// For example, from `{1,2,3}`, a batch that removes voter 2 and adds voter 5 writes two
    /// entries, the joint `[{1,2,3}, {1,3,5}]` and then `{1,3,5}`, because quorum `{1,2}` of
    /// `{1,2,3}` misses quorum `{3,5}` of `{1,3,5}`. From that committed joint, the same batch
    /// writes one entry, `{1,3,5}`.
    ///
    /// [`Raft::change_membership()`]: crate::Raft::change_membership
    #[since(version = "0.10.0")]
    Batch(Vec<ChangeMembers<NID, N>>),
}

/// Convert a series of ids to a `Replace` operation.
impl<NID, N, I> From<I> for ChangeMembers<NID, N>
where
    NID: NodeId,
    N: Node,
    I: IntoIterator<Item = NID>,
{
    fn from(r: I) -> Self {
        let ids = r.into_iter().collect::<BTreeSet<NID>>();
        ChangeMembers::ReplaceAllVoters(ids)
    }
}

impl<NID, N> fmt::Display for ChangeMembers<NID, N>
where
    NID: NodeId,
    N: Node,
{
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            ChangeMembers::AddVoterIds(ids) => {
                write!(f, "AddVoterIds({})", ids.display())
            }
            ChangeMembers::AddVoters(nodes) => {
                write!(f, "AddVoters({})", nodes.display())
            }
            ChangeMembers::RemoveVoters(ids) => {
                write!(f, "RemoveVoters({})", ids.display())
            }
            ChangeMembers::ReplaceAllVoters(ids) => {
                write!(f, "ReplaceAllVoters({})", ids.display())
            }
            ChangeMembers::AddNodes(nodes) => {
                write!(f, "AddNodes({})", nodes.display())
            }
            ChangeMembers::SetNodes(nodes) => {
                write!(f, "SetNodes({})", nodes.display())
            }
            ChangeMembers::RemoveNodes(ids) => {
                write!(f, "RemoveNodes({})", ids.display())
            }
            ChangeMembers::ReplaceAllNodes(nodes) => {
                write!(f, "ReplaceAllNodes({})", nodes.display())
            }
            ChangeMembers::Batch(changes) => {
                write!(f, "Batch({})", changes.as_slice().display_n(1024))
            }
        }
    }
}

impl<NID, N> RaftMembershipEdit<Membership<NID, N>> for ChangeMembers<NID, N>
where
    NID: NodeId,
    N: Node,
{
    type Error = Infallible;

    fn apply(
        self,
        membership: &Membership<NID, N>,
        retain: bool,
    ) -> Result<Membership<NID, N>, MembershipError<NID, Self::Error>> {
        tracing::debug!("{}: change: {:?}", func_name!(), self);

        let mut target = membership.clone();
        let mut pending = vec![self];
        while let Some(change) = pending.pop() {
            let configs = target.get_joint_config();
            let last = configs.last();
            let last = last.cloned().unwrap_or_default();

            let new_voter_ids = match change {
                ChangeMembers::AddVoterIds(add_voter_ids) => {
                    let voter_ids = last.union(&add_voter_ids);
                    let voter_ids = voter_ids.cloned().collect();
                    Some(voter_ids)
                }
                ChangeMembers::AddVoters(add_voters) => {
                    target.nodes = Membership::extend_nodes(target.nodes, &add_voters);
                    let node_ids = add_voters.keys();
                    let add_voter_ids = node_ids.cloned().collect::<BTreeSet<_>>();
                    let voter_ids = last.union(&add_voter_ids);
                    let voter_ids = voter_ids.cloned().collect();
                    Some(voter_ids)
                }
                ChangeMembers::RemoveVoters(remove_voter_ids) => {
                    let voter_ids = last.difference(&remove_voter_ids);
                    let voter_ids = voter_ids.cloned().collect();
                    Some(voter_ids)
                }
                ChangeMembers::ReplaceAllVoters(all_voter_ids) => Some(all_voter_ids),
                ChangeMembers::AddNodes(add_nodes) => {
                    for (node_id, node) in add_nodes {
                        target.nodes.entry(node_id).or_insert(node);
                    }
                    None
                }
                ChangeMembers::SetNodes(set_nodes) => {
                    for (node_id, node) in set_nodes {
                        target.nodes.insert(node_id, node);
                    }
                    None
                }
                ChangeMembers::RemoveNodes(remove_node_ids) => {
                    for node_id in &remove_node_ids {
                        target.nodes.remove(node_id);
                    }
                    None
                }
                ChangeMembers::ReplaceAllNodes(all_nodes) => {
                    target.nodes = all_nodes;
                    None
                }
                ChangeMembers::Batch(batch) => {
                    let changes = batch.into_iter().rev();
                    pending.extend(changes);
                    None
                }
            };

            // Only a voter edit replaces the voter sets. A node edit keeps all of them, so it
            // demotes no voter of an earlier set of a joint membership.
            if let Some(voter_ids) = new_voter_ids {
                target.configs = vec![voter_ids];
            }
        }

        if target.configs.is_empty() {
            return Err(EmptyMembership {}.into());
        }
        if !retain {
            for node_id in membership.voter_ids() {
                let demoted = target.is_learner(&node_id);
                if demoted {
                    target.nodes.remove(&node_id);
                }
            }
        }
        tracing::debug!("target membership: {}", target);
        Ok(target)
    }
}

impl<NID, N> RaftMembershipEditOps<Membership<NID, N>> for ChangeMembers<NID, N>
where
    NID: NodeId,
    N: Node,
{
    fn add_learner(node_id: NID, node: N) -> Self {
        let nodes = BTreeMap::from([(node_id, node)]);
        ChangeMembers::AddNodes(nodes)
    }
}

#[cfg(test)]
mod change_members_test;
