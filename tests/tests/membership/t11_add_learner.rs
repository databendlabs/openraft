use anyhow::Result;
use maplit::btreemap;
use maplit::btreeset;
use openraft::Config;
use openraft::EntryPayload;
use openraft::Membership;
use openraft::RaftLogReader;
use openraft::SnapshotPolicy;
use openraft::StorageHelper;
use openraft::async_runtime::Select2;
use openraft::async_runtime::WatchReceiver;
use openraft::errors::ChangeMembershipError;
use openraft::errors::ClientWriteError;
use openraft::errors::InProgress;
use openraft::impls::ChangeMembers;
use openraft::type_config::TypeConfigExt;
use openraft_memstore::ClientRequest;
use openraft_memstore::IntoMemClientRequest;
use openraft_memstore::TypeConfig;

use crate::fixtures::RaftRouter;
use crate::fixtures::WAIT_TIMEOUT;
use crate::fixtures::log_id;
use crate::fixtures::long_lease;
use crate::fixtures::rpc_kind::RpcKind;
use crate::fixtures::rpc_rule::RpcRule;
use crate::fixtures::timeout;
use crate::fixtures::ut_harness;

#[tracing::instrument]
#[test_harness::test(harness = ut_harness)]
async fn add_learner_basic() -> Result<()> {
    let config = Config {
        replication_lag_threshold: 0,
        snapshot_policy: SnapshotPolicy::Never,
        enable_tick: false,
        enable_elect: false,
        ..Default::default()
    };
    let mut router = RaftRouter::new(config)?;

    let mut log_index = router.new_cluster([0], []).await?;

    tracing::info!(log_index, "--- re-adding leader commits a new log but does nothing");
    {
        let res = router.add_learner(0, 0).await?;
        log_index += 1;

        assert_eq!(log_index, res.log_id.index());
        router.wait(&0).applied_index(Some(log_index), "commit re-adding leader log").await?;
    }

    tracing::info!(log_index, "--- write up to index 1000 so learner 1 must catch up");
    {
        router.client_request_many(0, "learner_add", 1000 - log_index as usize).await?;
        log_index = 1000;
        router.wait(&0).applied_index(Some(log_index), "write 1000 logs to leader").await?;
    }

    router.new_raft_node(1).await?;
    let leader = router.get_raft_handle(&0)?;
    log_index += 1;

    tracing::info!(
        log_index,
        "--- block replication to learner 1 while the leader applies its addition"
    );
    let (blocked, adding) = {
        let blocked = router.add_rpc_rule(RpcRule::new(0, 1, RpcKind::AppendEntries));
        let mut adding = Box::pin(leader.add_learner(1, (), true));
        let wait = router.wait(&0);
        let applied = wait.applied_index(Some(log_index), "leader applies learner addition");
        match TypeConfig::select2(adding.as_mut(), applied).await {
            Select2::First(res) => panic!("add_learner returned while replication was blocked: {res:?}"),
            Select2::Second(res) => res?,
        };

        // The write response is sent before the leader reports the entry applied.
        let polled = futures::poll!(adding.as_mut());
        assert!(
            polled.is_pending(),
            "add_learner returned before learner 1 caught up: {polled:?}"
        );
        (blocked, adding)
    };

    tracing::info!(
        log_index,
        "--- release replication and check the match when add_learner returns"
    );
    {
        router.remove_rpc_rule(blocked);
        let res = TypeConfig::timeout(WAIT_TIMEOUT, adding).await??;

        assert_eq!(log_id(1, 0, log_index), res.log_id);
        let metrics = leader.metrics().borrow_watched().clone();
        let replication = metrics.replication.as_ref().expect("node 0 remains leader");
        assert_eq!(Some(&Some(res.log_id)), replication.get(&1));

        let (mut sto1, _sm1) = router.get_storage_handle(&1)?;
        let logs = sto1.try_get_log_entries(..).await?;
        assert_eq!(Some(&res.log_id), logs.last().map(|entry| &entry.log_id));
        assert_eq!(log_index + 1, logs.len() as u64);
    }

    tracing::info!(
        log_index,
        "--- separately wait for learner 1 to apply the membership entry"
    );
    {
        router.wait(&1).applied_index(Some(log_index), "learner applies membership").await?;
    }

    tracing::info!(log_index, "--- re-add node-1, nothing changes");
    {
        let res = router.add_learner(0, 1).await?;
        log_index += 1;

        assert_eq!(log_index, res.log_id.index());
        router.wait(&0).applied_index(Some(log_index), "commit re-adding node-1 log").await?;

        let metrics = router.get_raft_handle(&0)?.metrics().borrow_watched().clone();
        let membership = &metrics.membership.last.as_ref().unwrap().payload;
        let node_ids = membership.nodes().map(|(id, _)| *id).collect::<Vec<_>>();
        assert_eq!(vec![0, 1], node_ids);
    }

    Ok(())
}

