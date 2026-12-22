use std::time::Duration;

use anyhow::Result;
use openraft::Config;
use openraft::async_runtime::WatchReceiver;
use openraft::type_config::TypeConfigExt;
use openraft_memstore::TypeConfig;

use crate::fixtures::RaftRouter;
use crate::fixtures::expect_timeout;
use crate::fixtures::timeout;
use crate::fixtures::ut_harness;

/// Get the last timestamp when a leader is acknowledged by a quorum,
/// from RaftMetrics and RaftServerMetrics.
#[tracing::instrument]
#[test_harness::test(harness = ut_harness)]
#[allow(deprecated)]
async fn leader_last_ack_3_nodes() -> Result<()> {
    let heartbeat_interval = 50; // ms
    let config = Config {
        enable_heartbeat: false,
        heartbeat_interval,
        enable_elect: false,
        ..Default::default()
    };

    let mut router = RaftRouter::new(config)?;

    let log_index = router.new_cluster([0, 1, 2], []).await?;

    let n0 = router.get_raft_handle(&0)?;
    let millis = n0.metrics().borrow_watched().millis_since_quorum_ack;
    assert!(millis >= Some(0));

    {
        let millis = n0.data_metrics().borrow_watched().millis_since_quorum_ack;
        assert!(millis >= Some(0));
    }

    tracing::info!(
        log_index,
        "--- sleep 500 ms; a timer check sends no heartbeat, but makes the idle leader report the extended `millis`"
    );
    {
        TypeConfig::sleep(Duration::from_millis(500)).await;

        n0.trigger().tick().await?;
        n0.wait(timeout())
            .metrics(
                |x| x.millis_since_quorum_ack > Some(500 - heartbeat_interval * 2),
                "millis_since_quorum_ack extends",
            )
            .await?;
    }

    let n0 = router.get_raft_handle(&0)?;

    tracing::info!(log_index, "--- heartbeat; millis_since_quorum_ack refreshes");
    {
        n0.trigger().heartbeat().await?;
        n0.wait(timeout())
            .metrics(
                |x| x.millis_since_quorum_ack < Some(100),
                "millis_since_quorum_ack refreshed",
            )
            .await?;
    }

    tracing::info!(
        log_index,
        "--- sleep and heartbeat again; millis_since_quorum_ack refreshes"
    );
    {
        TypeConfig::sleep(Duration::from_millis(500)).await;

        n0.trigger().heartbeat().await?;

        n0.wait(timeout())
            .metrics(
                |x| x.millis_since_quorum_ack < Some(100),
                "millis_since_quorum_ack refreshed again",
            )
            .await?;
    }

    tracing::info!(log_index, "--- remove node 1 and node 2");
    {
        router.stop_node(1).await?;
        router.stop_node(2).await?;
    }

    tracing::info!(
        log_index,
        "--- sleep and heartbeat again; the heartbeat wakes the idle leader, which reports a grown `millis`"
    );
    {
        TypeConfig::sleep(Duration::from_millis(500)).await;

        n0.trigger().heartbeat().await?;
        n0.wait(timeout())
            .metrics(
                |x| x.millis_since_quorum_ack > Some(500 - heartbeat_interval * 2),
                "millis_since_quorum_ack reported again",
            )
            .await?;
    }

    tracing::info!(
        log_index,
        "--- no quorum acknowledges it; millis_since_quorum_ack does not refresh"
    );
    {
        let got = n0
            .wait(Some(Duration::from_millis(500)))
            .metrics(
                #[allow(deprecated)]
                |x| x.millis_since_quorum_ack < Some(100),
                "millis_since_quorum_ack refreshed again",
            )
            .await;
        expect_timeout(got)?;
    }

    Ok(())
}

