# Snapshot-Based Replication

Snapshot replication can be considered a special type of log replication: it
replicates all **committed** logs from index 0 to a specified index, similar to
the append-entry process, it removes conflicting logs, before installing a
snapshot:

- (1) If the snapshot's logs match the logs already stored on a
  Follower/Learner, no action is taken before installing snapshot.

- (2) If the snapshot's logs conflict with the local logs, **ALL** non-committed
  logs will be removed before installing snapshot. Additionally, the
  membership roll must be rolled back to a previous, non-conflicting state.

After truncating conflicting logs, the snapshot is installed.
The final step is to purge logs the snapshot contains. 

## 1. Snapshot-Log conditions

There are four cases when a snapshot is about to install on a Follower/Learner:

1) Snapshot before `last_purged` log index:

This won't happen, because the snapshot last log id is smaller than the
committed log id: `snapshot.last_log_id < last_purged <= committed_log_id`

```text
     snapshot ----.
                  v
-----------------------llllllllll--->
```


2) Snapshot last log id matches the local last log id:

No action needed before installing snapshot.

```text
     snapshot ----.
                  v
--------------llllllllll------------>
```


3) Snapshot last log id conflicts the local last log id:

Delete all non-committed logs then install snapshot.

```text
     snapshot ----.
                  v
--------------lllxxxxxxx------------>
```


4) Snapshot last log id is after local last log id:

There is no local entry at the snapshot's last index. If the local log ends
with a greater log ID, a shorter uncommitted tail from a higher term, truncate
all non-committed logs before installing: its log ID outranks the snapshot even
though its index is smaller. Otherwise nothing is truncated before installing
snapshot. The snapshot is installed, then logs are purged up to
[`snapshot_meta.last_log_id`].
The purge deletes every local log, including the non-committed ones. It waits
until the snapshot is installed, and the log writes after it wait for the
purge, so that no hole is left in the log, as section 3 explains.
Every log up to [`snapshot_meta.last_log_id`] is committed (stored on a
quorum), so the local logs at these indexes are safe to delete, whether or not
they match the leader's.

```text
     snapshot ----.
                  v
----lllllllllll--------------------->
```

To summarize the above four cases:
- If the local log at the snapshot's last index matches: nothing to do before
  installing snapshot.
- If the local log at the snapshot's last index conflicts: delete all
  non-committed logs, then install snapshot.
- If there is no local log at the snapshot's last index: install snapshot. If
  the local log ends with a greater log ID, a shorter higher-term uncommitted
  tail, truncate all non-committed logs first. The purge that follows the
  installation deletes all local logs.

In every case, the logs up to [`snapshot_meta.last_log_id`] are purged once the
snapshot is installed.

### Rationale of Conflicting Logs Handling

If the local log is in conflict with [`snapshot_meta.last_log_id`], it must
delete all **non-committed** logs, not only the logs after
[`snapshot_meta.last_log_id`].

If not to delete all non-committed logs, the following situation may occur:
Although the node with conflicting logs won't become a leader at once,
but it could become a leader when it receives more logs and stores them after
[`snapshot_meta.last_log_id`].

Because the logs (which might be conflicting) before
[`snapshot_meta.last_log_id`] is not deleted, there's a chance that this node
becomes the leader and uses these logs for replication.

> Why a node with conflicting log won't become a leader:
>
> According to the Raft specification, for this node to become a leader, it must
> contain all committed logs. However, the log entry at `last_applied.index` is
> not committed; thus the node cannot become a leader.


### Safe to Remove All Non-Committed Logs

For this reason, Openraft truncates **ALL** non-committed logs and this is safe,
because: `snapshot_meta.last_log_id` is committed (or it cannot be in a
snapshot). If the local log ID conflicts with `snapshot_meta.last_log_id`, a
quorum must exist that contains `snapshot_meta.last_log_id`. Therefore, it is
**safe to remove all logs** on this node.


## 2. Install Snapshot

The transport must finish receiving and validating a snapshot before it calls
[`Raft::install_full_snapshot()`]. A file-based transport completes buffered
writes and supplies a readable handle positioned at the start. Openraft treats
`SnapshotData` as opaque, so a custom transport owns that preparation.

