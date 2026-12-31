//! Exercise retry timing: at stream setup, before the transport polls any input, after a session
//! whose answers confirm no log beyond the matching point the task knew, and after a response
//! stream that ends before its request stream.

use std::time::Duration;

use futures_util::FutureExt;
use futures_util::StreamExt;
use rt::MpscReceiver;
use rt::MpscSender;
use rt::WatchReceiver;
use rt::WatchSender;
use tokio::time::Instant;

use super::C;
use super::CapturedSession;
use super::Harness;
use super::Session;
use super::expect_cleared;
use super::expect_failed;
use super::spawn_replication;
use super::spawn_replication_with_config;
use crate::Config;
use crate::core::notification::Notification;
use crate::engine::testing::log_id;
use crate::errors::RPCError;
use crate::errors::Unreachable;
use crate::log_id_range::LogIdRange;
use crate::progress::inflight_id::InflightId;
use crate::progress::stream_id::StreamId;
use crate::replication::EXHAUSTED_BACKOFF_DELAY;
use crate::replication::replicate::Replicate;
use crate::replication::replication_handle::ReplicationHandle;
use crate::replication::response::ReplicationResult;
use crate::type_config::TypeConfigExt;
use crate::type_config::alias::MpscReceiverOf;

const TIMER_SLACK: Duration = Duration::from_millis(10);

fn run_paused(body: impl Future<Output = ()>) {
    let runtime = tokio::runtime::Builder::new_current_thread().enable_time().start_paused(true).build().unwrap();
    // `C::spawn()` uses spawn_local with `single-threaded`.
    let local = tokio::task::LocalSet::new();
    local.block_on(&runtime, async {
        tokio::time::timeout(Duration::from_secs(10), body).await.expect("test hung")
    });
}

async fn clear_failed_plan(h: &mut Harness, attempt: u64) {
    let clear = InflightId::new(2 * attempt);
    h.replicate_tx.send(Some(Replicate::new_clear(clear))).unwrap();
    expect_cleared(&mut h.notifications, clear).await;
}

fn publish_plan(h: &Harness, attempt: u64) -> InflightId {
    let plan = InflightId::new(2 * attempt - 1);
    // The fixture returns one entry per read, so the sequential adapter sends two requests.
    h.replicate_tx.send(Some(Replicate::new_logs_since(Some(log_id(1, 1, 18)), plan))).unwrap();
    plan
}

/// Wait for the report that the target acknowledged the plan `inflight_id` through `index`.
async fn expect_acked(notifications: &mut MpscReceiverOf<C, Notification<C>>, inflight_id: InflightId, index: u64) {
    let notification = C::timeout(TIMER_SLACK, notifications.recv()).await.unwrap().unwrap();

    let acked = match &notification {
        Notification::ReplicationProgress {
            progress,
            inflight_id: id,
            ..
        } => {
            let matching = match &progress.result {
                Ok(ReplicationResult(Ok(matching))) => *matching,
                _ => None,
            };
            *id == Some(inflight_id) && matching == Some(log_id(1, 1, index))
        }
        _ => false,
    };
    assert!(
        acked,
        "expect plan {} acknowledged through index {}, got: {}",
        inflight_id, index, notification
    );
}

