use std::collections::BTreeMap;
use std::io;

use futures::stream;
use openraft::Membership;
use openraft::RaftSnapshotBuilder;
use openraft::alias::AtLogPositionOf;
use openraft::alias::EntryOf;
use openraft::testing::log_id;
use openraft::type_config::TypeConfigExt;
use tempfile::TempDir;
use types_kv::Request;
use types_kv::VersionedValue;

use super::*;
use crate::TypeConfig;

fn new_state_machine() -> (TempDir, FjallStateMachine<TypeConfig>) {
    let temp_dir = TempDir::new().unwrap();
    let state_machine = FjallStateMachine::<TypeConfig>::open(temp_dir.path()).unwrap();
    (temp_dir, state_machine)
}

/// Apply `(index, request)` pairs as normal entries in one `apply()` call.
async fn apply<const N: usize>(state_machine: &mut FjallStateMachine<TypeConfig>, requests: [(u64, Request); N]) {
    let entries = requests.map(|(index, request)| {
        let entry = EntryOf::<TypeConfig>::new_normal(log_id::<TypeConfig>(1, 1, index), request);
        Ok::<EntryResponder<TypeConfig>, io::Error>((entry, None))
    });
    state_machine.apply(stream::iter(entries)).await.unwrap();
}

async fn build_snapshot(state_machine: &mut FjallStateMachine<TypeConfig>) -> SnapshotOf<TypeConfig, Cursor<Vec<u8>>> {
    state_machine.try_create_snapshot_builder(true).await.unwrap().build_snapshot().await.unwrap()
}

fn versioned(value: &str, version: u64) -> VersionedValue {
    VersionedValue {
        value: value.to_string(),
        version,
    }
}

#[test]
fn cas_sees_earlier_write_in_same_batch() {
    TypeConfig::run(async {
        let (_temp_dir, mut state_machine) = new_state_machine();
        apply(&mut state_machine, [(1, Request::set("key", "A"))]).await;

        // Both entries expect version 1, the index of the `Set`; only the first one succeeds.
        apply(&mut state_machine, [
            (2, Request::compare_and_set("key", 1, "B")),
            (3, Request::compare_and_set("key", 1, "C")),
        ])
        .await;

        assert_eq!(Some(versioned("B", 2)), state_machine.get("key").unwrap());
        assert_eq!(None, state_machine.get("missing").unwrap());

        let last_applied = state_machine.applied_state().await.unwrap().last_applied;
        assert_eq!(
            Some(log_id::<TypeConfig>(1, 1, 3)),
            last_applied.map(|entry| entry.log_id)
        );
    });
}

#[test]
fn builder_captures_state_at_creation() {
    TypeConfig::run(async {
        let (_temp_dir, mut state_machine) = new_state_machine();
        apply(&mut state_machine, [(1, Request::set("key", "old"))]).await;

        let mut builder = state_machine.try_create_snapshot_builder(true).await.unwrap();
        apply(&mut state_machine, [(2, Request::set("key", "new"))]).await;
        let snapshot = builder.build_snapshot().await.unwrap();

        assert_eq!(
            Some(log_id::<TypeConfig>(1, 1, 1)),
            snapshot.meta.last_log_id().cloned()
        );
        let data: BTreeMap<String, VersionedValue> = deserialize(snapshot.snapshot.get_ref()).unwrap();
        assert_eq!(BTreeMap::from([("key".to_string(), versioned("old", 1))]), data);

        let current = state_machine.get_current_snapshot().await.unwrap().unwrap();
        assert_eq!(snapshot.meta, current.meta);
        assert_eq!(snapshot.snapshot.get_ref(), current.snapshot.get_ref());
    });
}

#[test]
fn install_replaces_all_data() {
    TypeConfig::run(async {
        let (_leader_dir, mut leader) = new_state_machine();
        apply(&mut leader, [(1, Request::set("a", "1")), (2, Request::set("b", "2"))]).await;
        let snapshot = build_snapshot(&mut leader).await;

        let (_follower_dir, mut follower) = new_state_machine();
        apply(&mut follower, [
            (1, Request::set("b", "stale")),
            (2, Request::set("c", "stale")),
        ])
        .await;
        follower.install_snapshot(&snapshot.meta, snapshot.snapshot).await.unwrap();

        assert_eq!(Some(versioned("1", 1)), follower.get("a").unwrap());
        assert_eq!(Some(versioned("2", 2)), follower.get("b").unwrap());
        assert_eq!(None, follower.get("c").unwrap());

        let applied = follower.applied_state().await.unwrap();
        assert_eq!(snapshot.meta.last_log(), applied.last_applied.as_ref());
    });
}

