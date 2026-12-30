use std::io;
use std::sync::Arc;

use futures::stream;
use maplit::btreeset;
use openraft::Config;
use openraft::LogState;
use openraft::OptionalSend;
use openraft::RaftLogReader;
use openraft::RaftSnapshotBuilder;
use openraft::StorageHelper;
use openraft::Vote;
use openraft::alias::EntryOf;
use openraft::alias::LogIdOf;
use openraft::alias::VoteOf;
use openraft::async_runtime::watch::WatchReceiver;
use openraft::raft::AppendEntriesRequest;
use openraft::storage::IOFlushed;
use openraft::storage::RaftLogStorage;
use openraft::storage::RaftLogStorageExt;
use openraft::storage::RaftStateMachine;
use openraft::testing::blank_ent;
use openraft::testing::membership_ent;
use openraft_memstore::TypeConfig;

use crate::fixtures::MemLogStore;
use crate::fixtures::MemRaft;
use crate::fixtures::RaftRouter;
use crate::fixtures::log_id;
use crate::fixtures::ut_harness;

/// Deletes are visible immediately, but can be lost on power failure. Only appends and votes
/// are required to be durable by RaftLogStorage. The state machine survives independently.
struct UnflushedDeletes {
    live: MemLogStore,
    disk: MemLogStore,
    fail_truncate: bool,
}

impl RaftLogStorage<TypeConfig> for UnflushedDeletes {
    type LogReader = MemLogStore;

    async fn get_log_state(&mut self) -> Result<LogState<TypeConfig>, io::Error> {
        self.live.get_log_state().await
    }

    async fn get_log_reader(&mut self) -> Self::LogReader {
        self.live.clone()
    }

    async fn save_vote(&mut self, vote: &VoteOf<TypeConfig>) -> Result<(), io::Error> {
        self.disk.save_vote(vote).await?;
        self.live.save_vote(vote).await
    }

    async fn save_committed(&mut self, committed: Option<LogIdOf<TypeConfig>>) -> Result<(), io::Error> {
        self.live.save_committed(committed).await
    }

    async fn read_committed(&mut self) -> Result<Option<LogIdOf<TypeConfig>>, io::Error> {
        self.live.read_committed().await
    }

    async fn append<I>(&mut self, entries: I, callback: IOFlushed<TypeConfig>) -> Result<(), io::Error>
    where
        I: IntoIterator<Item = EntryOf<TypeConfig>> + OptionalSend,
        I::IntoIter: OptionalSend,
    {
        let entries: Vec<_> = entries.into_iter().collect();
        let state = self.live.get_log_state().await?;
        self.disk.truncate_after(state.last_log_id).await?;
        if let Some(purged) = state.last_purged_log_id {
            self.disk.purge(purged).await?;
        }
        self.disk.blocking_append(entries.clone()).await.map_err(io::Error::other)?;
        self.live.append(entries, callback).await
    }

    async fn truncate_after(&mut self, after: Option<LogIdOf<TypeConfig>>) -> Result<(), io::Error> {
        if std::mem::take(&mut self.fail_truncate) {
            return Err(io::Error::other("injected truncation failure"));
        }
        self.live.truncate_after(after).await
    }

    async fn purge(&mut self, upto: LogIdOf<TypeConfig>) -> Result<(), io::Error> {
        self.live.purge(upto).await
    }
}

