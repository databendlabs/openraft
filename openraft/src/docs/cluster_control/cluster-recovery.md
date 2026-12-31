# Bootstrap, Node Replacement and Quorum Loss

Three situations change which nodes form a cluster, and each needs its own
procedure. Tell them apart by what is left of the cluster:

| Situation                  | What is left                               | Procedure                                                   |
|----------------------------|--------------------------------------------|-------------------------------------------------------------|
| First bootstrap            | No node has a log or a vote                | [`Raft::initialize()`] on one node                          |
| A node failed              | A quorum of voters still runs              | Add a node with a fresh ID, then change the membership      |
| Quorum permanently lost    | No quorum of the membership can form again | Rewrite the membership on one surviving node, outside Raft  |

Using one procedure in another situation loses data or splits the cluster.
Calling `initialize()` on wiped nodes starts an empty cluster. Rewriting the
membership while a quorum can still form leaves two clusters that both accept
writes. Adding a wiped node back under its old ID can elect a second leader.


## First bootstrap

A new cluster starts with [`Raft::initialize()`], called on one node that has
no log and whose vote has the default term. See [`cluster_formation`] for the
procedure and its preconditions.

`initialize()` is for a new cluster only. It returns an error on a node that
has a log, or whose vote has a term other than the default, so it cannot
repair an existing cluster. Wiping every node and calling `initialize()` again
does start a cluster, but an empty one: every entry of the old cluster is gone.


## Replacing a failed node

While a quorum of voters runs, the cluster keeps a leader and commits entries,
so ordinary membership changes replace a failed node.

A node that restarts with its data intact needs nothing: it keeps its ID and
its log, and the leader resumes replication to it. See
[What actions are required when a node restarts?][`faq_restart`]

Replace a node whose data is lost, or that will not return, with a new node
under a **fresh ID**:

1. Allocate an ID that no node has ever held. [Node IDs Must Not Be
   Reused][`node_id_reuse`] shows how to let the cluster's log allocate it.
2. Start the new node with an empty log, and add it with
   [`Raft::add_learner()`]. Pass `blocking = true` to wait until it catches up.
3. On the leader, call [`Raft::change_membership()`] with a voter set that has
   the new ID in place of the failed one, and with `retain = false`.
4. Shut the failed node down for good, and never let it rejoin under its old ID.

For voters `{1, 2, 3}`, where node 3 failed and new node 4 replaces it:

```ignore
raft.add_learner(4, node4, true).await?;
raft.change_membership(btreeset! {1, 2, 4}, false).await?;
```

The change passes through the joint config `[{1, 2, 3}, {1, 2, 4}]`. Nodes 1
and 2 form a quorum of both configs, so the change completes while node 3 is
down.

Do not wipe the failed node and add it back under its old ID. A node that
replays the log from empty passes through every historical membership, and
under an old one it can elect a leader that the current cluster does not know.
See [`node_id_reuse`].


## Recovering from a permanent loss of quorum

When no quorum of the membership can ever form again, for example after two of
three voters lost their disks, no leader can be elected and no entry can
commit. Raft has no way out on its own: a membership change must itself be
committed by a quorum of the current membership. Recovery is an operator
action outside Raft. It rewrites the membership on one surviving node so that
this node alone is a quorum, and the cluster then grows again from that node.

Openraft provides no API for this step, because it gives up Raft's guarantees
on purpose. Recover only when the lost nodes are certainly gone: their data is
destroyed, or their machines will never run again. If a node is only
unreachable, for example behind a network partition, wait for it instead.
Recovering while it is alive leaves two clusters that both accept writes.

If no node survived and only a snapshot backup is left, see
[How to restore a cluster from a snapshot backup?][`faq_snapshot`]

### What recovery gives up

- A committed entry that the kept log does not hold is gone. Its client was
  told that the write succeeded. A client that read it can read an older state
  after the recovery.
- An entry that the kept log holds but that no quorum accepted becomes
  committed. Its client saw an error or a timeout, so a client must treat such
  a result as unknown rather than failed.
- Until new voters join, the recovered cluster has one voter and tolerates no
  failure.

### Which surviving log to keep

The recovered cluster continues the log of exactly one surviving node, called
`S` below. Learners count as survivors: a learner holds a copy of the same log
as a voter. With every node stopped, read each survivor's storage and choose
`S` in two steps:

1. Find the greatest committed log ID that any survivor knows. A survivor knows
   the greater of the log ID that [`RaftLogStorage::save_committed()`] saved,
   when the application implements it, and the last log ID its state machine
   applied. Every entry up to that log ID is committed, so `S` must hold it: in
   its log, or applied to its state machine.
2. Among the survivors that hold it, choose the one with the greatest last log
   ID, from [`RaftLogStorage::get_log_state()`]. Log IDs compare by leader ID
   first, then by index. An election among these survivors would choose the
   same log.

