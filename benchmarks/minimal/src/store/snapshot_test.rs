use std::collections::BTreeSet;

use futures::FutureExt;
use futures::stream;
use openraft::impls::Membership;
use openraft::testing::blank_ent;
use openraft::testing::log_id;

use super::*;

/// Encode a state that has applied the logs through `index`, and its snapshot metadata.
fn state_through(index: u64) -> anyhow::Result<(SnapshotMetaOf<TypeConfig>, Vec<u8>)> {
    let state = StateMachine {
        last_applied_log: Some(AtLogPositionOf::<TypeConfig, ()>::new(
            log_id::<TypeConfig>(1, 0, index),
            (),
        )),
        last_membership: Some(AtLogPositionOf::<TypeConfig, _>::new(
            log_id::<TypeConfig>(1, 0, 1),
            Membership::new_with_defaults(vec![BTreeSet::from([0])], []),
        )),
        applied_writes: index,
        ..StateMachine::default()
    };
    let meta = SnapshotMetaOf::<TypeConfig>::new(state.last_applied_log.clone(), state.last_membership.clone());
    Ok((meta, serde_json::to_vec(&state)?))
}

/// A build that publishes after a newer snapshot is installed keeps the installed snapshot
/// selected.
#[tokio::test]
async fn late_build_keeps_a_newer_installed_snapshot() -> anyhow::Result<()> {
    let mut machine = Arc::new(StateMachineStore::new());
    let (meta_10, data_10) = state_through(10)?;
    let (meta_20, data_20) = state_through(20)?;

    tracing::info!("install snapshot 10, the state that the held build captures");
    {
        machine.install_snapshot(&meta_10, SnapshotData::new(data_10.clone())).await?;
    }

    tracing::info!("capture state 10, then hold the build before it publishes");
    let (building, release) = {
        let mut builder = machine.get_snapshot_builder().await;
        let (release, gate) = tokio::sync::oneshot::channel();
        *machine.snapshot_publication_gate.lock().unwrap() = Some(gate);
        let mut building = Box::pin(async move { builder.build_snapshot().await });
        let polled = building.as_mut().now_or_never();
        assert!(polled.is_none());
        (building, release)
    };

    tracing::info!("install snapshot 20 while the build through 10 waits to publish");
    {
        machine.install_snapshot(&meta_20, SnapshotData::new(data_20.clone())).await?;
    }

    tracing::info!("release the build through 10: snapshot 20 stays selected");
    {
        release.send(()).unwrap();
        let built = building.await?;
        assert_eq!(meta_10, built.meta);
        assert_eq!(&data_10, built.snapshot.get_ref());

        let current = machine.get_current_snapshot().await?.unwrap();
        assert_eq!(meta_20, current.meta);
        assert_eq!(&data_20, current.snapshot.get_ref());

        let applied = machine.read().await;
        assert_eq!((meta_20.last_log_id().cloned(), 20), applied);
    }
    Ok(())
}

/// A build that publishes before an installation replaces an older selected snapshot, and a
/// newer installation then replaces the built one.
#[tokio::test]
async fn build_before_install_selects_the_built_then_the_installed_snapshot() -> anyhow::Result<()> {
    let mut machine = Arc::new(StateMachineStore::new());
    let (meta_10, data_10) = state_through(10)?;
    let (meta_20, data_20) = state_through(20)?;

    tracing::info!("install snapshot 10, then apply the logs through 15");
    {
        machine.install_snapshot(&meta_10, SnapshotData::new(data_10)).await?;
        let entries = (11..=15).map(|index| Ok((blank_ent::<TypeConfig>(1, 0, index), None)));
        machine.apply(stream::iter(entries)).await?;
    }

    tracing::info!("build through 15: it replaces snapshot 10");
    {
        let mut builder = machine.get_snapshot_builder().await;
        let built = builder.build_snapshot().await?;
        assert_eq!(Some(log_id::<TypeConfig>(1, 0, 15)), built.meta.last_log_id().cloned());

        let current = machine.get_current_snapshot().await?.unwrap();
        assert_eq!(built.meta, current.meta);
        assert_eq!(built.snapshot.get_ref(), current.snapshot.get_ref());
    }

    tracing::info!("install snapshot 20: it replaces the snapshot built through 15");
    {
        machine.install_snapshot(&meta_20, SnapshotData::new(data_20.clone())).await?;

        let current = machine.get_current_snapshot().await?.unwrap();
        assert_eq!(meta_20, current.meta);
        assert_eq!(&data_20, current.snapshot.get_ref());

        let applied = machine.read().await;
        assert_eq!((meta_20.last_log_id().cloned(), 20), applied);
    }
    Ok(())
}