/// A valid snapshot may survive a crash while the conflicting, uncommitted log tail returns.
#[tracing::instrument]
#[test_harness::test(harness = ut_harness)]
async fn snapshot_with_unflushed_deletes_recovers() -> anyhow::Result<()> {
    let config = Arc::new(
        Config {
            enable_tick: false,
            enable_elect: false,
            enable_heartbeat: false,
            ..Default::default()
        }
        .validate()?,
    );
    let mut router = RaftRouter::new(config.as_ref().clone())?;

    for extra_uncommitted in [0, 2] {
        for saved_committed in [None, Some(log_id(1, 0, 2)), Some(log_id(2, 1, 4))] {
            for keep_snapshot in [false, true] {
                tracing::info!(
                    extra_uncommitted,
                    "--- append a durable term-1 tail, committing only through index 2"
                );
                let (live, sm) = router.new_store();
                let (mut disk, _) = router.new_store();
                let store = UnflushedDeletes {
                    live,
                    disk: disk.clone(),
                    fail_truncate: false,
                };
                let raft = MemRaft::new(0, config.clone(), router.clone(), store, sm.clone()).await?;
                let last_index = 4 + extra_uncommitted;
                let mut entries = vec![membership_ent::<TypeConfig>(1, 0, 0, vec![btreeset! {0,1,2}])];
                entries.extend((1..last_index).map(|i| blank_ent::<TypeConfig>(1, 0, i)));
                entries.push(membership_ent::<TypeConfig>(1, 0, last_index, vec![btreeset! {0,9}]));
                let result = raft
                    .append_entries(AppendEntriesRequest {
                        vote: Vote::new_committed(1, 0),
                        prev_log_id: None,
                        entries,
                        leader_commit: Some(log_id(1, 0, 2)),
                    })
                    .await?;
                assert_eq!(Ok(Some(log_id(1, 0, last_index))), result);
                raft.wait(None).applied_index(Some(2), "old committed prefix applied").await?;

                tracing::info!(extra_uncommitted, "--- install a term-2 snapshot at index 4");
                {
                    let (_, mut source_sm) = router.new_store();
                    let entries = [
                        membership_ent::<TypeConfig>(1, 0, 0, vec![btreeset! {0,1,2}]),
                        blank_ent::<TypeConfig>(1, 0, 1),
                        blank_ent::<TypeConfig>(1, 0, 2),
                        blank_ent::<TypeConfig>(2, 1, 3),
                        blank_ent::<TypeConfig>(2, 1, 4),
                    ];
                    source_sm.apply(stream::iter(entries.map(|e| Ok((e, None))))).await?;
                    let snapshot = source_sm.get_snapshot_builder().await.build_snapshot().await?;
                    raft.install_full_snapshot(Vote::new_committed(2, 1), snapshot).await?;
                }
                raft.shutdown().await?;
                disk.save_committed(saved_committed).await?;
                if keep_snapshot {
                    sm.clear_state_machine().await;
                } else {
                    sm.drop_snapshot().await;
                }

                tracing::info!(
                    extra_uncommitted,
                    keep_snapshot,
                    "--- power failure loses both deletes but retains the snapshot or applied state"
                );
                assert_eq!(Some(log_id(1, 0, last_index)), disk.get_log_state().await?.last_log_id);
                assert_eq!(Some(Vote::new_committed(2, 1)), disk.read_vote().await?);
                let (mut recovery_live, _) = router.new_store();
                recovery_live.blocking_append(disk.try_get_log_entries(..).await?).await?;
                recovery_live.save_vote(&Vote::new_committed(2, 1)).await?;
                recovery_live.save_committed(saved_committed).await?;
                let recovered = MemRaft::new(
                    0,
                    config.clone(),
                    router.clone(),
                    UnflushedDeletes {
                        live: recovery_live.clone(),
                        disk: disk.clone(),
                        fail_truncate: false,
                    },
                    sm.clone(),
                )
                .await;
                assert!(
                    recovered.is_ok(),
                    "startup must recover a valid snapshot with an unflushed conflicting tail: {recovered:?}"
                );
                let recovered = recovered?;
                recovered.wait(None).applied_index(Some(4), "snapshot applied after restart").await?;
                let metrics = recovered.metrics().borrow_watched().clone();
                assert_eq!(Some(log_id(2, 1, 4)), metrics.last_applied);
                assert_eq!(
                    btreeset! {0,1,2},
                    metrics.membership.last.as_ref().unwrap().payload.voter_ids().collect()
                );
                assert_eq!(Some(log_id(2, 1, 4)), recovery_live.get_log_state().await?.last_log_id);
                recovered.shutdown().await?;

                tracing::info!("--- another crash loses recovery's deletes as well");
                assert_eq!(Some(log_id(1, 0, last_index)), disk.get_log_state().await?.last_log_id);
                let recovered = MemRaft::new(0, config.clone(), router.clone(), disk.clone(), sm.clone()).await;
                assert!(
                    recovered.is_ok(),
                    "startup must recover a valid snapshot with an unflushed conflicting tail: {recovered:?}"
                );
                let recovered = recovered?;
                tracing::info!(
                    extra_uncommitted,
                    ?saved_committed,
                    keep_snapshot,
                    "--- accept a new leader entry after recovery"
                );
                let result = recovered
                    .append_entries(AppendEntriesRequest {
                        vote: Vote::new_committed(2, 1),
                        prev_log_id: Some(log_id(2, 1, 4)),
                        entries: vec![blank_ent::<TypeConfig>(2, 1, 5)],
                        leader_commit: Some(log_id(2, 1, 5)),
                    })
                    .await?;
                assert_eq!(Ok(Some(log_id(2, 1, 5))), result);
                recovered.wait(None).applied_index(Some(5), "new entry applied after recovery").await?;
                recovered.shutdown().await?;
            }
        }
    }
    Ok(())
}

