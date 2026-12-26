use std::backtrace::Backtrace;
use std::collections::BTreeMap;
use std::collections::BTreeSet;
use std::io::ErrorKind;
use std::panic::PanicHookInfo;
use std::rc::Rc;
use std::time::Duration;

use futures::SinkExt;
use futures::StreamExt;
use futures::channel::mpsc;
use futures::channel::oneshot;
use futures::future::pending;
use maplit::btreemap;
use maplit::btreeset;
use openraft::BasicNode;
use openraft::RaftNetworkFactory;
use openraft::RaftSnapshotBuilder;
use openraft::error::Infallible;
use openraft::errors::RemoteError;
use openraft::errors::ReplicationClosed;
use openraft::errors::Unreachable;
use openraft::network::RPCOption;
use openraft::network::v2::RaftNetworkV2;
use openraft::storage::RaftStateMachine;
use openraft::type_config::TypeConfigExt;
use openraft::vote::RaftLeaderId;
use raft_kv_memstore_single_threaded::NodeId;
use raft_kv_memstore_single_threaded::SnapshotData;
use raft_kv_memstore_single_threaded::StateMachineStore;
use raft_kv_memstore_single_threaded::TypeConfig;
use raft_kv_memstore_single_threaded::encode;
use raft_kv_memstore_single_threaded::router::Router;
use raft_kv_memstore_single_threaded::start_raft;
use raft_kv_memstore_single_threaded::store::Request;
use raft_kv_memstore_single_threaded::store::StateMachineData;
use raft_kv_memstore_single_threaded::typ::ClientWriteError;
use raft_kv_memstore_single_threaded::typ::ClientWriteResponse;
use raft_kv_memstore_single_threaded::typ::Fatal;
use raft_kv_memstore_single_threaded::typ::ForwardToLeader;
use raft_kv_memstore_single_threaded::typ::InitializeError;
use raft_kv_memstore_single_threaded::typ::LeaderId;
use raft_kv_memstore_single_threaded::typ::LinearizableReadError;
use raft_kv_memstore_single_threaded::typ::LogId;
use raft_kv_memstore_single_threaded::typ::Membership;
use raft_kv_memstore_single_threaded::typ::RPCError;
use raft_kv_memstore_single_threaded::typ::RaftError;
use raft_kv_memstore_single_threaded::typ::RaftMetrics;
use raft_kv_memstore_single_threaded::typ::Snapshot;
use raft_kv_memstore_single_threaded::typ::SnapshotMeta;
use raft_kv_memstore_single_threaded::typ::SnapshotResponse;
use raft_kv_memstore_single_threaded::typ::StoredMembership;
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

/// A caller that drops its reply receiver ends only its own request: the node keeps serving the
/// requests that follow.
#[test]
fn test_dropped_reply_receiver() {
    TypeConfig::run(async {
        let router = Router::default();
        TypeConfig::spawn(start_raft(NodeId::new(1), router.clone()));

        tracing::info!("--- wait for node 1 to register its inbox in the router");
        let mut inbox = {
            let registered = async {
                loop {
                    if let Some(tx) = router.targets.borrow().get(&NodeId::new(1)) {
                        return tx.clone();
                    }
                    TypeConfig::sleep(Duration::from_millis(10)).await;
                }
            };
            TypeConfig::timeout(Duration::from_secs(10), registered).await.unwrap()
        };

        tracing::info!("--- node 1 gets a metrics request whose caller already dropped its receiver");
        {
            let (resp_tx, resp_rx) = oneshot::channel();
            drop(resp_rx);
            inbox.send(("/mng/metrics".to_string(), encode(()), resp_tx)).await.unwrap();
        }

        tracing::info!("--- the next metrics request to node 1 still gets node 1's reply");
        {
            let request = router.send::<(), RaftMetrics, Infallible>(NodeId::new(1), "/mng/metrics", ());
            let metrics = TypeConfig::timeout(Duration::from_secs(10), request).await.unwrap().unwrap();
            assert_eq!(NodeId::new(1), metrics.id);
        }
    });
}

