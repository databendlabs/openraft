//! Test a leader transfer to a node that lacks the leader's last log entry.

use std::collections::BTreeMap;
use std::time::Duration;

use futures::SinkExt;
use futures::StreamExt;
use futures::channel::mpsc;
use futures::channel::oneshot;
use multi_raft_kv::TypeConfig;
use multi_raft_kv::create_node;
use multi_raft_kv::decode;
use multi_raft_kv::groups;
use multi_raft_kv::router::NodeMessage;
use multi_raft_kv::router::Router;
use multi_raft_kv::typ::Infallible;
use multi_raft_kv::typ::RaftError;
use multi_raft_kv::typ::RaftMetrics;
use openraft::BasicNode;
use openraft::async_runtime::WatchReceiver;
use openraft::raft::TransferLeaderRequest;
use openraft::raft::TransferLeaderResponse;
use openraft::type_config::TypeConfigExt;

/// The designated successor accepts a transfer only after it has flushed the leader's last log
/// entry. Here that entry reaches the successor through its node's inbox after the transfer
/// request, so the node's dispatcher has to go on receiving while the transfer waits.
#[test]
fn test_transfer_leader_to_lagging_node() {
    TypeConfig::run(async {
        let timeout = Some(Duration::from_secs(10));
        let router = Router::new();
        let users = groups::USERS.to_string();
        let orders = groups::ORDERS.to_string();
        let group_ids = vec![users.clone(), orders.clone()];

        let mut rafts = BTreeMap::new();
        for node_id in [1, 2, 3] {
            let node = create_node(node_id, &group_ids, router.clone()).await;
            rafts.insert(node_id, node.get_raft(&users).unwrap().clone());
            TypeConfig::spawn(node.run());
        }
        let leader = &rafts[&1];
        let successor = &rafts[&2];

        tracing::info!("--- initialize group users with voters 1, 2, 3; node 1 becomes its leader");
        {
            let nodes: BTreeMap<_, _> = [1, 2, 3].map(|id| (id, BasicNode { addr: "".to_string() })).into();
            leader.initialize(nodes).await.unwrap();
            leader.wait(timeout).current_leader(1, "node 1 leads users").await.unwrap();
            successor.wait(timeout).log_index_at_least(Some(1), "node 2 has the blank entry").await.unwrap();
        }

        tracing::info!("--- hold every message to node 2 in a proxy inbox, then write through nodes 1 and 3");
        let node2_tx = router.unregister_node(2).unwrap();
        let (proxy_tx, mut proxy_rx) = mpsc::channel::<NodeMessage>(1024);
        router.register_node(2, proxy_tx);

        let written = leader.client_write(types_kv::Request::set("user:1", "Alice")).await.unwrap().log_id;

        tracing::info!(
            "--- transfer users to node 2, which lacks the written log index {}",
            written.index
        );
        let (transfer_msg, held) = {
            leader.trigger().transfer_leader(2).await.unwrap();

            let mut held = vec![];
            let transfer_msg = TypeConfig::timeout(Duration::from_secs(10), async {
                loop {
                    let msg = proxy_rx.next().await.unwrap();
                    if msg.path == "/raft/transfer_leader" {
                        break msg;
                    }
                    held.push(msg);
                }
            })
            .await
            .expect("node 1 sends a transfer request to node 2");

            let req: TransferLeaderRequest<TypeConfig> = decode(&transfer_msg.payload).unwrap();
            assert_eq!(Some(&users), transfer_msg.group_id.as_ref());
            assert_eq!(&2, req.to_node_id());
            assert_eq!(Some(&written), req.last_log_id());

            let last_log_index = successor.metrics().borrow_watched().last_log_index;
            assert!(
                last_log_index < Some(written.index),
                "node 2 must lack log index {}, has {:?}",
                written.index,
                last_log_index
            );

            (transfer_msg, held)
        };

        tracing::info!("--- deliver the transfer request to node 2 ahead of the held messages");
        let NodeMessage {
            group_id,
            path,
            payload,
            response_tx: leader_response_tx,
        } = transfer_msg;
        let (transfer_tx, mut transfer_rx) = oneshot::channel();
        node2_tx
            .clone()
            .send(NodeMessage {
                group_id,
                path,
                payload,
                response_tx: transfer_tx,
            })
            .await
            .unwrap();

        tracing::info!("--- node 2 answers a request for group orders while the transfer waits");
        {
            let (tx, rx) = oneshot::channel();
            node2_tx
                .clone()
                .send(NodeMessage {
                    group_id: Some(orders.clone()),
                    path: "/mng/metrics".to_string(),
                    payload: String::new(),
                    response_tx: tx,
                })
                .await
                .unwrap();

            let metrics: Result<RaftMetrics, Infallible> = decode(&rx.await.unwrap().unwrap()).unwrap();
            assert_eq!(2, metrics.unwrap().id);

            let transfer = transfer_rx.try_recv();
            assert!(
                matches!(transfer, Ok(None)),
                "the transfer waits for log index {}, got: {:?}",
                written.index,
                transfer
            );
        }

        tracing::info!(
            "--- release the held messages, then pass on every later one, so that node 2 receives log index {}",
            written.index
        );
        TypeConfig::spawn({
            let mut node2_tx = node2_tx.clone();
            async move {
                // A message that node 2 no longer receives fails its sender as unreachable.
                for msg in held {
                    let _ = node2_tx.send(msg).await;
                }
                while let Some(msg) = proxy_rx.next().await {
                    let _ = node2_tx.send(msg).await;
                }
            }
        });

        tracing::info!(
            "--- node 2 accepts the transfer once it has flushed log index {}",
            written.index
        );
        {
            let response = transfer_rx.await.unwrap();
            let res: Result<TransferLeaderResponse<TypeConfig>, RaftError> =
                decode(response.as_ref().unwrap()).unwrap();
            assert_eq!(Ok(Ok(())), res);

            // Node 1 may have stopped waiting for the response.
            let _ = leader_response_tx.send(response);
        }

        tracing::info!("--- node 2 becomes the leader of group users");
        successor.wait(timeout).current_leader(2, "node 2 leads users").await.unwrap();
    });
}