/// A snapshot can replace uncommitted entries from terms newer than its last log ID.
#[tracing::instrument]
#[test_harness::test(harness = ut_harness)]
async fn snapshot_recovers_newer_uncommitted_tail() -> anyhow::Result<()> {
    let config = Arc::new(
        Config {
            enable_tick: false,
            enable_elect: false,
            enable_heartbeat: false,
            ..Default::default()
        }
        .validate()?,
    );
    let mut router = RaftRouter::new(config.as_ref().clone())?;
    let (live, mut sm) = router.new_store();
    let (mut disk, mut source_sm) = router.new_store();
    let store = UnflushedDeletes {
        live,
        disk: disk.clone(),
        fail_truncate: false,
    };
    let raft = MemRaft::new(0, config, router.clone(), store, sm.clone()).await?;

    tracing::info!("--- persist uncommitted entries at (T2, 0) and (T3, 1)");
    {
        for (term, index, prev_log_id, entry) in [
            (2, 0, None, membership_ent::<TypeConfig>(2, 1, 0, vec![btreeset! {0,9}])),
            (3, 1, Some(log_id(2, 1, 0)), blank_ent::<TypeConfig>(3, 1, 1)),
        ] {
            let result = raft
                .append_entries(AppendEntriesRequest {
                    vote: Vote::new_committed(term, 1),
                    prev_log_id,
                    entries: vec![entry],
                    leader_commit: None,
                })
                .await?;
            assert_eq!(Ok(Some(log_id(term, 1, index))), result);
        }
    }

    let snapshot_log_id = log_id(1, 1, 0);
    let installing_vote = Vote::new_committed(4, 1);
    tracing::info!(%snapshot_log_id, %installing_vote, "--- install the snapshot from the term-4 leader");
    {
        source_sm
            .apply(stream::iter([Ok((
                membership_ent::<TypeConfig>(1, 1, 0, vec![btreeset! {0,1,2}]),
                None,
            ))]))
            .await?;
        let snapshot = source_sm.get_snapshot_builder().await.build_snapshot().await?;
        raft.install_full_snapshot(installing_vote, snapshot).await?;
        raft.shutdown().await?;
    }

    tracing::info!(%snapshot_log_id, "--- restart with the installed snapshot and the unflushed deletes lost");
    {
        assert_eq!(Some(log_id(3, 1, 1)), disk.get_log_state().await?.last_log_id);
        assert_eq!(None, disk.read_committed().await?);
        let state = StorageHelper::new(&mut disk, &mut sm).with_id(0).get_initial_state().await?;
        assert_eq!(Some(&snapshot_log_id), state.log_ids.last());
        assert_eq!(Some(&snapshot_log_id), state.log_ids.purged());
        assert!(disk.try_get_log_entries(..).await?.is_empty());
        assert_eq!(&installing_vote, state.vote_ref());
        assert_eq!(Some(installing_vote), disk.read_vote().await?);
    }
    Ok(())
}

