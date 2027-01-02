# Dynamic Membership

Openraft considers all memberships as **joint** memberships.
A uniform config is a special case: a joint config with only one config set.

## Membership APIs

### [`Raft::add_learner()`]

Adds a learner to the cluster and starts log replication from the leader.

**Parameters:**
- `node_id`: ID of the new node
- `node`: Node metadata (e.g., network address)
- `blocking`: If `true`, waits until the learner catches up with the leader's log

**Behavior:**
- Learner immediately receives log replication
- Learner does not participate in voting or elections
- If the node already exists as learner or voter, it won't override the existing metadata
- Until the leader commits a log entry of its own term, it fails with
  [`UncommittedLeaderLog`] and writes no log

**Example:**
```ignore
// Non-blocking: returns after setting up replication
raft.add_learner(4, node, false).await?;

// Blocking: waits until caught up
raft.add_learner(4, node, true).await?;
```

### [`Raft::change_membership()`]

Changes the voting membership in one log entry when every old quorum intersects
every new quorum, or otherwise through a two-phase
[joint consensus][`joint_consensus`] process.

**Parameters:**
- `members`: New voter set or node updates
- `retain`: Whether demoted voters keep their node metadata and become learners

**Preconditions:**
- Only the leader can change membership
- New voters must already be admitted as learners and be ready for promotion (see below)
- The leader must have committed a log entry of its own term. Until then, it
  fails with [`UncommittedLeaderLog`] and writes no log

**Process:**
- If Openraft can prove that every quorum of `old_config` intersects every
  quorum of `new_config`, such as when the change adds or removes one voter, it
  proposes the uniform config `new_config` in one log entry.
- Otherwise:
  1. Proposes joint config: `[old_config, new_config]`
  2. After joint config commits, proposes uniform config: `new_config`

**Example:**
```ignore
// Admit both learners before waiting for either to catch up.
raft.add_learner(2, node2, false).await?;
let admission = raft.add_learner(3, node3, false).await?;

for id in [2, 3] {
    raft.wait(Some(timeout))
        .replication(id, Some(admission.log_id.index()), raft.config().replication_lag_threshold)
        .await?;
}
raft.change_membership(btreeset!{1,2,3}, false).await?;
```

When other operators can change membership concurrently, use the guarded retry
workflow below.

### Voter readiness

Adding an unreachable voter can cost the cluster its quorum before the membership
entry commits. Admit it first with [`Raft::add_learner()`] or [`ChangeMembers::AddNodes`].
An unreachable learner does not count toward quorum and can be removed.

Before appending a membership, the leader checks each node gaining a read or write
voter role against live progress in `RaftCore`. The node must already be in the
committed membership, acknowledge an RPC sent within the last `election_timeout_max`
milliseconds, and match at least the latest membership entry. Its lag from the
leader's last log must also be at most `replication_lag_threshold`. This includes
nodes gaining a read-only voter role: let them replicate as learners before turning
log replication off. The leader does not need a peer acknowledgement to promote itself.

A [`VoterPromotionError`] means the rejected proposal wrote no log. An unadmitted
node must be added first. For a stale acknowledgement or lagging node, check its
connectivity, wait for replication, and retry. A blocking `add_learner` waits for
its own admission entry; after adding several learners, wait for each to match
the latest entry. Commit and replicate metadata changes before promoting the node.

The check applies to batch edits and [`Raft::append_membership()`]. It does not
recheck existing voters in unchanged roles, including when finalizing a joint
membership, and does not apply to initialization. Do not set
[`Config::allow_unvalidated_voters`] unless you accept the risk of losing quorum.
Recent acknowledgements cannot rule out a later failure or detect a misdirected
connection. The transport must connect to the intended node ID.

### Retrying learner promotion

Retry the intent to promote particular node IDs, not the previous request's
replacement voter set. After a lost response, the learner or voter entry may
already have committed.

1. Find the leader again and confirm leadership with a quorum. Read its
   `membership.last` and `membership.committed`. Wait if they differ.
2. For an absent ID whose admission you own, call `add_learner(id, node, false)`.
   Read membership again after an acknowledgment or a lost response. Once you
   know the learner was added, do not re-add it if another operator removes it.
3. For learners still to promote, use [`Wait::replication`] on that leader with
   the observed membership entry's index and the configured lag threshold. If
   leadership or membership changes, start the observation again. Catch-up
   measures replication, not application of the entries.
