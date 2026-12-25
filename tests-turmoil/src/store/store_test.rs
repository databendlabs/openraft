use std::io;
use std::sync::Arc;
use std::time::Duration;

use openraft::EntryPayload;
use openraft::alias::AtLogPositionOf;
use openraft::storage::IOFlushed;
use openraft::storage::RaftLogReader;
use openraft::storage::RaftLogStorage;
use openraft::storage::RaftSnapshotBuilder;
use openraft::storage::RaftStateMachine;
use openraft::type_config::TypeConfigExt;
use openraft::vote::RaftLeaderId;

use super::LogStore;
use super::StateMachine;
use crate::storage_model::StorageModel;
use crate::typ::*;

fn async_flush(flush_delay_ms: u64) -> StorageModel {
    StorageModel {
        async_flush: true,
        flush_delay_ms: (flush_delay_ms, flush_delay_ms),
        flush_stall_chance: 0.0,
        flush_stall_ms: 0,
        callback_jitter_ms: 0,
        power_loss_chance: 1.0,
        apply_delay_ms: 0,
    }
}

fn log_id(index: u64) -> LogId {
    LogId::new(openraft::impls::leader_id_adv::LeaderId::new(1, 1), index)
}

fn blank(index: u64) -> Entry {
    Entry {
        log_id: log_id(index),
        timestamp: Default::default(),
        payload: EntryPayload::Blank,
    }
}

async fn last_index(store: &mut Arc<LogStore>) -> Option<u64> {
    store.get_log_state().await.unwrap().last_log_id.map(|id| id.index)
}

#[tokio::test]
async fn power_loss_drops_unflushed_appends() {
    let mut store = Arc::new(LogStore::new(async_flush(1_000), 0));
    let (tx, mut rx) = TypeConfig::oneshot();
    store.append([blank(1), blank(2)], IOFlushed::signal(tx)).await.unwrap();

    // Readable at once, not reported flushed.
    assert_eq!(last_index(&mut store).await, Some(2));
    assert!(rx.try_recv().is_err());

    store.crash(true);
    assert_eq!(last_index(&mut store).await, None);
}

#[tokio::test]
async fn process_crash_keeps_unflushed_appends() {
    let mut store = Arc::new(LogStore::new(async_flush(1_000), 0));
    store.append([blank(1), blank(2)], IOFlushed::noop()).await.unwrap();

    store.crash(false);
    assert_eq!(last_index(&mut store).await, Some(2));
}

#[tokio::test]
async fn saved_vote_is_durable_with_every_write_before_it() {
    let mut store = Arc::new(LogStore::new(async_flush(2), 0));
    store.append([blank(1), blank(2), blank(3)], IOFlushed::noop()).await.unwrap();
    store.truncate_after(Some(log_id(1))).await.unwrap();
    let vote = Vote::new_committed(2, 1);
    store.save_vote(&vote).await.unwrap();

    store.crash(true);
    assert_eq!(store.read_vote().await.unwrap(), Some(vote));
    assert_eq!(last_index(&mut store).await, Some(1));
}

#[tokio::test]
async fn lazy_writes_are_lost_with_unflushed_appends() {
    let mut store = Arc::new(LogStore::new(async_flush(2), 0));
    let (tx, rx) = TypeConfig::oneshot();
    store.append([blank(1), blank(2), blank(3)], IOFlushed::signal(tx)).await.unwrap();
    rx.await.unwrap().unwrap();

    // Neither needs a flush; a power loss before the next one undoes both.
    store.truncate_after(Some(log_id(1))).await.unwrap();
    store.save_committed(Some(log_id(1))).await.unwrap();
    store.crash(true);
    assert_eq!(last_index(&mut store).await, Some(3));
    assert_eq!(store.read_committed().await.unwrap(), None);

    // Flushed, they survive.
    store.truncate_after(Some(log_id(1))).await.unwrap();
    tokio::time::sleep(Duration::from_millis(20)).await;
    store.crash(true);
    assert_eq!(last_index(&mut store).await, Some(1));
}

#[tokio::test]
async fn truncate_and_purge_at_max_index() {
    let max = log_id(u64::MAX);
    let entries = [blank(2), blank(max.index)];
    for model in [StorageModel::baseline(), async_flush(1)] {
        let mut store = Arc::new(LogStore::new(model, 0));
        store.purge(log_id(1)).await.unwrap();
        store.append(entries.clone(), IOFlushed::noop()).await.unwrap();
        let vote = Vote::new_committed(2, 1);

        tracing::info!(index = max.index, mode = %store.model, "Check that truncate preserves the log and marker");
        {
            store.truncate_after(Some(max)).await.unwrap();
            store.save_vote(&vote).await.unwrap();
            let inner = store.inner.lock().unwrap();
            for disk in [&inner.live, &inner.durable] {
                assert_eq!(disk.log.values().cloned().collect::<Vec<_>>(), entries);
                assert_eq!(disk.last_purged, Some(log_id(1)));
            }
        }

        tracing::info!(index = max.index, mode = %store.model, "Check that purge empties the log and advances the marker");
        {
            store.purge(max).await.unwrap();
            store.save_vote(&vote).await.unwrap();
            let inner = store.inner.lock().unwrap();
            for disk in [&inner.live, &inner.durable] {
                assert!(disk.log.is_empty());
                assert_eq!(disk.last_purged, Some(max));
            }
        }
    }
}

