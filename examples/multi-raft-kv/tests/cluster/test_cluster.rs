//! Integration test for Multi-Raft KV store with 3 groups.
//!
//! This test demonstrates the TRUE Multi-Raft pattern:
//! - Each Node has ONE shared connection (not per-group connections)
//! - Multiple Raft groups share this connection
//! - Messages are routed to the correct group based on group_id

use std::backtrace::Backtrace;
use std::collections::BTreeMap;
use std::future::pending;
use std::io::Cursor;
use std::panic::PanicHookInfo;
use std::sync::atomic::Ordering;
use std::time::Duration;

use futures::StreamExt;
use futures::channel::mpsc;
use futures::channel::oneshot;
use multi_raft_kv::GroupId;
use multi_raft_kv::Raft;
use multi_raft_kv::StateMachineStore;
use multi_raft_kv::TypeConfig;
use multi_raft_kv::append_batcher::AppendBatcher;
use multi_raft_kv::create_node;
use multi_raft_kv::encode;
use multi_raft_kv::groups;
use multi_raft_kv::network::NodeNetwork;
use multi_raft_kv::router::NodeMessage;
use multi_raft_kv::router::Router;
use multi_raft_kv::typ::RaftError;
use multi_raft_kv::typ::Snapshot;
use multi_raft_kv::typ::SnapshotMeta;
use multi_raft_kv::typ::SnapshotResponse;
use multi_raft_kv::typ::StreamingError;
use multi_raft_kv::typ::Vote;
use openraft::BasicNode;
use openraft::async_runtime::WatchReceiver;
use openraft::error::ReplicationClosed;
use openraft::network::RPCOption;
use openraft::type_config::TypeConfigExt;
use openraft_multi::GroupRouter;
use tracing_subscriber::EnvFilter;
use types_kv::VersionedValue;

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

/// Test Multi-Raft cluster with 3 groups and 2 nodes.
#[test]
fn test_multi_raft_cluster() {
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

        // Shared router - this is where connection sharing happens
        let router = Router::new();
        let group_ids = groups::all();

        // Create nodes - each node has ONE connection, multiple groups
        let node1 = create_node(1, &group_ids, router.clone()).await;
        let node2 = create_node(2, &group_ids, router.clone()).await;

        // Get Raft handles before moving nodes into tasks
        let node1_rafts: Vec<_> = group_ids.iter().map(|g| node1.get_raft(g).unwrap().clone()).collect();
        let node2_rafts: Vec<_> = group_ids.iter().map(|g| node2.get_raft(g).unwrap().clone()).collect();
        let node2_state_machines: Vec<_> = group_ids.iter().map(|g| node2.groups[g].state_machine.clone()).collect();
        let node1_batcher = node1.batcher.clone();

        // Spawn node message handlers (one per node, not per group!)
        TypeConfig::spawn(node1.run());
        TypeConfig::spawn(node2.run());

        run_test(
            &router,
            &node1_rafts,
            &node2_rafts,
            &node2_state_machines,
            &node1_batcher,
            &group_ids,
        )
        .await;
    });
}

