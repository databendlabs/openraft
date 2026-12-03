//! Test that a client write waiting for its quorum lets the other groups of its node go on.

use std::collections::BTreeMap;
use std::time::Duration;

use futures::SinkExt;
use futures::StreamExt;
use futures::channel::mpsc;
use futures::channel::oneshot;
use multi_raft_kv::TypeConfig;
use multi_raft_kv::create_node;
use multi_raft_kv::decode;
use multi_raft_kv::encode;
use multi_raft_kv::groups;
use multi_raft_kv::router::NodeMessage;
use multi_raft_kv::router::Router;
use multi_raft_kv::typ::ClientWriteError;
use multi_raft_kv::typ::ClientWriteResponse;
use multi_raft_kv::typ::RaftError;
use openraft::BasicNode;
use openraft::type_config::TypeConfigExt;

/// Node 1 leads group users and node 2 leads group orders, both with voters 1 and 2. A client
/// write to users through node 1's inbox waits for node 2, whose messages are held. A write to
/// orders commits only after node 1 accepts its entry through that same inbox, so node 1's
/// dispatcher has to go on receiving while the users write waits.
#[test]
fn test_waiting_write_lets_other_groups_append() {
    TypeConfig::run(async {
        let timeout = Some(Duration::from_secs(10));
        let router = Router::new();
        let users = groups::USERS.to_string();
        let orders = groups::ORDERS.to_string();
        let group_ids = vec![users.clone(), orders.clone()];

        let mut users_rafts = BTreeMap::new();
        let mut orders_rafts = BTreeMap::new();
        for node_id in [1, 2] {
            let node = create_node(node_id, &group_ids, router.clone()).await;
            users_rafts.insert(node_id, node.get_raft(&users).unwrap().clone());
            orders_rafts.insert(node_id, node.get_raft(&orders).unwrap().clone());
            TypeConfig::spawn(node.run());
        }

        tracing::info!("--- initialize users on node 1 and orders on node 2, both with voters 1 and 2");
        {
            let nodes: BTreeMap<_, _> = [1, 2].map(|id| (id, BasicNode { addr: "".to_string() })).into();
            users_rafts[&1].initialize(nodes.clone()).await.unwrap();
            orders_rafts[&2].initialize(nodes).await.unwrap();

            let users_leader = users_rafts[&1].wait(timeout);
            users_leader.current_leader(1, "node 1 leads users").await.unwrap();
            users_leader.applied_index_at_least(Some(1), "users commits its blank entry").await.unwrap();

            let orders_leader = orders_rafts[&2].wait(timeout);
            orders_leader.current_leader(2, "node 2 leads orders").await.unwrap();
            orders_leader.applied_index_at_least(Some(1), "orders commits its blank entry").await.unwrap();
        }

        tracing::info!("--- hold every message to node 2 in a proxy inbox, so that users cannot commit");
        let mut node2_tx = router.unregister_node(2).unwrap();
        let (proxy_tx, mut proxy_rx) = mpsc::channel::<NodeMessage>(1024);
        router.register_node(2, proxy_tx);

        tracing::info!("--- write to users through node 1's inbox; the write waits for node 2");
        let mut users_write_rx = {
            let mut node1_tx = router.nodes.lock().unwrap()[&1].clone();
            let (tx, mut rx) = oneshot::channel();
            node1_tx
                .send(NodeMessage {
                    group_id: Some(users.clone()),
                    path: "/app/write".to_string(),
                    payload: encode(types_kv::Request::set("user:1", "Alice")),
                    response_tx: tx,
                })
                .await
                .unwrap();

            users_rafts[&1]
                .wait(timeout)
                .log_index_at_least(Some(2), "node 1 appends the users write")
                .await
                .unwrap();

            let reply = rx.try_recv();
            assert!(
                matches!(reply, Ok(None)),
                "the users write waits for node 2, got: {:?}",
                reply
            );
            rx
        };

        tracing::info!("--- write to orders on node 2, which commits once node 1 accepts the entry through its inbox");
        {
            let write = orders_rafts[&2].client_write(types_kv::Request::set("order:1", "pending"));
            let written = TypeConfig::timeout(Duration::from_secs(10), write)
                .await
                .expect("node 1 accepts the orders entry while the users write waits")
                .unwrap();
            assert_eq!(2, written.log_id.index);

            let reply = users_write_rx.try_recv();
            assert!(
                matches!(reply, Ok(None)),
                "the users write still waits for node 2, got: {:?}",
                reply
            );
        }

        tracing::info!("--- pass on the held messages and every later one, so that users commits its write");
        TypeConfig::spawn(async move {
            while let Some(msg) = proxy_rx.next().await {
                let _ = node2_tx.send(msg).await;
            }
        });

        tracing::info!("--- node 1 replies to the users write through its own response channel");
        {
            let reply: Result<ClientWriteResponse, RaftError<ClientWriteError>> =
                decode(&users_write_rx.await.unwrap().unwrap()).unwrap();
            assert_eq!(2, reply.unwrap().log_id.index);
        }
    });
}
