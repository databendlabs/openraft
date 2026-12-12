use std::future::Future;
use std::future::poll_fn;
use std::io;
use std::task::Poll;
use std::time::Duration;

use futures_util::Stream;
use openraft_macros::since;

use crate::Instant;
use crate::OptionalSend;
use crate::OptionalSync;
use crate::RaftTypeConfig;
use crate::async_runtime::Mpsc;
use crate::async_runtime::MpscReceiver;
use crate::async_runtime::Oneshot;
use crate::async_runtime::Select2;
use crate::async_runtime::Select3;
use crate::async_runtime::Select4;
use crate::async_runtime::Select5;
use crate::async_runtime::mutex::Mutex;
use crate::async_runtime::watch::Watch;
use crate::errors::ErrorSource;
use crate::type_config::AsyncRuntime;
use crate::type_config::alias::AsyncRuntimeOf;
use crate::type_config::alias::CancelHandleOf;
use crate::type_config::alias::ErrorSourceOf;
use crate::type_config::alias::InstantOf;
use crate::type_config::alias::JoinHandleOf;
use crate::type_config::alias::MpscOf;
use crate::type_config::alias::MpscReceiverOf;
use crate::type_config::alias::MpscSenderOf;
use crate::type_config::alias::MutexOf;
use crate::type_config::alias::OneshotOf;
use crate::type_config::alias::OneshotReceiverOf;
use crate::type_config::alias::OneshotSenderOf;
use crate::type_config::alias::SleepOf;
use crate::type_config::alias::TimeoutOf;
use crate::type_config::alias::WatchOf;
use crate::type_config::alias::WatchReceiverOf;
use crate::type_config::alias::WatchSenderOf;

/// Collection of utility methods to `RaftTypeConfig` function.
#[since(version = "0.10.3", change = "return an opaque future from `yield_now`")]
#[since(version = "0.10.1", change = "add cancellable futures")]
#[since(version = "0.10.0", change = "add biased select2, select3, and select4 methods")]
#[since(version = "0.10.0")]
pub trait TypeConfigExt: RaftTypeConfig {
    // Time related methods

    /// Returns the current time.
    #[track_caller]
    fn now() -> InstantOf<Self> {
        InstantOf::<Self>::now()
    }

    /// Wait until `duration` has elapsed.
    #[track_caller]
    fn sleep(duration: Duration) -> SleepOf<Self> {
        AsyncRuntimeOf::<Self>::sleep(duration)
    }

    /// Yield control back to the async runtime, allowing other tasks to run.
    ///
    /// This is useful for long-running computations that want to avoid
    /// starving other tasks.
    ///
    /// The first poll of the returned future wakes the current task and returns [`Poll::Pending`],
    /// so that awaiting it returns control to the executor. Later polls wait for a 1-nanosecond
    /// sleep of the runtime, which starts when this method is called. A runtime with a virtual
    /// clock can advance its clock during that sleep when no other task is ready to run. The sleep
    /// alone does not always yield: a runtime may complete a sleep without returning `Pending` when
    /// its deadline has passed before the first poll.
    ///
    /// Which task runs next is the executor's decision. A combinator that polls this future, such
    /// as a `select`, decides itself whether it returns `Pending` to its own caller.
    ///
    /// Before 0.10.3, this method returned [`SleepOf<Self>`].
    #[since(version = "0.10.3", change = "return a future that is pending on its first poll")]
    #[track_caller]
    fn yield_now() -> impl Future<Output = ()> + OptionalSend {
        let sleep = AsyncRuntimeOf::<Self>::sleep(Duration::from_nanos(1));
        async move {
            let mut yielded = false;
            poll_fn(|cx| {
                if yielded {
                    return Poll::Ready(());
                }
                yielded = true;
                cx.waker().wake_by_ref();
                Poll::Pending
            })
            .await;
            sleep.await
        }
    }

    /// Wait until `deadline` is reached.
    #[track_caller]
    fn sleep_until(deadline: InstantOf<Self>) -> SleepOf<Self> {
        AsyncRuntimeOf::<Self>::sleep_until(deadline)
    }

    /// Require a [`Future`] to complete before the specified duration has elapsed.
    #[track_caller]
    fn timeout<R, F: Future<Output = R> + OptionalSend>(duration: Duration, future: F) -> TimeoutOf<Self, R, F> {
        AsyncRuntimeOf::<Self>::timeout(duration, future)
    }

    /// Require a [`Future`] to complete before the specified instant in time.
    #[track_caller]
    fn timeout_at<R, F: Future<Output = R> + OptionalSend>(
        deadline: InstantOf<Self>,
        future: F,
    ) -> TimeoutOf<Self, R, F> {
        AsyncRuntimeOf::<Self>::timeout_at(deadline, future)
    }

