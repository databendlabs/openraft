//! Legacy compatibility layer for Openraft.
//!
//! This crate provides backward compatibility for applications using deprecated
//! Openraft APIs. Code that names a moved type, such as `RaftNetwork` or
//! `InstallSnapshotRequest`, switches its import from the main `openraft` crate to
//! this crate. A v1 network also needs two adaptations, one for each direction of
//! a snapshot transfer, as [Migrating a v1 network](#migrating-a-v1-network) shows.
//!
//! # Quick Start
//!
//! Use the prelude to import all commonly used legacy types:
//!
//! ```ignore
//! use openraft_legacy::prelude::*;
//! ```
//!
//! # Available Legacy APIs
//!
//! ## Network V1
//!
//! The [`network_v1`] module provides the v1 `RaftNetwork` trait with chunk-based
//! snapshot transmission. See [`network_v1`] module documentation for usage.
//!
//! ```ignore
//! // Old import:
//! // use openraft::network::RaftNetwork;
//!
//! // New import for legacy API:
//! use openraft_legacy::network_v1::RaftNetwork;
//! ```
//!
//! # Migrating a v1 network
//!
//! ## Outbound: convert the network with `into_v2()`
//!
//! [`Raft`] takes its connections from a [`RaftNetworkFactory`], whose `Network`
//! must implement the v2 API, [`RaftNetworkV2`]. Wrap each v1 connection in an
//! [`Adapter`] with [`RaftNetwork::into_v2()`]. The adapter sends a snapshot as
//! `install_snapshot()` chunks, so its snapshot data type, the state machine's
//! `SnapshotData`, must implement `Unpin` and Tokio's `AsyncRead`, `AsyncWrite`,
//! and `AsyncSeek`.
//!
//! ```ignore
//! impl RaftNetworkFactory<TypeConfig> for MyFactory {
//!     type Network = Adapter<TypeConfig, MyNetwork, SnapshotData>;
//!
//!     async fn new_client(&mut self, target: NodeId, node: &Node) -> Self::Network {
//!         MyNetwork::new(target, node).into_v2()
//!     }
//! }
//! ```
//!
//! ## Inbound: let the state machine receive chunks
//!
//! `Raft::install_snapshot()`, which the handler of the v1 `install_snapshot` RPC
//! calls, comes from the [`ChunkedSnapshotReceiver`] extension trait; import it to
//! call the method. `Raft<C, SM>` implements the trait only when the state machine
//! `SM` implements [`SnapshotReceiverFactory`], whose `begin_receiving_snapshot()`
//! replaces the one removed from `RaftStateMachine`. Its `SnapshotReceiver` must be
//! the state machine's [`SnapshotData`] type and implement `AsyncWrite`,
//! `AsyncSeek`, and `Unpin`.
//!
//! ```ignore
//! use openraft_legacy::network_v1::ChunkedSnapshotReceiver;
//! use openraft_legacy::network_v1::SnapshotReceiverFactory;
//!
//! impl SnapshotReceiverFactory<TypeConfig> for StateMachine {
//!     // The same type as `RaftStateMachine::SnapshotData`.
//!     type SnapshotReceiver = Cursor<Vec<u8>>;
//!
//!     async fn begin_receiving_snapshot(&mut self) -> io::Result<Self::SnapshotReceiver> {
//!         Ok(Cursor::new(Vec::new()))
//!     }
//! }
//!
//! // In the handler of the v1 `install_snapshot` RPC:
//! let resp = raft.install_snapshot(req).await;
//! ```
//!
//! ## Working example
//!
//! The `network-v1-http` example implements both directions over HTTP. Its
//! [client] wraps the v1 network with `into_v2()`, and its [server] calls
//! `install_snapshot()` on a `Raft` whose state machine implements
//! `SnapshotReceiverFactory`, such as the one in the [`sm-mem`] example.
//! [`raft-kv-memstore-network-v1`] runs a cluster on both.
//!
//! [`Raft`]: openraft::Raft
//! [`RaftNetworkFactory`]: openraft::network::RaftNetworkFactory
//! [`RaftNetworkV2`]: openraft::network::RaftNetworkV2
//! [`Adapter`]: network_v1::Adapter
//! [`RaftNetwork::into_v2()`]: network_v1::RaftNetwork::into_v2
//! [`ChunkedSnapshotReceiver`]: network_v1::ChunkedSnapshotReceiver
//! [`SnapshotReceiverFactory`]: network_v1::SnapshotReceiverFactory
//! [`SnapshotData`]: openraft::storage::RaftStateMachine::SnapshotData
//! [client]: https://github.com/databendlabs/openraft/blob/main/examples/network-v1-http/src/client.rs
//! [server]: https://github.com/databendlabs/openraft/blob/main/examples/network-v1-http/src/server.rs
//! [`sm-mem`]: https://github.com/databendlabs/openraft/blob/main/examples/sm-mem/src/lib.rs
//! [`raft-kv-memstore-network-v1`]: https://github.com/databendlabs/openraft/blob/main/examples/raft-kv-memstore-network-v1/README.md

pub mod network_v1;

#[cfg(test)]
mod testing;

/// Prelude for convenient imports of commonly used legacy types.
///
/// # Usage
///
/// ```ignore
/// use openraft_legacy::prelude::*;
/// ```
pub mod prelude {
    pub use crate::network_v1::Adapter;
    pub use crate::network_v1::AppendEntriesResponse;
    pub use crate::network_v1::ChunkedSnapshotReceiver;
    pub use crate::network_v1::InstallSnapshotError;
    pub use crate::network_v1::InstallSnapshotRequest;
    pub use crate::network_v1::InstallSnapshotResponse;
    pub use crate::network_v1::RaftNetwork;
    pub use crate::network_v1::SnapshotMeta;
    pub use crate::network_v1::SnapshotMismatch;
    pub use crate::network_v1::SnapshotReceiverFactory;
    pub use crate::network_v1::SnapshotSegmentId;
}