/// An installation whose data and metadata disagree on the applied log ID or on the stored
/// membership fails, and keeps the installed state and the selected snapshot.
#[tokio::test]
async fn mismatched_metadata_keeps_the_installed_snapshot() -> anyhow::Result<()> {
    let mut machine = Arc::new(StateMachineStore::new());
    let (meta_10, data_10) = state_through(10)?;
    let (meta_20, data_20) = state_through(20)?;

    tracing::info!("install snapshot 10, which the failed installations must keep");
    {
        machine.install_snapshot(&meta_10, SnapshotData::new(data_10.clone())).await?;
    }

    tracing::info!("install data applied through 20 with metadata applied through 21: it fails");
    {
        let meta = SnapshotMetaOf::<TypeConfig>::new(
            Some(AtLogPositionOf::<TypeConfig, ()>::new(
                log_id::<TypeConfig>(1, 0, 21),
                (),
            )),
            meta_20.last_membership().cloned(),
        );
        let res = machine.install_snapshot(&meta, SnapshotData::new(data_20.clone())).await;
        let err = res.unwrap_err();
        assert_eq!(io::ErrorKind::InvalidData, err.kind(), "{err}");

        let applied = machine.applied_state().await?;
        assert_eq!(meta_10.last_log(), applied.last_applied.as_ref());
        assert_eq!(meta_10.last_membership(), applied.last_membership.as_ref());
        let current = machine.get_current_snapshot().await?.unwrap();
        assert_eq!(meta_10, current.meta);
        assert_eq!(&data_10, current.snapshot.get_ref());
        assert_eq!((meta_10.last_log_id().cloned(), 10), machine.read().await);
    }

    tracing::info!("install data applied through 20 with metadata of another membership config: it fails");
    {
        let mut membership = meta_20.last_membership().unwrap().clone();
        membership.payload = Membership::new_with_defaults(vec![BTreeSet::from([1, 2, 3])], []);
        let meta = SnapshotMetaOf::<TypeConfig>::new(meta_20.last_log().cloned(), Some(membership));
        let res = machine.install_snapshot(&meta, SnapshotData::new(data_20.clone())).await;
        let err = res.unwrap_err();
        assert_eq!(io::ErrorKind::InvalidData, err.kind(), "{err}");

        let applied = machine.applied_state().await?;
        assert_eq!(meta_10.last_log(), applied.last_applied.as_ref());
        assert_eq!(meta_10.last_membership(), applied.last_membership.as_ref());
        let current = machine.get_current_snapshot().await?.unwrap();
        assert_eq!(meta_10, current.meta);
        assert_eq!(&data_10, current.snapshot.get_ref());
        assert_eq!((meta_10.last_log_id().cloned(), 10), machine.read().await);
    }

    tracing::info!("install snapshot 20 with matching metadata: it replaces snapshot 10");
    {
        machine.install_snapshot(&meta_20, SnapshotData::new(data_20.clone())).await?;

        let current = machine.get_current_snapshot().await?.unwrap();
        assert_eq!(meta_20, current.meta);
        assert_eq!(&data_20, current.snapshot.get_ref());
        assert_eq!((meta_20.last_log_id().cloned(), 20), machine.read().await);
    }
    Ok(())
}