    /// Wait for one of two futures, giving priority to the first ready future in argument order.
    ///
    /// See [`AsyncRuntime::select2`] for polling and cancellation rules.
    #[since(version = "0.10.0")]
    fn select2<A, B>(a: A, b: B) -> impl Future<Output = Select2<A::Output, B::Output>> + OptionalSend
    where
        A: Future + OptionalSend,
        B: Future + OptionalSend,
    {
        AsyncRuntimeOf::<Self>::select2(a, b)
    }

    /// Wait for one of three futures, giving priority to the first ready future in argument order.
    ///
    /// See [`AsyncRuntime::select3`] for polling and cancellation rules.
    #[since(version = "0.10.0")]
    fn select3<A, B, C>(
        a: A,
        b: B,
        c: C,
    ) -> impl Future<Output = Select3<A::Output, B::Output, C::Output>> + OptionalSend
    where
        A: Future + OptionalSend,
        B: Future + OptionalSend,
        C: Future + OptionalSend,
    {
        AsyncRuntimeOf::<Self>::select3(a, b, c)
    }

    /// Wait for one of four futures, giving priority to the first ready future in argument order.
    ///
    /// See [`AsyncRuntime::select4`] for polling and cancellation rules.
    #[since(version = "0.10.0")]
    fn select4<A, B, C, D>(
        a: A,
        b: B,
        c: C,
        d: D,
    ) -> impl Future<Output = Select4<A::Output, B::Output, C::Output, D::Output>> + OptionalSend
    where
        A: Future + OptionalSend,
        B: Future + OptionalSend,
        C: Future + OptionalSend,
        D: Future + OptionalSend,
    {
        AsyncRuntimeOf::<Self>::select4(a, b, c, d)
    }

    /// Wait for one of five futures, giving priority to the first ready future in argument order.
    ///
    /// See [`AsyncRuntime::select5`] for polling and cancellation rules.
    #[since(version = "0.10.3")]
    #[allow(clippy::type_complexity)]
    fn select5<A, B, C, D, E>(
        a: A,
        b: B,
        c: C,
        d: D,
        e: E,
    ) -> impl Future<Output = Select5<A::Output, B::Output, C::Output, D::Output, E::Output>> + OptionalSend
    where
        A: Future + OptionalSend,
        B: Future + OptionalSend,
        C: Future + OptionalSend,
        D: Future + OptionalSend,
        E: Future + OptionalSend,
    {
        AsyncRuntimeOf::<Self>::select5(a, b, c, d, e)
    }

    // Synchronization methods

    /// Creates a new one-shot channel for sending single values.
    ///
    /// This is just a wrapper of
    /// [`AsyncRuntime::Oneshot::channel()`](`crate::async_runtime::Oneshot::channel`).
    #[track_caller]
    fn oneshot<T>() -> (OneshotSenderOf<Self, T>, OneshotReceiverOf<Self, T>)
    where T: OptionalSend {
        OneshotOf::<Self>::channel()
    }

    /// Creates a mpsc channel for communicating between asynchronous
    /// tasks with backpressure.
    ///
    /// This is just a wrapper of
    /// [`AsyncRuntime::Mpsc::channel()`](`crate::async_runtime::Mpsc::channel`).
    #[track_caller]
    fn mpsc<T>(buffer: usize) -> (MpscSenderOf<Self, T>, MpscReceiverOf<Self, T>)
    where T: OptionalSend {
        MpscOf::<Self>::channel(buffer)
    }

    /// Converts an mpsc receiver into a [`Stream`].
    ///
    /// This is useful for passing receiver data to streaming APIs
    /// in a runtime-agnostic way.
    fn mpsc_to_stream<T>(rx: MpscReceiverOf<Self, T>) -> impl Stream<Item = T>
    where T: OptionalSend {
        futures_util::stream::unfold(rx, |mut rx| async move {
            let item = MpscReceiver::recv(&mut rx).await?;
            Some((item, rx))
        })
    }

    /// Creates a watch channel for watching for changes to a value from multiple
    /// points in the code base.
    ///
    /// This is just a wrapper of
    /// [`AsyncRuntime::Watch::channel()`](`crate::async_runtime::Watch::channel`).
    #[track_caller]
    fn watch_channel<T>(init: T) -> (WatchSenderOf<Self, T>, WatchReceiverOf<Self, T>)
    where T: OptionalSend + OptionalSync {
        WatchOf::<Self>::channel(init)
    }

