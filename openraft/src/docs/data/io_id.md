# IOId: I/O Operation Identifier

`IOId` marks a cumulative progress boundary of local vote and log I/O: a vote, and, when the vote is committed, an optional last log ID that the boundary covers.

## Why Vote and Log Are Treated Together

In Openraft, `save_vote()` (persisting term) and `append()` (persisting log entries) I/O operations are **tightly coupled** and must not be reordered. This is why `IOId` encompasses both types of operations.

When a follower receives log entries from a leader with a higher term:
1. The follower must first persist the new term (vote)
2. Then persist the log entries

If these operations are reordered and the system crashes between them, committed data can be lost.

For a detailed explanation of why vote and log I/O cannot be reordered, see:
[I/O Ordering](crate::docs::protocol::io_ordering).

Because of this tight coupling, Openraft treats vote and log entries as a **unified whole** when tracking I/O progress. This is why:
- Both operations share the same `IOProgress` tracker
- Both contribute to the monotonic I/O sequence
- Both must respect strict ordering guarantees

## Structure

`IOId` is an enum with two variants:

```rust,ignore
pub(crate) enum IOId<C> {
    /// A pending (uncommitted) vote with no log coverage.
    Vote(UncommittedVoteOf<C>),

    /// A committed vote with optional log coverage through the given last log ID.
    Log(LogIOId<C>),
}
```

`UncommittedVoteOf<C>` and `CommittedVoteOf<C>` are crate-internal aliases of `UncommittedVote<LeaderIdOf<C>>` and `CommittedVote<LeaderIdOf<C>>`. A `LogIOId` holds a `CommittedVoteOf<C>` and an `Option<LogIdOf<C>>`.

The variant follows the vote, not the kind of I/O:

- `IOId::new(vote)` returns `IOId::Vote` for a pending vote, such as one granted to a candidate, and `IOId::Log` without a log ID for a committed vote. Saving a committed vote therefore yields `IOId::Log`, although it writes no log entry.
- `IOId::new_log_io(committed_vote, last_log_id)` returns `IOId::Log` that covers the log through `last_log_id`.

In `IOId::Log`, a `None` log ID means that the boundary covers no log entries. It does not mean that the log is empty.

## What IOId Tracks

Each `IOId` says "the vote is `v`, and the log is covered through `last_log_id`". A value alone does not say that the I/O has reached storage: the `IOProgress` stage that holds it, accepted, submitted, or flushed, says how far the I/O has gone.

These events produce a boundary:

- **`save_vote()`**: `IOId::new(vote)`, so `IOId::Vote` for a pending vote and `IOId::Log` without a log ID for a committed vote.
- **`append()`**: `IOId::Log` with the committed vote of the leader that sent or proposed the entries, and the last appended log ID.
- **Matching log entries under a new committed vote**: a follower that already holds a leader's entries writes none of them. An `UpdateIOProgress` command records `IOId::Log` with the leader's vote and the last matching log ID, once the preceding I/O has flushed. A new leader likewise records its existing log under its own vote before appending a blank entry.
- **Snapshot installation**: `IOId::Log` with the installing leader's vote and the snapshot's last log ID. It is flushed after the state machine installs the snapshot.
- **Startup**: `log_progress` starts from `IOId::new()` of the recovered vote, without a log ID.

`purge()` and `truncate_after()` are not part of this sequence. `truncate_after()` removes conflicting logs, and `purge()` removes logs that a snapshot already covers. Neither advances the boundary.

## IOId vs LogIOId: When to Use Each

`IOId::Log` wraps a `LogIOId`, and a `LogIOId` always holds a committed vote. Only `IOId` can hold a pending vote, in `IOId::Vote`.

### Use IOId When:

Every boundary of local vote and log I/O may hold a pending vote:

- **Log storage progress** (`IOState.log_progress`): `IOProgress<IOId<C>>` places the `save_vote()` of a pending vote, as `IOId::Vote`, in one sequence with the committed-vote boundaries listed above, as `IOId::Log`.
- **Replication broadcasts**. A replication stream reads `IoBroadcast.accepted` to stop when the leader changes and `IoBroadcast.submitted` to find the entries it may read and send.
- **Local I/O completion watch**. RaftCore advances `log_progress.flushed()` from the watch's `flushed_io_id`. The same watch value retains `last_append_io_id` so RaftCore can record the persistence time of an append even after a later vote advances the flushed boundary. If a local storage failure is reported, the watch retains the first error for RaftCore.
- **Response and command conditions**: `Condition::IOFlushed { io_id }` holds a reply or a command until the flushed boundary reaches `io_id`.

