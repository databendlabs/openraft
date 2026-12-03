use std::collections::BTreeSet;
use std::io;
use std::io::Cursor;
use std::sync::Arc;

use openraft::StorageError;
use openraft::alias::SnapshotMetaOf;
use openraft::alias::StoredMembershipOf;
use openraft::impls::Membership;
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
                last_applied_log: Some(log_id::<TypeConfig>(1, NodeId(1), index)),
                last_membership: StoredMembershipOf::<TypeConfig>::new(
                    Some(log_id::<TypeConfig>(1, NodeId(1), index - 1)),
                    membership,
                ),
            };
            let meta = SnapshotMetaOf::<TypeConfig> {
                last_log_id: state.last_applied_log,
                last_membership: state.last_membership.clone(),
            };
            (meta, serde_json::to_vec(&state).unwrap())
        };
        let (meta_10, data_10) = snapshot_through(10);
        let (meta_20, data_20) = snapshot_through(20);

        tracing::info!("install snapshot 10, which the failed installations must keep");
        {
            sm.install_snapshot(&meta_10, Cursor::new(data_10.clone())).await.unwrap();
        }

        let other_leader = SnapshotMetaOf::<TypeConfig> {
            last_log_id: Some(log_id::<TypeConfig>(2, NodeId(1), 20)),
            ..meta_20.clone()
        };
        let other_voters = SnapshotMetaOf::<TypeConfig> {
            last_membership: StoredMembershipOf::<TypeConfig>::new(
                *meta_20.last_membership.log_id(),
                Membership::new_with_defaults(vec![BTreeSet::from([NodeId(1), NodeId(3)])], []),
            ),
            ..meta_20.clone()
        };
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
                assert_eq!((meta_10.last_log_id, meta_10.last_membership.clone()), applied);
                let current = sm.get_current_snapshot().await.unwrap().unwrap();
                assert_eq!(meta_10, current.meta);
                assert_eq!(&data_10, current.snapshot.get_ref());
            }
        }

        tracing::info!("install snapshot 20 with matching metadata: it replaces snapshot 10");
        {
            sm.install_snapshot(&meta_20, Cursor::new(data_20.clone())).await.unwrap();

            let applied = sm.applied_state().await.unwrap();
            assert_eq!((meta_20.last_log_id, meta_20.last_membership.clone()), applied);
            let current = sm.get_current_snapshot().await.unwrap().unwrap();
            assert_eq!(meta_20, current.meta);
            assert_eq!(&data_20, current.snapshot.get_ref());
        }
    });
}
