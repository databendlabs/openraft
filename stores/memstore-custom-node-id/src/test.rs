use std::collections::BTreeSet;
use std::io;
use std::io::Cursor;
use std::pin::pin;
use std::sync::Arc;

use futures::join;
use futures::poll;
use openraft::StorageError;
use openraft::alias::AtLogPositionOf;
use openraft::alias::SnapshotMetaOf;
use openraft::impls::Membership;
use openraft::storage::LogState;
use openraft::storage::RaftLogStorage;
use openraft::storage::RaftStateMachine;
use openraft::testing::log::StoreBuilder;
use openraft::testing::log::Suite;
use openraft::testing::log_id;
use openraft::type_config::TypeConfigExt;

use crate::MemLogStore;
use crate::MemStateMachine;
use crate::NodeId;
use crate::StateMachine;
use crate::TypeConfig;

struct Builder;

impl StoreBuilder<TypeConfig, Arc<MemLogStore>, Arc<MemStateMachine>, ()> for Builder {
    async fn build(&self) -> Result<((), Arc<MemLogStore>, Arc<MemStateMachine>), StorageError<TypeConfig>> {
        let (log_store, sm) = crate::new_mem_store();
        Ok(((), log_store, sm))
    }
}

#[test]
pub fn test_mem_store() {
    TypeConfig::run(async {
        Suite::test_all(Builder).await.unwrap();
    });
}

#[test]
fn snapshot_payload_serializes_positions_directly() {
    let id = log_id::<TypeConfig>(1, NodeId(1), 1);
    let membership = Membership::new_with_defaults(vec![BTreeSet::from([NodeId(1)])], []);
    let state = StateMachine {
        last_applied_log: Some(AtLogPositionOf::<TypeConfig, ()>::new(id, ())),
        last_membership: Some(AtLogPositionOf::<TypeConfig, _>::new(id, membership)),
    };

    let payload = serde_json::to_value(&state).unwrap();
    let expected = serde_json::json!({
        "last_applied_log": state.last_applied_log,
        "last_membership": state.last_membership,
    });
    assert_eq!(expected, payload);
}

/// An installation whose data and metadata disagree on the applied log ID or on the stored
/// membership fails, and keeps the live state and the selected snapshot.
#[test]
fn install_snapshot_rejects_metadata_that_disagrees_with_the_data() {
    TypeConfig::run(async {
        let (_log_store, mut sm) = crate::new_mem_store();

        // Encode a state applied through `index`, with its membership stored at `index - 1`.
        let snapshot_through = |index: u64| {
            let membership = Membership::new_with_defaults(vec![BTreeSet::from([NodeId(1), NodeId(2)])], []);
            let state = StateMachine {
                last_applied_log: Some(AtLogPositionOf::<TypeConfig, ()>::new(
                    log_id::<TypeConfig>(1, NodeId(1), index),
                    (),
                )),
                last_membership: Some(AtLogPositionOf::<TypeConfig, _>::new(
                    log_id::<TypeConfig>(1, NodeId(1), index - 1),
                    membership,
                )),
            };
            let meta = SnapshotMetaOf::<TypeConfig>::new(state.last_applied_log.clone(), state.last_membership.clone());
            (meta, serde_json::to_vec(&state).unwrap())
        };
        let (meta_10, data_10) = snapshot_through(10);
        let (meta_20, data_20) = snapshot_through(20);

        tracing::info!("install snapshot 10, which the failed installations must keep");
        {
            sm.install_snapshot(&meta_10, Cursor::new(data_10.clone())).await.unwrap();
        }

        let mut last_log = meta_20.last_log().unwrap().clone();
        last_log.log_id = log_id::<TypeConfig>(2, NodeId(1), 20);
        let other_leader = SnapshotMetaOf::<TypeConfig>::new(Some(last_log), meta_20.last_membership().cloned());

        let mut membership = meta_20.last_membership().unwrap().clone();
        membership.payload = Membership::new_with_defaults(vec![BTreeSet::from([NodeId(1), NodeId(3)])], []);
        let other_voters = SnapshotMetaOf::<TypeConfig>::new(meta_20.last_log().cloned(), Some(membership));
        let mismatches = [
            ("a last log ID of another leader at index 20", other_leader),
            ("a membership of other voters stored at the same log ID", other_voters),
        ];
        for (mismatch, meta) in mismatches {
            tracing::info!("install data applied through 20 with metadata stating {mismatch}: it fails");
            {
                let err = sm.install_snapshot(&meta, Cursor::new(data_20.clone())).await.unwrap_err();
                assert_eq!(io::ErrorKind::InvalidData, err.kind(), "{err}");

                let applied = sm.applied_state().await.unwrap();
                assert_eq!(meta_10.last_log(), applied.last_applied.as_ref());
                assert_eq!(meta_10.last_membership(), applied.last_membership.as_ref());
                let current = sm.get_current_snapshot().await.unwrap().unwrap();
                assert_eq!(meta_10, current.meta);
                assert_eq!(&data_10, current.snapshot.get_ref());
            }
        }

        tracing::info!("install snapshot 20 with matching metadata: it replaces snapshot 10");
        {
            sm.install_snapshot(&meta_20, Cursor::new(data_20.clone())).await.unwrap();

            let applied = sm.applied_state().await.unwrap();
            assert_eq!(meta_20.last_log(), applied.last_applied.as_ref());
            assert_eq!(meta_20.last_membership(), applied.last_membership.as_ref());
            let current = sm.get_current_snapshot().await.unwrap().unwrap();
            assert_eq!(meta_20, current.meta);
            assert_eq!(&data_20, current.snapshot.get_ref());
        }
    });
}

/// A log-state sample taken while a purge runs reports the purge marker and the log entries of
/// one purge: on an empty store, its last log ID equals its last purged log ID.
#[test]
fn get_log_state_during_purge_reports_one_purge_boundary() {
    TypeConfig::run(async {
        let (mut log_store, _sm) = crate::new_mem_store();
        let purged_3 = log_id::<TypeConfig>(1, NodeId(1), 3);
        let purged_5 = log_id::<TypeConfig>(1, NodeId(1), 5);

        tracing::info!("purge the empty store up to {purged_3}: it holds no entry");
        {
            log_store.purge(purged_3).await.unwrap();
        }

        tracing::info!("purge up to {purged_5} while a sample that has locked the log map waits for the purge marker");
        {
            let marker = log_store.last_purged_log_id.write().await;

            let mut sampler = log_store.clone();
            let mut purger = log_store.clone();
            let mut sample = pin!(sampler.get_log_state());
            let mut purge = pin!(purger.purge(purged_5));
            assert!(poll!(sample.as_mut()).is_pending());
            assert!(poll!(purge.as_mut()).is_pending());

            drop(marker);
            let (state, purged) = join!(sample, purge);
            purged.unwrap();

            let state = state.unwrap();
            assert_eq!(state.last_purged_log_id, state.last_log_id, "{state:?}");
        }

        tracing::info!("sample after the purge: it reports {purged_5} as both boundaries");
        {
            let want = LogState {
                last_purged_log_id: Some(purged_5),
                last_log_id: Some(purged_5),
            };
            assert_eq!(want, log_store.get_log_state().await.unwrap());
        }
    });
}
