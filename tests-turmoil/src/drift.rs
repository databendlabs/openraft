//! Clock drift: [`DriftingClock`] wraps the fuzzer's runtime, so that the clock of each host runs
//! at a rate of its own.
//!
//! openraft reads time only through its runtime: `Instant::now()`, sleeps and timeouts. A task in
//! [`DriftingClock::scope`] with a [`Drift`] of `ppm` sees `1 + ppm / 1_000_000` seconds pass for
//! each second of simulated time, from the instant its host started, and its sleeps and timeouts
//! last as long as its clock says. A task spawned through the runtime inherits the drift of the
//! task that spawned it. Code outside a scope, such as the harness, sees the simulated time.
//!
//! The drift is a rate, with no offset: openraft compares instants only within one process, so
//! an offset between two hosts' clocks changes nothing. A host without drift runs outside any
//! scope, so every reading and every wait is the simulated one, and a run without drift is the
//! run before this wrapper existed. A scope costs a task-local swap on every poll of its tasks.

use std::fmt;
use std::future::Future;
use std::io;
use std::ops::Add;
use std::ops::AddAssign;
use std::ops::Sub;
use std::ops::SubAssign;
use std::time::Duration;

use openraft_rt::AsyncRuntime;
use openraft_rt::Instant;
use openraft_rt::OptionalSend;
use openraft_rt::Select2;
use openraft_rt::Select3;
use openraft_rt::Select4;
use openraft_rt::Select5;
use openraft_rt::deterministic_rng::DeterministicRng;
use openraft_rt_tokio::TokioInstant;
use openraft_rt_tokio::TokioRuntime;

/// The runtime that [`DriftingClock`] wraps.
type Inner = DeterministicRng<TokioRuntime>;

const MILLION: i128 = 1_000_000;

tokio::task_local! {
    static DRIFT: Drift;
}

/// The clock of one host: it runs `ppm` parts per million fast, or slow when `ppm` is negative,
/// from `anchor`, the simulated instant at which the host started.
#[derive(Debug, Clone, Copy)]
pub struct Drift {
    anchor: TokioInstant,
    ppm: i64,
}

impl Drift {
    /// A clock that starts now and runs `ppm` parts per million fast.
    ///
    /// # Panics
    ///
    /// If `ppm` is not above `-1_000_000`: a clock must move forward.
    pub fn starting_now(ppm: i64) -> Self {
        assert!(i128::from(ppm) > -MILLION, "a clock must move forward: ppm={ppm}");
        Self {
            anchor: TokioInstant::now(),
            ppm,
        }
    }

    /// Scale a span of simulated time to this clock.
    fn to_local(self, real: Duration) -> Duration {
        scale(real, MILLION + i128::from(self.ppm), MILLION)
    }

    /// Scale a span of this clock to simulated time.
    fn to_real(self, local: Duration) -> Duration {
        scale(local, MILLION, MILLION + i128::from(self.ppm))
    }

    /// The instant of this clock at the simulated instant `real`.
    fn local_instant(self, real: TokioInstant) -> TokioInstant {
        if real >= self.anchor {
            self.anchor + self.to_local(real - self.anchor)
        } else {
            self.anchor - self.to_local(self.anchor - real)
        }
    }

    /// The simulated instant at which this clock reads `local`.
    fn real_instant(self, local: TokioInstant) -> TokioInstant {
        if local >= self.anchor {
            self.anchor + self.to_real(local - self.anchor)
        } else {
            self.anchor - self.to_real(self.anchor - local)
        }
    }
}

/// `duration * num / den`, rounded down, and saturated at [`Duration::MAX`].
fn scale(duration: Duration, num: i128, den: i128) -> Duration {
    let nanos = duration.as_nanos() as i128 * num / den;
    match u64::try_from(nanos / 1_000_000_000) {
        Ok(secs) => Duration::new(secs, (nanos % 1_000_000_000) as u32),
        Err(_) => Duration::MAX,
    }
}

/// The drift of the current task, if it runs in a [`DriftingClock::scope`].
fn current_drift() -> Option<Drift> {
    DRIFT.try_with(|drift| *drift).ok()
}

/// A span of the current task's clock, as simulated time.
fn real_duration(local: Duration) -> Duration {
    current_drift().map_or(local, |drift| drift.to_real(local))
}

/// An instant of the current task's clock, as a simulated instant.
fn real_instant(local: DriftInstant) -> TokioInstant {
    current_drift().map_or(local.0, |drift| drift.real_instant(local.0))
}

/// An instant of the clock of the task that reads it; see [`DriftingClock`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub struct DriftInstant(TokioInstant);

impl Add<Duration> for DriftInstant {
    type Output = Self;

    fn add(self, rhs: Duration) -> Self {
        Self(self.0 + rhs)
    }
}