Validate completeness against sender-declared lengths and integrity checks, with
an explicit completion record. Comparing a file's length with the receiver's own
byte count cannot detect a sender that stopped early. The
[directory transfer writer](https://github.com/databendlabs/openraft/blob/main/examples/dir-transfer/src/writer.rs)
checks the manifest, per-file lengths, checksums, and final completion frame.

The install command waits for the installing leader's vote to flush to log
storage. It does not wait for the snapshot's log endpoint to flush: installation
itself advances that endpoint. Installation publishes the validated snapshot
and replaces the state machine.

Allocate receive paths locally: a peer's transfer ID is an opaque session key,
not a path or an ordering key for cleanup. A clock or process counter cannot
establish generation ownership across restarts.

The [RocksDB example](https://github.com/databendlabs/openraft/blob/main/examples/sm-rocks/README.md)
prepares separate database generations and publishes the active one through
`CURRENT`. Shared snapshot handles retain directories while builders or readers
use them; cleanup removes only generations with no remaining owner. An abandoned
receive handle removes its incomplete generation when its last owner drops.

The response of [`Raft::install_full_snapshot()`] answers the leader's
[`full_snapshot()`]. The leader takes a successful response as proof that the
follower installed the snapshot, or already had every log it covers, and
records the snapshot's last log id as the follower's matching log id. A
snapshot that is only staged, to be installed at a later restart, is not
installed: answer the leader with an error, and it sends the snapshot again.

Snapshot installation does not write the log store's commit marker. Even if
[`read_committed()`] returns an older log ID or `None`, startup recovers the
installed prefix from the durable applied state or snapshot. The marker bounds
replay of retained logs beyond that recovered position.

Offline recovery tools can read the same durable positions without starting
Raft. For example, [RocksDB recovery preflight] reads the applied log ID from the
active state-machine generation even though `log-rocks` does not save a marker.

## 3. Purge Logs

The final step is to purge logs up to [`snapshot_meta.last_log_id`].
This step is necessary because:

- 1) A local log that is `<=` [`snapshot_meta.last_log_id`] may conflict with the leader, and cannot be used anymore.

- 2) There may be a hole in the logs, if `snapshot_last_log_id > local_last_log_id`:

    ```text
        snapshot ----.
                     v
    ----lllllllllll--------------------->
    ```

If this node crashes after installing a snapshot (or persisting state machine
progress) and before flushing log deletes, [`get_initial_state()`] reconciles
the log store with `last_applied` at startup similarly to snapshot installation:
- If the log ends before `last_applied.index()` and its last log ID is less
  than `last_applied`, it purges through `last_applied`.
- If the log ends before `last_applied.index()` with a greater log ID, a
  higher-term uncommitted tail, startup truncates after `last_purged_log_id`
  and purges through `last_applied`.
- If the log covers `last_applied.index()` and the entry there matches
  `last_applied`, the log is kept.
- If the entry at `last_applied.index()` is missing or has a different log ID,
  startup truncates after `last_purged_log_id` and purges through `last_applied`
  before membership discovery. A newer leader can send a snapshot that ends
  past a shorter local log, whether its uncommitted tail is from an earlier or
  a later term.

If no persistent snapshot covers the purged `last_applied`, startup rebuilds one
from the state machine.

Before restoring the snapshot or changing the log, startup checks that the
saved vote covers the snapshot, the state machine's applied log ID, and any
committed logs to replay. Since the vote flushes first, a missing or older vote
is a storage error. A vote for the same leader ID must be committed; a newer
vote is preserved even if uncommitted. Log reconciliation still uses the log ID
at `last_applied.index()`, not the saved vote.

A node that installs a snapshot after it stopped leading may still run the
replication tasks of its leadership, which read its log. It purges only once
none of them reads the log anymore. The purge waits in place, and the log I/O
after it waits too: the purge must reach storage before the logs that follow
the snapshot are appended, or the hole above would stay in the log.


[`get_initial_state()`]: `crate::storage::StorageHelper::get_initial_state`
[`read_committed()`]: `crate::storage::RaftLogStorage::read_committed`
[`snapshot_meta.last_log_id`]: `crate::storage::SnapshotMeta::last_log_id`
[RocksDB recovery preflight]: https://github.com/databendlabs/openraft/blob/main/examples/raft-kv-rocksdb/README.md#recovery-preflight

[`Raft::install_full_snapshot()`]: `crate::Raft::install_full_snapshot`
[`full_snapshot()`]: `crate::network::NetSnapshot::full_snapshot`
