//! Cluster membership configuration and management.
//!
//! This module defines types for managing Raft cluster membership, including voters and learners.
//!
//! ## Key Types
//!
//! - [`Membership`] - Cluster membership configuration (voters and learners)
//! - [`StoredMembership`] - Unstamped membership used in metrics and older snapshot formats
//! - [`IntoNodes`] - Trait for converting node sets with metadata
//! - [`QuorumSet`] and [`QuorumIntersection`] - Traits from the quorum-set crate that the quorum
//!   set of a [`RaftMembership`] implements
//!
//! ## Overview
//!
//! Membership configuration controls which nodes participate in the cluster:
//! - **Voters**: Contribute to read or write quorums; campaigners may start elections
//! - **Learners**: Receive logs with no campaign, read voter, or write voter role
//!
//! The current [`Membership`] gives every voter all three roles.
//!
//! A membership change takes one of two paths:
//! - **Direct**: when [`RaftMembership::supports_direct_transition_to()`] returns `true` from the
//!   current membership to the new one, OpenRaft appends the new membership as one log entry. With
//!   [`Membership`], this covers adding a learner, which leaves every voter set as it is, and
//!   adding or removing one voter.
//! - **Joint**: otherwise, [`Raft::change_membership()`] first appends the joint configuration of
//!   the current and the new membership, and appends the new membership after the joint one is
//!   committed.
//!
//! [`Raft::append_membership()`] appends exactly the membership it is given, as one log entry, and
//! accepts only a direct transition: any other transition fails with
//! [`UnsupportedMembershipTransition`]. It never inserts a joint configuration, so a caller that
//! needs an intermediate configuration builds it and appends it first.
//!
//! See also:
//! - [Dynamic membership guide](crate::docs::cluster_control::dynamic_membership)
//! - [Joint consensus guide](crate::docs::cluster_control::joint_consensus)
//!
//! [`Raft::change_membership()`]: crate::Raft::change_membership
//! [`Raft::append_membership()`]: crate::Raft::append_membership
//! [`UnsupportedMembershipTransition`]: crate::errors::UnsupportedMembershipTransition

pub(crate) mod change_members;
pub mod errors;
mod into_nodes;
#[allow(clippy::module_inception)]
mod membership;
mod membership_impl_quorum_set;
mod membership_impl_raft_membership;
mod stored_membership;

#[cfg(test)]
mod membership_test;
#[cfg(test)]
mod stored_membership_test;

pub use into_nodes::IntoNodes;
pub use membership::Membership;
pub use node_ref::NodeRef;
pub use node_role::NodeRole;
use openraft_macros::since;
#[since(version = "0.10.0")]
pub use quorum_set::QuorumIntersection;
#[since(version = "0.10.0")]
pub use quorum_set::QuorumSet;
pub use raft_membership::RaftMembership;
pub use raft_membership_edit::RaftMembershipEdit;
pub use raft_membership_edit_ops::RaftMembershipEditOps;
pub(crate) use raft_membership_ext::RaftMembershipExt;
pub use stored_membership::StoredMembership;

mod node_ref;
mod node_role;
mod raft_membership;
mod raft_membership_edit;
mod raft_membership_edit_ops;
mod raft_membership_ext;
