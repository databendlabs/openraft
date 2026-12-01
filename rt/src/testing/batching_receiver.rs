use std::future::Future;
use std::time::Duration;

use futures_util::future::join;

use super::Suite;
use crate::AsyncRuntime;
use crate::Instant;
use crate::Mpsc;
use crate::MpscSender;
use crate::OptionalSend;
use crate::TryRecvError;
use crate::mpsc::BatchingReceiver;
use crate::mpsc::Coalesce;

/// Bounds every wait, so a receive that never returns fails the test instead of hanging it.
const TIMEOUT: Duration = Duration::from_secs(5);

/// A linger longer than [`TIMEOUT`]: a batch returned within the timeout did not wait for it.
const LONG: Duration = Duration::from_secs(60);

/// A delay well below [`LONG`], for a message sent while a batch waits.
const SHORT: Duration = Duration::from_millis(20);

/// A test message: values merge into a batch of the same key, and a barrier merges with nothing.
#[derive(Debug, Clone, PartialEq, Eq)]
enum Msg {
    Values(u64, Vec<u64>),
    Barrier,
}

impl Coalesce for Msg {
    fn coalesce(&mut self, next: Self) -> Result<(), Self> {
        match (self, next) {
            (Msg::Values(key, values), Msg::Values(next_key, next_values)) if *key == next_key => {
                values.extend(next_values);
                Ok(())
            }
            (_, next) => Err(next),
        }
    }
}

fn values<I>(key: u64, values: I) -> Msg
where I: IntoIterator<Item = u64> {
    Msg::Values(key, values.into_iter().collect())
}

impl<Rt> Suite<Rt>
where Rt: AsyncRuntime
{
    /// Runs `fut`, and sends `msg` through `tx` after [`SHORT`], within [`TIMEOUT`].
    async fn with_late_send<F>(fut: F, tx: &<Rt::Mpsc as Mpsc>::Sender<Msg>, msg: Msg) -> F::Output
    where
        F: Future + OptionalSend,
        F::Output: OptionalSend,
    {
        let send = async {
            Rt::sleep(SHORT).await;
            tx.send(msg).await.unwrap();
        };
        let (output, ()) = Rt::timeout(TIMEOUT, join(fut, send)).await.unwrap();
        output
    }

    /// Without a linger, a batch merges only the queued messages, up to its capacity, and a
    /// message that does not merge comes next, so every message keeps its order.
    pub(super) async fn test_batching_receiver_merges_queued_messages_in_order() {
        let (tx, rx) = Rt::Mpsc::channel(16);
        let mut rx = BatchingReceiver::<Rt, Msg>::new(rx, 3, Duration::ZERO);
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

        let want = [
            values(1, [1, 2, 3, 4]),
            values(1, [5]),
            values(2, [6]),
            Msg::Barrier,
            values(2, [7]),
        ];
        for msg in want {
            assert_eq!(Ok(msg), rx.try_recv().await);
        }
        assert_eq!(Err(TryRecvError::Empty), rx.try_recv().await);
    }

    /// `wait_non_empty()` waits for a message without receiving it, and returns `false` once every
    /// sender is dropped and no message remains.
    pub(super) async fn test_batching_receiver_wait_non_empty() {
        let (tx, rx) = Rt::Mpsc::channel(16);
        let mut rx = BatchingReceiver::<Rt, Msg>::new(rx, 16, Duration::ZERO);

        let non_empty = Self::with_late_send(rx.wait_non_empty(), &tx, values(1, [1])).await;
        assert!(non_empty);
        assert!(rx.wait_non_empty().await, "a held message is not received");

        drop(tx);
        assert_eq!(Ok(values(1, [1])), rx.try_recv().await);
        assert!(!rx.wait_non_empty().await);
        assert_eq!(Err(TryRecvError::Disconnected), rx.try_recv().await);
    }

    /// A message that arrives while a batch waits joins it.
    pub(super) async fn test_batching_receiver_merges_a_late_message() {
        let (tx, rx) = Rt::Mpsc::channel(16);
        let mut rx = BatchingReceiver::<Rt, Msg>::new(rx, 2, LONG);
        tx.send(values(1, [1])).await.unwrap();

        let batch = Self::with_late_send(rx.try_recv(), &tx, values(1, [2])).await;
        assert_eq!(
            Ok(values(1, [1, 2])),
            batch,
            "the full batch is returned before its deadline"
        );
    }

    /// A batch that receives no more message is returned at its deadline, not before.
    pub(super) async fn test_batching_receiver_returns_at_the_deadline() {
        let (tx, rx) = Rt::Mpsc::channel(16);
        let mut rx = BatchingReceiver::<Rt, Msg>::new(rx, 16, SHORT);
        tx.send(values(1, [1])).await.unwrap();

        let start = Rt::Instant::now();
        let batch = Rt::timeout(TIMEOUT, rx.try_recv()).await.unwrap();
        assert_eq!(Ok(values(1, [1])), batch);
        assert!(start.elapsed() >= SHORT);
    }

    /// A message that does not merge ends a waiting batch at once, and comes next.
    pub(super) async fn test_batching_receiver_declined_merge_ends_the_batch() {
        let (tx, rx) = Rt::Mpsc::channel(16);
        let mut rx = BatchingReceiver::<Rt, Msg>::new(rx, 16, LONG);
        tx.send(values(1, [1])).await.unwrap();

        let batch = Self::with_late_send(rx.try_recv(), &tx, Msg::Barrier).await;
        assert_eq!(Ok(values(1, [1])), batch);

        drop(tx);
        assert_eq!(Ok(Msg::Barrier), rx.try_recv().await);
        assert_eq!(Err(TryRecvError::Disconnected), rx.try_recv().await);
    }

    /// When every sender is dropped, a waiting batch is returned at once, and the next receive
    /// reports the end of the input.
    pub(super) async fn test_batching_receiver_returns_the_batch_when_the_input_ends() {
        let (tx, rx) = Rt::Mpsc::channel(16);
        let mut rx = BatchingReceiver::<Rt, Msg>::new(rx, 16, LONG);
        tx.send(values(1, [1])).await.unwrap();
        tx.send(values(1, [2])).await.unwrap();

        let close = async {
            Rt::sleep(SHORT).await;
            drop(tx);
        };
        let (batch, ()) = Rt::timeout(TIMEOUT, join(rx.try_recv(), close)).await.unwrap();
        assert_eq!(Ok(values(1, [1, 2])), batch);
        assert_eq!(Err(TryRecvError::Disconnected), rx.try_recv().await);
    }

    /// A linger that the clock cannot add to the current instant does not panic: the batch waits
    /// for the next message without a deadline.
    pub(super) async fn test_batching_receiver_unrepresentable_linger() {
        let (tx, rx) = Rt::Mpsc::channel(16);
        let mut rx = BatchingReceiver::<Rt, Msg>::new(rx, 2, Duration::MAX);
        tx.send(values(1, [1])).await.unwrap();

        let batch = Self::with_late_send(rx.try_recv(), &tx, values(1, [2])).await;
        assert_eq!(Ok(values(1, [1, 2])), batch);

        tx.send(values(1, [3])).await.unwrap();
        drop(tx);
        assert_eq!(Ok(values(1, [3])), rx.try_recv().await);
    }
}