#[test]
fn failed_stream_setup_backs_off_before_retrying() {
    let custom_delay = Duration::from_millis(100);
    let config_delay = Duration::from_millis(150);
    for (backoff, delays) in [
        (Some(vec![custom_delay]), [custom_delay, EXHAUSTED_BACKOFF_DELAY]),
        (None, [config_delay, config_delay]),
    ] {
        run_paused(async move {
            let config = Config {
                backoff: Some("150ms ...150ms".to_string()),
                ..Default::default()
            };
            let session = Session::SetupThenSequential {
                failures: 2,
                backoff,
                accept_entries: true,
            };
            let (mut h, _channels) = spawn_replication_with_config(true, false, session, config);

            tracing::info!(?delays, "--- fail the initial setup before the transport polls input");
            {
                let start = Instant::now();
                let plan = publish_plan(&h, 1);
                expect_failed(&mut h.notifications, plan).await;
                assert!(start.elapsed() < TIMER_SLACK, "the initial setup is not delayed");
                assert_eq!(*h.reads.borrow_watched(), 0);
            }

            for (retry, delay) in (2..).zip(delays) {
                tracing::info!(
                    retry,
                    ?delay,
                    "--- clear the failed plan and wait for the retry to open"
                );
                {
                    clear_failed_plan(&mut h, retry - 1).await;
                    assert_eq!(*h.opened.borrow_watched(), retry - 1, "clearing does not open a stream");

                    let start = Instant::now();
                    let plan = publish_plan(&h, retry);
                    C::timeout(delay + TIMER_SLACK, h.opened.wait_until_ge(&retry)).await.unwrap().unwrap();
                    assert!(start.elapsed() >= delay, "setup retried before its selected delay");
                    if retry == 2 {
                        expect_failed(&mut h.notifications, plan).await;
                        assert_eq!(*h.reads.borrow_watched(), 0);
                    }
                }
            }

            tracing::info!(
                "--- the sequential adapter sends immediately, and success clears backoff for the next request"
            );
            {
                C::timeout(TIMER_SLACK, h.pulled.wait_until_ge(&2)).await.unwrap().unwrap();
            }

            tracing::info!("--- success also clears the rank, so the next stream opens without a delay");
            {
                publish_plan(&h, 4);
                C::timeout(TIMER_SLACK, h.opened.wait_until_ge(&4)).await.unwrap().unwrap();
            }
        });
    }
}

#[test]
fn stream_setup_backoff_can_be_reset_or_canceled() {
    for reset in [true, false] {
        run_paused(async move {
            let session = Session::SetupThenSequential {
                failures: 1,
                backoff: Some(vec![Duration::from_secs(5)]),
                accept_entries: true,
            };
            let (mut h, _channels) = spawn_replication(true, false, session);

            tracing::info!(reset, "--- fail setup and publish a new plan, which waits in backoff");
            {
                let plan = publish_plan(&h, 1);
                expect_failed(&mut h.notifications, plan).await;
                clear_failed_plan(&mut h, 1).await;
                publish_plan(&h, 2);
                let opened = C::timeout(Duration::from_millis(100), h.opened.wait_until_ge(&2)).await;
                assert!(opened.is_err(), "retry must still be waiting in setup backoff");
            }

            tracing::info!(reset, "--- interrupt the wait without letting the delay elapse");
            {
                if reset {
                    let handle = ReplicationHandle::<C>::new(
                        StreamId::new(1),
                        (),
                        h.replicate_tx.clone(),
                        h.cancel_tx.clone(),
                        h.backoff_reset_tx.clone(),
                    );
                    handle.reset_backoff();
                    C::timeout(TIMER_SLACK, h.pulled.wait_until_ge(&2)).await.unwrap().unwrap();
                    assert_eq!(*h.opened.borrow_watched(), 2);
                } else {
                    drop(h.cancel_tx);
                    let closed = C::timeout(TIMER_SLACK, h.join).await.unwrap().unwrap();
                    assert!(closed.is_err());
                    assert_eq!(*h.opened.borrow_watched(), 1, "no stream opens after cancellation");
                    assert_eq!(*h.reads.borrow_watched(), 0);
                }
            }
        });
    }
}

/// Regression test for #2558: on a pipelined stream opened while backoff is active, the transport
/// polls request 2 before request 1's response arrives. Request 2 waits behind backoff, then
/// wakes immediately once request 1's success clears backoff instead of sleeping the full
/// interval.
#[test]
fn pipelined_request_wakes_when_first_response_clears_backoff() {
    run_paused(async {
        let (sessions, mut captures) = C::mpsc(2);
        let config = Config {
            backoff: Some("200ms 60s ...60s".to_string()),
            ..Default::default()
        };
        let session = Session::Capture {
            sessions,
            fail_first_open: true,
        };
        let (mut h, _channels) = spawn_replication_with_config(true, false, session, config);

        tracing::info!("--- fail the first stream open to enable backoff (200ms, then 60s)");
        {
            let plan = publish_plan(&h, 1);
            // Drain the captured session of the failed open.
            let _failed = C::timeout(TIMER_SLACK, captures.recv()).await.unwrap().unwrap();
            expect_failed(&mut h.notifications, plan).await;
            clear_failed_plan(&mut h, 1).await;
        }

        tracing::info!("--- second attempt opens after the 200ms setup delay and yields request 1 at once");
        let CapturedSession {
            mut upload, responses, ..
        } = {
            let start = Instant::now();
            publish_plan(&h, 2);
            let captured =
                C::timeout(Duration::from_millis(200) + TIMER_SLACK, captures.recv()).await.unwrap().unwrap();
            assert!(start.elapsed() >= Duration::from_millis(200));
            captured
        };

        let req1 = C::timeout(TIMER_SLACK, upload.next()).await.unwrap().unwrap();
        assert_eq!(Some(log_id(1, 1, 18)), req1.prev_log_id);

        tracing::info!("--- transport polls request 2 while request 1 is in flight: it waits in backoff");
        let mut req2_fut = std::pin::pin!(upload.next());
        let pending = C::timeout(Duration::from_millis(50), req2_fut.as_mut()).await;
        assert!(pending.is_err(), "request 2 should wait while backoff is still active");

        tracing::info!("--- request 1 succeeds: request 2 wakes immediately instead of waiting 60s");
        {
            let start = Instant::now();
            responses.send(Ok(Ok(Some(log_id(1, 1, 19))))).await.unwrap();
            let req2 = C::timeout(TIMER_SLACK, req2_fut).await.unwrap().unwrap();
            assert_eq!(Some(log_id(1, 1, 19)), req2.prev_log_id);
            assert!(start.elapsed() < TIMER_SLACK);
        }
    });
}

