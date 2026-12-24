### How to detect which nodes are currently down or unreachable?

On the leader, read two fields of the [`RaftMetrics`][] that
[`Raft::metrics()`][] returns:

- [`RaftMetrics::heartbeat`][]: when each node last acknowledged the leader.
  A time far in the past means the node is likely down or unreachable.
- [`RaftMetrics::replication`][]: the last log each node holds. A node far
  behind [`RaftMetrics::last_log_index`][] is lagging or down.

Both show reachability from the leader, and need no membership change.
[Detecting node failures][`detecting`] shows code for both checks.

[`RaftMetrics`]: `crate::metrics::RaftMetrics`
[`Raft::metrics()`]: `crate::Raft::metrics`
[`RaftMetrics::replication`]: `crate::metrics::RaftMetrics::replication`
[`RaftMetrics::last_log_index`]: `crate::metrics::RaftMetrics::last_log_index`
[`RaftMetrics::heartbeat`]: `crate::metrics::RaftMetrics::heartbeat`
[`detecting`]: `crate::docs::cluster_control::monitoring_maintenance#detecting-node-failures`
