use std::sync::Arc;
use std::time::Duration;

use anyhow::Result;
use maplit::btreeset;
use openraft::Config;
use openraft::Membership;
use openraft::async_runtime::WatchReceiver;
use openraft::type_config::TypeConfigExt;
use openraft_memstore::TypeConfig;
#[allow(unused_imports)]
use pretty_assertions::assert_eq;
#[allow(unused_imports)]
use pretty_assertions::assert_ne;

use crate::fixtures::RaftRouter;
use crate::fixtures::long_lease;
use crate::fixtures::timeout;
use crate::fixtures::ut_harness;

/// Server metrics and data metrics method should work.
#[tracing::instrument]
#[test_harness::test(harness = ut_harness)]
async fn server_metrics_and_data_metrics() -> Result<()> {
    // Setup test dependencies.
    let config = Config {
        enable_heartbeat: false,
        enable_elect: false,
        ..long_lease()
    };
    let mut router = RaftRouter::new(config)?;

    tracing::info!("--- initializing cluster");
    let mut log_index = router.new_cluster([0, 1, 2], []).await?;

    let node = router.get_raft_handle(&0)?;
    let server_metrics = node.server_metrics();
    let data_metrics = node.data_metrics();

    let current_leader = router.current_leader(0).await;
    let server_metrics_1 = {
        let sm = server_metrics.borrow_watched();
        sm.clone()
    };
    let leader = server_metrics_1.current_leader;
    assert_eq!(leader, current_leader, "current_leader should be {:?}", current_leader);

    // Write some logs.
    let n = 10;
    tracing::info!(log_index, "--- write {} logs", n);
    let written = router.client_request_many(0, "foo", n).await?;
    log_index += written.count;

    router.wait(&0).applied_index(Some(log_index), "applied log index").await?;

    let last_log_index = data_metrics.borrow_watched().last_log.map(|x| x.index()).unwrap_or_default();
    assert_eq!(last_log_index, log_index, "last_log_index should be {:?}", log_index);

    let server_metrics_2 = server_metrics.borrow_watched().clone();

    // Server metrics should not change when only data (logs) are written.
    assert_eq!(server_metrics_1, server_metrics_2, "server metrics should not update");
    Ok(())
}

/// Test if heartbeat metrics work
#[tracing::instrument]
#[test_harness::test(harness = ut_harness)]
async fn heartbeat_metrics() -> Result<()> {
    // Setup test dependencies.
    let config = Config {
        enable_heartbeat: false,
        heartbeat_interval: 50,
        enable_elect: false,
        ..Default::default()
    };
    let mut router = RaftRouter::new(config)?;

    tracing::info!("--- initializing cluster");
    let log_index = router.new_cluster([0, 1, 2], []).await?;

    let leader = router.get_raft_handle(&0)?;

    tracing::info!(log_index, "--- trigger heartbeat; heartbeat metrics refreshes");
    let n1_hb_ts;
    let n2_hb_ts;
    {
        let now = TypeConfig::now();
        leader.trigger().heartbeat().await?;

        leader
            .wait(timeout())
            .metrics(
                |metrics| {
                    let heartbeat = metrics
                        .heartbeat
                        .as_ref()
                        .expect("expect heartbeat to be Some as metrics come from the leader node");
                    let node1 = heartbeat.get(&1);
                    let node2 = heartbeat.get(&2);

                    match (node1, node2) {
                        (Some(Some(node1)), Some(Some(node2))) => (**node1 >= now) && (**node2 >= now),
                        _ => false,
                    }
                },
                "millis_since_quorum_ack refreshed",
            )
            .await?;

        tracing::info!(
            log_index,
            "--- sleep 500 ms to drain all ongoing heartbeat notifications"
        );
        TypeConfig::sleep(Duration::from_millis(500)).await;

        let metrics = leader.metrics().borrow_watched().clone();
        let heartbeat = metrics
            .heartbeat
            .as_ref()
            .expect("expect heartbeat to be Some as metrics come from the leader node");
        n1_hb_ts = heartbeat.get(&1).unwrap().unwrap();
        n2_hb_ts = heartbeat.get(&2).unwrap().unwrap();
    }

    tracing::info!(log_index, "--- sleep 500 ms, the acked time should not change");
    {
        TypeConfig::sleep(Duration::from_millis(500)).await;

        let metrics = leader.metrics();
        let metrics_ref = metrics.borrow_watched();
        let heartbeat = metrics_ref
            .heartbeat
            .as_ref()
            .expect("expect heartbeat to be Some as metrics come from the leader node");

        let n1_hb_ts2 = heartbeat.get(&1).unwrap().unwrap();
        let n2_hb_ts2 = heartbeat.get(&2).unwrap().unwrap();

        assert_eq!(n1_hb_ts2, n1_hb_ts);
        assert_eq!(n2_hb_ts2, n2_hb_ts);
    }

    Ok(())
}

