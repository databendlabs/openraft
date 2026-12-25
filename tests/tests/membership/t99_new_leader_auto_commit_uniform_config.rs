use anyhow::Result;
use maplit::btreeset;
use openraft::Config;
use openraft::Entry;
use openraft::EntryPayload;
use openraft::Membership;
use openraft::RaftLogReader;
use openraft::ServerState;
use openraft::storage::RaftLogStorageExt;

use crate::fixtures::Node;
use crate::fixtures::RaftRouter;
use crate::fixtures::log_id;
use crate::fixtures::ut_harness;

/// A restarted leader keeps the joint membership until an explicit change finalizes it.
#[tracing::instrument]
#[test_harness::test(harness = ut_harness)]
async fn restart_with_joint_membership() -> Result<()> {
    let config = Config {
        enable_elect: false,
        enable_leader_restore: Some(true),
        ..Default::default()
    };
    let mut router = RaftRouter::new(config)?;

    tracing::info!(node = 0, "--- start a single-voter cluster");
    let log_index = router.new_cluster([0], []).await?;
    let joint_id = log_id(1, 0, log_index + 1);
    let voters = btreeset! {0, 1, 2};
    let joint = Membership::new_with_defaults(vec![btreeset! {0}, voters.clone()], []);

    tracing::info!(%joint_id, "--- seed the unfinished joint change in node 0's log and restart it");
    {
        let Node {
            log_store: mut store,
            state_machine,
            ..
        } = router.stop_node(0).await?;
        store
            .blocking_append([Entry {
                log_id: joint_id,
                timestamp: Default::default(),
                payload: EntryPayload::Membership(joint.clone()),
            }])
            .await?;

        router.new_raft_node(1).await?;
        router.new_raft_node(2).await?;
        router.new_raft_node_with_sto(0, store, state_machine).await?;
    }

    let blank_id = log_id(2, 0, joint_id.index + 1);
    tracing::info!(%blank_id, "--- the startup election commits the joint config and appends only a blank");
    {
        let wait = router.wait(&0);
        wait.state(ServerState::Leader, "node 0 wins the startup election").await?;
        let metrics = wait.applied_index_at_least(Some(blank_id.index), "startup blank applied").await?;
        assert_eq!(Some(blank_id), metrics.last_applied);
        assert_eq!(Some(joint_id), *metrics.committed_membership_config.log_id());
        assert_eq!(metrics.committed_membership_config, metrics.membership_config);
        assert_eq!(&joint, metrics.membership_config.membership());

        let (mut store, _) = router.get_storage_handle(&0)?;
        let entries = store.try_get_log_entries(joint_id.index..).await?;
        let [recovered, blank] = entries.as_slice() else {
            panic!("expected only the seeded joint entry and the startup blank, got {entries:?}");
        };
        assert_eq!(joint_id, recovered.log_id);
        assert_eq!(Some(joint), recovered.get_membership());
        assert_eq!(blank_id, blank.log_id);
        assert!(matches!(blank.payload, EntryPayload::Blank));
    }

    let uniform_id = log_id(2, 0, blank_id.index + 1);
    tracing::info!(%uniform_id, "--- explicitly finalize the joint change with one uniform entry");
    {
        let uniform = Membership::new_with_defaults(vec![voters.clone()], []);
        let leader = router.get_raft_handle(&0)?;
        let response = leader.change_membership(voters, false).await?;
        assert_eq!(uniform_id, response.log_id);
        let metrics = router.wait(&0).applied_index(Some(uniform_id.index), "uniform config applied").await?;
        assert_eq!(Some(uniform_id), *metrics.committed_membership_config.log_id());
        assert_eq!(metrics.committed_membership_config, metrics.membership_config);

        let (mut store, _) = router.get_storage_handle(&0)?;
        let entries = store.try_get_log_entries(uniform_id.index..).await?;
        let [final_entry] = entries.as_slice() else {
            panic!("expected one final membership entry, got {entries:?}");
        };
        assert_eq!(uniform_id, final_entry.log_id);
        assert_eq!(Some(uniform), final_entry.get_membership());
    }

    Ok(())
}
