#![allow(missing_docs)]

use std::collections::BTreeMap;
use std::collections::BTreeSet;
use std::fmt::Debug;
use std::future::Future;
use std::io;
use std::marker::PhantomData;
use std::ops::Range;
use std::ops::RangeBounds;
use std::time::Duration;

use openraft_macros::since;

use crate::LogIdOptionExt;
use crate::OptionalSend;
use crate::RaftLogReader;
use crate::RaftSnapshotBuilder;
use crate::RaftTypeConfig;
use crate::StorageError;
use crate::errors::LeaderChanged;
use crate::raft_state::LogStateReader;
use crate::raft_state::RaftState;
use crate::raft_state::io_state::io_id::IOId;
use crate::storage::AppliedState;
use crate::storage::IOFlushed;
use crate::storage::LeaderBoundedStreamError;
use crate::storage::LogState;
use crate::storage::RaftLogReaderExt;
use crate::storage::RaftLogStorage;
use crate::storage::RaftStateMachine;
use crate::storage::StorageHelper;
use crate::testing::log::StoreBuilder;
use crate::type_config::TypeConfigExt;
use crate::type_config::alias::AtLogPositionOf;
use crate::type_config::alias::EntryOf;
use crate::type_config::alias::LogIdOf;
use crate::type_config::alias::StoredMembershipOf;
use crate::type_config::alias::VoteOf;
use crate::vote::RaftLeaderIdExt;
use crate::vote::RaftVote;
use crate::vote::raft_vote::RaftVoteExt;

#[cfg(feature = "proptest")]
mod log_store_prop;

const NODE_ID: u64 = 0;

/// Helper to construct a `BTreeSet` of `C::NodeId` from numbers.
macro_rules! btreeset {
    ($($key:expr,)+) => (btreeset!($($key),+));
    ( $($key:expr),* ) => {{
        let mut _set = ::std::collections::BTreeSet::new();
        $( _set.insert($key.into()); )*
        _set
    }};
}

/// Allows [`RaftLogStorage`] to access methods provided by [`RaftLogReader`] in this test.
trait ReaderExt<C>: RaftLogStorage<C>
where C: RaftTypeConfig
{
    /// Proxy method to invoke [`RaftLogReaderExt::get_log_id`].
    async fn get_log_id(&mut self, log_index: u64) -> Result<LogIdOf<C>, StorageError<C>> {
        self.get_log_reader().await.get_log_id(log_index).await
    }

    /// Proxy method to invoke [`RaftLogReaderExt::try_get_log_entry`].
    async fn try_get_log_entry(&mut self, log_index: u64) -> Result<Option<EntryOf<C>>, StorageError<C>> {
        self.get_log_reader().await.try_get_log_entry(log_index).await
    }

    /// Proxy method to invoke [`RaftLogReader::try_get_log_entries`].
    async fn try_get_log_entries<RB: RangeBounds<u64> + Clone + Debug + OptionalSend>(
        &mut self,
        range: RB,
    ) -> Result<Vec<EntryOf<C>>, io::Error> {
        self.get_log_reader().await.try_get_log_entries(range).await
    }

    /// Proxy method to invoke [`RaftLogReader::read_vote`].
    async fn read_vote(&mut self) -> Result<Option<VoteOf<C>>, io::Error> {
        self.get_log_reader().await.read_vote().await
    }

    /// Proxy method to invoke [`RaftLogReader::limited_get_log_entries`].
    async fn limited_get_log_entries(&mut self, start: u64, end: u64) -> Result<Vec<EntryOf<C>>, io::Error> {
        self.get_log_reader().await.limited_get_log_entries(start, end).await
    }

    /// Proxy method to invoke [`RaftLogReaderExt::last_membership_in_log`].
    async fn last_membership_in_log(
        &mut self,
        range: Range<u64>,
    ) -> Result<Option<StoredMembershipOf<C>>, StorageError<C>> {
        self.get_log_reader().await.last_membership_in_log(range).await
    }
}

impl<C, S> ReaderExt<C> for S
where
    C: RaftTypeConfig,
    S: RaftLogStorage<C>,
{
}

/// Test suite to ensure a `RaftStore` impl works as expected.
///
/// Additional traits are required to be implemented by the store builder for testing:
/// - `C::D` and `C::R` requires `Debug` for debugging.
/// - `C::NodeId` requires `From<u64>` to build a node id.
/// - `C::Membership` requires `From<BTreeMap<C::NodeId, C::Node>>` to build a membership from voter
///   IDs.
#[since(
    version = "0.10.0",
    change = "run with any membership that implements `From<BTreeMap<NodeId, Node>>`"
)]
pub struct Suite<C, LS, SM, B, G>
where
    C: RaftTypeConfig,
    C::D: Debug,
    C::R: Debug,
    LS: RaftLogStorage<C>,
    SM: RaftStateMachine<C>,
    B: StoreBuilder<C, LS, SM, G>,
    G: Send + Sync,
{
    _p: PhantomData<(C, LS, SM, B, G)>,
}

