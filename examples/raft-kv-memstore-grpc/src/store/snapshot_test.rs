use std::io;
use std::sync::Arc;
use std::sync::Mutex as StdMutex;

use futures::channel::oneshot;
use maplit::btreemap;
use maplit::btreeset;
use openraft::AsyncRuntime;
use openraft::RaftSnapshotBuilder;
use openraft::RaftTypeConfig;
use openraft::alias::AtLogPositionOf;
use openraft::errors::NodeNotFound;
use openraft::storage::RaftStateMachine;
use openraft::testing::blank_ent;
use openraft::type_config::TypeConfigExt;

use super::StateMachineStore;
use crate::TypeConfig;
use crate::protobuf as pb;
use crate::typ::LogId;
use crate::typ::Membership;
use crate::typ::SnapshotMeta;

/// Holds the next build at the point after it captures the state machine and before it publishes
/// its snapshot, so that a test can install a snapshot between the two.
#[derive(Debug, Default)]
pub(super) struct PublishGate {
    armed: StdMutex<Option<(oneshot::Sender<()>, oneshot::Receiver<()>)>>,
}

impl PublishGate {
    /// Arm the gate for the next build.
    ///
    /// The returned receiver resolves once the build waits at the gate. Sending on the returned
    /// sender, or dropping it, releases the build.
    fn arm(&self) -> (oneshot::Receiver<()>, oneshot::Sender<()>) {
        let (entered_tx, entered_rx) = oneshot::channel();
        let (release_tx, release_rx) = oneshot::channel();
        *self.armed.lock().unwrap() = Some((entered_tx, release_rx));
        (entered_rx, release_tx)
    }

    /// Wait for the release if the gate is armed, otherwise return at once.
    pub(super) async fn wait(&self) {
        let armed = self.armed.lock().unwrap().take();
        if let Some((entered, release)) = armed {
            entered.send(()).ok();
            release.await.ok();
        }
    }
}

/// Build the metadata and protobuf data of a snapshot whose state has applied the logs through
/// `index`.
fn snapshot_at(index: u64, value: &str) -> (SnapshotMeta, Vec<u8>) {
    let last_log_id = LogId::new(1, index);
    let membership_log_id = LogId::new(1, 1);
    let membership = Membership::new_with_defaults(vec![btreeset! {1}], []);

    let state = pb::StateMachineData {
        last_applied: Some(last_log_id.into()),
        data: [("key".to_string(), value.to_string())].into(),
        last_membership: Some(pb::MembershipAtLogPosition {
            log_id: Some(membership_log_id.into()),
            membership: Some(membership.clone().into()),
        }),
    };

    let meta = SnapshotMeta::new(
        Some(AtLogPositionOf::<TypeConfig, ()>::new(last_log_id, ())),
        Some(AtLogPositionOf::<TypeConfig, _>::new(membership_log_id, membership)),
    );
    (meta, prost::Message::encode_to_vec(&state))
}

/// A build that publishes after a newer snapshot is installed keeps the installed snapshot
/// selected, on one runtime worker, as the example binary runs, and on two.
#[test]
fn test_build_snapshot_after_newer_install_keeps_installed_snapshot() {
    for workers in [1, 2] {
        let mut rt = <TypeConfig as RaftTypeConfig>::AsyncRuntime::new(workers);
        rt.block_on(async {
            let mut sm = Arc::new(StateMachineStore::default());
            let (meta_10, data_10) = snapshot_at(10, "at-10");
            let (meta_20, data_20) = snapshot_at(20, "at-20");

            tracing::info!(workers, "--- install snapshot 10, the state the held build captures");
            {
                sm.install_snapshot(&meta_10, data_10.clone()).await.unwrap();
            }

            tracing::info!(workers, "--- build through 10, and hold it before it publishes");
            let (build, release) = {
                let (entered, release) = sm.publish_gate.arm();
                let mut builder = sm.get_snapshot_builder().await;
                let build = TypeConfig::spawn(async move { builder.build_snapshot().await });
                entered.await.unwrap();
                (build, release)
            };

            tracing::info!(workers, "--- install snapshot 20 while the build through 10 is held");
            {
                sm.install_snapshot(&meta_20, data_20.clone()).await.unwrap();

                let current = sm.get_current_snapshot().await.unwrap().unwrap();
                assert_eq!(meta_20, current.meta);
                assert_eq!(data_20, current.snapshot);
            }

            tracing::info!(workers, "--- release the build through 10: snapshot 20 stays selected");
            {
                release.send(()).unwrap();

                let built = build.await.unwrap().unwrap();
                assert_eq!(meta_10, built.meta);
                assert_eq!(data_10, built.snapshot);

                let current = sm.get_current_snapshot().await.unwrap().unwrap();
                assert_eq!(meta_20, current.meta);
                assert_eq!(data_20, current.snapshot);

                let applied = sm.applied_state().await.unwrap();
                assert_eq!(meta_20.last_log(), applied.last_applied.as_ref());
                assert_eq!(meta_20.last_membership(), applied.last_membership.as_ref());
                assert_eq!("at-20", sm.state_machine.lock().await.data["key"]);
            }
        });
    }
}

