//! A follower that crashes while it installs a snapshot recovers, and loses no acknowledged write.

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

#[test]
fn process_crash_before_the_snapshot_is_installed() {
    follower_crashes_while_installing_a_snapshot(StopPoint::BeforeInstall, false);
}

#[test]
fn power_loss_before_the_snapshot_is_installed() {
    follower_crashes_while_installing_a_snapshot(StopPoint::BeforeInstall, true);
}

#[test]
fn process_crash_after_the_snapshot_is_installed() {
    follower_crashes_while_installing_a_snapshot(StopPoint::AfterInstall, false);
}

#[test]
fn power_loss_after_the_snapshot_is_installed() {
    follower_crashes_while_installing_a_snapshot(StopPoint::AfterInstall, true);
}

/// Crash follower 3 at `point` of a snapshot install, with a power loss that drops its unflushed
/// log writes or with a process crash that keeps them, and restart it while the leader keeps
/// writing. The cluster must converge, and node 3 must hold every acknowledged write.
///
/// Sequence: voters {1, 2, 3} → partition node 3 → writes on {1, 2} → snapshot and purge to the
/// log tip on the leader, so that node 3 can catch up only from the snapshot → stop node 3's next
/// install at `point` → heal node 3, and keep writing → node 3 reaches `point` → crash node 3 →
/// restart it → all nodes converge on every acknowledged write.
fn follower_crashes_while_installing_a_snapshot(point: StopPoint, power_loss: bool) {
    const SEED: u64 = 0x9001;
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
    let config = Arc::new(openraft::Config::default());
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

    // Set by the scenario once node 3's next install is armed to stop at `point`.
    let stop: Arc<Mutex<Option<Arc<AtomicBool>>>> = Arc::new(Mutex::new(None));
    let cs = cluster.clone();
    let armed = stop.clone();
    sim.client("scenario", async move {
        let mut acked: BTreeMap<String, LogId> = BTreeMap::new();
        let mut serial = 0;
        let mut write =
            async |raft: &Raft, acked: &mut BTreeMap<String, LogId>| -> Result<(), Box<dyn std::error::Error>> {
                serial += 1;
                let key = format!("key-{serial}");
                let request = Request {
                    client_id: "scenario".to_string(),
                    serial,
                    key: key.clone(),
                    value: format!("value-{serial}"),
                };
                let response = raft.client_write(request).await?;
                acked.insert(key, response.log_id);
                Ok(())
            };

        let (leader_id, raft) = wait_for("a leader", || cs.lock().unwrap().find_leader_entry()).await;
        wait_for("initial cluster convergence", || {
            let snapshots = cs.lock().unwrap().get_all_full_snapshots();
            liveness::check_converged(&snapshots).ok()
        })
        .await;
        assert_ne!(leader_id, 3, "the scenario partitions node 3, which must follow");

        tracing::info!("Write on {{1, 2}} while node 3 is cut off");
        for other in [1, 2] {
            turmoil::partition(host_name(3), host_name(other));
        }
        for _ in 0..10 {
            write(&raft, &mut acked).await?;
        }

        tracing::info!("Compact the leader's log to its tip, so that node 3 needs the snapshot");
        let last = wait_for("leader applied its last write", || {
            let metrics = raft.metrics().borrow_watched().clone();
            let applied = metrics.last_applied?;
            (Some(applied.index) == metrics.last_log_index).then_some(applied)
        })
        .await;
        raft.trigger().snapshot().await?;
        wait_for("snapshot at the log tip", || {
            let snapshot = raft.metrics().borrow_watched().snapshot;
            (snapshot == Some(last)).then_some(())
        })
        .await;
        raft.trigger().purge_log(last.index).await?;
        wait_for("leader log purged", || {
            let purged = raft.metrics().borrow_watched().purged;
            (purged == Some(last)).then_some(())
        })
        .await;

        tracing::info!(?point, "Stop node 3's install, then heal it, and keep writing");
        *armed.lock().unwrap() = Some(cs.lock().unwrap().state_machines[&3].stop_at(point));
        for other in [1, 2] {
            turmoil::repair(host_name(3), host_name(other));
        }
        for _ in 0..20 {
            write(&raft, &mut acked).await?;
            tokio::time::sleep(Duration::from_millis(20)).await;
        }

        tracing::info!("Require node 3 to restart and the cluster to converge on every acknowledged write");
        wait_for("node 3 restarted", || cs.lock().unwrap().get_raft(3)).await;
        write(&raft, &mut acked).await?;
        let converged = wait_for("cluster convergence after the restart", || {
            let snapshots = cs.lock().unwrap().get_all_full_snapshots();
            liveness::check_converged(&snapshots).ok()
        })
        .await;
        assert_eq!(converged.members, (1..=3).collect());
        let data = cs.lock().unwrap().state_machines[&3].get_data().data;
        for (key, log_id) in &acked {
            let stored = data.get(key).map(|meta| meta.log_id);
            assert_eq!(stored, Some(*log_id), "node 3 lost the write of {key}");
        }
        let violations = cs.lock().unwrap().drain_log_violations();
        assert_eq!(violations, Vec::<String>::new());
        Ok(())
    });

    let mut invariants = InvariantChecker::default();
    let mut crashed = false;
    loop {
        let finished = sim.step().expect("a follower crash during a snapshot install broke the cluster");
        {
            let state = cluster.lock().unwrap();
            let snapshots = state.get_all_full_snapshots();
            let durable_logs = state.get_all_durable_log_ids();
            let result = invariants.check_with_durable_logs(&snapshots, &durable_logs);
            assert!(result.violations.is_empty(), "{result:?}");
        }
        let reached = stop.lock().unwrap().as_ref().is_some_and(|reached| reached.load(Ordering::SeqCst));
        if reached && !crashed {
            tracing::info!(?point, power_loss, "Crash node 3 at the stop, then restart it");
            crash_node(&mut sim, 3, &cluster, power_loss);
            invariants.on_node_crash(3);
            bounce_node(&mut sim, 3);
            crashed = true;
        }
        if finished {
            break;
        }
    }
    assert!(crashed, "node 3 never reached {point:?}");
}
