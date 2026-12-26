# OpenRaft Turmoil Simulation Tests

This package provides a deterministic simulation environment for OpenRaft using the [Turmoil](https://github.com/tokio-rs/turmoil) framework. It is designed to detect deep protocol violations and edge cases by simulating complex network conditions like partitions, packet loss, and message delays, and storage that flushes late, reports flushes out of order and loses unflushed writes in a crash, in a controlled, repeatable manner.

**Build from this directory, with `RUSTFLAGS` unset.** The workspace requires `--cfg tokio_unstable` (set in `.cargo/config.toml`, which cargo only reads when invoked from inside `tests-turmoil/`, and which any `RUSTFLAGS` environment variable overrides — in CI, `actions-rust-lang/setup-rust-toolchain` exports `RUSTFLAGS="-D warnings"` unless given `rustflags: ""`). Either mistake fails with a deliberate `compile_error!` instead of silently producing a non-deterministic binary.

## Deterministic Fuzzer

The core of this suite is a tick-based fuzzer in `src/bin/fuzz.rs`. Each iteration derives every parameter (cluster size, timeouts, fault mix, workload shape) from a single seed, then runs two phases:

1. **Safety phase**: a client workload (tracked writes, linearizable reads), membership churn, trigger ops, and network/process chaos all run concurrently. After every tick the fuzzer snapshots every node and checks all invariants plus the client oracle.
2. **Liveness phase**: all faults are removed and the cluster must *completely heal*:
   - **Converge**: one leader, uniform (non-joint) membership, every member with identical log, applied index, and state machine. A joint config left behind by an interrupted `change_membership` is finalized by the harness, acting as the operator.
   - **Serve**: the healed cluster must ack fresh writes and serve linearizable reads.
   - **Re-converge and durability scan**: after the service check, every member's settled state machine must hold every acked write (or a later write to the same key).

A cluster that cannot heal without faults has a liveness bug (stuck replication, dead-end progress state, election live-lock).

### Client oracle

`src/oracle.rs` tracks every write attempt by unique serial. Acked writes record the returned `LogId`; failed or timed-out writes are *unknown* (they may still commit later) and are never assumed absent. Each observed value embeds `(serial, writing LogId)`, and every piece of evidence — acks (including the previous value each apply returns), linearizable reads, and final-state scans — feeds these checks:

- **Phantom value**: an observed value must map back to a known write attempt.
- **One serial, one log id**: all sightings of a serial must agree on its log id, and one log id must never carry two different serials.
- **Monotonic reads**: per key, a sequential reader must never observe an older `LogId` than it already saw.
- **Read-your-writes**: a linearizable read must observe at least the acked floor captured before the read started.
- **Predecessor chain**: the previous value an ack's apply returns must be the newest known-committed write to the key below the new entry — committed data cannot vanish between two acks even if no read touches the window.
- **Absence floor**: an apply seeing the key absent, or a read observing it absent at its read log id, forbids any write to the key from ever resolving below that point.
- **Durability** (final): after final convergence, no acked write — and no write any read observed — may be lost.

### Read paths

By default every read is `ReadIndex` on the first node that reports itself leader. With `--reads mixed`, each read takes one of three paths, all checked by the oracle against the same floor:

- `ReadIndex` on the leader: `ensure_linearizable(ReadPolicy::ReadIndex)`, then a read of the leader's state machine.
- `LeaseRead` on the leader: `ensure_linearizable(ReadPolicy::LeaseRead)`, which skips the heartbeat round while the leader lease holds.
- Follower read: the leader's `get_read_linearizer(ReadPolicy::ReadIndex)`, then `try_await_ready()` on a follower until it applies the read log id, then a read of the follower's state machine, as `examples/app-http` serves one.

A deposed leader reports itself leader until it learns of its successor, so in this mode each read and each write goes to any node that reports itself leader, and half the reads read the key of the write acknowledged last. A write that only the successor acknowledges, and then a read of its key on the deposed leader, is what shows a stale read. These choices come from RNG streams of their own, so every other draw of a seed keeps its value; `--reads index`, the default, replays every seed as before the other paths existed. CI and `make detsim` pass `--reads mixed`.

### Chaos and operations

- Network chaos: partitions, holds, per-link latency spikes (jitter), per-link loss, global fail-rate, repair.
- One-way cuts, with `--one-way-cuts`: at half of the network chaos events, one link, every link into a node, or every link out of it, the leader half of the time, drops the messages of one direction, so that a link passes requests and drops replies, or the reverse. A global repair and the liveness phase heal them. The cuts come from an RNG stream of their own, so a seed without the flag runs as before it existed. CI and `make detsim` pass the flag. The fuzzer never calls turmoil's `repair_oneway()`, which marks a held link healthy but leaves its held messages undelivered.
- Clock drift, with `--clock-drift PPM`: each node's clock runs up to `PPM` parts per million fast or slow, drawn per node from an RNG stream of its own. `src/drift.rs` wraps the runtime of the type config: a node reads its own clock from `Instant::now()`, and its sleeps and timeouts last as long as its clock says, from each start of the node. openraft compares instants only within one process, so the drift is a rate, with no offset. Without the flag, no node runs in a drift scope, and every seed runs as before it existed. CI and `make detsim` pass `--clock-drift 200`: a small drift, as `LeaseRead` assumes.
- Process chaos: node crashes with short or long outages (long outages force snapshot-based catch-up).
- Trigger ops on random nodes: `elect` (with/without Pre-Vote), `snapshot`, `purge_log`, `transfer_leader`, and `compact` (snapshot then purge-to-snapshot, biased toward the leader — on an idle leader this purges the log to its tip).
- Membership churn: grow/shrink between 3 and 7 voters, reusing removed nodes, with demotion (`retain=true`) and full removal; a failed change retries the same plan after a cooldown.
- Workload shape: quiet windows during the run, plus an optional pre-liveness tail-off so traps armed late in the safety phase survive into the liveness phase.
- Storage faults: see below.

### Storage faults

Each node's log store (`src/store.rs`) keeps two copies of what it holds: what a reader sees, and what is on disk. `StorageModel` (`src/storage_model.rs`) sets how far they drift apart. Each switch departs from a synchronous, lossless store only as far as openraft's storage contract allows: the `RaftLogStorage` and `IOFlushed` docs, and the `log-rocks`, `log-wal` and `sm-rocks` example stores.

| Switch | Models | Contract it relies on |
|--------|--------|-----------------------|
| `async_flush`, `flush_delay_ms` | `append` returns once its entries are readable; a flush task makes writes durable a latency later, in submission order, and only then reports the appends flushed | the callback may fire after `append` returns; write IO is serialized, so a crash keeps a prefix of it |
| `flush_stall_chance`, `flush_stall_ms` | the long tail of `fsync` latency | — |
| `callback_jitter_ms` | each flushed append is reported after its own delay, with either flush mode, so reports reach openraft out of order | `IOFlushed` keeps a watermark and ignores an older completion |
| `power_loss_chance` | a crash drops every unflushed write: a power loss, or any crash of a store that buffers writes in the process, as `log-wal` does; otherwise the page cache still reaches the disk | `save_vote` is durable before it returns, so it waits for every write before it; `truncate_after`, `purge` and `save_committed` need no flush |
| `apply_delay_ms` | a slow `apply` | the state machine is durable when `apply` returns, as in `sm-rocks` |

The fuzzer draws these switches from each seed, on an RNG stream of its own, so every older field of a seed keeps its value; `--storage durable` turns them all off and replays any seed exactly as before they existed (checked on `FUZZ_DEBUG_OPS` traces), and `--storage lossy` makes every seed flush asynchronously and every crash a power loss. Storage behavior is independent of `enable_leader_restore`, so readable entries may be lost with either setting. The regression checks preserve entry identity after these crashes; see [#2167](https://github.com/databendlabs/openraft/issues/2167). With async flush the fuzzer also crashes an active voter every 1,000–5,000 ticks (`storage_crash_interval`), the leader half of the time; half of these are quick restarts, back within `election_timeout_min`, as under a process supervisor.

A flush, its late report included, stays within a quarter of `heartbeat_interval`, stalls aside. A follower acks an append once it has flushed it, and openraft gives the whole round trip 3/4 of `heartbeat_interval`: with flushes near that deadline every append times out and replication stops for good, which says more about the configuration than about openraft.

CI and `make detsim` pass `--storage lossy`, so every seed flushes asynchronously and every crash drops unflushed writes. Storage-fault failures block CI, including the purge bugs tracked by [#2177](https://github.com/databendlabs/openraft/pull/2177) and invariant checks that assume lossless restarts. Until those checks allow for a restart that reloads less than the process had, the CLI default remains `durable`.

Each detsim CI job also replays the seeds of `failed-seeds.txt` for its membership type, with `replay-failed-seeds.sh`; `make detsim-replay` runs both. The list starts with seed 812 (`--reproduce 812 --max-steps 10000 --storage lossy`), which reproduced a restored leader reusing log id `T1-N1.90` for a different entry. This replay and the scenario test `restored_leader_preserves_entry_identity` guard against #2167. When a detsim job fails, CI uploads the test log, the fuzzer logs and each fuzzer's `--crash-file` JSON as a workflow artifact.

Each night, `.github/workflows/fuzz.yml` runs 1,000 new seeds per membership type with `--max-steps 10000 --storage lossy --reads mixed --one-way-cuts --clock-drift 200`, in four shards of 250 seeds, and uploads the log and crash file of a failed shard. A shard stops at its first failure. `ci-failure-report.yml` opens an issue for it, which quotes the failed seed, its violations and the reproduce command. Once the bug is fixed, add the seed to `failed-seeds.txt`, so that PR CI replays it.

## Invariants Checked

The checker lives in `src/invariants/`, with one file per property. Each property is tagged with its authoritative source (Ongaro's paper/dissertation or Vanlightly's [TLA+ spec](https://github.com/Vanlightly/raft-tlaplus/blob/main/specifications/standard-raft/Raft.tla)).

| Property                | Paper §  | TLA+ invariant                  | What it checks                                                                       |
|-------------------------|----------|---------------------------------|--------------------------------------------------------------------------------------|
| Election Safety         | §3.6.3   | (implicit)                      | At most one leader per `CommittedLeaderId`                                           |
| Log Matching            | §3.5     | `NoLogDivergence`               | Same index ⇒ same committed-leader id on any two committed logs                      |
| Leader Completeness     | §3.6.3   | `LeaderHasAllAckedValues`       | A later leader must have every entry committed by any earlier leader                 |
| State Machine Safety    | §3.6.3   | (implicit)                      | Same applied log id ⇒ identical state machine data                                   |
| Committed On Quorum     | —        | `CommittedEntriesReachMajority` | A leader's own just-committed index is present on a write quorum                     |
| Committed Immutable     | derived  | (history-based)                 | Once an index is reported committed, its leader id never changes across ticks        |
| State Ordering          | —        | (implementation sanity)         | `purged ≤ snapshot ≤ applied ≤ committed ≤ last_log` on every node                   |
| Monotonic Term          | §3.3     | `MonotonicTerm`                 | A node's `current_term` never decreases across ticks                                 |
| Monotonic Commit Index  | §3.4     | `MonotonicCommitIndex`          | A node's `committed.index` never decreases across ticks                              |
| Monotonic Applied Index | derived  | —                               | A node's `last_applied.index` never decreases across ticks                           |
| Monotonic Vote          | §3.3     | `MonotonicVote`                 | A node's persisted vote (ordered by `(term, leader_id, committed)`) never regresses  |
| Monotonic SM Keys       | derived  | —                               | Per node and key, the writing log id never decreases and keys never vanish          |

All identity comparisons use `CommittedLeaderId` (not just `term`), so the same checks are correct under both openraft modes:
- `leader_id_std`: `CommittedLeaderId == term`, so Election Safety reduces to "one leader per term".
- `leader_id_adv` (the default, used here): `CommittedLeaderId == (term, node_id)`, so two nodes legitimately leading with different `node_id`s in the same term are not flagged.

`InvariantChecker` retains commit evidence and per-node history across ticks. For Leader Completeness, the leader of a reported `cluster_committed` entry bounds when its matching prefix was committed. A later commit report does not erase evidence of an earlier commit. `local_committed` can stop within that prefix, at an entry whose original leader did not commit it.

`Leader Append-Only` (paper §3.6.3) is not checked directly; its safety content for committed entries is already covered by Log Matching + Committed Immutable + Leader Completeness.

**Log Id Uniqueness** is checked when entries are appended, not on metrics: `src/entry_history.rs` records every entry any node appends, keyed by log id, and reports `LogIdReused` when one log id arrives with a different entry. The record outlives crashes, truncation and purge, so it also catches a log id that is reused after its first entry was lost, as in #2167. A node may reuse a log id only when power loss removes the original entry from its log and no other node ever appended that entry. An entry that survives the crash does not qualify, and neither truncation nor purge grants an exception. If the original payload appears after reissue, the check reports it.

Host panics, all-clients-exited, and simulation-duration overrun also fail the run: `sim.step()` errors are converted into violations, and each iteration runs under `catch_unwind`.

Unit tests under `src/invariants/tests.rs`, `src/oracle.rs`, and `src/liveness.rs` exercise each check with synthetic snapshots, `src/entry_history/entry_history_test.rs` the log id record, and `src/store.rs` the storage model. Scenario tests in `src/scenarios.rs` and `src/scenarios/` replay fixed event sequences that arm known bugs. `src/scenarios/snapshot_install_crash_test.rs` stops a follower inside `install_snapshot()`, before or after its state machine takes the snapshot, crashes it there with or without a power loss, and requires it to recover every acknowledged write; `StateMachine::stop_at()` arms such a stop. `make test-turmoil` runs all of them (`cargo test --lib`) with each membership type, and both CI detsim jobs run them.

## State Access via RaftMetrics

The fuzzer reads node state through `Raft::metrics()`, the existing watch channel that `RaftCore` updates on every state change. Two fields were added to `RaftMetrics` to support invariant checking:

* **`committed: Option<LogId>`** — the last log ID this node knows to be committed.
* **`log_id_list: LogIdList`** (behind the `metrics-logids` feature flag) — per-leader log ID tracking, enabling per-index log entry lookup for log consistency verification.

These are synchronous, non-blocking reads (just cloning the latest watched value), making them safe for high-frequency use in the simulation loop.

## Determinism

Bit-for-bit reproducibility requires closing every entropy source; each one below was found by diffing normalized traces of identical runs:

1. **Election timeout RNG**: the TypeConfig wraps its runtime in `openraft_rt::deterministic_rng::DeterministicRng`, which replaces `thread_rng()` with task-local, seed-derived `SmallRng` instances. Each host is seeded from the iteration seed.
2. **tokio watch wake order**: `tokio::sync::watch` distributes waiters over 8 internal `Notify` instances chosen by tokio's OS-entropy-seeded RNG, so two tasks waiting on the same channel (e.g. two replication streams on `io_submitted_rx`) wake in random relative order. Turmoil 0.7 seeds every host runtime from the simulation seed via tokio's `Builder::rng_seed` (a `tokio_unstable` API — hence the mandatory cfg).
3. **Future selection**: OpenRaft uses `AsyncRuntime::select2`, `select3`, and `select4` to poll futures in argument order. Biased polling gives ready futures deterministic priority.
4. **RPC timeouts**: the network layer bounds every RPC by `RPCOption::soft_ttl()`. Turmoil TCP does not retransmit, so a partition can eat an in-flight response while the connection stays open; without the deadline the replication stream wedges forever, past the point where the network heals.
5. **Committed-state focus**: log-consistency invariants only compare entries both sides have committed; uncommitted entries legitimately diverge during leader transitions.
6. **TCP capacity**: `.tcp_capacity(65536)` absorbs connection bursts under chaos ("server socket buffer full" panics otherwise).

Verify determinism with two identical runs:

```bash
FUZZ_DEBUG_OPS=1 ./target/release/fuzz --reproduce 100 --max-steps 15000 > a.log 2>/dev/null
FUZZ_DEBUG_OPS=1 ./target/release/fuzz --reproduce 100 --max-steps 15000 > b.log 2>/dev/null
cmp a.log b.log
```

This holds down to full `RUST_LOG=openraft=debug` traces (identical after masking wall-clock timestamps).

## Detecting and Reproducing Violations

On a violation the fuzzer prints the failing config, per-node state dump, and the exact reproduce command, then exits 1:

```text
=== FAILED at iteration 54 (seed: 3053) ===
...
Violations:
  - Step 12400: CommittedNotOnQuorum { leader: 1, index: 54, voters: [1, 2, 3, 4, 5, 6], matching: [1, 4, 5] }

REPRODUCE WITH:
  cargo run --bin fuzz -- --reproduce 3053 --max-steps 30000
```

Because iterations are fully deterministic and per-iteration RNG state is reset, an in-sweep failure replays identically in a fresh process with `--reproduce <seed>`.

### Validation against known bugs

The harness was validated by re-introducing a fixed bug and confirming detection: reverting the fix for [#1802](https://github.com/databendlabs/openraft/issues/1802) (`VecProgress` losing its sorted-prefix invariant, committing without a real quorum) is caught within ~50 iterations by `CommittedNotOnQuorum`, reproduces exactly, and disappears when the fix is restored. See `ISSUES.md` for bug classes not yet covered.

The read paths of `--reads mixed` were checked the same way, on seeds 5000–5999 with `--max-steps 10000 --storage lossy`. A follower read that returns before the follower applies the read log id fails 676 of the 1,000 seeds. A lease that lasts 100 times `leader_lease`, so that a deposed leader keeps serving lease reads, fails 17 of them: a stale lease read needs a deposed leader that still believes it leads while its successor acknowledges writes, and few seeds produce one. With `--reads index`, neither bug fails any of 100 seeds.

A drift as large as ±90% (`--clock-drift 900000`) made no read stale in seeds 5000–5999, although a leader whose clock runs slow keeps its lease longer than its followers wait. In 100 of those seeds, 22 lease reads went to a deposed leader that still reported itself leader, and its lease had run out for 21 of them. The fuzzer rarely isolates a slow-clocked leader while its successor acknowledges writes, so it cannot show that `LeaseRead` depends on bounded drift.

## Running the Fuzzer

```bash
cd tests-turmoil            # required: picks up .cargo/config.toml
cargo run --release --bin fuzz -- --seed 500 --iterations 20 --max-steps 50000
```

Build with `--features threshold-membership` to run the cluster with `ThresholdMembership` instead of the default `Membership`.
Every membership change then also picks a random write size, and some changes set only that size. The read size is derived automatically.
`make detsim-threshold` runs this mode.

| Argument       | Default        | Description                                                        |
|----------------|----------------|--------------------------------------------------------------------|
| `--seed`, `-s` | random         | Base seed; iteration `k` uses `seed + k`, which derives all params |
| `--reproduce`  | —              | Run exactly one iteration with this seed                           |
| `--iterations` | 100 (0=∞)      | Number of iterations; stops at the first failure                   |
| `--max-steps`  | 100000         | Safety-phase length in ticks; liveness phases run after            |
| `--crash-file` | —              | Where to write crash info                                          |
| `--storage`    | `durable`      | Storage faults: drawn from each seed (`seeded`), none (`durable`, as before they existed), or always lossy (`lossy`, what CI and `make detsim` run) |
| `--clock-drift` | 0             | Run each node's clock up to this many parts per million fast or slow (CI and `make detsim` pass 200); see [Chaos and operations](#chaos-and-operations) |
| `--one-way-cuts` | off          | Also cut links in one direction, as CI and `make detsim` do; see [Chaos and operations](#chaos-and-operations) |
| `--reads`      | `index`        | Read paths: `ReadIndex` on the leader only (`index`, as before the others existed), or also `LeaseRead` and follower reads, sent to any node that reports itself leader (`mixed`, what CI and `make detsim` run); see [Read paths](#read-paths) |

Environment variables:

- `RUST_LOG` — tracing filter for openraft internals (default `openraft=error,warn`, written to stderr). `RUST_LOG=openraft=debug` gives full traces for determinism diffing.
- `FUZZ_DEBUG_OPS=1` — print one line per client op outcome (`DBG ack/wfail/read/rfail`) for trace comparison.
