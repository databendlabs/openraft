use maplit::btreeset;

use crate::Membership;
use crate::Vote;
use crate::engine::testing::UTConfig;
use crate::engine::testing::log_id;
use crate::raft_state::LogStateReader;
use crate::storage::RaftLogStorage;
use crate::storage::RaftLogStorageExt;
use crate::storage::RaftStateMachine;
use crate::storage::StorageHelper;
use crate::storage::testing::MemLog;
use crate::storage::testing::MemStateMachine;
use crate::storage::testing::SmData;
use crate::type_config::TypeConfigExt;
use crate::type_config::alias::AtLogPositionOf;
use crate::type_config::alias::EntryOf;
use crate::type_config::alias::LogIdOf;
use crate::type_config::alias::SnapshotMetaOf;
use crate::type_config::alias::StoredMembershipOf;

type C = UTConfig;

fn blank(term: u64, index: u64) -> EntryOf<C> {
    EntryOf::<C>::new_blank(log_id(term, 1, index))
}

fn m12() -> Membership<u64, ()> {
    Membership::new_with_defaults(vec![btreeset! {1, 2}], [])
}

fn m123() -> Membership<u64, ()> {
    Membership::new_with_defaults(vec![btreeset! {1, 2, 3}], [])
}

/// A state machine that has applied through `applied`, with no membership.
fn applied_through(applied: LogIdOf<C>) -> SmData {
    SmData {
        last_applied: Some(AtLogPositionOf::<C, ()>::new(applied, ())),
        last_membership: None,
    }
}

/// A transient state machine recovers from its snapshot, and one that already holds the
/// snapshot's state does not install it again.
#[test]
fn get_initial_state_installs_only_a_newer_snapshot() -> anyhow::Result<()> {
    C::run(async {
        let mut log = MemLog::default();
        log.save_vote(&Vote::new_committed(1, 1)).await?;
        log.purge(log_id(1, 1, 3)).await?;

        let snapshot_data = applied_through(log_id(1, 1, 3));
        let meta = SnapshotMetaOf::<C>::new(Some(AtLogPositionOf::<C, ()>::new(log_id(1, 1, 3), ())), None);

        tracing::info!("--- the state machine lost what it applied: the snapshot restores it");
        {
            let mut sm = MemStateMachine::default();
            sm.0.lock().unwrap().snapshot = Some((meta.clone(), snapshot_data.clone()));

            let state = StorageHelper::new(&mut log, &mut sm).get_initial_state().await?;

            assert_eq!(Some(&log_id(1, 1, 3)), state.io_applied());
            assert_eq!(
                Some(log_id(1, 1, 3)),
                sm.applied_state().await?.last_applied.map(|entry| entry.log_id)
            );
            assert_eq!(1, sm.0.lock().unwrap().installs);
        }

        tracing::info!("--- the state machine holds the snapshot's state: nothing is installed");
        {
            let mut sm = MemStateMachine::default();
            sm.0.lock().unwrap().data = snapshot_data.clone();
            sm.0.lock().unwrap().snapshot = Some((meta, snapshot_data));

            let state = StorageHelper::new(&mut log, &mut sm).get_initial_state().await?;

            assert_eq!(Some(&log_id(1, 1, 3)), state.io_applied());
            assert_eq!(0, sm.0.lock().unwrap().installs);
        }

        anyhow::Ok(())
    })
}

/// A saved vote of an earlier term than the applied log cannot have been saved before that log
/// was replicated: the store is corrupted.
#[test]
fn get_initial_state_rejects_a_vote_behind_the_applied_log() -> anyhow::Result<()> {
    C::run(async {
        let mut log = MemLog::default();
        log.save_vote(&Vote::new_committed(1, 1)).await?;

        let mut sm = MemStateMachine::default();
        sm.0.lock().unwrap().data = applied_through(log_id(2, 1, 3));

        let err = StorageHelper::new(&mut log, &mut sm).get_initial_state().await.unwrap_err();

        let err = err.to_string();
        assert!(err.starts_with("when Read Vote: "), "got: {}", err);
        assert!(err.contains("does not cover recovery log ID"), "got: {}", err);

        anyhow::Ok(())
    })
}

/// An entry at the applied index, of a later term than the applied log ID, does not match it:
/// the log is cut back to the applied log ID.
#[test]
fn get_initial_state_removes_a_later_term_at_the_applied_index() -> anyhow::Result<()> {
    C::run(async {
        let mut log = MemLog::default();
        log.save_vote(&Vote::new_committed(2, 1)).await?;
        log.blocking_append([blank(1, 1), blank(1, 2), blank(2, 3)]).await?;

        let mut sm = MemStateMachine::default();
        sm.0.lock().unwrap().data = applied_through(log_id(1, 1, 3));

        let state = StorageHelper::new(&mut log, &mut sm).get_initial_state().await?;

        assert_eq!(Some(&log_id(1, 1, 3)), state.last_log_id());
        assert_eq!(Some(&log_id(1, 1, 3)), state.last_purged_log_id());
        assert!(log.0.lock().unwrap().entries.is_empty());

        anyhow::Ok(())
    })
}

/// A shorter uncommitted log ending in a later term than `last_applied` conflicts with the
/// applied snapshot and must be truncated and purged through `last_applied` at startup.
#[test]
fn get_initial_state_removes_a_shorter_later_term_log() -> anyhow::Result<()> {
    C::run(async {
        let mut log = MemLog::default();
        log.save_vote(&Vote::new_committed(3, 1)).await?;
        log.blocking_append([blank(1, 1), blank(2, 2)]).await?;

        let mut sm = MemStateMachine::default();
        sm.0.lock().unwrap().data = applied_through(log_id(1, 1, 5));

        let state = StorageHelper::new(&mut log, &mut sm).get_initial_state().await?;

        assert_eq!(Some(&log_id(1, 1, 5)), state.last_log_id());
        assert_eq!(Some(&log_id(1, 1, 5)), state.last_purged_log_id());
        assert!(log.0.lock().unwrap().entries.is_empty());

        anyhow::Ok(())
    })
}

/// Re-applying reports the index of the first entry it misses.
#[test]
fn reapply_committed_reports_the_missing_index() -> anyhow::Result<()> {
    C::run(async {
        let mut log = MemLog::default();
        log.blocking_append([blank(1, 1), blank(1, 2)]).await?;
        let mut sm = MemStateMachine::default();

        let err = StorageHelper::new(&mut log, &mut sm).reapply_committed(1, 4).await.unwrap_err();

        let err = err.to_string();
        assert!(err.starts_with("when Read LogIndex(3): "), "got: {}", err);

        anyhow::Ok(())
    })
}

/// The deprecated `last_membership_in_log()` returns the last two membership entries, the
/// earlier first.
#[test]
#[allow(deprecated)]
fn last_membership_in_log_returns_the_last_two() -> anyhow::Result<()> {
    C::run(async {
        let mut log = MemLog::default();
        log.blocking_append([
            EntryOf::<C>::new_membership(log_id(1, 1, 1), m12()),
            blank(1, 2),
            EntryOf::<C>::new_membership(log_id(1, 1, 3), m123()),
        ])
        .await?;
        let mut sm = MemStateMachine::default();

        let got = StorageHelper::new(&mut log, &mut sm).last_membership_in_log(0).await?;

        let want = vec![
            StoredMembershipOf::<C>::new(Some(log_id(1, 1, 1)), m12()),
            StoredMembershipOf::<C>::new(Some(log_id(1, 1, 3)), m123()),
        ];
        assert_eq!(want, got);

        anyhow::Ok(())
    })
}
