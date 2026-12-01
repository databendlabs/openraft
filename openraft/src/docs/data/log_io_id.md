# LogIOId: Monotonic I/O Operation Identifier

## Why LogId Alone Is Insufficient

The `LogId` itself is **not monotonic** when tracking I/O operations. A specific `LogId` can be appended, truncated, and then appended again by different leaders.

For example, consider a follower that receives log entry `1-2` (term=1, index=2):
1. Leader-1 appends logs `[1-1, 1-2, 1-3]` to the follower
2. Leader-2 truncates `[1-2, 1-3]` and appends `[2-2]`
3. Leader-3 truncates `[2-2]` and appends `[1-2]` again

In this scenario, `LogId(1, 2)` is appended multiple times, making it unsuitable as a unique identifier for I/O operations.

See: [LogId Appended Multiple Times](crate::docs::protocol::replication::log_replication#logid-appended-multiple-times)

## LogIOId Structure

To ensure monotonic progress tracking, Openraft uses `LogIOId`:

```rust,ignore
pub(crate) struct LogIOId<C> {
    /// The vote of the leader authorizing the I/O or reporting the cluster commit
    pub(crate) committed_vote: CommittedVoteOf<C>,

    /// The log endpoint carried by this boundary; `None` covers no log entries
    pub(crate) log_id: Option<LogIdOf<C>>,
}
```

A `LogIOId` is a progress boundary: the committed vote of a leader, and optionally the last log ID covered under that vote.

The `CommittedVote` identifies the leader, local or remote, that authorizes the I/O. This need not be the leader that proposed the entry at `log_id`: a new leader can replicate an entry proposed under an older vote, as the example below shows. When a `LogIOId` records a cluster commit, its vote is the vote of the leader that reports the commit.

A `None` log ID means that the boundary covers no log entries, such as when a node saves a newly committed vote before any entry arrives under it. It does not mean that the local log is empty.

A `LogIOId` alone does not say how far its I/O has gone. The [log I/O progress](crate::docs::data::log_io_progress) cursor that holds it, as `IOId::Log`, decides whether the boundary is accepted, submitted, or flushed. Openraft also uses `LogIOId` for two boundaries that describe no entries in the local log store:

- **A snapshot awaiting installation**: when a follower receives a full snapshot from the leader, it accepts `(leader vote, snapshot last log ID)` into the log I/O progress. It submits the boundary when it sends the snapshot to the state machine worker, and flushes it when the installation finishes. Installing the snapshot counts as appending the logs up to the snapshot's last log ID.
- **The cluster commit**: the commit bound that a leader computes from replication, or reports to a follower in an append request. Openraft keeps it outside the log I/O progress and replaces it only with a greater value. It can be beyond the logs this node has accepted.

## Why Vote Makes It Monotonic

`LogIOId` compares its fields in order: the full committed votes first, then the log IDs only when the votes are equal, with `None` before `Some`. The term alone does not decide the order, as the two built-in [leader ID](crate::docs::data::leader_id) types show:

- With [advanced leader IDs][`leader_id_adv::LeaderId`], the default, more than one leader can be elected in a term. Their committed votes compare by `(term, node_id)`, so in one term a boundary of a greater node ID is greater, whatever the log IDs.
- With [standard leader IDs][`leader_id_std::LeaderId`], at most one leader is elected in a term, so two committed votes of one term are equal and the log IDs decide. Committed votes of one term that name different nodes would be incomparable. A correct election never produces them, as [election quorum](crate::docs::protocol::election_quorum) explains.

A node accepts only a vote that is at least its current vote, so the votes of the boundaries it records never decrease. Under one vote, the leader proposes entries in log order and replicates them in that order, so the log IDs under one vote advance too. These facts let each progress cursor move forward, but its callers keep it nondecreasing:

- **A boundary can repeat or arrive stale.** A resent append request, a snapshot that ends inside the log already accepted from the same leader, or a delayed completion notification can carry a boundary that is equal to or less than the one a cursor holds. The caller then skips the value, or passes it to an update that allows it: `accept`, `submit`, and `flush` take an equal value, and the `try_*` updates ignore a value that is not greater.
- **A greater vote can carry a smaller log ID, or none.** A follower that accepts the committed vote of a new leader records `(vote, None)` before any entry arrives under it, and this boundary is greater than every boundary under an earlier vote. So the order of `LogIOId` values does not imply the same order of their log IDs.

Tracked progress is therefore nondecreasing, not strictly increasing: a cursor can hold the same boundary across several updates.

## Example Scenario

```text
N1 | 1-1  1-2
N2 | 1-1  1-2
N3 | 3-1
N4 | 4-1
```

If N1's logs are truncated and re-appended:
- N3 becomes leader at term 5: `LogIOId = (Vote(term=5), LogId(3,1))`
- N3 replicates to N1: N1's `LogIOId = (Vote(term=5), LogId(3,1))`
- N2 becomes leader at term 6: `LogIOId = (Vote(term=6), LogId(1,2))`
- N2 replicates to N1: N1's `LogIOId = (Vote(term=6), LogId(1,2))`

Even though `LogId(1,2)` appears again, the `LogIOId` is different and strictly greater:
- First append: `(Vote(term=1), LogId(1,2))`
- Second append: `(Vote(term=6), LogId(1,2))`

Since `Vote(term=6) > Vote(term=1)`, the second `LogIOId` is strictly greater, maintaining monotonicity.

## Local and Remote Leaders

The leader that performs the log I/O operation can be either:
- **Local leader**: When this node is the leader, it appends entries to its own log store
- **Remote leader**: When this node is a follower, it receives and appends entries replicated from the remote leader

In both cases, the `CommittedVote` identifies the leader performing the operation, ensuring that I/O operations remain monotonically ordered regardless of leadership changes.

## See Also

- [IOId](crate::docs::data::io_id) - I/O operation identifier for both vote and log operations
- [Log I/O Progress](crate::docs::data::log_io_progress) - Three-stage I/O progress tracking
- [LogId Appended Multiple Times](crate::docs::protocol::replication::log_replication#logid-appended-multiple-times)

[`leader_id_adv::LeaderId`]: `crate::impls::leader_id_adv::LeaderId`
[`leader_id_std::LeaderId`]: `crate::impls::leader_id_std::LeaderId`
