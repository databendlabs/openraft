//! Exercise when a stream resumes or must stop, and which upload can read its entries.

use std::sync::atomic::Ordering;

use futures_util::StreamExt;

use super::C;
use super::CapturedSession;
use super::Session;
use super::TEST_TIMEOUT;
use super::expect_cleared;
use super::expect_failed;
use super::spawn_replication;
use super::spawn_replication_with_config;
use crate::Config;
use crate::async_runtime::MpscReceiver;
use crate::async_runtime::MpscSender;
use crate::async_runtime::WatchReceiver;
use crate::async_runtime::WatchSender;
use crate::engine::testing::log_id;
use crate::engine::testing::run_paused;
use crate::errors::ReplicationClosed;
use crate::log_id_range::LogIdRange;
use crate::progress::inflight_id::InflightId;
use crate::raft_state::IOId;
use crate::replication::replicate::Replicate;
use crate::type_config::TypeConfigExt;
use crate::type_config::alias::EntryOf;
use crate::type_config::alias::MpscReceiverOf;
use crate::type_config::alias::VoteOf;
use crate::vote::raft_vote::RaftVoteExt;

async fn capture(captures: &mut MpscReceiverOf<C, CapturedSession>) -> CapturedSession {
    C::timeout(TEST_TIMEOUT, captures.recv()).await.unwrap().unwrap()
}

async fn expect_entry(session: &mut CapturedSession, index: u64) {
    let request = C::timeout(TEST_TIMEOUT, session.upload.next()).await.unwrap().unwrap();
    assert_eq!(VoteOf::<C>::new_committed(1, 1), request.vote);
    assert_eq!(Some(log_id(1, 1, index - 1)), request.prev_log_id);
    assert_eq!(vec![EntryOf::<C>::new_blank(log_id(1, 1, index))], request.entries);
    assert_eq!(None, request.leader_commit);
}

#[test]
fn retained_upload_cannot_read_a_replacement_plan() {
    for probe in [true, false] {
        run_paused(async move {
            let (sessions, mut captures) = C::mpsc(2);
            let (mut h, _channels) = spawn_replication(true, false, Session::Capture {
                sessions,
                fail_first_open: true,
            });
            let old = InflightId::new(1);
            let clear = InflightId::new(2);
            let new = InflightId::new(3);

            tracing::info!(
                ?old,
                ?clear,
                "--- retain the upload of a failed open and confirm its clear"
            );
            let mut retired = {
                h.replicate_tx.send(Some(Replicate::new_logs_since(Some(log_id(1, 1, 5)), old))).unwrap();
                let retired = capture(&mut captures).await;
                expect_failed(&mut h.notifications, old).await;
                h.replicate_tx.send(Some(Replicate::new_clear(clear))).unwrap();
                expect_cleared(&mut h.notifications, clear).await;
                retired
            };

            tracing::info!(
                ?new,
                probe,
                "--- install the replacement and poll the retired upload first"
            );
            {
                let prev = Some(log_id(1, 1, 18));
                let plan = if probe {
                    Replicate::new_probe(LogIdRange::new(prev, Some(log_id(1, 1, 19))), new)
                } else {
                    Replicate::new_logs_since(prev, new)
                };
                h.replicate_tx.send(Some(plan)).unwrap();
                let mut replacement = capture(&mut captures).await;
                assert!(C::timeout(TEST_TIMEOUT, retired.upload.next()).await.unwrap().is_none());
                assert_eq!(0, *h.reads.borrow_watched());

                expect_entry(&mut replacement, 19).await;
                if probe {
                    assert!(C::timeout(TEST_TIMEOUT, replacement.upload.next()).await.unwrap().is_none());
                } else {
                    expect_entry(&mut replacement, 20).await;
                }
                assert_eq!(if probe { 1 } else { 2 }, *h.reads.borrow_watched());
            }
        });
    }
}

#[test]
fn retained_upload_cannot_advance_a_resumed_plan() {
    // Matching initially ends at index 5. The first case models a target whose log reverted.
    for acked in [3, 18] {
        run_paused(async move {
            let (sessions, mut captures) = C::mpsc(2);
            let config = Config {
                backoff: Some("5s ...5s".to_string()),
                ..Default::default()
            };
            let session = Session::Capture {
                sessions,
                fail_first_open: false,
            };
            let (h, _channels) = spawn_replication_with_config(true, false, session, config);
            let id = InflightId::new(1);

            tracing::info!(
                ?id,
                acked,
                "--- acknowledge the first of two entries and end the response"
            );
            let mut retired_upload = {
                h.replicate_tx.send(Some(Replicate::new_logs_since(Some(log_id(1, 1, acked - 1)), id))).unwrap();
                let mut session = capture(&mut captures).await;
                expect_entry(&mut session, acked).await;
                expect_entry(&mut session, acked + 1).await;
                assert_eq!(2, *h.reads.borrow_watched());
                session.responses.send(Ok(Ok(Some(log_id(1, 1, acked))))).await.unwrap();
                drop(session.responses);
                session.upload
            };

            tracing::info!(
                ?id,
                acked,
                "--- progress allows an immediate resume; the retired upload cannot read it"
            );
            {
                let mut resumed = capture(&mut captures).await;
                assert!(C::timeout(TEST_TIMEOUT, retired_upload.next()).await.unwrap().is_none());
                assert_eq!(2, *h.reads.borrow_watched());

                expect_entry(&mut resumed, acked + 1).await;
                expect_entry(&mut resumed, acked + 2).await;
                assert_eq!(4, *h.reads.borrow_watched());
            }
        });
    }
}

#[test]
fn superseded_leader_does_not_reopen_a_stream() {
    run_paused(async {
        let (sessions, mut captures) = C::mpsc(2);
        let (h, _channels) = spawn_replication(true, false, Session::Capture {
            sessions,
            fail_first_open: false,
        });

        tracing::info!(term = 1, "--- open a stream with an unfinished plan");
        let session = {
            let plan = Replicate::new_logs_since(Some(log_id(1, 1, 5)), InflightId::new(1));
            h.replicate_tx.send(Some(plan)).unwrap();
            capture(&mut captures).await
        };

        tracing::info!(term = 2, "--- accept a new leader before the old stream ends");
        {
            let vote = VoteOf::<C>::new_committed(2, 2).to_committed();
            h.io_tx.send(IOId::new_log_io(vote, Some(log_id(2, 2, 21)))).unwrap();
            drop(session);
            let closed = C::timeout(TEST_TIMEOUT, h.join).await.unwrap().unwrap();
            assert_eq!(Err(ReplicationClosed::new("Leader changed")), closed);
            assert_eq!(1, *h.opened.borrow_watched());
        }
    });
}

#[test]
fn log_read_error_ends_replication() {
    run_paused(async {
        let (h, _channels) = spawn_replication(true, true, Session::Answer);

        tracing::info!(index = 6, "--- a log read fails while the transport polls the upload");
        {
            h.fail_reads.store(true, Ordering::Relaxed);
            let plan = Replicate::new_logs_since(Some(log_id(1, 1, 5)), InflightId::new(1));
            h.replicate_tx.send(Some(plan)).unwrap();
            let closed = C::timeout(TEST_TIMEOUT, h.join).await.unwrap().unwrap();
            assert_eq!(Err(ReplicationClosed::new("storage error")), closed);
            assert_eq!(1, *h.reads.borrow_watched());
            assert_eq!(1, *h.opened.borrow_watched());
        }
    });
}
