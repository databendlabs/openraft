# Cluster-Committed vs Local Committed in Raft

This document explains the distinction between cluster-committed and local
committed log entries in OpenRaft, and why they may differ due to out-of-order
RPC delivery.

## Definitions

- **Cluster-committed**: A log entry replicated to a quorum and visible to all
  future leaders (Raft guarantee)
- **Local committed**: A log entry safe to apply to the local state machine

These differ when a commit notification arrives before the append RPC that
writes the committed entry.

Deciding whether a reported commit can be applied involves three leaders, which
need not be the same:

- **Reporting leader**: the leader that sends the commit notification. Its vote
  comes with the reported committed log ID.
- **Accepted I/O leader**: the leader whose vote the node's latest accepted log
  I/O carries. That I/O covers the node's log through its log endpoint, written
  or matched under this leader's vote, including appends still queued.
- **Entry leader**: the leader that proposed an entry, recorded in the entry's
  log ID. It never changes: a later leader that replicates the entry sends the
  same log ID.

## Notation

```text
Ni:     Node i
Ti:     Term i
Li:     Leader established in term i
Ei-j:   Log entry at term i and index j; its entry leader is Li
Append(Ti, Ej-k):  append request sent by Li, carrying entry Ej-k
Commit(Ti, Ej-k):  commit notification sent by Li, reporting Ej-k as committed
```

## The Problem: Out-of-Order RPC Delivery(Without Vote Sync First)

When a leader change occurs, inflight `AppendEntries` RPCs from multiple leaders
can arrive at a node in any order. A commit notification from a newer leader may
arrive before append RPCs that will truncate and re-append entries.

**Example timeline**:

```text
N1 | T1 E11
N2 |         T2 E21
N3 |    E11           T3   E11   E32
N4 | T1      T2       T3   E11   E32
N5 | T1      T2       T3   E11   E32
------+------+--+-----+----+-----+--------------------------> time
      t1     t2 t3    t4   t5    t6

Timeline:
t1: L1 replicates E11 to N1
t2: N2 becomes leader L2 (term T2), proposes E21 instead
t3: L2 sends Append(T2, E21) to N1 (inflight)
t4: N3 becomes leader L3 (term T3)
t5: L3 replicates E11 to N4 and N5
t6: L3 replicates its own entry E32 to a quorum (N3,N4,N5): E32 is
    cluster-committed, and so is E11 before it
    L3 sends Append(T3, E11) and Commit(T3, E32) to N1 (inflight)

The RPCs then arrive at N1 in this order:
1. Commit(T3, E32) arrives → N1 learns that L3's log is committed through E32
   - N1's log: [E11], accepted from L1
   - N1 has accepted no log from L3, so it cannot tell whether L3's log holds
     E11 at index 1, and an inflight append from an older leader can still
     replace its E11
   - Cannot apply yet

2. Append(T2, E21) arrives → truncates E11, appends E21
   - N1's log: [E21], accepted from L2
   - E21 sorts below E32 but is not in L3's log: applying the smaller of the
     local last log ID and the reported one would apply an uncommitted entry

3. Append(T3, E11) arrives → truncates E21, re-appends E11
   - N1's log: [E11], accepted from L3
   - E11 keeps its log ID: its entry leader is still L1, although L3 sent it
   - N1's log now matches L3's log through E11: safe to apply E11
```

**The issue**: Comparing log IDs does not show that a local entry is in the
committed log. N1 holds the same E11 in steps 1 and 3; only the accepted I/O
leader differs. A node can apply a reported commit only up to the log it
accepted from a leader at least as new as the reporting leader.

## Solution: Vote Synchronization Protocol

**Rule**: Vote must be synchronized before committed log ID.

Whenever a committed log ID is replicated to a node, the node must first accept
the leader's vote:
- **Leader-to-follower**: Follower accepts leader's vote before accepting
  committed log ID
- **Follower-to-follower**: If a follower copies committed log ID from another
  follower, it must also first copy the vote

