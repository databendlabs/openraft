# Vote

```ignore
struct Vote<NID: NodeId> {
    leader_id: LeaderId<NID>,
    committed: bool,
}
```

In Openraft, the [`Vote`] defines the pseudo time which determines the `leader` in a distributed consensus.
Essentially, each `vote` represents a distinct time point, similar to the concept of `rnd` or `ballot-number` in Paxos.

In a standard Raft, the corresponding concept is `(term, voted_for: Option<NodeId>)`.

The validity checking for RPCs in Openraft, such as when handling vote or append-entries requests,
is straightforward. Essentially, **a node will grant a `Vote` only if it is greater than or equal to the last `Vote` it has seen**.
Refer to the `PartialOrd` implementation for [`Vote`]. The pseudocode about vote order checking is as follows:

```ignore
# pseudo code
fn handle_vote(vote: Vote) {
    if !(vote >= self.vote) {
        return Err(())
    }
    save_vote(vote);
    Ok(())
}
```

## Partial order

`Vote` in Openraft is partially ordered value,
i.e., it is legal that `!(vote_a => vote_b) && !(vote_a <= vote_b)`.
Because `Vote.leader_id` may be a partial order value:

Openraft provides two election modes.
- the default mode: every term may have more than one leader
  (enabled by default, or explicitly by setting [`RaftTypeConfig::LeaderId`] to [`leader_id_adv::LeaderId`]).
- and the standard Raft mode: every term has only one leader
  (enabled by setting [`RaftTypeConfig::LeaderId`] to [`leader_id_std::LeaderId`]),

The only difference between these two modes is the definition of `LeaderId`, and the `PartialOrd` implementation of it.
See: [`leader-id`].


## Vote and Membership define the server state

A node calculates its server state (leader, candidate, follower or learner) from the `Vote` it has
accepted, its own node ID, and its effective and committed membership. Both `LeaderId` modes use
the same rules:

- If the vote names this node, and this node is in the effective membership or is a campaigner in
  the committed membership, it is a leader when the vote is committed and a candidate otherwise.
- Otherwise the effective membership makes it a follower or a learner.

Several votes therefore give the same server state, and a vote change need not change it: a
follower or learner that accepts a greater vote of another node stays a follower or learner, and a
candidate that campaigns again in a greater term stays a candidate.

Election eligibility uses both membership views: a node may campaign if it is a campaigner in
either its effective or its committed membership. This lets a removed campaigner recover leadership
while the final configuration that removes it is not yet locally known to be committed.
Nodes with no campaign role in either view cannot campaign. Election and replication
quorums still use only the effective membership. A candidate counts its own vote toward the
read quorum only if it is a read voter. With standard leader IDs, the candidate's own vote
also counts toward the write quorum when the candidate is a write voter.

A configured learner receives logs and has no campaign, read voter, or write voter role.
A non-leading node with any of these roles is a follower. A non-leading node outside the
effective membership also uses the passive `ServerState::Learner` state.

Note: a follower will switch to a learner and vice versa without changing the `vote`, when a
new membership log is replicated to a follower or learner.

The following examples use the current `Membership`, where every voter has all three roles:

- Node-2 with vote `(term=1, node_id=2, committed=true)`:
  - is a leader if it is **present** in the effective config, either a voter or non-voter,
    or is a voter in the committed config.
  - is a learner otherwise.

- Node-2 with vote `(term=1, node_id=2, committed=false)`:
  - is a candidate if it is **present** in the effective config, either a voter or non-voter,
    or is a voter in the committed config.
  - is a learner otherwise.

- Node-3 with vote `(term=1, node_id=99, committed=false|true)`:
  - is a follower if it is a **voter** in config,
  - is a learner if it is a **non-voter** or **absent** in config.

For node-2:

| vote \ membership                   | Effective voter | Effective learner | Absent, committed voter | Absent, not committed voter |
|-------------------------------------|-----------------|-------------------|-------------------------|-----------------------------|
| (term=1, node_id=2, committed=true)   | leader          | leader            | leader                  | learner                     |
| (term=1, node_id=2, committed=false)  | candidate       | candidate         | candidate               | learner                     |
| (term=1, node_id=99, committed=true)  | follower        | learner           | learner                 | learner                     |
| (term=1, node_id=99, committed=false) | follower        | learner           | learner                 | learner                     |

These rules give the server state each time a node recalculates it, such as after it accepts a
vote or a membership change. The server state that a node holds, and reports in its metrics, can
differ from these rules in two cases:

- At startup, a node takes the follower or learner state from its effective membership, even when
  its stored vote names itself. A node that stored its own committed vote demotes that vote to
  uncommitted in memory. With [`Config::enable_leader_restore`] on, it then campaigns at once in a
  greater term, if its membership lets it campaign.
- An existing Leader that is fully removed by a committed configuration can keep its runtime
  Leader state until the step-down policy, [`Config::removed_leader_step_down`], triggers a
  refresh, or a Vote change ends its leadership.



[`Vote`]: `crate::vote::Vote`
[`Config::enable_leader_restore`]: `field@crate::Config::enable_leader_restore`
[`Config::removed_leader_step_down`]: `crate::Config::removed_leader_step_down`
[`RaftTypeConfig::LeaderId`]: `crate::RaftTypeConfig::LeaderId`
[`leader_id_adv::LeaderId`]: `crate::impls::leader_id_adv::LeaderId`
[`leader_id_std::LeaderId`]: `crate::impls::leader_id_std::LeaderId`
[`leader-id`]: `crate::docs::data::leader_id`