4. For a uniform config, add the intended IDs to its voter set. For a committed
   joint config, finish it only if its final set is the starting set plus the
   intended IDs. Leave a different joint config for its owner to resolve.
   Submit the recomputed edit with [`Raft::change_membership_if()`] and
   [`Precondition::LastMembershipLogId`] from the observed membership. Openraft
   itself guards the second proposal against supersession.

Report success only when the final uniform membership is committed. A typed
rejection describes the proposal that failed; earlier learner or joint entries
can still be committed. A write timeout or lost response leaves the result
unknown. A timeout during catch-up means this attempt did not propose a voter
change; it says nothing about an earlier attempt.

The [HTTP application example][promotion-example] implements this workflow for
majority-quorum memberships and exposes the learner addition, catch-up, joint,
and committed voter states.

### Mixing voter and node removals

With [`ChangeMembers::Batch`], the edits produce one target membership. `retain`
only controls what happens to demoted voters whose metadata the edit leaves intact.
It neither restores explicitly removed nodes nor drops existing learners.

For voters `{1,2,3}` and learner `{4}`, batch `RemoveVoters({2,3})` with
`RemoveNodes({2})`. The final voter set is `{1}` and node 2 is absent either way.
With `retain=true`, learners `{3,4}` keep their metadata. With `retain=false`,
only learner `{4}` remains. If the change goes through a joint entry, the old
voters still have metadata in that entry until the uniform target takes effect.

When separate calls are intentional, use [`Raft::change_membership_if()`] with
[`Precondition::LastMembershipLogId`] from the membership used to compute each
edit. On a mismatch, read the current membership and recompute the edit.
A failure to finalize the uniform entry can leave a committed joint membership;
a later call failing does not undo an earlier one.

### Removing a retained learner

`change_membership(..., retain=true)` only demotes a voter to a learner; the
demoted node stays in the membership and continues to receive log replication.
To fully evict it, follow up with [`ChangeMembers::RemoveNodes`] once you no
longer need the node hot.

**Example:**
```ignore
// Step 1: demote voter 1 to learner; cluster is now {voters:{2,3}, learners:{1}}
raft.change_membership(btreeset!{2,3}, true).await?;

// Step 2: fully evict learner 1; cluster is now {voters:{2,3}, learners:{}}
raft.change_membership(ChangeMembers::RemoveNodes(btreeset!{1}), false).await?;
```

Use the two-step sequence when you want a graceful drain — the demoted node
keeps replicating logs, so it stays warm and can be re-promoted quickly if you
need to roll back. For permanent removal in a single call, prefer
`change_membership(new_voters, false)` directly, which drops the removed voter
from the cluster without an intermediate learner state.


### [`Raft::append_membership()`]

Writes a caller-built membership as **one** log entry, with no intermediate
joint config. Use it when the cluster must land on a joint membership the caller
picked itself.

**Parameters:**
- `membership`: The exact membership to store, uniform or joint
- `payload`: The base entry payload. [`RaftPayload::with_membership()`] binds
  `membership` into it, and that implementation decides how much of the base
  survives. When it preserves application data, the data and the membership are
  stored and applied at the same log ID. The default
  `EntryPayload::with_membership()` returns `EntryPayload::Membership`, so it
  replaces an `EntryPayload::Normal(data)` base and the state machine never
  receives `data`. A caller with no application data passes
  `C::Payload::blank()`.
- `preconditions`: Compare-and-set guards, all checked before anything is
  validated or written

**Accepted transitions:** a voter set of the effective membership and a voter
set of the proposed one have intersecting majorities: every majority of the
first intersects every majority of the second.

Any other transition returns [`UnsupportedMembershipTransition`] and writes no
log. [`extended membership`] proves why this rule keeps quorums intersecting.

**Rejections that write no log:**
- [`InProgress`], while the preceding membership is not yet committed
- [`UncommittedLeaderLog`], until this leader commits a log entry of its own
  term. A valid leader lease does not imply that condition.
- [`NodeMetadataChanged`], when the proposed membership gives a different
  `Node` to a node ID the cluster already knows. Adding a node and removing a
  node stay allowed. An intentional metadata update remains
  [`ChangeMembers::SetNodes`], whose split-brain risk the *Updating Node
  Metadata* section below explains.