The greatest last log ID alone is not enough. Survivor `A` can hold an entry
that a later leader committed, while survivor `B` has a greater last log ID
from a leader that never had that entry. Step 1 keeps a log that holds the
entry whenever a survivor learned that it was committed. When no survivor
learned of it, none can tell the entry from an uncommitted one, and it is lost
unless `S` happens to hold it.

For the `raft-kv-rocksdb` example, run
[`recovery-preflight`](../../../../examples/raft-kv-rocksdb/README.md#recovery-preflight)
on a stopped, copied store before comparing survivors. It reports the snapshot,
applied position, optional persisted commit marker, and retained-log boundaries
without opening either database for writing. Its selected point is evidence from
that copy, not proof that the copy contains every write a quorum acknowledged.
The [`raft-kv-rocksdb recovery drill`](../../../../examples/raft-kv-rocksdb/README.md#recovery-drill)
exercises this procedure with three real nodes, fresh replacement IDs, and an explicit external
fence for old replicas.

### Procedure

1. Stop every node, survivors included. Fence old client traffic and every old
   API/Raft endpoint, and make sure that no lost node can start again with its
   data.
2. Choose `S` as above.
3. With `S`'s `Raft` stopped, change its storage through the application's own
   storage code:
   1. Choose a term `T` greater than the term of every vote and every log ID
      that any survivor holds.
   2. Save the committed vote of `S` in term `T`, as
      [`RaftLogStorage::save_vote()`] does.
   3. Append one membership entry after `S`'s last log entry, and flush it.
      Its log ID has the leader ID of that vote and the next index. Its
      membership has `S` as the only voter and holds `S`'s node. Truncate
      nothing.
4. Start `S`. The last membership entry in the log is the
   [effective membership][`effective_membership`] at startup, so `S` is the only
   voter. It elects itself, and the blank entry of its new term commits the new
   membership and every entry before it.
5. Add new nodes to `S` as in [Replacing a failed node](#replacing-a-failed-node):
   each one with a fresh ID and an empty log, as a learner first and then as a
   voter. Add the other survivors the same way, after wiping their data.

With the default types, step 3 builds these values, where `last_log_id` comes
from `S`'s [`RaftLogStorage::get_log_state()`]:

```ignore
let vote = Vote::new_committed(term, s);
let log_id = LogId::new(vote.leader_id().to_committed(), last_log_id.index() + 1);
let membership = Membership::new(vec![btreeset! {s}], btreemap! {s => node})?;
let entry = Entry::new_membership(log_id, membership);
// Save `vote`, then append `entry`, with the application's storage code.
```

An entry with the leader ID of term `T` claims that `S` led term `T`. No
survivor has seen a leader of term `T`, so no log they hold contradicts the
claim. Saving the vote before appending the entry keeps `S` from ever holding
an entry whose leader ID is greater than its vote.

QueenMQ implements steps 3 and 4 as an offline repair that runs before
Openraft reads the log, on the survivor that the operator names:
[repair.rs](https://github.com/queen-mq/queen/blob/b91297db1af7b8fad2b66cf8aa6dd8e73a17b3ad/server/src/rsm/replicator/raft/repair.rs#L1-L69).

### Why the lost nodes must never return

A quorum of the old membership never agreed to the new one, so the quorums of
the two need not intersect, and Openraft cannot detect a lost node that comes
back:

- Lost voters that come back with their data still hold the old membership. If
  they form a quorum of it, for example three lost voters of an old five-voter
  membership, they elect a leader of their own and commit writes that the
  recovered cluster never sees.
- A lost node's log can hold entries whose leader IDs are greater than `T`,
  because a lost leader may have reached a term that no survivor saw. Such
  entries compare greater than the entries of the recovered cluster, so an
  election or a log conflict can prefer them to entries the recovered cluster
  committed.
- A lost node that rejoins under its old ID with its data wiped reuses that ID,
  with the hazard described in [`node_id_reuse`].

So destroy or wipe the data of every lost node before recovery, and never
assign their IDs again. `S` keeps its ID, which is not reuse: the ID still
designates the same log.

[`Raft::initialize()`]: `crate::Raft::initialize`
[`Raft::add_learner()`]: `crate::Raft::add_learner`
[`Raft::change_membership()`]: `crate::Raft::change_membership`
[`RaftLogStorage::save_vote()`]: `crate::storage::RaftLogStorage::save_vote`
[`RaftLogStorage::save_committed()`]: `crate::storage::RaftLogStorage::save_committed`
[`RaftLogStorage::get_log_state()`]: `crate::storage::RaftLogStorage::get_log_state`
[`cluster_formation`]: `crate::docs::cluster_control::cluster_formation`
[`effective_membership`]: `crate::docs::data::effective_membership`
[`node_id_reuse`]: `crate::docs::cluster_control::dynamic_membership#node-ids-must-not-be-reused`
[`faq_restart`]: `crate::docs::faq#what-actions-are-required-when-a-node-restarts`
[`faq_snapshot`]: `crate::docs::faq#how-to-restore-a-cluster-from-a-snapshot-backup`
