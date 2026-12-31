//! A target's answer to a log stream reaches RaftCore as one notification: the progress, which
//! carries the send time of the answered request for RaftCore to advance the leader clock with.

use futures_util::StreamExt;

use super::C;
use super::CapturedSession;
use super::Harness;
use super::Session;
use super::TEST_TIMEOUT;
use super::spawn_replication;
use super::spawn_replication_with_config;
use crate::Config;
use crate::async_runtime::MpscReceiver;
use crate::async_runtime::MpscSender;
use crate::async_runtime::WatchSender;
use crate::core::notification::Notification;
use crate::engine::testing::log_id;
use crate::engine::testing::run_paused;
use crate::log_id_range::LogIdRange;
use crate::progress::inflight_id::InflightId;
use crate::progress::stream_id::StreamId;
use crate::raft::AppendError;
use crate::raft::AppendResult;
use crate::replication::replicate::Replicate;
use crate::replication::response::ReplicationResult;
use crate::type_config::TypeConfigExt;
use crate::type_config::alias::InstantOf;
use crate::type_config::alias::MpscReceiverOf;

/// Publish the plan `id` from index 18, take the request of entry 18, answer it with `answer`, and
/// return the session, which keeps the response stream open, and the time before the plan.
async fn answer_entry_18(
    h: &Harness,
    captures: &mut MpscReceiverOf<C, CapturedSession>,
    id: InflightId,
    answer: AppendResult<C>,
) -> (CapturedSession, InstantOf<C>) {
    let before = C::now();
    h.replicate_tx.send(Some(Replicate::new_logs_since(Some(log_id(1, 1, 17)), id))).unwrap();
    let mut session = C::timeout(TEST_TIMEOUT, captures.recv()).await.unwrap().unwrap();
    let request = C::timeout(TEST_TIMEOUT, session.upload.next()).await.unwrap().unwrap();
    assert_eq!(Some(log_id(1, 1, 17)), request.prev_log_id);
    session.responses.send(Ok(answer)).await.unwrap();
    (session, before)
}

/// Check that the next notification is the only one for the answer: the progress `result` of the
/// plan `id`, with a send time of round 0 between `before` and now.
async fn expect_one_progress(h: &mut Harness, id: InflightId, result: ReplicationResult<C>, before: InstantOf<C>) {
    let notification = C::timeout(TEST_TIMEOUT, h.notifications.recv()).await.unwrap().unwrap();
    let Notification::ReplicationProgress {
        progress,
        inflight_id,
        sending_time,
        ..
    } = notification
    else {
        panic!("expect the progress first, with no HeartbeatProgress before it, got: {notification}");
    };
    assert_eq!(Some(id), inflight_id);
    assert_eq!(Ok(result), progress.result);

    let Some(sending_time) = sending_time else {
        panic!("expect the send time of the answered request with the progress");
    };
    assert!(before <= sending_time.time && sending_time.time <= C::now());
    assert_eq!(0, sending_time.heartbeat_round);

    let more = h.notifications.try_recv();
    assert!(more.is_err(), "expect no other notification for the answer");
}

#[test]
fn an_acknowledgement_carries_its_send_time_in_the_progress() {
    run_paused(async {
        let (sessions, mut captures) = C::mpsc(1);
        let (mut h, _channels) = spawn_replication(true, false, Session::Capture {
            sessions,
            fail_first_open: false,
        });
        let id = InflightId::new(1);

        tracing::info!(?id, "--- node 2 acknowledges entry 18");
        let (_session, before) = answer_entry_18(&h, &mut captures, id, Ok(Some(log_id(1, 1, 18)))).await;

        tracing::info!("--- RaftCore gets one progress through 18, with the request's send time");
        {
            let acked = ReplicationResult(Ok(Some(log_id(1, 1, 18))));
            expect_one_progress(&mut h, id, acked, before).await;
        }
    });
}

#[test]
fn a_conflict_carries_its_send_time_in_the_progress() {
    run_paused(async {
        let (sessions, mut captures) = C::mpsc(1);
        let (mut h, _channels) = spawn_replication(true, false, Session::Capture {
            sessions,
            fail_first_open: false,
        });
        let id = InflightId::new(1);

        tracing::info!(?id, "--- node 2 lacks entry 17, the prev_log_id of entry 18");
        let conflict = AppendError::Conflict {
            log_id: log_id(1, 1, 17),
            hint: None,
        };
        let (_session, before) = answer_entry_18(&h, &mut captures, id, Err(conflict)).await;

        tracing::info!("--- RaftCore gets one progress with the conflict at 17, with the request's send time");
        {
            let conflicted = ReplicationResult(Err(log_id(1, 1, 17)));
            expect_one_progress(&mut h, id, conflicted, before).await;
        }
    });
}

#[test]
fn empty_acknowledgement_reports_progress_only_for_a_plan() {
    run_paused(async {
        let (sessions, mut captures) = C::mpsc(2);
        let config = Config {
            backoff: Some("5s ...5s".to_string()),
            ..Default::default()
        };
        let session = Session::Capture {
            sessions,
            fail_first_open: false,
        };
        let (mut h, _channels) = spawn_replication_with_config(true, false, session, config);
        let id = InflightId::new(1);

        tracing::info!(
            ?id,
            "--- the target confirms no log: finish the plan with a progress notification"
        );
        {
            let before = C::now();
            let probe = Replicate::new_probe(LogIdRange::new(None, None), id);
            h.replicate_tx.send(Some(probe)).unwrap();
            let mut session = C::timeout(TEST_TIMEOUT, captures.recv()).await.unwrap().unwrap();
            let request = C::timeout(TEST_TIMEOUT, session.upload.next()).await.unwrap().unwrap();
            assert_eq!(None, request.prev_log_id);
            assert!(request.entries.is_empty());
            assert!(C::timeout(TEST_TIMEOUT, session.upload.next()).await.unwrap().is_none());
            session.responses.send(Ok(Ok(None))).await.unwrap();
            expect_one_progress(&mut h, id, ReplicationResult(Ok(None)), before).await;
        }

        tracing::info!("--- a fully answered stream needs no backoff; a bare commit update reports only a heartbeat");
        {
            let commit = Some(log_id(1, 1, 1));
            h.committed_tx.send(commit).unwrap();
            let mut session = C::timeout(TEST_TIMEOUT, captures.recv()).await.unwrap().unwrap();
            let sent_at = C::now();
            let request = C::timeout(TEST_TIMEOUT, session.upload.next()).await.unwrap().unwrap();
            assert_eq!(None, request.prev_log_id);
            assert_eq!(commit, request.leader_commit);
            assert!(request.entries.is_empty());
            session.responses.send(Ok(Ok(None))).await.unwrap();

            let notification = C::timeout(TEST_TIMEOUT, h.notifications.recv()).await.unwrap().unwrap();
            let Notification::HeartbeatProgress {
                stream_id,
                target,
                sending_time,
            } = notification
            else {
                panic!("expected only a heartbeat for the commit update, got: {notification}");
            };
            assert_eq!(StreamId::new(1), stream_id);
            assert_eq!(2, target);
            assert_eq!(sent_at, sending_time.time);
            assert_eq!(0, sending_time.heartbeat_round);
            assert!(h.notifications.try_recv().is_err());
        }
    });
}