#[tokio::test]
async fn immediate_flush_can_delay_its_callback() {
    let model = StorageModel {
        callback_jitter_ms: 20,
        ..StorageModel::baseline()
    };
    let mut store = Arc::new(LogStore::new(model, 0));
    let (tx, mut rx) = TypeConfig::oneshot();
    let appended = store.append([blank(1)], IOFlushed::signal(tx)).await;
    appended.unwrap();
    let pending = rx.try_recv();
    let error = pending.unwrap_err();
    assert_eq!(error, tokio::sync::oneshot::error::TryRecvError::Empty);
    store.crash(true);
    let last = last_index(&mut store).await;
    assert_eq!(last, Some(1));
    let notified = rx.await.unwrap();
    notified.unwrap();
}

#[tokio::test]
async fn baseline_model_writes_through() {
    let mut store = Arc::new(LogStore::new(StorageModel::baseline(), 0));
    let (tx, mut rx) = TypeConfig::oneshot();
    store.append([blank(1)], IOFlushed::signal(tx)).await.unwrap();
    assert!(rx.try_recv().is_ok(), "reported flushed before append returns");

    store.crash(true);
    assert_eq!(last_index(&mut store).await, Some(1));
}

#[tokio::test]
async fn install_snapshot_checks_metadata_before_replacing_state() {
    let model = StorageModel::baseline();
    let mut source = Arc::new(StateMachine::new(&model, 0));
    let mut target = Arc::new(StateMachine::new(&model, 0));
    let previous_data = target.get_data();
    let previous_snapshot = target.build_snapshot().await.unwrap();

    tracing::info!(index = 2, "Build a snapshot containing membership and a client write");
    let incoming = {
        let entries = [
            Entry {
                log_id: log_id(1),
                timestamp: Default::default(),
                payload: EntryPayload::Membership(majority_membership(vec![[1].into()], vec![])),
            },
            Entry {
                log_id: log_id(2),
                timestamp: Default::default(),
                payload: EntryPayload::Normal(Request {
                    client_id: "client".into(),
                    serial: 1,
                    key: "key".into(),
                    value: "value".into(),
                }),
            },
        ];
        source.apply(futures::stream::iter(entries.map(|entry| Ok((entry, None))))).await.unwrap();
        source.build_snapshot().await.unwrap()
    };

    tracing::info!(meta = ?incoming.meta, "Reject each metadata mismatch without replacing the selected state");
    {
        let wrong_log_id = SnapshotMeta::new(
            Some(AtLogPositionOf::<TypeConfig, ()>::new(log_id(3), ())),
            incoming.meta.last_membership().cloned(),
        );
        let wrong_membership = SnapshotMeta::new(
            incoming.meta.last_log().cloned(),
            Some(AtLogPositionOf::<TypeConfig, _>::new(
                log_id(1),
                majority_membership(vec![[2].into()], vec![]),
            )),
        );
        for meta in [wrong_log_id, wrong_membership] {
            let err = target.install_snapshot(&meta, incoming.snapshot.clone()).await.unwrap_err();
            assert_eq!(err.kind(), io::ErrorKind::InvalidData, "metadata: {meta:?}");
            assert_eq!(target.get_data(), previous_data);
            let saved = target.get_current_snapshot().await.unwrap().unwrap();
            assert_eq!(saved.meta, previous_snapshot.meta);
            assert_eq!(saved.snapshot.into_inner(), *previous_snapshot.snapshot.get_ref());
        }
    }

    tracing::info!(meta = ?incoming.meta, "Install and read back the unmodified snapshot");
    {
        target.install_snapshot(&incoming.meta, incoming.snapshot.clone()).await.unwrap();
        assert_eq!(target.get_data(), source.get_data());
        let saved = target.get_current_snapshot().await.unwrap().unwrap();
        assert_eq!(saved.meta, incoming.meta);
        assert_eq!(saved.snapshot.into_inner(), incoming.snapshot.into_inner());
    }
}

#[test]
#[should_panic(expected = "flush_delay_ms bounds must be ordered")]
fn reject_reversed_flush_delay() {
    let model = StorageModel {
        flush_delay_ms: (2, 1),
        ..StorageModel::baseline()
    };
    LogStore::new(model, 0);
}

#[test]
#[should_panic(expected = "flush_stall_chance must be within [0, 1]")]
fn reject_negative_stall_chance() {
    let model = StorageModel {
        flush_stall_chance: -0.1,
        ..StorageModel::baseline()
    };
    LogStore::new(model, 0);
}

#[test]
#[should_panic(expected = "power_loss_chance must be within [0, 1]")]
fn reject_nan_power_loss_chance() {
    let model = StorageModel {
        power_loss_chance: f64::NAN,
        ..StorageModel::baseline()
    };
    LogStore::new(model, 0);
}

#[test]
#[should_panic(expected = "power_loss_chance must be within [0, 1]")]
fn reject_power_loss_chance_above_one() {
    let model = StorageModel {
        power_loss_chance: 1.1,
        ..StorageModel::baseline()
    };
    LogStore::new(model, 0);
}

#[test]
#[should_panic(expected = "flush_stall_ms must cover flush_delay_ms")]
fn reject_stall_shorter_than_flush_delay() {
    let model = StorageModel {
        flush_stall_chance: 1.0,
        ..async_flush(2)
    };
    LogStore::new(model, 0);
}