impl AddAssign<Duration> for DriftInstant {
    fn add_assign(&mut self, rhs: Duration) {
        self.0 += rhs;
    }
}

impl Sub<Duration> for DriftInstant {
    type Output = Self;

    fn sub(self, rhs: Duration) -> Self {
        Self(self.0 - rhs)
    }
}

impl Sub<Self> for DriftInstant {
    type Output = Duration;

    fn sub(self, rhs: Self) -> Duration {
        self.0 - rhs.0
    }
}

impl SubAssign<Duration> for DriftInstant {
    fn sub_assign(&mut self, rhs: Duration) {
        self.0 -= rhs;
    }
}

impl Instant for DriftInstant {
    fn now() -> Self {
        let real = TokioInstant::now();
        Self(current_drift().map_or(real, |drift| drift.local_instant(real)))
    }

    fn checked_add(&self, duration: Duration) -> Option<Self> {
        self.0.checked_add(duration).map(Self)
    }

    fn checked_sub(&self, duration: Duration) -> Option<Self> {
        self.0.checked_sub(duration).map(Self)
    }
}

/// The fuzzer's runtime: [`DeterministicRng`] over Tokio, with the clock of each host drifting as
/// its [`Drift`] says.
pub struct DriftingClock {
    inner: Inner,
}

impl DriftingClock {
    /// Run `future`, and every task it spawns through the runtime, with the clock `drift`.
    pub fn scope<F>(drift: Drift, future: F) -> tokio::task::futures::TaskLocalFuture<Drift, F>
    where F: Future {
        DRIFT.scope(drift, future)
    }

    /// Run `future`, and every task it spawns through the runtime, on a clock that starts now and
    /// runs `ppm` parts per million fast. With `ppm` 0, `future` runs outside any scope, on the
    /// simulated time, and pays nothing for the wrapper.
    pub async fn run<F>(ppm: i64, future: F) -> F::Output
    where F: Future {
        match ppm {
            0 => future.await,
            _ => DRIFT.scope(Drift::starting_now(ppm), future).await,
        }
    }

    /// Run `future` on the clock of the current task, for a task spawned with `tokio::spawn()`,
    /// which inherits no task-local value.
    pub fn inherit<F>(future: F) -> impl Future<Output = F::Output>
    where F: Future {
        let drift = current_drift();
        async move {
            match drift {
                Some(drift) => DRIFT.scope(drift, future).await,
                None => future.await,
            }
        }
    }
}

impl fmt::Debug for DriftingClock {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("DriftingClock").field("inner", &self.inner).finish()
    }
}

impl AsyncRuntime for DriftingClock {
    type JoinError = <Inner as AsyncRuntime>::JoinError;
    type JoinHandle<T: OptionalSend + 'static> = <Inner as AsyncRuntime>::JoinHandle<T>;
    type Sleep = <Inner as AsyncRuntime>::Sleep;
    type Instant = DriftInstant;
    type TimeoutError = <Inner as AsyncRuntime>::TimeoutError;
    type Timeout<R, T: Future<Output = R> + OptionalSend> = <Inner as AsyncRuntime>::Timeout<R, T>;
    type ThreadLocalRng = <Inner as AsyncRuntime>::ThreadLocalRng;

    fn spawn<T>(future: T) -> Self::JoinHandle<T::Output>
    where
        T: Future + OptionalSend + 'static,
        T::Output: OptionalSend + 'static,
    {
        match current_drift() {
            Some(drift) => Inner::spawn(DRIFT.scope(drift, future)),
            None => Inner::spawn(future),
        }
    }

    fn sleep(duration: Duration) -> Self::Sleep {
        Inner::sleep(real_duration(duration))
    }

    fn sleep_until(deadline: Self::Instant) -> Self::Sleep {
        Inner::sleep_until(real_instant(deadline))
    }

    fn timeout<R, F>(duration: Duration, future: F) -> Self::Timeout<R, F>
    where F: Future<Output = R> + OptionalSend {
        Inner::timeout(real_duration(duration), future)
    }

    fn timeout_at<R, F>(deadline: Self::Instant, future: F) -> Self::Timeout<R, F>
    where F: Future<Output = R> + OptionalSend {
        Inner::timeout_at(real_instant(deadline), future)
    }