#[allow(unused)]
impl<C, LS, SM, B, G> Suite<C, LS, SM, B, G>
where
    C: RaftTypeConfig,
    C::Membership: From<BTreeMap<C::NodeId, C::Node>>,
    C::D: Debug,
    C::R: Debug,
    C::Term: From<u64>,
    C::NodeId: From<u64>,
    C::Node: Default,
    LS: RaftLogStorage<C>,
    SM: RaftStateMachine<C>,
    B: StoreBuilder<C, LS, SM, G>,
    G: Send + Sync,
{
    pub async fn test_all(builder: B) -> Result<(), StorageError<C>> {
        Suite::test_store(&builder).await?;
        Ok(())
    }

    pub async fn test_store(builder: &B) -> Result<(), StorageError<C>> {
        run_test(builder, Self::last_membership_in_log_initial).await?;
        run_test(builder, Self::last_membership_in_log).await?;
        run_test(builder, Self::last_membership_in_log_multi_step).await?;
        run_test(builder, Self::get_membership_initial).await?;
        run_test(builder, Self::get_membership_from_log_and_empty_sm).await?;
        run_test(builder, Self::get_membership_from_empty_log_and_sm).await?;
        run_test(builder, Self::get_membership_from_log_le_sm_last_applied).await?;
        run_test(builder, Self::get_membership_from_log_gt_sm_last_applied_1).await?;
        run_test(builder, Self::get_membership_from_log_gt_sm_last_applied_2).await?;
        run_test(builder, Self::get_initial_state_without_init).await?;
        run_test(builder, Self::get_initial_state_membership_from_empty_log_and_sm).await?;
        run_test(builder, Self::get_initial_state_membership_from_sm_inlog_is_smaller).await?;
        run_test(builder, Self::get_initial_state_membership_from_log_insm_is_smaller).await?;
        run_test(builder, Self::get_initial_state_with_state).await?;
        run_test(builder, Self::get_initial_state_last_log_gt_sm).await?;
        run_test(builder, Self::get_initial_state_last_log_lt_sm).await?;
        run_test(builder, Self::get_initial_state_last_log_lt_sm_past_snapshot).await?;
        run_test(builder, Self::get_initial_state_sm_lt_purged).await?;
        run_test(builder, Self::get_initial_state_inverted_log_order).await?;
        run_test(builder, Self::get_initial_state_conflict_at_same_index).await?;
        run_test(builder, Self::get_initial_state_log_ids).await?;
        run_test(builder, Self::get_initial_state_re_apply_committed).await?;
        run_test(builder, Self::get_initial_state_re_apply_committed_at_max_index).await?;
        run_test(builder, Self::save_vote).await?;
        run_test(builder, Self::get_log_entries).await?;
        run_test(builder, Self::limited_get_log_entries).await?;
        run_test(builder, Self::leader_bounded_stream).await?;
        run_test(builder, Self::entries_stream).await?;
        run_test(builder, Self::try_get_log_entry).await?;
        run_test(builder, Self::log_reader_reads_new_entries).await?;
        run_test(builder, Self::initial_logs).await?;
        run_test(builder, Self::get_log_state).await?;
        run_test(builder, Self::get_log_id).await?;
        run_test(builder, Self::last_id_in_log).await?;
        run_test(builder, Self::last_applied_state).await?;
        run_test(builder, Self::purge_logs_upto_0).await?;
        run_test(builder, Self::purge_logs_upto_5).await?;
        run_test(builder, Self::purge_logs_upto_20).await?;
        run_test(builder, Self::delete_logs_after_11).await?;
        run_test(builder, Self::delete_logs_after_5).await?;
        run_test(builder, Self::delete_logs_after_0).await?;
        run_test(builder, Self::delete_logs_after_none).await?;
        run_test(builder, Self::append_to_log).await?;
        run_test(builder, Self::snapshot_meta).await?;
        run_test(builder, Self::snapshot_meta_optional).await?;

        run_test(builder, Self::apply_single).await?;
        run_test(builder, Self::apply_multiple).await?;

        Self::transfer_snapshot(builder).await.map_err(|e| StorageError::read(C::err_from_error(&e)))?;

        #[cfg(feature = "proptest")]
        Self::test_log_store_matches_the_model(builder).await;

        Ok(())
    }

    pub async fn last_membership_in_log_initial(mut store: LS, _sm: SM) -> Result<(), io::Error> {
        let st = store.get_log_state().await?;
        let range = st.last_purged_log_id.next_index()..st.last_log_id.next_index();

        let membership = store.last_membership_in_log(range).await?;

        assert!(membership.is_none());

        Ok(())
    }

    pub async fn last_membership_in_log(mut store: LS, _sm: SM) -> Result<(), io::Error> {
        tracing::info!("--- one membership entry at index 1: a range that starts at or before it finds it");
        {
            append(&mut store, [membership_ent_0::<C>(1, 1, btreeset! {1,2,3})]).await?;

            for start in [0, 1] {
                let mem = store.last_membership_in_log(start..2).await?.unwrap();
                assert_eq!(&Some(log_id_0::<C>(1, 1)), mem.log_id());
                assert_eq!(&voters::<C>(btreeset! {1, 2, 3}), mem.membership());
            }
        }

        tracing::info!("--- membership entries at 1 and 3: search again before the last one");
        {
            append(&mut store, [
                blank_ent_0::<C>(1, 2),
                membership_ent_0::<C>(1, 3, btreeset! {7,8,9}),
                blank_ent_0::<C>(1, 4),
            ])
            .await?;

            let last = store.last_membership_in_log(0..5).await?.unwrap();
            assert_eq!(&voters::<C>(btreeset! {7,8,9}), last.membership());

            let prev = store.last_membership_in_log(0..3).await?.unwrap();
            assert_eq!(&voters::<C>(btreeset! {1,2,3}), prev.membership());
        }

        tracing::info!("--- the range starts after the last membership entry");
        {
            let mem = store.last_membership_in_log(4..5).await?;
            assert!(mem.is_none());
        }

        tracing::info!("--- the range ends at a membership entry, which it excludes");
        {
            append(&mut store, [membership_ent_0::<C>(1, 5, btreeset! {10,11})]).await?;

            let mem = store.last_membership_in_log(0..6).await?.unwrap();
            assert_eq!(&Some(log_id_0::<C>(1, 5)), mem.log_id());

            let mem = store.last_membership_in_log(0..5).await?.unwrap();
            assert_eq!(&Some(log_id_0::<C>(1, 3)), mem.log_id());

            let mem = store.last_membership_in_log(2..3).await?;
            assert!(mem.is_none());
        }

        Ok(())
    }

    pub async fn last_membership_in_log_multi_step(mut store: LS, _sm: SM) -> Result<(), io::Error> {
        tracing::info!("--- find membership log entries backward, multiple steps");
        {
            append(&mut store, [
                //
                membership_ent_0::<C>(1, 1, btreeset! {1,2,3}),
                membership_ent_0::<C>(1, 2, btreeset! {3,4,5}),
            ])
            .await?;

            for i in 3..100 {
                append(&mut store, [blank_ent_0::<C>(1, i)]).await?;
            }

            append(&mut store, [membership_ent_0::<C>(1, 100, btreeset! {5,6,7})]).await?;

            let last = store.last_membership_in_log(0..101).await?.unwrap();
            assert_eq!(&voters::<C>(btreeset! {5,6,7}), last.membership());

            let prev = store.last_membership_in_log(0..100).await?.unwrap();
            assert_eq!(&voters::<C>(btreeset! {3,4,5}), prev.membership());
        }

        Ok(())
    }

    pub async fn get_membership_initial(mut store: LS, mut sm: SM) -> Result<(), io::Error> {
        let mem_state = StorageHelper::new(&mut store, &mut sm).get_membership().await?;

        assert!(mem_state.committed().is_none());
        assert!(mem_state.effective().is_none());

        Ok(())
    }

    pub async fn get_membership_from_log_and_empty_sm(mut store: LS, mut sm: SM) -> Result<(), io::Error> {
        tracing::info!("--- no log, read membership from state machine");
        {
            // There is an empty membership config in an empty state machine.

            append(&mut store, [membership_ent_0::<C>(1, 1, btreeset! {1,2,3})]).await?;

            let mem_state = StorageHelper::new(&mut store, &mut sm).get_membership().await?;

            assert!(mem_state.committed().is_none());
            assert_eq!(&voters::<C>(btreeset! {1,2,3}), &mem_state.effective().unwrap().payload);
        }

        Ok(())
    }

    pub async fn get_membership_from_empty_log_and_sm(mut store: LS, mut sm: SM) -> Result<(), io::Error> {
        tracing::info!("--- no log, read membership from state machine");
        {
            apply(&mut sm, [
                blank_ent_0::<C>(1, 1),
                membership_ent_0::<C>(1, 2, btreeset! {3,4,5}),
            ])
            .await?;

            let mem_state = StorageHelper::new(&mut store, &mut sm).get_membership().await?;

            assert_eq!(&voters::<C>(btreeset! {3,4,5}), &mem_state.committed().unwrap().payload);
            assert_eq!(&voters::<C>(btreeset! {3,4,5}), &mem_state.effective().unwrap().payload);
        }
        Ok(())
    }

    pub async fn get_membership_from_log_le_sm_last_applied(mut store: LS, mut sm: SM) -> Result<(), io::Error> {
        tracing::info!("--- membership presents in log, but smaller than last_applied, read from state machine");
        {
            apply(&mut sm, [
                blank_ent_0::<C>(1, 1),
                membership_ent_0::<C>(1, 2, btreeset! {3,4,5}),
                blank_ent_0::<C>(1, 3),
                blank_ent_0::<C>(1, 4),
            ])
            .await?;

            // Intentionally append a membership entry that does not match the state machine,
            // in order to see which membership is loaded.
            append(&mut store, [
                blank_ent_0::<C>(1, 1),
                blank_ent_0::<C>(1, 2),
                membership_ent_0::<C>(1, 3, btreeset! {1,2,3}),
            ])
            .await?;

            let mem_state = StorageHelper::new(&mut store, &mut sm).get_membership().await?;

            assert_eq!(&voters::<C>(btreeset! {3,4,5}), &mem_state.committed().unwrap().payload);
            assert_eq!(&voters::<C>(btreeset! {3,4,5}), &mem_state.effective().unwrap().payload);
        }
        Ok(())
    }

    pub async fn get_membership_from_log_gt_sm_last_applied_1(mut store: LS, mut sm: SM) -> Result<(), io::Error> {
        tracing::info!("--- membership presents in log and > sm.last_applied, read from log");
        {
            apply(&mut sm, [
                blank_ent_0::<C>(1, 1),
                membership_ent_0::<C>(1, 2, btreeset! {3,4,5}),
            ])
            .await?;

            append(&mut store, [
                membership_ent_0::<C>(1, 1, btreeset! {1,2,3}),
                blank_ent_0::<C>(1, 2),
                membership_ent_0::<C>(1, 3, btreeset! {7,8,9}),
            ])
            .await?;

            let mem_state = StorageHelper::new(&mut store, &mut sm).get_membership().await?;

            assert_eq!(&voters::<C>(btreeset! {3,4,5}), &mem_state.committed().unwrap().payload);
            assert_eq!(&voters::<C>(btreeset! {7,8,9}), &mem_state.effective().unwrap().payload);
        }
        Ok(())
    }

    pub async fn get_membership_from_log_gt_sm_last_applied_2(mut store: LS, mut sm: SM) -> Result<(), io::Error> {
        tracing::info!("--- two membership present in log and > sm.last_applied, read 2 from log");
        {
            apply(&mut sm, [
                blank_ent_0::<C>(1, 1),
                membership_ent_0::<C>(1, 2, btreeset! {3,4,5}),
            ])
            .await?;

            append(&mut store, [
                membership_ent_0::<C>(1, 1, btreeset! {1,2,3}),
                blank_ent_0::<C>(1, 2),
                membership_ent_0::<C>(1, 3, btreeset! {7,8,9}),
                blank_ent_0::<C>(1, 4),
                membership_ent_0::<C>(1, 5, btreeset! {10,11}),
            ])
            .await?;

            let mem_state = StorageHelper::new(&mut store, &mut sm).get_membership().await?;

            assert_eq!(&voters::<C>(btreeset! {7,8,9}), &mem_state.committed().unwrap().payload);
            assert_eq!(&voters::<C>(btreeset! {10,11}), &mem_state.effective().unwrap().payload);
        }

        Ok(())
    }

    pub async fn get_initial_state_without_init(mut store: LS, mut sm: SM) -> Result<(), io::Error> {
        let initial = StorageHelper::new(&mut store, &mut sm).with_id(NODE_ID.into()).get_initial_state().await?;

        let vote = VoteOf::<C>::new_with_default_term(NODE_ID.into());
        let mut want = RaftState::<C>::new(NODE_ID.into());
        want.vote.update(initial.vote.last_update().unwrap(), Duration::default(), vote.clone());
        want.log_progress_mut().accept(IOId::new(&vote));
        want.log_progress_mut().submit(IOId::new(&vote));
        want.log_progress_mut().try_flush(IOId::new(&vote));

        // Set the id using C::NodeId's Display, matching what StorageHelper::with_id produces.
        let node_id: C::NodeId = NODE_ID.into();
        want.log_progress_mut().set_id(node_id.to_string());
        want.apply_progress_mut().set_id(node_id.to_string());
        want.snapshot_progress_mut().set_id(node_id.to_string());
        want.purge_progress_mut().set_id(node_id.to_string());

        want.progress_id_gen = initial.progress_id_gen.clone();

        assert_eq!(want, initial, "uninitialized state");
        Ok(())
    }

    async fn save_committed_vote(store: &mut LS, term: u64) -> Result<VoteOf<C>, io::Error> {
        let vote = VoteOf::<C>::from_term_node_id_committed(term.into(), NODE_ID.into(), true);
        store.save_vote(&vote).await?;
        Ok(vote)
    }

    pub async fn get_initial_state_with_state(mut store: LS, mut sm: SM) -> Result<(), io::Error> {
        let vote = Self::save_committed_vote(&mut store, 3).await?;

        append(&mut store, [
            blank_ent_0::<C>(0, 0),
            blank_ent_0::<C>(1, 1),
            blank_ent_0::<C>(3, 2),
        ])
        .await?;

        apply(&mut sm, [blank_ent_0::<C>(1, 1)]).await?;

        let initial = StorageHelper::new(&mut store, &mut sm).with_id(NODE_ID.into()).get_initial_state().await?;

        assert_eq!(
            Some(&log_id_0::<C>(3, 2)),
            initial.last_log_id(),
            "log store has higher log"
        );
        assert_eq!(
            initial.local_committed(),
            Some(&log_id_0::<C>(1, 1)),
            "unexpected value for last applied log"
        );
        assert_eq!(&vote, initial.vote_ref(), "startup keeps the newer vote");
        Ok(())
    }

    pub async fn get_initial_state_membership_from_empty_log_and_sm(
        mut store: LS,
        mut sm: SM,
    ) -> Result<(), io::Error> {
        // It should never return membership from logs that are included in state machine present.

        Self::save_committed_vote(&mut store, 1).await?;

        tracing::info!("--- no log, read membership from state machine");
        {
            apply(&mut sm, [
                blank_ent_0::<C>(1, 1),
                membership_ent_0::<C>(1, 2, btreeset! {3,4,5}),
            ])
            .await?;

            let initial = StorageHelper::new(&mut store, &mut sm).with_id(NODE_ID.into()).get_initial_state().await?;

            assert_eq!(
                &voters::<C>(btreeset! {3,4,5}),
                &initial.membership_state.effective().unwrap().payload,
            );
        }

        Ok(())
    }

    pub async fn get_initial_state_membership_from_sm_inlog_is_smaller(
        mut store: LS,
        mut sm: SM,
    ) -> Result<(), io::Error> {
        // It should never return membership from logs that are included in state machine present.

        Self::save_committed_vote(&mut store, 1).await?;

        tracing::info!("--- membership presents in log, but smaller than last_applied, read from state machine");
        {
            apply(&mut sm, [
                blank_ent_0::<C>(1, 1),
                membership_ent_0::<C>(1, 2, btreeset! {3,4,5}),
            ])
            .await?;

            append(&mut store, [membership_ent_0::<C>(1, 1, btreeset! {1,2,3})]).await?;

            let initial = StorageHelper::new(&mut store, &mut sm).with_id(NODE_ID.into()).get_initial_state().await?;

            assert_eq!(
                &voters::<C>(btreeset! {3,4,5}),
                &initial.membership_state.effective().unwrap().payload,
            );
        }

        Ok(())
    }

    pub async fn get_initial_state_membership_from_log_insm_is_smaller(
        mut store: LS,
        mut sm: SM,
    ) -> Result<(), io::Error> {
        // It should never return membership from logs that are included in state machine present.

        Self::save_committed_vote(&mut store, 1).await?;

        tracing::info!("--- membership presents in log and > sm.last_applied, read from log");
        {
            apply(&mut sm, [
                blank_ent_0::<C>(1, 1),
                membership_ent_0::<C>(1, 2, btreeset! {3,4,5}),
            ])
            .await?;

            store.purge(log_id_0::<C>(1, 2)).await?;
            append(&mut store, [membership_ent_0::<C>(1, 3, btreeset! {1,2,3})]).await?;

            let initial = StorageHelper::new(&mut store, &mut sm).with_id(NODE_ID.into()).get_initial_state().await?;

            assert_eq!(
                &voters::<C>(btreeset! {1,2,3}),
                &initial.membership_state.effective().unwrap().payload,
            );
        }

        Ok(())
    }

    pub async fn get_initial_state_last_log_gt_sm(mut store: LS, mut sm: SM) -> Result<(), io::Error> {
        Self::save_committed_vote(&mut store, 2).await?;

        append(&mut store, [blank_ent_0::<C>(0, 0), blank_ent_0::<C>(2, 1)]).await?;

        apply(&mut sm, [blank_ent_0::<C>(1, 1), blank_ent_0::<C>(1, 2)]).await?;

        tracing::info!("--- a shorter higher-term log tail is truncated and purged through the applied log");
        let initial = StorageHelper::new(&mut store, &mut sm).with_id(NODE_ID.into()).get_initial_state().await?;

        assert_eq!(
            Some(&log_id_0::<C>(1, 2)),
            initial.last_log_id(),
            "the state machine is ahead by index"
        );
        assert_eq!(
            initial.last_purged_log_id().cloned(),
            Some(log_id_0::<C>(1, 2)),
            "the state machine is ahead by index"
        );
        Ok(())
    }

    pub async fn get_initial_state_last_log_lt_sm(mut store: LS, mut sm: SM) -> Result<(), io::Error> {
        Self::save_committed_vote(&mut store, 3).await?;

        append(&mut store, [blank_ent_0::<C>(1, 2)]).await?;

        apply(&mut sm, [blank_ent_0::<C>(3, 3)]).await?;

        let initial = StorageHelper::new(&mut store, &mut sm).with_id(NODE_ID.into()).get_initial_state().await?;

        assert_eq!(
            Some(&log_id_0::<C>(3, 3)),
            initial.last_log_id(),
            "state machine has higher log"
        );
        assert_eq!(
            initial.last_purged_log_id().cloned(),
            Some(log_id_0::<C>(3, 3)),
            "state machine has higher log"
        );
        Ok(())
    }

    pub async fn get_initial_state_last_log_lt_sm_past_snapshot(mut store: LS, mut sm: SM) -> Result<(), io::Error> {
        Self::save_committed_vote(&mut store, 1).await?;

        // The state machine is snapshotted at (1,1), then applies up to (1,3), which a crash took
        // from the log store before it was flushed: the log store has only (1,2).
        append(&mut store, [blank_ent_0::<C>(1, 1), blank_ent_0::<C>(1, 2)]).await?;
        apply(&mut sm, [blank_ent_0::<C>(1, 1)]).await?;
        sm.try_create_snapshot_builder(true).await.unwrap().build_snapshot().await?;
        apply(&mut sm, [blank_ent_0::<C>(1, 2), blank_ent_0::<C>(1, 3)]).await?;

        let initial = StorageHelper::new(&mut store, &mut sm).with_id(NODE_ID.into()).get_initial_state().await?;

        assert_eq!(
            initial.last_purged_log_id().cloned(),
            Some(log_id_0::<C>(1, 3)),
            "the hole up to the state machine is purged"
        );
        assert_eq!(
            initial.snapshot_last_log_id().cloned(),
            Some(log_id_0::<C>(1, 3)),
            "a snapshot covers the purged logs"
        );
        // `Engine::startup()` validates the same state.
        validit::Validate::validate(&initial).map_err(|e| io::Error::other(e.to_string()))?;
        Ok(())
    }

    pub async fn get_initial_state_sm_lt_purged(mut store: LS, mut sm: SM) -> Result<(), io::Error> {
        Self::save_committed_vote(&mut store, 1).await?;

        // The log store has purged up to (1,3), but the state machine and its snapshot stop at
        // (1,1): this node has lost (1,2) and (1,3), so startup must fail.
        append(&mut store, [
            blank_ent_0::<C>(1, 1),
            blank_ent_0::<C>(1, 2),
            blank_ent_0::<C>(1, 3),
        ])
        .await?;
        store.purge(log_id_0::<C>(1, 3)).await?;
        apply(&mut sm, [blank_ent_0::<C>(1, 1)]).await?;
        sm.try_create_snapshot_builder(true).await.unwrap().build_snapshot().await?;

        let res = StorageHelper::new(&mut store, &mut sm).with_id(NODE_ID.into()).get_initial_state().await;

        let err = res.unwrap_err().to_string();
        let is_behind = err.contains("state machine is behind the purged logs");
        assert!(is_behind, "expect state-machine-behind-purged error, got: {}", err);
        Ok(())
    }

    pub async fn get_initial_state_inverted_log_order(mut store: LS, mut sm: SM) -> Result<(), io::Error> {
        Self::save_committed_vote(&mut store, 3).await?;

        // The applied log ID is greater than the purge boundary, but its index is behind it.
        append(&mut store, [blank_ent_0::<C>(1, 2)]).await?;
        store.purge(log_id_0::<C>(1, 2)).await?;
        apply(&mut sm, [blank_ent_0::<C>(3, 1)]).await?;

        let res = StorageHelper::new(&mut store, &mut sm).with_id(NODE_ID.into()).get_initial_state().await;

        let err = res.unwrap_err();
        assert!(
            err.to_string().contains("inverted log order"),
            "expect inverted-log-order error, got: {}",
            err
        );
        Ok(())
    }

    pub async fn get_initial_state_conflict_at_same_index(mut store: LS, mut sm: SM) -> Result<(), io::Error> {
        Self::save_committed_vote(&mut store, 3).await?;
        append(&mut store, [blank_ent_0::<C>(1, 2)]).await?;
        store.purge(log_id_0::<C>(1, 2)).await?;
        apply(&mut sm, [blank_ent_0::<C>(3, 2)]).await?;

        let res = StorageHelper::new(&mut store, &mut sm).with_id(NODE_ID.into()).get_initial_state().await;

        let err = res.unwrap_err();
        assert!(
            err.to_string().contains("inverted log order"),
            "expect same-index conflict error, got: {}",
            err
        );
        Ok(())
    }

    pub async fn get_initial_state_log_ids(mut store: LS, mut sm: SM) -> Result<(), io::Error> {
        let log_id = |t: u64, n: u64, i| {
            let t = C::Term::from(t);
            let nid = C::NodeId::from(n);
            LogIdOf::<C>::new(C::LeaderId::new_committed(t, nid), i)
        };

        tracing::info!("--- empty store, expect []");
        {
            let initial = StorageHelper::new(&mut store, &mut sm).with_id(NODE_ID.into()).get_initial_state().await?;
            assert_eq!(None, initial.log_ids.purged());
            assert_eq!(Vec::<LogIdOf<C>>::new(), initial.log_ids.key_log_ids());
        }

        tracing::info!("--- log terms: [0], last_purged_log_id is None, expect [(0,0)]");
        {
            Self::save_committed_vote(&mut store, 8).await?;
            append(&mut store, [blank_ent_0::<C>(0, 0)]).await?;

            let initial = StorageHelper::new(&mut store, &mut sm).with_id(NODE_ID.into()).get_initial_state().await?;
            assert_eq!(None, initial.log_ids.purged());
            assert_eq!(vec![log_id(0, 0, 0)], initial.log_ids.key_log_ids());
        }

        tracing::info!("--- log terms: [0,0,0], all same leader, expect [(0,2)] - tests empty res + Case AA");
        {
            append(&mut store, [blank_ent_0::<C>(0, 1), blank_ent_0::<C>(0, 2)]).await?;

            let initial = StorageHelper::new(&mut store, &mut sm).with_id(NODE_ID.into()).get_initial_state().await?;
            assert_eq!(None, initial.log_ids.purged());
            assert_eq!(vec![log_id(0, 0, 2)], initial.log_ids.key_log_ids());
        }

        tracing::info!("--- log terms: [0,1,1,2], last_purged_log_id is None, expect [(0,0),(1,1),(2,3)]");
        {
            // truncate for new append, otherwise there may be conflict error, due to impl of the
            // store.
            store.truncate_after(Some(log_id(0, 0, 0))).await?;

            append(&mut store, [
                blank_ent_0::<C>(1, 1),
                blank_ent_0::<C>(1, 2),
                blank_ent_0::<C>(2, 3),
            ])
            .await?;

            let initial = StorageHelper::new(&mut store, &mut sm).with_id(NODE_ID.into()).get_initial_state().await?;
            assert_eq!(None, initial.log_ids.purged());
            assert_eq!(
                vec![log_id(0, 0, 0), log_id(1, 0, 2), log_id(2, 0, 3)],
                initial.log_ids.key_log_ids()
            );
        }

        tracing::info!("--- log terms: [0,1,1,2,2,3,3], last_purged_log_id is None, expect [(0,0),(1,2),(2,4),(3,6)]");
        {
            append(&mut store, [
                blank_ent_0::<C>(2, 4),
                blank_ent_0::<C>(3, 5),
                blank_ent_0::<C>(3, 6),
            ])
            .await?;

            let initial = StorageHelper::new(&mut store, &mut sm).with_id(NODE_ID.into()).get_initial_state().await?;
            assert_eq!(None, initial.log_ids.purged());
            assert_eq!(
                vec![log_id(0, 0, 0), log_id(1, 0, 2), log_id(2, 0, 4), log_id(3, 0, 6)],
                initial.log_ids.key_log_ids()
            );
        }

        tracing::info!(
            "--- log terms: [x,1,1,2,2,3,3], last_purged_log_id: (0,0), expect purged=(0,0), [(1,2),(2,4),(3,6)]"
        );
        {
            store.purge(log_id(0, 0, 0)).await?;
            // `get_initial_state()` requires the state machine to cover the purged logs.
            apply(&mut sm, [blank_ent_0::<C>(0, 0)]).await?;

            let initial = StorageHelper::new(&mut store, &mut sm).with_id(NODE_ID.into()).get_initial_state().await?;
            assert_eq!(Some(&log_id(0, 0, 0)), initial.log_ids.purged());
            assert_eq!(
                vec![log_id(1, 0, 2), log_id(2, 0, 4), log_id(3, 0, 6)],
                initial.log_ids.key_log_ids()
            );
        }

        tracing::info!(
            "--- log terms: [x,x,1,2,2,3,3], last_purged_log_id: (1,1), expect purged=(1,1), [(1,2),(2,4),(3,6)]"
        );
        {
            store.purge(log_id(1, 0, 1)).await?;
            apply(&mut sm, [blank_ent_0::<C>(1, 1)]).await?;

            let initial = StorageHelper::new(&mut store, &mut sm).with_id(NODE_ID.into()).get_initial_state().await?;
            assert_eq!(Some(&log_id(1, 0, 1)), initial.log_ids.purged());
            assert_eq!(
                vec![log_id(1, 0, 2), log_id(2, 0, 4), log_id(3, 0, 6)],
                initial.log_ids.key_log_ids()
            );
        }

        tracing::info!("--- log terms: [x,x,x,2,2,3,3], last_purged_log_id: (1,2), expect purged=(1,2), [(2,4),(3,6)]");
        {
            store.purge(log_id(1, 0, 2)).await?;
            apply(&mut sm, [blank_ent_0::<C>(1, 2)]).await?;

            let initial = StorageHelper::new(&mut store, &mut sm).with_id(NODE_ID.into()).get_initial_state().await?;
            assert_eq!(Some(&log_id(1, 0, 2)), initial.log_ids.purged());
            assert_eq!(vec![log_id(2, 0, 4), log_id(3, 0, 6)], initial.log_ids.key_log_ids());
        }

        tracing::info!("--- log terms: [x,x,x,x,2,3,3], last_purged_log_id: (2,3), expect purged=(2,3), [(2,4),(3,6)]");
        {
            store.purge(log_id(2, 0, 3)).await?;
            apply(&mut sm, [blank_ent_0::<C>(2, 3)]).await?;

            let initial = StorageHelper::new(&mut store, &mut sm).with_id(NODE_ID.into()).get_initial_state().await?;
            assert_eq!(Some(&log_id(2, 0, 3)), initial.log_ids.purged());
            assert_eq!(vec![log_id(2, 0, 4), log_id(3, 0, 6)], initial.log_ids.key_log_ids());
        }

        tracing::info!(
            "--- (case: purge(T1),T2,T2) log terms: [x,x,x,x,x,3,3], last_purged_log_id: (2,4), expect purged=(2,4), [(3,6)]"
        );
        {
            store.purge(log_id(2, 0, 4)).await?;
            apply(&mut sm, [blank_ent_0::<C>(2, 4)]).await?;

            let initial = StorageHelper::new(&mut store, &mut sm).with_id(NODE_ID.into()).get_initial_state().await?;
            assert_eq!(Some(&log_id(2, 0, 4)), initial.log_ids.purged());
            assert_eq!(vec![log_id(3, 0, 6)], initial.log_ids.key_log_ids());
        }

        tracing::info!(
            "--- (case: purge(T2),T2) log terms: [x,x,x,x,x,x,3], last_purged_log_id: (3,5), expect purged=(3,5), [(3,6)]"
        );
        {
            store.purge(log_id(3, 0, 5)).await?;
            apply(&mut sm, [blank_ent_0::<C>(3, 5)]).await?;

            let initial = StorageHelper::new(&mut store, &mut sm).with_id(NODE_ID.into()).get_initial_state().await?;
            assert_eq!(Some(&log_id(3, 0, 5)), initial.log_ids.purged());
            assert_eq!(vec![log_id(3, 0, 6)], initial.log_ids.key_log_ids());
        }

        tracing::info!(
            "--- (case: purge(T2)) log terms: [x,x,x,x,x,x,x], last_purged_log_id: (3,6), e.g., all purged expect purged=(3,6), []"
        );
        {
            store.purge(log_id(3, 0, 6)).await?;
            apply(&mut sm, [blank_ent_0::<C>(3, 6)]).await?;

            let initial = StorageHelper::new(&mut store, &mut sm).with_id(NODE_ID.into()).get_initial_state().await?;
            assert_eq!(Some(&log_id(3, 0, 6)), initial.log_ids.purged());
            assert_eq!(Vec::<LogIdOf<C>>::new(), initial.log_ids.key_log_ids());
        }

        tracing::info!(
            "--- (case: purge(T2),T2,T2) log terms: [x,x,x,x,x,x,x,3,3], last_purged_log_id: (3,6), expect purged=(3,6), [(3,8)]"
        );
        {
            append(&mut store, [blank_ent_0::<C>(3, 7), blank_ent_0::<C>(3, 8)]).await?;

            let initial = StorageHelper::new(&mut store, &mut sm).with_id(NODE_ID.into()).get_initial_state().await?;
            assert_eq!(Some(&log_id(3, 0, 6)), initial.log_ids.purged());
            assert_eq!(vec![log_id(3, 0, 8)], initial.log_ids.key_log_ids());
        }

        tracing::info!(
            "--- (Case ACC test: multiple same-leader logs) log terms: [x,x,x,x,x,x,x,3,3,4,4,4,4,4], last_purged_log_id: (3,6), expect purged=(3,6), [(3,8),(4,13)]"
        );
        {
            append(&mut store, [
                blank_ent_0::<C>(4, 9),
                blank_ent_0::<C>(4, 10),
                blank_ent_0::<C>(4, 11),
                blank_ent_0::<C>(4, 12),
                blank_ent_0::<C>(4, 13),
            ])
            .await?;

            let initial = StorageHelper::new(&mut store, &mut sm).with_id(NODE_ID.into()).get_initial_state().await?;
            assert_eq!(Some(&log_id(3, 0, 6)), initial.log_ids.purged());
            assert_eq!(vec![log_id(3, 0, 8), log_id(4, 0, 13)], initial.log_ids.key_log_ids());
        }

        tracing::info!(
            "--- (Case ACC test: three leaders) log terms: [x,x,x,x,x,x,x,x,x,x,x,x,x,x,5,5,5,6,6], last_purged_log_id: (4,13), expect purged=(4,13), [(5,16),(6,18)]"
        );
        {
            store.purge(log_id(4, 0, 13)).await?;
            apply(&mut sm, [blank_ent_0::<C>(4, 13)]).await?;
            append(&mut store, [
                blank_ent_0::<C>(5, 14),
                blank_ent_0::<C>(5, 15),
                blank_ent_0::<C>(5, 16),
                blank_ent_0::<C>(6, 17),
                blank_ent_0::<C>(6, 18),
            ])
            .await?;

            let initial = StorageHelper::new(&mut store, &mut sm).with_id(NODE_ID.into()).get_initial_state().await?;
            assert_eq!(Some(&log_id(4, 0, 13)), initial.log_ids.purged());
            assert_eq!(vec![log_id(5, 0, 16), log_id(6, 0, 18)], initial.log_ids.key_log_ids());
        }

        tracing::info!(
            "--- (Case ACC stress test: many logs) log terms: [x,x,x,x,x,x,x,x,x,x,x,x,x,x,x,x,x,x,x,7,7,7,7,7,7,7,7,7,7], last_purged_log_id: (6,18), expect purged=(6,18), [(7,28)]"
        );
        {
            store.purge(log_id(6, 0, 18)).await?;
            apply(&mut sm, [blank_ent_0::<C>(6, 18)]).await?;
            append(&mut store, [
                blank_ent_0::<C>(7, 19),
                blank_ent_0::<C>(7, 20),
                blank_ent_0::<C>(7, 21),
                blank_ent_0::<C>(7, 22),
                blank_ent_0::<C>(7, 23),
                blank_ent_0::<C>(7, 24),
                blank_ent_0::<C>(7, 25),
                blank_ent_0::<C>(7, 26),
                blank_ent_0::<C>(7, 27),
                blank_ent_0::<C>(7, 28),
            ])
            .await?;

            let initial = StorageHelper::new(&mut store, &mut sm).with_id(NODE_ID.into()).get_initial_state().await?;
            assert_eq!(Some(&log_id(6, 0, 18)), initial.log_ids.purged());
            assert_eq!(vec![log_id(7, 0, 28)], initial.log_ids.key_log_ids());
        }

        tracing::info!(
            "--- (Case ACC purged test) log terms: [x,x,x,x,x,x,x,x,x,x,x,x,x,x,x,x,x,x,x,x,x,x,x,x,x,x,x,x,x,8,8,8,8,8], last_purged_log_id: (7,28), expect purged=(7,28), [(8,33)]"
        );
        {
            store.purge(log_id(7, 0, 28)).await?;
            apply(&mut sm, [blank_ent_0::<C>(7, 28)]).await?;
            append(&mut store, [
                blank_ent_0::<C>(8, 29),
                blank_ent_0::<C>(8, 30),
                blank_ent_0::<C>(8, 31),
                blank_ent_0::<C>(8, 32),
                blank_ent_0::<C>(8, 33),
            ])
            .await?;

            let initial = StorageHelper::new(&mut store, &mut sm).with_id(NODE_ID.into()).get_initial_state().await?;
            assert_eq!(Some(&log_id(7, 0, 28)), initial.log_ids.purged());
            assert_eq!(vec![log_id(8, 0, 33)], initial.log_ids.key_log_ids());
        }

        Ok(())
    }

    /// Test if committed logs are re-applied, in chunks of at most 64 entries.
    pub async fn get_initial_state_re_apply_committed(mut store: LS, mut sm: SM) -> Result<(), io::Error> {
        Self::save_committed_vote(&mut store, 1).await?;

        append(&mut store, [
            blank_ent_0::<C>(1, 2),
            blank_ent_0::<C>(1, 3),
            blank_ent_0::<C>(1, 4),
            blank_ent_0::<C>(1, 5),
        ])
        .await?;
        store.purge(log_id_0::<C>(1, 1)).await?;

        apply(&mut sm, [blank_ent_0::<C>(1, 2)]).await?;

        store.save_committed(Some(log_id_0::<C>(1, 4))).await?;
        let got = store.read_committed().await?;
        if got.is_none() {
            tracing::info!("This implementation does not store committed log id, skip test re-applying committed logs");
            return Ok(());
        }

        tracing::info!("--- re-apply committed logs [3, 5) in one partial chunk");
        {
            let initial = StorageHelper::new(&mut store, &mut sm).with_id(NODE_ID.into()).get_initial_state().await?;

            assert_eq!(
                Some(&log_id_0::<C>(1, 4)),
                initial.io_applied(),
                "last_applied is updated"
            );
            assert_eq!(
                Some(log_id_0::<C>(1, 4)),
                sm.applied_state().await?.last_applied.map(|entry| entry.log_id),
                "last_applied is updated"
            );
            assert_eq!(Some(&log_id_0::<C>(1, 5)), initial.last_log_id());
            assert_eq!(Some(&log_id_0::<C>(1, 1)), initial.last_purged_log_id());
        }

        tracing::info!("--- re-apply committed logs [5, 76): a full chunk of 64 entries, then a partial chunk of 7");
        {
            // The membership log at 72 is in the partial chunk; the one at 78 is not committed.
            let entries = (6..=80).map(|index| match index {
                72 => membership_ent_0::<C>(1, index, btreeset! {1,2,3}),
                78 => membership_ent_0::<C>(1, index, btreeset! {4,5,6}),
                _ => blank_ent_0::<C>(1, index),
            });
            append(&mut store, entries.collect::<Vec<_>>()).await?;
            store.save_committed(Some(log_id_0::<C>(1, 75))).await?;

            let initial = StorageHelper::new(&mut store, &mut sm).with_id(NODE_ID.into()).get_initial_state().await?;

            assert_eq!(
                Some(&log_id_0::<C>(1, 75)),
                initial.io_applied(),
                "last_applied is updated"
            );
            assert_eq!(
                Some(log_id_0::<C>(1, 75)),
                sm.applied_state().await?.last_applied.map(|entry| entry.log_id),
                "every committed log is applied, and no other"
            );
            assert_eq!(Some(&log_id_0::<C>(1, 80)), initial.last_log_id());
            assert_eq!(Some(&log_id_0::<C>(1, 1)), initial.last_purged_log_id());

            let committed = AtLogPositionOf::<C, _>::new(log_id_0::<C>(1, 72), voters::<C>(btreeset! {1,2,3}));
            let effective = AtLogPositionOf::<C, _>::new(log_id_0::<C>(1, 78), voters::<C>(btreeset! {4,5,6}));
            assert_eq!(
                Some(&committed),
                initial.membership_state.committed(),
                "the membership log in the partial chunk is applied"
            );
            assert_eq!(Some(&effective), initial.membership_state.effective());
        }

        Ok(())
    }

    /// Test re-applying the committed log at index `u64::MAX - 1`, the greatest one whose
    /// successor is a valid exclusive end.
    ///
    /// The replay range `[u64::MAX - 1, u64::MAX)` is shorter than a chunk, and the end of a full
    /// chunk from its start exceeds `u64::MAX`: the chunk must end where the range ends.
    #[since(version = "0.10.3")]
    pub async fn get_initial_state_re_apply_committed_at_max_index(mut store: LS, mut sm: SM) -> Result<(), io::Error> {
        let last = u64::MAX - 1;
        let applied = last - 1;

        Self::save_committed_vote(&mut store, 1).await?;

        tracing::info!(
            "--- the state machine, its snapshot and the purged logs end at {}; the committed log {} is retained",
            applied,
            last
        );
        {
            append(&mut store, [
                membership_ent_0::<C>(1, applied, btreeset! {1,2,3}),
                membership_ent_0::<C>(1, last, btreeset! {4,5,6}),
            ])
            .await?;
            store.purge(log_id_0::<C>(1, applied)).await?;

            apply(&mut sm, [membership_ent_0::<C>(1, applied, btreeset! {1,2,3})]).await?;
            sm.try_create_snapshot_builder(true).await.unwrap().build_snapshot().await?;

            store.save_committed(Some(log_id_0::<C>(1, last))).await?;
            let got = store.read_committed().await?;
            if got.is_none() {
                tracing::info!(
                    "This implementation does not store committed log id, skip test re-applying committed logs"
                );
                return Ok(());
            }
        }

        tracing::info!("--- re-apply the committed log at {} in one chunk", last);
        {
            let initial = StorageHelper::new(&mut store, &mut sm).with_id(NODE_ID.into()).get_initial_state().await?;

            assert_eq!(
                Some(&log_id_0::<C>(1, last)),
                initial.io_applied(),
                "last_applied is updated"
            );
            assert_eq!(
                Some(log_id_0::<C>(1, last)),
                sm.applied_state().await?.last_applied.map(|entry| entry.log_id),
                "last_applied is updated"
            );
            assert_eq!(Some(&log_id_0::<C>(1, last)), initial.last_log_id());
            assert_eq!(Some(&log_id_0::<C>(1, applied)), initial.last_purged_log_id());
            assert_eq!(Some(&log_id_0::<C>(1, applied)), initial.snapshot_last_log_id());
            assert_eq!(vec![log_id_0::<C>(1, last)], initial.log_ids.key_log_ids());

            let membership = AtLogPositionOf::<C, _>::new(log_id_0::<C>(1, last), voters::<C>(btreeset! {4,5,6}));
            assert_eq!(
                Some(&membership),
                initial.membership_state.committed(),
                "the replayed membership log is applied"
            );
            assert_eq!(Some(&membership), initial.membership_state.effective());

            // `Engine::startup()` validates the same state.
            validit::Validate::validate(&initial).map_err(|e| io::Error::other(e.to_string()))?;
        }

        Ok(())
    }

    pub async fn save_vote(mut store: LS, mut sm: SM) -> Result<(), io::Error> {
        store.save_vote(&VoteOf::<C>::from_term_node_id(100.into(), NODE_ID.into())).await?;

        let got = store.read_vote().await?;

        assert_eq!(Some(VoteOf::<C>::from_term_node_id(100.into(), NODE_ID.into())), got,);
        Ok(())
    }

    pub async fn get_log_entries(mut store: LS, mut sm: SM) -> Result<(), io::Error> {
        Self::feed_10_logs_vote_self(&mut store).await?;

        tracing::info!("--- get start == stop");
        {
            let logs = store.try_get_log_entries(3..3).await?;
            assert_eq!(logs.len(), 0, "expected no logs to be returned");
        }

        tracing::info!("--- get start < stop");
        {
            let logs = store.try_get_log_entries(5..7).await?;

            assert_eq!(logs.len(), 2);
            assert_eq!(logs[0].log_id(), log_id_0::<C>(1, 5));
            assert_eq!(logs[1].log_id(), log_id_0::<C>(1, 6));
        }

        Ok(())
    }

    pub async fn limited_get_log_entries(mut store: LS, mut sm: SM) -> Result<(), io::Error> {
        Self::feed_10_logs_vote_self(&mut store).await?;

        tracing::info!("--- get start == stop");
        {
            let logs = store.limited_get_log_entries(3, 3).await?;
            assert_eq!(logs.len(), 0, "expected no logs to be returned");
        }

        tracing::info!("--- get start < stop");
        {
            let logs = store.limited_get_log_entries(5, 7).await?;

            let got: Vec<_> = logs.iter().map(|e| e.log_id()).collect();
            let want = [log_id_0::<C>(1, 5), log_id_0::<C>(1, 6)];

            assert!(
                !got.is_empty() && got.len() <= want.len(),
                "expected a non-empty prefix of {want:?}, got: {got:?}"
            );
            assert_eq!(got, want[..got.len()], "expected a prefix of {want:?}");
        }

        Ok(())
    }

    pub async fn leader_bounded_stream(mut store: LS, mut sm: SM) -> Result<(), io::Error> {
        use futures_util::StreamExt;

        Self::feed_10_logs_vote_self(&mut store).await?;

        let vote = VoteOf::<C>::from_term_node_id_committed(1u64.into(), NODE_ID.into(), true);
        store.save_vote(&vote).await?;

        // The vote is: term=1, node_id=NODE_ID, committed
        // Get the leader ID from the stored vote
        let vote = store.read_vote().await?.expect("vote should be set");
        let leader = vote.leader_id().clone();

        tracing::info!("--- test normal case: read entries with matching vote");
        {
            let mut reader = store.get_log_reader().await;
            let stream = reader.leader_bounded_stream(leader.clone(), 3..7).await;
            let entries: Vec<_> = stream.collect().await;

            let actual: Vec<_> = entries.into_iter().map(|e| e.unwrap().log_id()).collect();
            let expected = vec![
                log_id_0::<C>(1, 3),
                log_id_0::<C>(1, 4),
                log_id_0::<C>(1, 5),
                log_id_0::<C>(1, 6),
            ];
            assert_eq!(actual, expected);
        }

        tracing::info!("--- test boundary case: start before first log");
        {
            let mut reader = store.get_log_reader().await;
            let stream = reader.leader_bounded_stream(leader.clone(), 0..3).await;
            let entries: Vec<_> = stream.collect().await;

            let actual: Vec<_> = entries.into_iter().map(|e| e.unwrap().log_id()).collect();
            let expected = vec![log_id_0::<C>(0, 0), log_id_0::<C>(1, 1), log_id_0::<C>(1, 2)];
            assert_eq!(actual, expected);
        }

        tracing::info!("--- test boundary case: end after last log");
        {
            let mut reader = store.get_log_reader().await;
            let stream = reader.leader_bounded_stream(leader.clone(), 8..100).await;
            let entries: Vec<_> = stream.collect().await;

            let actual: Vec<_> = entries.into_iter().map(|e| e.unwrap().log_id()).collect();
            let expected = vec![log_id_0::<C>(1, 8), log_id_0::<C>(1, 9), log_id_0::<C>(1, 10)];
            assert_eq!(actual, expected);
        }

        tracing::info!("--- test vote mismatch: wrong leader node id");
        {
            let wrong_vote = VoteOf::<C>::from_term_node_id(1u64.into(), 99u64.into());
            let wrong_leader = wrong_vote.leader_id().clone();
            let mut reader = store.get_log_reader().await;
            let stream = reader.leader_bounded_stream(wrong_leader.clone(), 3..7).await;
            let entries: Vec<_> = stream.collect().await;

            let [Err(LeaderBoundedStreamError::LeaderChanged(actual))] = entries.as_slice() else {
                panic!("expected one LeaderChanged error, got: {entries:?}");
            };
            assert_eq!(&LeaderChanged::new(wrong_leader, Some(vote.clone())), actual);
        }

        tracing::info!("--- test vote mismatch: wrong term");
        {
            let wrong_vote = VoteOf::<C>::from_term_node_id(2u64.into(), NODE_ID.into());
            let wrong_leader = wrong_vote.leader_id().clone();
            let mut reader = store.get_log_reader().await;
            let stream = reader.leader_bounded_stream(wrong_leader.clone(), 3..7).await;
            let entries: Vec<_> = stream.collect().await;

            let [Err(LeaderBoundedStreamError::LeaderChanged(actual))] = entries.as_slice() else {
                panic!("expected one LeaderChanged error, got: {entries:?}");
            };
            assert_eq!(&LeaderChanged::new(wrong_leader, Some(vote.clone())), actual);
        }

        Ok(())
    }

    pub async fn entries_stream(mut store: LS, mut sm: SM) -> Result<(), io::Error> {
        use futures_util::StreamExt;

        Self::feed_10_logs_vote_self(&mut store).await?;

        tracing::info!("--- test normal case: read entries without vote check");
        {
            let mut reader = store.get_log_reader().await;
            let stream = reader.entries_stream(3..7).await;
            let entries: Vec<_> = stream.collect().await;

            let actual: Vec<_> = entries.into_iter().map(|e| e.unwrap().log_id()).collect();
            let expected = vec![
                log_id_0::<C>(1, 3),
                log_id_0::<C>(1, 4),
                log_id_0::<C>(1, 5),
                log_id_0::<C>(1, 6),
            ];
            assert_eq!(actual, expected);
        }

        tracing::info!("--- test boundary case: start before first log");
        {
            let mut reader = store.get_log_reader().await;
            let stream = reader.entries_stream(0..3).await;
            let entries: Vec<_> = stream.collect().await;

            let actual: Vec<_> = entries.into_iter().map(|e| e.unwrap().log_id()).collect();
            let expected = vec![log_id_0::<C>(0, 0), log_id_0::<C>(1, 1), log_id_0::<C>(1, 2)];
            assert_eq!(actual, expected);
        }

        tracing::info!("--- test boundary case: end after last log");
        {
            let mut reader = store.get_log_reader().await;
            let stream = reader.entries_stream(8..100).await;
            let entries: Vec<_> = stream.collect().await;

            let actual: Vec<_> = entries.into_iter().map(|e| e.unwrap().log_id()).collect();
            let expected = vec![log_id_0::<C>(1, 8), log_id_0::<C>(1, 9), log_id_0::<C>(1, 10)];
            assert_eq!(actual, expected);
        }

        tracing::info!("--- test empty range");
        {
            let mut reader = store.get_log_reader().await;
            let stream = reader.entries_stream(5..5).await;
            let entries: Vec<_> = stream.collect().await;

            assert_eq!(entries.len(), 0);
        }

        tracing::info!("--- test full range");
        {
            let mut reader = store.get_log_reader().await;
            let stream = reader.entries_stream(0..11).await;
            let entries: Vec<_> = stream.collect().await;

            let actual: Vec<_> = entries.into_iter().map(|e| e.unwrap().log_id()).collect();
            let expected = vec![
                log_id_0::<C>(0, 0),
                log_id_0::<C>(1, 1),
                log_id_0::<C>(1, 2),
                log_id_0::<C>(1, 3),
                log_id_0::<C>(1, 4),
                log_id_0::<C>(1, 5),
                log_id_0::<C>(1, 6),
                log_id_0::<C>(1, 7),
                log_id_0::<C>(1, 8),
                log_id_0::<C>(1, 9),
                log_id_0::<C>(1, 10),
            ];
            assert_eq!(actual, expected);
        }

        Ok(())
    }

    pub async fn try_get_log_entry(mut store: LS, mut sm: SM) -> Result<(), io::Error> {
        Self::feed_10_logs_vote_self(&mut store).await?;

        store.purge(log_id::<C>(0, 0, 0)).await?;
        let surviving = (1..=10).map(|index| log_id_0::<C>(1, index)).collect();
        Self::assert_log_after_purge(&mut store, log_id_0::<C>(0, 0), log_id_0::<C>(1, 10), surviving).await?;

        let ent = store.try_get_log_entry(1).await?;
        assert_eq!(Some(log_id_0::<C>(1, 1)), ent.map(|x| x.log_id()));

        let ent = store.try_get_log_entry(3).await?;
        assert_eq!(Some(log_id_0::<C>(1, 3)), ent.map(|x| x.log_id()));

        let ent = store.try_get_log_entry(0).await?;
        assert_eq!(None, ent.map(|x| x.log_id()));

        let ent = store.try_get_log_entry(11).await?;
        assert_eq!(None, ent.map(|x| x.log_id()));

        Ok(())
    }

    /// Test that a LogReader obtained before writing new entries reads them as soon as
    /// [`RaftLogStorage::append`] returns, before the storage reports the flush.
    pub async fn log_reader_reads_new_entries(mut store: LS, mut sm: SM) -> Result<(), io::Error> {
        tracing::info!("--- get log reader, then write entries, reader should see new entries");

        // Write initial entries
        append(&mut store, [blank_ent_0::<C>(0, 0), blank_ent_0::<C>(1, 1)]).await?;

        // Get a log reader BEFORE writing more entries
        let mut reader = store.get_log_reader().await;

        // Verify reader can see initial entries
        let entries = reader.try_get_log_entries(0..2).await?;
        assert_eq!(2, entries.len());
        assert_eq!(entries[0].log_id(), log_id_0::<C>(0, 0));
        assert_eq!(entries[1].log_id(), log_id_0::<C>(1, 1));

        tracing::info!("--- append [2, 5) after getting the reader, read them before waiting for the flush");
        {
            let (tx, rx) = C::oneshot();

            store
                .append(
                    [blank_ent_0::<C>(1, 2), blank_ent_0::<C>(1, 3), blank_ent_0::<C>(2, 4)],
                    IOFlushed::signal(tx),
                )
                .await?;

            // `append()` returned: the entries must be readable, while the flush may still be in
            // progress or may already be reported.
            let entries = reader.try_get_log_entries(2..5).await?;
            assert_eq!(3, entries.len());
            assert_eq!(entries[0].log_id(), log_id_0::<C>(1, 2));
            assert_eq!(entries[1].log_id(), log_id_0::<C>(1, 3));
            assert_eq!(entries[2].log_id(), log_id_0::<C>(2, 4));

            match rx.await {
                Ok(flushed) => flushed?,
                Err(_closed) => {
                    panic!("RaftLogStorage::append() dropped the IOFlushed callback without calling io_completed()")
                }
            }
        }

        // Also verify reading the full range works
        let all_entries = reader.try_get_log_entries(0..5).await?;
        assert_eq!(5, all_entries.len());

        Ok(())
    }

    pub async fn initial_logs(mut store: LS, mut sm: SM) -> Result<(), io::Error> {
        let ent = store.try_get_log_entry(0).await?;
        assert!(ent.is_none(), "store initialized");

        Ok(())
    }

    pub async fn get_log_state(mut store: LS, mut sm: SM) -> Result<(), io::Error> {
        let st = store.get_log_state().await?;

        assert_eq!(None, st.last_purged_log_id);
        assert_eq!(None, st.last_log_id);

        tracing::info!("--- only logs");
        {
            append(&mut store, [
                blank_ent_0::<C>(0, 0),
                blank_ent_0::<C>(1, 1),
                blank_ent_0::<C>(1, 2),
            ])
            .await?;

            let st = store.get_log_state().await?;
            assert_eq!(None, st.last_purged_log_id);
            assert_eq!(Some(log_id_0::<C>(1, 2)), st.last_log_id);
        }

        tracing::info!("--- delete log 0-0");
        {
            store.purge(log_id_0::<C>(0, 0)).await?;

            let st = store.get_log_state().await?;
            assert_eq!(Some(log_id::<C>(0, 0, 0)), st.last_purged_log_id);
            assert_eq!(Some(log_id_0::<C>(1, 2)), st.last_log_id);
        }

        tracing::info!("--- delete all log");
        {
            store.purge(log_id_0::<C>(1, 2)).await?;

            let st = store.get_log_state().await?;
            assert_eq!(Some(log_id_0::<C>(1, 2)), st.last_purged_log_id);
            assert_eq!(Some(log_id_0::<C>(1, 2)), st.last_log_id);
        }

        tracing::info!("--- delete advance last present logs");
        {
            store.purge(log_id_0::<C>(2, 3)).await?;
            Self::assert_log_after_purge(&mut store, log_id_0::<C>(2, 3), log_id_0::<C>(2, 3), vec![]).await?;
        }

        Ok(())
    }

    pub async fn get_log_id(mut store: LS, mut sm: SM) -> Result<(), io::Error> {
        Self::feed_10_logs_vote_self(&mut store).await?;

        store.purge(log_id_0::<C>(1, 3)).await?;
        let surviving = (4..=10).map(|index| log_id_0::<C>(1, index)).collect();
        Self::assert_log_after_purge(&mut store, log_id_0::<C>(1, 3), log_id_0::<C>(1, 10), surviving).await?;

        let res = store.get_log_id(0).await;
        assert!(res.is_err());

        let res = store.get_log_id(3).await;
        assert!(res.is_err());

        let res = store.get_log_id(4).await?;
        assert_eq!(log_id_0::<C>(1, 4), res);

        let res = store.get_log_id(10).await?;
        assert_eq!(log_id_0::<C>(1, 10), res);

        let res = store.get_log_id(11).await;
        assert!(res.is_err());

        Ok(())
    }

    pub async fn last_id_in_log(mut store: LS, mut sm: SM) -> Result<(), io::Error> {
        let last_log_id = store.get_log_state().await?.last_log_id;
        assert_eq!(None, last_log_id);

        tracing::info!("--- only logs");
        {
            append(&mut store, [
                blank_ent_0::<C>(0, 0),
                blank_ent_0::<C>(1, 1),
                blank_ent_0::<C>(1, 2),
            ])
            .await?;

            let last_log_id = store.get_log_state().await?.last_log_id;
            assert_eq!(Some(log_id_0::<C>(1, 2)), last_log_id);
        }

        tracing::info!("--- last id in logs < last applied id in sm, only return the id in logs");
        {
            apply(&mut sm, [blank_ent_0::<C>(1, 3)]).await?;
            let last_log_id = store.get_log_state().await?.last_log_id;
            assert_eq!(Some(log_id_0::<C>(1, 2)), last_log_id);
        }

        tracing::info!("--- no logs, return default");
        {
            store.purge(log_id_0::<C>(1, 2)).await?;
            Self::assert_log_after_purge(&mut store, log_id_0::<C>(1, 2), log_id_0::<C>(1, 2), vec![]).await?;
        }

        Ok(())
    }

    pub async fn last_applied_state(mut store: LS, mut sm: SM) -> Result<(), io::Error> {
        assert_eq!(AppliedState::default(), sm.applied_state().await?);

        tracing::info!("--- with last_applied and last_membership");
        {
            apply(&mut sm, [membership_ent_0::<C>(1, 3, btreeset! {1,2})]).await?;

            let applied = sm.applied_state().await?;
            assert_eq!(
                Some(AtLogPositionOf::<C, ()>::new(log_id_0::<C>(1, 3), ())),
                applied.last_applied
            );
            assert_eq!(
                Some(AtLogPositionOf::<C, _>::new(
                    log_id_0::<C>(1, 3),
                    voters::<C>(btreeset! {1,2})
                )),
                applied.last_membership
            );
        }

        tracing::info!("--- no logs, return default");
        {
            apply(&mut sm, [blank_ent_0::<C>(1, 5)]).await?;

            let applied = sm.applied_state().await?;
            assert_eq!(
                Some(AtLogPositionOf::<C, ()>::new(log_id_0::<C>(1, 5), ())),
                applied.last_applied
            );
            assert_eq!(
                Some(AtLogPositionOf::<C, _>::new(
                    log_id_0::<C>(1, 3),
                    voters::<C>(btreeset! {1,2})
                )),
                applied.last_membership
            );
        }

        Ok(())
    }

    pub async fn purge_logs_upto_0(mut store: LS, mut sm: SM) -> Result<(), io::Error> {
        tracing::info!("--- delete (-oo, 0]");

        Self::feed_10_logs_vote_self(&mut store).await?;

        store.purge(log_id_0::<C>(0, 0)).await?;
        let surviving = (1..=10).map(|index| log_id_0::<C>(1, index)).collect();
        Self::assert_log_after_purge(&mut store, log_id_0::<C>(0, 0), log_id_0::<C>(1, 10), surviving).await?;

        Ok(())
    }

    pub async fn purge_logs_upto_5(mut store: LS, mut sm: SM) -> Result<(), io::Error> {
        tracing::info!("--- delete (-oo, 5]");

        Self::feed_10_logs_vote_self(&mut store).await?;

        store.purge(log_id_0::<C>(1, 5)).await?;
        let surviving = (6..=10).map(|index| log_id_0::<C>(1, index)).collect();
        Self::assert_log_after_purge(&mut store, log_id_0::<C>(1, 5), log_id_0::<C>(1, 10), surviving).await?;

        Ok(())
    }

    pub async fn purge_logs_upto_20(mut store: LS, mut sm: SM) -> Result<(), io::Error> {
        tracing::info!("--- delete (-oo, 20]");

        Self::feed_10_logs_vote_self(&mut store).await?;

        store.purge(log_id_0::<C>(1, 20)).await?;
        Self::assert_log_after_purge(&mut store, log_id_0::<C>(1, 20), log_id_0::<C>(1, 20), vec![]).await?;

        Ok(())
    }

    pub async fn delete_logs_after_11(mut store: LS, mut sm: SM) -> Result<(), io::Error> {
        tracing::info!("--- delete (11, +oo)");

        Self::feed_10_logs_vote_self(&mut store).await?;

        store.truncate_after(Some(log_id_0::<C>(1, 11))).await?;

        let logs = store.try_get_log_entries(0..100).await?;
        let log_ids = logs.into_iter().map(|entry| entry.log_id());
        let log_ids: Vec<_> = log_ids.collect();
        let mut expected = vec![log_id_0::<C>(0, 0)];
        let term_one = (1..=10).map(|index| log_id_0::<C>(1, index));
        expected.extend(term_one);
        assert_eq!(log_ids, expected);

        assert_eq!(
            LogState {
                last_purged_log_id: None,
                last_log_id: Some(log_id_0::<C>(1, 10)),
            },
            store.get_log_state().await?
        );
        Ok(())
    }

    /// Test truncating in the middle of the log: keep logs 0-5, delete logs 6-10.
    pub async fn delete_logs_after_5(mut store: LS, mut sm: SM) -> Result<(), io::Error> {
        tracing::info!("--- delete (5, +oo)");

        Self::feed_10_logs_vote_self(&mut store).await?;

        store.truncate_after(Some(log_id_0::<C>(1, 5))).await?;

        let logs = store.try_get_log_entries(0..100).await?;
        let log_ids = logs.into_iter().map(|entry| entry.log_id());
        let log_ids: Vec<_> = log_ids.collect();
        let mut expected = vec![log_id_0::<C>(0, 0)];
        let term_one = (1..=5).map(|index| log_id_0::<C>(1, index));
        expected.extend(term_one);
        assert_eq!(log_ids, expected);

        assert_eq!(
            LogState {
                last_purged_log_id: None,
                last_log_id: Some(log_id_0::<C>(1, 5)),
            },
            store.get_log_state().await?
        );
        Ok(())
    }

    pub async fn delete_logs_after_0(mut store: LS, mut sm: SM) -> Result<(), io::Error> {
        tracing::info!("--- delete (0, +oo)");

        Self::feed_10_logs_vote_self(&mut store).await?;

        store.truncate_after(Some(log_id_0::<C>(0, 0))).await?;

        let logs = store.try_get_log_entries(0..100).await?;
        let log_ids = logs.into_iter().map(|entry| entry.log_id());
        let log_ids: Vec<_> = log_ids.collect();
        let expected = vec![log_id_0::<C>(0, 0)];
        assert_eq!(log_ids, expected);

        assert_eq!(
            LogState {
                last_purged_log_id: None,
                last_log_id: Some(log_id_0::<C>(0, 0)),
            },
            store.get_log_state().await?
        );

        Ok(())
    }

    pub async fn delete_logs_after_none(mut store: LS, mut sm: SM) -> Result<(), io::Error> {
        tracing::info!("--- delete all logs");

        Self::feed_10_logs_vote_self(&mut store).await?;

        store.truncate_after(None).await?;

        let logs = store.try_get_log_entries(0..100).await?;
        let log_ids = logs.into_iter().map(|entry| entry.log_id());
        let log_ids: Vec<_> = log_ids.collect();
        let expected: Vec<LogIdOf<C>> = Vec::new();
        assert_eq!(log_ids, expected);

        assert_eq!(
            LogState {
                last_purged_log_id: None,
                last_log_id: None,
            },
            store.get_log_state().await?
        );

        Ok(())
    }

    pub async fn append_to_log(mut store: LS, mut sm: SM) -> Result<(), io::Error> {
        Self::feed_10_logs_vote_self(&mut store).await?;

        store.purge(log_id_0::<C>(0, 0)).await?;
        let surviving = (1..=10).map(|index| log_id_0::<C>(1, index)).collect();
        Self::assert_log_after_purge(&mut store, log_id_0::<C>(0, 0), log_id_0::<C>(1, 10), surviving).await?;

        append(&mut store, [blank_ent_0::<C>(2, 11)]).await?;

        let l = store.try_get_log_entries(0..).await?.len();
        let last = store.try_get_log_entries(0..).await?.into_iter().next_back().unwrap();

        assert_eq!(l, 11, "expected 11 entries to exist in the log");
        assert_eq!(last.log_id(), log_id_0::<C>(2, 11), "unexpected log id");
        Ok(())
    }

    pub async fn snapshot_meta(mut store: LS, mut sm: SM) -> Result<(), io::Error> {
        tracing::info!("--- just initialized");
        {
            apply(&mut sm, [membership_ent_0::<C>(0, 0, btreeset! {1,2})]).await?;

            let mut b = sm.try_create_snapshot_builder(true).await.unwrap();
            let snap = b.build_snapshot().await?;
            let meta = snap.meta;
            assert_eq!(Some(log_id_0::<C>(0, 0)), meta.last_log_id().cloned());
            assert_eq!(&Some(log_id_0::<C>(0, 0)), meta.stored_membership().log_id());
            assert_eq!(&voters::<C>(btreeset! {1,2}), meta.stored_membership().membership());
        }

        tracing::info!("--- one app log, one membership log");
        {
            apply(&mut sm, [
                blank_ent_0::<C>(1, 1),
                membership_ent_0::<C>(2, 2, btreeset! {3,4}),
            ])
            .await?;

            let mut b = sm.try_create_snapshot_builder(true).await.unwrap();
            let snap = b.build_snapshot().await?;
            let meta = snap.meta;
            assert_eq!(Some(log_id_0::<C>(2, 2)), meta.last_log_id().cloned());
            assert_eq!(&Some(log_id_0::<C>(2, 2)), meta.stored_membership().log_id());
            assert_eq!(&voters::<C>(btreeset! {3,4}), meta.stored_membership().membership());
        }

        Ok(())
    }

    pub async fn snapshot_meta_optional(mut store: LS, mut sm: SM) -> Result<(), io::Error> {
        tracing::info!("--- optional snapshot builder may or may not be available");
        {
            apply(&mut sm, [membership_ent_0::<C>(0, 0, btreeset! {1,2})]).await?;

            let _builder = sm.try_create_snapshot_builder(false).await;
        }

        Ok(())
    }

    pub async fn apply_single(mut store: LS, mut sm: SM) -> Result<(), io::Error> {
        assert_eq!(None, sm.applied_state().await?.last_applied);

        tracing::info!("--- apply blank entry");
        {
            let entry = blank_ent_0::<C>(0, 0);

            apply(&mut sm, [entry]).await?;
            let last_applied = sm.applied_state().await?.last_applied;

            assert_eq!(last_applied.map(|entry| entry.log_id), Some(log_id_0::<C>(0, 0)));
        }

        tracing::info!("--- apply membership entry");
        {
            let entry = membership_ent_0::<C>(1, 1, btreeset! {1,2});

            apply(&mut sm, [entry]).await?;
            let applied = sm.applied_state().await?;

            assert_eq!(
                applied.last_applied.map(|entry| entry.log_id),
                Some(log_id_0::<C>(1, 1))
            );
            assert_eq!(applied.last_membership.unwrap().payload, voters::<C>(btreeset! {1,2}));
        }

        Ok(())
    }

    pub async fn apply_multiple(mut store: LS, mut sm: SM) -> Result<(), io::Error> {
        assert_eq!(None, sm.applied_state().await?.last_applied);

        let entries = [blank_ent_0::<C>(0, 0), membership_ent_0::<C>(1, 1, btreeset! {1,2})];

        apply(&mut sm, entries).await?;

        let applied = sm.applied_state().await?;
        assert_eq!(
            applied.last_applied.map(|entry| entry.log_id),
            Some(log_id_0::<C>(1, 1))
        );
        assert_eq!(applied.last_membership.unwrap().payload, voters::<C>(btreeset! {1,2}));

        Ok(())
    }

    /// Rudimentary test for snapshotting that builds a snapshot on one node and installs it on
    /// another
    pub async fn transfer_snapshot(builder: &B) -> Result<(), io::Error> {
        // Create a snapshot on sm_l, and install it on sm_f
        let (_g_l, _store_l, mut sm_l) = builder.build().await?;
        let (_g_f, _store_f, mut sm_f) = builder.build().await?;

        tracing::info!("--- make sure that initial snapshot is empty");
        // Start with empty snapshot
        assert!(sm_l.get_current_snapshot().await?.is_none(), "initialized snapshot");
        assert!(sm_f.get_current_snapshot().await?.is_none(), "initialized snapshot");

        // Add a few entries so we have state to snapshot
        let snapshot_entries = vec![membership_ent_0::<C>(1, 2, btreeset! {1, 2, 3}), blank_ent_0::<C>(3, 3)];
        apply(&mut sm_l, snapshot_entries).await?;
        let snapshot_last_log_id = Some(log_id_0::<C>(3, 3));
        let snapshot_last_membership =
            StoredMembershipOf::<C>::new(Some(log_id_0::<C>(1, 2)), voters::<C>(btreeset![1, 2, 3]));
        let snapshot_applied_state = AppliedState {
            last_applied: snapshot_last_log_id.clone().map(|log_id| AtLogPositionOf::<C, ()>::new(log_id, ())),
            last_membership: snapshot_last_membership.clone().try_into_entry(Default::default())?,
        };

        tracing::info!("--- build and get snapshot on leader state machine");
        let ss1 = sm_l.try_create_snapshot_builder(true).await.unwrap().build_snapshot().await?;
        assert_eq!(
            ss1.meta.last_log_id().cloned(),
            snapshot_last_log_id,
            "built snapshot has wrong last log id"
        );
        assert_eq!(
            ss1.meta.stored_membership(),
            snapshot_last_membership,
            "built snapshot has wrong last membership"
        );
        let ss1_cur = sm_l.get_current_snapshot().await?.expect("uninitialized snapshot");
        assert_eq!(
            ss1_cur.meta, ss1.meta,
            "current snapshot metadata not updated correctly on leader sm"
        );

        tracing::info!("--- install snapshot on follower state machine");
        sm_f.install_snapshot(&ss1_cur.meta, ss1_cur.snapshot).await?;

        tracing::info!("--- check correctness of installed snapshot");
        // ... by requesting whole snapshot
        let ss2 = sm_f.get_current_snapshot().await?.expect("uninitialized snapshot");
        assert_eq!(
            ss2.meta, ss1.meta,
            "snapshot metadata not updated correctly on follower sm"
        );
        // ... by checking smstore state
        assert_eq!(sm_f.applied_state().await?, snapshot_applied_state);
        Ok(())
    }

    /// Helper to feed 10 log entries and vote.
    pub async fn feed_10_logs_vote_self(sto: &mut LS) -> Result<(), io::Error> {
        append(sto, [blank_ent_0::<C>(0, 0)]).await?;

        for i in 1..=10 {
            append(sto, [blank_ent_0::<C>(1, i)]).await?;
        }

        Self::default_vote(sto).await?;

        Ok(())
    }

    /// Helper to set default vote.
    pub async fn default_vote(sto: &mut LS) -> Result<(), io::Error> {
        sto.save_vote(&VoteOf::<C>::from_term_node_id(1u64.into(), NODE_ID.into())).await?;

        Ok(())
    }

    /// Checks the log right after [`RaftLogStorage::purge`] returned, without waiting for a
    /// deletion that the store may still run in the background.
    ///
    /// [`RaftLogStorage::get_log_state`] must report `purged` as `last_purged_log_id` and `last` as
    /// `last_log_id`. A reader acquired after `purge()` returned must omit every entry at or before
    /// the purge boundary, so it returns exactly the entries of `surviving`.
    async fn assert_log_after_purge(
        store: &mut LS,
        purged: LogIdOf<C>,
        last: LogIdOf<C>,
        surviving: Vec<LogIdOf<C>>,
    ) -> Result<(), io::Error> {
        assert_eq!(
            LogState {
                last_purged_log_id: Some(purged),
                last_log_id: Some(last),
            },
            store.get_log_state().await?,
            "log state right after purge() returned"
        );

        let mut reader = store.get_log_reader().await;
        let entries = reader.try_get_log_entries(0..).await?;
        let log_ids: Vec<_> = entries.into_iter().map(|entry| entry.log_id()).collect();
        assert_eq!(
            surviving, log_ids,
            "entries of a reader acquired right after purge() returned"
        );

        Ok(())
    }
}