/// A snapshot can end past a shorter, higher-term uncommitted tail; startup recovers when the
/// truncation and purge are lost in a crash.
#[tracing::instrument]
#[test_harness::test(harness = ut_harness)]
async fn snapshot_recovers_shorter_higher_term_tail() -> anyhow::Result<()> {
    let config = Arc::new(
        Config {
            enable_tick: false,
            enable_elect: false,
            enable_heartbeat: false,
            ..Default::default()
        }
        .validate()?,
    );
    let mut router = RaftRouter::new(config.as_ref().clone())?;
    let (live, mut sm) = router.new_store();
    let (mut disk, mut source_sm) = router.new_store();
    let store = UnflushedDeletes {
        live,
        disk: disk.clone(),
        fail_truncate: false,
    };
    let raft = MemRaft::new(0, config.clone(), router.clone(), store, sm.clone()).await?;

    let snapshot_log_id = log_id(2, 1, 6);
    let installing_vote = Vote::new_committed(4, 1);

    tracing::info!("--- append a committed term-1 prefix and a shorter uncommitted term-3 membership tail");
    {
        let result = raft
            .append_entries(AppendEntriesRequest {
                vote: Vote::new_committed(1, 1),
                prev_log_id: None,
                entries: vec![
                    membership_ent::<TypeConfig>(1, 1, 0, vec![btreeset! {0,1,2}]),
                    membership_ent::<TypeConfig>(1, 1, 1, vec![btreeset! {0,1,2,3,4}]),
                ],
                leader_commit: Some(log_id(1, 1, 1)),
            })
            .await?;
        assert_eq!(Ok(Some(log_id(1, 1, 1))), result);
        raft.wait(None).applied_index(Some(1), "committed prefix applied").await?;

        let result = raft
            .append_entries(AppendEntriesRequest {
                vote: Vote::new_committed(3, 1),
                prev_log_id: Some(log_id(1, 1, 1)),
                entries: vec![membership_ent::<TypeConfig>(3, 1, 2, vec![btreeset! {1,2,3,4}])],
                leader_commit: Some(log_id(1, 1, 1)),
            })
            .await?;
        assert_eq!(Ok(Some(log_id(3, 1, 2))), result);
    }

    tracing::info!(
        %snapshot_log_id,
        %installing_vote,
        "--- install a snapshot ending past the shorter higher-term tail"
    );
    {
        let entries = [
            membership_ent::<TypeConfig>(1, 1, 0, vec![btreeset! {0,1,2}]),
            membership_ent::<TypeConfig>(1, 1, 1, vec![btreeset! {0,1,2,3,4}]),
            blank_ent::<TypeConfig>(2, 1, 2),
            blank_ent::<TypeConfig>(2, 1, 3),
            blank_ent::<TypeConfig>(2, 1, 4),
            blank_ent::<TypeConfig>(2, 1, 5),
            blank_ent::<TypeConfig>(2, 1, 6),
        ];
        source_sm.apply(stream::iter(entries.map(|e| Ok((e, None))))).await?;
        let snapshot = source_sm.get_snapshot_builder().await.build_snapshot().await?;
        assert_eq!(Some(snapshot_log_id), snapshot.meta.last_log_id().cloned());
        raft.install_full_snapshot(installing_vote, snapshot).await?;
        raft.shutdown().await?;
    }

    tracing::info!("--- power failure loses the truncation and purge, keeping the stale tail");
    {
        let disk_state = disk.get_log_state().await?;
        assert_eq!(None, disk_state.last_purged_log_id);
        assert_eq!(Some(log_id(3, 1, 2)), disk_state.last_log_id);
        assert_eq!(Some(installing_vote), disk.read_vote().await?);
        assert_eq!(
            Some(snapshot_log_id),
            sm.applied_state().await?.last_applied.map(|entry| entry.log_id)
        );
    }

    tracing::info!("--- restart from the surviving snapshot and stale log tail");
    {
        let (mut recovery_live, _) = router.new_store();
        recovery_live.blocking_append(disk.try_get_log_entries(..).await?).await?;
        recovery_live.save_vote(&installing_vote).await?;
        let recovered = MemRaft::new(
            0,
            config,
            router.clone(),
            UnflushedDeletes {
                live: recovery_live.clone(),
                disk: disk.clone(),
                fail_truncate: false,
            },
            sm.clone(),
        )
        .await;
        assert!(
            recovered.is_ok(),
            "startup must recover a snapshot past a shorter higher-term tail: {recovered:?}"
        );
        let recovered = recovered?;

        let live_state = recovery_live.get_log_state().await?;
        assert_eq!(Some(snapshot_log_id), live_state.last_purged_log_id);
        assert_eq!(Some(snapshot_log_id), live_state.last_log_id);
        assert!(recovery_live.try_get_log_entries(..).await?.is_empty());

        recovered.wait(None).applied_index(Some(6), "snapshot applied after restart").await?;
        let metrics = recovered.metrics().borrow_watched().clone();
        assert_eq!(Some(snapshot_log_id), metrics.last_applied);
        assert_eq!(
            btreeset! {0,1,2,3,4},
            metrics.membership.last.as_ref().unwrap().payload.voter_ids().collect()
        );

        tracing::info!("--- accept a new leader entry after the snapshot boundary");
        let result = recovered
            .append_entries(AppendEntriesRequest {
                vote: installing_vote,
                prev_log_id: Some(snapshot_log_id),
                entries: vec![blank_ent::<TypeConfig>(4, 1, 7)],
                leader_commit: Some(log_id(4, 1, 7)),
            })
            .await?;
        assert_eq!(Ok(Some(log_id(4, 1, 7))), result);
        recovered.wait(None).applied_index(Some(7), "new entry applied after recovery").await?;
        recovered.shutdown().await?;
    }

    Ok(())
}