/// Dropping the last sender of a node's inbox is the node's normal shutdown: `start_raft`
/// returns `Ok`.
#[test]
fn test_inbox_closed() {
    TypeConfig::run(async {
        let router = Router::default();
        let node = TypeConfig::spawn(start_raft(NodeId::new(1), router.clone()));

        tracing::info!("--- wait for node 1 to register its inbox in the router");
        {
            let registered = async {
                while !router.targets.borrow().contains_key(&NodeId::new(1)) {
                    TypeConfig::sleep(Duration::from_millis(10)).await;
                }
            };
            TypeConfig::timeout(Duration::from_secs(10), registered).await.unwrap();
        }

        tracing::info!("--- drop node 1's last inbox sender, so start_raft returns Ok");
        {
            let tx = router.targets.borrow_mut().remove(&NodeId::new(1));
            drop(tx);

            let res = TypeConfig::timeout(Duration::from_secs(10), node).await.unwrap().unwrap();
            res.unwrap();
        }
    });
}

/// A snapshot built by one store installs on another, but either metadata mismatch leaves both
/// the target state machine and its current snapshot unchanged.
#[test]
fn test_install_snapshot_metadata() {
    TypeConfig::run(async {
        let mut source = Rc::<StateMachineStore>::default();
        let mut target = Rc::<StateMachineStore>::default();
        let leader_id = LeaderId::new(1, NodeId::new(1)).to_committed();
        let state_at = |index, voter, value: &str| {
            let log_id = LogId::new(leader_id, index);
            let membership = Membership::new_with_defaults(vec![btreeset![NodeId::new(voter)]], []);
            StateMachineData {
                last_applied: Some(log_id),
                last_membership: StoredMembership::new(Some(log_id), membership),
                data: btreemap! {"key".to_string() => value.to_string()},
            }
        };

        tracing::info!(index = 1, "--- build and install a snapshot with matching metadata");
        let previous = {
            *source.state_machine.borrow_mut() = state_at(1, 1, "old");
            let snapshot = source.build_snapshot().await.unwrap();
            target.install_snapshot(&snapshot.meta, snapshot.snapshot.clone()).await.unwrap();
            let applied = target.applied_state().await.unwrap();
            assert_eq!(
                snapshot.meta.last_log_id,
                applied.last_applied.map(|entry| entry.log_id)
            );
            assert_eq!(
                snapshot.meta.last_membership.clone().try_into_entry(Default::default()).unwrap(),
                applied.last_membership
            );
            assert_eq!("old", target.state_machine.borrow().data["key"]);
            snapshot
        };

        tracing::info!(index = 2, "--- build a newer snapshot with different state and voters");
        let incoming = {
            *source.state_machine.borrow_mut() = state_at(2, 2, "new");
            source.build_snapshot().await.unwrap()
        };
        let wrong_log_id = SnapshotMeta {
            last_log_id: previous.meta.last_log_id,
            ..incoming.meta.clone()
        };
        let wrong_membership = SnapshotMeta {
            last_membership: StoredMembership::new(
                incoming.meta.last_log_id,
                previous.meta.last_membership.membership().clone(),
            ),
            ..incoming.meta.clone()
        };

        for (field, meta) in [("last_log_id", wrong_log_id), ("last_membership", wrong_membership)] {
            tracing::info!(field, "--- reject the mismatch without changing state or snapshot");
            {
                let result = target.install_snapshot(&meta, incoming.snapshot.clone()).await;
                assert_eq!(
                    ErrorKind::InvalidData,
                    result.expect_err(field).kind(),
                    "mismatched {field}"
                );
                let applied = target.applied_state().await.unwrap();
                assert_eq!(
                    previous.meta.last_log_id,
                    applied.last_applied.map(|entry| entry.log_id)
                );
                assert_eq!(
                    previous.meta.last_membership.clone().try_into_entry(Default::default()).unwrap(),
                    applied.last_membership
                );
                assert_eq!("old", target.state_machine.borrow().data["key"]);
                let current = target.get_current_snapshot().await.unwrap().unwrap();
                assert_eq!(previous.meta, current.meta);
                assert_eq!(previous.snapshot.get_ref(), current.snapshot.get_ref());
            }
        }
    });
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

/// A request that cannot reach its node returns `Unreachable` instead of panicking: the node is not
/// registered, its inbox is closed, or it drops the request without a reply.
#[test]
fn test_send_to_unreachable_node() {
    TypeConfig::run(async {
        let router = Router::default();

        tracing::info!("--- send to node 2, which never registered an inbox");
        {
            let res = router.send::<(), RaftMetrics, Infallible>(NodeId::new(2), "/mng/metrics", ()).await;

            assert_eq!(
                "Unreachable node: cannot send /mng/metrics to node 2: the node is not registered",
                res.unwrap_err().to_string()
            );
        }

        tracing::info!("--- send to node 2 after its inbox closed");
        {
            let (tx, rx) = mpsc::channel(1);
            router.targets.borrow_mut().insert(NodeId::new(2), tx);
            drop(rx);

            let res = router.send::<(), RaftMetrics, Infallible>(NodeId::new(2), "/mng/metrics", ()).await;

            assert_eq!(
                "Unreachable node: cannot send /mng/metrics to node 2: send failed because receiver is gone",
                res.unwrap_err().to_string()
            );
        }

        tracing::info!("--- node 2 takes the request and drops it without a reply");
        {
            let (tx, mut rx) = mpsc::channel(1);
            router.targets.borrow_mut().insert(NodeId::new(2), tx);
            let target = async move {
                let (_path, _payload, resp_tx) = rx.next().await.unwrap();
                drop(resp_tx);
            };

            let request = router.send::<(), RaftMetrics, Infallible>(NodeId::new(2), "/mng/metrics", ());
            let (res, ()) = futures::join!(request, target);

            assert_eq!(
                "Unreachable node: node 2 dropped the /mng/metrics request without a reply",
                res.unwrap_err().to_string()
            );
        }
    });
}

/// A registered node's reply keeps its mapping: a value returns `Ok`, an API error returns
/// `RemoteError`, and a fatal error returns `Unreachable`.
#[test]
fn test_send_returns_reply() {
    TypeConfig::run(async {
        let router = Router::default();
        let (tx, mut rx) = mpsc::channel(1);
        router.targets.borrow_mut().insert(NodeId::new(2), tx);

        let read =
            || router.send::<String, String, LinearizableReadError>(NodeId::new(2), "/app/read", "foo".to_string());

        tracing::info!("--- node 2 replies with a value, so the router returns it");
        {
            let target = async {
                let (path, _payload, resp_tx) = rx.next().await.unwrap();
                assert_eq!("/app/read", path);
                let resp: Result<String, RaftError<LinearizableReadError>> = Ok("bar".to_string());
                resp_tx.send(encode(resp)).unwrap();
            };

            let (res, ()) = futures::join!(read(), target);

            assert_eq!("bar", res.unwrap());
        }

        tracing::info!("--- node 2 replies with an API error, so the router returns RemoteError");
        {
            let api_err = LinearizableReadError::ForwardToLeader(ForwardToLeader::empty());
            let target = async {
                let (_path, _payload, resp_tx) = rx.next().await.unwrap();
                let resp: Result<String, RaftError<LinearizableReadError>> = Err(RaftError::APIError(api_err.clone()));
                resp_tx.send(encode(resp)).unwrap();
            };

            let (res, ()) = futures::join!(read(), target);

            let expected: RPCError<LinearizableReadError> =
                RPCError::RemoteError(RemoteError::new(NodeId::new(2), api_err));
            assert_eq!(expected.to_string(), res.unwrap_err().to_string());
        }

        tracing::info!("--- node 2 replies with a fatal error, so the router returns Unreachable");
        {
            let target = async {
                let (_path, _payload, resp_tx) = rx.next().await.unwrap();
                let resp: Result<String, RaftError<LinearizableReadError>> = Err(RaftError::Fatal(Fatal::Stopped));
                resp_tx.send(encode(resp)).unwrap();
            };

            let (res, ()) = futures::join!(read(), target);

            let expected: RPCError<LinearizableReadError> = RPCError::Unreachable(Unreachable::new(&Fatal::Stopped));
            assert_eq!(expected.to_string(), res.unwrap_err().to_string());
        }
    });
}
