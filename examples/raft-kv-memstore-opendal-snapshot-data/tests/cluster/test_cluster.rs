use std::backtrace::Backtrace;
use std::collections::BTreeMap;
use std::collections::HashMap;
use std::panic::PanicHookInfo;
use std::time::Duration;

use futures::SinkExt;
use futures::channel::oneshot;
use openraft::BasicNode;
use openraft::ServerState;
use openraft::type_config::TypeConfigExt;
use raft_kv_memstore_opendal_snapshot_data::Raft;
use raft_kv_memstore_opendal_snapshot_data::StateMachineStore;
use raft_kv_memstore_opendal_snapshot_data::TypeConfig;
use raft_kv_memstore_opendal_snapshot_data::encode;
use raft_kv_memstore_opendal_snapshot_data::new_raft;
use raft_kv_memstore_opendal_snapshot_data::router::Router;
use tracing_subscriber::EnvFilter;

pub fn log_panic(panic: &PanicHookInfo) {
    let backtrace = format!("{:?}", Backtrace::force_capture());

    eprintln!("{}", panic);

    if let Some(location) = panic.location() {
        tracing::error!(
            message = %panic,
            backtrace = %backtrace,
            panic.file = location.file(),
            panic.line = location.line(),
            panic.column = location.column(),
        );
        eprintln!("{}:{}:{}", location.file(), location.line(), location.column());
    } else {
        tracing::error!(message = %panic, backtrace = %backtrace);
    }

    eprintln!("{}", backtrace);
}

/// This test shows how to transfer a snapshot from one node to another:
///
/// - Setup a single node cluster, write some logs, take a snapshot;
/// - Add a learner node-2 to receive snapshot replication, via the complete-snapshot API:
///   - The sending end sends snapshot with `RaftNetwork::full_snapshot()`;
///   - The receiving end deliver the received snapshot to `Raft` with
///     `Raft::install_full_snapshot()`.
#[test]
fn test_cluster() {
    TypeConfig::run(async {
        std::panic::set_hook(Box::new(|panic| {
            log_panic(panic);
        }));

        tracing_subscriber::fmt()
            .with_target(true)
            .with_thread_ids(true)
            .with_level(true)
            .with_ansi(false)
            .with_env_filter(EnvFilter::from_default_env())
            .init();

        // This test only use memory service for simplicity.
        // Feel free to test against fs or s3.
        let op = opendal::Operator::via_iter(opendal::Scheme::Memory, HashMap::<String, String>::default()).unwrap();

        let router = Router::default();

        let (raft1, app1) = new_raft(1, router.clone(), op.clone()).await;
        let (raft2, app2) = new_raft(2, router.clone(), op.clone()).await;

        let rafts = [raft1, raft2];

        let state_machine2 = app2.state_machine.clone();
        TypeConfig::spawn(app1.run());
        TypeConfig::spawn(app2.run());

        run_test(&rafts, router, &state_machine2).await;
    });
}

async fn run_test(rafts: &[Raft], router: Router, state_machine2: &StateMachineStore) {
    let timeout = Some(Duration::from_secs(10));
    let raft1 = &rafts[0];
    let raft2 = &rafts[1];

    println!("=== init single node cluster");
    {
        let mut nodes = BTreeMap::new();
        nodes.insert(1, BasicNode { addr: "".to_string() });
        raft1.initialize(nodes).await.unwrap();
        raft1
            .wait(timeout)
            .state(ServerState::Leader, "node 1 becomes leader")
            .await
            .expect("node 1 must become leader");
    }

    tracing::info!("=== write two values on node 1 to include in the snapshot");
    let snapshot_log_id = {
        raft1.client_write(types_kv::Request::set("foo1", "bar1")).await.unwrap();
        raft1.client_write(types_kv::Request::set("foo2", "bar2")).await.unwrap().log_id
    };

    println!("=== read foo1 through node-1's /app/read");
    {
        // The read waits for node 1 to apply its read log ID, then returns the stored value.
        let resp: types_kv::Response = router.send(1, "/app/read", "foo1".to_string()).await.unwrap();
        println!("read resp: {:#?}", resp);
        assert_eq!(resp.value.map(|v| v.value).as_deref(), Some("bar1"));
    }

    println!("=== send node-1 a /app/read whose caller already dropped the reply receiver");
    {
        let (resp_tx, resp_rx) = oneshot::channel();
        drop(resp_rx);

        let mut tx = router.targets.lock().unwrap().get(&1).unwrap().clone();
        tx.send(("/app/read".to_string(), encode("foo1"), resp_tx)).await.unwrap();
    }

    println!("=== read foo2 through node-1's /app/read after the abandoned request");
    {
        // Node 1 discards the undeliverable reply and keeps serving its inbox.
        let resp: types_kv::Response = router.send(1, "/app/read", "foo2".to_string()).await.unwrap();
        println!("read resp: {:#?}", resp);
        assert_eq!(resp.value.map(|v| v.value).as_deref(), Some("bar2"));
    }

    tracing::info!(%snapshot_log_id, "=== build the snapshot and purge node 1's logs so node 2 must install it");
    {
        raft1.trigger().snapshot().await.expect("trigger snapshot on node 1");
        let wait = raft1.wait(timeout);
        wait.snapshot(snapshot_log_id, "node 1 builds the snapshot")
            .await
            .expect("node 1 must build the snapshot");
        wait.purged(Some(snapshot_log_id), "node 1 purges the snapshotted logs")
            .await
            .expect("node 1 must purge the snapshotted logs");
    }

    tracing::info!(%snapshot_log_id, "=== add node 2 as a learner and wait for it to install the snapshot");
    {
        let node = BasicNode { addr: "".to_string() };
        raft1.add_learner(2, node, false).await.expect("add node 2 as a learner");
        let wait = raft2.wait(timeout);
        wait.snapshot(snapshot_log_id, "node 2 installs the snapshot")
            .await
            .expect("node 2 must install the snapshot");
        wait.purged(Some(snapshot_log_id), "node 2 advances its purge boundary")
            .await
            .expect("node 2 must advance its purge boundary");
    }

    tracing::info!(%snapshot_log_id, "=== verify the values installed in node 2's state machine");
    {
        // Read local state because the linearizable read endpoint requires a leader.
        let state_machine = state_machine2.state_machine.lock().await;
        for (key, expected) in [("foo1", "bar1"), ("foo2", "bar2")] {
            let actual = state_machine.data.get(key).map(|v| v.value.as_str());
            assert_eq!(Some(expected), actual, "node 2's installed value for {key}");
        }
    }
}