    /// Creates a Mutex lock.
    ///
    /// This is just a wrapper of
    /// [`AsyncRuntime::Mutex::new()`](`crate::async_runtime::Mutex::new`).
    #[track_caller]
    fn mutex<T>(value: T) -> MutexOf<Self, T>
    where T: OptionalSend {
        MutexOf::<Self, T>::new(value)
    }

    // Task methods

    /// Spawn a new task.
    #[track_caller]
    fn spawn<T>(future: T) -> JoinHandleOf<Self, T::Output>
    where
        T: Future + OptionalSend + 'static,
        T::Output: OptionalSend + 'static,
    {
        AsyncRuntimeOf::<Self>::spawn(future)
    }

    /// Create a runtime and run the given future to completion.
    ///
    /// This is a convenience method for testing. It creates a runtime with
    /// default configuration and runs the future on it.
    ///
    /// This runs synchronously on the current thread, so `Send` is not required.
    #[since(version = "0.10.0", change = "allow results without `OptionalSend`")]
    #[track_caller]
    fn run<F, T>(future: F) -> T
    where F: Future<Output = T> {
        <AsyncRuntimeOf<Self> as AsyncRuntime>::run(future)
    }

    /// Run a blocking function on a separate thread.
    ///
    /// This is a convenience wrapper for
    /// [`AsyncRuntime::spawn_blocking()`](`crate::AsyncRuntime::spawn_blocking`).
    #[track_caller]
    fn spawn_blocking<F, T>(f: F) -> impl Future<Output = Result<T, io::Error>> + Send
    where
        F: FnOnce() -> T + Send + 'static,
        T: Send + 'static,
    {
        AsyncRuntimeOf::<Self>::spawn_blocking(f)
    }

    // Error methods

    /// Create an error source from a string message.
    ///
    /// This is a convenience wrapper for [`ErrorSource::from_string`].
    fn err_from_string(msg: impl ToString) -> ErrorSourceOf<Self> {
        ErrorSourceOf::<Self>::from_string(msg)
    }

    /// Create an error source from an error reference.
    ///
    /// This is a convenience wrapper for [`ErrorSource::from_error`].
    fn err_from_error<E: std::error::Error + 'static>(e: &E) -> ErrorSourceOf<Self> {
        ErrorSourceOf::<Self>::from_error(e)
    }

    /// Wrap a future with a cancellation handle.
    ///
    /// See [`AsyncRuntime::cancellable`] for completion and cancellation rules.
    #[since(version = "0.10.1")]
    fn cancellable<F>(
        future: F,
    ) -> (
        CancelHandleOf<Self>,
        impl Future<Output = Option<F::Output>> + OptionalSend,
    )
    where F: Future + OptionalSend {
        AsyncRuntimeOf::<Self>::cancellable(future)
    }

    /// Wrap work with a future that signals cancellation.
    ///
    /// See [`AsyncRuntime::cancellable_by`] for completion and cancellation rules.
    #[since(version = "0.10.1")]
    fn cancellable_by<F, Cancel>(future: F, cancel: Cancel) -> impl Future<Output = Option<F::Output>> + OptionalSend
    where
        F: Future + OptionalSend,
        Cancel: Future + OptionalSend,
    {
        AsyncRuntimeOf::<Self>::cancellable_by(future, cancel)
    }
}

impl<T> TypeConfigExt for T where T: RaftTypeConfig {}

#[cfg(test)]
mod tests {

    use std::pin::pin;
    use std::rc::Rc;
    use std::sync::Arc;
    use std::sync::atomic::AtomicUsize;
    use std::sync::atomic::Ordering;
    use std::task::Context;
    use std::task::Poll;
    use std::task::Wake;
    use std::task::Waker;
    use std::time::Duration;

    use futures_util::StreamExt;
    use openraft_rt_tokio::TokioRuntime;

    use crate::OptionalSend;
    use crate::RaftTypeConfig;
    use crate::async_runtime::MpscSender;
    use crate::type_config::TypeConfigExt;

    #[derive(Debug, Clone, Copy, Default, Eq, PartialEq, Ord, PartialOrd)]
    pub(crate) struct UTConfig {}

    impl RaftTypeConfig for UTConfig {
        type D = u64;
        type R = ();
        type NodeId = u64;
        type Node = ();
        type Term = u64;
        type LeaderId = crate::impls::leader_id_adv::LeaderId<u64, u64>;
        type Vote = crate::impls::Vote<Self::LeaderId>;
        type Membership = crate::impls::Membership<u64, ()>;
        type MembershipEdit = crate::impls::ChangeMembers<Self::NodeId, Self::Node>;
        type Timestamp = crate::impls::NoTimestamp;
        type Payload = crate::impls::EntryPayload<Self::D, Self::Membership>;
        type Entry = crate::impls::Entry<<Self::LeaderId as crate::vote::RaftLeaderId>::Committed, Self::Payload>;
        type AsyncRuntime = TokioRuntime;
        type Responder<T>
            = crate::impls::OneshotResponder<Self, T>
        where T: OptionalSend + 'static;
        type Batch<T>
            = crate::impls::InlineBatch<T>
        where T: OptionalSend + 'static;
        type ErrorSource = anyerror::AnyError;
    }