async fn run_test(
    router: &Router,
    node1_rafts: &[Raft],
    node2_rafts: &[Raft],
    node2_state_machines: &[StateMachineStore],
    node1_batcher: &AppendBatcher,
    group_ids: &[GroupId],
) {
    // Wait for servers to start up
    TypeConfig::sleep(Duration::from_millis(200)).await;

    println!("\n╔════════════════════════════════════════════════════════════════════╗");
    println!("║   Multi-Raft Test: 3 groups, 2 nodes, CONNECTION SHARING          ║");
    println!("╚════════════════════════════════════════════════════════════════════╝\n");

    // =========================================================================
    // Initialize each group with node 1 as leader
    // =========================================================================
    println!("=== Initializing 3 Raft groups (all on Node 1) ===\n");

    for (i, raft) in node1_rafts.iter().enumerate() {
        let mut nodes = BTreeMap::new();
        nodes.insert(1u64, BasicNode { addr: "".to_string() });
        raft.initialize(nodes).await.unwrap();
        println!("  ✓ Group '{}' initialized on Node 1", group_ids[i]);

        // Start the groups' leadership 100 ms apart, as elections at different times would. Their
        // heartbeats then share batches only because the node's timer triggers them together.
        TypeConfig::sleep(Duration::from_millis(100)).await;
    }

    TypeConfig::sleep(Duration::from_millis(500)).await;

    // =========================================================================
    // Add Node 2 as learner for each group
    // =========================================================================
    println!("\n=== Adding Node 2 as learner to all groups ===\n");

    for (i, raft) in node1_rafts.iter().enumerate() {
        let node = BasicNode { addr: "".to_string() };
        raft.add_learner(2, node, true).await.unwrap();
        println!("  ✓ Group '{}': Node 2 added as learner", group_ids[i]);
    }

    TypeConfig::sleep(Duration::from_millis(500)).await;

    // =========================================================================
    // Write data to each group
    // =========================================================================
    println!("\n=== Writing data to each group ===\n");

    // The key-value pairs written to each group, in the order of `group_ids`.
    let group_writes = [
        [("user:1", "Alice"), ("user:2", "Bob")],
        [("order:1001", "pending"), ("order:1002", "shipped")],
        [("product:A", "Widget"), ("product:B", "Gadget")],
    ];

    // The value each write stores in its group: the written value, versioned by the write's log
    // index in that group.
    let mut expected: Vec<Vec<(&str, VersionedValue)>> = Vec::new();
    for ((group_id, raft), writes) in group_ids.iter().zip(node1_rafts).zip(&group_writes) {
        let mut group_expected = Vec::new();
        for (key, value) in writes {
            let written = raft.client_write(types_kv::Request::set(*key, *value)).await.unwrap();
            let stored = VersionedValue {
                value: value.to_string(),
                version: written.log_id.index,
            };
            group_expected.push((*key, stored));
        }
        println!("  ✓ Group '{}': wrote {:?}", group_id, writes);
        expected.push(group_expected);
    }

    // =========================================================================
    // Verify replication
    // =========================================================================
    println!("\n=== Verifying replication to Node 2 ===\n");

    // Membership entries leave node 2 with an applied index before the writes, so wait for the
    // index of each group's last write, then read that group's state machine on node 2.
    let timeout = Some(Duration::from_secs(10));
    for (i, group_id) in group_ids.iter().enumerate() {
        let (_, last_stored) = expected[i].last().unwrap();
        let metrics = node2_rafts[i]
            .wait(timeout)
            .applied_index_at_least(
                Some(last_stored.version),
                format!("node 2 applies the last write of group {}", group_id),
            )
            .await
            .unwrap();
        println!(
            "  Group '{}' on Node 2: last_applied={:?}",
            group_id, metrics.last_applied
        );

        let state_machine = &node2_state_machines[i];
        for (j, group_expected) in expected.iter().enumerate() {
            for (key, stored) in group_expected {
                let want = (i == j).then(|| stored.clone());
                let got = state_machine.get(key).await;
                assert_eq!(
                    want, got,
                    "group {} on node 2 holds key {} only when it was written to this group",
                    group_id, key
                );
            }
        }
    }

    // =========================================================================
    // Read through the node's read endpoint
    // =========================================================================
    println!("\n=== Reading user:1 through Node 1's /app/read ===\n");

    // The read waits for Node 1 to apply its read log ID, then returns the stored value.
    let resp: types_kv::Response = router.send(1, &group_ids[0], "/app/read", "user:1".to_string()).await.unwrap();
    let value = resp.value.map(|v| v.value);
    println!("  ✓ Group 'users': user:1={:?}", value);
    assert_eq!(value.as_deref(), Some("Alice"));

    // =========================================================================
    // Verify heartbeats share batches
    // =========================================================================
    println!("\n=== Verifying the heartbeats of all groups share batches ===\n");

    // Node 1 leads every group, and its timer triggers their heartbeats to node 2 at once.
    let stats = node1_batcher.stats();
    let batches_before = stats.batches.load(Ordering::Relaxed);
    let requests_before = stats.requests.load(Ordering::Relaxed);

    TypeConfig::sleep(Duration::from_millis(2000)).await;

    let batches = stats.batches.load(Ordering::Relaxed) - batches_before;
    let requests = stats.requests.load(Ordering::Relaxed) - requests_before;
    println!(
        "  Node 1 sent {} empty AppendEntries requests in {} batches",
        requests, batches
    );
    assert!(
        requests > batches,
        "{} groups should share batches: {} requests in {} batches",
        group_ids.len(),
        requests,
        batches
    );
}

