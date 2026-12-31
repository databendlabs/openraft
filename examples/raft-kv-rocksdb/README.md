# raft-kv-rocksdb

A small RocksDB-backed key-value example built on OpenRaft. Each node directory has
independent `log` and `sm` databases.

## Recovery preflight

Before choosing a survivor after a permanent loss of quorum, stop the node and
inspect a copy of its directory. The preflight opens both databases with
RocksDB's read-only API; it does not start Raft, rewrite membership, repair the
log, or clean up state-machine generations.

```bash
cargo run --manifest-path examples/raft-kv-rocksdb/Cargo.toml \
  --bin recovery-preflight -- \
  --name survivor-a \
  --data-dir /recovery/copies/survivor-a \
  --output /recovery/reports/survivor-a.json
```

The JSON report contains:

- the active state-machine generation and its snapshot metadata;
- the persisted applied position and stored vote;
- the persisted commit marker, when the adapter provides one;
- the first retained entry, purge boundary, and log tail;
- the greatest committed point evidenced by this copy and the selected recovery point;
- missing evidence and the limits of inspecting one survivor.

`log-rocks` currently uses OpenRaft's default no-op implementation for the
optional persisted commit marker, so `persisted_commit` is normally `null` and
is listed under `missing_evidence`. The preflight can therefore select an
applied point, but it cannot prove that the copy contains every write a quorum
previously acknowledged. Never treat the retained log tail as proof of
commitment, and never run the command against a live writable store.

## Recovery drill

The executable recovery drill exercises the runbook against three real RocksDB-backed nodes:

```bash
RUST_LOG=info cargo test \
  --manifest-path examples/raft-kv-rocksdb/Cargo.toml \
  --test cluster test_permanent_loss_of_quorum_recovery_drill -- --nocapture
```

It records each phase and checks these outcomes:

1. Nodes `1`, `2`, and `3` form a three-voter cluster and acknowledge a write.
2. Every old node is stopped before repair. The drill copies all three stores, runs
   `recovery-preflight` on each copy, and selects the point reported by the copies rather than
   trusting a log tail.
3. The survivor is rewritten outside Raft and restarted on new API and Raft endpoints. The drill
   checks the recovered state against the selected applied point before adding voters.
4. Nodes `4` and `5` join as learners and become voters, proving that a new quorum uses fresh IDs.
5. The original API and Raft endpoints, including the survivor's, stay fenced. A probe starts one
   old replica on test-only endpoints and gets a stale local read after a new write. This shows why
   rewriting membership cannot replace an external fence.

The offline rewrite used by the drill is also available as a guarded command. Keep the preflight
copies unchanged. Pick a term greater than every vote and log ID reported for every survivor copy,
stop the selected survivor, and run the command against that stopped store (or against a replacement
copy that will become the survivor):

```bash
cargo run --manifest-path examples/raft-kv-rocksdb/Cargo.toml \
  --bin recovery-repair -- \
  --data-dir /recovery/survivor-1 \
  --node-id 1 \
  --raft-addr 127.0.0.1:31601 \
  --api-addr 127.0.0.1:30601 \
  --term 100 \
  --confirm-permanent-loss
```

`recovery-repair` saves a committed vote and appends a singleton membership entry after the
survivor's last log entry. It does not change the state machine, truncate the log, or contact a
peer. Restarting the survivor can commit previously uncommitted entries in that log. The command
requires `--confirm-permanent-loss`: fence old clients and replicas, and make sure the lost nodes
cannot return. Start the survivor with the addresses in the repair command and keep old traffic
fenced. Add empty nodes under fresh IDs as learners, wait for catch-up, and promote them with
`change_membership`; never reuse an old ID.
