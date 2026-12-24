### Panic: "assertion failed: self.leader.is_none()"

**Symptom**: After a node becomes leader, a build with debug assertions panics
with `assertion failed: self.leader.is_none()`. Openraft 0.9.13 and earlier
report `assertion failed: self.internal_server_state.is_following()` instead.

**Cause**: [`RaftNetworkFactory`][] creates a connection from a node to itself,
usually because two node IDs map to one address. The leader then sends
replication messages to itself, and Openraft expects only followers to receive
them. Openraft, like standard Raft, cannot detect a wrong address, and builds
without debug assertions do not check for this.

**Solution**: In [`RaftNetworkFactory::new_client`][], ensure the target node ID never equals
the local node's ID. Each node ID in [`Membership`][] must map to a different node.

[`RaftNetworkFactory`]: `crate::network::RaftNetworkFactory`
[`RaftNetworkFactory::new_client`]: `crate::network::RaftNetworkFactory::new_client`
[`Membership`]: `crate::Membership`
