use std::collections::BTreeSet;
use std::io;
use std::io::Cursor;
use std::sync::Arc;

use openraft::StorageError;
use openraft::alias::AtLogPositionOf;
use openraft::alias::SnapshotMetaOf;
use openraft::impls::Membership;
use openraft::storage::RaftSnapshotBuilder;
use openraft::storage::RaftStateMachine;
use openraft::testing::blank_ent;
use openraft::testing::log::StoreBuilder;
use openraft::testing::log::Suite;
use openraft::testing::log_id;
use openraft::type_config::TypeConfigExt;

use crate::BlockOperation;
use crate::MemLogStore;
use crate::MemStateMachine;
use crate::MemStoreStateMachine;
use crate::TypeConfig;

struct MemStoreBuilder {}

impl StoreBuilder<TypeConfig, Arc<MemLogStore>, Arc<MemStateMachine>, ()> for MemStoreBuilder {
    async fn build(&self) -> Result<((), Arc<MemLogStore>, Arc<MemStateMachine>), StorageError<TypeConfig>> {
        let (log_store, sm) = crate::new_mem_store();
        Ok(((), log_store, sm))
    }
}

#[test]
pub fn test_mem_store() {
    TypeConfig::run(async {
        Suite::test_all(MemStoreBuilder {}).await.unwrap();
    });
}

/// Build the metadata and data of a snapshot whose state has applied the logs through `index`.
fn snapshot_at(index: u64, status: &str) -> (SnapshotMetaOf<TypeConfig>, Vec<u8>) {
    let mut state = MemStoreStateMachine {
        last_applied_log: Some(AtLogPositionOf::<TypeConfig, ()>::new(
            log_id::<TypeConfig>(1, 0, index),
            (),
        )),
        last_membership: Some(AtLogPositionOf::<TypeConfig, _>::new(
            log_id::<TypeConfig>(1, 0, 1),
            Membership::new_with_defaults(vec![BTreeSet::from([0])], []),
        )),
        ..Default::default()
    };
    state.client_status.insert("client".to_string(), status.to_string());

    let meta = SnapshotMetaOf::<TypeConfig>::new(state.last_applied_log.clone(), state.last_membership.clone());
    (meta, serde_json::to_vec(&state).unwrap())
}

/// A build that publishes after a newer snapshot is installed keeps the installed snapshot
/// selected.
#[test]
fn test_build_snapshot_after_newer_install_keeps_installed_snapshot() {
    TypeConfig::run(async {
        let (_log_store, mut sm) = crate::new_mem_store();
        let (meta_10, data_10) = snapshot_at(10, "at-10");
        let (meta_20, data_20) = snapshot_at(20, "at-20");

        tracing::info!("--- install snapshot 10, the state the held build serializes");
        {
            sm.install_snapshot(&meta_10, Cursor::new(data_10.clone())).await.unwrap();
        }

        tracing::info!("--- build through 10, and hold it before it publishes");
        let gate = sm.block.pause(BlockOperation::PublishSnapshot);
        let build = {
            let mut builder = sm.try_create_snapshot_builder(true).await.unwrap();
            let build = TypeConfig::spawn(async move { builder.build_snapshot().await });
            gate.entered().await;
            build
        };

        tracing::info!("--- install snapshot 20 while the build through 10 is held");
        {
            sm.install_snapshot(&meta_20, Cursor::new(data_20.clone())).await.unwrap();

            let current = sm.get_current_snapshot().await.unwrap().unwrap();
            assert_eq!(meta_20, current.meta);
            assert_eq!(data_20, current.snapshot.into_inner());
        }

        tracing::info!("--- release the build through 10: snapshot 20 stays selected");
        {
            gate.release();

            let built = build.await.unwrap().unwrap();
            assert_eq!(meta_10, built.meta);
            assert_eq!(data_10, built.snapshot.into_inner());

            let current = sm.get_current_snapshot().await.unwrap().unwrap();
            assert_eq!(meta_20, current.meta);
            assert_eq!(data_20, current.snapshot.into_inner());

            let state = sm.get_state_machine().await;
            let installed: serde_json::Value = serde_json::from_slice(&data_20).unwrap();
            assert_eq!(installed, serde_json::to_value(&state).unwrap());
        }
    });
}

