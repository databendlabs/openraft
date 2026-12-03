use std::backtrace::Backtrace;
use std::collections::BTreeMap;
use std::collections::BTreeSet;
use std::panic::PanicHookInfo;
use std::time::Duration;

use futures::StreamExt;
use futures::channel::mpsc;
use futures::channel::oneshot;
use futures::future::pending;
use maplit::btreemap;
use maplit::btreeset;
use openraft::BasicNode;
use openraft::RaftNetworkFactory;
use openraft::error::Infallible;
use openraft::errors::ReplicationClosed;
use openraft::network::RPCOption;
use openraft::network::v2::RaftNetworkV2;
use openraft::type_config::TypeConfigExt;
use raft_kv_memstore_single_threaded::NodeId;
use raft_kv_memstore_single_threaded::SnapshotData;
use raft_kv_memstore_single_threaded::TypeConfig;
use raft_kv_memstore_single_threaded::encode;
use raft_kv_memstore_single_threaded::router::Router;
use raft_kv_memstore_single_threaded::start_raft;
use raft_kv_memstore_single_threaded::store::Request;
use raft_kv_memstore_single_threaded::typ::ClientWriteError;
use raft_kv_memstore_single_threaded::typ::ClientWriteResponse;
use raft_kv_memstore_single_threaded::typ::InitializeError;
use raft_kv_memstore_single_threaded::typ::LinearizableReadError;
use raft_kv_memstore_single_threaded::typ::RaftError;
use raft_kv_memstore_single_threaded::typ::RaftMetrics;
use raft_kv_memstore_single_threaded::typ::Snapshot;
use raft_kv_memstore_single_threaded::typ::SnapshotMeta;
use raft_kv_memstore_single_threaded::typ::SnapshotResponse;
use raft_kv_memstore_single_threaded::typ::StreamingError;
use raft_kv_memstore_single_threaded::typ::Vote;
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

/// Setup a cluster of 3 nodes.
/// Write to it and read from it.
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

        let router = Router::default();

        TypeConfig::spawn(start_raft(NodeId::new(1), router.clone()));
        TypeConfig::spawn(start_raft(NodeId::new(2), router.clone()));
        TypeConfig::spawn(start_raft(NodeId::new(3), router.clone()));

        run_test(router).await;
    });
}

async fn run_test(router: Router) {
    // Wait for server to start up.
    TypeConfig::sleep(Duration::from_millis(200)).await;

    // --- 1. Initialize the target node as a cluster of only one node.
    //        After init(), the single node cluster will be fully functional.

    println!("=== init single node cluster");
    router.send::<(), (), InitializeError>(NodeId::new(1), "/mng/init", ()).await.unwrap();

    println!("=== metrics after init");
    let metrics = router.send::<(), RaftMetrics, Infallible>(NodeId::new(1), "/mng/metrics", ()).await.unwrap();
    println!("metrics: {:#?}", metrics);

    // --- 2. Add node 2 and 3 to the cluster as `Learner`, to let them start to receive log
    // replication from the        leader.

    println!("=== add-learner 2");
    let resp = router
        .send::<NodeId, ClientWriteResponse, ClientWriteError>(NodeId::new(1), "/mng/add-learner", NodeId::new(2))
        .await
        .unwrap();
    println!("add-learner-2 resp: {:#?}", resp);

    println!("=== add-learner 3");
    let resp = router
        .send::<NodeId, ClientWriteResponse, ClientWriteError>(NodeId::new(1), "/mng/add-learner", NodeId::new(3))
        .await
        .unwrap();
    println!("add-learner-3 resp: {:#?}", resp);

    println!("=== metrics after add-learner");
    let metrics = router.send::<(), RaftMetrics, Infallible>(NodeId::new(1), "/mng/metrics", ()).await.unwrap();
    println!("metrics: {:#?}", metrics);

    assert_eq!(
        &vec![btreeset![NodeId::new(1)]],
        metrics.membership_config.membership().get_joint_config()
    );

    let nodes_in_cluster = metrics
        .membership_config
        .nodes()
        .map(|(nid, node)| (*nid, node.clone()))
        .collect::<BTreeMap<_, _>>();
    assert_eq!(
        btreemap! {
            NodeId::new(1) => BasicNode::new(""),
            NodeId::new(2) => BasicNode::new(""),
            NodeId::new(3) => BasicNode::new(""),
        },
        nodes_in_cluster
    );

    // --- 3. Turn the two learners to members. A member node can vote or elect itself as leader.

    println!("=== change-membership to 1,2,3");
    let resp = router
        .send::<BTreeSet<NodeId>, ClientWriteResponse, ClientWriteError>(
            NodeId::new(1),
            "/mng/change-membership",
            btreeset![NodeId::new(1), NodeId::new(2), NodeId::new(3),],
        )
        .await
        .unwrap();
    println!("change-membership resp: {:#?}", resp);

    // --- After change-membership, some cluster state will be seen in the metrics.
    //
    // ```text
    // metrics: RaftMetrics {
    //   current_leader: Some(1),
    //   membership_config: StoredMembership {
    //        log_id: LogId { leader_id: LeaderId { term: 1, node_id: 1 }, index: 8 },
    //        membership: Membership { learners: {}, configs: [{1, 2, 3}] }
    //   },
    //   leader_metrics: Some(LeaderMetrics { replication: {
    //     2: ReplicationMetrics { matched: Some(LogId { leader_id: LeaderId { term: 1, node_id: 1 }, index: 7 }) },
    //     3: ReplicationMetrics { matched: Some(LogId { leader_id: LeaderId { term: 1, node_id: 1 }, index: 8 }) }} })
    // }
    // ```

    println!("=== metrics after change-member");
    let metrics = router.send::<(), RaftMetrics, Infallible>(NodeId::new(1), "/mng/metrics", ()).await.unwrap();
    println!("metrics: {:#?}", metrics);
    assert_eq!(
        &vec![btreeset![NodeId::new(1), NodeId::new(2), NodeId::new(3)]],
        metrics.membership_config.membership().get_joint_config()
    );

    // --- Try to write some application data through the leader.

    println!("=== write `foo=bar`");
    let resp = router
        .send::<Request, ClientWriteResponse, ClientWriteError>(
            NodeId::new(1),
            "/app/write",
            Request::set("foo", "bar"),
        )
        .await
        .unwrap();
    println!("write resp: {:#?}", resp);

    // --- Wait for a while to let the replication get done.

    TypeConfig::sleep(Duration::from_millis(1_000)).await;

    // --- Read it

    println!("=== read `foo` on node 1");
    let resp = router
        .send::<String, String, LinearizableReadError>(NodeId::new(1), "/app/read", "foo".to_string())
        .await
        .unwrap();
    println!("read resp: {:#?}", resp);
    assert_eq!("bar", resp);
}

