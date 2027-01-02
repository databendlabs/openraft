use std::collections::BTreeMap;
use std::thread;
use std::time::Duration;

use app_http::AddLearnerRequest;
use app_http::Client;
use maplit::btreemap;
use maplit::btreeset;
use openraft::LogIdOptionExt;
use openraft::NodeInfo as Node;
use openraft::async_runtime::AsyncRuntime;
use openraft::type_config::TypeConfigExt;
use openraft::type_config::alias::AsyncRuntimeOf;
use openraft::vote::RaftLeaderId;
use raft_kv_rocksdb::TypeConfig;
use raft_kv_rocksdb::start_example_raft_node;
use raft_kv_rocksdb::typ::LogId;

use crate::node::POLL_INTERVAL;
use crate::node::TIMEOUT;
use crate::util;

/// Setup a cluster of 3 nodes.
/// Write to it and read from it.
#[test]
fn test_cluster() {
    TypeConfig::run(test_cluster_inner()).unwrap();
}

/// Wait until node `node_id` applies `write`, which committed at `log_id`.
///
/// The leader answers a write after a quorum stores it and the leader applies it, so a follower
/// may not have applied it yet, and a local read on that follower may return the older value.
/// Fail at the deadline with the node, the write, and the last log id the node applied.
async fn wait_applied(client: &Client<TypeConfig>, node_id: u64, write: &str, log_id: LogId) -> anyhow::Result<()> {
    let deadline = TypeConfig::now() + TIMEOUT;
    loop {
        let metrics = client.metrics().await?;
        if metrics.last_applied.index() >= Some(log_id.index()) {
            return Ok(());
        }
        if TypeConfig::now() >= deadline {
            anyhow::bail!(
                "node {} did not apply write `{}` at log id {} within {:?}; last applied: {:?}",
                node_id,
                write,
                log_id,
                TIMEOUT,
                metrics.last_applied
            );
        }
        TypeConfig::sleep(POLL_INTERVAL).await;
    }
}