- [`VoterPromotionError`], when a node is not ready for a new voter role
- [`ClientWriteError::PreconditionFailed`], when a supplied `Precondition` does
  not hold

**Pass [`Precondition::LastMembershipLogId`]** whenever the proposed membership
was derived from an observed one. Without it, a membership change that landed
in between is silently overwritten.

**Example:**
```ignore
let observed = raft.metrics().borrow_watched().membership.last.clone().expect("initialized cluster");

// Promote learner 4 to voter, keeping every node's metadata as observed.
let voters = BTreeSet::from([1, 2, 3, 4]);
let nodes = observed.payload.nodes().map(|(id, n)| (id.clone(), n.clone()));
let proposed = Membership::new(vec![voters], nodes.collect::<BTreeMap<_, _>>())?;

raft.append_membership(proposed, Request::blank(), [Precondition::LastMembershipLogId {
    last_membership_log_id: Some(observed.log_id()),
}])
.await?;
```


## Node IDs Must Not Be Reused

A node ID identifies one node, holding one log, for the entire lifetime of the
cluster. Once a node is removed, never assign its ID to a node that starts from
a different log, typically an empty one. Restarting a node with its data intact
is not reuse: the ID still designates the same log.

Reusing an ID is equivalent to letting that node revert its log, and it can
split the cluster into two independent quorums. The reason is that a node
replaying the log from an empty state passes through every **historical**
membership config on its way to the current one, and a membership config takes
effect as soon as it is appended, without waiting to be committed. A historical
config that contains the reused ID therefore becomes the effective membership
of the fresh node for a while.

Consider a cluster whose membership was once the single node `{n3}` and is now
`{n1, n2, n3}` with `n1` as the leader:

1. `n1` calls `change_membership({n1, n2})`, removing `n3`.
2. `n3` observes its removal and wipes its disk.
3. `n1` calls `add_learner(n3, ..)` and `change_membership({n1, n2, n3})`,
   giving the ID `n3` to the wiped node.
4. The wiped `n3` replays the log from the beginning. Partway through, it
   appends the historical membership entry `{n3}` and adopts it as its
   effective membership, in which `n3` alone is a quorum.
5. If replication to `n3` stalls before it catches up, because the leader
   crashed or the network partitioned, `n3`'s election timer fires. It elects
   itself with its own vote under config `{n3}` and commits writes, while
   `{n1, n2}` is still a quorum under the current config and commits writes of
   its own. The two quorums are split-brained.

```text
membership: {n3}      {n1,n2,n3}   {n1,n2}   {n1,n2,n3}
n1        |  ...  ------------------------------------->  quorum {n1,n2}
n2        |  ...  ------------------------------------->
n3        |  ...  --------------------------X  erased
n3(new)   |                                    {n3} -->   quorum {n3}
----------+------------------------------------------------------> time
```

Openraft cannot detect this. Removing a node discards the leader's replication
progress for it, so the empty log of the re-added `n3` does not look like a
[log reversion][`Config::allow_log_reversion`]; the caller must guarantee ID
uniqueness.

**Recommendation:** allocate a fresh, never-before-used ID for every node that
joins the cluster. A good way to do so is to let the cluster's own log allocate
it: when a node joins, the leader proposes a blank log entry and uses the index
of that entry as the new node's ID.

```ignore
// `Request::blank()` is an application request that changes nothing.
let resp = raft.client_write(Request::blank()).await?;
let node_id = resp.log_id.index();

raft.add_learner(node_id, node, true).await?;
```

Log indices strictly increase and no committed index is ever assigned twice, so
every ID obtained this way is one that no node has ever held, and no external ID
service is needed. If the blank write fails, no node has taken that index yet,
so retrying is safe.


## Updating Node Metadata

Choose an edit by what it may change:

| Intent | Use | Effect |
|---|---|---|
| Add learners | [`Raft::add_learner()`] for one, [`ChangeMembers::AddNodes`] for several | Existing nodes keep their roles and metadata. |
| Remove learners | [`ChangeMembers::RemoveNodes`] | Removes their metadata and stops replication. Demote a voter before removing its metadata in a separate edit. |
| Update specific node records | [`ChangeMembers::SetNodes`] | Replaces records for supplied IDs, including live voters. Adds missing IDs as learners. |
| Replace the complete node map | [`ChangeMembers::ReplaceAllNodes`] | Also removes omitted learners. Include every voter, including those in earlier voter sets during a joint change. |

