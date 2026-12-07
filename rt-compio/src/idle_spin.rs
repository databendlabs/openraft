//! Polling for a while after the runtime last ran a task, before it blocks for I/O.
//!
//! When no task is ready, Compio's `block_on()` loop blocks in the kernel until an event or a timer
//! arrives. Waking a blocked thread can cost tens of µs, and more on a VM whose vCPU went idle. A
//! write in Openraft hands work from task to task and thread to thread, so the next event often
//! comes within tens of µs of the last one. [`Spinner`] keeps the loop from blocking for a window
//! after the last task ran: while it stays scheduled, `block_on()` polls the driver without
//! waiting, which also fires due timers. After the window it waits, and the next task that runs
//! wakes it.

use std::cell::Cell;
use std::cell::RefCell;
use std::future::Future;
use std::pin::Pin;
use std::rc::Rc;
use std::sync::Arc;
use std::sync::atomic::AtomicBool;
use std::sync::atomic::Ordering;
use std::task::Context;
use std::task::Poll;
use std::task::Wake;
use std::task::Waker;
use std::time::Duration;
use std::time::Instant;

thread_local! {
    /// The spin state of the [`CompioRuntime`](crate::CompioRuntime) whose `block_on()` this
    /// thread is in, if it spins.
    static CURRENT: RefCell<Option<Rc<IdleSpin>>> = const { RefCell::new(None) };
}

/// The spin window of one `block_on()` call, and when one of its tasks last ran.
pub(crate) struct IdleSpin {
    window: Duration,

    /// When a tracked task, or the future of `block_on()` after a wake-up, last returned from a
    /// poll.
    last_activity: Cell<Instant>,

    /// The waker of the [`Spinner`] once the window has passed; the next activity takes it.
    dormant: RefCell<Option<Waker>>,

    /// When the [`Spinner`] last kept the runtime from blocking.
    last_spin: Cell<Option<Instant>>,
}

impl IdleSpin {
    pub(crate) fn new(window: Duration) -> Rc<Self> {
        Rc::new(Self {
            window,
            last_activity: Cell::new(Instant::now()),
            dormant: RefCell::new(None),
            last_spin: Cell::new(None),
        })
    }

    /// The spin state of the `block_on()` call this thread is in, if it spins.
    pub(crate) fn current() -> Option<Rc<Self>> {
        CURRENT.with(|current| current.borrow().clone())
    }

    /// Make `this` the current spin state of this thread until the returned guard drops.
    pub(crate) fn enter(this: Rc<Self>) -> EnterGuard {
        let previous = CURRENT.with(|current| current.replace(Some(this)));
        EnterGuard { previous }
    }

    /// Record that a task ran just now, and wake the [`Spinner`] if its window had passed.
    fn mark_activity(&self) {
        self.last_activity.set(Instant::now());
        let dormant = self.dormant.borrow_mut().take();
        if let Some(waker) = dormant {
            waker.wake();
        }
    }

    /// When the [`Spinner`] last kept the runtime from blocking, if it has.
    #[cfg(test)]
    pub(crate) fn last_spin(&self) -> Option<Instant> {
        self.last_spin.get()
    }
}

/// Restores the previous spin state of the thread when dropped.
pub(crate) struct EnterGuard {
    previous: Option<Rc<IdleSpin>>,
}

impl Drop for EnterGuard {
    fn drop(&mut self) {
        let previous = self.previous.take();
        CURRENT.with(|current| *current.borrow_mut() = previous);
    }
}

pin_project_lite::pin_project! {
    /// A future whose every poll counts as activity of the runtime: the spin window restarts when
    /// the poll returns.
    pub(crate) struct Tracked<F> {
        #[pin]
        future: F,
        spin: Rc<IdleSpin>,
    }
}

impl<F> Tracked<F> {
    pub(crate) fn new(future: F, spin: Rc<IdleSpin>) -> Self {
        Self { future, spin }
    }
}

