//! An old leader that crashes while a new leader's replication rewrites its log recovers, and no
//! node loses an acknowledged write.
//!
//! Node 1 leads, is cut off, and appends writes that cannot commit. Nodes 2 and 3 elect node 2,
//! which writes. When node 1 rejoins, node 2's replication makes it save node 2's vote, truncate
//! the uncommitted tail, and append node 2's entries, in that order. Each test crashes node 1 at
//! one point of that sequence, and in each, node 1 restarts with its uncommitted tail.

use std::collections::BTreeMap;
use std::sync::Arc;
use std::sync::Mutex;
use std::sync::atomic::AtomicBool;
use std::sync::atomic::Ordering;
use std::time::Duration;

use openraft::async_runtime::WatchReceiver;

use super::wait_for;
use crate::cluster::ClusterState;
use crate::cluster::bounce_node;
use crate::cluster::crash_node;
use crate::cluster::host_name;
use crate::cluster::register_node_storage;
use crate::cluster::spawn_host;
use crate::invariants::InvariantChecker;
use crate::liveness;
use crate::storage_model::StorageModel;
use crate::store::StopPoint;
use crate::typ::*;

/// The leader that is cut off, and crashes once it rejoins.
const OLD_LEADER: NodeId = 1;

/// The leader that nodes 2 and 3 elect while node 1 is cut off.
const NEW_LEADER: NodeId = 2;

/// The writes that node 1 appends while it is cut off, after the blank entry at index 1.
const UNCOMMITTED: u64 = 5;

/// Node 1 restarts with its own vote: nothing of node 2 reached its store.
#[test]
fn crash_before_saving_a_new_leaders_vote() {
    old_leader_crashes_at(StopPoint::BeforeSaveVote, false);
}

/// Node 1 restarts with node 2's vote, and with the uncommitted tail of its own term.
#[test]
fn crash_before_truncating_a_conflicting_tail() {
    old_leader_crashes_at(StopPoint::BeforeTruncate, false);
}

/// The truncation is not flushed yet, so the power loss drops it, and node 1 restarts as before
/// the truncation. The store does not flush a truncation, because openraft truncates again.
#[test]
fn power_loss_after_truncating_a_conflicting_tail() {
    old_leader_crashes_at(StopPoint::AfterTruncate, true);
}

