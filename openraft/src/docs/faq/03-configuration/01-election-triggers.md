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
