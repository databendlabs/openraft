# Pre-Vote

Pre-Vote is an optional round that a follower runs **before** it increments its
term and starts a real election. It probes whether a quorum *would* grant it a
vote, without changing any state. Only if a quorum would grant does the node run
the real election.

It is disabled by default and enabled with
[`Config::enable_pre_vote`](`crate::Config::enable_pre_vote`).


## The problem it solves

A node that cannot currently win an election — one that was partitioned,
restarted, or whose log fell behind — still increments its term every time its
election timer fires. When it later reconnects, that inflated term forces the
healthy leader to step down (the leader observes the higher term while
replicating to the returned node), triggering an unnecessary election even
though the cluster was healthy.

The [leader lease](`crate::docs::protocol::replication::leader_lease`) already
prevents such a node from *winning* votes: peers reject its vote requests while
their lease from the current leader is still valid. Pre-Vote addresses the
complementary problem — it stops the term from ever climbing, so there is no
higher term to disrupt the leader with on reconnect.


## How it works

With Pre-Vote enabled, both a timeout election and a former leader's startup
campaign begin with a Pre-Vote round. A multi-voter node sends
a Pre-Vote request to its peers asking: *"would you grant me a vote at
`term + 1`?"* The request carries a hypothetical next-term vote and the
candidate's last log id.

The round starts only when the node's own leader lease has expired: while the
lease is valid, a live leader is serving it, and every peer applying the same
rule would reject, so the node refuses to start even the Pre-Vote round. This
makes a manually triggered election
([`Trigger::elect`](`crate::raft::trigger::Trigger::elect`) with
`pre_vote = true`) safe to fire against a healthy cluster.

A peer answers with the same rules it uses for a real vote request:

- If it has a committed vote whose [leader lease](`crate::docs::protocol::replication::leader_lease`)
  has not expired, it rejects other candidates. The lease does not block the
  leader it follows from campaigning again after a restart.
- If it is itself a leader that a quorum keeps acking, it would not grant. A
  leader never renews the lease on its own vote — heartbeat replies renew that
  lease only on followers — so it consults its quorum-ack lease instead.
- If the candidate's last log id is behind its own, it would not grant.
- Otherwise it would grant if the requested vote is at least its own vote.

The crucial difference from a real vote: handling a Pre-Vote request **persists
nothing and changes nothing** — no term bump, no saved vote, no lease update. It
is a pure query.

If a quorum would grant, the node runs the real election
([`elect`](`crate::Raft`)), incrementing its term and persisting its vote as
usual. If a peer rejects with a higher vote, the requester adopts that vote in
non-committed form so it can catch up to the cluster's term. Otherwise, nothing
changed, and the election timer retries: once the round has been pending for an
election timeout, the node starts a new Pre-Vote round. This timer does not
depend on [`Config::enable_tick`](`crate::Config::enable_tick`);
[`Config::enable_elect`](`crate::Config::enable_elect`) turns it off.

A single-voter cluster always wins its own Pre-Vote, so it skips the round and
elects directly.


## Backward compatibility

Pre-Vote uses a dedicated RPC,
[`RaftNetworkV2::pre_vote`](`crate::network::v2::RaftNetworkV2::pre_vote`).
Its default implementation does not contact the target: it returns a successful
response that grants the vote, `Ok(VoteResponse::new(rpc.vote, None, true))`. A
node whose network does not implement `pre_vote` therefore reaches the Pre-Vote
quorum at once and falls back to the normal election path. Pre-Vote then no
longer keeps its term from climbing.

An error returned by `pre_vote`, such as
[`Unreachable`](`crate::errors::Unreachable`), is not a grant: the node logs it
and waits for grants from the other peers. This keeps an isolated node from
reaching a Pre-Vote quorum on its own. A transport that sends the RPC to a peer
without Pre-Vote support, for example an older node during a rolling upgrade,
must return the same granting response for that peer instead of an error.
Otherwise that peer never grants, and a node that needs its grant for a quorum
never starts an election. Leaving `enable_pre_vote` off until every node
supports the RPC avoids the problem as well.
