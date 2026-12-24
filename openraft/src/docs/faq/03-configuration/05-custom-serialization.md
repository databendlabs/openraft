### Can I use a custom serialization format like bitcode instead of serde?

Yes. OpenRaft uses abstract types via [`RaftTypeConfig`][], so you can use any
serialization format — bitcode, bincode, flatbuffers, or anything else — without
changes to OpenRaft itself.

**How it works**:

OpenRaft does not dictate how data is serialized on the wire or in storage. The
associated types on [`RaftTypeConfig`][] — [`D`][`RaftTypeConfig::D`],
[`R`][`RaftTypeConfig::R`], [`NodeId`][`RaftTypeConfig::NodeId`],
[`Node`][`RaftTypeConfig::Node`], [`LeaderId`][`RaftTypeConfig::LeaderId`],
[`Vote`][`RaftTypeConfig::Vote`], and [`Payload`][`RaftTypeConfig::Payload`] — require
trait bounds like `Debug`, `Clone`, and `Send`. They require no serialization
trait unless OpenRaft's `serde` feature is enabled, as described below.
Serialization is your responsibility.

**Steps**:

1. Define your own types that derive your serialization framework's traits
   (e.g., bitcode's `Encode`/`Decode`).

2. Assign them to the [`RaftTypeConfig`][] associated types.

3. In your [`RaftNetworkV2`][] implementation, serialize and deserialize
   request/response types using your chosen format. The network layer is fully
   under your control.

4. Encode log entries, which are OpenRaft's [`Entry`][], through their public
   `log_id` and `payload` fields, or convert them to and from a type of your
   own, as the [`raft-kv-memstore-grpc`][] example does with its protobuf
   `Entry`.

**The `serde` feature**:

Enabling OpenRaft's `serde` feature has two effects:

- It derives `serde::Serialize` and `serde::Deserialize` for the built-in types,
  such as [`Vote`][] and [`AppendEntriesRequest`][].
- It adds `serde::Serialize + for<'de> serde::Deserialize<'de>` to the bounds of
  the associated types listed above, and of others such as `Term` and
  `Membership`, through [`OptionalSerde`][]. Each custom type you assign to
  them must then implement both traits, or your type config fails to compile.

These bounds do not choose your format: you can still store and send data with
bitcode or any other format. If your custom types do not implement serde's
traits, keep the `serde` feature disabled. Cargo enables a feature for the whole
build when any crate in the dependency graph requests it, and OpenRaft's
`compat` feature also enables `serde`.

[`RaftTypeConfig`]: `crate::RaftTypeConfig`
[`RaftTypeConfig::D`]: `crate::RaftTypeConfig::D`
[`RaftTypeConfig::R`]: `crate::RaftTypeConfig::R`
[`RaftTypeConfig::NodeId`]: `crate::RaftTypeConfig::NodeId`
[`RaftTypeConfig::Node`]: `crate::RaftTypeConfig::Node`
[`RaftTypeConfig::LeaderId`]: `crate::RaftTypeConfig::LeaderId`
[`RaftTypeConfig::Vote`]: `crate::RaftTypeConfig::Vote`
[`RaftTypeConfig::Payload`]: `crate::RaftTypeConfig::Payload`
[`RaftNetworkV2`]: `crate::network::RaftNetworkV2`
[`Entry`]: `crate::impls::Entry`
[`raft-kv-memstore-grpc`]: https://github.com/databendlabs/openraft/tree/main/examples/raft-kv-memstore-grpc
[`Vote`]: `crate::vote::Vote`
[`AppendEntriesRequest`]: `crate::raft::AppendEntriesRequest`
[`OptionalSerde`]: `crate::OptionalSerde`