#[tracing::instrument]
#[test_harness::test(harness = ut_harness)]
async fn add_learner_non_blocking() -> Result<()> {
    //
    // - Add leader, expect NoChange
    // - Add a learner, expect raft to block until catching up.
    // - Re-add should fail.

    let config = Config {
        replication_lag_threshold: 0,
        enable_tick: false,
        enable_elect: false,
        ..Default::default()
    };
    let mut router = RaftRouter::new(config)?;

    let mut log_index = router.new_cluster([0], []).await?;

    tracing::info!(log_index, "--- add new node node-1, in non blocking mode");
    {
        tracing::info!(log_index, "--- write up to 100 logs");

        router.client_request_many(0, "learner_add", 100 - log_index as usize).await?;
        log_index = 100;

        router.wait(&0).applied_index(Some(log_index), "received 100 logs").await?;

        router.new_raft_node(1).await?;

        // Replication problem should not block adding-learner in non-blocking mode.
        router.set_network_error(1, true);

        let raft = router.get_raft_handle(&0)?;
        raft.add_learner(1, (), false).await?;

        // `Some(&None)` means a replication slot exists and no successful match has been reported.
        // `None` means metrics have no slot yet.
        tracing::info!(log_index, "--- replication slot for node 1 is present and unmatched");
        let metrics = router
            .wait(&0)
            .metrics(
                |m| {
                    let Some(replication) = &m.replication else {
                        return false;
                    };
                    replication.contains_key(&1)
                },
                "replication slot for node 1 is present",
            )
            .await?;

        let replication = metrics.replication.as_ref().unwrap();
        let n1_repl = replication.get(&1);
        assert_eq!(Some(&None), n1_repl, "no replication state to the learner is reported");
    }

    Ok(())
}

/// Adding or re-adding a learner to a committed joint membership writes one entry that keeps every
/// voter set.
#[tracing::instrument]
#[test_harness::test(harness = ut_harness)]
async fn add_learner_preserves_committed_joint_membership() -> Result<()> {
    let config = Config {
        replication_lag_threshold: 0,
        enable_tick: false,
        enable_heartbeat: false,
        enable_elect: false,
        ..long_lease()
    };
    let mut router = RaftRouter::new(config)?;
    let mut log_index = router.new_cluster([0, 1, 2], [3, 4]).await?;
    let leader = router.get_raft_handle(&0)?;
    let configs = vec![btreeset! {0, 1, 2}, btreeset! {1, 2, 3}];
    let mut learners = vec![4];

    tracing::info!(
        log_index,
        "--- commit a joint membership with leader 0 in its first set only"
    );
    {
        let joint = Membership::new_with_defaults(configs.clone(), learners.iter().copied());
        let response = leader.append_membership(joint.clone(), EntryPayload::Blank, []).await?;
        log_index += 1;
        assert_eq!(log_index, response.log_id.index());
        assert_eq!(Some(joint), response.membership);
        router.wait_applied_at_least([0, 1, 2, 3, 4], log_index, "joint membership applied").await?;
    }

    for (node_id, blocking) in [(5, false), (6, true)] {
        tracing::info!(
            log_index,
            node_id,
            blocking,
            "--- add a learner to the joint membership"
        );
        {
            router.new_raft_node(node_id).await?;
            let response = leader.add_learner(node_id, (), blocking).await?;
            log_index += 1;
            learners.push(node_id);

            let expected = Membership::new_with_defaults(configs.clone(), learners.iter().copied());
            assert_eq!(log_index, response.log_id.index());
            assert_eq!(Some(&expected), response.membership.as_ref());
            let metrics = router.wait(&0).applied_index(Some(log_index), "add learner applied").await?;
            assert_eq!(Some(log_index), metrics.last_log_index);
            assert_eq!(expected, metrics.membership.last.as_ref().unwrap().payload);
            router.wait(&node_id).applied_index(Some(log_index), "new learner catches up").await?;
        }
    }

    let expected = Membership::new_with_defaults(configs, learners);
    for (node_id, blocking) in [(0, true), (3, false), (4, true)] {
        tracing::info!(
            log_index,
            node_id,
            blocking,
            "--- re-add a node without changing its role"
        );
        {
            let response = leader.add_learner(node_id, (), blocking).await?;
            log_index += 1;

            assert_eq!(log_index, response.log_id.index());
            assert_eq!(Some(&expected), response.membership.as_ref());
            let metrics = router.wait(&0).applied_index(Some(log_index), "re-add applied").await?;
            assert_eq!(Some(log_index), metrics.last_log_index);
            assert_eq!(expected, metrics.membership.last.as_ref().unwrap().payload);
        }
    }

    Ok(())
}

