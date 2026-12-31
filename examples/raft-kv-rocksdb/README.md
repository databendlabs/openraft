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
