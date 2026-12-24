# Leader lease

Leader lease is a mechanism to prevent split-brain scenarios in which multiple leaders are elected in a cluster.

It is implemented by the leader sending heartbeats (append-entries and install-snapshot request
can be considered as heartbeat too) to the followers.
A follower that receives no heartbeat for the period `leader_lease` no longer rejects vote
requests from other candidates because of the lease. It starts an election of its own only after
a further `election_timeout`. `leader_lease` equals [`Config::election_timeout_max`].


## The Lease for Leader and Follower

The `lease` stored on the leader is smaller than the `lease` stored on a follower.
The leader must not believe it is still valid while a follower may already grant its vote to
another candidate.


## Extend the lease

- A follower will extend the lease to `now + leader_lease` when it receives a valid heartbeat from
  the leader, i.e., `leader.vote >= local.vote`.

- A leader will extend the lease to `t + leader_lease` when a quorum grants the leader at time `t`.

  When a heartbeat RPC call succeeds,
  it means the target node acknowledged the leader's clock time when the RPC was sent.

  If a time point `t` is acknowledged by a quorum, the leader can be sure that no
  other leader existed during the period `[t, t + leader_lease]`. The leader can then extend its
  local lease to `t + leader_lease`.

A follower that extended the lease at `now` makes two separate decisions from it:

- Vote admission: until `now + leader_lease` has passed, it rejects a `VoteRequest` from another
  candidate, except for the requests that the next section lists.
- Self-election: it does not start an election of its own until
  `now + leader_lease + election_timeout` has passed.

`election_timeout` is this node's own election delay; it does not lengthen the lease. It is
sampled from `[election_timeout_min, election_timeout_max)` when the node starts and whenever it
begins a Pre-Vote or election round. While the node knows that a peer has a greater last log,
learned from a rejected vote or Pre-Vote response, the delay grows by `2 * election_timeout_max`,
so that a node with the greater log can win the election first. The node forgets the greater log
when it next starts a Pre-Vote or election round.

For example, with `leader_lease` at 300 ms, a sampled `election_timeout` of 150 ms, and no known
greater log, a follower that accepts a heartbeat at `t0` may grant its vote to another candidate
from just after `t0 + 300 ms`, but starts its own election only after `t0 + 450 ms`.


## Example

Node 1 becomes the leader of a four-node cluster:

1. At `t0`, node 1, a candidate, sends `RequestVote` to the other nodes.
   Nodes 2 and 3 grant their votes at `t1` and `t2`. A granted vote renews no
   lease, because it does not establish a leader.
2. At `t3`, node 1 has a quorum of votes and sends `AppendEntries` to nodes 3
   and 4.
3. Node 4 receives it at `t4` and holds the lease until `t4 + leader_lease`.
   Node 3 does the same when its request arrives.
4. At `t5`, node 1 has acknowledgements from a quorum, 3 of the 4 nodes
   counting itself. Its lease lasts until `t3 + leader_lease`: it counts from
   `t3`, when the requests were sent, so it ends before any follower's lease.
   Before `t5`, node 1 has no lease.

```text
                                 [------------- leader lease -------------)
                                 *------------- leader_lease -------------*
N4 -------------------------+----+--------------------------------------------------------->
                            ^    |              [------------- leader lease -------------)
                            |    '----------.   *------------- leader_lease -------------*
N3 ---+------------+------+-|---------------|---+------------------------------------------>
      ^            |      ^ |               |   |
      |            |      | |               |   '--.
N2 -+-|------------|--+---|-|---------------|------|--------------------------------------->
    ^ |            |  |   | |               |      |
    | |RequestVote |  |   | |AppendEntries  |      |
    |/             v  v   |/                v      v
N1 -+--------------+--+---+-----------------+------+--------------------------------------->
    |                                              [- leader lease-)
    |                     .------------------------'
    |                     v
    |                     *------------- leader_lease -------------*
    |                     |
    Candidate             Leader established

----+--------------+--+---+------+-----------------+--------------------------------------->
    t0             t1 t2  t3     t4                t5                                   time
```


## Election-Related Timeout Configurations

The timeout configs are specifically designed to efficiently resolve election
conflicts.
Different timeout settings are used for committed and uncommitted votes.
This is because a committed vote indicates the presence of an established
**leader**, while an uncommitted vote merely represents a **candidate**.


For an uncommitted vote (the vote that is saved upon receiving a `VoteRequest`):

- An incoming `VoteRequest` will be allowed and handled at any time;
- The node **WILL NOT** elect itself until `election_timeout` has elapsed.

```text

             .- Election timeout
             |
--------+----+--------------> wall clock time
        |
        '- Vote.last_update_time
```

For a committed vote (the vote that is saved upon receiving `AppendEntriesRequest` or `InstallSnapshotRequest`):

- The node **WILL NOT** handle a `VoteRequest` before the `leader_lease` expires, unless the
  request comes from the Leader it follows, which campaigns only after giving up the leadership
  that the lease protects, or is a leadership transfer that this Leader authorized;
- The node **WILL NOT** elect itself until `leader_lease + election_timeout` has passed.

```text

             .--------- Accept VoteRequest
             |
             |       .- Next election time
             |       |
--------+----+-------+--------------> wall clock time
        |
        '- Vote.last_update_time

```

Storage does not keep the lease. A node that restarts with a committed vote renews the lease at
startup, as if a heartbeat had just arrived, so that it does not help elect another leader while
the Leader may still hold the lease.

[`Config::election_timeout_max`]: `crate::config::Config::election_timeout_max`