// ============================================================================
// Test: Leader Distribution using transfer_leader
// ============================================================================

/// Test that demonstrates using transfer_leader to distribute leaders.
#[test]
fn test_leader_distribution() {
    TypeConfig::run(async {
        let router = Router::new();
        let group_ids = groups::all();

        // Create 3 nodes
        let node1 = create_node(1, &group_ids, router.clone()).await;
        let node2 = create_node(2, &group_ids, router.clone()).await;
        let node3 = create_node(3, &group_ids, router.clone()).await;

        let node1_rafts: Vec<_> = group_ids.iter().map(|g| node1.get_raft(g).unwrap().clone()).collect();
        let node2_rafts: Vec<_> = group_ids.iter().map(|g| node2.get_raft(g).unwrap().clone()).collect();
        let node3_rafts: Vec<_> = group_ids.iter().map(|g| node3.get_raft(g).unwrap().clone()).collect();

        TypeConfig::spawn(node1.run());
        TypeConfig::spawn(node2.run());
        TypeConfig::spawn(node3.run());

        run_leader_distribution_test(&node1_rafts, &node2_rafts, &node3_rafts, &group_ids).await;
    });
}

async fn run_leader_distribution_test(
    node1_rafts: &[Raft],
    node2_rafts: &[Raft],
    node3_rafts: &[Raft],
    group_ids: &[GroupId],
) {
    TypeConfig::sleep(Duration::from_millis(200)).await;

    println!("\n╔════════════════════════════════════════════════════════════════════╗");
    println!("║   Leader Distribution Test using transfer_leader                  ║");
    println!("╚════════════════════════════════════════════════════════════════════╝\n");

    // Initialize all groups on Node 1 with all 3 nodes as voters
    println!("=== Initializing all groups with 3 voters ===\n");

    let all_nodes = {
        let mut nodes = BTreeMap::new();
        nodes.insert(1u64, BasicNode { addr: "".to_string() });
        nodes.insert(2u64, BasicNode { addr: "".to_string() });
        nodes.insert(3u64, BasicNode { addr: "".to_string() });
        nodes
    };

    for (i, raft) in node1_rafts.iter().enumerate() {
        raft.initialize(all_nodes.clone()).await.unwrap();
        println!("  ✓ Group '{}' initialized (voters: 1, 2, 3)", group_ids[i]);
    }

    TypeConfig::sleep(Duration::from_millis(1000)).await;

    // Transfer leaders to distribute load
    println!("\n=== Using transfer_leader to distribute leaders ===\n");

    // orders -> Node 2
    println!("  → Transferring 'orders' leader to Node 2...");
    node1_rafts[1].trigger().transfer_leader(2).await.unwrap();
    TypeConfig::sleep(Duration::from_millis(1000)).await;

    // products -> Node 3
    println!("  → Transferring 'products' leader to Node 3...");
    node1_rafts[2].trigger().transfer_leader(3).await.unwrap();
    TypeConfig::sleep(Duration::from_millis(1000)).await;

    // Verify distribution
    println!("\n=== Verifying leader distribution ===\n");

    let users_leader = node1_rafts[0].metrics().borrow_watched().current_leader;
    let orders_leader = node2_rafts[1].metrics().borrow_watched().current_leader;
    let products_leader = node3_rafts[2].metrics().borrow_watched().current_leader;

    println!("  Group 'users':    leader = {:?}", users_leader);
    println!("  Group 'orders':   leader = {:?}", orders_leader);
    println!("  Group 'products': leader = {:?}", products_leader);

    assert_eq!(users_leader, Some(1), "users leader should be Node 1");
    assert_eq!(orders_leader, Some(2), "orders leader should be Node 2");
    assert_eq!(products_leader, Some(3), "products leader should be Node 3");
}