/// Crash node 1 at `point` once it rejoins, with a power loss that drops its unflushed log writes
/// or with a process crash that keeps them, and restart it while node 2 keeps writing. The cluster
/// must converge, and every node must hold every acknowledged write.
fn old_leader_crashes_at(point: StopPoint, power_loss: bool) {
    const SEED: u64 = 0x9002;
    let filter = tracing_subscriber::EnvFilter::from_default_env();
    let subscriber = tracing_subscriber::fmt().with_env_filter(filter);
    let subscriber = subscriber.with_test_writer().finish();
    let _guard = tracing::subscriber::set_default(subscriber);
    let mut sim = turmoil::Builder::new()
        .simulation_duration(Duration::from_secs(300))
        .tcp_capacity(65536)
        .min_message_latency(Duration::from_millis(1))
        .max_message_latency(Duration::from_millis(5))
        .rng_seed(SEED)
        .build();
    // Leadership changes only when the scenario asks, so that node 1 rejoins as a follower of
    // node 2 instead of campaigning.
    let config = Arc::new(openraft::Config {
        enable_elect: false,
        ..Default::default()
    });
    let follower_lease = Duration::from_millis(config.election_timeout_max);
    let cluster = Arc::new(Mutex::new(ClusterState::new()));
    let nodes: BTreeMap<_, _> = (1..=3)
        .map(|id| {
            (id, Node {
                addr: format!("{}:9000", host_name(id)),
            })
        })
        .collect();
    let model = StorageModel {
        async_flush: true,
        flush_delay_ms: (1, 1),
        ..StorageModel::baseline()
    };
    for id in 1..=3 {
        register_node_storage(id, &cluster, &model, SEED + id);
        spawn_host(&mut sim, id, config.clone(), cluster.clone(), SEED, nodes.clone(), 0);
    }

    // Set by the scenario once node 1's next store call is armed to stop at `point`.
    let stop: Arc<Mutex<Option<Arc<AtomicBool>>>> = Arc::new(Mutex::new(None));
    let cs = cluster.clone();
    let armed = stop.clone();
    sim.client("scenario", async move {
        let mut acked: BTreeMap<String, LogId> = BTreeMap::new();
        let mut serial = 0;
        let mut next_request = || {
            serial += 1;
            Request {
                client_id: "scenario".to_string(),
                serial,
                key: format!("key-{serial}"),
                value: format!("value-{serial}"),
            }
        };
        let raft = |id: NodeId| cs.lock().unwrap().get_raft(id);

        let (leader_id, raft1) = wait_for("leader 1", || cs.lock().unwrap().find_leader_entry()).await;
        assert_eq!(leader_id, OLD_LEADER);
        wait_for("initial cluster convergence", || {
            let snapshots = cs.lock().unwrap().get_all_full_snapshots();
            liveness::check_converged(&snapshots).ok()
        })
        .await;

        tracing::info!("Cut off leader 1, and let it append writes that cannot commit");
        for other in [2, 3] {
            turmoil::partition(host_name(OLD_LEADER), host_name(other));
        }
        for _ in 0..UNCOMMITTED {
            raft1.client_write_ff(next_request(), None).await?;
        }

        tracing::info!("Elect node 2 with node 3 once their lease on node 1 expires");
        tokio::time::sleep(follower_lease).await;
        let raft2 = raft(NEW_LEADER).unwrap();
        raft2.trigger().elect(false).await?;
        wait_for("node 2 leading", || {
            let metrics = raft2.metrics().borrow_watched().clone();
            (metrics.state.is_leader() && metrics.last_quorum_acked.is_some()).then_some(())
        })
        .await;
        for _ in 0..10 {
            let request = next_request();
            let key = request.key.clone();
            let response = raft2.client_write(request).await?;
            acked.insert(key, response.log_id);
        }

        tracing::info!(?point, "Stop node 1's next store call there, and let node 1 rejoin");
        *armed.lock().unwrap() = Some(cs.lock().unwrap().log_stores[&OLD_LEADER].stop_at(point));
        for other in [2, 3] {
            turmoil::repair(host_name(OLD_LEADER), host_name(other));
        }
        for _ in 0..10 {
            let request = next_request();
            let key = request.key.clone();
            let response = raft2.client_write(request).await?;
            acked.insert(key, response.log_id);
            tokio::time::sleep(Duration::from_millis(20)).await;
        }

        tracing::info!("Require node 1 to restart and the cluster to converge on every acknowledged write");
        wait_for("node 1 restarted", || raft(OLD_LEADER)).await;
        let request = next_request();
        let key = request.key.clone();
        let response = raft2.client_write(request).await?;
        acked.insert(key, response.log_id);
        let converged = wait_for("cluster convergence after the restart", || {
            let snapshots = cs.lock().unwrap().get_all_full_snapshots();
            liveness::check_converged(&snapshots).ok()
        })
        .await;
        assert_eq!(converged.members, (1..=3).collect());
        for id in 1..=3 {
            let data = cs.lock().unwrap().state_machines[&id].get_data().data;
            for (key, log_id) in &acked {
                let stored = data.get(key).map(|meta| meta.log_id);
                assert_eq!(stored, Some(*log_id), "node {id} lost the write of {key}");
            }
        }
        let violations = cs.lock().unwrap().drain_log_violations();
        assert_eq!(violations, Vec::<String>::new());
        Ok(())
    });

    let mut invariants = InvariantChecker::default();
    let mut crashed = false;
    loop {
        let finished = sim.step().expect("a crash of the old leader at a log write broke the cluster");
        {
            let state = cluster.lock().unwrap();
            let snapshots = state.get_all_full_snapshots();
            let durable_logs = state.get_all_durable_log_ids();
            let result = invariants.check_with_durable_logs(&snapshots, &durable_logs);
            assert!(result.violations.is_empty(), "{result:?}");
        }
        let reached = stop.lock().unwrap().as_ref().is_some_and(|reached| reached.load(Ordering::SeqCst));
        if reached && !crashed {
            if point == StopPoint::AfterTruncate {
                let durable_logs = cluster.lock().unwrap().get_all_durable_log_ids();
                let last_index = durable_logs[&OLD_LEADER].last().map(|log_id| log_id.index);
                assert_eq!(
                    last_index,
                    Some(1 + UNCOMMITTED),
                    "the truncation was flushed before the crash"
                );
            }
            tracing::info!(?point, power_loss, "Crash node 1 at the stop, then restart it");
            crash_node(&mut sim, OLD_LEADER, &cluster, power_loss);
            invariants.on_node_crash(OLD_LEADER);
            bounce_node(&mut sim, OLD_LEADER);
            crashed = true;
        }
        if finished {
            break;
        }
    }
    assert!(crashed, "node 1 never reached {point:?}");
}
