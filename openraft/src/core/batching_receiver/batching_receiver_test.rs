use std::pin::pin;
use std::task::Poll;
use std::time::Duration;

use super::BatchingReceiver;
use super::Merge;
use crate::async_runtime::MpscSender;
use crate::async_runtime::TryRecvError;
use crate::engine::testing::UTConfig;
use crate::type_config::TypeConfigExt;

type C = UTConfig<()>;

/// How long a batch in the deadline tests waits for more messages.
const LINGER: Duration = Duration::from_millis(100);

/// A test message: values merge into a batch of the same key, and a barrier merges with nothing.
#[derive(Debug, Clone, PartialEq, Eq)]
enum Msg {
    Values(u64, Vec<u64>),
    Barrier,
}

impl Merge for Msg {
    fn merge(&mut self, next: Self) -> Result<(), Self> {
        match (self, next) {
            (Msg::Values(key, values), Msg::Values(next_key, next_values)) if *key == next_key => {
                values.extend(next_values);
                Ok(())
            }
            (_, next) => Err(next),
        }
    }
}

fn values(key: u64, values: impl IntoIterator<Item = u64>) -> Msg {
    Msg::Values(key, values.into_iter().collect())
}

/// Runs a test body on a current-thread Tokio runtime whose clock starts paused.
///
/// The clock then moves when the body calls `tokio::time::advance()`, or by itself when every task
/// waits for a timer. So the tests poll a receive to `Pending` instead of awaiting it, and then
/// advance the clock. The body fails if it does not finish within a minute of the paused clock,
/// which the runtime reaches at once if the body hangs.
fn run_paused<F>(body: F)
where F: Future<Output = ()> {
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_time()
        .start_paused(true)
        .build()
        .expect("build a current-thread runtime with a paused clock");
    let finished = runtime.block_on(async { tokio::time::timeout(Duration::from_secs(60), body).await });
    finished.expect("the test body hung");
}

/// Without a linger, a batch merges only the queued messages, up to its capacity, and a message
/// that does not merge comes next, so every message keeps its order.
#[test]
fn test_merges_queued_messages_in_order() {
    C::run(async {
        let (tx, rx) = C::mpsc(16);
        let mut receiver = BatchingReceiver::<C, Msg>::new(rx, 3, Duration::ZERO);

        tracing::info!("queue messages that the capacity, a different key, and a barrier split into batches");
        {
            let queued = [
                values(1, [1]),
                values(1, [2, 3]),
                values(1, [4]),
                values(1, [5]),
                values(2, [6]),
                Msg::Barrier,
                values(2, [7]),
            ];
            for msg in queued {
                tx.send(msg).await.unwrap();
            }
        }

        tracing::info!("receive the batches in the order of their messages");
        {
            let want = [
                values(1, [1, 2, 3, 4]),
                values(1, [5]),
                values(2, [6]),
                Msg::Barrier,
                values(2, [7]),
            ];
            for msg in want {
                assert_eq!(Ok(msg), receiver.try_recv().await);
            }
            assert_eq!(Err(TryRecvError::Empty), receiver.try_recv().await);
        }
    });
}

/// `wait_non_empty()` waits for a message without receiving it, and returns `false` once every
/// sender is dropped and no message remains.
#[test]
fn test_wait_non_empty_does_not_receive() {
    C::run(async {
        let (tx, rx) = C::mpsc(16);
        let mut receiver = BatchingReceiver::<C, Msg>::new(rx, 16, Duration::ZERO);

        tx.send(values(1, [1])).await.unwrap();
        assert!(receiver.wait_non_empty().await);
        assert!(receiver.wait_non_empty().await);

        drop(tx);
        assert_eq!(Ok(values(1, [1])), receiver.try_recv().await);
        assert!(!receiver.wait_non_empty().await);
        assert_eq!(Err(TryRecvError::Disconnected), receiver.try_recv().await);
    });
}

