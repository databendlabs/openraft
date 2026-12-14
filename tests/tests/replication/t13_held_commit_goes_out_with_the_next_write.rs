use std::sync::Arc;
use std::sync::Mutex;
use std::time::Duration;

use anyhow::Result;
use openraft::Config;
use openraft::entry::RaftEntry;

use crate::fixtures::RaftRouter;
use crate::fixtures::rpc_kind::RpcKind;
use crate::fixtures::rpc_request::RpcRequest;
use crate::fixtures::ut_harness;

/// With the default transport, one AppendEntries in flight per follower, a write that follows a
/// commit goes out with the commit index instead of waiting behind an entry-less request that
/// carries it alone. Without a later write, the commit still reaches the follower, once
/// `Config::commit_linger` has passed.
#[tracing::instrument]
#[test_harness::test(harness = ut_harness)]
async fn held_commit_goes_out_with_the_next_write() -> Result<()> {
    let config = Config {
        enable_tick: false,
        // Heartbeats send entry-less AppendEntries of their own.
        enable_heartbeat: false,
        enable_elect: false,
        commit_linger: Some(Duration::from_millis(200)),
        ..Default::default()
    };
    let mut router = RaftRouter::new(config)?;
    let mut log_index = router.new_cluster([0, 1, 2], []).await?;

    // The last entry index and the commit index of each AppendEntries request to node 1.
    let sent = Arc::new(Mutex::new(Vec::new()));

    tracing::info!(log_index, "--- record the AppendEntries requests to node 1 from now on");
    {
        let sent = sent.clone();
        router
            .set_rpc_pre_hook(RpcKind::AppendEntries, move |call| {
                if let RpcRequest::AppendEntries(append) = &call.request
                    && call.to == 1
                {
                    let last = append.entries.last().map(|entry| entry.log_id().index);
                    let commit = append.leader_commit.map(|log_id| log_id.index);
                    sent.lock().unwrap().push((last, commit));
                }
                async move { Ok(()) }
            })
            .await;
    }

    tracing::info!(log_index, "--- write two logs, the second as soon as the first returns");
    let (first, second) = {
        let first = router.client_request(0, "foo", 1).await?.log_id.index;
        let second = router.client_request(0, "foo", 2).await?.log_id.index;
        log_index = second;
        (first, second)
    };

    tracing::info!(
        log_index,
        "--- with no later write, node 1 still learns the second commit"
    );
    router.wait(&1).committed_index(Some(log_index), "node 1 commits the second log").await?;

    tracing::info!(
        first,
        second,
        "--- the second log carried the first commit, and only its own commit went out alone"
    );
    {
        let sent = sent.lock().unwrap().clone();
        assert_eq!(
            Some(first),
            sent[0].0,
            "the first request carries the first log: {:?}",
            sent
        );
        assert_eq!(
            vec![(Some(second), Some(first)), (None, Some(second))],
            sent[1..].to_vec(),
            "requests after the first log: {:?}",
            sent
        );
    }

    Ok(())
}