/// A build that publishes before an installation replaces an older selected snapshot, and a
/// newer installation then replaces the built one.
#[test]
fn test_build_snapshot_before_install() {
    TypeConfig::run(async {
        let (_log_store, mut sm) = crate::new_mem_store();
        let (meta_10, data_10) = snapshot_at(10, "at-10");
        let (meta_20, data_20) = snapshot_at(20, "at-20");

        tracing::info!("--- install snapshot 10, then apply the logs through 15");
        {
            sm.install_snapshot(&meta_10, Cursor::new(data_10)).await.unwrap();

            let entries = (11..=15).map(|index| Ok::<_, io::Error>((blank_ent::<TypeConfig>(1, 0, index), None)));
            sm.apply(futures::stream::iter(entries)).await.unwrap();
        }

        tracing::info!("--- build through 15: it replaces snapshot 10");
        {
            let mut builder = sm.try_create_snapshot_builder(true).await.unwrap();
            let built = builder.build_snapshot().await.unwrap();
            assert_eq!(Some(log_id::<TypeConfig>(1, 0, 15)), built.meta.last_log_id().cloned());

            let data = built.snapshot.into_inner();
            let state: serde_json::Value = serde_json::from_slice(&data).unwrap();
            let log = serde_json::to_value(built.meta.last_log()).unwrap();
            let membership = serde_json::to_value(built.meta.last_membership()).unwrap();
            assert_eq!(log, state["last_applied_log"]);
            assert_eq!(membership, state["last_membership"]);

            let current = sm.get_current_snapshot().await.unwrap().unwrap();
            assert_eq!(built.meta, current.meta);
            assert_eq!(data, current.snapshot.into_inner());
        }

        tracing::info!("--- install snapshot 20: it replaces the snapshot built through 15");
        {
            sm.install_snapshot(&meta_20, Cursor::new(data_20.clone())).await.unwrap();

            let current = sm.get_current_snapshot().await.unwrap().unwrap();
            assert_eq!(meta_20, current.meta);
            assert_eq!(data_20, current.snapshot.into_inner());

            let state = sm.get_state_machine().await;
            let installed: serde_json::Value = serde_json::from_slice(&data_20).unwrap();
            assert_eq!(installed, serde_json::to_value(&state).unwrap());
        }
    });
}

/// An installation whose bytes do not decode, or whose data and metadata disagree on the applied
/// log ID or on the stored membership, fails and keeps the live state and the current snapshot.
#[test]
fn test_install_snapshot_rejects_invalid_data_and_mismatched_meta() {
    TypeConfig::run(async {
        let (_log_store, mut sm) = crate::new_mem_store();
        let (meta_10, data_10) = snapshot_at(10, "at-10");
        let (meta_20, data_20) = snapshot_at(20, "at-20");

        tracing::info!("--- install snapshot 10, which the rejected installations must keep");
        {
            sm.install_snapshot(&meta_10, Cursor::new(data_10.clone())).await.unwrap();
        }

        let mut last_log = meta_20.last_log().unwrap().clone();
        last_log.log_id = log_id::<TypeConfig>(2, 0, 20);
        let other_leader = SnapshotMetaOf::<TypeConfig>::new(Some(last_log), meta_20.last_membership().cloned());

        let mut membership = meta_20.last_membership().unwrap().clone();
        membership.payload = Membership::new_with_defaults(vec![BTreeSet::from([1])], []);
        let other_voters = SnapshotMetaOf::<TypeConfig>::new(meta_20.last_log().cloned(), Some(membership));
        let rejected = [
            ("bytes that are not UTF-8", meta_20.clone(), vec![0xff, 0xfe, 0xfd]),
            ("the last log ID of another leader", other_leader, data_20.clone()),
            ("a membership of other voters", other_voters, data_20.clone()),
        ];
        for (reason, meta, data) in rejected {
            tracing::info!("--- install snapshot 20 with {reason}: it fails and keeps snapshot 10");
            {
                let err = sm.install_snapshot(&meta, Cursor::new(data)).await.unwrap_err();
                assert_eq!(io::ErrorKind::InvalidData, err.kind(), "{err}");

                let current = sm.get_current_snapshot().await.unwrap().unwrap();
                assert_eq!(meta_10, current.meta);
                assert_eq!(data_10, current.snapshot.into_inner());

                let state = sm.get_state_machine().await;
                let installed: serde_json::Value = serde_json::from_slice(&data_10).unwrap();
                assert_eq!(installed, serde_json::to_value(&state).unwrap());
            }
        }

        tracing::info!("--- install snapshot 20 with matching metadata: it replaces snapshot 10");
        {
            sm.install_snapshot(&meta_20, Cursor::new(data_20.clone())).await.unwrap();

            let current = sm.get_current_snapshot().await.unwrap().unwrap();
            assert_eq!(meta_20, current.meta);
            assert_eq!(data_20, current.snapshot.into_inner());

            let state = sm.get_state_machine().await;
            let installed: serde_json::Value = serde_json::from_slice(&data_20).unwrap();
            assert_eq!(installed, serde_json::to_value(&state).unwrap());
        }
    });
}
