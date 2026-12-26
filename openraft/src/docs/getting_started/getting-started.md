# Getting Started with Openraft

In this chapter, we will build a key-value store cluster using Openraft.

[examples/raft-kv-memstore](https://github.com/databendlabs/openraft/tree/main/examples/raft-kv-memstore)
is the canonical example application: a server, a client, and a demo cluster
that keeps its data in memory. This chapter follows that example, so every code
link below points at a file in `raft-kv-memstore` or in one of the crates it
depends on. The example's
[README](https://github.com/databendlabs/openraft/blob/main/examples/raft-kv-memstore/README.md)
maps each component to the file that implements it.

[examples/raft-kv-rocksdb](https://github.com/databendlabs/openraft/tree/main/examples/raft-kv-rocksdb)
is the same application with RocksDB persistent storage; read it after this
chapter, as a storage variation of `raft-kv-memstore`.

---

Raft is a distributed consensus protocol designed to manage a replicated log containing state machine commands from clients.

Raft includes two major parts:

- Replicating logs consistently among nodes,
- Consuming the logs, which is mainly defined in the state machine.

Implementing your own Raft-based application with Openraft is quite simple, and it involves:

1. Defining client request and response,
2. Implementing a storage for Raft to store its state,
3. Implementing a network layer for Raft to transmit messages.

## 1. Define client request and response

A request is some data that modifies the Raft state machine.
A response is some data that the Raft state machine returns to the client.

Request and response can be any types that implement [`AppData`] and [`AppDataResponse`], for example:

```rust
use std::fmt;

#[derive(Clone, Debug)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
pub struct Request {
    pub key: String,
}

// `AppData` requires `Display` in addition to `Debug`.
impl fmt::Display for Request {
    fn fmt(&self, f: &mut fmt::Formatter) -> fmt::Result {
        write!(f, "Set({})", self.key)
    }
}

#[derive(Clone, Debug)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
pub struct Response {
    pub value: Option<String>,
}
```

[`AppData`] requires `OptionalFeatures`, which requires `Serialize` and
`Deserialize` whenever Openraft is built with its `serde` feature. The
`cfg_attr` attribute above adds the two derives in exactly that case.

These two types are entirely application-specific and are mainly related to the
state machine implementation in [`RaftStateMachine`].


## 2. Define types config for the application

Openraft is a generic implementation of Raft. It requires the application to define
concrete types for its generic arguments. Most types are parameterized by
[`RaftTypeConfig`], as [`Raft`] itself is, along with the state machine type:

```text
pub struct Raft<C, SM = ()>
where
    C: RaftTypeConfig,
    SM: RaftStateMachine<C>,
{ .. }
```

The simplest way to define your types config for example `TypeConfig`
is using [`declare_raft_types!`] macro:

```rust
# use std::fmt;
# #[derive(Clone, Debug)]
# #[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
# pub struct Request { pub key: String }
# impl fmt::Display for Request {
#     fn fmt(&self, f: &mut fmt::Formatter) -> fmt::Result { write!(f, "Set({})", self.key) }
# }
# #[derive(Clone, Debug)]
# #[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
# pub struct Response { pub value: Option<String> }
openraft::declare_raft_types!(
   pub TypeConfig: D = Request, R = Response
);
```

This macro call adds the above `Request` and `Response` to the `TypeConfig` struct.
- `D = Request` is the raft-log payload (usually some command to run)
  that will be replicated by the raft protocol,
  and will be applied to the state machine, i.e., your implementation of [`RaftStateMachine`].
- `R = Response` is the response that the state machine returns to the client after applying a `Request`.

There are several more generic types that could be defined in [`RaftTypeConfig`].
The macro call above leaves each of them at its default value, and
[`declare_raft_types!`] documents the complete list of defaults:

> - `NodeId` is the identifier of a node in the cluster, which implements
>   [`NodeId`] trait. A node ID identifies one node, holding one log, for the
>   lifetime of the cluster: never give the ID of a removed node to a node that
>   starts from an empty log, otherwise the cluster may split-brain. See:
>   [Node IDs must not be reused][`docs::node-id-reuse`].
> - `Node` is the node type that contains the node's address, etc., which
>   implements [`Node`] trait.
> - `Membership` decides the read quorums that elect a leader and the write
>   quorums that commit an entry, and `MembershipEdit` is the change that
>   [`Raft::change_membership()`] takes. Both default to a majority:
>   [`Membership`] and [`ChangeMembers`]. The
>   [membership guide][`openraft-membership docs`] compares them with the
>   memberships of `openraft-membership`, and the
>   [`raft-kv-memstore-weighted-membership`] example runs this application with
>   a `WeightedMembership`.
> - `Payload` is the payload of a log entry, which implements [`RaftPayload`]
>   trait. Each entry stored in the raft log is an [`Entry`] that holds the
>   payload and its log id.
> - `Responder<T>` is the type that will be used to send responses to the client,
>   which implements [`Responder`] trait.
> - `AsyncRuntime` is the async runtime that will be used to run the raft
>   instance, which implements [`AsyncRuntime`] trait.

Openraft provides default implementations for mostly used types:
- `Node`: [`EmptyNode`], [`BasicNode`] and [`NodeInfo`],
- log entry `Payload`: [`EntryPayload`],
- `AsyncRuntime`: [`openraft_rt_tokio::TokioRuntime`], which is a wrapper of tokio runtime,
- `Responder`: [`ProgressResponder`], the default, which notifies the caller both when the entry is committed and when it is applied;
  and [`OneshotResponder`], which is a wrapper of oneshot sender and receiver provided by [`AsyncRuntime`].

`TokioRuntime` is the default `AsyncRuntime` only with the `tokio-rt` feature,
which is enabled by default. The default names the deprecated alias
`openraft::impls::TokioRuntime`, which exists only with that feature. The
examples on this page leave `AsyncRuntime` unset, so they need `tokio-rt`.
Without that feature, set `AsyncRuntime` explicitly in [`declare_raft_types!`].

You can use these implementations directly or define your own custom types.
The canonical example overrides one of these defaults, `Node`, because each
node in that example carries two addresses, `api_addr` and `raft_addr`. The
example takes `D` and `R` from the shared
[`types-kv`](https://github.com/databendlabs/openraft/blob/main/examples/types-kv/src/lib.rs)
crate, while the snippet below reuses the `Request` and `Response` declared
above:

```rust
# use std::fmt;
# #[derive(Clone, Debug)]
# #[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
# pub struct Request { pub key: String }
# impl fmt::Display for Request {
#     fn fmt(&self, f: &mut fmt::Formatter) -> fmt::Result { write!(f, "Set({})", self.key) }
# }
# #[derive(Clone, Debug)]
# #[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
# pub struct Response { pub value: Option<String> }
openraft::declare_raft_types!(
    pub TypeConfig:
        D = Request,
        R = Response,
        Node = openraft::NodeInfo,
);
```

A [`RaftTypeConfig`] is also used by other components such as [`RaftLogStorage`], [`RaftStateMachine`],
[`RaftNetworkFactory`] and [`RaftNetworkV2`].


## 3. Implement [`RaftLogStorage`] and [`RaftStateMachine`]

The trait [`RaftLogStorage`] defines how log data is stored and consumed.
It could be a wrapper for a local key-value store like [RocksDB](https://docs.rs/rocksdb/latest/rocksdb/).

The trait [`RaftStateMachine`] defines how log is interpreted. Usually it is an in memory state machine with or without on-disk data backed.

Snapshot data is configured by the [`SnapshotData`] associated type, because it is the handle produced and consumed by the state machine.

There is a good example,
[`Mem KV Store`](https://github.com/databendlabs/openraft/blob/main/examples/raft-kv-memstore/src/store/mod.rs),
that demonstrates what should be done when a method is called. The storage methods are listed as the below.
Follow the links to method documentations to see the details.

The "Return value" column shows the value a method returns on success. Each method wraps it in
`Result<_, io::Error>`, except [`get_log_reader()`], [`try_create_snapshot_builder()`], and
[`get_snapshot_builder()`], which return it directly.

| Kind       | [`RaftLogStorage`] method | Return value                 | Description                           |
|------------|---------------------------|------------------------------|---------------------------------------|
| Read log:  | [`get_log_reader()`]      | impl [`RaftLogReader`]       | get a read-only log reader            |
|            |                           | ↳ [`try_get_log_entries()`]  | get a range of logs                   |
|            | [`get_log_state()`]       | [`LogState`]                 | get first/last log id                 |
| Write log: | [`append()`]              | ()                           | append logs                           |
| Write log: | [`truncate_after()`]      | ()                           | delete logs `(index, +oo)`            |
| Write log: | [`purge()`]               | ()                           | purge logs `(-oo, index]`             |
| Vote:      | [`save_vote()`]           | ()                           | save vote                             |

| Kind       | [`RaftStateMachine`] method       | Return value                               | Description                                          |
|------------|-----------------------------------|--------------------------------------------|------------------------------------------------------|
| SM:        | [`applied_state()`]               | [`AppliedState`]                          | get the applied log position and watermark, and the last membership with its own timestamp |
| SM:        | [`apply()`]                       | ()                                         | apply logs, send their responses                     |
| Snapshot:  | [`install_snapshot()`]            | ()                                         | install snapshot                                     |
| Snapshot:  | [`get_current_snapshot()`]        | `Option<`[`Snapshot`]`>`                   | get current snapshot, `None` if there is none        |
| Snapshot:  | [`try_create_snapshot_builder()`] | `Option<`impl [`RaftSnapshotBuilder`]`>`   | get a snapshot builder, or `None` to decline         |
|            |                                   | ↳ [`build_snapshot()`]                     | build a snapshot from state machine                  |
| Snapshot:  | [`get_snapshot_builder()`]        | impl [`RaftSnapshotBuilder`]               | required factory that the default [`try_create_snapshot_builder()`] calls |

Most of the APIs are quite straightforward, except three indirect APIs:

-   Read logs:
    [`RaftLogStorage`] defines a method [`get_log_reader()`] to get log reader [`RaftLogReader`] :

    ```text
    // Abbreviated; see `RaftLogStorage` for the full signature.
    trait RaftLogStorage<C: RaftTypeConfig> {
        type LogReader: RaftLogReader<C>;
        async fn get_log_reader(&mut self) -> Self::LogReader;
    }
    ```

    [`RaftLogReader`] defines the APIs to read logs and the vote. [`RaftLogStorage`]
    does not extend it: Openraft reads them through the reader that
    [`get_log_reader()`] returns.
    - [`try_get_log_entries()`] get log entries in a range;
    - [`read_vote()`] read vote;

    ```text
    // Abbreviated; see `RaftLogReader` for the full signature.
    trait RaftLogReader<C: RaftTypeConfig> {
        async fn try_get_log_entries<RB: RangeBounds<u64>>(&mut self, range: RB) -> Result<Vec<EntryOf<C>>, ..>;
        async fn read_vote(&mut self) -> Result<Option<VoteOf<C>>, ..>;
    }
    ```

    And [`RaftLogStorage::get_log_state()`][`get_log_state()`] get latest log state from the storage;

-   Apply logs and respond to clients:
    [`RaftStateMachine::apply()`][`apply()`] reads a stream of [`EntryResponder`] items, each an
    entry and an optional [`ApplyResponder`], and returns `()` on success:

    ```text
    // Abbreviated; see `RaftStateMachine` for the full signature.
    trait RaftStateMachine<C: RaftTypeConfig> {
        async fn apply<Strm>(&mut self, entries: Strm) -> Result<(), io::Error>
        where Strm: Stream<Item = Result<EntryResponder<C>, io::Error>> + ..;
    }
    ```

    After applying an entry, pass its [`AppDataResponse`] to [`ApplyResponder::send()`], which
    returns it from the [`Raft::client_write()`] call that waits for the entry. The responder is
    `None` when no client waits, such as on a follower. Without `send()`, the client gets no
    response; see [missing response][`ApplyResponder` missing response]. A state machine that
    persists in the background can move the responder there and send the response after
    `apply()` returns; see [deferred acknowledgement][`ApplyResponder` deferred acknowledgement].

    The response carries the application's result, including an application-level failure such
    as a rejected request. Return `Err` from `apply()` only when the state machine cannot apply
    the entries, such as on an I/O error: the node then stops with [`Fatal::StorageError`].
    The [`sm-mem` state machine](https://github.com/databendlabs/openraft/blob/main/examples/sm-mem/src/lib.rs),
    which `Mem KV Store` uses, sends each response this way and returns `Ok(())`.

-   Build a snapshot from the local state machine needs to be done in two steps:
    - [`RaftStateMachine::try_create_snapshot_builder(force) -> Option<Self::SnapshotBuilder>`][`try_create_snapshot_builder()`],
    - [`RaftSnapshotBuilder::build_snapshot() -> Result<Snapshot>`][`build_snapshot()`],

    Openraft calls [`try_create_snapshot_builder()`], which may return `None` to decline an
    attempt that is not forced. Its default implementation returns `Some` with the builder from
    [`get_snapshot_builder()`], so it never declines; override it only to decline.
    [`get_snapshot_builder()`] has no default body, so every implementation must provide it.
    See [`try_create_snapshot_builder()`] for when Openraft forces an attempt and how to build
    again after declining.


### Ensure the storage implementation is correct

Run the [storage conformance suite][`LogSuite`] against the log store and state
machine used in production. Implement [`StoreBuilder`] to create a fresh pair
for each test. Return a guard that keeps their files alive until the test ends,
as the [`sm-rocks` adapter](https://github.com/databendlabs/openraft/blob/main/examples/sm-rocks/src/test.rs) does.

Use this test template with your own store types and constructor:

```ignore
use std::io;

use openraft::StorageError;
use openraft::testing::log::{StoreBuilder, Suite};
use openraft::type_config::TypeConfigExt;
use tempfile::TempDir;

use crate::{LogStore, StateMachine, TypeConfig};

struct ProductionStoreBuilder;

fn storage_error(error: io::Error) -> StorageError<TypeConfig> {
    let source = TypeConfig::err_from_error(&error);
    StorageError::read(source)
}

impl StoreBuilder<TypeConfig, LogStore, StateMachine, TempDir> for ProductionStoreBuilder {
    async fn build(&self) -> Result<(TempDir, LogStore, StateMachine), StorageError<TypeConfig>> {
        // Open the production stores under a new temporary directory.
        let directory = TempDir::new().map_err(storage_error)?;
        let logs = LogStore::open(directory.path().join("log")).map_err(storage_error)?;
        let state_machine = StateMachine::open(directory.path().join("sm")).map_err(storage_error)?;
        Ok((directory, logs, state_machine))
    }
}

#[test]
fn production_storage_contracts() {
    TypeConfig::run(async {
        Suite::test_all(ProductionStoreBuilder).await.unwrap();
    });
}
```

The suite checks basic storage contracts, including these boundaries:

- `truncate_after(Some(id))` preserves the entry at `id`; `truncate_after(None)` clears the log.
- `purge(id)` removes entries through `id`, inclusive.
- Applied membership retains the log ID of the membership entry.

Passing the suite verifies those contracts. It does not test application commands,
your snapshot transport, or recovery after a crash. Add tests that compare complete
application state after transfer and restart, reject incomplete snapshots, and
exercise failures during data and metadata publication. See the
[production checklist](#7-production-checklist) for the remaining requirements.

Implement [`ApplicationStoreBuilder`](crate::testing::log::ApplicationStoreBuilder)
and run [`ApplicationSuite::test_all()`](crate::testing::log::ApplicationSuite::test_all)
to compare complete application state, apply progress, membership, and every command
response when the same entries arrive together, individually, and in uneven groups,
and the state, progress, and membership when no client waits for the entries, as on a
follower.
The adapter supplies independent expected results. Transport and crash tests stay with
the application because they require its real receiver and process lifecycle.


### An implementation has to guarantee data durability.

The caller always assumes a completed writing is persistent.
The raft correctness highly depends on a reliable store.


## 4. Implement [`RaftNetworkV2`].

Raft nodes communicate with each other to achieve consensus about the logs.
The trait [`RaftNetworkV2`] defines the data transmission protocol.

```text
// Abbreviated; see `RaftNetworkV2` for the full signature.
pub trait RaftNetworkV2<C: RaftTypeConfig>: Send + Sync + 'static {
    type SnapshotData: OptionalSend + 'static;

    async fn append_entries(&mut self, rpc: AppendEntriesRequest<C>, option: RPCOption) -> Result<..>;
    async fn vote(&mut self, rpc: VoteRequest<C>, option: RPCOption) -> Result<..>;
    async fn full_snapshot(&mut self, vote: VoteOf<C>, snapshot: SnapshotOf<C, Self::SnapshotData>, cancel: impl Future<..>, option: RPCOption) -> Result<..>;

    // Optional: override for pipelined replication
    fn stream_append(&mut self, input: impl Stream<Item = AppendEntriesRequest<C>>, option: RPCOption) -> BoxFuture<Result<BoxStream<AppendResult<C>>>>;
}
```

An implementation of [`RaftNetworkV2`] can be considered as a wrapper that invokes
the corresponding methods of a remote [`Raft`]. It is responsible for sending
and receiving messages between Raft nodes.

The `RPCOption` argument carries the timeout budget for an RPC. The network
implementation is responsible for enforcing `soft_ttl()` with a transport
timeout, deadline, or reconnect policy. Openraft may shut down an in-flight RPC
once `hard_ttl()` has elapsed.

For streaming AppendEntries, `hard_ttl()` is not a lifetime limit for the whole
stream. Use `soft_ttl()` for setup, idle timeout, keepalive, or per-response
deadline policy to detect a stuck stream.

Here is the list of methods that need to be implemented for the [`RaftNetworkV2`] trait:


| [`RaftNetworkV2`] method | forward request            | to target                                     |
|--------------------------|----------------------------|-----------------------------------------------|
| [`append_entries()`]     | [`AppendEntriesRequest`]   | remote node [`Raft::append_entries()`]        |
| [`vote()`]               | [`VoteRequest`]            | remote node [`Raft::vote()`]                  |
| [`full_snapshot()`]      | [`Snapshot`]               | remote node [`Raft::install_full_snapshot()`] |

[`append_entries()`] returns an [`AppendResult`]: the last log id the follower
accepted, or the [`AppendError`] that explains why it rejected the request. A
conflict carries a hint that helps the leader find the matching log with fewer
probes. [`AppendResult`] does not implement serde, so the transport converts it
to and from its own wire type, such as the examples'
[`AppendReply`](https://github.com/databendlabs/openraft/blob/main/examples/utils/append_reply.rs).
A transport that does not carry hints can send [`StreamAppendResult`], a
serializable format without the hint: both ends convert with
`result.map_err(Into::into)`. The leader then receives no hint and finds the
matching log by binary search.

### Optional: `stream_append()` for pipelined replication

[`stream_append()`] is an optional method that enables bidirectional streaming
for efficient pipelined log replication. The default implementation uses
[`append_entries()`] sequentially.

To enable pipelined replication, override [`stream_append()`] to forward the
request stream to the remote node's [`Raft::stream_append()`] and return the
response stream.

The response stream yields the same [`AppendResult`] as [`append_entries()`],
one per request the follower answered.

| [`RaftNetworkV2`] method | forward request            | to target                                     |
|--------------------------|----------------------------|-----------------------------------------------|
| [`stream_append()`]      | [`AppendEntriesRequest`] stream | remote node [`Raft::stream_append()`]    |

### Pre-Vote and leadership transfer

Two more methods have default implementations, so a transport that leaves them
out compiles, but the features they carry then do nothing:

| [`RaftNetworkV2`] method | forward request             | to target                                      | default implementation |
|--------------------------|-----------------------------|------------------------------------------------|------------------------|
| [`pre_vote()`]           | [`VoteRequest`]             | remote node [`Raft::pre_vote()`]               | grants without contacting the target |
| [`transfer_leader()`]    | [`TransferLeaderRequest`]   | remote node [`Raft::handle_transfer_leader()`] | reports the target [`Unreachable`]   |

Openraft sends a pre-vote when [`Config::enable_pre_vote`] is set, and on
`Trigger::elect(true)`. With the default [`pre_vote()`], every peer grants it,
so a candidate that cannot win still increases its term. Openraft transfers
leadership on [`Trigger::transfer_leader()`], and on its own when a committed
membership removes the leader. With the default [`transfer_leader()`], the
target never hears of the transfer, and an ordinary election follows after an
election timeout.

To check that a transport carries Pre-Vote, send a pre-vote from a candidate
whose log is behind to a leader and expect a refusal, which the default would
not give. The `network-v2-http`
[pre-vote test](https://github.com/databendlabs/openraft/blob/main/examples/network-v2-http/tests/pre_vote.rs)
does this.

The canonical example gets both sides from the [`network-v2-http`](https://github.com/databendlabs/openraft/tree/main/examples/network-v2-http)
crate. Its [client](https://github.com/databendlabs/openraft/blob/main/examples/network-v2-http/src/client.rs)
demonstrates how to forward messages to other Raft nodes using [`reqwest`](https://docs.rs/reqwest/latest/reqwest/) as network transport layer.

To receive and handle these requests, there should be a server endpoint for each of these RPCs.
When the server receives a Raft RPC, it simply passes it to its `raft` instance and replies with the returned result:
[network-v2-http server](https://github.com/databendlabs/openraft/blob/main/examples/network-v2-http/src/server.rs).

For a real-world implementation, you may want to use [Tonic gRPC](https://github.com/hyperium/tonic) to handle gRPC-based communication between Raft nodes. The [databend-meta](https://github.com/databendlabs/databend/blob/6603392a958ba8593b1f4b01410bebedd484c6a9/metasrv/src/network.rs#L89) project provides an excellent real-world example of a Tonic gRPC-based Raft network implementation.


### Implement [`RaftNetworkFactory`].

[`RaftNetworkFactory`] is a singleton responsible for creating a network client for each target node.
Each client sends RPCs to one target node.

```text
// Abbreviated; see `RaftNetworkFactory` for the full signature.
pub trait RaftNetworkFactory<C: RaftTypeConfig>: Send + Sync + 'static {
    type Network: NetBackoff<C> + NetStreamAppend<C> + NetVote<C> + NetSnapshot<C> + NetTransferLeader<C>;

    async fn new_client(&mut self, target: C::NodeId, node: &C::Node) -> Self::Network;

    // Optional: both default to `new_client()`
    async fn new_heartbeat_client(&mut self, target: C::NodeId, node: &C::Node) -> Self::Network;
    async fn new_snapshot_client(&mut self, target: C::NodeId, node: &C::Node) -> Self::Network;
}
```

The associated type `RaftNetworkFactory::Network` is the application's client
type. It must provide these five network capabilities:

| Trait                 | capability                                                        |
|-----------------------|-------------------------------------------------------------------|
| [`NetStreamAppend`]   | stream-oriented AppendEntries, for log replication and heartbeats |
| [`NetVote`]           | RequestVote and pre-vote                                          |
| [`NetSnapshot`]       | full snapshot transfer                                            |
| [`NetTransferLeader`] | TransferLeader notification                                       |
| [`NetBackoff`]        | backoff strategy after an [`Unreachable`] error                   |

A type that implements [`RaftNetworkV2`], as described above, gets all five
through blanket implementations, so that is the recommended way.
A type can also implement the five traits directly instead, for example to
stream AppendEntries without the unary [`append_entries()`] that
[`RaftNetworkV2`] requires. The
[`raft-kv-memstore-grpc` network](https://github.com/databendlabs/openraft/blob/main/examples/raft-kv-memstore-grpc/src/network/mod.rs)
does this.

The factory has one required method and two optional ones:

- [`RaftNetworkFactory::new_client()`] builds a client for a target node.
  Openraft uses these clients for log replication, elections, and leadership transfer.
- [`RaftNetworkFactory::new_heartbeat_client()`] builds the client that sends
  heartbeats and the lease-confirmation probes of linearizable reads to a target node.
- [`RaftNetworkFactory::new_snapshot_client()`] builds the client that
  transmits snapshots to a target node.

By default, the two optional methods call `new_client()`. Override them when
heartbeats or snapshot transfer need a connection apart from log replication,
such as on a transport that cannot multiplex one connection, like HTTP/1.1,
where a large AppendEntries batch or a snapshot would otherwise delay heartbeats.

These methods should **not** establish a connection; instead, they should create a client that connects when
necessary.


### How RaftNetworkV2 and server interact

The [`RaftNetworkV2`] implementation forwards Raft RPCs to the application-implemented server on another node.
The server then forwards these RPCs to the corresponding [`Raft`] methods and returns the response.

**Request flow**:

1. **Client node**: [`append_entries()`] sends [`AppendEntriesRequest`] to target node's server
2. **Target server**: Receives the RPC and calls local [`Raft::append_entries()`]
3. **Target server**: Gets the response and sends it back to the client node
4. **Client node**: Receives the response

```text

.--------------------------.           .--------------------------------.
|    RaftCore              |           |                                |
| (8) ^   | (1)            |           |                                |
|     |   v                |           |                                |
|  ReplicationCore         |           |  Raft::append_entries          |
| (7) ^   | (2)            |           | (4) ^ | (5)                    |
|     |   | append_entries |           |     | | AppendResult           |
|     |   v                |    (3)    |     | v                        |
|  RaftNetworkV2 -----------------------> Application Server            |
|     ^---------------------------------- /append_entries               |
|  (HTTP/gRPC/etc client)  |    (6)    |  (HTTP/gRPC/etc endpoint)      |
'--------------------------'           '--------------------------------'
    Leader                                 Follower


Flow:
(1) RaftCore triggers ReplicationCore to replicate logs
(2) ReplicationCore calls append_entries on RaftNetworkV2
(3) RaftNetworkV2 sends RPC request over network (HTTP/gRPC/etc)
(4) Application Server receives request at /append_entries endpoint
(5) Application Server forwards to local Raft::append_entries
(6) Raft::append_entries returns an AppendResult, which the Application Server sends back
(7) RaftNetworkV2 receives the response
(8) ReplicationCore updates RaftCore with replication result
```

The same pattern applies to other RPC methods: [`vote()`], [`full_snapshot()`].

**Example server implementation.** A handler takes the shape below; the
compiled version is
[`network-v2-http`'s `/append` route](https://github.com/databendlabs/openraft/blob/main/examples/network-v2-http/src/server.rs):

```text
// Pseudocode: `ServerError` stands for the application's own error type.
async fn handle_append_entries(
    raft: Arc<Raft<TypeConfig, StateMachineStore>>,
    req: AppendEntriesRequest<TypeConfig>,
) -> Result<AppendReply<TypeConfig>, ServerError> {
    let result = raft.append_entries(req).await?;
    // `AppendResult` does not implement serde: reply in the transport's wire type.
    Ok(AppendReply::from(result))
}
```


### Find the address of the target node.

In Openraft, an implementation of [`RaftNetworkV2`] needs to connect to remote Raft peers. To store additional information about each peer, you need to specify the `Node` type in `RaftTypeConfig`:

```rust
# use std::fmt;
# #[derive(Clone, Debug)]
# #[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
# pub struct Request { pub key: String }
# impl fmt::Display for Request {
#     fn fmt(&self, f: &mut fmt::Formatter) -> fmt::Result { write!(f, "Set({})", self.key) }
# }
# #[derive(Clone, Debug)]
# #[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
# pub struct Response { pub value: Option<String> }
openraft::declare_raft_types!(
    pub TypeConfig:
        D = Request,
        R = Response,
        Node = openraft::BasicNode,
);
```

Then use `Raft::add_learner(node_id, BasicNode::new("127.0.0.1"), ...)` to instruct Openraft to store node information in [`Membership`]. This information is then consistently replicated across all nodes, and will be passed to [`RaftNetworkFactory::new_client()`] to connect to remote Raft peers:

```json
{
  "configs": [ [ 1, 2, 3 ] ],
  "nodes": {
    "1": { "addr": "127.0.0.1:21001" },
    "2": { "addr": "127.0.0.1:21002" },
    "3": { "addr": "127.0.0.1:21003" }
  }
}
```

###  Caution: ensure that a connection to the right node

See: [Ensure connection to the correct node][`docs::connect-to-correct-node`]


## 5. Put everything together

Finally, we put these parts together and boot up a raft node in
[lib.rs](https://github.com/databendlabs/openraft/blob/main/examples/raft-kv-memstore/src/lib.rs).
Each node listens on two addresses: `raft_addr` serves the Raft RPCs that peers
send, and `api_addr` serves client and admin requests. Openraft requires only
that an inbound Raft RPC reaches the matching [`Raft`] method; splitting the two
kinds of traffic across two listeners is the example's own choice, explained in
[Two servers per node](https://github.com/databendlabs/openraft/blob/main/examples/raft-kv-memstore/README.md#two-servers-per-node).

The excerpt below abridges that file. CI builds and tests the complete file as
part of the `raft-kv-memstore` crate, whose sibling crates supply the types
named here.

```rust,ignore
pub async fn start_example_raft_node(node_id: NodeId, api_addr: String, raft_addr: String) -> std::io::Result<()> {
    let config = Arc::new(Config::default().validate().unwrap());

    let log_store = LogStore::default();
    let state_machine_store = StateMachineStore::default();
    let network = network_v2_http::NetworkFactory::new();

    let raft = openraft::Raft::new(node_id, config, network, log_store, state_machine_store.clone()).await.unwrap();

    let app = Arc::new(App::new(
        node_id,
        api_addr.clone(),
        raft_addr.clone(),
        raft,
        state_machine_store,
    ));

    // Raft RPCs from peer nodes: `/append`, `/vote`, `/snapshot`, ...
    let raft_server = network_v2_http::Server::new(app.raft.clone()).run(raft_addr);

    // Client and admin API: `/init`, `/add-learner`, `/write`, `/read`, ...
    let app_server = app_http::Server::new(app)
        .add_openraft_routes()
        .post("/read", http_api::read)
        .post_raft("/linearizable_read", http_api::linearizable_read)
        .post("/follower_read", http_api::follower_read)
        .run(api_addr);

    tokio::try_join!(raft_server, app_server)?;
    Ok(())
}
```

`add_openraft_routes()` registers the admin and write endpoints that every
example shares, defined in
[app-http](https://github.com/databendlabs/openraft/blob/main/examples/app-http/src/app.rs);
the three route calls after it add `raft-kv-memstore`'s own read endpoints from
[http_api.rs](https://github.com/databendlabs/openraft/blob/main/examples/raft-kv-memstore/src/http_api.rs).

## 6. Run the cluster

To set up a demo Raft cluster, follow these steps:

1. Bring up three uninitialized Raft nodes.
1. Initialize a single-node cluster.
1. Add more Raft nodes to the cluster.
1. Update the membership configuration.

The [examples/raft-kv-memstore](https://github.com/databendlabs/openraft/tree/main/examples/raft-kv-memstore)
directory provides a detailed description of these steps.

Additionally, two test scripts for setting up a cluster are available:

- [test-cluster.sh](https://github.com/databendlabs/openraft/blob/main/examples/raft-kv-memstore/test-cluster.sh)
  is a minimal Bash script that uses `curl` to communicate with the Raft
  cluster. It demonstrates the plain HTTP messages being sent and received.

- [test_basic.rs](https://github.com/databendlabs/openraft/blob/main/examples/raft-kv-memstore/tests/cluster/test_basic.rs)
  uses `app_http::Client` to set up a cluster, write data, and read it back.
  Its sibling tests in the same directory cover membership changes, snapshots,
  and the three read modes.

## 7. Production checklist

A cluster built from the steps above runs. Staying correct across crashes and
network partitions takes the guarantees below; each item states one requirement
and links the trait, protocol page, or test suite that defines it.

- **Durable, ordered vote and log writes.** [`save_vote()`] must return only
  after the vote is on disk, and [`append()`] must call its callback only after
  the entries are on disk. A vote write and a log write must never be reordered
  against each other, because a reorder can lose committed data:
  [IO ordering in Raft][`docs::io-ordering`]. A [`truncate_after()`] need not be
  on disk when it returns, but it must reach disk no later than the next
  [`append()`] does, or a crash can leave the new entries in front of a stale
  suffix and lose committed data. [`append()`], [`truncate_after()`]
  and [`purge()`] must also leave no hole in the log, because Raft examines only
  the last log id. The order also spans a restart: when startup saves the vote
  it read back, every log entry written before the crash must reach disk with
  it, even if that entry is still only in the page cache.

- **Storage conformance.** Run the storage test suite against the store the
  deployment actually uses, as
  [Ensure the storage implementation is correct](#ensure-the-storage-implementation-is-correct)
  describes.

- **Snapshot persistence and restart recovery.** After a restart,
  [`get_current_snapshot()`] must return the snapshot the node last built or
  installed, and [`applied_state()`] must report a log id whose effects are
  already durable in the state machine, because Openraft re-applies only entries
  above the reported id. [`install_snapshot()`] replaces the state machine
  wholesale, so a half-installed snapshot must not survive a crash. See
  [snapshot replication][`docs::snapshot-replication`].

- **Peer identity and RPC timeouts.** A [`RaftNetworkV2`] implementation must
  confirm it reached the node it addressed rather than whichever node now holds
  that address
  ([ensure connection to the correct node][`docs::connect-to-correct-node`]),
  must honor the deadlines in [`RPCOption`], and must report a peer it cannot
  reach as [`Unreachable`] so Openraft backs off instead of retrying
  immediately.

- **Pre-Vote and leadership transfer.** Implement [`pre_vote()`] and
  [`transfer_leader()`]: their defaults grant every pre-vote without asking
  the peer and report every transfer target unreachable. See
  [Pre-Vote and leadership transfer](#pre-vote-and-leadership-transfer).

- **Cluster initialization and membership changes.** Call [`Raft::initialize()`]
  once, on one pristine node
  ([cluster formation][`docs::cluster-formation`]). A new voter then joins in two
  steps: [`Raft::add_learner()`] with `blocking = true`, which returns once the
  leader sees that node's log caught up, and then [`Raft::change_membership()`],
  which promotes the learner to voter. Promoting a learner that is still far
  behind puts a node into the new quorum that cannot acknowledge writes yet, and
  commits stall until that node catches up
  ([dynamic membership][`docs::dynamic-membership`]).

- **Read semantics.** A read served straight from the local state machine is not
  linearizable: it can return stale data from a deposed leader. A linearizable
  read calls [`Raft::ensure_linearizable()`] on the leader, or
  [`Raft::get_read_linearizer()`] on the leader followed by
  [`Linearizer::await_ready()`] on the follower that serves the read. The
  [`ReadPolicy`] chooses what the guarantee rests on: [`ReadPolicy::ReadIndex`]
  rests on a quorum round-trip, [`ReadPolicy::LeaseRead`] on bounded clock
  drift. See [read operations][`docs::read`]; the canonical example serves all
  three modes as `/read`, `/linearizable_read` and `/follower_read` in
  [http_api.rs](https://github.com/databendlabs/openraft/blob/main/examples/raft-kv-memstore/src/http_api.rs).
  Pair each advertised guarantee with a test of its endpoint. The example's
  [read-guarantee tests](https://github.com/databendlabs/openraft/blob/main/examples/raft-kv-memstore/src/read_guarantees_test.rs)
  exercise a former leader with stale data and a committed write whose apply is
  paused. The local endpoint can return the old value; the linearizable endpoint
  must reject old leadership or wait for the committed effects to become visible.

- **Metrics, fatal errors and shutdown.** Watch [`Raft::metrics()`] for
  leadership, replication lag and membership
  ([monitoring and maintenance][`docs::monitoring-maintenance`]). A [`Fatal`]
  error means the Raft core has stopped and will not recover on its own: take
  the node out of service instead of retrying against it. Call
  [`Raft::shutdown()`] and await its completion before the process exits.

- **On-disk compatibility before an upgrade.** Data written by one Openraft
  version is not automatically readable by the next. Before upgrading, read the
  [upgrade guide][`docs::upgrade`]: the "Upgrade tips" of the target version's
  release notes list the changes to the stored format and the migration each
  needs.

Application commands and snapshots have their own persisted schemas, independently
of Openraft's metadata. Preserve old-data fixtures for the production encoding;
see [deterministic commands and durable schemas](crate::docs::components::state_machine).

### Adopter CI

Run the basic suite against the production store, then application scenarios
through the production endpoints and snapshot transport. This example job adds
schema fixtures, endpoint reads, storage conformance, and process-interruption
recovery to the workspace checks:

```yaml
name: adopter-contracts
on: [push, pull_request]
jobs:
  contracts:
    runs-on: ubuntu-latest
    steps:
      - uses: actions/checkout@v4
      - uses: dtolnay/rust-toolchain@nightly
      - run: sudo apt-get update && sudo apt-get install -y clang libclang-dev
      - run: make verify docs-check
      - run: make verify-example-types-kv verify-example-raft-kv-memstore
      - run: make verify-example-sm-rocks
```

For an adopter repository, replace the example targets with its own store,
schema-fixture, endpoint, snapshot-transfer, and crash-recovery tests. Keep the
crash tests separate from orderly restart tests: stopping a child at a named
publication boundary exercises recovery without destructors. Passing Openraft's
library suite does not verify application storage or network adapters.


[`declare_raft_types!`]:                `crate::declare_raft_types`
[`Raft`]:                               `crate::Raft`
[`Raft::initialize()`]:                 `crate::Raft::initialize`
[`Raft::add_learner()`]:                `crate::Raft::add_learner`
[`Raft::change_membership()`]:          `crate::Raft::change_membership`
[`Raft::ensure_linearizable()`]:        `crate::Raft::ensure_linearizable`
[`Raft::get_read_linearizer()`]:        `crate::Raft::get_read_linearizer`
[`Raft::metrics()`]:                    `crate::Raft::metrics`
[`Raft::shutdown()`]:                   `crate::Raft::shutdown`
[`Raft::append_entries()`]:             `crate::Raft::append_entries`
[`Raft::stream_append()`]:              `crate::Raft::stream_append`
[`Raft::vote()`]:                       `crate::Raft::vote`
[`Raft::pre_vote()`]:                   `crate::Raft::pre_vote`
[`Raft::handle_transfer_leader()`]:     `crate::Raft::handle_transfer_leader`
[`Raft::install_full_snapshot()`]:      `crate::Raft::install_full_snapshot`

[`AppendEntriesRequest`]:               `crate::raft::AppendEntriesRequest`
[`AppendError`]:                        `crate::raft::AppendError`
[`AppendResult`]:                       `crate::raft::AppendResult`
[`StreamAppendResult`]:                 `crate::raft::StreamAppendResult`
[`VoteRequest`]:                        `crate::raft::VoteRequest`
[`TransferLeaderRequest`]:              `crate::raft::TransferLeaderRequest`
[`Config::enable_pre_vote`]:            `crate::Config::enable_pre_vote`
[`Trigger::transfer_leader()`]:         `crate::raft::trigger::Trigger::transfer_leader`

[`RaftTypeConfig`]:                     `crate::RaftTypeConfig`
[`AsyncRuntime`]:                       `crate::AsyncRuntime`
[`AppData`]:                            `crate::AppData`
[`AppDataResponse`]:                    `crate::AppDataResponse`
[`RaftPayload`]:                        `crate::entry::RaftPayload`
[`Node`]:                               `crate::node::Node`
[`NodeId`]:                             `crate::node::NodeId`
[`Responder`]:                          `crate::raft::responder::Responder`

[`openraft_rt_tokio::TokioRuntime`]:    https://docs.rs/openraft-rt-tokio/latest/openraft_rt_tokio/struct.TokioRuntime.html
[`OneshotResponder`]:                   `crate::impls::OneshotResponder`
[`ProgressResponder`]:                  `crate::impls::ProgressResponder`

[`LogId`]:                              `crate::LogId`
[`Membership`]:                         `crate::Membership`
[`AppliedState`]:                       `crate::storage::AppliedState`
[`ChangeMembers`]:                      `crate::impls::ChangeMembers`
[`openraft-membership docs`]:           https://github.com/databendlabs/openraft/blob/main/membership/src/docs.md
[`raft-kv-memstore-weighted-membership`]: https://github.com/databendlabs/openraft/tree/main/examples/raft-kv-memstore-weighted-membership
[`EmptyNode`]:                          `crate::EmptyNode`
[`BasicNode`]:                          `crate::BasicNode`
[`NodeInfo`]:                           `crate::NodeInfo`
[`Entry`]:                              `crate::entry::Entry`
[`EntryPayload`]:                       `crate::entry::EntryPayload`
[`Vote`]:                               `crate::vote::Vote`
[`LogState`]:                           `crate::storage::LogState`

[`RaftLogReader`]:                      `crate::storage::RaftLogReader`
[`try_get_log_entries()`]:              `crate::storage::RaftLogReader::try_get_log_entries`
[`read_vote()`]:                        `crate::storage::RaftLogReader::read_vote`



[`RaftLogStorage`]:                     `crate::storage::RaftLogStorage`
[`RaftLogStorage::LogReader`]:          `crate::storage::RaftLogStorage::LogReader`
[`append()`]:                           `crate::storage::RaftLogStorage::append`
[`truncate_after()`]:                   `crate::storage::RaftLogStorage::truncate_after`
[`purge()`]:                            `crate::storage::RaftLogStorage::purge`
[`save_vote()`]:                        `crate::storage::RaftLogStorage::save_vote`
[`get_log_state()`]:                    `crate::storage::RaftLogStorage::get_log_state`
[`get_log_reader()`]:                   `crate::storage::RaftLogStorage::get_log_reader`

[`RaftStateMachine`]:                   `crate::storage::RaftStateMachine`
[`SnapshotData`]:                       `crate::storage::RaftStateMachine::SnapshotData`
[`RaftStateMachine::SnapshotBuilder`]:  `crate::storage::RaftStateMachine::SnapshotBuilder`
[`applied_state()`]:                    `crate::storage::RaftStateMachine::applied_state`
[`apply()`]:                            `crate::storage::RaftStateMachine::apply`
[`EntryResponder`]:                     `crate::storage::EntryResponder`
[`ApplyResponder`]:                     `crate::storage::ApplyResponder`
[`ApplyResponder::send()`]:             `crate::storage::ApplyResponder::send`
[`ApplyResponder` missing response]:    `crate::storage::ApplyResponder#missing-response`
[`ApplyResponder` deferred acknowledgement]: `crate::storage::ApplyResponder#deferred-acknowledgement`
[`Raft::client_write()`]:               `crate::Raft::client_write`
[`Fatal::StorageError`]:                `crate::errors::Fatal::StorageError`
[`get_current_snapshot()`]:             `crate::storage::RaftStateMachine::get_current_snapshot`
[`install_snapshot()`]:                 `crate::storage::RaftStateMachine::install_snapshot`
[`get_snapshot_builder()`]:             `crate::storage::RaftStateMachine::get_snapshot_builder`
[`try_create_snapshot_builder()`]:      `crate::storage::RaftStateMachine::try_create_snapshot_builder`

[`Linearizer::await_ready()`]:          `crate::raft::linearizable_read::Linearizer::await_ready`
[`ReadPolicy`]:                         `crate::ReadPolicy`
[`ReadPolicy::ReadIndex`]:              `crate::ReadPolicy::ReadIndex`
[`ReadPolicy::LeaseRead`]:              `crate::ReadPolicy::LeaseRead`

[`RaftNetworkFactory`]:                 `crate::network::RaftNetworkFactory`
[`RaftNetworkFactory::new_client()`]:   `crate::network::RaftNetworkFactory::new_client`
[`RaftNetworkFactory::new_heartbeat_client()`]: `crate::network::RaftNetworkFactory::new_heartbeat_client`
[`RaftNetworkFactory::new_snapshot_client()`]:  `crate::network::RaftNetworkFactory::new_snapshot_client`
[`NetStreamAppend`]:                    `crate::network::NetStreamAppend`
[`NetVote`]:                            `crate::network::NetVote`
[`NetSnapshot`]:                        `crate::network::NetSnapshot`
[`NetTransferLeader`]:                  `crate::network::NetTransferLeader`
[`NetBackoff`]:                         `crate::network::NetBackoff`
[`RaftNetworkV2`]:                      `crate::network::RaftNetworkV2`
[`append_entries()`]:                   `crate::network::RaftNetworkV2::append_entries`
[`stream_append()`]:                    `crate::network::RaftNetworkV2::stream_append`
[`vote()`]:                             `crate::network::RaftNetworkV2::vote`
[`full_snapshot()`]:                    `crate::network::RaftNetworkV2::full_snapshot`
[`pre_vote()`]:                         `crate::network::RaftNetworkV2::pre_vote`
[`transfer_leader()`]:                  `crate::network::RaftNetworkV2::transfer_leader`
[`RPCOption`]:                          `crate::network::RPCOption`


[`RaftSnapshotBuilder`]:                `crate::storage::RaftSnapshotBuilder`
[`build_snapshot()`]:                   `crate::storage::RaftSnapshotBuilder::build_snapshot`
[`Snapshot`]:                           `crate::storage::Snapshot`

[`StoreBuilder`]:                       `crate::testing::log::StoreBuilder`
[`LogSuite`]:                              `crate::testing::log::Suite`

[`Fatal`]:                              `crate::errors::Fatal`
[`Unreachable`]:                        `crate::errors::Unreachable`

[`docs::connect-to-correct-node`]:      `crate::docs::cluster_control::dynamic_membership#ensure-connection-to-the-correct-node`
[`docs::node-id-reuse`]:                `crate::docs::cluster_control::dynamic_membership#node-ids-must-not-be-reused`
[`docs::io-ordering`]:                  `crate::docs::protocol::io_ordering`
[`docs::snapshot-replication`]:         `crate::docs::protocol::replication::snapshot_replication`
[`docs::read`]:                         `crate::docs::protocol::read`
[`docs::cluster-formation`]:            `crate::docs::cluster_control::cluster_formation`
[`docs::dynamic-membership`]:           `crate::docs::cluster_control::dynamic_membership`
[`docs::monitoring-maintenance`]:       `crate::docs::cluster_control::monitoring_maintenance`
[`docs::upgrade`]:                      `crate::docs::upgrade_guide`
