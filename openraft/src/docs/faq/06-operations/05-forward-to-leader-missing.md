### Write returns `ForwardToLeader` but leader info is missing

**Symptom**: [`ClientWriteError::ForwardToLeader`][] is returned but the `leader_id` field is `None`

**Cause**: The node cannot name a leader to forward the write to. The error's
[`reason`][`ForwardToLeader::reason`] tells the cases apart:

- `NotLeader`: the node knows no established leader, for example during an
  election, or the leader it knows is no longer in its membership, for example
  after a membership change removed that leader.
- `LeaseExpired`: the node is the leader, and still reports
  [`ServerState::Leader`][], but no quorum has acknowledged it within the
  leader lease, so it cannot confirm that it may accept writes. It does not
  step down: it keeps sending heartbeats and accepts writes again once a quorum
  acknowledges it. See [CheckQuorum][].
- `LeadershipTransfer`: the leader is handing leadership over, and the target
  is not in its membership, so the error cannot name it.

**Solution**: Retry after a delay, on the node that
[`RaftMetrics::current_leader`][] names once a leader is known. A write that
was accepted before the lease expired may still commit, so if the application
times it out, it must treat the result as unknown.

[`ClientWriteError::ForwardToLeader`]: `crate::error::ClientWriteError::ForwardToLeader`
[`ForwardToLeader::reason`]: `crate::errors::ForwardToLeader::reason`
[`ServerState::Leader`]: `crate::ServerState::Leader`
[CheckQuorum]: `crate::docs::protocol::check_quorum`
[`RaftMetrics::current_leader`]: `crate::metrics::RaftMetrics::current_leader`