/// Create a log id with node id 0 for testing.
fn log_id_0<C>(term: impl Into<C::Term>, index: u64) -> LogIdOf<C>
where
    C: RaftTypeConfig,
    C::NodeId: From<u64>,
{
    let node_id = C::NodeId::from(NODE_ID);
    LogIdOf::<C>::new(C::LeaderId::new_committed(term.into(), node_id), index)
}

/// Create a blank log entry with node_id 0 for test.
fn blank_ent_0<C: RaftTypeConfig>(term: u64, index: u64) -> EntryOf<C>
where
    C::Term: From<u64>,
    C::NodeId: From<u64>,
{
    EntryOf::<C>::new_blank(log_id::<C>(term, 0, index))
}

/// Build a membership in which every ID of `ids` is a voter with a default node.
fn voters<C>(ids: BTreeSet<C::NodeId>) -> C::Membership
where
    C: RaftTypeConfig,
    C::Membership: From<BTreeMap<C::NodeId, C::Node>>,
    C::Node: Default,
{
    let nodes = ids.into_iter().map(|id| (id, C::Node::default()));
    let nodes: BTreeMap<_, _> = nodes.collect();
    C::Membership::from(nodes)
}

/// Create a membership entry with node_id 0 for test.
fn membership_ent_0<C>(term: impl Into<C::Term>, index: u64, bs: BTreeSet<C::NodeId>) -> EntryOf<C>
where
    C: RaftTypeConfig,
    C::Membership: From<BTreeMap<C::NodeId, C::Node>>,
    C::NodeId: From<u64>,
    C::Node: Default,
{
    EntryOf::<C>::new_membership(log_id_0::<C>(term, index), voters::<C>(bs))
}