**Why**: Vote acts as logical timestamp in distributed consensus. Always record
the timestamp when an event happens, never allow reverting the timestamp, and
never allow events to happen before the current timestamp. Once a node has
accepted the reporting leader's vote, it rejects appends from older leaders, so
they cannot replace the committed entries.

Accepting the vote does not make the local log match the reporting leader's log:
right after it, the accepted log I/O carries the new vote but no log endpoint,
and the node's entries came from older leaders. So OpenRaft still keeps the
reporting leader's vote with the committed log ID, and compares leaders before it
applies anything, as "Calculation Logic" below shows.

### What Happens Without Vote-First Protocol

```text
Scenario: N1 accepts commit from T3 without first accepting vote from T3

Initial state:
- N1 has E11, accepted from L1 (accepted_vote = T1)
- L3 commits E11 in T3

Without vote-first protocol:
1. N1 receives Commit(T3, E11) and accepts cluster_committed = E11
   - N1's accepted_vote is still T1
2. N1 receives Append(T2, E21) from old leader
   - Would truncate E11 and append E21
   - But cluster_committed still points to E11
   - Inconsistent state: committed index points to non-existent entry

With vote-first protocol:
1. N1 receives Vote(T3) and accepts it first (accepted_vote = T3)
   - N1's accepted log I/O is (L3, None): it covers no log entries yet
2. N1 receives Commit(T3, E11) and accepts cluster_committed = E11
   - Safe to record because accepted_vote is already T3
   - N1 applies E11 only after it accepts log I/O from L3 that covers E11
3. Any old Append(T2, E21) is automatically rejected (T2 < T3)
```

The vote-first protocol ensures the node's vote is always synchronized before
accepting any commit notification, so inflight RPCs from older leaders are
automatically rejected.

### Implementation

**Standard Raft**: Bundles vote (term) and commit index in `AppendEntries` RPC,
synchronizing them atomically.

**OpenRaft**: A follower handles the vote of each `AppendEntries` request before
its `leader_commit`, and considers `leader_commit` even when it rejects the
request. `cluster_committed` stores `LogIOId = (CommittedVote, Option<LogId>)`:
the reporting leader's vote, and the reported committed log ID if the request
carries one. Reports are ordered by vote first, so a report from a newer leader
replaces an older one. The vote is also the reporting leader bound of the
calculation below.

The vote in `cluster_committed` need not equal the vote of
`log_progress.accepted()`:
- A node elected leader keeps the report of an earlier leader, while its
  accepted log I/O carries its own vote.
- A node that grants its vote to a candidate accepts that uncommitted vote,
  which has no committed leader ID, and keeps the earlier report.
- A request rejected for its lower vote still raises the report if its vote is
  above the stored report's.

The calculation therefore compares the leaders instead of assuming they are
equal.

## Implementation in OpenRaft

### Data Structures

```rust,ignore
pub(crate) struct IOState<C> {
    /// Tracks log I/O progress (vote + log entries)
    log_progress: IOProgress<IOId<C>>,

    /// The reported cluster commit, with the reporting leader's vote
    cluster_committed: MonotonicIncrease<LogIOId<C>>,
}
```

Where:
- `IOId<C>` is either `Vote`, an uncommitted vote that covers no log entries, or
  `Log(LogIOId)`
- `LogIOId<C>` = `(CommittedVote, Option<LogId>)`. A `None` log ID covers no log
  entries; it does not mean the log is empty.

### Calculation Logic

`IOState::calculate_local_committed()` computes the bound, shown here without
its debug logging:

```rust,ignore
pub(crate) fn calculate_local_committed(&self) -> Option<LogIdOf<C>> {
    let cluster_committed = self.cluster_committed.value()?;
    let accepted = self.log_progress.accepted()?;

    let reporting_leader_id = cluster_committed.committed_vote().committed_leader_id();
    let committed_log_id = cluster_committed.last_log_id()?;
    let committed_log_leader_id = committed_log_id.committed_leader_id();

    let required_leader_id = std::cmp::max(&reporting_leader_id, committed_log_leader_id);
    let accepted_leader_id = accepted.committed_leader_id()?;

    if &accepted_leader_id >= required_leader_id {
        let accepted_log_id = accepted.last_log_id()?;
        Some(std::cmp::min(accepted_log_id, committed_log_id).clone())
    } else {
        None
    }
}
```

