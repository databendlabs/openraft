## Getting Started

### How to initialize a cluster?

The simplest and most appropriate way to initialize a cluster is to call
`Raft::initialize()` on **exactly one node**. The other nodes should remain
empty and wait for the initialized node to replicate logs to them.

Assuming there are three nodes `n1, n2, n3`, there are two approaches:

1. **Single-step method**:
   Call `Raft::initialize()` on one node (e.g., `n1`) with the configuration of
   all three nodes: `n1.initialize(btreeset! {1,2,3})`.
   The initialized node will then replicate the membership to the other nodes.

2. **Incremental method**:
   First, call `Raft::initialize()` on `n1` with configuration containing only `n1`
   itself: `n1.initialize(btreeset! {1})`.
   Subsequently use `Raft::change_membership()` on `n1` to add `n2` and `n3`
   into the cluster.

The incremental method provides flexibility to start with a single-node
cluster for testing and expand it later for production.


### Are there any issues with running a single node service?

Not at all.

Running a cluster with just one node is a standard approach for testing or as an initial step in setting up a cluster.

A single node functions exactly the same as cluster mode.
It will consistently maintain the `Leader` status and never transition to `Candidate` or `Follower` states.


### Can I call `initialize()` on multiple nodes?

Calling `initialize()` on multiple nodes with **identical configuration** is
acceptable and will not cause consistency issues — the Raft voting protocol
ensures that only one leader will be elected.

However, calling `initialize()` with **different configurations** on different
nodes may lead to a split-brain condition and must be avoided.


## Core Concepts

### What are the differences between Openraft and standard Raft?

These are protocol-level departures from the Raft paper. API conveniences
(extensible type config, split storage, manual triggers, lifecycle callbacks,
etc.) are covered elsewhere.


#### Election and `Vote`

- **`Vote` unifies `term` and `voted_for`.** Standard Raft tracks `currentTerm`
  and `votedFor` separately. Openraft combines them into a single
  partially-ordered [`Vote`][] value that drives every election and replication
  decision: a node grants a request iff the incoming `Vote` is greater than or
  equal to the last `Vote` it has seen. See [`Vote`][`Vote doc`].

- **Advanced-mode leader-id (default): multiple leaders per term.** Standard
  Raft elects at most one leader per term. Openraft's default leader-id is
  `(term, node_id)` and totally ordered, so multiple candidates may be granted
  in the same term — the last one wins. This minimizes election conflicts at
  the cost of embedding `node_id` in every [`LogId`][]. A standard-mode
  leader-id is available if the extra bytes matter. See [`leader_id`][].


#### Leader is not tied to voter role

Standard Raft requires the leader to be a voter in the current configuration.
In Openraft, leadership is determined solely by a committed [`Vote`][] —
Paxos-style — so a leader may be a learner or even a node outside the
membership. Voter/learner status only affects quorum counting, never the right
to lead.

This generalization rolls out in phases:

- **Phase A — supported.** A committed membership change demotes the leader to
  a learner or removes it from the membership entirely. The leader keeps
  replicating and committing until it steps down, and does not count itself in
  any quorum while non-voting. It also replicates the `membership-is-committed`
  message before stepping down, so the new configuration can operate without
  re-committing the membership log. See `RaftCore::current_leader` in
  `openraft/src/core/raft_core.rs`.

- **Phase B — not yet implemented.** A node that was never in the membership
  becomes a leader. This completes the generalization and is tracked on the
  roadmap.


#### Membership change

- **Extended joint consensus.** Standard Raft alternates uniform and two-config
  joint memberships (`c1 → c1c2 → c2`). Openraft's extended algorithm accepts
  arbitrary joint configs and reversion (`c1 → c1c2c3 → c3c4 → c4`, or
  `c1c2c3 → c1`), as long as the **old-new-intersect** constraint holds between
  adjacent memberships. See [`extended membership`][].

- **Single-step change.** [`Raft::change_membership()`][] writes its target in
  one log entry when Openraft can prove that every old quorum intersects every
  new quorum, such as when it adds or removes one voter. Otherwise it goes
  through joint consensus. [`Raft::append_membership()`][] writes the caller's
  exact membership as one log entry, when a voter set of the old membership and
  a voter set of the new one have intersecting majorities. Both enforce
  the corrected single-server rule, which requires the leader to commit a log
  entry of its own term before it appends a configuration entry. See
  [`extended membership`][].

- **`change_membership` is concurrency-safe.** Parallel calls may interleave
  and leave the cluster in a valid joint state. This is by design — it
  simplifies leader-crash recovery and lets the leader pivot if a target node
  becomes unreliable mid-transition.

  A membership log entry also takes effect the moment it appears in the log,
  not when it commits (the **use-at-once** constraint in
  [`extended membership`][]). This is what lets a leader keep serving after it
  has been demoted or removed by an uncommitted membership change.


#### Log and state

- **Committed log id is persisted.** Openraft lets the log storage persist the
  committed log id via [`RaftLogStorage::save_committed()`][]. On startup,
  previously-committed entries can be re-applied to the state machine without
  a fresh commit round. Standard Raft does not persist commit progress.

- **Restarted leaders can campaign immediately.** With
  [`Config::enable_leader_restore`][] enabled, the default, an eligible former leader
  starts a higher-term election at startup. It still needs election quorum
  approval and follows leader-lease checks. Standard Raft restarts as a
  follower and waits for its normal election timeout.


#### Read

- **`ReadIndex` without the blank-log round-trip.** Standard Raft requires the
  leader to commit a blank log entry at the start of its term before serving
  linearizable reads. Openraft uses the term's initial blank log id as
  `read_log_id` directly, skipping the extra round-trip. See
  [`Linearizable Read`][].

- **Lease-based linearizable read.** In addition to `ReadIndex`, Openraft
  offers [`ReadPolicy::LeaseRead`][], which confirms leadership via lease
  instead of a quorum heartbeat. See [`leader lease`][].

- **Linearizable follower read.** A follower may obtain `read_log_id` from the
  leader via application RPC, wait for its local state machine to catch up,
  then read locally — distributing read load without losing linearizability.
  See [`Linearizable Read`][].


[`Vote`]: `crate::vote::Vote`
[`Vote doc`]: `crate::docs::data::vote`
[`LogId`]: `crate::LogId`
[`leader_id`]: `crate::docs::data::leader_id`
[`extended membership`]: `crate::docs::data::extended_membership`
[`Raft::change_membership()`]: `crate::Raft::change_membership`
[`Raft::append_membership()`]: `crate::Raft::append_membership`
[`leader lease`]: `crate::docs::protocol::replication::leader_lease`
[`Linearizable Read`]: `crate::docs::protocol::read`
[`RaftLogStorage::save_committed()`]: `crate::storage::RaftLogStorage::save_committed`
[`ReadPolicy::LeaseRead`]: `crate::raft::ReadPolicy::LeaseRead`
[`Config::enable_leader_restore`]: `field@crate::Config::enable_leader_restore`


### Why is log id a tuple of `(term, node_id, log_index)`?

In standard Raft log id is `(term, log_index)`, in Openraft he log id `(term,
node_id, log_index)` is used to minimize the chance of election conflicts.
This way in every term there could be more than one leader elected, and the last one is valid.
See: [`leader-id`](`crate::docs::data::leader_id`) for details.

[`leader-id`]: `crate::docs::data::leader_id`


## Configuration & Tuning

### How do leader elections get triggered?

**Question**: When a leader node fails or is terminated, how do followers detect this and start a new election?

**Answer**: A follower starts an election once it has received nothing from the leader for the leader lease plus its election timeout. The lease lasts [`Config::election_timeout_max`][]. The election timeout is a random value from [`Config::election_timeout_min`][] up to `election_timeout_max`. So the follower waits from `election_timeout_min + election_timeout_max` up to `2 × election_timeout_max` after the leader's last message: from 450 up to 600 ms with the defaults.

**How it works**:

1. **Heartbeat mechanism**: The leader periodically sends `AppendEntries` messages (heartbeats) to all followers and learners at intervals defined by [`Config::heartbeat_interval`][].

2. **Leader lease**: Each `AppendEntries` or `InstallSnapshot` request from the leader renews the follower's lease of that leader for `election_timeout_max`. Until the lease expires, the follower starts no election and rejects vote requests from other candidates, except for a leadership transfer that the leader authorized.

3. **Election timeout**: After the lease expires, the follower waits its election timeout before it campaigns. Each Pre-Vote round and each election samples a new election timeout, so that followers rarely campaign at the same moment. When a peer answered this node's previous vote or Pre-Vote request with a greater last log id, the next wait grows by `2 × election_timeout_max`, because a node with a shorter log cannot win.