/// Build a `RaftLogStorage` and `RaftStateMachine` implementation and run a test on it.
async fn run_test<C, LS, SM, G, B, TestFn, Ret, Fu>(builder: &B, test_fn: TestFn) -> Result<Ret, StorageError<C>>
where
    C: RaftTypeConfig,
    LS: RaftLogStorage<C>,
    SM: RaftStateMachine<C>,
    B: StoreBuilder<C, LS, SM, G>,
    Fu: Future<Output = Result<Ret, io::Error>> + OptionalSend,
    TestFn: Fn(LS, SM) -> Fu + Sync + Send,
{
    let (_g, store, sm) = builder.build().await?;
    test_fn(store, sm).await.map_err(|e| StorageError::read(C::err_from_error(&e)))
}

/// A wrapper for calling nonblocking `RaftStateMachine::apply()`
async fn apply<C, SM, I>(sm: &mut SM, entries: I) -> Result<(), io::Error>
where
    C: RaftTypeConfig,
    SM: RaftStateMachine<C>,
    I: IntoIterator<Item = EntryOf<C>> + OptionalSend,
    I::IntoIter: OptionalSend,
{
    let apply_items = entries.into_iter().map(|entry| Ok((entry, None)));
    let apply_stream = futures_util::stream::iter(apply_items);
    sm.apply(apply_stream).await?;
    Ok(())
}

