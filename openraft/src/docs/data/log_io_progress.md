# Log I/O Progress Tracking

Openraft tracks the progress of log I/O operations through three distinct stages to maintain consistency and enable proper coordination between the Raft core and the storage layer.

An [IOId](crate::docs::data::io_id) marks a vote or log boundary. A
[LogIOId](crate::docs::data::log_io_id) marks a boundary under a committed vote.

## IOProgress States

RaftCore tracks the cumulative boundaries of vote and log I/O in `IOProgress<IOId>`.

1. **Accepted**. The engine has accepted the operation for execution.
2. **Submitted**. RaftCore has begun executing the operation.
3. **Flushed**. RaftCore has observed the completion.

The invariant maintained is: `flushed <= submitted <= accepted`

The window `(flushed, submitted]` represents I/O operations currently in progress.

## Why Track Multiple Stages?

Tracking these stages separately is critical for several reasons:

- **Non-blocking I/O**: The Raft core can accept new log entries without waiting for previous entries to be flushed to storage
- **Local replication progress**. A leader counts its flushed entries toward quorum replication. A quorum of peers can also advance the commit index.
- **Progress visibility**: The system can distinguish between entries accepted by the leader, entries in the I/O queue, and entries actually persisted

## Progress Tracking Example

Consider a leader appending log entries `1-1, 1-2, 1-3`:

```text
Time | Accepted       | Submitted      | Flushed
-----|----------------|----------------|----------------
t1   | (L1, 1-1)      | None           | None
t2   | (L1, 1-2)      | (L1, 1-1)      | None
t3   | (L1, 1-3)      | (L1, 1-2)      | (L1, 1-1)
t4   | (L1, 1-3)      | (L1, 1-3)      | (L1, 1-2)
t5   | (L1, 1-3)      | (L1, 1-3)      | (L1, 1-3)
```

The accepted boundary includes work still queued in the engine. RaftCore can publish the submitted
boundary to replication as soon as the entries become readable. The flushed boundary reflects the
persistence reports RaftCore has processed.

## Implementation

The `IOProgress` struct maintains these three cursors and provides two kinds of methods to update them.

Direct updates set a cursor to a value that must not be smaller than the current one:

- `accept(new_accepted)`: Update the accepted cursor when a new I/O operation is created
- `submit(new_submitted)`: Update the submitted cursor when an I/O operation is sent to storage
- `flush(new_flushed)`: Update the flushed cursor when storage confirms the operation is durable

An equal value is allowed. In debug builds, a smaller or incomparable value panics. Release builds skip this check and store the value.

Conditional updates change a cursor only when the new value is greater than the current one, and otherwise leave it unchanged:

- `try_accept`, `try_submit`, `try_flush`: The conditional forms of `accept`, `submit`, and `flush`
- `try_update_all(value)`: Apply the conditional update to each of the three cursors

A completion notification can be stale: a newer value may already be recorded when it arrives. For example, a snapshot installed from the leader can move the snapshot progress past a snapshot that is still being built. The core therefore records completed local log and vote writes, applied entries, and installed snapshots with `try_flush`, and a finished snapshot build with `try_update_all`. A stale completion passed to either method leaves the cursor unchanged, so it cannot lower the progress or trigger the debug panic.
