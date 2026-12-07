use std::fmt::Debug;
use std::fmt::Display;
use std::fmt::Error;
use std::fmt::Formatter;
use std::future::Future;
use std::pin::Pin;
use std::task::Context;
use std::task::Poll;
use std::time::Duration;

pub use compio;
use compio_executor::JoinError;
pub use futures;
use futures::FutureExt;
use openraft_macros::since;
use openraft_rt::AsyncRuntime;
use openraft_rt::OptionalSend;
pub use rand;
use rand::rngs::ThreadRng;

use crate::idle_spin::IdleSpin;
use crate::idle_spin::Spinner;
use crate::idle_spin::Tracked;
use crate::idle_spin::TrackedMain;
use crate::mpsc::FlumeMpsc;
use crate::oneshot::FuturesOneshot;
use crate::watch::See;

mod idle_spin;
mod mpsc;
mod mutex;
mod oneshot;
mod watch;

/// Compio async runtime.
#[since(
    version = "0.10.3",
    change = "build from a Compio runtime that the caller configured"
)]
#[since(version = "0.10.3", change = "add an optional spin window before blocking")]
pub struct CompioRuntime {
    rt: compio::runtime::Runtime,

    /// How long [`AsyncRuntime::block_on`] keeps polling after a task last ran, if it spins.
    idle_spin: Option<Duration>,
}

impl CompioRuntime {
    /// Run on `rt`, a Compio runtime the caller built, instead of one with Compio's defaults.
    ///
    /// [`AsyncRuntime::new`] builds its runtime with `compio::runtime::Runtime::new()`. Build it
    /// with [`compio::runtime::RuntimeBuilder`] instead to set what that leaves at its default,
    /// such as the CPUs the thread may run on, or the kernel thread that polls the io_uring
    /// submission queue (SQPOLL), set through [`compio::driver::ProactorBuilder::sqpoll_idle`]:
    ///
    /// ```no_run
    /// use std::time::Duration;
    ///
    /// use openraft_rt::AsyncRuntime;
    /// use openraft_rt_compio::CompioRuntime;
    /// use openraft_rt_compio::compio::driver::ProactorBuilder;
    /// use openraft_rt_compio::compio::runtime::RuntimeBuilder;
    ///
    /// let mut proactor = ProactorBuilder::new();
    /// proactor.sqpoll_idle(Duration::from_millis(10));
    /// let rt = RuntimeBuilder::new().with_proactor(proactor).build()?;
    ///
    /// let mut rt = CompioRuntime::from_runtime(rt).with_idle_spin(Duration::from_micros(50));
    /// rt.block_on(async {
    ///     // Start Raft and serve requests here.
    /// });
    /// # Ok::<(), std::io::Error>(())
    /// ```
    #[since(version = "0.10.3")]
    pub fn from_runtime(rt: compio::runtime::Runtime) -> Self {
        CompioRuntime { rt, idle_spin: None }
    }

    /// Keep polling for `window` after a task last ran, before blocking to wait for I/O or a
    /// timer.
    ///
    /// When no task is ready, Compio blocks the thread in the kernel, and waking it again can cost
    /// tens of µs, more on a VM. A write passes through several hand-offs that follow each other
    /// within tens of µs, so polling through a short window, such as 50 µs, can catch the next one
    /// without the wake-up. The window restarts whenever a task spawned through
    /// [`AsyncRuntime::spawn`] returns from a poll, and when the future of
    /// [`AsyncRuntime::block_on`] does after a wake-up.
    /// While it lasts, the thread polls the driver without waiting, which also fires due timers;
    /// after it, the runtime blocks as without this setting. A zero `window` turns spinning off,
    /// which is the default.
    ///
    /// Spinning keeps a core busy for up to `window` after every burst of work, so it suits a
    /// thread that owns its core. It applies only while this runtime's
    /// [`block_on`](AsyncRuntime::block_on) runs, not to a runtime started in another way, such as
    /// with `#[compio::main]`, and tasks spawned with `compio::runtime::spawn` directly do not
    /// restart the window.
    #[since(version = "0.10.3")]
    pub fn with_idle_spin(mut self, window: Duration) -> Self {
        self.idle_spin = Some(window).filter(|window| !window.is_zero());
        self
    }
}

impl Debug for CompioRuntime {
    fn fmt(&self, f: &mut Formatter<'_>) -> Result<(), Error> {
        f.debug_struct("CompioRuntime").finish()
    }
}