/// Both metrics channels report the last membership before it commits, then advance the
/// committed membership to the same position.
#[tracing::instrument]
#[test_harness::test(harness = ut_harness)]
async fn membership_positions() -> Result<()> {
    let config = Config {
        enable_heartbeat: false,
        enable_elect: false,
        ..Default::default()
    };
    let mut router = RaftRouter::new(config)?;

    tracing::info!("--- initializing cluster");
    let log_index = router.new_cluster([0, 1], []).await?;

    let node = router.get_raft_handle(&0)?;

    let old_membership = Membership::new_with_defaults(vec![btreeset! {0,1}], []);
    let new_membership = Membership::new_with_defaults(vec![btreeset! {0,1}], [2]);

    tracing::info!(
        log_index,
        "--- the initial membership config is committed: the two are equal"
    );
    {
        let metrics = node.metrics().borrow_watched().clone();
        assert_eq!(metrics.membership.last, metrics.membership.committed);
        assert_eq!(old_membership, metrics.membership.committed.as_ref().unwrap().payload);
    }

    tracing::info!(
        log_index,
        "--- block node-1, add a learner: the membership log can not commit"
    );
    router.new_raft_node(2).await?;
    router.set_network_error(1, true);

    let n0 = node.clone();
    let add_learner_handle = TypeConfig::spawn(async move { n0.add_learner(2, (), false).await });

    tracing::info!(
        log_index,
        "--- the effective membership config updates, the committed one lags"
    );
    {
        let metrics = router
            .wait_with_timeout(&0, Duration::from_millis(3_000))
            .metrics(
                |m| m.membership.last.as_ref().is_some_and(|entry| entry.payload == new_membership),
                "the effective membership config contains the new learner",
            )
            .await?;

        assert_eq!(old_membership, metrics.membership.committed.as_ref().unwrap().payload);
        assert!(metrics.membership.committed_log_id() < metrics.membership.last_log_id());

        let server = node.server_metrics().borrow_watched().clone();
        assert_eq!(metrics.membership, server.membership);
        assert!(Arc::ptr_eq(
            metrics.membership.last.as_ref().unwrap(),
            server.membership.last.as_ref().unwrap()
        ));

        #[allow(deprecated)]
        {
            assert_eq!(&new_membership, metrics.membership_config.membership());
            assert_eq!(&old_membership, metrics.committed_membership_config.membership());
            assert_eq!(
                metrics.membership.last_log_id(),
                server.membership_config.log_id().as_ref()
            );
            assert_eq!(
                metrics.membership.committed_log_id(),
                server.committed_membership_config.log_id().as_ref()
            );
        }
    }

    tracing::info!(
        log_index,
        "--- restore node-1, the membership log commits: the two are equal"
    );
    {
        router.set_network_error(1, false);
        add_learner_handle.await??;

        let metrics = router
            .wait_with_timeout(&0, Duration::from_millis(3_000))
            .metrics(
                |m| m.membership.committed == m.membership.last,
                "the committed membership config catches up with the effective one",
            )
            .await?;
        assert_eq!(new_membership, metrics.membership.committed.as_ref().unwrap().payload);
        assert_eq!(metrics.membership, node.server_metrics().borrow_watched().membership);

        tracing::info!("--- an older JSON response still decodes with its legacy fields");
        {
            let mut json = serde_json::to_value(&metrics)?;
            json.as_object_mut().unwrap().remove("membership");
            let legacy: openraft::RaftMetrics<TypeConfig> = serde_json::from_value(json)?;
            assert!(legacy.membership.last.is_none());
            assert!(legacy.membership.committed.is_none());
            #[allow(deprecated)]
            {
                assert_eq!(metrics.membership_config, legacy.membership_config);
                assert_eq!(metrics.committed_membership_config, legacy.committed_membership_config);
            }
        }
    }

    Ok(())
}

