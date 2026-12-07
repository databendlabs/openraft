use std::time::Duration;

use anyhow::Result;
use openraft::Config;
use openraft::type_config::TypeConfigExt;
use openraft_memstore::TypeConfig;

use crate::fixtures::RaftRouter;
use crate::fixtures::WAIT_TIMEOUT;
use crate::fixtures::expect_timeout;
use crate::fixtures::ut_harness;

/// RaftNetworkV2::append_entries can acknowledge only part of a request.
/// For example, it tries to send log entries `[1-2..2-10]`, the application is allowed to send just
/// `[1-2..1-3]` and return `Ok(Some(1-3))`.
#[tracing::instrument]
#[test_harness::test(harness = ut_harness)]
async fn append_entries_partial_success() -> Result<()> {
    let config = Config {
        enable_elect: false,
        ..Default::default()
    };

    let mut router = RaftRouter::new(config)?;

    tracing::info!("--- initializing cluster");
    let mut log_index = router.new_cluster([0, 1], []).await?;

    let quota = 2;
    let writes = quota + 1;

    tracing::info!(
        log_index,
        quota,
        writes,
        "--- apply only the writes allowed by the initial quota"
    );
    let mut writer = {
        router.set_append_entries_quota(Some(quota));

        let r = router.clone();
        let writer = TypeConfig::spawn(async move { r.client_request_many(0, "0", writes as usize).await });
        log_index += quota;
        router.wait(&0).applied_index(Some(log_index), format!("{quota} writes")).await?;
        writer
    };

    log_index += 1;
    tracing::info!(
        log_index,
        "--- the final write is appended but cannot be applied at quota zero"
    );
    {
        router.wait(&0).log_index_at_least(Some(log_index), "final write appended on leader").await?;
        let res = router
            .wait_with_timeout(&0, Duration::from_secs(2))
            .applied_index_at_least(Some(log_index), "final write is limited by quota")
            .await;
        expect_timeout(res)?;

        let status = futures::poll!(&mut writer);
        assert!(
            status.is_pending(),
            "writer finished before quota was extended: {status:?}"
        );
    }

    tracing::info!(log_index, "--- extend quota by one so the writer can finish");
    {
        router.set_append_entries_quota(Some(1));
        let written = TypeConfig::timeout(WAIT_TIMEOUT, writer).await???;
        assert_eq!(written.count, writes);
        assert_eq!(written.last_log_id.map(|id| id.index), Some(log_index));
    }

    Ok(())
}
