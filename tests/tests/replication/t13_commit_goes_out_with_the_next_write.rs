use std::sync::Arc;
use std::sync::atomic::AtomicU64;
use std::sync::atomic::Ordering;

use anyhow::Result;
use openraft::Config;

use crate::fixtures::RaftRouter;
use crate::fixtures::rpc_kind::RpcKind;
use crate::fixtures::rpc_request::RpcRequest;
use crate::fixtures::ut_harness;

/// The client writes issued one after another, each awaited before the next.
const WRITES: u64 = 20;

/// With the default transport, which sends one AppendEntries at a time, the commit of a write goes
/// out with the next write's entries, instead of in an entry-less request that the next write would
/// wait behind. Without a later write, the commit still reaches the follower.
///
/// `stream_append_sequential()` holds the entry-less request for 1 ms, and a sequential client's
/// next write usually comes well within it. A slow runner may push a few writes past it, so the
/// bound below is loose: without the hold, each write is followed by an entry-less request.
#[tracing::instrument]
#[test_harness::test(harness = ut_harness)]
async fn commit_goes_out_with_the_next_write() -> Result<()> {
    let config = Config {
        enable_tick: false,
        // Heartbeats send entry-less AppendEntries of their own.
        enable_heartbeat: false,
        enable_elect: false,
        ..Default::default()
    };
    let mut router = RaftRouter::new(config)?;
    let mut log_index = router.new_cluster([0, 1, 2], []).await?;

    let entry_less = Arc::new(AtomicU64::new(0));
    let with_entries = Arc::new(AtomicU64::new(0));

    tracing::info!(log_index, "--- count the AppendEntries requests to node 1 from now on");
    {
        let entry_less = entry_less.clone();
        let with_entries = with_entries.clone();
        router
            .set_rpc_pre_hook(RpcKind::AppendEntries, move |call| {
                if let RpcRequest::AppendEntries(append) = &call.request
                    && call.to == 1
                {
                    let count = if append.entries.is_empty() {
                        &entry_less
                    } else {
                        &with_entries
                    };
                    count.fetch_add(1, Ordering::Relaxed);
                }
                async move { Ok(()) }
            })
            .await;
    }

    tracing::info!(log_index, "--- write {} logs, one at a time", WRITES);
    {
        let written = router.client_request_many(0, "foo", WRITES as usize).await?;
        log_index += written.count;
    }

    tracing::info!(
        log_index,
        "--- with no later write, node 1 still learns the last commit"
    );
    router.wait(&1).committed_index(Some(log_index), "node 1 commits the last log").await?;

    let entry_less = entry_less.load(Ordering::Relaxed);
    let with_entries = with_entries.load(Ordering::Relaxed);
    tracing::info!(
        entry_less,
        with_entries,
        "--- most commits went out with the next write"
    );
    // Node 1 may lag the quorum, so that one of its requests carries several writes.
    assert!(
        with_entries > 0 && with_entries <= WRITES,
        "{} requests with entries",
        with_entries
    );
    assert!(
        entry_less <= WRITES / 2,
        "expect most commits to go out with the next write, but {} of {} went out alone",
        entry_less,
        WRITES
    );

    Ok(())
}