/// The `cluster_committed` metric reports the quorum-granted commit. It is exposed via both
/// `metrics()` and `data_metrics()`, and in steady state equals the local `committed`.
#[tracing::instrument]
#[test_harness::test(harness = ut_harness)]
async fn cluster_committed_metric() -> Result<()> {
    let config = Config {
        enable_heartbeat: false,
        enable_elect: false,
        ..Default::default()
    };
    let mut router = RaftRouter::new(config)?;

    tracing::info!("--- initializing cluster");
    let mut log_index = router.new_cluster([0, 1, 2], []).await?;

    tracing::info!(log_index, "--- write logs to advance the commit");
    let written = router.client_request_many(0, "foo", 10).await?;
    log_index += written.count;

    for id in [0, 1, 2] {
        // Once applied reaches the last log, the local committed and the cluster committed have
        // both converged to it (applied <= local_committed <= cluster_committed).
        router.wait(&id).applied_index(Some(log_index), "applied log index").await?;

        let node = router.get_raft_handle(&id)?;
        let metrics = node.metrics().borrow_watched().clone();
        let data_metrics = node.data_metrics().borrow_watched().clone();

        // The cluster-committed frontier reached the last written log.
        assert_eq!(
            metrics.cluster_committed.as_ref().map(|x| x.index()),
            Some(log_index),
            "node {}: cluster_committed index",
            id
        );

        // In steady state the quorum-granted commit equals the local committed.
        assert_eq!(
            metrics.cluster_committed, metrics.local_committed,
            "node {}: cluster_committed should equal local_committed",
            id
        );

        // The deprecated `committed` field is still populated, mirroring `local_committed`.
        #[allow(deprecated)]
        {
            assert_eq!(
                metrics.committed, metrics.local_committed,
                "node {}: deprecated committed mirrors local_committed",
                id
            );
        }

        // The same values are reported through data_metrics.
        assert_eq!(
            data_metrics.local_committed, metrics.local_committed,
            "node {}: data_metrics.local_committed should match metrics",
            id
        );
        assert_eq!(
            data_metrics.cluster_committed, metrics.cluster_committed,
            "node {}: data_metrics.cluster_committed should match metrics",
            id
        );

        // The deprecated data_metrics `committed` field is still populated, mirroring
        // `local_committed`.
        #[allow(deprecated)]
        {
            assert_eq!(
                data_metrics.committed, data_metrics.local_committed,
                "node {}: deprecated data_metrics.committed mirrors local_committed",
                id
            );
        }

        // The canonical fields are rendered by the Display impls.
        let metrics_str = format!("{}", metrics);
        assert!(
            metrics_str.contains("local_committed:") && metrics_str.contains("cluster_committed:"),
            "node {}: RaftMetrics Display should include local_committed and cluster_committed: {}",
            id,
            metrics_str
        );
        let data_metrics_str = format!("{}", data_metrics);
        assert!(
            data_metrics_str.contains("local_committed:") && data_metrics_str.contains("cluster_committed:"),
            "node {}: RaftDataMetrics Display should include local_committed and cluster_committed: {}",
            id,
            data_metrics_str
        );
    }

    Ok(())
}
