# `ReplicationSessionId`

In OpenRaft, a Leader replicates log entries to each target node through a
replication stream. A message from a stream can reach the Raft core after the
Leader has dropped that stream, such as after the target was removed from the
membership and added again. Two separate checks keep such late messages from
changing the Leader's state:

- **Progress updates are checked by `StreamId`.** A `StreamId` identifies the
  Leader's progress entry for one target, and with it the stream that serves
  the target. Every replication and heartbeat progress update carries its
  target and `StreamId`, such as `{target=A, stream_id=S1,
  matched=log_id(10)}`. `Leader::is_replication_stream_valid` accepts the
  update only when the target's current progress entry has the same
  `StreamId`.

- **Heartbeat commands are checked by `ReplicationSessionId`.** A
  `ReplicationSessionId` holds the Leader's committed vote and the log ID of
  the effective membership at the time a heartbeat command is queued.
  `RaftCore::broadcast_heartbeat` sends the heartbeats only when this node is
  still the Leader and both values still match its current state, and drops
  the command otherwise.

The Leader allocates a new `StreamId` whenever it creates a target's progress
entry: for every target when it becomes Leader, and for each target that a
membership change adds. It also replaces the `StreamId` of a target whose node
information changes in the membership. A target that stays in the membership
with the same node information keeps its `StreamId`. All IDs come from one
counter of the node, so no two streams share an ID, even across terms.

The `ReplicationSessionId` changes when:
- The Leader's vote changes.
- A membership log entry is appended, which changes the effective membership
  before the entry is committed.

## Structure of `ReplicationSessionId`

The Rust implementation defines the structure as follows:

```rust,ignore
pub struct ReplicationSessionId {
    /// The Leader this replication belongs to.
    pub(crate) leader_vote: CommittedVote,

    /// The log id of the membership log this replication works for.
    pub(crate) membership_log_id: Option<LogId>,
}
```

The structure contains two core elements:

1. **`leader_vote`**
   The committed vote of the Leader that queued the heartbeat command. When this
   node is no longer that Leader, the command is dropped.

2. **`membership_log_id`**
   The log ID of the effective membership when the heartbeat command was
   queued. Appending a membership log entry changes it, so a heartbeat command
   queued before the change is dropped.

## Isolation Example

Consider a scenario with three membership logs:

1. `log_id=1`: members = {a, b, c}
2. `log_id=5`: members = {a, b}
3. `log_id=10`: members = {a, b, c}

The process occurs as follows:

- When `log_id=1` is appended, the Leader creates the progress entry of Node
  `c` with `stream_id=S1` and starts replicating to `c`. After log entry
  `log_id=1` has been replicated to Node `c`, an update message
  `{target=c, stream_id=S1, matched=log_id-1}` is enqueued (into a channel) for
  processing by the Raft core.

- When `log_id=5` is appended, Node `c` leaves the membership. The Leader
  removes the progress entry of `c` and terminates its replication stream. The
  progress entries of `a` and `b` keep their `StreamId`s.

- When `log_id=10` is appended, the Leader creates a new progress entry for
  Node `c` with a new `stream_id=S2`, and starts a new replication stream. At
  this point, Node `c` is considered a newly joined node without any logs.

The delayed update message `{target=c, stream_id=S1, matched=log_id-1}` from
the removed stream may arrive only now. Its `stream_id=S1` does not match the
`stream_id=S2` of the current progress entry of `c`, so
`Leader::is_replication_stream_valid` rejects it, and the Leader still treats
`c` as a node without logs. Without this check, the Raft core would
incorrectly believe that Node `c` has received log entry `log_id=1`.

A delayed heartbeat progress update from the removed stream also carries
`stream_id=S1`, and the same check rejects it. The `ReplicationSessionId` plays
no part in rejecting late progress updates: it only lets
`RaftCore::broadcast_heartbeat` drop a heartbeat command that was queued before
`log_id=10` was appended.

## Consequences of Not Distinguishing Membership Configurations

If progress updates were checked only against the target node, and not
against the `StreamId` of its current progress entry, the Leader at
`log_id=10` may incorrectly believe Node `c` has received `log_id=1`. While
this does not cause data loss due to Raft's membership change algorithm, it
creates engineering problems: Node `c` will return errors when receiving logs
starting from `log_id=2` since it's missing `log_id=1`. The Leader may
misinterpret these errors as data corruption and trigger protective actions
like service shutdown.

### Why Data Loss Does Not Occur

Raft itself provides specific guarantees ensuring no committed data will be lost:

- Before proposing a membership configuration with `log_id=10` (denoted as
  `c10`), the previous membership configuration must have been committed.
- If the previous configuration were `c8` (associated with `log_id=8`), then
  `c8` would have been committed to a quorum within the cluster. This implies
  that the preceding `log_id=1` had already been accepted by a quorum.
- Raft’s joint configuration change mechanism ensures that there is an
  overlapping quorum between `c8` and `c10`. Consequently, any new Leader,
  whether elected under `c8` or `c10`, will have visibility of the already
  committed `log_id=1`.
- Based on these principles, committed data is safeguarded against loss.

### Potential Engineering Issues

Even though data loss is avoided, improper stream isolation can still lead to
engineering challenges:

- If the Leader erroneously assumes that `log_id=1` has been replicated on Node
  `c`, it continues to send further log entries. Node `c`, however, will respond
  with errors due to the missing `log_id=1`.
- The Leader may then mistakenly conclude that Node `c` has experienced data
  loss, prompting the triggering of protective operations, which might, in turn,
  lead to service downtime.
