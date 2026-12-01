//! Log entry types and traits.
//!
//! This module defines types for Raft log entries that carry application data and membership
//! changes.
//!
//! ## Key Types
//!
//! - [`Entry`] - Default log entry implementation containing log ID and payload
//! - [`EntryPayload`] - Payload types: application data, membership config, or blank
//! - [`RaftEntry`] - Trait that log entries must implement
//! - [`RaftPayload`] - Trait for entry payload types
//!
//! ## Overview
//!
//! Each log entry contains:
//! - **Log ID**: `(committed_leader_id, index)` uniquely identifying the entry. What the committed
//!   leader ID holds depends on the configured leader ID type: the committed ID of the default
//!   [`leader_id_adv::LeaderId`] holds the term and the node ID, and that of
//!   [`leader_id_std::LeaderId`] holds only the term.
//! - **Payload**: the configured [`RaftPayload`]. The default [`EntryPayload`] holds exactly one of
//!   application data, a membership config, or nothing (blank). A custom payload may carry
//!   application data and a membership config in the same entry.
//!
//! [`leader_id_adv::LeaderId`]: crate::impls::leader_id_adv::LeaderId
//! [`leader_id_std::LeaderId`]: crate::impls::leader_id_std::LeaderId
//!
//! ## Entry Types
//!
//! - **Application entries**: Carry user data (`D` in [`RaftTypeConfig`])
//! - **Membership entries**: Record cluster configuration changes
//! - **Blank entries**: No-op entries appended by new leaders
//!
//! Applications typically use the default [`Entry`] type, or implement [`RaftEntry`] for custom
//! behavior.

#[cfg(doc)]
use crate::RaftTypeConfig;

#[allow(clippy::module_inception)]
mod entry;
pub mod payload;
mod raft_entry;
pub(crate) mod raft_entry_ext;
mod raft_payload;

pub use entry::Entry;
pub use payload::EntryPayload;
pub use raft_entry::RaftEntry;
pub use raft_payload::RaftPayload;
