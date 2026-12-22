use std::sync::Arc;
use std::sync::atomic::AtomicU64;
use std::sync::atomic::Ordering;
use std::time::Duration;

use anyhow::Result;
use openraft::Config;
use openraft::errors::RPCError;
use openraft::errors::Unreachable;
use openraft::type_config::TypeConfigExt;
use openraft_memstore::TypeConfig;

use crate::fixtures::RaftRouter;
use crate::fixtures::poll_until;
use crate::fixtures::rpc_kind::RpcKind;
use crate::fixtures::ut_harness;

/// Regression test for [issue #1723](https://github.com/databendlabs/openraft/issues/1723):
/// backoff must be cleared on the first successful RPC inside a stream replication
/// session, not left for the outer main loop to clear — the outer loop does not run
/// while a session is alive.
///
/// Reproducing the bug in a test is subtle because the 0.10 engine, after any error,
/// issues a short "commit-update" bounded session (`LogIdRange` with an empty range)
/// *before* the long pipeline session resumes. That single-RPC bounded session
/// absorbs the one backoff sleep, then the main loop runs and clears the backoff
/// because `rank` was reset to 0 on that success. By the time the long pipeline
/// session starts, the backoff is already gone.
///
/// This test defeats that masking by injecting **two** transient errors:
///   - Error 1 ends the active pipeline session; `rank = 100`; main loop enables backoff.
///   - Error 2 kills the bounded commit-update session; `rank = 200`; main loop keeps backoff
///     enabled.
///   - The next session is a long-lived pipeline (`LogsSince`). It starts with `rank = 200` and
///     `Backoff = Some(...)`. Its first RPC succeeds and resets `rank = 0`, but the bug leaves
///     `Backoff` in place. Every subsequent RPC (one per client write, since quorum = 2 in this
///     2-node cluster) pays the ~200ms sleep until the session ends.
///
/// Writing `n = 10` entries serially therefore takes at least `n * 200ms = 2000ms`
/// longer with the bug than the same writes before the errors, and about as long without it.
#[tracing::instrument]
#[test_harness::test(harness = ut_harness)]
async fn backoff_cleared_after_success_in_stream() -> Result<()> {
    let config = Config {
        heartbeat_interval: 5_000,
        election_timeout_min: 10_000,
        election_timeout_max: 10_001,
        ..Default::default()
    };

    let mut router = RaftRouter::new(config)?;

    tracing::info!("--- initializing 2-node cluster");
    router.new_cluster([0, 1], []).await?;

    // A busy machine slows every write, so the writes after the recovery are compared with writes
    // made before any error, on the same cluster.
    let n: u64 = 10;
    tracing::info!("--- write {} entries before any error, to time commit latency", n);
    let baseline = {
        let start = TypeConfig::now();
        router.client_request_many(0, "before", n as usize).await?;
        TypeConfig::now() - start
    };
    tracing::info!("--- {} writes before any error committed in {:?}", n, baseline);

    // Inject two transient `Unreachable` errors on AppendEntries to node 1. See the
    // doc comment above for why two are needed.
    let failures_remaining = Arc::new(AtomicU64::new(2));
    {
        let failures_remaining = failures_remaining.clone();
        router
            .set_rpc_pre_hook(RpcKind::AppendEntries, move |call| {
                let should_fail = call.to == 1 && failures_remaining.load(Ordering::SeqCst) > 0;
                let res = if should_fail {
                    failures_remaining.fetch_sub(1, Ordering::SeqCst);
                    Err(RPCError::Unreachable(Unreachable::<TypeConfig>::from_string(
                        "transient",
                    )))
                } else {
                    Ok(())
                };
                futures::future::ready(res)
            })
            .await;
    }

    tracing::info!("--- write one entry to trigger both injected errors");
    router.client_request_many(0, "trigger", 1).await?;

    tracing::info!("--- wait for the replication task to consume both injected errors");
    let consumed = async || failures_remaining.load(Ordering::SeqCst) == 0;
    let what = "both injected errors to be consumed";
    poll_until(Duration::from_millis(1), Duration::from_secs(5), what, consumed).await?;

    tracing::info!("--- write {} entries and time commit latency", n);
    let start = TypeConfig::now();
    router.client_request_many(0, "after", n as usize).await?;
    let elapsed = TypeConfig::now() - start;

    tracing::info!("--- {} post-recovery writes committed in {:?}", n, elapsed);

    // With the bug: each commit waits ~200ms for the throttled follower, so n serial
    // writes take at least n * 200ms = 2000ms longer than before the errors.
    // Without the bug: they take about as long as before.
    let bound = baseline + Duration::from_millis(n * 100);
    assert!(
        elapsed < bound,
        "{} post-recovery writes took {:?}, {:?} before the errors; backoff is stuck after \
         success (expected < {:?}, buggy behavior adds at least {}ms)",
        n,
        elapsed,
        baseline,
        bound,
        n * 200,
    );

    Ok(())
}
