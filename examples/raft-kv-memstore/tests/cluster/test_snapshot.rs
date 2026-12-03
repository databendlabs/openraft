use std::time::Duration;

use app_http::AddLearnerRequest;
use app_http::Client;
use openraft::Config;
use openraft::SnapshotPolicy;
use openraft::type_config::TypeConfigExt;
use raft_kv_memstore::TypeConfig;
use raft_kv_memstore::example_config;

use crate::util;

/// Distinct port range so this test never collides with the others run in parallel.
const PORT_BASE: u16 = 27000;

/// How long each wait for snapshot progress may take before the test fails.
const TIMEOUT: Duration = Duration::from_secs(10);

/// Bring a learner up to date by transferring a snapshot instead of log entries.
///
/// The leader snapshots after every committed log and keeps none of the logs the
/// snapshot covers, so by the time node 2 joins there are no entries left to
/// replicate and the only way to catch it up is the full-snapshot API:
///
/// - the sending end streams it with `RaftNetworkV2::full_snapshot()`;
/// - the receiving end hands it to `Raft::install_full_snapshot()`.
#[test]
fn test_snapshot_replication() {
    TypeConfig::run(test_snapshot_replication_inner()).unwrap();
}

async fn test_snapshot_replication_inner() -> anyhow::Result<()> {
    let config = Config {
        snapshot_policy: SnapshotPolicy::LogsSinceLast(1),
        max_in_snapshot_log_to_keep: 0,
        ..example_config()
    };

    util::spawn_nodes_with_config(PORT_BASE, 2, config).await?;

    let leader = util::init_leader(PORT_BASE).await?;

    println!("=== write 2 logs on the leader");
    leader.write(&types_kv::Request::set("foo1", "bar1")).await??;
    let foo2 = leader.write(&types_kv::Request::set("foo2", "bar2")).await??;
    let foo2_index = foo2.log_id.index();

    println!("=== leader snapshots and purges up to the foo2 log at index {foo2_index}");
    // The leader snapshots again after each applied log, and purging the logs a snapshot
    // covers is a later step. The leader may still show the snapshot taken after foo1, or
    // still keep the foo2 log, and node-2 would then receive foo2 by log replication. Wait
    // until both the snapshot and the purge cover foo2, so foo2 can reach node-2 only
    // inside a snapshot.
    let deadline = TypeConfig::now() + TIMEOUT;
    loop {
        let metrics = leader.metrics().await?;
        let snapshot = metrics.snapshot.map(|x| x.index());
        let purged = metrics.purged.map(|x| x.index());
        if snapshot >= Some(foo2_index) && purged >= Some(foo2_index) {
            break;
        }
        anyhow::ensure!(
            TypeConfig::now() < deadline,
            "leader did not snapshot and purge up to index {foo2_index} within {TIMEOUT:?}; \
             last observed snapshot index: {snapshot:?}, purged index: {purged:?}"
        );
        TypeConfig::sleep(Duration::from_millis(200)).await;
    }

    println!("=== add-learner node-2, which can only catch up from the snapshot");
    leader
        .add_learner(&AddLearnerRequest {
            node_id: 2,
            api_addr: util::api_addr(PORT_BASE, 2),
            raft_addr: util::raft_addr(PORT_BASE, 2),
        })
        .await??;

    println!("=== node-2 installs a snapshot that covers the foo2 log at index {foo2_index}");
    // Adding the learner appends a membership log, which the leader immediately snapshots
    // too, so node-2 may well install that later snapshot rather than the one observed
    // above. Any snapshot at or above the foo2 index carries foo2, because the leader
    // kept no log up to that index.
    let learner = Client::<TypeConfig>::new(2, util::api_addr(PORT_BASE, 2));
    let deadline = TypeConfig::now() + TIMEOUT;
    loop {
        let metrics = learner.metrics().await?;
        let snapshot = metrics.snapshot.map(|x| x.index());
        if snapshot >= Some(foo2_index) {
            break;
        }
        anyhow::ensure!(
            TypeConfig::now() < deadline,
            "node-2 did not install a snapshot covering index {foo2_index} within {TIMEOUT:?}; \
             last observed snapshot index: {snapshot:?}, last applied index: {:?}",
            metrics.last_applied.map(|x| x.index())
        );
        TypeConfig::sleep(Duration::from_millis(200)).await;
    }

    println!("=== node-2 serves the state carried by the snapshot");
    assert_eq!(foo2.data, learner.read(&"foo2".to_string()).await?);

    Ok(())
}