The accepted I/O leader must reach both bounds:
- **Reporting leader**: below it, the node's log is not known to match the
  reporting leader's log, and appends from older leaders may still truncate and
  re-append entries before the state machine reads them.
- **Entry leader of the reported log ID**: a leader's log holds no entry from a
  newer leader, so a correct report never names an entry leader above the
  reporting leader. This bound guards against a report that pairs an old vote
  with a newer leader's commit, such as one from a stale replication stream.
  Without it, a node at the old vote could apply its own entries that the newer
  leader's log replaced.

The calculation returns `None` when:
- no report is recorded, as after a restart: `cluster_committed` is not
  restored from storage;
- no log I/O is accepted;
- the report carries no committed log ID;
- the accepted log I/O carries an uncommitted vote;
- the accepted I/O leader is below either bound;
- the accepted log I/O has no log endpoint, as right after the node accepts a
  newer leader's vote.

Otherwise, it returns the smaller of the accepted log endpoint and the reported
committed log ID. `RaftState::update_committed()` raises local commitment only
when the result is higher, so a report that yields `None` or a lower log ID
never moves it back. Each append request recalculates the result, so the same
report raises local commitment once the accepted log I/O meets both bounds and
has a log endpoint.

Examples in the notation above, where an accepted log I/O `(Li, Ej-k)` carries
the vote of Li and the log endpoint Ej-k:

| Reporting leader | Reported log ID | Accepted log I/O | Result |
|---|---|---|---|
| L3 | E3-4 | (L3, None) | `None`: no accepted log endpoint |
| L3 | E3-4 | (L2, E2-3) | `None`: L2 is below the reporting leader |
| L3 | E3-4 | (L3, E3-4) | E3-4: the accepted log has caught up |
| L3 | E1-13 | (L1, E1-14) | `None`: L1 is below the reporting leader |
| L1 | E3-13 | (L1, E1-14) | `None`: L1 is below the entry leader L3 |
| L1 | E3-13 | (L3, E3-14) | E3-13 |
| L3 | E1-13 | (L3, E3-14) | E1-13 |

Without the entry leader bound, the fifth row would yield E1-14: log IDs compare
the leader first, so E1-14 sorts below E3-13, although a log that holds E3-13
cannot hold E1-14.

## With relaxed reads

With [`Config::enable_relaxed_read`](crate::Config::enable_relaxed_read), a leader sends followers
the smaller of its committed and applied log IDs instead of its committed log ID, so that no
follower applies an entry before the leader does. A follower's cluster-committed log ID then lags
the quorum-granted commit.

`cluster_committed` compares the vote first. A new leader whose bound is below the old leader's
replaces it, so a follower's reported cluster-committed log ID can move back. This can also happen
without the setting, while a new leader has not yet learned the latest commit. The local committed
log ID, which decides what a follower applies, never moves back. See
[relaxed reads](crate::docs::protocol::read#opt-in-relaxed-leader-reads).

## Summary

**Standard Raft**: Bundles commit in `AppendEntries` RPC, bounded by `index_of_last_new_entry`
**OpenRaft**: Decouples commit notifications for performance
**Challenge**: Inflight RPCs from multiple leaders arrive in any order
**Solution**: Enforce vote-first synchronization protocol
**Protocol**: Vote must synchronize before committed log ID (vote as logical timestamp)
**Implementation**: `cluster_committed` stores the reporting leader's vote with
the reported committed log ID. A node applies up to the smaller of that log ID
and its accepted log endpoint, only when its accepted I/O leader is at least
both the reporting leader and the entry leader of the reported log ID

## Related Documentation

- `IOState::cluster_committed` - Field tracking cluster-committed log ID with leader identity
- `IOState::calculate_local_committed()` - Method calculating safe local committed log ID
- [IO Ordering](crate::docs::protocol::io_ordering)
- [LogIOId](crate::docs::data::log_io_id)
