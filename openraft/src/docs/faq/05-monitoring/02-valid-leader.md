### How to detect if a leader is valid?

Metrics cannot tell. During a network partition or a message delay, two nodes
can both report [`ServerState::Leader`][], because a leader cut off from its
quorum keeps that state until it learns of a newer leader. Metrics describe
what a node knew when it published them, so none of them authorizes an
operation.

Let the operation decide instead:

- A leader admits a write only while `now < last_quorum_acked + leader_lease`,
  where the lease is [`Config::election_timeout_max`][]. Past that, it rejects
  the write with an empty [`ForwardToLeader`][]. See [CheckQuorum][].
- A read is linearizable only behind a read barrier:
  [`Raft::ensure_linearizable()`][] on the leader, or a follower read. See
  [read operations][`read`].
- To run an operation on one node only, make its effect a write through
  [`Raft::client_write()`][]: a deposed leader cannot commit it.

[`RaftMetrics::last_quorum_acked`][] shows when a quorum last acknowledged
this leader. Use it to report or alert on a leader that lost its quorum, not
to gate an operation. [Reporting readiness][`readiness`] lists which fact
answers which question.

[`ServerState::Leader`]: `crate::ServerState::Leader`
[`Config::election_timeout_max`]: `crate::config::Config::election_timeout_max`
[`ForwardToLeader`]: `crate::errors::ForwardToLeader`
[CheckQuorum]: `crate::docs::protocol::check_quorum`
[`Raft::ensure_linearizable()`]: `crate::Raft::ensure_linearizable`
[`read`]: `crate::docs::protocol::read`
[`Raft::client_write()`]: `crate::Raft::client_write`
[`RaftMetrics::last_quorum_acked`]: `crate::metrics::RaftMetrics::last_quorum_acked`
[`readiness`]: `crate::docs::components::application_api#reporting-readiness`
