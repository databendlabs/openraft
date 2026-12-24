# Openraft Document

If you're starting to build an application with Openraft, check out
- [`getting_started`](crate::docs::getting_started);
- [`faq`](crate::docs::faq);
- [`application_api`](`crate::docs::components::application_api`) explains how to expose Raft's metrics and errors to clients;

For an overview of Openraft's capabilities and their APIs, see
- [`features`](crate::docs::features);
- [`feature_flags`](crate::docs::feature_flags);

To maintain an Openraft cluster, e.g., add or remove nodes, refer to
- [`cluster_control`](crate::docs::cluster_control) :
  - [`cluster_formation`](`crate::docs::cluster_control::cluster_formation`) describes how to form a cluster;
  - [`dynamic membership`](`crate::docs::cluster_control::dynamic_membership`) describes how to add or remove nodes without downtime;
  - [`joint_consensus`](`crate::docs::cluster_control::joint_consensus`) describes detail of joint consensus implementation;
  - [`threshold_membership`](https://docs.rs/openraft-membership/latest/openraft_membership/docs/threshold/index.html) explains how to choose the write quorum size of `ThresholdMembership`;
  - [`weighted_membership`](https://docs.rs/openraft-membership/latest/openraft_membership/docs/weighted/index.html) explains how to choose the voter weights of `WeightedMembership`;
  - [`hierarchical_membership`](https://docs.rs/openraft-membership/latest/openraft_membership/docs/hierarchical/index.html) explains how to choose the groups and write thresholds of `HierarchicalMembership`;
  - [`grid_membership`](https://docs.rs/openraft-membership/latest/openraft_membership/docs/grid/index.html) explains how to choose the voter grid of `GridMembership`;
  - [`explicit_membership`](https://docs.rs/openraft-membership/latest/openraft_membership/docs/explicit/index.html) explains how to list the quorums of `ExplicitMembership`;
  - [`node lifecycle`](`crate::docs::cluster_control::node_lifecycle`) describes the transition of a node's state;
  - [`cluster_recovery`](`crate::docs::cluster_control::cluster_recovery`) describes how to replace a failed node and how to recover after a quorum is permanently lost;
  - [`leadership`](`crate::docs::cluster_control::leadership`) describes what an operator controls about elections and leadership handover;
  - [`monitoring_maintenance`](`crate::docs::cluster_control::monitoring_maintenance`) explains how to monitor a cluster's health and perform maintenance;

When upgrading an Openraft application, consult:
- [`upgrade_guide`](crate::docs::upgrade_guide) :
  - [`v0.6-to-v0.7`](`crate::docs::upgrade_guide::upgrade_06_07`);
  - [`v0.7-to-v0.8`](`crate::docs::upgrade_guide::upgrade_07_08`);
  - [`v0.8.3-to-v0.8.4`](`crate::docs::upgrade_guide::upgrade_083_084`);
  - [`v0.8-to-v0.9`](`crate::docs::upgrade_guide::upgrade_08_09`);
  - [`v0.9-to-v0.10`](`crate::docs::upgrade_guide::upgrade_09_10`);

To learn about the data structures used in Openraft and the commit protocol, see
- [`data`](crate::docs::data) :
  - [`Vote`](`crate::docs::data::vote`) is the core in a distributed system;
  - [`Leader ID`](`crate::docs::data::leader_id`) explains the advanced and standard leader ID modes;
  - [`Log pointers`](`crate::docs::data::log_pointers`) shows how Openraft tracks entries in the log;
  - [`IOId`](`crate::docs::data::io_id`) explains the I/O operation identifier for both vote and log operations;
  - [`LogIOId`](`crate::docs::data::log_io_id`) explains the monotonic I/O operation identifier for log entries;
  - [`Log I/O Progress`](`crate::docs::data::log_io_progress`) explains how Openraft tracks log I/O operations through three stages;
  - [`Entry timestamps`](`crate::docs::data::entry_timestamp`) explains the timestamps a leader stores in entries, and the formats that enabling them changes;
  - [`Extended membership`](`crate::docs::data::extended_membership`) explains how members are organized in Openraft;
  - [`Effective membership`](`crate::docs::data::effective_membership`) explains when membership config takes effect;
  - [`ReplicationSessionId`](`crate::docs::data::replication_session`) explains how late messages from a dropped replication stream are kept from changing the leader's state;
- [`components`](`crate::docs::components`) explains the components in Openraft;
  - [`RaftStateMachine`](`crate::docs::components::state_machine`) is the core API for managing the state machine and snapshot functionalities;
  - [`engine_runtime`](`crate::docs::components::engine_runtime`) explains how the Engine's consensus logic is separated from the Runtime's I/O;
- [`protocol`](crate::docs::protocol) :
  - [`check_quorum`](`crate::docs::protocol::check_quorum`) explains how a leader stops accepting new proposals when its quorum lease expires;
  - [`commit`](`crate::docs::protocol::commit`) explains why the cluster-committed and the local committed log IDs can differ;
  - [`election_quorum`](`crate::docs::protocol::election_quorum`) explains which quorums elect a candidate in each leader ID mode;
  - [`io_ordering`](`crate::docs::protocol::io_ordering`) explains why IO re-ordering is disallowed;
  - [`pre_vote`](`crate::docs::protocol::pre_vote`) explains the optional round that probes for a quorum before an election;
  - [`read`](`crate::docs::protocol::read`) explains how to do linearizable read;
  - [`replication`](`crate::docs::protocol::replication`);
    - [`leader_lease`](`crate::docs::protocol::replication::leader_lease`) outlines the leader validity criteria for Leaders and Followers;
    - [`log_replication`](`crate::docs::protocol::replication::log_replication`) provides an overview of the general replication protocol;
    - [`log_stream`](`crate::docs::protocol::replication::log_stream`) discusses the core aspects of streaming log replication;
    - [`snapshot_replication`](`crate::docs::protocol::replication::snapshot_replication`);

Contributors who want to understand the internals of Openraft can find relevant information in
- [`internal`](crate::docs::internal) :
  - [Architecture](`crate::docs::internal::architecture`) shows the overall architecture of Openraft;
  - [Threading](`crate::docs::internal::threading`) describes the threading model of Openraft;

Finally, the archived and discarded documents:
- [`obsolete`](crate::docs::obsolete) describes obsolete design documents and why they are discarded;
  - [`blank-log-heartbeat`](`crate::docs::obsolete::heartbeat`);
  - [`fast-commit`](`crate::docs::obsolete::fast_commit`);