/// The error of awaiting a [`CompioJoinHandle`]: the task panicked, or it was cancelled, for
/// example because its runtime was dropped before the task finished.
#[derive(Debug)]
pub struct CompioJoinError(JoinError);

impl Display for CompioJoinError {
    fn fmt(&self, f: &mut Formatter<'_>) -> Result<(), Error> {
        Display::fmt(&self.0, f)
    }
}

pub struct CompioJoinHandle<T>(Option<compio::runtime::JoinHandle<T>>);

impl<T> Drop for CompioJoinHandle<T> {
    fn drop(&mut self) {
        let Some(j) = self.0.take() else {
            return;
        };
        j.detach();
    }
}

impl<T> Future for CompioJoinHandle<T> {
    type Output = Result<T, CompioJoinError>;

    fn poll(self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<Self::Output> {
        let this = self.get_mut();
        let task = this.0.as_mut().expect("Task has been cancelled");
        match task.poll_unpin(cx) {
            Poll::Ready(Ok(v)) => Poll::Ready(Ok(v)),
            Poll::Ready(Err(e)) => Poll::Ready(Err(CompioJoinError(e))),
            Poll::Pending => Poll::Pending,
        }
    }
}

pub type BoxedFuture<T> = Pin<Box<dyn Future<Output = T>>>;

pin_project_lite::pin_project! {
    pub struct CompioTimeout<F> {
        #[pin]
        future: F,
        delay: BoxedFuture<()>
    }
}

/// Time has elapsed
#[derive(Copy, Clone, Debug, Default, PartialEq, Eq)]
pub struct Elapsed(());

impl Display for Elapsed {
    fn fmt(&self, f: &mut Formatter<'_>) -> std::fmt::Result {
        write!(f, "Time has elapsed")
    }
}

impl<F: Future> Future for CompioTimeout<F> {
    type Output = Result<F::Output, Elapsed>;

    fn poll(self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<Self::Output> {
        let this = self.project();

        // Poll the future first, as tokio does: a future that is ready when the deadline passes
        // completes with its output.
        if let Poll::Ready(v) = this.future.poll(cx) {
            return Poll::Ready(Ok(v));
        }

        match this.delay.poll_unpin(cx) {
            Poll::Ready(()) => Poll::Ready(Err(Elapsed(()))),
            Poll::Pending => Poll::Pending,
        }
    }
}

impl AsyncRuntime for CompioRuntime {
    type JoinError = CompioJoinError;
    type JoinHandle<T: OptionalSend + 'static> = CompioJoinHandle<T>;
    type Sleep = BoxedFuture<()>;
    type Instant = std::time::Instant;
    type TimeoutError = Elapsed;
    type Timeout<R, T: Future<Output = R> + OptionalSend> = CompioTimeout<T>;
    type ThreadLocalRng = ThreadRng;
    type Mpsc = FlumeMpsc;
    type Watch = See;
    type Oneshot = FuturesOneshot;
    type Mutex<T: OptionalSend + 'static> = mutex::FuturesMutex<T>;

    fn spawn<T>(fut: T) -> Self::JoinHandle<T::Output>
    where
        T: Future + OptionalSend + 'static,
        T::Output: OptionalSend + 'static,
    {
        let handle = match IdleSpin::current() {
            Some(spin) => compio::runtime::spawn(Tracked::new(fut, spin)),
            None => compio::runtime::spawn(fut),
        };
        CompioJoinHandle(Some(handle))
    }

    fn sleep(duration: std::time::Duration) -> Self::Sleep {
        // `compio::time::sleep` reads the clock when it is first polled. Take the deadline now, as
        // tokio and monoio do. A deadline too far to represent never fires.
        match std::time::Instant::now().checked_add(duration) {
            Some(deadline) => Self::sleep_until(deadline),
            None => Box::pin(std::future::pending::<()>()),
        }
    }

    fn sleep_until(deadline: Self::Instant) -> Self::Sleep {
        Box::pin(compio::time::sleep_until(deadline))
    }

    fn timeout<R, F: Future<Output = R> + OptionalSend>(
        duration: std::time::Duration,
        future: F,
    ) -> Self::Timeout<R, F> {
        let delay = Self::sleep(duration);
        CompioTimeout { future, delay }
    }