/// If request 1 fails while a pipelined request 2 is waiting in backoff, canceling the session
/// must not skip the next delay in the backoff series.
#[test]
fn failed_pipelined_session_does_not_skip_backoff_step() {
    run_paused(async {
        let (sessions, mut captures) = C::mpsc(4);
        let config = Config {
            backoff: Some("200ms 400ms 800ms ...800ms".to_string()),
            ..Default::default()
        };
        let session = Session::Capture {
            sessions,
            fail_first_open: true,
        };
        let (mut h, _channels) = spawn_replication_with_config(true, false, session, config);

        tracing::info!("--- fail the first open to enable backoff (200ms, 400ms, 800ms)");
        {
            let plan = publish_plan(&h, 1);
            let _failed = C::timeout(TIMER_SLACK, captures.recv()).await.unwrap().unwrap();
            expect_failed(&mut h.notifications, plan).await;
            clear_failed_plan(&mut h, 1).await;
        }

        tracing::info!("--- second open waits 200ms, sends request 1, and parks request 2 in backoff");
        {
            let plan = publish_plan(&h, 2);
            let CapturedSession {
                mut upload, responses, ..
            } = C::timeout(Duration::from_millis(200) + TIMER_SLACK, captures.recv()).await.unwrap().unwrap();
            let _req1 = C::timeout(TIMER_SLACK, upload.next()).await.unwrap().unwrap();

            let mut req2_fut = std::pin::pin!(upload.next());
            assert!(req2_fut.as_mut().now_or_never().is_none());

            // Fail request 1 while request 2 is parked in backoff.
            let err = RPCError::Unreachable(Unreachable::from_string("still down"));
            responses.send(Err(err)).await.unwrap();
            expect_failed(&mut h.notifications, plan).await;
            clear_failed_plan(&mut h, 2).await;
        }

        tracing::info!("--- third open must wait 400ms, not skip to 800ms");
        {
            let start = Instant::now();
            publish_plan(&h, 3);
            let _third = C::timeout(Duration::from_millis(400) + TIMER_SLACK, captures.recv()).await.unwrap().unwrap();
            let elapsed = start.elapsed();
            assert!(
                elapsed >= Duration::from_millis(400) && elapsed < Duration::from_millis(400) + TIMER_SLACK,
                "expected ~400ms retry delay, got {elapsed:?}"
            );
        }
    });
}