/// A missing or stale vote must stop recovery before it rewrites either store.
#[tracing::instrument]
#[test_harness::test(harness = ut_harness)]
async fn startup_rejects_vote_behind_snapshot_or_applied_state() -> anyhow::Result<()> {
    let mut router = RaftRouter::new(Config::default())?;
    let applied_log_id = log_id(2, 1, 4);

    for snapshot_only in [false, true] {
        for saved_vote in [None, Some(Vote::new_committed(1, 0)), Some(Vote::new(2, 1))] {
            tracing::info!(?saved_vote, snapshot_only, %applied_log_id, "--- persist a conflicting log tail and a recovery point ahead of the saved vote");
            let (mut store, mut sm) = router.new_store();
            if let Some(vote) = saved_vote {
                store.save_vote(&vote).await?;
            }
            store.blocking_append((0..=5).map(|i| blank_ent::<TypeConfig>(1, 0, i))).await?;
            sm.apply(stream::iter([Ok((
                membership_ent::<TypeConfig>(2, 1, 4, vec![btreeset! {0,1,2}]),
                None,
            ))]))
            .await?;
            if snapshot_only {
                sm.get_snapshot_builder().await.build_snapshot().await?;
                sm.clear_state_machine().await;
            }

            tracing::info!(
                ?saved_vote,
                snapshot_only,
                "--- reject startup without restoring the snapshot or deleting the tail"
            );
            {
                let before = store.get_log_state().await?;
                let error = StorageHelper::new(&mut store, &mut sm).with_id(0).get_initial_state().await.unwrap_err();
                assert!(error.to_string().contains("does not cover recovery log ID"), "{error}");
                assert_eq!(saved_vote, store.read_vote().await?);
                assert_eq!(before, store.get_log_state().await?);
                assert_eq!(
                    (!snapshot_only).then_some(applied_log_id),
                    sm.applied_state().await?.last_applied.map(|entry| entry.log_id)
                );
            }
        }
    }
    Ok(())
}

/// Startup must not replay a committed log whose vote is missing or too old.
#[tracing::instrument]
#[test_harness::test(harness = ut_harness)]
async fn startup_rejects_vote_behind_replay_endpoint() -> anyhow::Result<()> {
    let mut router = RaftRouter::new(Config::default())?;
    let (mut store, mut sm) = router.new_store();
    let committed = log_id(2, 1, 0);
    let saved_vote = Vote::new_committed(1, 0);

    tracing::info!(%committed, %saved_vote, "--- persist a replay endpoint ahead of the saved vote");
    {
        store.save_vote(&saved_vote).await?;
        store.blocking_append([blank_ent::<TypeConfig>(2, 1, 0)]).await?;
        store.save_committed(Some(committed)).await?;
    }

    tracing::info!(%committed, "--- reject startup without replaying the log");
    {
        let error = StorageHelper::new(&mut store, &mut sm).with_id(0).get_initial_state().await.unwrap_err();
        assert!(error.to_string().contains("does not cover recovery log ID"), "{error}");
        assert_eq!(None, sm.applied_state().await?.last_applied);
        assert_eq!(Some(saved_vote), store.read_vote().await?);
    }
    Ok(())
}