/// A wrapper for calling nonblocking `RaftLogStorage::append()`
///
/// It waits until the storage reports the flush through the callback, and returns the reported
/// result. It panics if the storage drops the callback without reporting, because
/// [`RaftLogStorage::append`] requires every append to be reported.
async fn append<C, LS, I>(store: &mut LS, entries: I) -> Result<(), io::Error>
where
    C: RaftTypeConfig,
    LS: RaftLogStorage<C>,
    I: IntoIterator<Item = EntryOf<C>> + OptionalSend,
    I::IntoIter: OptionalSend,
{
    let (tx, rx) = C::oneshot();

    store.append(entries, IOFlushed::signal(tx)).await?;

    match rx.await {
        Ok(flushed) => flushed,
        Err(_closed) => {
            panic!("RaftLogStorage::append() dropped the IOFlushed callback without calling io_completed()")
        }
    }
}

fn log_id<C>(term: u64, node_id: u64, index: u64) -> LogIdOf<C>
where
    C: RaftTypeConfig,
    C::Term: From<u64>,
    C::NodeId: From<u64>,
{
    let t = C::Term::from(term);
    let nid = C::NodeId::from(node_id);
    LogIdOf::<C>::new(C::LeaderId::new_committed(t, nid), index)
}

#[cfg(test)]
mod tests {
    use std::fmt::Debug;
    use std::io;
    use std::ops::RangeBounds;
    use std::pin::pin;

