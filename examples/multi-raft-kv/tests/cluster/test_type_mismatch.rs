//! Test that a request or reply of the wrong type fails only its own request.

use std::collections::BTreeMap;
use std::time::Duration;

use multi_raft_kv::TypeConfig;
use multi_raft_kv::create_node;
use multi_raft_kv::groups;
use multi_raft_kv::router::Router;
use multi_raft_kv::typ::ClientWriteResponse;
use multi_raft_kv::typ::VoteResponse;
use openraft::BasicNode;
use openraft::type_config::TypeConfigExt;

/// A vote request whose payload is not a `VoteRequest` reaches the node's dispatcher, which
/// handles votes itself rather than in a task of its own. A metrics reply read as a
/// `VoteResponse` fails in the sender. Each returns an error that names its path, and the node
/// still answers the requests after them.
#[test]
fn test_type_mismatch_fails_only_its_request() {
    TypeConfig::run(async {
        let timeout = Some(Duration::from_secs(10));
        let router = Router::new();
        let users = groups::USERS.to_string();

        let node = create_node(1, std::slice::from_ref(&users), router.clone()).await;
        let raft = node.get_raft(&users).unwrap().clone();
        TypeConfig::spawn(node.run());

        tracing::info!("--- initialize users with node 1 as its only voter");
        {
            let nodes = BTreeMap::from([(1, BasicNode { addr: "".to_string() })]);
            raft.initialize(nodes).await.unwrap();

            let leader = raft.wait(timeout);
            leader.current_leader(1, "node 1 leads users").await.unwrap();
            leader.applied_index_at_least(Some(1), "users commits its blank entry").await.unwrap();
        }

        tracing::info!("--- send a string to /raft/vote, which expects a VoteRequest");
        {
            let res = router.send::<_, VoteResponse>(1, &users, "/raft/vote", "not a vote".to_string()).await;
            let err = res.unwrap_err().to_string();
            assert!(
                err.contains("node 1 cannot decode the /raft/vote request"),
                "got: {}",
                err
            );
        }

        tracing::info!("--- read the reply of /mng/metrics as a VoteResponse");
        {
            let res = router.send::<_, VoteResponse>(1, &users, "/mng/metrics", ()).await;
            let err = res.unwrap_err().to_string();
            assert!(
                err.contains("cannot decode the /mng/metrics reply from node 1"),
                "got: {}",
                err
            );
        }

        tracing::info!("--- node 1 still answers a write and a read of users");
        {
            let written: ClientWriteResponse =
                router.send(1, &users, "/app/write", types_kv::Request::set("user:1", "Alice")).await.unwrap();
            assert_eq!(2, written.log_id.index);

            let resp: types_kv::Response = router.send(1, &users, "/app/read", "user:1".to_string()).await.unwrap();
            assert_eq!(Some("Alice"), resp.value.as_ref().map(|v| v.value.as_str()));
        }
    });
}
