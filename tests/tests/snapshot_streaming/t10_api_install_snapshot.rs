use anyhow::Result;
use openraft::Config;
use openraft::Vote;
use openraft_legacy::prelude::*;

use crate::fixtures::Node;
use crate::fixtures::RaftRouter;
use crate::fixtures::log_id;
use crate::fixtures::ut_harness;

///  API test: install_snapshot with various arguments.
///
/// What does this test do?
///
/// - build a stable single node cluster.
/// - send install_snapshot request with matched/mismatched id and offset
#[tracing::instrument]
#[test_harness::test(harness = ut_harness)]
async fn snapshot_arguments() -> Result<()> {
    let config = Config {
        enable_heartbeat: false,
        enable_tick: false,
        enable_elect: false,
        ..Default::default()
    };

    let mut router = RaftRouter::new(config)?;

    let mut log_index = 0;

    tracing::info!(log_index, "--- initializing cluster");
    log_index = router.new_cluster([0], []).await?;

    let Node { raft, .. } = router.detach_node(0).unwrap();
    let make_req = || InstallSnapshotRequest {
        // force it to be a follower
        vote: Vote::new_committed(2, 1),
        meta: SnapshotMeta {
            last_log_id: Some(log_id(1, 0, 0)),
            last_membership: Default::default(),
            snapshot_id: "ss1".into(),
            last_timestamp: Default::default(),
            last_membership_timestamp: Default::default(),
        },
        offset: 0,
        data: vec![1, 2, 3],
        done: false,
    };

    tracing::info!(log_index, "--- only allow to begin a new session when offset is 0");
    {
        let mut req = make_req();
        req.offset = 2;
        let res = raft.install_snapshot(req).await;
        assert_eq!(
            "snapshot segment id mismatch, expect: ss1+0, got: ss1+2",
            res.unwrap_err().to_string()
        );
    }

    tracing::info!(log_index, "--- install and write ss1:[0,3)");
    {
        raft.install_snapshot(make_req()).await?;
    }

    tracing::info!("-- continue write with different id");
    {
        let mut req = make_req();
        req.offset = 3;
        req.meta.snapshot_id = "ss2".into();
        let res = raft.install_snapshot(req).await;
        assert_eq!(
            "snapshot segment id mismatch, expect: ss2+0, got: ss2+3",
            res.unwrap_err().to_string()
        );
    }

    tracing::info!("-- write from offset=0 with different id, create a new session");
    {
        let mut req = make_req();
        req.offset = 0;
        req.meta.snapshot_id = "ss2".into();
        raft.install_snapshot(req).await?;

        let mut req = make_req();
        req.offset = 3;
        req.meta.snapshot_id = "ss2".into();
        raft.install_snapshot(req).await?;
    }

    tracing::info!("-- a write past the received bytes ss2:[0,6) is rejected");
    {
        let mut req = make_req();
        req.offset = 8;
        req.meta.snapshot_id = "ss2".into();
        let res = raft.install_snapshot(req).await;
        assert_eq!(
            "snapshot segment id mismatch, expect: ss2+6, got: ss2+8",
            res.unwrap_err().to_string()
        );
    }

    tracing::info!("-- the session still continues at the end of the received bytes");
    {
        let mut req = make_req();
        req.offset = 6;
        req.meta.snapshot_id = "ss2".into();
        raft.install_snapshot(req).await?;
    }
    Ok(())
}