#[tracing::instrument]
#[test_harness::test(harness = ut_harness)]
async fn add_learner_with_set_nodes() -> Result<()> {
    // Add learners and update nodes with ChangeMembers::SetNodes
    // Node updating is ensured by unit tests of ChangeMembers
    let config = Config {
        replication_lag_threshold: 0,
        enable_tick: false,
        enable_elect: false,
        ..long_lease()
    };
    let mut router = RaftRouter::new(config)?;

    let log_index = router.new_cluster([0, 1, 2], []).await?;

    tracing::info!(log_index, "--- set node 2 and 4");
    {
        router.new_raft_node(4).await?;

        let raft = router.get_raft_handle(&0)?;
        raft.change_membership(ChangeMembers::SetNodes(btreemap! {2=>(), 4=>()}), true).await?;

        router
            .wait(&0)
            .metrics(
                |m| {
                    m.membership
                        .last
                        .as_ref()
                        .is_some_and(|entry| entry.payload.nodes().map(|(id, _)| *id).eq([0, 1, 2, 4]))
                },
                "set node 2 and 4",
            )
            .await?;
    }

    Ok(())
}

/// When the previous membership is not yet committed, add-learner should fail.
///
/// Because adding learner is also a change-membership operation, a new membership config log will
/// let raft consider the previous membership config log as committed, which is actually not.
#[tracing::instrument]
#[test_harness::test(harness = ut_harness)]
async fn add_learner_when_previous_membership_not_committed() -> Result<()> {
    let config = Config {
        enable_tick: false,
        enable_elect: false,
        ..Default::default()
    };
    let mut router = RaftRouter::new(config)?;

    let log_index = router.new_cluster([0], [1]).await?;

    tracing::info!(
        log_index,
        "--- block new replication after the leader has observed learner 1 catch up"
    );
    {
        router.wait(&0).replication(1, Some(log_index), 0).await?;
        router.set_append_entries_quota(Some(0));

        let node = router.get_raft_handle(&0)?;
        TypeConfig::spawn(async move {
            let res = node.change_membership([0, 1], false).await;
            tracing::info!("do not expect res: {:?}", res);
            unreachable!("do not expect any res");
        });

        let node = router.get_raft_handle(&0)?;
        node.wait(timeout()).log_index(Some(log_index + 1), "membership appended").await?;
    }

    tracing::info!(log_index, "--- refresh the lease without committing the membership");
    {
        let node = router.get_raft_handle(&0)?;
        let refresh_started = TypeConfig::now();
        node.trigger().heartbeat().await?;
        node.wait(timeout())
            .leader_with_quorum_acked(Some(refresh_started), "leader lease refreshed")
            .await?;
    }

    tracing::info!(log_index, "--- add new node node-1, in non blocking mode");
    {
        let node = router.get_raft_handle(&0)?;
        let res = node.add_learner(2, (), true).await;
        tracing::debug!("res: {:?}", res);

        let err = res.unwrap_err().into_api_error().unwrap();
        assert_eq!(
            ClientWriteError::ChangeMembershipError(ChangeMembershipError::InProgress(InProgress {
                committed: Some(log_id(1, 0, 2)),
                membership_log_id: Some(log_id(1, 0, log_index + 1))
            })),
            err
        );
    }

    Ok(())
}