/// A batch waits for more messages until the deadline set by its first message. A message that
/// arrives during the wait joins the batch without moving that deadline.
#[test]
fn test_batch_is_returned_at_the_deadline_of_its_first_message() {
    run_paused(async {
        let (tx, rx) = C::mpsc(16);
        let mut receiver = BatchingReceiver::<C, Msg>::new(rx, 16, LINGER);
        tx.send(values(1, [1])).await.unwrap();

        let start = C::now();
        let mut recv = pin!(receiver.try_recv());
        assert!(futures_util::poll!(recv.as_mut()).is_pending());

        tokio::time::advance(LINGER / 2).await;
        tx.send(values(1, [2])).await.unwrap();
        assert!(futures_util::poll!(recv.as_mut()).is_pending());

        tokio::time::advance(LINGER / 2 - Duration::from_millis(1)).await;
        assert!(futures_util::poll!(recv.as_mut()).is_pending());

        tokio::time::advance(Duration::from_millis(1)).await;
        assert_eq!(Poll::Ready(Ok(values(1, [1, 2]))), futures_util::poll!(recv.as_mut()));
        assert_eq!(LINGER, C::now() - start);
    });
}

/// A message that merges with nothing waits for the next message as well. It is returned when the
/// next message arrives, or at its deadline.
#[test]
fn test_unmergeable_message_waits_for_the_next_one() {
    run_paused(async {
        let (tx, rx) = C::mpsc(16);
        let mut receiver = BatchingReceiver::<C, Msg>::new(rx, 16, LINGER);
        tx.send(Msg::Barrier).await.unwrap();

        tracing::info!("a barrier is returned once the next message arrives");
        {
            let start = C::now();
            let mut recv = pin!(receiver.try_recv());
            assert!(futures_util::poll!(recv.as_mut()).is_pending());

            tokio::time::advance(LINGER / 2).await;
            tx.send(Msg::Barrier).await.unwrap();
            assert_eq!(Poll::Ready(Ok(Msg::Barrier)), futures_util::poll!(recv.as_mut()));
            assert_eq!(LINGER / 2, C::now() - start);
        }

        tracing::info!("the second barrier, alone, is returned at its own deadline");
        {
            let start = C::now();
            let mut recv = pin!(receiver.try_recv());
            assert!(futures_util::poll!(recv.as_mut()).is_pending());

            tokio::time::advance(LINGER).await;
            assert_eq!(Poll::Ready(Ok(Msg::Barrier)), futures_util::poll!(recv.as_mut()));
            assert_eq!(LINGER, C::now() - start);
        }
    });
}

/// A message that does not merge ends a waiting batch at once, and starts the next batch, which
/// waits until its own deadline.
#[test]
fn test_declined_merge_ends_a_waiting_batch() {
    run_paused(async {
        let (tx, rx) = C::mpsc(16);
        let mut receiver = BatchingReceiver::<C, Msg>::new(rx, 16, LINGER);
        tx.send(values(1, [1])).await.unwrap();

        tracing::info!("a message of another key ends the first batch before its deadline");
        {
            let start = C::now();
            let mut recv = pin!(receiver.try_recv());
            assert!(futures_util::poll!(recv.as_mut()).is_pending());

            tokio::time::advance(LINGER / 2).await;
            tx.send(values(2, [2])).await.unwrap();
            assert_eq!(Poll::Ready(Ok(values(1, [1]))), futures_util::poll!(recv.as_mut()));
            assert_eq!(LINGER / 2, C::now() - start);
        }

        tracing::info!("the declined message starts the next batch, which waits for its own deadline");
        {
            let start = C::now();
            let mut recv = pin!(receiver.try_recv());
            assert!(futures_util::poll!(recv.as_mut()).is_pending());

            tokio::time::advance(LINGER).await;
            assert_eq!(Poll::Ready(Ok(values(2, [2]))), futures_util::poll!(recv.as_mut()));
            assert_eq!(LINGER, C::now() - start);
        }
    });
}

/// When every sender is dropped, the pending batch is returned at once, without waiting for its
/// deadline, and the next receive reports the end of the input.
#[test]
fn test_final_batch_is_returned_when_the_input_ends() {
    run_paused(async {
        let (tx, rx) = C::mpsc(16);
        let mut receiver = BatchingReceiver::<C, Msg>::new(rx, 16, LINGER);
        tx.send(values(1, [1])).await.unwrap();
        tx.send(values(1, [2])).await.unwrap();

        tracing::info!("drop every sender while the batch waits for more messages");
        {
            let start = C::now();
            let mut recv = pin!(receiver.try_recv());
            assert!(futures_util::poll!(recv.as_mut()).is_pending());

            tokio::time::advance(LINGER / 2).await;
            drop(tx);
            assert_eq!(Poll::Ready(Ok(values(1, [1, 2]))), futures_util::poll!(recv.as_mut()));
            assert_eq!(LINGER / 2, C::now() - start);
        }

        assert_eq!(Err(TryRecvError::Disconnected), receiver.try_recv().await);
    });
}