    fn timeout_at<R, F: Future<Output = R> + OptionalSend>(deadline: Self::Instant, future: F) -> Self::Timeout<R, F> {
        let delay = Box::pin(compio::time::sleep_until(deadline));
        CompioTimeout { future, delay }
    }

    fn is_panic(join_error: &Self::JoinError) -> bool {
        matches!(join_error.0, JoinError::Panicked(_))
    }

    fn thread_rng() -> Self::ThreadLocalRng {
        rand::rng()
    }

    fn new(_threads: usize) -> Self {
        // Compio is single-threaded, ignores threads parameter
        let rt = compio::runtime::Runtime::new().expect("Failed to create Compio runtime");
        Self::from_runtime(rt)
    }

    /// With [`CompioRuntime::with_idle_spin`] set, a task of its own keeps the loop polling for
    /// the window after each task returns from a poll, and is dropped when `future` completes.
    fn block_on<F, T>(&mut self, future: F) -> T
    where F: Future<Output = T> {
        let Some(window) = self.idle_spin else {
            return self.rt.block_on(future);
        };
        let spin = IdleSpin::new(window);
        let _current = IdleSpin::enter(spin.clone());
        self.rt.block_on(async move {
            let spinner = compio::runtime::spawn(Spinner::new(spin.clone()));
            let output = TrackedMain::new(future, spin).await;
            // Dropping the handle cancels the spinner, which never completes.
            drop(spinner);
            output
        })
    }
}

#[cfg(test)]
mod tests {
    use std::time::Duration;
    use std::time::Instant;

    use openraft_rt::testing::Suite;

    use super::*;

    #[test]
    fn test_compio_rt() {
        Suite::<CompioRuntime>::test_all();
    }

    #[test]
    fn test_from_runtime_runs_tasks_and_timers_on_the_given_runtime() {
        let built = compio::runtime::RuntimeBuilder::new().event_interval(16).build().unwrap();
        let mut rt = CompioRuntime::from_runtime(built).with_idle_spin(Duration::from_micros(50));
        let value = rt.block_on(async {
            let task = CompioRuntime::spawn(async {
                CompioRuntime::sleep(Duration::from_millis(1)).await;
                7
            });
            task.await.unwrap()
        });
        assert_eq!(value, 7);
    }

    #[test]
    fn test_join_error_of_panicked_task() {
        let mut rt = CompioRuntime::new(1);
        let res = rt.block_on(async { CompioRuntime::spawn(async { panic!("the spawned task panics") }).await });
        let err = res.unwrap_err();

        assert!(CompioRuntime::is_panic(&err));
        assert_eq!("Task has panicked", err.to_string());
    }

    #[test]
    fn test_join_error_of_cancelled_task() {
        // Dropping a runtime cancels the tasks it has not finished.
        let owner = CompioRuntime::new(1);
        let handle = owner.rt.enter(|| CompioRuntime::spawn(std::future::pending::<()>()));
        drop(owner);

        let mut rt = CompioRuntime::new(1);
        let err = rt.block_on(handle).unwrap_err();

        assert!(!CompioRuntime::is_panic(&err));
        assert_eq!("Task was cancelled", err.to_string());
    }

    #[test]
    fn test_relative_timers_start_at_creation() {
        let mut rt = CompioRuntime::new(1);
        rt.block_on(async {
            let duration = Duration::from_millis(10);
            let sleep = CompioRuntime::sleep(duration);
            let timeout = CompioRuntime::timeout(duration, std::future::pending::<()>());

            // Let the duration pass before either timer is first polled.
            std::thread::sleep(duration * 2);

            assert_eq!(Some(()), sleep.now_or_never());
            assert_eq!(Some(Err(Elapsed(()))), timeout.now_or_never());

            // A deadline too far to represent never fires.
            assert_eq!(None, CompioRuntime::sleep(Duration::MAX).now_or_never());
        });
    }

    #[test]
    fn test_timeout_polls_future_first() {
        let mut rt = CompioRuntime::new(1);
        rt.block_on(async {
            // The deadline has passed by the first poll, but the future is ready, so it wins.
            let res = CompioRuntime::timeout(Duration::ZERO, std::future::ready(1)).now_or_never();
            assert_eq!(Some(Ok(1)), res);

            let res = CompioRuntime::timeout_at(Instant::now(), std::future::ready(2)).now_or_never();
            assert_eq!(Some(Ok(2)), res);
        });
    }
}