/// add a learner, then shutdown the leader to make leader transferred,
/// check after new leader come, the learner can receive new log.
#[tracing::instrument]
#[test_harness::test(harness = ut_harness)]
async fn check_learner_after_leader_transferred() -> Result<()> {
    // Setup test dependencies.
    let config = Config {
        enable_elect: false,
        ..long_lease()
    };
    let mut router = RaftRouter::new(config)?;

    tracing::info!("--- initializing cluster members: 0,1; learners: 2");
    let mut log_index = router.new_cluster([0, 1], [2]).await?;

    // Submit a config change which adds two new nodes and removes the current leader.
    let orig_leader_id = router.leader().expect("expected the cluster to have a leader");
    assert_eq!(0, orig_leader_id, "expected original leader to be node 0");

    router.new_raft_node(3).await?;
    router.new_raft_node(4).await?;
    router.add_learner(orig_leader_id, 3).await?;
    router.add_learner(orig_leader_id, 4).await?;
    log_index += 2;
    for id in [0, 1] {
        router.wait(&id).applied_index(Some(log_index), "add learner").await?;
    }

    let node = router.get_raft_handle(&orig_leader_id)?;
    for id in [3, 4] {
        router.wait(&orig_leader_id).replication(id, Some(log_index), 0).await?;
    }
    node.change_membership([1, 3, 4], false).await?;
    log_index += 2; // 2 change_membership log

    tracing::info!(log_index, "--- old leader commits 2 membership log");
    {
        router
            .wait(&orig_leader_id)
            .applied_index(Some(log_index), "old leader commits 2 membership log")
            .await?;
    }

    tracing::info!(log_index, "--- new cluster commits 2 membership logs");
    {
        // leader commit a new log.
        log_index += 1;

        for id in [1, 3, 4] {
            router
                .wait(&id)
                .applied_index_at_least(
                    Some(log_index),
                    "node in new cluster finally commit at least one blank leader-initialize log",
                )
                .await?;
        }
    }

    tracing::info!(log_index, "--- check new cluster membership");
    {
        let (mut sto1, mut sm1) = router.get_storage_handle(&1)?;
        let m = StorageHelper::new(&mut sto1, &mut sm1).get_membership().await?;

        // new membership is applied, thus get_membership() only returns one entry.

        assert_eq!(
            &Membership::new_with_defaults(vec![btreeset! {1,3,4}], btreeset! {2}),
            &m.committed().unwrap().payload,
            "membership should be overridden by the snapshot"
        );
        assert_eq!(
            &Membership::new_with_defaults(vec![btreeset! {1,3,4}], btreeset! {2}),
            &m.effective().unwrap().payload,
            "membership should be overridden by the snapshot"
        );
    }

    tracing::info!(log_index, "--- check learner in new cluster can receive new log");
    {
        // Find the leader from a node in the new cluster {1,3,4}.
        // Node 0 is no longer in the membership and may still hold a stale
        // committed vote pointing to itself, so we must not rely on it.
        let metrics = router.wait(&1).metrics(|m| m.current_leader.is_some(), "wait for new leader").await?;
        let new_leader = metrics.current_leader.unwrap();

        let request = ClientRequest::make_request("0", 0);
        let node = router.get_raft_handle(&new_leader)?;
        let response = node.client_write(request).await?;
        log_index = response.log_id.index();

        for i in [1, 2, 3, 4] {
            router.wait(&i).applied_index_at_least(Some(log_index), "learner recv new log").await?;
        }
    }

    Ok(())
}
