//! The Raft network interface.
//!
//! This module defines traits for implementing network communication between Raft nodes:
//!
//! ## Network Traits
//!
//! - [`RaftNetworkV2`] - Protocol for sending Raft RPCs (AppendEntries, Vote, Snapshot)
//! - [`RaftNetworkFactory`] - Factory for creating network connections to target nodes
//!
//! ## Key Types
//!
//! - [`Backoff`] - Backoff strategy for retrying failed network operations
//! - [`RPCOption`] - Options for configuring RPC behavior
//! - [`RPCTypes`] - Identifies the kind of RPC operation, such as Vote or AppendEntries
//!
//! ## Usage
//!
//! Applications implement [`RaftNetworkFactory`] to create a network client for each remote Raft
//! node. The factory is passed to [`Raft::new()`](crate::Raft::new) when creating a Raft instance.
//!
//! The client type, [`RaftNetworkFactory::Network`], must implement [`NetStreamAppend`],
//! [`NetVote`], [`NetSnapshot`], [`NetTransferLeader`], and [`NetBackoff`]. A client gets these
//! traits in one of two ways:
//!
//! - Implement [`RaftNetworkV2`], the recommended way for most applications. Blanket
//!   implementations provide all five traits by forwarding to its methods.
//! - Implement the five traits directly. This leaves out the unary
//!   [`append_entries()`](RaftNetworkV2::append_entries) that [`RaftNetworkV2`] requires; see
//!   [Implementing the sub-traits directly](RaftNetworkV2#implementing-the-sub-traits-directly).
//!
//! See the [Getting Started Guide](crate::docs::getting_started) for implementation
//! details and examples.

mod append_trait;
mod backoff;
mod backoff_trait;
mod factory;
mod raft_network_v1;
mod rpc_option;
mod rpc_type;
mod sequential_input;
mod snapshot_trait;
mod stream_append_trait;
mod transfer_leader_trait;
mod vote_trait;

pub mod v2;

pub use append_trait::NetAppend;
pub use backoff::Backoff;
pub use backoff_trait::NetBackoff;
pub use factory::RaftNetworkFactory;
#[allow(deprecated)]
pub use raft_network_v1::RaftNetwork;
pub use rpc_option::RPCOption;
pub use rpc_type::RPCTypes;
pub use snapshot_trait::NetSnapshot;
pub use stream_append_trait::NetStreamAppend;
pub use stream_append_trait::stream_append_sequential;
pub use transfer_leader_trait::NetTransferLeader;
pub use v2::RaftNetworkV2;
pub use vote_trait::NetVote;