#[test]
fn built_snapshot_does_not_replace_newer_installed_one() {
    TypeConfig::run(async {
        let (_leader_dir, mut leader) = new_state_machine();
        apply(&mut leader, [
            (1, Request::set("key", "A")),
            (2, Request::set("key", "B")),
        ])
        .await;
        let installed = build_snapshot(&mut leader).await;

        // A snapshot from the leader is installed while an older one is being built.
        let (_temp_dir, mut state_machine) = new_state_machine();
        apply(&mut state_machine, [(1, Request::set("key", "A"))]).await;
        let mut builder = state_machine.try_create_snapshot_builder(true).await.unwrap();
        state_machine.install_snapshot(&installed.meta, installed.snapshot).await.unwrap();

        let built = builder.build_snapshot().await.unwrap();
        assert_eq!(Some(log_id::<TypeConfig>(1, 1, 1)), built.meta.last_log_id().cloned());
        let data: BTreeMap<String, VersionedValue> = deserialize(built.snapshot.get_ref()).unwrap();
        assert_eq!(BTreeMap::from([("key".to_string(), versioned("A", 1))]), data);

        let current = state_machine.get_current_snapshot().await.unwrap().unwrap();
        assert_eq!(installed.meta, current.meta);
        let data: BTreeMap<String, VersionedValue> = deserialize(current.snapshot.get_ref()).unwrap();
        assert_eq!(BTreeMap::from([("key".to_string(), versioned("B", 2))]), data);
    });
}

#[test]
fn reopen_restores_applied_timestamps_past_an_older_snapshot() {
    openraft::declare_raft_types!(Timestamped: D = Request, R = types_kv::Response, Timestamp = u64);
    Timestamped::run(async {
        let temp_dir = TempDir::new().unwrap();
        let membership = Membership::new_with_defaults(vec![[1].into()], []);
        let log = |index| log_id::<Timestamped>(1, 1, index);
        let mut state_machine = FjallStateMachine::<Timestamped>::open(temp_dir.path()).unwrap();

        tracing::info!(index = 1, "Capture a snapshot before the newer applied watermark");
        let snapshot_meta = {
            let mut entry = EntryOf::<Timestamped>::new_normal(log(1), Request::set("key", "A"));
            entry.timestamp = 10;
            state_machine.apply(stream::iter([Ok((entry, None))])).await.unwrap();
            let mut builder = state_machine.try_create_snapshot_builder(true).await.unwrap();
            let snapshot = builder.build_snapshot().await.unwrap();
            assert_eq!(Some(&10), snapshot.meta.last_timestamp());
            snapshot.meta
        };

        tracing::info!(
            index = 4,
            "Persist a membership, a later stamped entry, and an unstamped tail"
        );
        {
            let mut config = EntryOf::<Timestamped>::new_membership(log(2), membership.clone());
            config.timestamp = 20;
            let mut entry = EntryOf::<Timestamped>::new_blank(log(3));
            entry.timestamp = 30;
            state_machine.apply(stream::iter([Ok((config, None)), Ok((entry, None))])).await.unwrap();

            let tail = EntryOf::<Timestamped>::new_normal(log(4), Request::set("key", "B"));
            state_machine.apply(stream::iter([Ok((tail, None))])).await.unwrap();
            drop(state_machine);
        }

        tracing::info!(index = 4, "Reopen with both timestamps and the older snapshot intact");
        let latest = {
            let mut reopened = FjallStateMachine::<Timestamped>::open(temp_dir.path()).unwrap();
            assert_eq!(Some(versioned("B", 4)), reopened.get("key").unwrap());
            let applied = reopened.applied_state().await.unwrap();
            assert_eq!(
                Some(AtLogPositionOf::<Timestamped, ()> {
                    log_id: log(4),
                    payload: (),
                    timestamp: 30
                }),
                applied.last_applied
            );
            assert_eq!(
                Some(AtLogPositionOf::<Timestamped, _> {
                    log_id: log(2),
                    payload: membership,
                    timestamp: 20
                }),
                applied.last_membership
            );

            let current = reopened.get_current_snapshot().await.unwrap().unwrap();
            assert_eq!(snapshot_meta, current.meta);
            let data: BTreeMap<String, VersionedValue> = deserialize(current.snapshot.get_ref()).unwrap();
            assert_eq!(BTreeMap::from([("key".to_string(), versioned("A", 1))]), data);

            let latest = reopened.get_snapshot_builder().await.build_snapshot().await.unwrap();
            assert_eq!(applied.last_applied.as_ref(), latest.meta.last_log());
            assert_eq!(applied.last_membership.as_ref(), latest.meta.last_membership());
            latest
        };

        tracing::info!(
            index = 4,
            "Install the newer snapshot and rebuild it after reopening the target"
        );
        {
            let target_dir = TempDir::new().unwrap();
            let mut target = FjallStateMachine::<Timestamped>::open(target_dir.path()).unwrap();
            target.install_snapshot(&latest.meta, latest.snapshot).await.unwrap();
            drop(target);

            let mut target = FjallStateMachine::<Timestamped>::open(target_dir.path()).unwrap();
            let rebuilt = target.get_snapshot_builder().await.build_snapshot().await.unwrap();
            assert_eq!(latest.meta, rebuilt.meta);
            assert_eq!(Some(versioned("B", 4)), target.get("key").unwrap());
        }
    });
}
