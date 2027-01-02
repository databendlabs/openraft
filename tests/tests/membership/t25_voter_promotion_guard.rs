use std::time::Duration;

use anyhow::Result;
use maplit::btreemap;
use maplit::btreeset;
use openraft::Config;
use openraft::EntryPayload;
use openraft::errors::ChangeMembershipError;
use openraft::errors::ClientWriteError;
use openraft::errors::RaftError;
use openraft::errors::VoterPromotionError;
use openraft::impls::ChangeMembers;
use openraft::impls::Membership;
use openraft::type_config::TypeConfigExt;
use openraft_memstore::TypeConfig;

use crate::fixtures::RaftRouter;
use crate::fixtures::WAIT_TIMEOUT;
use crate::fixtures::long_lease;
use crate::fixtures::ut_harness;

/// Neither an edit nor a direct append can add a new voter without prior admission.
#[tracing::instrument]
#[test_harness::test(harness = ut_harness)]
async fn reject_one_shot_voter_insertion() -> Result<()> {
    let mut router = RaftRouter::new(Config::default())?;
    let log_index = router.new_cluster([0], []).await?;
    let leader = router.get_raft_handle(&0)?;

    tracing::info!(
        log_index,
        "--- reject direct and batched voter insertion without appending a log"
    );
    {
        let want = promotion_error(VoterPromotionError::NotAdmitted { node_id: 1 });
        let nodes = btreemap! {1 => ()};
        let edits = [
            ChangeMembers::AddVoters(nodes.clone()),
            ChangeMembers::Batch(vec![
                ChangeMembers::AddNodes(nodes),
                ChangeMembers::AddVoterIds(btreeset! {1}),
            ]),
        ];
        for edit in edits {
            let result = TypeConfig::timeout(WAIT_TIMEOUT, leader.change_membership(edit, false)).await?;
            assert_eq!(want, result.unwrap_err());
        }

        let proposed = Membership::new_with_defaults(vec![btreeset! {0, 1}], []);
        let result = TypeConfig::timeout(
            WAIT_TIMEOUT,
            leader.append_membership(proposed, EntryPayload::Blank, []),
        )
        .await?;
        assert_eq!(want, result.unwrap_err());

        let response = router.client_request(0, "unchanged-quorum", 0).await?;
        assert_eq!(log_index + 1, response.log_id.index());
    }

    Ok(())
}

/// A formerly caught-up learner cannot take quorum after its last acknowledgement expires.
#[tracing::instrument]
#[test_harness::test(harness = ut_harness)]
async fn reject_disconnected_learner_with_stale_ack() -> Result<()> {
    let config = Config {
        enable_tick: false,
        enable_elect: false,
        ..long_lease()
    };
    let max_ack_age = Duration::from_millis(config.election_timeout_max);
    let mut router = RaftRouter::new(config)?;
    let log_index = router.new_cluster([0], [1]).await?;
    let leader = router.get_raft_handle(&0)?;
    router.wait(&0).replication(1, Some(log_index), 0).await?;

    tracing::info!(
        log_index,
        "--- isolate the caught-up learner and let its acknowledgements expire"
    );
    {
        router.set_unreachable(1, true);
        TypeConfig::sleep(max_ack_age).await;
    }

    tracing::info!(
        log_index,
        "--- reject promotion and remove the learner using the old quorum"
    );
    {
        let result = TypeConfig::timeout(WAIT_TIMEOUT, leader.change_membership([0, 1], false)).await?;
        assert_eq!(
            promotion_error(VoterPromotionError::NotReachable { node_id: 1 }),
            result.unwrap_err()
        );

        let write = router.client_request(0, "unchanged-quorum", 0).await?;
        assert_eq!(log_index + 1, write.log_id.index());
        let removed = leader.change_membership(ChangeMembers::RemoveNodes(btreeset! {1}), false).await?;
        assert_eq!(log_index + 2, removed.log_id.index());
        assert_eq!(
            Some(Membership::new_with_defaults(vec![btreeset! {0}], [])),
            removed.membership
        );
    }

    Ok(())
}

/// A reachable learner must still catch up within the configured lag before promotion.
#[tracing::instrument]
#[test_harness::test(harness = ut_harness)]
async fn reject_reachable_learner_until_it_catches_up() -> Result<()> {
    let config = Config {
        enable_tick: false,
        enable_elect: false,
        replication_lag_threshold: 0,
        ..long_lease()
    };
    let mut router = RaftRouter::new(config)?;
    let log_index = router.new_cluster([0], [1]).await?;
    let leader = router.get_raft_handle(&0)?;

    tracing::info!(
        log_index,
        "--- withhold one log from learner 1 without blocking heartbeats"
    );
    let next_index = {
        router.set_append_entries_quota(Some(0));
        let response = router.client_request(0, "behind-leader", 0).await?;
        let refresh_started = TypeConfig::now();
        leader.trigger().heartbeat().await?;
        router
            .wait(&0)
            .metrics(
                |m| {
                    let ack = m.heartbeat.as_ref().and_then(|acks| acks.get(&1)).copied().flatten();
                    ack.is_some_and(|stamp| stamp.into_inner() >= refresh_started)
                },
                "learner answers an RPC but still lacks the log",
            )
            .await?;
        response.log_id.index()
    };

    let edit = ChangeMembers::AddVoterIds(btreeset! {1});
    tracing::info!(next_index, "--- reject despite a fresh acknowledgement");
    {
        let result = TypeConfig::timeout(WAIT_TIMEOUT, leader.change_membership(edit.clone(), false)).await?;
        let want = promotion_error(VoterPromotionError::NotCaughtUp {
            node_id: 1,
            matched_index: Some(log_index),
            required_index: next_index,
        });
        assert_eq!(want, result.unwrap_err());
    }

    tracing::info!(next_index, "--- let the learner catch up and retry the promotion");
    {
        router.set_append_entries_quota(None);
        router.wait(&0).replication(1, Some(next_index), 0).await?;
        let response = leader.change_membership(edit, false).await?;
        assert_eq!(next_index + 1, response.log_id.index());
        assert_eq!(
            Some(Membership::new_with_defaults(vec![btreeset! {0, 1}], [])),
            response.membership
        );
    }

    Ok(())
}

fn promotion_error(error: VoterPromotionError<u64>) -> RaftError<TypeConfig, ClientWriteError<TypeConfig>> {
    RaftError::APIError(ClientWriteError::ChangeMembershipError(
        ChangeMembershipError::VoterPromotion(error),
    ))
}