/// RaftCore sends a probe again when its answer leaves the matching point where it was. Here the
/// target accepts no entry and confirms only the probe's `prev`, the matching point the task
/// already knew, which completes the probe. The task must wait on the backoff before it sends the
/// probe again: the network's policy, or `Config::backoff` when the network has none.
#[test]
fn probe_that_confirms_nothing_new_backs_off() {
    let custom_delay = Duration::from_millis(100);
    let config_delay = Duration::from_millis(150);
    for (backoff, delay) in [(Some(vec![custom_delay]), custom_delay), (None, config_delay)] {
        run_paused(async move {
            let config = Config {
                backoff: Some("150ms ...150ms".to_string()),
                ..Default::default()
            };
            let session = Session::SetupThenSequential {
                failures: 0,
                backoff,
                accept_entries: false,
            };
            let (mut h, _channels) = spawn_replication_with_config(true, false, session, config);
            let probe = LogIdRange::new(Some(log_id(1, 1, 5)), Some(log_id(1, 1, 9)));

            tracing::info!(
                %probe,
                "--- probe after index 5, the matching point the task knows: the target confirms only index 5"
            );
            {
                let start = Instant::now();
                let plan = InflightId::new(1);
                h.replicate_tx.send(Some(Replicate::new_probe(probe, plan))).unwrap();
                expect_acked(&mut h.notifications, plan, 5).await;
                assert!(start.elapsed() < TIMER_SLACK, "the first probe is not delayed");
            }

            tracing::info!(
                %probe,
                ?delay,
                "--- RaftCore sends the same probe again: it waits for the backoff delay"
            );
            {
                let start = Instant::now();
                let plan = InflightId::new(2);
                h.replicate_tx.send(Some(Replicate::new_probe(probe, plan))).unwrap();
                C::timeout(delay + TIMER_SLACK, h.opened.wait_until_ge(&2)).await.unwrap().unwrap();
                assert!(
                    start.elapsed() >= delay,
                    "the probe was sent again before its backoff delay"
                );
                expect_acked(&mut h.notifications, plan, 5).await;
            }
        });
    }
}

/// A probe whose answer raises the matching point moves RaftCore's search, so the next plan opens
/// at once, under a backoff policy of 5 seconds. The target either accepts an entry after the
/// probe's `prev`, or confirms only a `prev` above the matching point the task knew.
#[test]
fn probe_that_raises_matching_does_not_back_off() {
    // The `prev` of the probe, whether the target accepts entries, and the index it acknowledges.
    for (prev, accept_entries, acked) in [(5, true, 6), (9, false, 9)] {
        run_paused(async move {
            let session = Session::SetupThenSequential {
                failures: 0,
                backoff: Some(vec![Duration::from_secs(5)]),
                accept_entries,
            };
            let (mut h, _channels) = spawn_replication(true, false, session);

            tracing::info!(
                prev,
                accept_entries,
                acked,
                "--- probe after index {prev}; the task knows matching through index 5"
            );
            {
                let probe = LogIdRange::new(Some(log_id(1, 1, prev)), Some(log_id(1, 1, prev + 4)));
                let plan = InflightId::new(1);
                h.replicate_tx.send(Some(Replicate::new_probe(probe, plan))).unwrap();
                expect_acked(&mut h.notifications, plan, acked).await;
            }

            tracing::info!(
                acked,
                "--- the next probe starts at the raised matching point: it opens at once"
            );
            {
                let probe = LogIdRange::new(Some(log_id(1, 1, acked)), Some(log_id(1, 1, acked + 4)));
                h.replicate_tx.send(Some(Replicate::new_probe(probe, InflightId::new(2)))).unwrap();
                C::timeout(TIMER_SLACK, h.opened.wait_until_ge(&2)).await.unwrap().unwrap();
            }
        });
    }
}

/// A transport whose response stream ends at once, with no response and no error, before it takes
/// a request, as one that maps a closed connection to the end of the stream does, leaves no entry
/// unaccepted. The task must still wait on the backoff before each reopen, see #2670.
#[test]
fn response_stream_that_ends_at_once_backs_off() {
    run_paused(async {
        let delay = Duration::from_millis(100);
        let config = Config {
            backoff: Some("100ms ...100ms".to_string()),
            ..Default::default()
        };
        let (mut h, _channels) = spawn_replication_with_config(true, false, Session::EndAtOnce, config);

        tracing::info!("--- the first stream opens at once, and its response stream ends at once");
        {
            let start = Instant::now();
            publish_plan(&h, 1);
            C::timeout(TIMER_SLACK, h.opened.wait_until_ge(&1)).await.unwrap().unwrap();
            assert!(start.elapsed() < TIMER_SLACK, "the first open is not delayed");
        }

        tracing::info!(?delay, "--- the task reopens once per backoff delay");
        {
            let start = Instant::now();
            C::timeout(3 * delay + TIMER_SLACK, h.opened.wait_until_ge(&4)).await.unwrap().unwrap();
            let elapsed = start.elapsed();
            assert!(
                elapsed >= 3 * delay,
                "3 reopens took {elapsed:?}, less than 3 backoff delays"
            );
        }
    });
}