impl<F> Future for Tracked<F>
where F: Future
{
    type Output = F::Output;

    fn poll(self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<Self::Output> {
        let this = self.project();
        let output = this.future.poll(cx);
        this.spin.mark_activity();
        output
    }
}

pin_project_lite::pin_project! {
    /// The future of `block_on()`, whose polls count as activity only after it was woken.
    ///
    /// Compio's `block_on()` polls its future on every pass of its loop, woken or not, so counting
    /// every poll would keep the window open for as long as the [`Spinner`] keeps the loop running.
    pub(crate) struct TrackedMain<F> {
        #[pin]
        future: F,
        spin: Rc<IdleSpin>,
        waker: Option<(Arc<WokenFlag>, Waker)>,
    }
}

impl<F> TrackedMain<F> {
    pub(crate) fn new(future: F, spin: Rc<IdleSpin>) -> Self {
        Self {
            future,
            spin,
            waker: None,
        }
    }
}

impl<F> Future for TrackedMain<F>
where F: Future
{
    type Output = F::Output;

    fn poll(self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<Self::Output> {
        let this = self.project();
        let current = this.waker.as_ref().filter(|(flag, _)| flag.inner.will_wake(cx.waker()));
        if current.is_none() {
            // The first poll, or a new waker of the loop: count this poll as a wake-up.
            let flag = Arc::new(WokenFlag {
                woken: AtomicBool::new(true),
                inner: cx.waker().clone(),
            });
            let waker = Waker::from(flag.clone());
            *this.waker = Some((flag, waker));
        }
        let Some((flag, waker)) = this.waker.as_ref() else {
            unreachable!("the waker was just set");
        };

        let woken = flag.woken.swap(false, Ordering::AcqRel);
        let output = this.future.poll(&mut Context::from_waker(waker));
        if woken {
            this.spin.mark_activity();
        }
        output
    }
}

/// A waker that records that it was woken, then wakes the waker it wraps.
pub(crate) struct WokenFlag {
    woken: AtomicBool,
    inner: Waker,
}

impl Wake for WokenFlag {
    fn wake(self: Arc<Self>) {
        self.wake_by_ref();
    }

    fn wake_by_ref(self: &Arc<Self>) {
        self.woken.store(true, Ordering::Release);
        self.inner.wake_by_ref();
    }
}

/// The task that keeps `block_on()` polling the driver through the window after the last activity.
///
/// It never completes; `block_on()` drops it when its future completes.
pub(crate) struct Spinner {
    spin: Rc<IdleSpin>,
}

impl Spinner {
    pub(crate) fn new(spin: Rc<IdleSpin>) -> Self {
        Self { spin }
    }
}

impl Future for Spinner {
    type Output = ();

    fn poll(self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<()> {
        let spin = &self.spin;
        let now = Instant::now();
        if now.saturating_duration_since(spin.last_activity.get()) < spin.window {
            // A task left to run makes `block_on()` poll the driver without waiting.
            spin.last_spin.set(Some(now));
            cx.waker().wake_by_ref();
        } else {
            *spin.dormant.borrow_mut() = Some(cx.waker().clone());
        }
        Poll::Pending
    }
}

#[cfg(test)]
mod tests {
    use std::sync::mpsc;
    use std::time::Duration;
    use std::time::Instant;

    use openraft_rt::AsyncRuntime;

    use super::IdleSpin;
    use crate::CompioRuntime;

    /// Run `f` on a runtime of its own thread, and fail instead of hanging if it does not return
    /// within 10 s.
    fn run_bounded<T>(f: impl FnOnce() -> T + Send + 'static) -> T
    where T: Send + 'static {
        let (tx, rx) = mpsc::channel();
        std::thread::spawn(move || tx.send(f()).unwrap());
        rx.recv_timeout(Duration::from_secs(10)).expect("the runtime did not return within 10 s")
    }

    #[test]
    fn spinning_is_off_unless_a_window_is_set() {
        let mut rt = CompioRuntime::new(1);
        assert!(rt.block_on(async { IdleSpin::current().is_none() }));

        let mut rt = CompioRuntime::new(1).with_idle_spin(Duration::ZERO);
        assert!(
            rt.block_on(async { IdleSpin::current().is_none() }),
            "a zero window spins not"
        );
    }

    #[test]
    fn spinning_stops_after_the_window_and_restarts_when_a_task_runs() {
        let window = Duration::from_millis(20);
        run_bounded(move || {
            let mut rt = CompioRuntime::new(1).with_idle_spin(window);
            rt.block_on(async move {
                let spin = IdleSpin::current().expect("the runtime spins");
                let start = Instant::now();

                // Nothing runs during the sleep, so the spinner stops one window after its start.
                CompioRuntime::sleep(window * 3).await;
                let woke = Instant::now();
                let stopped = spin.last_spin().expect("the spinner kept the runtime awake at the start");
                let spun = stopped.duration_since(start);
                assert!(spun >= window / 2, "spun only {spun:?} of the {window:?} window");
                assert!(spun < window * 2, "spun {spun:?}, past the {window:?} window");

                // The wake-up from the sleep is activity, so the spinner runs again after it.
                CompioRuntime::sleep(Duration::from_millis(1)).await;
                let again = spin.last_spin().unwrap();
                assert!(again > woke, "the spinner did not restart after the task ran");
            });
        });
    }

    #[test]
    fn timers_fire_while_the_runtime_spins() {
        run_bounded(|| {
            // Each wake-up restarts the window, so the runtime spins through the whole loop.
            let mut rt = CompioRuntime::new(1).with_idle_spin(Duration::from_secs(10));
            rt.block_on(async {
                let start = Instant::now();
                for _ in 0..50 {
                    CompioRuntime::sleep(Duration::from_millis(1)).await;
                }
                let spin = IdleSpin::current().unwrap();
                assert!(spin.last_spin().is_some_and(|t| t > start), "the runtime did not spin");
                assert!(start.elapsed() < Duration::from_secs(5));
            });
        });
    }

    #[test]
    fn a_spawned_task_restarts_the_window() {
        let window = Duration::from_millis(20);
        run_bounded(move || {
            let mut rt = CompioRuntime::new(1).with_idle_spin(window);
            rt.block_on(async move {
                let spin = IdleSpin::current().unwrap();

                // The future of `block_on()` waits on the handle, so only the task runs between
                // its two sleeps, and only the task's poll can restart the window there.
                let task = CompioRuntime::spawn(async move {
                    CompioRuntime::sleep(window * 3).await;
                    let ran = Instant::now();
                    CompioRuntime::sleep(window * 3).await;
                    (ran, spin.last_spin().unwrap())
                });
                let (ran, spun) = task.await.unwrap();
                assert!(spun > ran, "the spinner did not run after the task did");
            });
        });
    }
}