4. **Entering candidate state**: When the wait has passed, the follower transitions to the `Candidate` state and begins a new election by requesting votes from other nodes. With [`Config::enable_pre_vote`][] on, it first runs a Pre-Vote round, which changes neither its term nor its vote, and becomes a candidate only after a quorum would grant its vote. A Pre-Vote round that gets no quorum, and an election that the node does not win, are retried after another election timeout.

5. **Required configuration**: Automatic elections need only [`Config::enable_elect`][] = `true` on the node that campaigns, and a membership that lets this node campaign, as the default membership lets every voter. The election timer runs on its own: [`Config::enable_tick`][] and [`Config::enable_heartbeat`][] do not gate it for any role, a candidate's retry included. Those two switches control the heartbeats that a leader sends. With either off, an idle leader stops renewing its followers' leases, and the followers campaign once the wait above has passed.

**Common issues**:

- **Elections not triggering**: If followers never enter candidate state after the leader fails:
  - Verify `enable_elect = true` in your configuration
  - With `enable_pre_vote` on, a node becomes a candidate only after a quorum would grant its vote. Until then it repeats Pre-Vote rounds without raising its term, for example while it cannot reach a quorum, or while too many peers hold a greater log than its own
  - Ensure at least a quorum of nodes are online and can communicate
  - Check that network connectivity allows nodes to reach each other
  - Confirm the election timeout is properly configured (typically `election_timeout_min` should be at least 3× `heartbeat_interval`)

- **Environmental differences**: Elections may work in some environments (e.g., Docker) but not others (e.g., local tests) due to:
  - Network configuration differences
  - Insufficient nodes running (need a quorum: majority of nodes must be online)
  - System clock issues or timing differences

**Timing recommendations**:

Follow the Raft timing inequality: `heartbeat_interval ≪ election_timeout ≪ MTBF` (mean time between failures)

A typical configuration:
```rust,ignore
Config {
    heartbeat_interval: 100,           // milliseconds
    election_timeout_min: 300,         // 3× heartbeat_interval
    election_timeout_max: 600,         // 2× election_timeout_min
    enable_tick: true,
    enable_heartbeat: true,
    enable_elect: true,
    ..Default::default()
}
```

[`Config::heartbeat_interval`]: `crate::config::Config::heartbeat_interval`
[`Config::election_timeout_min`]: `crate::config::Config::election_timeout_min`
[`Config::election_timeout_max`]: `crate::config::Config::election_timeout_max`
[`Config::enable_tick`]: `crate::config::Config::enable_tick`
[`Config::enable_elect`]: `crate::config::Config::enable_elect`
[`Config::enable_heartbeat`]: `crate::config::Config::enable_heartbeat`
[`Config::enable_pre_vote`]: `crate::config::Config::enable_pre_vote`


### How to customize snapshot-building policy?

OpenRaft provides a default snapshot building policy that triggers snapshots
when the log count exceeds a threshold. Configure this via [`Config::snapshot_policy`]
set to [`SnapshotPolicy::LogsSinceLast(n)`][`SnapshotPolicy::LogsSinceLast`].

To customize snapshot behavior:

- **Disable automatic snapshots**: Set [`Config::snapshot_policy`] to [`SnapshotPolicy::Never`]
- **Manual snapshot triggers**: Use [`Raft::trigger().snapshot()`][`Trigger::snapshot`] to build snapshots on demand

This allows full control over when snapshots are created based on your application's specific requirements.

[`Config::snapshot_policy`]: `crate::config::Config::snapshot_policy`
[`SnapshotPolicy::LogsSinceLast`]: `crate::config::SnapshotPolicy::LogsSinceLast`
[`SnapshotPolicy::Never`]: `crate::config::SnapshotPolicy::Never`
[`Trigger::snapshot`]: `crate::raft::trigger::Trigger::snapshot`


### Frequent leader elections and timeouts

**Symptom**: Logs show repeated leader elections, or [`RaftMetrics::current_leader`][] changes frequently

**Cause**: [`Config::election_timeout_min`][] is too small for your storage or network latency.
If [`RaftLogStorage::append`][] takes longer than the election timeout, heartbeats time out and
trigger elections.

**Solution**: Increase both [`Config::election_timeout_min`][] and [`Config::election_timeout_max`][].
Ensure `heartbeat_interval < election_timeout_min / 2` and that election timeout is at least
10× your typical [`RaftLogStorage::append`][] latency.

[`RaftMetrics::current_leader`]: `crate::metrics::RaftMetrics::current_leader`
[`Config::election_timeout_min`]: `crate::config::Config::election_timeout_min`
[`Config::election_timeout_max`]: `crate::config::Config::election_timeout_max`
[`RaftLogStorage::append`]: `crate::storage::RaftLogStorage::append`


### Slow replication performance with RocksDB or disk storage

**Symptom**: Write throughput is much lower than expected when using disk-based [`RaftLogStorage`][]

**Cause**: Synchronous writes to disk block the Raft thread. Additionally, HTTP client connection
pooling (in libraries like `reqwest`) can add 40ms+ latency spikes.

**Solution**:
- Use non-blocking I/O in your [`RaftLogStorage::append`][] implementation
- Consider batching writes in your storage layer
- For network layer, prefer WebSocket or connection pooling that doesn't introduce latency
- With RocksDB: disable `sync` on writes if you can tolerate some data loss on crash

[`RaftLogStorage`]: `crate::storage::RaftLogStorage`
[`RaftLogStorage::append`]: `crate::storage::RaftLogStorage::append`


### Can I use a custom serialization format like bitcode instead of serde?

Yes. OpenRaft uses abstract types via [`RaftTypeConfig`][], so you can use any
serialization format — bitcode, bincode, flatbuffers, or anything else — without
changes to OpenRaft itself.

**How it works**:

OpenRaft does not dictate how data is serialized on the wire or in storage. The
associated types on [`RaftTypeConfig`][] — [`D`][`RaftTypeConfig::D`],
[`R`][`RaftTypeConfig::R`], [`NodeId`][`RaftTypeConfig::NodeId`],
[`Node`][`RaftTypeConfig::Node`], [`LeaderId`][`RaftTypeConfig::LeaderId`],
[`Vote`][`RaftTypeConfig::Vote`], and [`Entry`][`RaftTypeConfig::Entry`] — require
trait bounds like `Debug`, `Clone`, and `Send`. They require no serialization
trait unless OpenRaft's `serde` feature is enabled, as described below.
Serialization is your responsibility.

**Steps**:

1. Define your own types that derive your serialization framework's traits
   (e.g., bitcode's `Encode`/`Decode`).

2. Assign them to the [`RaftTypeConfig`][] associated types.

3. In your [`RaftNetworkV2`][] implementation, serialize and deserialize
   request/response types using your chosen format. The network layer is fully
   under your control.

**The `serde` feature**:

Enabling OpenRaft's `serde` feature has two effects:

- It derives `serde::Serialize` and `serde::Deserialize` for the built-in types,
  such as [`Vote`][] and [`AppendEntriesRequest`][].
- It adds `serde::Serialize + for<'de> serde::Deserialize<'de>` to the bounds of
  the associated types listed above, and of others such as `Term`, `Membership`,
  and `Payload`, through [`OptionalSerde`][]. Each custom type you assign to
  them must then implement both traits, or your type config fails to compile.

These bounds do not choose your format: you can still store and send data with
bitcode or any other format. If your custom types do not implement serde's
traits, keep the `serde` feature disabled. Cargo enables a feature for the whole
build when any crate in the dependency graph requests it, and OpenRaft's
`compat` feature also enables `serde`.

[`RaftTypeConfig`]: `crate::RaftTypeConfig`
[`RaftTypeConfig::D`]: `crate::RaftTypeConfig::D`
[`RaftTypeConfig::R`]: `crate::RaftTypeConfig::R`
[`RaftTypeConfig::NodeId`]: `crate::RaftTypeConfig::NodeId`
[`RaftTypeConfig::Node`]: `crate::RaftTypeConfig::Node`
[`RaftTypeConfig::LeaderId`]: `crate::RaftTypeConfig::LeaderId`
[`RaftTypeConfig::Vote`]: `crate::RaftTypeConfig::Vote`
[`RaftTypeConfig::Entry`]: `crate::RaftTypeConfig::Entry`
[`RaftNetworkV2`]: `crate::network::RaftNetworkV2`
[`Vote`]: `crate::vote::Vote`
[`AppendEntriesRequest`]: `crate::raft::AppendEntriesRequest`
[`OptionalSerde`]: `crate::OptionalSerde`


### How do I use a quorum rule other than a majority?

Select a membership from the [`openraft-membership`][] crate in your type
config. [`RaftTypeConfig::Membership`][] decides the read quorums that elect a
leader and the write quorums that commit an entry, and
[`RaftTypeConfig::MembershipEdit`][] decides how [`Raft::change_membership()`][]
describes a change. Both default to a majority: [`Membership`][] and
[`ChangeMembers`][].

The crate provides five memberships, each with its own change type:

| Membership | Change | A config sets |
|---|---|---|
| [`ThresholdMembership`][] | `ThresholdChange` | the voters and a write size; the read size is derived |
| [`WeightedMembership`][] | `WeightedChange` | a weight for each voter and a write weight |
| [`HierarchicalMembership`][] | `HierarchicalChange` | a tree of voter groups, such as zones, with a write size for each |
| [`GridMembership`][] | `GridChange` | a rectangular grid: a full row elects, a voter of each row commits |
| [`ExplicitMembership`][] | `ExplicitChange` | the minimal read quorums and the minimal write quorums |

Every membership makes each read quorum share a voter with each write quorum,
so a new leader holds every committed entry. Its [guide][`membership docs`]
compares them and explains when to pick each one.

**Steps**:

1. Add `openraft-membership` to your dependencies, with the same version as
   `openraft`. Keep its default `serde` feature on whenever `openraft/serde` is
   on anywhere in the build.

2. Select the membership and its change type:

   ```rust,ignore
   openraft::declare_raft_types!(
       pub TypeConfig:
           D = Request,
           R = Response,
           Membership = openraft_membership::WeightedMembership<u64, BasicNode>,
           MembershipEdit = openraft_membership::WeightedChange<Self::NodeId, Self::Node>,
   );
   ```

3. Build the first membership with its `new()` and pass it to
   [`Raft::initialize()`][]. A `BTreeMap` of nodes also converts into each
   membership and makes every node a voter, but the quorums differ: a majority
   write quorum for the threshold, weighted and hierarchical memberships, the
   most square grid for the grid membership, and every voter for the explicit
   membership:

   ```rust,ignore
   // Voter 1 weighs 2 of the total 5; a commit needs weight 3.
   let weights = BTreeMap::from([(1, 2), (2, 1), (3, 1), (4, 1)]);
   let membership = WeightedMembership::new(weights, 3, nodes)?;
   raft.initialize(membership).await?;
   ```

4. Change it with a value of the change type. OpenRaft writes the change in
   one log entry when it proves that every old read quorum intersects every
   new write quorum, and every old write quorum intersects every new read
   quorum. Otherwise it first writes a joint configuration:

   ```rust,ignore
   let change = WeightedChange::weights(BTreeMap::from([(1, 1), (2, 1), (3, 1), (4, 1)]));
   raft.change_membership(change, false).await?;
   ```

[`Raft::add_learner()`][] works unchanged with every provided membership:
its change type implements [`RaftMembershipEditOps`][], the optional
constructors for standard membership operations.
Custom edits implement this trait to reuse learner submission and catch-up
waiting, without implementing a conversion from the full `ChangeMembers`
operation set. Edits without it still support `change_membership()`.

The [`raft-kv-memstore-weighted-membership`][] example runs these steps over
HTTP with a `WeightedMembership`. Its `/init` and `/change-membership` routes
build the membership and the change from the weights in a JSON body, because
the membership routes of the other examples take only a set of voter IDs.

The weighted, hierarchical, grid and explicit memberships can also give a node
a role other than its default, for example a voter that votes and stores logs
but never starts an election. Set it with the membership's `with_roles()`, or
with `with_roles()` on a change.

To write a rule of your own, implement [`RaftMembership`][] and
[`RaftMembershipEdit`][]. The [weighted guide][`weighted membership`] walks
through how its types implement them.

[`openraft-membership`]: https://docs.rs/openraft-membership/latest/openraft_membership/
[`raft-kv-memstore-weighted-membership`]: https://github.com/databendlabs/openraft/tree/main/examples/raft-kv-memstore-weighted-membership
[`membership docs`]: https://docs.rs/openraft-membership/latest/openraft_membership/docs/index.html
[`weighted membership`]: https://docs.rs/openraft-membership/latest/openraft_membership/docs/weighted/index.html
[`ThresholdMembership`]: https://docs.rs/openraft-membership/latest/openraft_membership/docs/threshold/index.html
[`WeightedMembership`]: https://docs.rs/openraft-membership/latest/openraft_membership/docs/weighted/index.html
[`HierarchicalMembership`]: https://docs.rs/openraft-membership/latest/openraft_membership/docs/hierarchical/index.html
[`GridMembership`]: https://docs.rs/openraft-membership/latest/openraft_membership/docs/grid/index.html
[`ExplicitMembership`]: https://docs.rs/openraft-membership/latest/openraft_membership/docs/explicit/index.html
[`RaftTypeConfig::Membership`]: `crate::RaftTypeConfig::Membership`
[`RaftTypeConfig::MembershipEdit`]: `crate::RaftTypeConfig::MembershipEdit`
[`Membership`]: `crate::Membership`
[`ChangeMembers`]: `crate::impls::ChangeMembers`
[`RaftMembership`]: `crate::membership::RaftMembership`
[`RaftMembershipEdit`]: `crate::membership::RaftMembershipEdit`
[`RaftMembershipEditOps`]: `crate::membership::RaftMembershipEditOps`
[`Raft::initialize()`]: `crate::Raft::initialize`
[`Raft::change_membership()`]: `crate::Raft::change_membership`
[`Raft::add_learner()`]: `crate::Raft::add_learner`


## Storage

### Does the state machine need to be persisted to disk?

**Question**: Should I persist the state machine to disk, or just rely on snapshots and log replay?

**Answer**: Either works, but they recover different states on restart.

- **Persistent state machine**: before sending an entry's response, durably store the entry's effects and the applied log id, as [`RaftStateMachine::apply()`][] requires. A restart then recovers every acknowledged entry, without [`RaftLogStorage::save_committed()`][].
- **Transient state machine**: keep the state in memory and persist only snapshots. This avoids persisting both the full state machine and its snapshot representation. It requires:
  - [`RaftSnapshotBuilder::build_snapshot()`][] to make each snapshot durable, and select it as the one [`RaftStateMachine::get_current_snapshot()`][] returns, before it returns, because Openraft may then purge the logs that the snapshot covers;
  - the log store to keep every log after the last snapshot durable, as [`RaftLogStorage::append()`][] requires.

A snapshot holds a durable prefix of the applied logs, up to its `last_log_id`. It is not the latest committed state: entries applied after it exist only in memory and in the log. On startup, [`StorageHelper::get_initial_state()`][] installs the snapshot into a transient state machine, then re-applies logs from the snapshot's `last_log_id` up to the committed log id that [`RaftLogStorage::read_committed()`][] returns. When the log store keeps the default `save_committed()` and `read_committed()`, `read_committed()` returns `None`, so startup re-applies no log, and the state machine restarts at the snapshot, behind every entry it acknowledged after the snapshot. It catches up only after this node learns the cluster commit from the leader.

For example, a transient state machine has a durable snapshot through index 10, applies and acknowledges entry 11, keeps entry 11 in its durable log, and restarts:

- Without `save_committed()`, the state machine recovers to 10. Entry 11 is applied again only after this node learns that it is committed.
- With a durable committed marker at 11, saved by `save_committed()`, startup re-applies entry 11 before [`Raft::new()`][] returns, so the state machine recovers to 11. [`RaftLogStorage::save_committed()`][] describes when a marker is durable, and what a best-effort marker recovers.

A linearizable read through [`Raft::ensure_linearizable()`][] waits until the state machine applies the entries it needs, so it does not see the lag. A local read without such a barrier can return a state older than one returned before the restart. To serve such reads, save a durable committed marker, or await [`Raft::wait_for_recovery()`][] once before serving them; that method describes the case it does not cover.

[`RaftStateMachine::apply()`]: `crate::storage::RaftStateMachine::apply`
[`RaftStateMachine::get_current_snapshot()`]: `crate::storage::RaftStateMachine::get_current_snapshot`
[`RaftSnapshotBuilder::build_snapshot()`]: `crate::storage::RaftSnapshotBuilder::build_snapshot`
[`RaftLogStorage::append()`]: `crate::storage::RaftLogStorage::append`
[`RaftLogStorage::save_committed()`]: `crate::storage::RaftLogStorage::save_committed`
[`RaftLogStorage::read_committed()`]: `crate::storage::RaftLogStorage::read_committed`
[`StorageHelper::get_initial_state()`]: `crate::storage::StorageHelper::get_initial_state`
[`Raft::new()`]: `crate::Raft::new`
[`Raft::ensure_linearizable()`]: `crate::Raft::ensure_linearizable`
[`Raft::wait_for_recovery()`]: `crate::Raft::wait_for_recovery`


### How does Openraft handle snapshot building and transfer?

Openraft calls [`RaftStateMachine::get_snapshot_builder`][] to create snapshots. The builder runs
concurrently with [`RaftStateMachine::apply`][], so your implementation must handle concurrent access
to the state machine data.

The leader sends a follower a snapshot instead of log entries when the entries it needs are
already purged from the leader's log; see [snapshot replication][]. When snapshots are built
depends only on [`Config::snapshot_policy`][]. [`Config::replication_lag_threshold`][] does not
affect either: it sets how far behind a learner may be when a blocking [`Raft::add_learner`][]
returns.

For large snapshots that timeout during transfer, increase [`Config::install_snapshot_timeout`][].
The snapshot is sent in chunks of [`Config::snapshot_max_chunk_size`][] bytes.

[`RaftStateMachine::get_snapshot_builder`]: `crate::storage::RaftStateMachine::get_snapshot_builder`
[`RaftStateMachine::apply`]: `crate::storage::RaftStateMachine::apply`
[snapshot replication]: `crate::docs::protocol::replication::snapshot_replication`
[`Config::snapshot_policy`]: `crate::config::Config::snapshot_policy`
[`Config::replication_lag_threshold`]: `crate::config::Config::replication_lag_threshold`
[`Raft::add_learner`]: `crate::Raft::add_learner`
[`Config::install_snapshot_timeout`]: `crate::config::Config::install_snapshot_timeout`
[`Config::snapshot_max_chunk_size`]: `crate::config::Config::snapshot_max_chunk_size`


### How to synchronize snapshots from leader to followers without rebuilding?

By default, each node builds its own snapshots independently. If you want the leader to build
a snapshot once and distribute it to followers (to save CPU/memory), you can implement this
using [`Raft::with_state_machine`][] and custom state machine methods.

**Why this isn't part of the core protocol:**

The Raft protocol only sends snapshots when a follower is missing logs (after log compaction).
In this case, the snapshot is always newer than the follower's state, so there's no need to
"save without installing". The edge case of receiving an old snapshot (e.g., delayed network
message) should simply be ignored.

**Key insight: Your state machine, your methods**

The [`RaftStateMachine`][] trait defines the minimum interface Openraft needs. Your
implementation can (and should) include additional methods for application-specific operations.

**Implementation approach:**

1. **Add custom methods to your state machine:**

```rust,ignore
use std::io;
use openraft::storage::RaftStateMachine;

pub struct MyStateMachine {
    // Your data
}

impl MyStateMachine {
    /// Custom method: force save snapshot without version checks
    /// This is YOUR method, not part of the RaftStateMachine trait
    pub async fn force_save_snapshot(&mut self, data: Vec<u8>) -> Result<(), io::Error> {
        // Your custom save logic - you control the rules
        self.snapshot_store.write(&data).await
    }
}

impl RaftStateMachine<TypeConfig> for MyStateMachine {
    // Standard trait methods...
}
```

2. **Use [`Raft::with_state_machine`][] to call your custom methods:**

```rust,ignore
// On follower: receive and save snapshot from leader
let snapshot_data = receive_snapshot_from_leader().await?;

raft.with_state_machine(|sm: &mut MyStateMachine| {
    Box::pin(async move {
        // Call YOUR custom method
        sm.force_save_snapshot(snapshot_data).await
    })
}).await??;
```

**Example: Custom snapshot distribution:**

[`Trigger::snapshot`][] returns `Ok(())` once the build request is queued. It does not wait for
the build or return the snapshot. The leader below requests a build, waits with a deadline until
[`RaftMetrics::snapshot`][] shows a snapshot that includes the entries it has applied, then
fetches that snapshot with [`Raft::get_snapshot`][] and checks it before sending it:

```rust,no_run
use std::error::Error;
use std::time::Duration;
use openraft::Raft;
use openraft::async_runtime::WatchReceiver;
use openraft::metrics::Metric;
# use std::io;
# use std::io::Cursor;
# use futures_util::Stream;
# use openraft::OptionalSend;
# use openraft::RaftSnapshotBuilder;
# use openraft::storage::EntryResponder;
# use openraft::storage::RaftStateMachine;
# use openraft::type_config::alias::LogIdOf;
# use openraft::type_config::alias::SnapshotMetaOf;
# use openraft::type_config::alias::SnapshotOf;
# use openraft::type_config::alias::StoredMembershipOf;
#
# openraft::declare_raft_types!(TypeConfig);
#
# type NodeId = u64;
#
# pub struct MyStateMachine;
#
# impl MyStateMachine {
#     pub async fn force_save_snapshot(&mut self, _data: Vec<u8>) -> Result<(), io::Error> {
#         unimplemented!()
#     }
# }
#
# impl RaftStateMachine<TypeConfig> for MyStateMachine {
#     type SnapshotData = Cursor<Vec<u8>>;
#     type SnapshotBuilder = MySnapshotBuilder;
#
#     async fn applied_state(
#         &mut self,
#     ) -> Result<(Option<LogIdOf<TypeConfig>>, StoredMembershipOf<TypeConfig>), io::Error> {
#         unimplemented!()
#     }
#
#     async fn apply<Strm>(&mut self, _entries: Strm) -> Result<(), io::Error>
#     where Strm: Stream<Item = Result<EntryResponder<TypeConfig>, io::Error>> + Unpin + OptionalSend {
#         unimplemented!()
#     }
#
#     async fn get_snapshot_builder(&mut self) -> Self::SnapshotBuilder {
#         unimplemented!()
#     }
#
#     async fn install_snapshot(
#         &mut self,
#         _meta: &SnapshotMetaOf<TypeConfig>,
#         _snapshot: Self::SnapshotData,
#     ) -> Result<(), io::Error> {
#         unimplemented!()
#     }
#
#     async fn get_current_snapshot(
#         &mut self,
#     ) -> Result<Option<SnapshotOf<TypeConfig, Self::SnapshotData>>, io::Error> {
#         unimplemented!()
#     }
# }
#
# pub struct MySnapshotBuilder;
#
# impl RaftSnapshotBuilder<TypeConfig> for MySnapshotBuilder {
#     type SnapshotData = Cursor<Vec<u8>>;
#
#     async fn build_snapshot(&mut self) -> Result<SnapshotOf<TypeConfig, Self::SnapshotData>, io::Error> {
#         unimplemented!()
#     }
# }
#
# async fn read_snapshot_file(
#     _snapshot: &SnapshotOf<TypeConfig, Cursor<Vec<u8>>>,
# ) -> Result<Vec<u8>, io::Error> {
#     unimplemented!()
# }
#
# async fn send_snapshot_rpc(_target: NodeId, _data: Vec<u8>) -> Result<(), io::Error> {
#     unimplemented!()
# }

// Leader builds and distributes snapshot
async fn distribute_snapshot(
    leader: &Raft<TypeConfig, MyStateMachine>,
    followers: Vec<NodeId>,
) -> Result<(), Box<dyn Error>> {
    // The snapshot must include every entry this leader has applied so far.
    let required = leader.metrics().borrow_watched().last_applied.clone();

    // Request a build. `Ok(())` means only that the request is queued.
    leader.trigger().snapshot().await?;

    // Wait until this node has a snapshot that includes `required`.
    leader
        .wait(Some(Duration::from_secs(60)))
        .ge(Metric::Snapshot(required.clone()), "snapshot includes the applied entries")
        .await?;

    // `get_snapshot()` returns what the state machine's `get_current_snapshot()`
    // returns, so check that it still includes `required` before sending it.
    let Some(snapshot) = leader.get_snapshot().await? else {
        return Err("the state machine returned no snapshot".into());
    };
    if snapshot.meta.last_log_id < required {
        let msg = format!("snapshot ends at {:?}, before {:?}", snapshot.meta.last_log_id, required);
        return Err(msg.into());
    }

    // Send to followers via custom RPC
    for follower_id in followers {
        let snapshot_data = read_snapshot_file(&snapshot).await?;
        send_snapshot_rpc(follower_id, snapshot_data).await?;
    }
    Ok(())
}

// Follower receives and saves snapshot
async fn receive_snapshot(
    follower: &Raft<TypeConfig, MyStateMachine>,
    snapshot_data: Vec<u8>,
) -> Result<(), Box<dyn Error>> {
    follower.with_state_machine(|sm: &mut MyStateMachine| {
        Box::pin(async move {
            sm.force_save_snapshot(snapshot_data).await
        })
    }).await??;
    Ok(())
}
```

The wait times out when no snapshot that includes `required` is built in time. The build can be
slow, or the request can start no build at all. If a build is outstanding when RaftCore handles
the request, no second build starts, and the snapshot of the outstanding build may not include
`required`. The state machine can also decline the request by returning `None` from
[`RaftStateMachine::try_create_snapshot_builder`][], which Openraft calls with `force = false`.
To retry, call `distribute_snapshot()` again, which sends a new request.

**Note:** This optimization is application-specific. The core Raft protocol handles snapshot
transfer automatically when needed for log replication.

[`Raft::with_state_machine`]: `crate::Raft::with_state_machine`
[`RaftStateMachine`]: `crate::storage::RaftStateMachine`
[`Trigger::snapshot`]: `crate::raft::trigger::Trigger::snapshot`
[`RaftMetrics::snapshot`]: `crate::RaftMetrics::snapshot`
[`Raft::get_snapshot`]: `crate::Raft::get_snapshot`
[`RaftStateMachine::try_create_snapshot_builder`]: `crate::storage::RaftStateMachine::try_create_snapshot_builder`


## Monitoring & Observability

### How to get notified when the server state changes?

To monitor the state of a Raft node,
it's recommended to subscribe to updates in the [`RaftMetrics`][]
by calling [`Raft::metrics()`][].
It returns a watch receiver of the runtime;
import the [`WatchReceiver`][] trait to call its methods.

[`WatchReceiver::borrow_and_update()`][] returns the latest metrics and marks them as seen,
so that the following `changed()` waits for a newer value.
Its guard can hold a read lock that blocks Raft from publishing new metrics:
copy or clone the needed fields into locals,
so that the guard is released before calling application code or `.await`.

The following code snippet provides an example of how to wait for changes in `RaftMetrics` until a leader is elected:

```ignore
use openraft::async_runtime::WatchReceiver;

let mut rx = raft.metrics();
loop {
    let current_leader = rx.borrow_and_update().current_leader.clone();
    if let Some(l) = current_leader {
        return Ok(Some(l));
    }

    rx.changed().await?;
}
```

The second example calls a function once when the current node becomes the leader.
Every metrics update wakes `changed()`, such as a new log entry, a heartbeat, or a membership change,
so a loop that calls the function whenever the state is `Leader` calls it on every update while this node leads.
This loop keeps the leader ID that the previous pass saw this node leading under,
and calls the function only for a leader ID that the previous pass did not show:

```ignore
use openraft::ServerState;
use openraft::async_runtime::WatchReceiver;
use openraft::vote::RaftLeaderId;
// Needed where the vote type is generic, such as `C::Vote`.
use openraft::vote::RaftVote;

let mut rx = raft.metrics();

// The leader ID that the previous pass saw this node leading under, if any.
let mut prev_leading = None;
loop {
    let leading = {
        let m = rx.borrow_and_update();
        let leads = m.state == ServerState::Leader
            && m.vote.is_committed()
            && m.vote.leader_id().node_id() == &m.id;
        leads.then(|| m.vote.leader_id().clone())
    };

    if leading.is_some() && leading != prev_leading {
        app_init_leader();
    }
    prev_leading = leading;

    rx.changed().await?;
}
```

The loop follows these rules:

- **Leadership**: the metrics show this node leading when `state` is `Leader`
  and `vote` is committed and names this node.
  `vote` is the vote that storage has flushed, which can lag behind `state`,
  so the loop waits until storage has flushed the committed vote.
- **Initial metrics**: the first pass reads the current metrics without waiting,
  so a node that already leads when the loop starts is initialized at once.
- **Repeated observations**: updates that keep the same leadership,
  such as a new log entry, a heartbeat, or a membership change, call nothing.
  A leader ID includes the term, so leading in a later term calls the function again.
- **Missed transitions**: the receiver keeps only the latest metrics,
  so the loop can miss intermediate transitions:
  a leadership that begins and ends between two reads calls nothing.

[`Raft::on_leader_change()`][] follows the same rules,
and also calls a callback when the leadership ends.

There is also:
- a [`RaftServerMetrics`][] struct that provides only server/cluster related metrics,
  including node id, vote, server state, current leader, etc.,
- and a [`RaftDataMetrics`][] struct that provides only data related metrics,
  such as log, snapshot, etc.

If you are only interested in server metrics, but not data metrics,
subscribe [`RaftServerMetrics`][] with [`Raft::server_metrics()`][] instead.
It changes only when a server field changes,
but a membership change still wakes the loop while this node keeps leading,
so the loop compares leader IDs in the same way:

```ignore
use openraft::ServerState;
use openraft::async_runtime::WatchReceiver;
use openraft::vote::RaftLeaderId;
// Needed where the vote type is generic, such as `C::Vote`.
use openraft::vote::RaftVote;

let mut rx = raft.server_metrics();

// The leader ID that the previous pass saw this node leading under, if any.
let mut prev_leading = None;
loop {
    let leading = {
        let m = rx.borrow_and_update();
        let leads = m.state == ServerState::Leader
            && m.vote.is_committed()
            && m.vote.leader_id().node_id() == &m.id;
        leads.then(|| m.vote.leader_id().clone())
    };

    if leading.is_some() && leading != prev_leading {
        app_init_leader();
    }
    prev_leading = leading;

    rx.changed().await?;
}
```

[`RaftMetrics`]: `crate::metrics::RaftMetrics`
[`Raft::metrics()`]: `crate::Raft::metrics`
[`WatchReceiver`]: `crate::async_runtime::WatchReceiver`
[`WatchReceiver::borrow_and_update()`]: `crate::async_runtime::WatchReceiver::borrow_and_update`
[`RaftServerMetrics`]: `crate::metrics::RaftServerMetrics`
[`RaftDataMetrics`]: `crate::metrics::RaftDataMetrics`
[`Raft::server_metrics()`]: `crate::Raft::server_metrics`
[`Raft::on_leader_change()`]: `crate::Raft::on_leader_change`


### How to detect if a leader is valid?

**Problem**: In distributed systems, you can perceive multiple leaders at the
same time. However, only one of them is the **legal leader** at any specific
point in time - only one can actually commit logs successfully.

This commonly happens when:
- Network partitions occur
- There are message delays or concurrent elections

**Solution**: Use the [`RaftMetrics::last_quorum_acked`][] field to verify leadership validity.

The `last_quorum_acked` field shows the most recently acknowledged timestamp by a quorum:

```rust,ignore
/// For a leader, it is the most recently acknowledged timestamp by a quorum.
///
/// It is `None` if this node is not leader, or the leader is not yet acknowledged by a quorum.
/// Being acknowledged means receiving a reply of
/// `AppendEntries`(`AppendEntriesRequest.vote.committed == true`).
pub last_quorum_acked: Option<SerdeInstantOf<C>>,
```

**A valid leader must have `last_quorum_acked` as `Some` with a recent timestamp:**

- **`None`**: Invalid leader (not acknowledged by quorum)
- **`Some(old_timestamp)`**: Invalid leader (lost connection with cluster)
- **`Some(recent_timestamp)`**: Valid leader

**Example**:

```rust,ignore
let mut rx = self.raft.metrics();
loop {
    let m = rx.borrow();

    // Only act if:
    // 1. State shows Leader, AND
    // 2. last_quorum_acked is Some with a recent timestamp
    if m.state == ServerState::Leader {
        if let Some(last_acked) = m.last_quorum_acked {
            // Check if acknowledged recently (e.g., within 2× election timeout)
            let election_timeout = Duration::from_millis(500); // your configured timeout
            if last_acked.elapsed() < election_timeout * 2 {
                do_critical_leader_operation();
            }
        }
        // If last_quorum_acked is None, this is NOT a valid leader
    }

    rx.changed().await?;
}
```

If you want to be extra careful, wait for metrics to flush by adding a small
delay and checking again. However, **`None` itself means the leader is not
valid**.

[`RaftMetrics::last_quorum_acked`]: `crate::metrics::RaftMetrics::last_quorum_acked`


### How to detect which nodes are currently down or unreachable?

To monitor node availability in your Raft cluster, use [`RaftMetrics`][] from
the leader node via [`Raft::metrics()`][]. This provides real-time visibility
into node reachability without requiring membership changes.

There are two primary approaches to detect unreachable nodes:

**Method 1: Monitor replication lag**
Check the field [`RaftMetrics::replication`][], which contains a
`BTreeMap<NodeId, Option<LogId>>` showing the last replicated log for each node.
If a node's replication significantly lags behind
[`RaftMetrics::last_log_index`][], it indicates replication issues and the node
may be down.

**Method 2: Monitor heartbeat timestamps (since OpenRaft 0.10)**
Use the field [`RaftMetrics::heartbeat`][], which stores `BTreeMap<NodeId, Option<SerdeInstant>>`
containing the timestamp of the last acknowledgment from each node. If a
timestamp is significantly behind the current time, the node is likely
unreachable.

Both methods provide "unreachable from leader" perspective, which is typically
what matters for cluster health monitoring. This approach allows you to maintain
a list of active nodes without modifying cluster membership.

[`RaftMetrics`]: `crate::metrics::RaftMetrics`
[`Raft::metrics()`]: `crate::Raft::metrics`
[`RaftMetrics::replication`]: `crate::metrics::RaftMetrics::replication`
[`RaftMetrics::last_log_index`]: `crate::metrics::RaftMetrics::last_log_index`
[`RaftMetrics::heartbeat`]: `crate::metrics::RaftMetrics::heartbeat`


### How to minimize error logging when a follower is offline

Excessive error logging, like `ERROR openraft::replication: 248: RPCError err=NetworkError: ...`, occurs when a follower node becomes unresponsive. To alleviate this, implement a mechanism within [`RaftNetworkV2`][] that returns a [`Unreachable`][] error instead of a [`NetworkError`][] when immediate replication retries to the affected node are not advised.

[`RaftNetworkV2`]: `crate::network::RaftNetworkV2`
[`Unreachable`]: `crate::error::Unreachable`
[`NetworkError`]: `crate::error::NetworkError`


### How to start/stop services when a node becomes leader?

**Problem**: You want to run certain services (e.g., cron jobs, cache warming,
background tasks) only on the leader node, and stop them when the node loses
leadership.

**Solution**: Use [`Raft::on_leader_change()`][] to register callbacks that
are invoked when this node becomes or stops being the leader.

```rust,no_run
use std::sync::Arc;
use std::sync::Mutex;
# use openraft::Raft;
# use openraft::RaftTypeConfig;
# use openraft::storage::RaftStateMachine;
#
# struct CronService;
# impl CronService {
#     async fn shutdown(self) {}
# }
# async fn start_cron_service() -> CronService { CronService }
#
# async fn example<C, SM>(raft: &Raft<C, SM>)
# where
#     C: RaftTypeConfig,
#     SM: RaftStateMachine<C>,
# {

// Each statement below drops its `MutexGuard` before the next `await`:
// a callback's future must be `Send`, and the guard is not.
let service_handle: Arc<Mutex<Option<CronService>>> = Arc::new(Mutex::new(None));
let service_for_start = service_handle.clone();
let service_for_stop = service_handle.clone();

let mut watch_handle = raft.on_leader_change(
    // start: called when this node becomes leader
    move |_leader_id| {
        let service_handle = service_for_start.clone();
        async move {
            // The watch runs one callback at a time, so no other callback
            // fills the slot while the service starts.
            let running = service_handle.lock().unwrap().is_some();
            if !running {
                let service = start_cron_service().await;
                *service_handle.lock().unwrap() = Some(service);
            }
        }
    },
    // stop: called when this node is no longer leader
    move |_old_leader_id| {
        let service_handle = service_for_stop.clone();
        async move {
            let service = service_handle.lock().unwrap().take();
            if let Some(h) = service {
                h.shutdown().await;
            }
        }
    },
);

// Later, when shutting down: `close()` waits for a running callback to
// return, but does not call `stop`, so shut down a service that still runs.
watch_handle.close().await;
let remaining = service_handle.lock().unwrap().take();
if let Some(h) = remaining {
    h.shutdown().await;
}
# }
```

For more fine-grained control over all leader changes in the cluster (not just
this node), use [`Raft::on_cluster_leader_change()`][] instead.

**Important considerations**:

- **Committed leadership**: `start` only fires when the metrics show this node
  running as the leader with a committed vote, acknowledged by a quorum. It does
  not fire while the node is a candidate, or for a committed vote that the node
  keeps after a restart, a removal, or a shutdown.

- **Stop when leadership ends**: `stop` fires once the metrics stop showing
  that leadership: the node follows another leader, campaigns again, steps down
  as a removed leader, or stops. Closing the watch handle ends the callbacks
  without a `stop` call, so stop a service that still runs yourself, as the
  example does after `close()` returns.

- **Alternating callbacks**: The `start` and `stop` callbacks are guaranteed
  to be called in alternating order: `start` → `stop` → `start` → `stop` → ...
  Even if a node transitions directly from leader in Term 1 to leader in Term 2,
  `stop` will be called with the old `leader_id` before `start` is called with
  the new one. This ensures proper resource cleanup between leadership terms.

- **Local observations**: The callbacks follow the local metrics, which keep
  only the latest update, so a short leadership can pass without a callback,
  and a callback runs after the change it reports. A leader cut off from a
  quorum keeps its role, so the services of an old and a new leader can run at
  the same time. Do not use the callbacks to authorize reads or to keep an old
  leader from acting.

- **Idempotent operations**: Ensure your start/stop logic is idempotent.

- **Async callbacks**: The future that a callback returns is awaited before the
  watch reads the metrics again. Unless the `single-threaded` feature is
  enabled, the future must be `Send`, so it cannot hold a
  `std::sync::MutexGuard` across an `await`.

[`Raft::on_leader_change()`]: `crate::Raft::on_leader_change`
[`Raft::on_cluster_leader_change()`]: `crate::Raft::on_cluster_leader_change`


## Operations & Maintenance

### What actions are required when a node restarts?

None. No calls, e.g., to either [`add_learner()`][] or [`change_membership()`][]
are necessary.

Openraft maintains the membership configuration in [`Membership`][] for all
nodes in the cluster, including voters and non-voters (learners).  When a
`follower` or `learner` restarts, the leader will automatically re-establish
replication.

An eligible former leader starts a higher-term election immediately after
restart when [`Config::enable_leader_restore`] is enabled, as it is by default. It
becomes leader only after winning the election quorum. With this setting
disabled, the node follows normal follower or learner startup and election
timing. A successful election appends a blank entry in the new term, so the log
index advances before the next client write.

If the state machine can lose applied state on restart, persist the committed
log ID through [`RaftLogStorage::save_committed`] or call
[`Raft::wait_for_recovery`] before serving reads.

[`add_learner()`]: `crate::Raft::add_learner`
[`change_membership()`]: `crate::Raft::change_membership`
[`Membership`]: `crate::Membership`
[`Config::enable_leader_restore`]: `field@crate::Config::enable_leader_restore`
[`RaftLogStorage::save_committed`]: `crate::storage::RaftLogStorage::save_committed`
[`Raft::wait_for_recovery`]: `crate::Raft::wait_for_recovery`


### How to remove node-2 safely from a cluster `{1, 2, 3}`?

Call `Raft::change_membership(btreeset!{1, 3})` to exclude node-2 from
the cluster. Then wipe out node-2 data.
**NEVER** modify/erase the data of any node that is still in a raft cluster, unless you know what you are doing.

Do not give node-2's ID to a different node afterwards: reusing an ID can cause
split-brain. See:
[Can I reuse the ID of a removed node for a new node?](#can-i-reuse-the-id-of-a-removed-node-for-a-new-node)


### Does OpenRaft support calling `change_membership` in parallel?

Yes, OpenRaft does support this scenario, but with some important caveats.
A `change_membership` call that needs a joint configuration is a two-step
process—first transitioning to a joint configuration and then to a final
uniform configuration. When multiple `change_membership` calls occur
concurrently, their steps can interleave. The second step of a call requires
the last membership log to still be the joint config of its first step, so a
call whose joint config another call has replaced fails instead of finishing.
A call that stops after its first step, for example because the leader
crashes, leaves the cluster in a joint config state. This state is valid in
OpenRaft.

Here's an example of how such interleaving might play out, where `d` and `e`
are learners:

1. **Initial State**: `{a,b,c}`
2. **Task 1** calls `change_membership(ReplaceAllVoters({a,b,d}))`
   → Transitions to joint config `[{a,b,c}, {a,b,d}]`
3. **Task 2** calls `change_membership(ReplaceAllVoters({a,b,e}))`
   → Transitions from `[{a,b,c}, {a,b,d}]` to `[{a,b,c}, {a,b,d}, {a,b,e}]`
4. **Task 1 (Step 2)** fails with `PreconditionFailed`, because the last
   membership log is now Task 2's joint config
5. **Task 2 (Step 2)** finalizes config to `{a,b,e}` and reports success to its
   client

Task 1's error does not mean that nothing was written: its joint config was
committed, and Task 2 started from it. The cluster ends in Task 2's target
`{a,b,e}` and never reaches Task 1's target `{a,b,d}`.

This illustrates how concurrent changes can lead to a final configuration that
may not reflect the intent of every request. However, this does **not**
violate OpenRaft's consistency model, and joint configs are treated as valid
operating states.

If your system ensures only one process issues `change_membership` at a time,
you're safe. If not, always validate the final config after changes to avoid
surprises.
For example, if two requests attempt to change the config to `{a,b,c}` and
`{x,y,z}` respectively, the result may end up being one or the
other—unpredictable from each individual caller's perspective.

This behavior is by design, as it provides several advantages:

- **Simplifies recovery**: If the leader crashes after the first step, a new
  leader can continue operating from the joint state without requiring special
  recovery procedures.

- **Supports dynamic flexibility**: The cluster can adapt to changing conditions
  without being locked into a specific membership transition.

OpenRaft intentionally supports this behavior because:

- When a leader crashes after establishing a joint configuration, the new leader
  can seamlessly resume from this state and process new membership changes as
  needed.

- The system can adapt if nodes in the target configuration become unstable. For
  example, if transitioning from `{a,b,c}` to `{b,c,d}` but node `d` becomes
  unreliable when it finished phase-1 and the config is `[{a,b,c}, {b,c,d}]`,
  the leader can pivot to include a different node (e.g., change membership
  config to `[{a,b,c}, {b,c,d}, {b,c,x}]` then to `{b,c,x}`) or revert to the original
  configuration `{a,b,c}`.


### How do I store additional information about nodes in Openraft?

By default, Openraft provide a [`BasicNode`] as the node type in a cluster.
To store more information about each node in Openraft, define a custom struct
with the desired fields and use it in place of `BasicNode`. Here's a brief
guide:

1. Define your custom node struct:

```rust,ignore
#[derive(...)]
struct MyNode {
    ipv4: String,
    ipv6: String,
    port: u16,
    // Add additional fields as needed
}
```

2. Register the custom node type with `declare_raft_types!` macro:

```rust,ignore
openraft::declare_raft_types!(
   pub MyRaftConfig:
       // ...
       NodeId = u64,        // Use the appropriate type for NodeId
       Node = MyNode,       // Replace BasicNode with your custom node type
       // ... other associated types
);
```

Use `MyRaftConfig` in your Raft setup to utilize the custom node structure.

[`BasicNode`]: `crate::node::BasicNode`


### Write returns `ForwardToLeader` but leader info is missing

**Symptom**: [`ClientWriteError::ForwardToLeader`][] is returned but the `leader_id` field is `None`

**Cause**: The current leader is no longer in the cluster's membership configuration.
This occurs after a membership change that removes the leader node.

**Solution**: If `leader_id` is `None`, query [`RaftMetrics::current_leader`][] to find the new
leader, or retry the membership query after the new leader is elected.

[`ClientWriteError::ForwardToLeader`]: `crate::error::ClientWriteError::ForwardToLeader`
[`RaftMetrics::current_leader`]: `crate::metrics::RaftMetrics::current_leader`


### Error logs after `raft.shutdown()` completes

**Symptom**: After calling [`Raft::shutdown`][] which returns successfully, logs show
`ERROR openraft::raft::raft_inner: failure sending RaftMsg to RaftCore; message: AppendEntries ... core_result=Err(Stopped)`

**Cause**: Other nodes in the cluster continue sending RPCs to this node. The `Raft` handle still
exists and receives these RPCs, but the internal Raft core has stopped, so forwarding fails.

**Solution**: This is expected behavior. These errors are harmless - they indicate the node has
shut down as requested. You can ignore them or filter these specific error logs after shutdown.

Use [`Raft::try_shutdown`][] to receive `ShutdownError` when the core task fails to join.
It awaits the core task and retains a failure across repeated calls. Cancelled calls can be
retried.
The existing `shutdown()` API discards join errors.

See: <https://github.com/databendlabs/openraft/issues/1357>

[`Raft::shutdown`]: `crate::Raft::shutdown`

[`Raft::try_shutdown`]: `crate::Raft::try_shutdown`


### Why can a Leader reject a client write?

A node may still report [`ServerState::Leader`][] while returning
[`ForwardToLeader`][] with no target for a new write. This means its last quorum
acknowledgement is older than the leader lease, so it cannot currently confirm
that it still has authority to accept new proposals.

The node does not step down. It continues heartbeat and replication traffic so
that it can renew its lease if quorum communication recovers. Once a quorum
acknowledges it again, new writes are accepted automatically.

Writes accepted before the lease expired remain pending and may still commit.
If an application times them out, it must treat their result as unknown.

See [CheckQuorum][] for the protocol and its difference from conventional
self-demotion.

[`ServerState::Leader`]: crate::ServerState::Leader
[`ForwardToLeader`]: crate::errors::ForwardToLeader
[CheckQuorum]: crate::docs::protocol::check_quorum


### How to restore a cluster from a snapshot backup?

This recipe applies only when the cluster has **no running leader**, e.g.,
every node is lost and only a snapshot backup remains. If a leader is still
running, do not use it: the best way to bring a pristine node (a node with no
logs and no vote) into a running cluster is ordinary log replication — start
the node empty and let the leader replicate logs and snapshot to it, with
[`Config::allow_log_reversion`][] enabled so that the leader accepts the
node's log reversion in case the node previously held data.

Without a running leader, no dedicated API is needed either: the protocol API
[`Raft::install_full_snapshot()`][] already covers rebuilding from a backup.

The `vote` argument is derived from the snapshot itself:
`snapshot.meta.last_log_id` records the [`CommittedLeaderId`][] of the leader
that proposed the last applied entry. Such a leader must have won an election
in the original cluster, because only an established leader can propose log
entries. That leader also applied this entry, so while it was alive it could
have sent exactly this `(vote, snapshot)` pair via snapshot replication.
Replaying the pair to a pristine node is therefore indistinguishable from
receiving a long-delayed legitimate replication message, and Raft handles
delayed messages by design.

With the default [`leader_id_adv`][] mode, the committed leader id in a log
id contains both the term and the node id, so the exact historical vote is
reconstructed without trouble:

```rust,no_run
use openraft::Vote;
use openraft::type_config::alias::SnapshotOf;
use openraft::vote::RaftLeaderId;
# use std::io::Cursor;
# use openraft::Raft;
# use openraft::storage::RaftStateMachine;
#
# openraft::declare_raft_types!(TypeConfig);
#
# type SnapshotData = Cursor<Vec<u8>>;
#
# fn read_backup() -> SnapshotOf<TypeConfig, SnapshotData> {
#     unimplemented!()
# }
#
# async fn restore<SM>(raft: &Raft<TypeConfig, SM>) -> Result<(), Box<dyn std::error::Error>>
# where SM: RaftStateMachine<TypeConfig, SnapshotData = SnapshotData> {
// `SnapshotData` is the `RaftStateMachine::SnapshotData` type of the state
// machine that `raft` runs.
let snapshot: SnapshotOf<TypeConfig, SnapshotData> = read_backup();
let last = snapshot.meta.last_log_id.clone().unwrap();

// The exact committed vote of the leader that proposed `last`.
let leader = last.committed_leader_id();
let vote = Vote::new_committed(leader.term(), leader.node_id().clone());

raft.install_full_snapshot(vote, snapshot).await?;

// Become leader in the next term and continue as a new cluster lineage.
raft.trigger().elect(false).await?;
# Ok(())
# }
```

With [`leader_id_std`][] mode, the committed leader id keeps only the term,
so the node-id part has to be supplied; use the local node id (or any chosen
node id):

```rust,ignore
let term = last.committed_leader_id().term;
let vote = Vote::new_committed(term, my_node_id);
```

Be aware that this std-mode vote is fabricated: it is legal but may be absent
from history — the term is real, while its holder may not be the node that
actually won that term. In std mode a committed leader identity is the term
alone, so the protocol treats the fabricated vote and the historical one
identically, and installing a snapshot on a pristine node tolerates it. This
tolerance is necessary for repairing a node this way.

Notes:

- The vote must not be below the leader of `snapshot.meta.last_log_id`;
  otherwise [`Raft::install_full_snapshot()`][] panics, per its documented
  contract. Deriving the vote from the snapshot itself always satisfies the
  contract.
- To restore a multi-node cluster, replay the same snapshot on every node,
  then trigger an election on one of them.
- A node that is not in the snapshot's membership can be restored the same
  way; it just remains a learner.

[`Raft::install_full_snapshot()`]: `crate::Raft::install_full_snapshot`
[`CommittedLeaderId`]: `crate::vote::RaftCommittedLeaderId`
[`leader_id_adv`]: `crate::impls::leader_id_adv`
[`leader_id_std`]: `crate::impls::leader_id_std`
[`Config::allow_log_reversion`]: `crate::config::Config::allow_log_reversion`


### Can I reuse the ID of a removed node for a new node?

No. A node ID must identify the same node, holding the same log, for the entire
lifetime of the cluster. Assigning the ID of a removed node to a node that
starts from an empty log is equivalent to letting that node revert its log, and
it can split the cluster into two independent quorums. Restarting a node with
its data intact is not reuse; it keeps the same ID and the same log.

The hazard is that the new node replays the log from the beginning and passes
through every **historical** membership config on its way to the current one,
adopting each as its effective membership as soon as it is appended. If a
historical config contains the reused ID with a small quorum, for example the
single-node config `{n3}` a cluster started from, the new node becomes a quorum
of one under that config and can elect itself leader while the rest of the
cluster still forms a quorum of its own.

Openraft cannot detect this, because removing a node discards the leader's
replication progress for it: the empty log of the re-added node does not look
like a [log reversion][`Config::allow_log_reversion`]. Allocate a fresh,
never-before-used ID for every node that joins the cluster. A good way to do so
is to let the cluster's own log allocate it: propose a blank log entry with
[`Raft::client_write()`] and use the index of that entry as the new node's ID.
Log indices strictly increase and no committed index is ever assigned twice, so
the ID is one that no node has ever held.

See: [Node IDs Must Not Be Reused][`dynamic_membership`] for the full scenario.

[`Config::allow_log_reversion`]: `crate::config::Config::allow_log_reversion`
[`Raft::client_write()`]: `crate::Raft::client_write`
[`dynamic_membership`]: `crate::docs::cluster_control::dynamic_membership#node-ids-must-not-be-reused`


### How do I recover a cluster that has permanently lost a quorum?

When no quorum of the membership can ever form again, for example after two of
three voters lost their disks, the cluster cannot elect a leader or commit an
entry, and no Openraft API can change its membership. Recovery is an operator
action outside Raft: with every node stopped, rewrite the membership in one
surviving node's storage so that this node is the only voter, start it, then
add new nodes with fresh IDs.

Recovery loses every committed entry that the kept log does not hold, and the
lost nodes must never come back with their data or their IDs. While a quorum
still runs, replace a failed node through membership changes instead.

See [`cluster_recovery`][] for how to choose the log to keep, the storage
change, and how this differs from first bootstrap and from replacing one failed
node.

[`cluster_recovery`]: `crate::docs::cluster_control::cluster_recovery`


## Troubleshooting & Safety

### Panic: "assertion failed: self.internal_server_state.is_following()"

**Symptom**: Node crashes with `panicked at 'assertion failed: self.internal_server_state.is_following()'`

**Cause**: [`RaftNetworkFactory`][] creates a connection from a node to itself. When this node
becomes leader, it sends replication messages to itself, but Openraft expects only followers to
receive replication messages.

**Solution**: In [`RaftNetworkFactory::new_client`][], ensure the target node ID never equals
the local node's ID. Each node ID in [`Membership`][] must map to a different node.

[`RaftNetworkFactory`]: `crate::network::RaftNetworkFactory`
[`RaftNetworkFactory::new_client`]: `crate::network::RaftNetworkFactory::new_client`
[`Membership`]: `crate::Membership`


### Holding `Raft::metrics()` reference blocks the Raft node

**Symptom**: Raft node appears frozen or unresponsive. In single-threaded runtimes, everything stops.

**Cause**: When using `watch` as [`AsyncRuntime::Watch`][], the `Ref` returned by
`borrow_watched()` holds a synchronous `RwLock` read guard. If you hold this `Ref` while
Openraft tries to send new metrics (needs write lock), it deadlocks.

**Solution**: Clone the metrics immediately to drop the `Ref`. Never hold the `Ref` across operations.

```rust,ignore
// Bad - holds the Ref guard, blocks flush_metrics()
let rx = raft.metrics();
let metrics_ref = rx.borrow_watched(); // Ref guard held
do_something().await; // Openraft may deadlock trying to flush_metrics()
drop(metrics_ref);

// Good - clone immediately, Ref guard dropped right away
let metrics = raft.metrics().borrow_watched().clone();
do_something().await; // Safe
```

Deadlock scenario:
```text
// Task 1 (on thread A)          |  // Task 2 (on thread B)
let _ref1 = rx.borrow_watched(); |
                                 |  // flush_metrics() blocks
                                 |  let _ = tx.send(());
// may deadlock                  |
let _ref2 = rx.borrow_watched(); |
```

See: <https://github.com/databendlabs/openraft/issues/1238>

[`AsyncRuntime::Watch`]: `crate::AsyncRuntime::Watch`


### What will happen when data gets lost?

Raft operates on the presumption that the storage medium (i.e., the disk) is
secure and reliable.

If this presumption is violated, e.g., the raft logs are lost or the snapshot is
damaged, no predictable outcome can be assured. In other words, the resulting
behavior is **undefined**.


### Can I wipe out the data of ONE node and wait for the leader to replicate all data to it again?

Avoid doing this. Doing so will panic the leader. But it is permitted
with config [`Config::allow_log_reversion`] enabled.

In a raft cluster, although logs are replicated to multiple nodes,
wiping out a node and restarting it is still possible to cause data loss.
Assumes the leader is `N1`, followers are `N2, N3, N4, N5`:
- A log(`a`) that is replicated by `N1` to `N2, N3` is considered committed.
- At this point, if `N3` is replaced with an empty node, and at once the leader
  `N1` is crashed. Then `N5` may elected as a new leader with vote granted by
  `N3, N4`;
- Then the new leader `N5` will not have log `a`.

```text
Ni: Node i
Lj: Leader   at term j
Fj: Follower at term j

N1 | L1  a  crashed
N2 | F1  a
N3 | F1  a  erased          F2
N4 |                        F2
N5 |                 elect  L2
----------------------------+---------------> time
                            Data loss: N5 does not have log `a`
```

Erasing one node is safe only in a narrow case: the membership is stable, it
uses a uniform simple-majority quorum over an even number of **voters**,
exactly one voter is erased, and no earlier erasure is still unrepaired. With
`2k` voters, a committed entry is on at least `k + 1` of them, so `k` still
hold it after one is erased, and every election quorum of `k + 1` voters
includes one of them, which refuses to vote for a candidate without the entry.

Counting learners, which do not vote, does not give this guarantee, and neither
does a custom quorum rule: three voters and one learner are four nodes, yet
erasing one voter can lose a committed entry. With voters `A, B, C`, an entry
committed on `A` and `B` is lost if `A` is erased and `B` is unavailable: `A`
and `C` can elect `C` without it.

[`Config::allow_log_reversion`] only lets the leader reset the erased node's
replication progress; it adds no safety check. Enable it for testing, or for
the narrow case above.

Removing the node from the membership before wiping it does not make the
sequence safe either, as long as the wiped node rejoins under its old ID. See:
[Can I reuse the ID of a removed node for a new node?](#can-i-reuse-the-id-of-a-removed-node-for-a-new-node)

[`Config::allow_log_reversion`]: `crate::config::Config::allow_log_reversion`


### Is Openraft resilient to incorrectly configured clusters?

No, Openraft, like standard raft, cannot identify errors in cluster configuration.

A common error is the assigning incorrect network addresses to a node. In such
a scenario, if this node becomes the leader, it will attempt to replicate
logs to itself. This will cause Openraft to panic because replication
messages can only be received by a follower.

```text
thread 'main' panicked at openraft/src/engine/engine_impl.rs:793:9:
assertion failed: self.internal_server_state.is_following()
```

```ignore
// openraft/src/engine/engine_impl.rs:793
pub(crate) fn following_handler(&mut self) -> FollowingHandler<C> {
    debug_assert!(self.internal_server_state.is_following());
    // ...
}
```


### Excessive "RPCError err=NetworkError" in logs when a node is offline

**Symptom**: Continuous error logs `ERROR openraft::replication: RPCError err=NetworkError`
when a follower is unreachable

**Cause**: Openraft retries replication aggressively. Each failed RPC logs an error.

**Solution**: In your [`RaftNetworkV2`][] implementation, when a node is known to be unreachable,
return [`Unreachable`][] error instead of [`NetworkError`][]. Openraft backs off longer for
`Unreachable` errors, reducing log spam.

[`RaftNetworkV2`]: `crate::network::RaftNetworkV2`
[`Unreachable`]: `crate::error::Unreachable`
[`NetworkError`]: `crate::error::NetworkError`