The leader replaces replication and heartbeat clients for remote peers whose
metadata changes; peers whose metadata stays the same keep their clients.
When deriving a replacement map from the current membership, pass its log ID
as [`Precondition::LastMembershipLogId`] to [`Raft::change_membership_if()`].

**Warning:** `SetNodes` and `ReplaceAllNodes` can change where traffic for a
live voter goes. An updated address must reach the same node with the same log.

### Split-Brain Risk

When updating node network addresses,
brain split could occur if the new address belongs to another node,
leading to two elected leaders.

Consider a 3-node cluster (`a, b, c`, with addresses `x, y, z`) and an
uninitialized node `d` with address `w`:

```text
a: x
b: y
c: z

d: w
```

Mistakenly updating `b`'s address from `y` to `w` would enable both `x, y` and `z, w` to form quorums and elect leaders:

- `c` proposes ChangeMembership: `{a:x, b:w, c:z}`;
- `c, d` grant `c`;

- `c` elects itself as leader
- `c, d` confirm `c` as leader

- `a` elects itself as leader
- `a, b` confirm `a` as leader


For a replacement with a different log, use a fresh ID and add it as a learner.
If replacing a voter, promote the new node and remove the old one through a
voter edit. Removing and re-adding an ID does not make it safe to reuse.

### Network Implementation Safety

[`RaftNetworkFactory`] and [`RaftNetworkV2`] implementations must ensure connections to the correct nodes.

Exercise additional care when:
- Nodes have conflicting metadata (e.g., duplicate hostnames)
- One node migrates to another's hostname
- Network cannot be trusted (adversary may reroute messages)



## See Also

- [`joint_consensus`]: Details on the two-phase membership change protocol
- [`node_lifecycle`]: Internal mechanics of node state transitions
- [`monitoring_maintenance`]: Operational guide for cluster monitoring and maintenance

[promotion-example]: https://github.com/databendlabs/openraft/tree/main/examples/app-http#retrying-learner-promotion
[`Wait::replication`]: `crate::metrics::Wait::replication`
[`Raft::add_learner()`]: `crate::Raft::add_learner`
[`Raft::change_membership()`]: `crate::Raft::change_membership`
[`Raft::change_membership_if()`]: `crate::Raft::change_membership_if`
[`Raft::append_membership()`]: `crate::Raft::append_membership`
[`RaftPayload::with_membership()`]: `crate::entry::RaftPayload::with_membership`
[`Precondition::LastMembershipLogId`]: `crate::raft::Precondition::LastMembershipLogId`
[`ClientWriteError::PreconditionFailed`]: `crate::errors::ClientWriteError::PreconditionFailed`
[`InProgress`]: `crate::errors::InProgress`
[`NodeMetadataChanged`]: `crate::errors::NodeMetadataChanged`
[`UncommittedLeaderLog`]: `crate::errors::UncommittedLeaderLog`
[`UnsupportedMembershipTransition`]: `crate::errors::UnsupportedMembershipTransition`
[`extended membership`]: `crate::docs::data::extended_membership`
[`ChangeMembers::AddNodes`]: `crate::impls::ChangeMembers::AddNodes`
[`ChangeMembers::Batch`]: `crate::impls::ChangeMembers::Batch`
[`ChangeMembers::SetNodes`]: `crate::impls::ChangeMembers::SetNodes`
[`ChangeMembers::RemoveNodes`]: `crate::impls::ChangeMembers::RemoveNodes`
[`ChangeMembers::ReplaceAllNodes`]: `crate::impls::ChangeMembers::ReplaceAllNodes`
[`VoterPromotionError`]: `crate::errors::VoterPromotionError`
[`Config::allow_unvalidated_voters`]: `crate::Config::allow_unvalidated_voters`
[`Config::allow_log_reversion`]: `crate::config::Config::allow_log_reversion`
[`RaftNetworkFactory`]: `crate::network::RaftNetworkFactory`
[`RaftNetworkV2`]: `crate::network::RaftNetworkV2`
[`joint_consensus`]: `crate::docs::cluster_control::joint_consensus`
[`node_lifecycle`]: `crate::docs::cluster_control::node_lifecycle`
[`monitoring_maintenance`]: `crate::docs::cluster_control::monitoring_maintenance`