// ============================================================================
// Test: Snapshot transfer cancellation
// ============================================================================

/// A snapshot transfer returns the target's reply once the target answers. It returns `Closed`
/// when replication closes while the target holds the request without answering, or before the
/// target receives the request, although the target stays registered.
#[test]
fn test_full_snapshot_cancel() {
    TypeConfig::run(async {
        let router = Router::new();
        // With no buffer, a send to node 2 waits until node 2 receives the message.
        let (tx, mut rx) = mpsc::channel::<NodeMessage>(0);
        router.register_node(2, tx);

        let network = NodeNetwork::new(router.clone(), AppendBatcher::spawn(router.clone()));
        let group_id = groups::USERS.to_string();
        let vote = Vote::new(1, 1);
        let snapshot = || Snapshot {
            meta: SnapshotMeta::default(),
            snapshot: Cursor::new(vec![7; 16]),
        };
        let option = || RPCOption::new(Duration::from_secs(1));
        let closed = || ReplicationClosed::new("closed by the test");

        tracing::info!("--- node 2 answers the snapshot, so node 1 returns node 2's response");
        {
            let target_vote = Vote::new(2, 2);
            let target = async {
                let msg = rx.next().await.unwrap();
                assert_eq!(Some(group_id.clone()), msg.group_id);
                assert_eq!("/raft/snapshot", msg.path);
                let resp: Result<SnapshotResponse, RaftError> = Ok(SnapshotResponse::new(target_vote));
                msg.response_tx.send(Ok(encode(resp))).unwrap();
            };

            let transfer = network.full_snapshot(2, group_id.clone(), vote, snapshot(), pending(), option());
            let (result, ()) = futures::join!(transfer, target);

            assert_eq!(SnapshotResponse::new(target_vote), result.unwrap());
        }

        tracing::info!("--- replication closes while node 2 holds the request, so node 1 returns Closed");
        {
            let (close_tx, close_rx) = oneshot::channel::<()>();
            let cancel = async move {
                close_rx.await.ok();
                closed()
            };
            // Keep the request, and with it the reply sender, so that the reply stays pending.
            let target = async {
                let msg = rx.next().await.unwrap();
                close_tx.send(()).unwrap();
                msg
            };

            let transfer = network.full_snapshot(2, group_id.clone(), vote, snapshot(), cancel, option());
            let transfer = TypeConfig::timeout(Duration::from_secs(10), transfer);
            let (result, msg) = futures::join!(transfer, target);

            let result = result.expect("full_snapshot() must return once replication closes");
            assert_eq!(StreamingError::Closed(closed()), result.unwrap_err());
            assert!(msg.response_tx.is_canceled(), "node 1 no longer waits for the reply");
        }

        tracing::info!("--- replication closes before node 2 receives the request, so node 1 returns Closed");
        {
            let cancel = async move {
                TypeConfig::sleep(Duration::from_millis(100)).await;
                closed()
            };

            let transfer = network.full_snapshot(2, group_id.clone(), vote, snapshot(), cancel, option());
            let result = TypeConfig::timeout(Duration::from_secs(10), transfer).await;

            let result = result.expect("full_snapshot() must return once replication closes");
            assert_eq!(StreamingError::Closed(closed()), result.unwrap_err());
            assert!(router.has_node(2), "node 2 stays registered");

            let msg = rx.try_recv().expect("the request waits in node 2's inbox");
            assert!(msg.response_tx.is_canceled(), "node 1 no longer waits for the reply");
        }
    });
}