    fn select2<A, B>(a: A, b: B) -> impl Future<Output = Select2<A::Output, B::Output>> + OptionalSend
    where
        A: Future + OptionalSend,
        B: Future + OptionalSend,
    {
        Inner::select2(a, b)
    }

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
        Inner::select3(a, b, c)
    }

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
        Inner::select4(a, b, c, d)
    }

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
        Inner::select5(a, b, c, d, e)
    }

    fn is_panic(join_error: &Self::JoinError) -> bool {
        Inner::is_panic(join_error)
    }

    fn thread_rng() -> Self::ThreadLocalRng {
        Inner::thread_rng()
    }

    type Mpsc = <Inner as AsyncRuntime>::Mpsc;
    type Watch = <Inner as AsyncRuntime>::Watch;
    type Oneshot = <Inner as AsyncRuntime>::Oneshot;
    type Mutex<T: OptionalSend + 'static> = <Inner as AsyncRuntime>::Mutex<T>;

    fn new(threads: usize) -> Self {
        Self {
            inner: Inner::new(threads),
        }
    }

    fn block_on<F, T>(&mut self, future: F) -> T
    where F: Future<Output = T> {
        self.inner.block_on(future)
    }

    fn spawn_blocking<F, T>(f: F) -> impl Future<Output = Result<T, io::Error>> + Send
    where
        F: FnOnce() -> T + Send + 'static,
        T: Send + 'static,
    {
        Inner::spawn_blocking(f)
    }
}

#[cfg(test)]
mod tests {
    use std::time::Duration;

    use openraft_rt::AsyncRuntime;
    use openraft_rt::Instant;
    use openraft_rt::deterministic_rng::DeterministicRng;
    use openraft_rt_tokio::TokioRuntime;

    use super::Drift;
    use super::DriftInstant;
    use super::DriftingClock;
    use super::scale;

    #[test]
    fn scale_rounds_down_and_saturates() {
        assert_eq!(
            Duration::from_millis(1_001),
            scale(Duration::from_secs(1), 1_001_000, 1_000_000)
        );
        assert_eq!(
            Duration::from_nanos(999),
            scale(Duration::from_nanos(1_000), 999_999, 1_000_000)
        );
        assert_eq!(Duration::MAX, scale(Duration::MAX, 2, 1));
    }

    /// A clock 10% fast sees 1.1 s pass in each simulated second, and so does a task it spawns.
    /// Its one-second sleep ends after 1/1.1 simulated seconds, which Tokio's timer rounds up to
    /// the next millisecond.
    #[tokio::test(start_paused = true)]
    async fn a_fast_clock_reads_and_waits_on_its_own_time() {
        DriftingClock::scope(Drift::starting_now(100_000), async move {
            let start = DriftInstant::now();
            tokio::time::sleep(Duration::from_secs(1)).await;
            assert_eq!(Duration::from_millis(1_100), DriftInstant::now() - start);

            // The inner runtime's spawn draws a seed for the task.
            let elapsed = DeterministicRng::<TokioRuntime>::scope(1, async {
                let spawned = DriftingClock::spawn(async move {
                    let start = DriftInstant::now();
                    tokio::time::sleep(Duration::from_secs(10)).await;
                    DriftInstant::now() - start
                });
                spawned.await.unwrap()
            })
            .await;
            assert_eq!(Duration::from_secs(11), elapsed);

            let before_sleep = tokio::time::Instant::now();
            DriftingClock::sleep(Duration::from_secs(1)).await;
            let slept = before_sleep.elapsed();
            assert!(
                Duration::from_nanos(909_090_909) <= slept && slept <= Duration::from_millis(910),
                "slept {slept:?}"
            );
        })
        .await;
    }

    /// Without a scope, and with a drift of 0, the clock is the simulated one.
    #[tokio::test(start_paused = true)]
    async fn no_drift_is_the_simulated_clock() {
        let start = DriftInstant::now();
        tokio::time::sleep(Duration::from_secs(3)).await;
        assert_eq!(Duration::from_secs(3), DriftInstant::now() - start);

        DriftingClock::scope(Drift::starting_now(0), async move {
            let start = DriftInstant::now();
            let before = tokio::time::Instant::now();
            DriftingClock::sleep(Duration::from_millis(1_234)).await;
            assert_eq!(Duration::from_millis(1_234), before.elapsed());
            assert_eq!(Duration::from_millis(1_234), DriftInstant::now() - start);
        })
        .await;
    }

    /// A deadline of a slow clock maps to a later simulated instant, and an instant before the
    /// clock's start maps back to itself.
    #[tokio::test(start_paused = true)]
    async fn a_slow_clock_deadline_is_later_in_simulated_time() {
        DriftingClock::scope(Drift::starting_now(-500_000), async move {
            let before = tokio::time::Instant::now();
            let deadline = DriftInstant::now() + Duration::from_secs(1);
            DriftingClock::sleep_until(deadline).await;
            assert_eq!(Duration::from_secs(2), before.elapsed());

            let earlier = DriftInstant::now() - Duration::from_secs(5);
            let drift = Drift::starting_now(-500_000);
            assert_eq!(earlier.0, drift.local_instant(drift.real_instant(earlier.0)));
        })
        .await;
    }
}
