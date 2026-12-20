//! Retain an upload until its replacement has installed a payload but has not polled it.

use futures_util::StreamExt;

use super::C;
use super::CapturedSession;
use super::Session;
use super::TEST_TIMEOUT;
use super::expect_cleared;
use super::expect_failed;
use super::spawn_replication;
use crate::async_runtime::MpscReceiver;
use crate::async_runtime::MpscSender;
use crate::async_runtime::WatchReceiver;
use crate::async_runtime::WatchSender;
use crate::engine::testing::log_id;
use crate::engine::testing::run_paused;
use crate::entry::RaftEntry;
use crate::log_id_range::LogIdRange;
use crate::progress::inflight_id::InflightId;
use crate::replication::replicate::Replicate;
use crate::type_config::TypeConfigExt;
use crate::type_config::alias::EntryOf;
use crate::type_config::alias::MpscReceiverOf;
use crate::type_config::alias::VoteOf;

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
    run_paused(async {
        let (sessions, mut captures) = C::mpsc(2);
        let (h, _channels) = spawn_replication(true, false, Session::Capture {
            sessions,
            fail_first_open: false,
        });
        let id = InflightId::new(1);

        tracing::info!(
            ?id,
            "--- send entries 18 and 19, acknowledge only 18, and end the response"
        );
        let mut retired_upload = {
            h.replicate_tx.send(Some(Replicate::new_logs_since(Some(log_id(1, 1, 17)), id))).unwrap();
            let mut session = capture(&mut captures).await;
            expect_entry(&mut session, 18).await;
            expect_entry(&mut session, 19).await;
            assert_eq!(2, *h.reads.borrow_watched());
            session.responses.send(Ok(Ok(Some(log_id(1, 1, 18))))).await.unwrap();
            drop(session.responses);
            session.upload
        };

        tracing::info!(
            ?id,
            "--- poll the retired upload after the same plan resumes from index 18"
        );
        {
            let mut resumed = capture(&mut captures).await;
            assert!(C::timeout(TEST_TIMEOUT, retired_upload.next()).await.unwrap().is_none());
            assert_eq!(2, *h.reads.borrow_watched());

            expect_entry(&mut resumed, 19).await;
            expect_entry(&mut resumed, 20).await;
            assert_eq!(4, *h.reads.borrow_watched());
        }
    });
}