### Use LogIOId When:

The context guarantees a committed vote:

- **Cluster commit** (`IOState.cluster_committed`): the committed vote of the leader that reported the commit, with the committed log ID.
- **Completed appends** (`IOState.flushed_append`). The latest completed log-store append in vote and log order, used to record the `Persisted` stage.
- **Snapshot installation**. `sm::Command::InstallFullSnapshot` carries the installing leader's vote and the snapshot's last log ID. On success, the state machine task publishes that boundary on the local I/O completion watch. RaftCore uses the snapshot metadata response to advance apply and snapshot progress.

**Example**: `IOState.cluster_committed` uses `MonotonicIncrease<LogIOId<C>>`, because only an established leader reports a commit.

### Use Plain LogId When:

Don't need to track vote information at all, only which logs:

- **Apply progress** (`apply_progress`): Uses `IOProgress<LogId<C>>` because it only tracks which committed logs are being applied to the state machine. Vote information is irrelevant.
- **Snapshot progress** (`snapshot`): Uses `IOProgress<LogId<C>>` because it only tracks which logs are included in snapshots. Vote information is irrelevant.

**Example**: `IOState.apply_progress` and `IOState.snapshot` use `IOProgress<LogId<C>>` because they only care about **which logs** are applied/snapshotted, not **which vote/leader** performed the I/O.

## Relationship Between IOId and LogIOId

`IOId` is a superset that contains `LogIOId`:

```rust,ignore
// Convert LogIOId to IOId
let io_id: IOId<C> = log_io_id.to_io_id();

// Extract LogIOId from IOId (if it's a Log variant)
match io_id {
    IOId::Log(log_io_id) => { /* use log_io_id */ }
    IOId::Vote(_) => { /* handle vote case */ }
}
```

## Comparison and Ordering

`IOId` implements `PartialOrd`, not `Ord`. It compares the votes first, and compares log IDs only when the votes are equal:

1. **Ordered votes**: the greater vote decides, and the log IDs are not compared. A vote is greater when its leader ID is greater. When the leader IDs are equal or incomparable, a committed vote is greater than a pending one. So `IOId::Log` is greater than an `IOId::Vote` with the same leader ID, whatever its log ID.
2. **Equal votes**: the log IDs decide. `IOId::Vote` has no log ID, and in `IOId::Log`, `None` is less than any log ID.
3. **Incomparable votes**: `partial_cmp()` returns `None` without comparing the log IDs.

Which votes are ordered depends on the leader ID type, as [Leader ID](crate::docs::data::leader_id) describes:

- [`leader_id_adv::LeaderId`], the default, orders leader IDs by `(term, node_id)`. One term can have several leaders, and the node ID orders them before any log ID is compared: a boundary under leader `T5-N2` through log index 3 is greater than one under leader `T5-N1` through log index 10.
- [`leader_id_std::LeaderId`] leaves the leader IDs of one term and different nodes incomparable. Pending votes for nodes 1 and 2 in term 5 make incomparable `IOId::Vote` boundaries. A committed vote is still greater than a pending vote with an incomparable leader ID: `IOId::Log` under leader `T5-N2` is greater than `IOId::Vote` for `T5-N1`.

With either type, a higher term decides: a vote I/O at term 5 is greater than any log I/O at term 4.

Incomparable boundaries do not meet in one progress tracker. A node replaces its vote only with a vote that is greater than or equal to it, so the boundaries it records are ordered. Each `IOProgress` cursor expects nondecreasing, comparable values: in debug builds, `accept()`, `submit()`, and `flush()` panic on a smaller or incomparable one.

[`leader_id_adv::LeaderId`]: `crate::impls::leader_id_adv::LeaderId`
[`leader_id_std::LeaderId`]: `crate::impls::leader_id_std::LeaderId`

## Example Usage

```rust,ignore
// Tracking both vote and log I/O
let mut progress = IOProgress::new_synchronized(
    None,
    "storage",
    "log"
);

// Accept a vote I/O
let vote_io = IOId::new_vote_io(non_committed_vote);
progress.accept(vote_io);

// Accept a log I/O
let log_io = IOId::new_log_io(committed_vote, Some(log_id));
progress.accept(log_io);

// The progress now tracks both types of operations
```

## See Also

- [I/O Ordering](crate::docs::protocol::io_ordering) - Why vote and log I/O cannot be reordered
- [LogIOId](crate::docs::data::log_io_id) - Monotonic identifier for log I/O operations
- [Log I/O Progress](crate::docs::data::log_io_progress) - Three-stage I/O progress tracking