/// An applied log ID that differs from the purge boundary contradicts committed history.
#[tracing::instrument]
#[test_harness::test(harness = ut_harness)]
async fn startup_rejects_conflicting_purged_log_id() -> anyhow::Result<()> {
    let mut router = RaftRouter::new(Config::default())?;
    let (mut store, mut sm) = router.new_store();

    tracing::info!("--- persist a purge boundary at (T1, 4) and an applied log ID at (T2, 4)");
    {
        store.save_vote(&Vote::new_committed(2, 1)).await?;
        store.blocking_append((0..=5).map(|i| blank_ent::<TypeConfig>(1, 0, i))).await?;
        store.purge(log_id(1, 0, 4)).await?;
        sm.apply(stream::iter([Ok((blank_ent::<TypeConfig>(2, 1, 4), None))])).await?;
    }

    tracing::info!("--- refuse recovery without changing the log store");
    {
        let before = store.get_log_state().await?;
        let error = StorageHelper::new(&mut store, &mut sm).with_id(0).get_initial_state().await.unwrap_err();
        assert!(error.to_string().contains("inverted log order"), "{error}");
        assert_eq!(before, store.get_log_state().await?);
    }
    Ok(())
}

/// When the log is longer than `last_applied` and matches `last_applied` at that index, startup
/// keeps the log tail intact.
#[tracing::instrument]
#[test_harness::test(harness = ut_harness)]
async fn startup_keeps_compatible_longer_log() -> anyhow::Result<()> {
    let mut router = RaftRouter::new(Config::default())?;
    let (mut store, mut sm) = router.new_store();
    let newer_vote = Vote::new(3, 0);
    store.save_vote(&newer_vote).await?;
    let entries = [
        membership_ent::<TypeConfig>(1, 0, 0, vec![btreeset! {0,1,2}]),
        blank_ent::<TypeConfig>(1, 0, 1),
        blank_ent::<TypeConfig>(1, 0, 2),
        blank_ent::<TypeConfig>(2, 1, 3),
        blank_ent::<TypeConfig>(2, 1, 4),
        blank_ent::<TypeConfig>(2, 1, 5),
        blank_ent::<TypeConfig>(2, 1, 6),
    ];
    store.blocking_append(entries).await?;
    sm.apply(stream::iter([Ok((
        membership_ent::<TypeConfig>(2, 1, 4, vec![btreeset! {0,1,2}]),
        None,
    ))]))
    .await?;

    let state = StorageHelper::new(&mut store, &mut sm).with_id(0).get_initial_state().await?;
    assert_eq!(None, state.log_ids.purged());
    assert_eq!(Some(&log_id(2, 1, 6)), state.log_ids.last());
    assert_eq!(Some(log_id(2, 1, 6)), store.get_log_state().await?.last_log_id);
    assert_eq!(&newer_vote, state.vote_ref());
    assert_eq!(Some(newer_vote), store.read_vote().await?);
    Ok(())
}

/// When the log has a hole at `last_applied.index()` (cannot confirm compatibility with
/// `last_applied`), startup truncates and purges through `last_applied`.
#[tracing::instrument]
#[test_harness::test(harness = ut_harness)]
async fn startup_recovers_hole_at_applied_index() -> anyhow::Result<()> {
    let mut router = RaftRouter::new(Config::default())?;
    let (mut store, mut sm) = router.new_store();
    // Entries 0..=4 are missing; only 5..=6 exist in the log store.
    store.save_vote(&Vote::new_committed(2, 1)).await?;
    store.blocking_append([blank_ent::<TypeConfig>(2, 1, 5), blank_ent::<TypeConfig>(2, 1, 6)]).await?;
    sm.apply(stream::iter([Ok((
        membership_ent::<TypeConfig>(2, 1, 4, vec![btreeset! {0,1,2}]),
        None,
    ))]))
    .await?;

    let state = StorageHelper::new(&mut store, &mut sm).with_id(0).get_initial_state().await?;
    assert_eq!(Some(&log_id(2, 1, 4)), state.log_ids.purged());
    assert_eq!(Some(&log_id(2, 1, 4)), state.log_ids.last());
    assert_eq!(Some(log_id(2, 1, 4)), state.snapshot_meta.last_log_id().cloned());
    assert_eq!(Some(*state.vote_ref()), store.read_vote().await?);
    Ok(())
}