    use futures_util::FutureExt;

    use super::append;
    use crate::OptionalSend;
    use crate::RaftLogReader;
    use crate::async_runtime::OneshotSender;
    use crate::engine::testing::UTConfig;
    use crate::engine::testing::log_id;
    use crate::storage::IOFlushed;
    use crate::storage::LogState;
    use crate::storage::RaftLogStorage;
    use crate::type_config::TypeConfigExt;
    use crate::type_config::alias::EntryOf;
    use crate::type_config::alias::LogIdOf;
    use crate::type_config::alias::OneshotSenderOf;
    use crate::type_config::alias::VoteOf;

    type C = UTConfig;

    /// A log whose `append()` hands the flush callback to the test, which then decides how the
    /// flush is reported.
    struct HandOverLog {
        callback: Option<OneshotSenderOf<C, IOFlushed<C>>>,
    }

    impl RaftLogReader<C> for HandOverLog {
        async fn try_get_log_entries<R>(&mut self, _range: R) -> Result<Vec<EntryOf<C>>, io::Error>
        where R: RangeBounds<u64> + Clone + Debug + OptionalSend {
            unreachable!()
        }

        async fn read_vote(&mut self) -> Result<Option<VoteOf<C>>, io::Error> {
            unreachable!()
        }
    }

