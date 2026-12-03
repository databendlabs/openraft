use std::backtrace::Backtrace;
use std::panic::PanicHookInfo;
use std::time::Duration;

use app_http::AddLearnerRequest;
use app_http::Client;
use openraft::ServerState;
use openraft::type_config::TypeConfigExt;
use raft_kv_memstore_network_v1::Raft;
use raft_kv_memstore_network_v1::TypeConfig;
use raft_kv_memstore_network_v1::new_raft_node;
use raft_kv_memstore_network_v1::run_raft_node;
use tracing_subscriber::EnvFilter;

/// Deadline for each snapshot or purge boundary to show in a node's metrics.
const TIMEOUT: Option<Duration> = Some(Duration::from_secs(10));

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

/// This test shows how to transfer a snapshot from one node to another over the legacy V1
/// network:
///
/// - Setup a single node cluster, write some logs, take a snapshot;
/// - Add a learner node-2 to receive snapshot replication, via the chunked V1 API:
///   - The sending end splits the snapshot into `InstallSnapshotRequest` chunks, which the
///     `Adapter` derives from `RaftNetworkV2::full_snapshot()`;
///   - The receiving end reassembles them with `ChunkedSnapshotReceiver::install_snapshot()`, which
///     installs the snapshot once the last chunk arrives.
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

        let app1 = new_raft_node(1, api_addr(1), raft_addr(1)).await;
        let app2 = new_raft_node(2, api_addr(2), raft_addr(2)).await;

        let rafts = [app1.raft.clone(), app2.raft.clone()];

        for app in [app1, app2] {
            TypeConfig::spawn(run_raft_node(app));
        }

        run_test(&rafts).await;
    });
}

fn api_addr(node_id: u64) -> String {
    format!("127.0.0.1:21{:03}", node_id)
}

fn raft_addr(node_id: u64) -> String {
    format!("127.0.0.1:23{:03}", node_id)
}

async fn run_test(rafts: &[Raft]) {
    // Wait for server to start up.
    TypeConfig::sleep(Duration::from_millis(200)).await;

    let raft1 = &rafts[0];
    let raft2 = &rafts[1];
    let client = Client::<TypeConfig>::new(1, api_addr(1));

    println!("=== init single node cluster");
    {
        client.init().await.unwrap().unwrap();
        raft1.wait(None).state(ServerState::Leader, "wait node 1 to become leader").await.unwrap();
    }

    println!("=== write 2 logs");
    let (last_log_id, expected_foo2) = {
        let resp = client.write(&types_kv::Request::set("foo1", "bar1")).await.unwrap().unwrap();
        println!("write resp: {:#?}", resp);
        let resp = client.write(&types_kv::Request::set("foo2", "bar2")).await.unwrap().unwrap();
        println!("write resp: {:#?}", resp);
        assert_eq!(resp.log_id.index(), resp.data.value.as_ref().unwrap().version);
        (resp.log_id, resp.data)
    };

    println!("=== let node-1 take a snapshot at the last write {}", last_log_id);
    {
        raft1.trigger().snapshot().await.unwrap();

        raft1
            .wait(TIMEOUT)
            .snapshot(last_log_id, "node 1 builds a snapshot at the last write")
            .await
            .unwrap();

        // `max_in_snapshot_log_to_keep` is 0, so node 1 purges every log in the snapshot.
        let metrics = raft1
            .wait(TIMEOUT)
            .purged(Some(last_log_id), "node 1 purges the logs in its snapshot")
            .await
            .unwrap();
        println!("node 1 metrics: {:#?}", metrics);
    }

    println!("=== add-learner node-2");
    {
        let resp = client
            .add_learner(&AddLearnerRequest {
                node_id: 2,
                api_addr: api_addr(2),
                raft_addr: raft_addr(2),
            })
            .await
            .unwrap()
            .unwrap();
        println!("add-learner node-2 resp: {:#?}", resp);
    }

    println!("=== node 2 installs the snapshot at {}", last_log_id);
    {
        raft2.wait(TIMEOUT).snapshot(last_log_id, "node 2 installs the snapshot of node 1").await.unwrap();

        let metrics = raft2
            .wait(TIMEOUT)
            .purged(Some(last_log_id), "node 2 purges the logs in the installed snapshot")
            .await
            .unwrap();
        println!("node 2 metrics: {:#?}", metrics);

        let client2 = Client::<TypeConfig>::new(2, api_addr(2));
        let got = client2.read(&"foo2".to_string()).await.unwrap();
        assert_eq!(expected_foo2, got, "node 2 serves foo2 from the installed snapshot");
    }

    // In this example, the snapshot is just a copy of the state machine.
    let snapshot = raft2.get_snapshot().await.unwrap();
    println!("node 2 received snapshot: {:#?}", snapshot);
}