/// Check the leader's last quorum acknowledgement timestamp in full and data metrics.
#[tracing::instrument]
#[test_harness::test(harness = ut_harness)]
async fn leader_last_ack_3_nodes_abs_time() -> Result<()> {
    let heartbeat_interval = 50; // ms
    let config = Config {
        enable_heartbeat: false,
        heartbeat_interval,
        enable_elect: false,
        ..Default::default()
    };

    let mut router = RaftRouter::new(config)?;

    let log_index = router.new_cluster([0, 1, 2], []).await?;

    let n0 = router.get_raft_handle(&0)?;

    tracing::info!(log_index, "--- wait for both setup replies and the initial quorum ack");
    let (full_acked, data_acked) = {
        for id in [1, 2] {
            n0.wait(timeout()).replication(id, Some(log_index), 0).await?;
        }
        let metrics = n0.wait(timeout()).leader_with_quorum_acked(None, "initial quorum ack").await?;
        let full_acked = metrics.last_quorum_acked.expect("initial quorum ack in full metrics");
        let data_metrics = n0.data_metrics();
        let data_acked = data_metrics.borrow_watched().last_quorum_acked.expect("initial quorum ack in data metrics");
        let now = TypeConfig::now();
        assert!(
            *full_acked <= now,
            "full metrics quorum ack is in the future: {full_acked:?} > {now:?}"
        );
        assert!(
            *data_acked <= now,
            "data metrics quorum ack is in the future: {data_acked:?} > {now:?}"
        );
        (full_acked, data_acked)
    };

    tracing::info!(log_index, "--- sleep 500 ms, the `last_quorum_acked` should not change");
    {
        TypeConfig::sleep(Duration::from_millis(500)).await;

        assert_eq!(n0.metrics().borrow_watched().last_quorum_acked, Some(full_acked));
        assert_eq!(n0.data_metrics().borrow_watched().last_quorum_acked, Some(data_acked));
    }

    let n0 = router.get_raft_handle(&0)?;

    tracing::info!(log_index, "--- heartbeat; last_quorum_acked refreshes");
    {
        let now = TypeConfig::now();

        n0.trigger().heartbeat().await?;
        n0.wait(timeout()).leader_with_quorum_acked(Some(now), "last_quorum_acked refreshed").await?;
    }

    tracing::info!(log_index, "--- sleep and heartbeat again; last_quorum_acked refreshes");
    {
        TypeConfig::sleep(Duration::from_millis(500)).await;

        let now = TypeConfig::now();
        n0.trigger().heartbeat().await?;

        n0.wait(timeout()).leader_with_quorum_acked(Some(now), "last_quorum_acked refreshed again").await?;
    }

    tracing::info!(log_index, "--- remove node 1 and node 2");
    {
        router.stop_node(1).await?;
        router.stop_node(2).await?;
    }

    tracing::info!(
        log_index,
        "--- sleep and heartbeat again; last_quorum_acked does not refresh"
    );
    {
        TypeConfig::sleep(Duration::from_millis(500)).await;

        let now = TypeConfig::now();
        n0.trigger().heartbeat().await?;

        let got = n0
            .wait(Some(Duration::from_millis(500)))
            .leader_with_quorum_acked(Some(now), "last_quorum_acked refreshed again")
            .await;
        expect_timeout(got)?;
    }

    Ok(())
}

/// Get the last timestamp when a leader is acknowledged by a quorum,
/// from RaftMetrics and RaftServerMetrics.
#[tracing::instrument]
#[test_harness::test(harness = ut_harness)]
#[allow(deprecated)]
async fn leader_last_ack_1_node() -> Result<()> {
    let config = Config {
        enable_heartbeat: false,
        enable_elect: false,
        ..Default::default()
    };

    let mut router = RaftRouter::new(config)?;

    let cluster_started = TypeConfig::now();
    let log_index = router.new_cluster([0], []).await?;
    let _ = log_index;

    let n0 = router.get_raft_handle(&0)?;

    let millis = n0.metrics().borrow_watched().millis_since_quorum_ack;
    assert_eq!(millis, Some(0), "it is always acked for single leader");

    {
        let millis = n0.data_metrics().borrow_watched().millis_since_quorum_ack;
        assert_eq!(millis, Some(0), "it is always acked for single leader");
    }

    // The leader acknowledges itself in this cluster's life, but on a busy machine that can be far
    // more than 100 ms before the read: require only that the time is not older than the cluster.
    let last_acked = n0.metrics().borrow_watched().last_quorum_acked.as_deref().copied();
    assert!(
        last_acked.is_some_and(|acked| acked >= cluster_started),
        "it is always acked for single leader: {last_acked:?}"
    );

    {
        let last_acked = n0.data_metrics().borrow_watched().last_quorum_acked.as_deref().copied();
        assert!(
            last_acked.is_some_and(|acked| acked >= cluster_started),
            "it is always acked for single leader: {last_acked:?}"
        );
    }

    Ok(())
}