    #[test]
    fn test_run_non_send_result() {
        let expected = Rc::new(42);
        let future = async { expected.clone() };
        let result = UTConfig::run(future);
        let shares_value = Rc::ptr_eq(&result, &expected);
        assert!(shares_value);
    }

    #[test]
    fn test_mpsc_to_stream() {
        UTConfig::run(async {
            let (tx, rx) = UTConfig::mpsc::<u64>(16);
            let stream = UTConfig::mpsc_to_stream(rx);
            futures_util::pin_mut!(stream);

            // Send items
            tx.send(1).await.unwrap();
            tx.send(2).await.unwrap();
            tx.send(3).await.unwrap();
            drop(tx); // Close sender

            // Receive from stream
            let mut received = vec![];
            while let Some(item) = stream.next().await {
                received.push(item);
            }

            assert_eq!(received, vec![1, 2, 3]);
        });
    }

    #[test]
    fn test_mpsc_to_stream_empty() {
        UTConfig::run(async {
            let (tx, rx) = UTConfig::mpsc::<u64>(16);
            let stream = UTConfig::mpsc_to_stream(rx);
            futures_util::pin_mut!(stream);

            // Close sender immediately
            drop(tx);

            // Stream should be empty
            let item = stream.next().await;
            assert!(item.is_none());
        });
    }

    /// Ensure the returned stream is 'static
    fn _assert_static<T: 'static>(_: T) {}

    #[test]
    fn test_mpsc_to_stream_is_static() {
        let (_, rx) = UTConfig::mpsc::<u64>(16);
        let stream = UTConfig::mpsc_to_stream(rx);
        _assert_static(stream);
    }

    /// Count the wakes of the task that polls with it.
    #[derive(Default)]
    struct WakeCount(AtomicUsize);

    impl Wake for WakeCount {
        fn wake(self: Arc<Self>) {
            self.wake_by_ref();
        }

        fn wake_by_ref(self: &Arc<Self>) {
            self.0.fetch_add(1, Ordering::Relaxed);
        }
    }

    #[test]
    fn test_yield_now_is_pending_once_after_its_deadline() {
        let rt = tokio::runtime::Builder::new_current_thread().enable_time().start_paused(true).build().unwrap();
        rt.block_on(async {
            let future = UTConfig::yield_now();
            tokio::time::advance(Duration::from_millis(10)).await;

            let wakes = Arc::new(WakeCount::default());
            let waker = Waker::from(wakes.clone());
            let mut cx = Context::from_waker(&waker);
            let mut future = pin!(future);

            let first = future.as_mut().poll(&mut cx);
            let woken = wakes.0.load(Ordering::Relaxed);
            assert_eq!(Poll::Pending, first, "an expired sleep must not end the first poll");
            assert_eq!(1, woken, "the pending poll must wake the task");

            let second = future.as_mut().poll(&mut cx);
            assert_eq!(Poll::Ready(()), second);
        });
    }

    #[test]
    fn test_yield_now_await_in_spawned_task() {
        UTConfig::run(async {
            let join = UTConfig::spawn(async {
                UTConfig::yield_now().await;
                7
            });
            let joined = UTConfig::timeout(Duration::from_secs(1), join).await.unwrap();
            assert_eq!(7, joined.unwrap());
        });
    }

    /// Hold 1 KiB while waiting forever, so that the future takes a little over 1 KiB.
    async fn kib_future() {
        let buf = [7u8; 1024];
        std::future::pending::<()>().await;
        std::hint::black_box(&buf);
    }

    #[test]
    fn test_select_holds_each_future_once() {
        let one = size_of_val(&kib_future());

        let selected = UTConfig::select3(kib_future(), kib_future(), kib_future());
        let size = size_of_val(&selected);
        assert!(
            size < 3 * one + 64,
            "select3() of three {one}-byte futures takes {size} bytes"
        );

        let selected = UTConfig::select4(kib_future(), kib_future(), kib_future(), kib_future());
        let size = size_of_val(&selected);
        assert!(
            size < 4 * one + 64,
            "select4() of four {one}-byte futures takes {size} bytes"
        );
    }
}

#[cfg(test)]
mod cancellable_test;
