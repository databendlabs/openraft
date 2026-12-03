# openraft-legacy

Legacy compatibility layer for deprecated Openraft APIs.

This crate provides backward compatibility for applications using deprecated Openraft APIs. Code that names a moved type, such as `RaftNetwork` or `InstallSnapshotRequest`, switches its import from the main `openraft` crate to this crate. A v1 network also needs two adaptations, one for each direction of a snapshot transfer, as [Migrating a v1 network](#migrating-a-v1-network) shows.

## Quick Start

Use the prelude to import all commonly used legacy types:

```rust
use openraft_legacy::prelude::*;
```

## Available Legacy APIs

### Network V1 (`network_v1` module)

The legacy `RaftNetwork` v1 trait with chunk-based snapshot transmission:

- **`RaftNetwork`**: The legacy v1 network trait using `install_snapshot()` for chunked snapshot transfer
- **`AppendEntriesResponse`**: The reply `RaftNetwork::append_entries()` returns, in the 0.9 wire format
- **`Adapter`**: Converts a v1 `RaftNetwork` impl to `RaftNetworkV2`
- **`ChunkedSnapshotReceiver`**: Extension trait that adds `install_snapshot()` to `Raft` for receiving chunks
- **`SnapshotReceiverFactory`**: State machine trait whose `begin_receiving_snapshot()` provides the handle that `ChunkedSnapshotReceiver` writes the chunks into

## Migrating a v1 network

### Outbound: convert the network with `into_v2()`

`Raft` takes its connections from a `RaftNetworkFactory`, whose `Network` must implement the v2 API, `RaftNetworkV2`. Wrap each v1 connection in an `Adapter` with `RaftNetwork::into_v2()`. The adapter sends a snapshot as `install_snapshot()` chunks, so its snapshot data type, the state machine's `SnapshotData`, must implement `Unpin` and Tokio's `AsyncRead`, `AsyncWrite`, and `AsyncSeek`.

```rust
use openraft_legacy::network_v1::{Adapter, RaftNetwork};

impl RaftNetwork<TypeConfig> for MyNetwork {
    async fn install_snapshot(...) { /* chunk-based */ }
    async fn append_entries(...) { ... }
    async fn vote(...) { ... }
}

impl RaftNetworkFactory<TypeConfig> for MyFactory {
    type Network = Adapter<TypeConfig, MyNetwork, SnapshotData>;

    async fn new_client(&mut self, target: NodeId, node: &Node) -> Self::Network {
        MyNetwork::new(target, node).into_v2()
    }
}
```

### Inbound: let the state machine receive chunks

`Raft::install_snapshot()`, which the handler of the v1 `install_snapshot` RPC calls, comes from the `ChunkedSnapshotReceiver` extension trait; import it to call the method. `Raft<C, SM>` implements the trait only when the state machine `SM` implements `SnapshotReceiverFactory`, whose `begin_receiving_snapshot()` replaces the one removed from `RaftStateMachine`. Its `SnapshotReceiver` must be the state machine's `SnapshotData` type and implement `AsyncWrite`, `AsyncSeek`, and `Unpin`.

```rust
use openraft_legacy::network_v1::ChunkedSnapshotReceiver;
use openraft_legacy::network_v1::SnapshotReceiverFactory;

impl SnapshotReceiverFactory<TypeConfig> for StateMachine {
    // The same type as `RaftStateMachine::SnapshotData`.
    type SnapshotReceiver = Cursor<Vec<u8>>;

    async fn begin_receiving_snapshot(&mut self) -> io::Result<Self::SnapshotReceiver> {
        Ok(Cursor::new(Vec::new()))
    }
}

// In the handler of the v1 `install_snapshot` RPC:
let resp = raft.install_snapshot(req).await;
```

### Working example

The `network-v1-http` example implements both directions over HTTP. Its [client](https://github.com/databendlabs/openraft/blob/main/examples/network-v1-http/src/client.rs) wraps the v1 network with `into_v2()`, and its [server](https://github.com/databendlabs/openraft/blob/main/examples/network-v1-http/src/server.rs) calls `install_snapshot()` on a `Raft` whose state machine implements `SnapshotReceiverFactory`, such as the one in the [`sm-mem`](https://github.com/databendlabs/openraft/blob/main/examples/sm-mem/src/lib.rs) example. [`raft-kv-memstore-network-v1`](https://github.com/databendlabs/openraft/blob/main/examples/raft-kv-memstore-network-v1/README.md) runs a cluster on both.