/// A build that publishes before an installation replaces an older selected snapshot, and a
/// newer installation then replaces the built one.
#[test]
fn test_build_snapshot_before_install() {
    TypeConfig::run(async {
        let mut sm = Arc::new(StateMachineStore::default());
        let (meta_10, data_10) = snapshot_at(10, "at-10");
        let (meta_20, data_20) = snapshot_at(20, "at-20");

        tracing::info!("--- install snapshot 10, then apply the logs through 15");
        {
            sm.install_snapshot(&meta_10, data_10).await.unwrap();

            let entries = (11..=15).map(|index| Ok::<_, io::Error>((blank_ent::<TypeConfig>(1, 0, index), None)));
            sm.apply(futures::stream::iter(entries)).await.unwrap();
        }

        tracing::info!("--- build through 15: it replaces snapshot 10");
        {
            let mut builder = sm.get_snapshot_builder().await;
            let built = builder.build_snapshot().await.unwrap();
            assert_eq!(Some(LogId::new(1, 15)), built.meta.last_log_id().cloned());

            let current = sm.get_current_snapshot().await.unwrap().unwrap();
            assert_eq!(built.meta, current.meta);
            assert_eq!(built.snapshot, current.snapshot);
        }

        tracing::info!("--- install snapshot 20: it replaces the snapshot built through 15");
        {
            sm.install_snapshot(&meta_20, data_20.clone()).await.unwrap();

            let current = sm.get_current_snapshot().await.unwrap().unwrap();
            assert_eq!(meta_20, current.meta);
            assert_eq!(data_20, current.snapshot);

            let applied = sm.applied_state().await.unwrap();
            assert_eq!(meta_20.last_log(), applied.last_applied.as_ref());
            assert_eq!(meta_20.last_membership(), applied.last_membership.as_ref());
            assert_eq!("at-20", sm.state_machine.lock().await.data["key"]);
        }
    });
}