/// When an entry before `last_applied` is missing while `last_applied.index()` itself matches
/// the log, startup treats it as a storage failure and returns an error rather than hiding it.
#[tracing::instrument]
#[test_harness::test(harness = ut_harness)]
async fn startup_rejects_missing_entry_before_applied_index() -> anyhow::Result<()> {
    let mut router = RaftRouter::new(Config::default())?;
    let (mut store, mut sm) = router.new_store();
    store.save_vote(&Vote::new_committed(2, 1)).await?;
    // Indices 0..=2 are missing, while 3..=6 exist and 4 matches `last_applied`.
    store
        .blocking_append([
            blank_ent::<TypeConfig>(2, 1, 3),
            blank_ent::<TypeConfig>(2, 1, 4),
            blank_ent::<TypeConfig>(2, 1, 5),
            blank_ent::<TypeConfig>(2, 1, 6),
        ])
        .await?;
    sm.apply(stream::iter([Ok((
        membership_ent::<TypeConfig>(2, 1, 4, vec![btreeset! {0,1,2}]),
        None,
    ))]))
    .await?;

    let err = StorageHelper::new(&mut store, &mut sm).with_id(0).get_initial_state().await.unwrap_err();
    assert!(err.to_string().contains("log entry not found"), "{err}");
    Ok(())
}

/// A genuine hole needs only a purge, even when truncation would fail.
#[tracing::instrument]
#[test_harness::test(harness = ut_harness)]
async fn startup_with_hole_does_not_truncate() -> anyhow::Result<()> {
    let mut router = RaftRouter::new(Config::default())?;
    let (mut live, mut sm) = router.new_store();
    let (disk, _) = router.new_store();
    live.save_vote(&Vote::new_committed(2, 1)).await?;
    live.blocking_append((0..=3).map(|i| blank_ent::<TypeConfig>(1, 0, i))).await?;
    sm.apply(stream::iter([Ok((
        membership_ent::<TypeConfig>(2, 1, 4, vec![btreeset! {0,1,2}]),
        None,
    ))]))
    .await?;
    let mut store = UnflushedDeletes {
        live,
        disk,
        fail_truncate: true,
    };

    tracing::info!("--- recover the hole without attempting to truncate the shorter log tail");
    let state = StorageHelper::new(&mut store, &mut sm).with_id(0).get_initial_state().await?;
    assert!(store.fail_truncate, "a genuine hole must not call truncate_after");
    assert_eq!(Some(&log_id(2, 1, 4)), state.log_ids.last());
    assert_eq!(Some(&log_id(2, 1, 4)), state.log_ids.purged());
    assert_eq!(Some(log_id(2, 1, 4)), state.snapshot_meta.last_log_id().cloned());
    Ok(())
}

/// A failed recovery write must be returned to the caller, without accepting the dirty tail.
#[tracing::instrument]
#[test_harness::test(harness = ut_harness)]
async fn startup_returns_truncation_error() -> anyhow::Result<()> {
    let mut router = RaftRouter::new(Config::default())?;
    let (mut live, mut sm) = router.new_store();
    let (disk, _) = router.new_store();
    live.save_vote(&Vote::new_committed(2, 1)).await?;
    live.blocking_append((0..=5).map(|i| blank_ent::<TypeConfig>(1, 0, i))).await?;
    sm.apply(stream::iter([Ok((blank_ent::<TypeConfig>(2, 1, 4), None))])).await?;
    let before = live.get_log_state().await?;
    let mut store = UnflushedDeletes {
        live: live.clone(),
        disk,
        fail_truncate: true,
    };
    let error = StorageHelper::new(&mut store, &mut sm).with_id(0).get_initial_state().await.unwrap_err();
    assert!(error.to_string().contains("injected truncation failure"), "{error}");
    assert_eq!(before, live.get_log_state().await?);
    let state = StorageHelper::new(&mut store, &mut sm).with_id(0).get_initial_state().await?;
    assert_eq!(Some(&log_id(2, 1, 4)), state.log_ids.last());
    Ok(())
}