    impl RaftLogStorage<C> for HandOverLog {
        type LogReader = Self;

        async fn get_log_state(&mut self) -> Result<LogState<C>, io::Error> {
            unreachable!()
        }

        async fn get_log_reader(&mut self) -> Self::LogReader {
            unreachable!()
        }

        async fn save_vote(&mut self, _vote: &VoteOf<C>) -> Result<(), io::Error> {
            unreachable!()
        }

        async fn append<I>(&mut self, _entries: I, callback: IOFlushed<C>) -> Result<(), io::Error>
        where
            I: IntoIterator<Item = EntryOf<C>> + OptionalSend,
            I::IntoIter: OptionalSend,
        {
            self.callback.take().unwrap().send(callback).ok();
            Ok(())
        }

        async fn truncate_after(&mut self, _last_log_id: Option<LogIdOf<C>>) -> Result<(), io::Error> {
            unreachable!()
        }

        async fn purge(&mut self, _log_id: LogIdOf<C>) -> Result<(), io::Error> {
            unreachable!()
        }
    }

    /// The flush is reported after `append()` returned, and the callback is gone when the helper
    /// reads the result.
    #[test]
    fn test_append_waits_for_the_reported_flush() {
        UTConfig::<()>::run(async {
            let (tx, rx) = C::oneshot();
            let mut store = HandOverLog { callback: Some(tx) };
            let mut appending = pin!(append(&mut store, [EntryOf::<C>::new_blank(log_id(1, 1, 1))]));

            tracing::info!("the helper must wait while the store has not reported the flush");
            let callback = {
                assert!(appending.as_mut().now_or_never().is_none());
                rx.await.unwrap()
            };

            tracing::info!("the store reports the flush, which also drops the callback");
            {
                callback.io_completed(Ok(()));
                appending.await.unwrap();
            }
        });
    }

    #[test]
    fn test_append_returns_the_reported_flush_error() {
        UTConfig::<()>::run(async {
            let (tx, rx) = C::oneshot();
            let mut store = HandOverLog { callback: Some(tx) };
            let mut appending = pin!(append(&mut store, [EntryOf::<C>::new_blank(log_id(1, 1, 1))]));

            assert!(appending.as_mut().now_or_never().is_none());
            rx.await.unwrap().io_completed(Err(io::Error::other("flush failed")));

            let err = appending.await.unwrap_err();
            assert_eq!("flush failed", err.to_string());
        });
    }

    #[test]
    #[should_panic(expected = "dropped the IOFlushed callback without calling io_completed()")]
    fn test_append_panics_when_the_flush_is_not_reported() {
        UTConfig::<()>::run(async {
            let (tx, rx) = C::oneshot();
            let mut store = HandOverLog { callback: Some(tx) };
            let mut appending = pin!(append(&mut store, [EntryOf::<C>::new_blank(log_id(1, 1, 1))]));

            assert!(appending.as_mut().now_or_never().is_none());
            drop(rx.await.unwrap());

            appending.await.ok();
        });
    }
}

#[cfg(test)]
mod suite_test;