/// Invalid membership or a mismatch between snapshot data and metadata fails with `InvalidData`
/// and keeps the installed state and the selected snapshot.
#[test]
fn test_invalid_snapshot_keeps_installed_snapshot() {
    TypeConfig::run(async {
        let mut sm = Arc::new(StateMachineStore::default());
        let (meta_10, data_10) = snapshot_at(10, "at-10");
        let (meta_20, data_20) = snapshot_at(20, "at-20");

        tracing::info!("--- install snapshot 10, which the failed installations must keep");
        {
            sm.install_snapshot(&meta_10, data_10.clone()).await.unwrap();
        }

        let mismatched = [
            (
                "applied through 21",
                SnapshotMeta::new(
                    Some(AtLogPositionOf::<TypeConfig, ()>::new(LogId::new(1, 21), ())),
                    meta_20.last_membership().cloned(),
                ),
            ),
            (
                "of another membership config",
                SnapshotMeta::new(
                    meta_20.last_log().cloned(),
                    Some(AtLogPositionOf::<TypeConfig, _>::new(
                        LogId::new(1, 1),
                        Membership::new_with_defaults(vec![btreeset! {1, 2, 3}], []),
                    )),
                ),
            ),
        ];

        for (desc, meta) in mismatched {
            tracing::info!("--- install data applied through 20 with metadata {}: it fails", desc);
            {
                let err = sm.install_snapshot(&meta, data_20.clone()).await.unwrap_err();
                assert_eq!(io::ErrorKind::InvalidData, err.kind(), "{desc}: {err}");

                let applied = sm.applied_state().await.unwrap();
                assert_eq!(meta_10.last_log(), applied.last_applied.as_ref());
                assert_eq!(meta_10.last_membership(), applied.last_membership.as_ref());
                assert_eq!("at-10", sm.state_machine.lock().await.data["key"]);

                let current = sm.get_current_snapshot().await.unwrap().unwrap();
                assert_eq!(meta_10, current.meta);
                assert_eq!(data_10, current.snapshot);
            }
        }

        tracing::info!("--- reject an incomplete membership position and keep snapshot 10 installed");
        {
            let wire: pb::StateMachineData = prost::Message::decode(data_20.as_slice()).unwrap();
            let membership = wire.last_membership.as_ref().unwrap();
            for (position, message) in [
                (
                    pb::MembershipAtLogPosition {
                        log_id: None,
                        ..membership.clone()
                    },
                    "snapshot membership has no log ID",
                ),
                (
                    pb::MembershipAtLogPosition {
                        membership: None,
                        ..membership.clone()
                    },
                    "snapshot membership has no configuration",
                ),
            ] {
                let mut invalid = wire.clone();
                invalid.last_membership = Some(position);
                let data = prost::Message::encode_to_vec(&invalid);
                let err = sm.install_snapshot(&meta_20, data).await.unwrap_err();
                assert_eq!(io::ErrorKind::InvalidData, err.kind());
                assert_eq!(message, err.to_string());

                let applied = sm.applied_state().await.unwrap();
                assert_eq!(meta_10.last_membership(), applied.last_membership.as_ref());
                assert_eq!(meta_10, sm.get_current_snapshot().await.unwrap().unwrap().meta);
            }
        }

        tracing::info!("--- snapshot 20 with no metadata for voter 2 must leave snapshot 10 installed");
        {
            let mut invalid: pb::StateMachineData = prost::Message::decode(data_20.as_slice()).unwrap();
            invalid.last_membership.as_mut().unwrap().membership = Some(pb::Membership {
                configs: vec![pb::NodeIdSet {
                    node_ids: btreemap! {2 => ()},
                }],
                nodes: btreemap! {},
            });
            let data = prost::Message::encode_to_vec(&invalid);
            let err = sm.install_snapshot(&meta_20, data).await.unwrap_err();
            assert_eq!(io::ErrorKind::InvalidData, err.kind());
            assert_eq!(
                2,
                err.get_ref().unwrap().downcast_ref::<NodeNotFound<u64>>().unwrap().node_id
            );
            let applied = sm.applied_state().await.unwrap();
            assert_eq!(meta_10.last_log(), applied.last_applied.as_ref());
            assert_eq!(meta_10.last_membership(), applied.last_membership.as_ref());
            assert_eq!("at-10", sm.state_machine.lock().await.data["key"]);

            let current = sm.get_current_snapshot().await.unwrap().unwrap();
            assert_eq!(meta_10, current.meta);
            assert_eq!(data_10, current.snapshot);
        }

        tracing::info!("--- install snapshot 20 with matching metadata: it replaces snapshot 10");
        {
            sm.install_snapshot(&meta_20, data_20.clone()).await.unwrap();

            let applied = sm.applied_state().await.unwrap();
            assert_eq!(meta_20.last_log(), applied.last_applied.as_ref());
            assert_eq!(meta_20.last_membership(), applied.last_membership.as_ref());

            let current = sm.get_current_snapshot().await.unwrap().unwrap();
            assert_eq!(meta_20, current.meta);
            assert_eq!(data_20, current.snapshot);
        }
    });
}