async fn test_cluster_inner() -> Result<(), Box<dyn std::error::Error + Send + Sync>> {
    // --- The client itself does not store addresses for all nodes, but just node id.
    //     Thus we need a supporting component to provide mapping from node id to node address.
    //     This is only used by the client. A raft node in this example stores node addresses in its
    // store.

    util::init_observability();

    fn get_api_addr(node_id: u32) -> String {
        match node_id {
            1 => "127.0.0.1:31001".to_string(),
            2 => "127.0.0.1:31002".to_string(),
            3 => "127.0.0.1:31003".to_string(),
            _ => panic!("node not found"),
        }
    }
    fn get_raft_addr(node_id: u32) -> String {
        match node_id {
            1 => "127.0.0.1:32001".to_string(),
            2 => "127.0.0.1:32002".to_string(),
            3 => "127.0.0.1:32003".to_string(),
            _ => panic!("node not found"),
        }
    }

    // --- Start 3 raft node in 3 threads.
    let d1 = tempfile::TempDir::new()?;
    let d2 = tempfile::TempDir::new()?;
    let d3 = tempfile::TempDir::new()?;

    let _h1 = thread::spawn(move || {
        let mut rt = AsyncRuntimeOf::<TypeConfig>::new(1);
        let x = rt.block_on(start_example_raft_node(1, d1.path(), get_api_addr(1), get_raft_addr(1)));
        println!("x: {:?}", x);
    });

    let _h2 = thread::spawn(move || {
        let mut rt = AsyncRuntimeOf::<TypeConfig>::new(1);
        let x = rt.block_on(start_example_raft_node(2, d2.path(), get_api_addr(2), get_raft_addr(2)));
        println!("x: {:?}", x);
    });

    let _h3 = thread::spawn(move || {
        let mut rt = AsyncRuntimeOf::<TypeConfig>::new(1);
        let x = rt.block_on(start_example_raft_node(3, d3.path(), get_api_addr(3), get_raft_addr(3)));
        println!("x: {:?}", x);
    });

    // Wait for server to start up.
    TypeConfig::sleep(Duration::from_millis(3_000)).await;

    // --- Create a client to the first node, as a control handle to the cluster.

    let leader = Client::<TypeConfig>::new(1, get_api_addr(1));

    // --- 1. Initialize the target node as a cluster of only one node.
    //        After init(), the single node cluster will be fully functional.

    println!("=== init single node cluster");
    leader.init().await??;

    println!(
        "=== wait until node 1 leads and commits an entry of its own term; until then it rejects add-learner with UncommittedLeaderLog"
    );
    {
        let deadline = TypeConfig::now() + TIMEOUT;
        loop {
            let metrics = leader.metrics().await?;
            let own_term_committed = metrics
                .cluster_committed
                .as_ref()
                .is_some_and(|log_id| *log_id.committed_leader_id() == metrics.vote.leader_id().to_committed());
            if metrics.current_leader == Some(1) && own_term_committed {
                break;
            }
            if TypeConfig::now() >= deadline {
                return Err(format!(
                    "node 1 did not lead and commit an entry of its own term within {:?}; last metrics: {}",
                    TIMEOUT, metrics
                )
                .into());
            }
            TypeConfig::sleep(POLL_INTERVAL).await;
        }
    }

    // --- 2. Add node 2 and 3 to the cluster as `Learner`, to let them start to receive log
    // replication from the        leader.

    println!("=== add-learner 2");
    leader
        .add_learner(&AddLearnerRequest {
            node_id: 2,
            api_addr: get_api_addr(2),
            raft_addr: get_raft_addr(2),
        })
        .await??;

    println!("=== add-learner 3");
    let admission = leader
        .add_learner(&AddLearnerRequest {
            node_id: 3,
            api_addr: get_api_addr(3),
            raft_addr: get_raft_addr(3),
        })
        .await??;

    println!("=== metrics after add-learner");
    let x = leader.metrics().await?;

    let membership = &x.membership.last.as_ref().unwrap().payload;
    assert_eq!(&vec![btreeset![1]], membership.get_joint_config());

    let nodes_in_cluster = membership.nodes().map(|(nid, node)| (*nid, node.clone())).collect::<BTreeMap<_, _>>();
    assert_eq!(
        btreemap! {
            1 => Node::new(get_raft_addr(1), get_api_addr(1)),
            2 => Node::new(get_raft_addr(2), get_api_addr(2)),
            3 => Node::new(get_raft_addr(3), get_api_addr(3)),
        },
        nodes_in_cluster
    );

    // --- 3. Turn the two learners to members. A member node can vote or elect itself as leader.

    tracing::info!(
        index = admission.log_id.index(),
        "--- promote both learners after they match the latest admission"
    );
    {
        let index = admission.log_id.index();
        let deadline = TypeConfig::now() + TIMEOUT;
        loop {
            let metrics = leader.metrics().await?;
            if metrics.replication.as_ref().is_some_and(|progress| {
                [2, 3]
                    .iter()
                    .all(|id| progress.get(id).and_then(Option::as_ref).is_some_and(|matched| matched.index() >= index))
            }) {
                break;
            }
            if TypeConfig::now() >= deadline {
                return Err(format!("learners did not match log index {index}: {metrics}").into());
            }
            TypeConfig::sleep(POLL_INTERVAL).await;
        }
        leader.change_membership(&btreeset! {1,2,3}).await??;
    }

    // --- After change-membership, some cluster state will be seen in the metrics.
    //
    // ```text
    // metrics: RaftMetrics {
    //   current_leader: Some(1),
    //   membership.last holds the entry for voters {1, 2, 3}.
    //   leader_metrics: Some(LeaderMetrics { replication: {
    //     2: ReplicationMetrics { matched: Some(LogId { leader_id: LeaderId { term: 1, node_id: 1 }, index: 7 }) },
    //     3: ReplicationMetrics { matched: Some(LogId { leader_id: LeaderId { term: 1, node_id: 1 }, index: 8 }) }} })
    // }
    // ```

    println!("=== metrics after change-member");
    let x = leader.metrics().await?;
    assert_eq!(
        &vec![btreeset![1, 2, 3]],
        x.membership.last.as_ref().unwrap().payload.get_joint_config()
    );

    // --- Try to write some application data through the leader.

    println!("=== write `foo=bar`");
    let write_bar = leader
        .write(&types_kv::Request::Set {
            key: "foo".to_string(),
            value: "bar".to_string(),
        })
        .await??;
    let bar_log_id = write_bar.log_id;
    let expected_bar = write_bar.data;

    // --- Read it on every node. The leader applied the write before answering it; each follower
    //     is read only after it applies the write too.

    println!("=== read `foo=bar` on node 1");
    let x = leader.read(&("foo".to_string())).await?;
    assert_eq!(expected_bar, x);

    println!("=== read `foo=bar` on node 2");
    let client2 = Client::<TypeConfig>::new(2, get_api_addr(2));
    wait_applied(&client2, 2, "foo=bar", bar_log_id).await?;
    let x = client2.read(&("foo".to_string())).await?;
    assert_eq!(expected_bar, x);

    println!("=== read `foo=bar` on node 3");
    let client3 = Client::<TypeConfig>::new(3, get_api_addr(3));
    wait_applied(&client3, 3, "foo=bar", bar_log_id).await?;
    let x = client3.read(&("foo".to_string())).await?;
    assert_eq!(expected_bar, x);

    println!("=== write `foo=wow` on leader");
    let write_wow = leader
        .write(&types_kv::Request::Set {
            key: "foo".to_string(),
            value: "wow".to_string(),
        })
        .await??;
    let bar_version = expected_bar.value.as_ref().unwrap().version;
    let wow_version = write_wow.data.value.as_ref().unwrap().version;
    assert!(wow_version > bar_version);
    let wow_log_id = write_wow.log_id;
    let expected_wow = write_wow.data;

    // --- Read it on every node, each follower after it applies the write.

    println!("=== read `foo=wow` on node 1");
    let x = leader.read(&("foo".to_string())).await?;
    assert_eq!(expected_wow, x);

    println!("=== read `foo=wow` on node 2");
    let client2 = Client::<TypeConfig>::new(2, get_api_addr(2));
    wait_applied(&client2, 2, "foo=wow", wow_log_id).await?;
    let x = client2.read(&("foo".to_string())).await?;
    assert_eq!(expected_wow, x);

    println!("=== read `foo=wow` on node 3");
    let client3 = Client::<TypeConfig>::new(3, get_api_addr(3));
    wait_applied(&client3, 3, "foo=wow", wow_log_id).await?;
    let x = client3.read(&("foo".to_string())).await?;
    assert_eq!(expected_wow, x);

    println!("=== linearizable_read `foo=wow` on node 1");
    let x = leader.linearizable_read(&("foo".to_string())).await??;
    assert_eq!(expected_wow, x);

    println!("=== linearizable_read `foo=wow` on node 2 MUST return LinearizableReadError");
    let x = client2.linearizable_read(&("foo".to_string())).await?;
    println!("=== linearize_read on node 2 result: {:?}", x);
    match x {
        Err(e) => {
            let s = e.to_string();
            let expect_err: String =
                "has to forward request to: Some(1), Some(NodeInfo { raft_addr: \"127.0.0.1:32001\", data: \"127.0.0.1:31001\" }), reason: NotLeader".to_string();

            assert_eq!(s, expect_err);
        }
        Ok(_) => panic!("MUST return LinearizableReadError"),
    }

    println!("=== compare and set `foo=wow` to `foo=cas`");
    let cas = leader.write(&types_kv::Request::compare_and_set("foo", wow_version, "cas")).await??;
    let cas_value = cas.data.value.as_ref().unwrap();
    assert_eq!("cas", cas_value.value);
    assert!(cas_value.version > wow_version);

    println!("=== reject a stale compare and set");
    let stale = leader.write(&types_kv::Request::compare_and_set("foo", wow_version, "stale")).await??;
    assert_eq!(types_kv::Response::none(), stale.data);

    let got = leader.linearizable_read(&"foo".to_string()).await??;
    assert_eq!(cas.data, got);

    Ok(())
}