/// A snapshot transfer returns the target's reply once the target answers, and returns `Closed`
/// when replication closes while the reply is still pending.
#[test]
fn test_full_snapshot_cancel() {
    TypeConfig::run(async {
        let router = Router::default();
        let (tx, mut rx) = mpsc::channel(1);
        router.targets.borrow_mut().insert(NodeId::new(2), tx);

        let mut connection = router.clone().new_client(NodeId::new(2), &BasicNode::default()).await;
        let vote = Vote::new(1, NodeId::new(1));
        let snapshot = || Snapshot {
            meta: SnapshotMeta::default(),
            snapshot: SnapshotData::new(vec![7; 16]),
        };
        let option = RPCOption::new(Duration::from_secs(1));

        tracing::info!("--- node 2 answers the snapshot, so node 1 returns node 2's response");
        {
            let target_vote = Vote::new(2, NodeId::new(2));
            let target = async {
                let (path, _payload, resp_tx) = rx.next().await.unwrap();
                assert_eq!("/raft/snapshot", path);
                let resp: Result<SnapshotResponse, RaftError> = Ok(SnapshotResponse::new(target_vote));
                resp_tx.send(encode(resp)).unwrap();
            };

            let transfer = connection.full_snapshot(vote, snapshot(), pending(), option.clone());
            let (result, ()) = futures::join!(transfer, target);

            assert_eq!(SnapshotResponse::new(target_vote), result.unwrap());
        }

        tracing::info!("--- replication closes while node 2 holds the reply, so node 1 returns Closed");
        {
            let (close_tx, close_rx) = oneshot::channel::<()>();
            let cancel = async move {
                close_rx.await.ok();
                ReplicationClosed::new("closed by the test")
            };
            // Keep the request, and with it the reply sender, so that the reply stays pending.
            let target = async {
                let request = rx.next().await.unwrap();
                close_tx.send(()).unwrap();
                request
            };

            let transfer = connection.full_snapshot(vote, snapshot(), cancel, option);
            let transfer = TypeConfig::timeout(Duration::from_secs(10), transfer);
            let (result, _request) = futures::join!(transfer, target);

            let expected = StreamingError::Closed(ReplicationClosed::new("closed by the test"));
            assert_eq!(expected, result.unwrap().unwrap_err());
        }
    });
}
