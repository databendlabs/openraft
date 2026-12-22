use std::time::Duration;

use openraft::Config;
use openraft::Raft;
use openraft::RaftTypeConfig;
use openraft::async_runtime::WatchReceiver;
use openraft::storage::RaftStateMachine;
use openraft::type_config::TypeConfigExt;

/// How often [`wait_lease_expired()`] checks the leases.
const CHECK_INTERVAL: Duration = Duration::from_millis(10);

/// How long past the lease [`wait_lease_expired()`] keeps checking before it fails.
const SLACK: Duration = Duration::from_secs(5);

/// A `Config` whose leader lease lasts about one second.
///
/// The leader lease lasts `election_timeout_max`, and only an acknowledgment from a quorum renews
/// it; with `enable_tick` or `enable_heartbeat` off, only replication does. A leader whose lease
/// has run out refuses writes with `ForwardReason::LeaseExpired`. On a busy machine, such as under
/// coverage instrumentation, a lease of a few hundred milliseconds runs out between two steps of a
/// case, even with heartbeats on. Set the other fields over this one, as in
/// `Config { enable_tick: false, ..long_lease() }`.
pub fn long_lease() -> Config {
    Config {
        election_timeout_min: 1001,
        election_timeout_max: 1002,
        ..Default::default()
    }
}

/// Waits until no lease on `raft` makes it refuse another candidate's vote request.
///
/// A node refuses a vote while the lease on its own vote holds: each message from the leader it
/// follows renews that lease, and a leader keeps the lease from its own election. A leader also
/// refuses while its quorum-ack lease holds, which each acknowledgment from a quorum renews. Both
/// leases last `election_timeout_max`, see `EngineConfig::new`. So call this once nothing renews
/// them, such as after stopping or cutting off the leader, with heartbeats disabled.
///
/// It checks every 10 ms, and fails if a lease still holds 5 seconds after it should have run
/// out. A leader that alone forms a write quorum never loses its quorum-ack lease.
pub async fn wait_lease_expired<C, SM>(raft: &Raft<C, SM>) -> anyhow::Result<()>
where
    C: RaftTypeConfig,
    SM: RaftStateMachine<C>,
{
    let lease = Duration::from_millis(raft.config().election_timeout_max);
    let deadline = C::now() + lease + SLACK;
    loop {
        let vote_renewed = raft.with_raft_state(|state| state.vote_last_modified()).await;
        let vote_renewed = vote_renewed.map_err(|fatal| anyhow::anyhow!("{fatal}"))?;
        let (id, quorum_acked) = {
            let metrics = raft.metrics();
            let metrics = metrics.borrow_watched();
            (metrics.id.clone(), metrics.last_quorum_acked.as_deref().copied())
        };

        let now = C::now();
        let mut renewed = [vote_renewed, quorum_acked].into_iter().flatten();
        if !renewed.any(|renewed| now <= renewed + lease) {
            return Ok(());
        }
        if now > deadline {
            anyhow::bail!("a lease on node {id} still holds {SLACK:?} after it should have run out");
        }
        C::sleep(CHECK_INTERVAL).await;
    }
}
