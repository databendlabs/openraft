use std::time::Duration;

use app_http::AddLearnerRequest;
use app_http::Client;
use openraft::Config;
use openraft::SnapshotPolicy;
use openraft::type_config::TypeConfigExt;
use raft_kv_rocksdb::TypeConfig;
use raft_kv_rocksdb::example_config;

use crate::node::TIMEOUT;
use crate::util;

/// Distinct port range so this test never collides with the others run in parallel.
const PORT_BASE: u16 = 27000;

/// Bring a learner up to date by transferring a RocksDB checkpoint instead of log entries.
///
/// The leader snapshots after every committed log and keeps none of the logs the
/// snapshot covers, so by the time node 2 joins there are no entries left to
/// replicate and the only way to catch it up is the full-snapshot API:
///
/// - the sending end streams the checkpoint directory with `dir-transfer` frames from
///   `RaftNetworkV2::full_snapshot()`;
/// - the receiving end writes them into a new generation directory and hands it to
///   `Raft::install_full_snapshot()`.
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

    tracing::info!(
        port_base = PORT_BASE,
        "wait for both nodes to serve before initializing the cluster"
    );
    {
        util::spawn_nodes_with_config(PORT_BASE, 2, config).await?;
    }

    let leader = util::init_leader(PORT_BASE).await?;

    println!("=== write 2 logs on the leader");
    leader.write(&types_kv::Request::set("foo1", "bar1")).await??;
    let foo2 = leader.write(&types_kv::Request::set("foo2", "bar2")).await??;
    let foo2_log_id = foo2.log_id;
    let expected_foo2 = foo2.data;

    println!("=== leader snapshots and purges the logs through {foo2_log_id}, the last write");
    // The leader snapshots after every log, so an earlier snapshot can be built and purged
    // while foo2 is still a log. Waiting for that one would let node-2 receive foo2 by
    // replication instead of in the snapshot.
    {
        let deadline = TypeConfig::now() + TIMEOUT;
        loop {
            let metrics = leader.metrics().await?;
            if metrics.snapshot >= Some(foo2_log_id) && metrics.purged >= Some(foo2_log_id) {
                break;
            }
            anyhow::ensure!(
                TypeConfig::now() < deadline,
                "leader did not snapshot and purge through {foo2_log_id} within {TIMEOUT:?}; \
                 last observed snapshot: {:?}, purged: {:?}",
                metrics.snapshot,
                metrics.purged
            );
            TypeConfig::sleep(Duration::from_millis(200)).await;
        }
    }

    println!("=== add-learner node-2, which can only catch up from the snapshot");
    leader
        .add_learner(&AddLearnerRequest {
            node_id: 2,
            api_addr: util::api_addr(PORT_BASE, 2),
            raft_addr: util::raft_addr(PORT_BASE, 2),
        })
        .await??;

    println!("=== node-2 installs a snapshot that covers {foo2_log_id}");
    // Adding the learner appends a membership log, which the leader immediately snapshots
    // too, so node-2 may well install that later snapshot. The leader holds no log through
    // foo2, so any snapshot covering foo2 proves node-2 received foo2 in a snapshot.
    let learner = Client::<TypeConfig>::new(2, util::api_addr(PORT_BASE, 2));
    {
        let deadline = TypeConfig::now() + TIMEOUT;
        loop {
            let metrics = learner.metrics().await?;
            if metrics.snapshot >= Some(foo2_log_id) {
                break;
            }
            anyhow::ensure!(
                TypeConfig::now() < deadline,
                "node-2 did not install a snapshot covering {foo2_log_id} within {TIMEOUT:?}; \
                 last observed snapshot: {:?}, applied: {:?}",
                metrics.snapshot,
                metrics.last_applied
            );
            TypeConfig::sleep(Duration::from_millis(200)).await;
        }
    }

    println!("=== node-2 serves the state carried by the snapshot");
    assert_eq!(expected_foo2, learner.read(&"foo2".to_string()).await?);

    Ok(())
}
