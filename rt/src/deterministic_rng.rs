//! Deterministic RNG wrapper for async runtimes.
//!
//! [`DeterministicRng<RT>`] wraps any [`AsyncRuntime`] and replaces its RNG with a
//! deterministic, seed-based [`SmallRng`]. Each runtime instance maintains its own
//! seed counter via task-local storage, ensuring independent deterministic sequences
//! even when multiple runtimes coexist.
//!
//! ## Seed derivation
//!
//! Spawning forms a tree. To avoid seed collisions between parent and child
//! tasks, two different mixing functions are used:
//!
//! - **spawn**: `child.seed = f(parent.seed)`, `parent.seed = g(parent.seed)`
//! - **thread_rng**: uses `parent.seed` directly, `parent.seed = g(parent.seed)`
//!
//! `f` and `g` are both SplitMix64 bijective mixers with different additive
//! constants, so the child's seed tree diverges from the parent's at every fork.

use std::cell::Cell;
use std::fmt::Debug;
use std::future::Future;
use std::io;
use std::pin::pin;
use std::time::Duration;

use openraft_macros::since;
use rand::SeedableRng;
use rand::rngs::SmallRng;

use crate::AsyncRuntime;
use crate::OptionalSend;
use crate::Select2;
use crate::Select3;
use crate::Select4;
use crate::Select5;

/// Golden ratio fractional bits — used by `derive_spawn_seed`.
const GOLDEN_RATIO: u64 = 0x9e3779b97f4a7c15;

/// sqrt(2) fractional bits — used by `advance_seed`.
const SQRT2: u64 = 0x6a09e667f3bcc908;

task_local! {
    static DETSIM_SEED: Cell<u64>;
}

/// SplitMix64 bijective mixer.
///
/// A composition of add, xor-right-shift, and multiply — each a bijection
/// on u64 — producing excellent avalanche (each input bit affects ~half
/// the output bits). The `gamma` constant determines which Weyl sequence
/// the mixer draws from; different gammas yield independent sequences.
fn splitmix64(seed: u64, gamma: u64) -> u64 {
    let z = seed.wrapping_add(gamma);
    let z = (z ^ (z >> 30)).wrapping_mul(0xbf58476d1ce4e5b9);
    let z = (z ^ (z >> 27)).wrapping_mul(0x94d049bb133111eb);
    z ^ (z >> 31)
}

/// Derive the child task's seed from the parent's current seed.
fn derive_spawn_seed(seed: u64) -> u64 {
    splitmix64(seed, GOLDEN_RATIO)
}

/// Advance the parent's seed after a spawn or `thread_rng` call.
fn advance_seed(seed: u64) -> u64 {
    splitmix64(seed, SQRT2)
}

/// Read the current task-local seed, advance it, and return the old value.
fn take_and_advance_seed() -> u64 {
    DETSIM_SEED.with(|c| {
        let seed = c.get();
        c.set(advance_seed(seed));
        seed
    })
}

/// A deterministic RNG wrapper around any [`AsyncRuntime`].
///
/// Replaces the inner runtime's thread-local RNG with a deterministic
/// [`SmallRng`]. Each instance has its own seed counter, stored in
/// task-local storage via `block_on`, so multiple instances produce
/// independent deterministic sequences.
///
/// # Where a seed is set
///
/// [`thread_rng()`](AsyncRuntime::thread_rng) draws from the seed of the current task and panics
/// where none is set. `block_on()` sets this instance's seed for its root future,
/// [`spawn()`](AsyncRuntime::spawn) derives a seed for the spawned task, and [`Self::scope`] sets
/// a given seed for a future. A closure passed to
/// [`spawn_blocking()`](AsyncRuntime::spawn_blocking) runs on another thread without a seed: take
/// the generator in the seeded task and move it into the closure.
///
/// ```
/// use openraft_rt::AsyncRuntime;
/// use openraft_rt::deterministic_rng::DeterministicRng;
/// use rand::RngExt;
///
/// async fn draw_in_blocking_work<RT>() -> u64
/// where RT: AsyncRuntime
/// {
///     let mut rng = DeterministicRng::<RT>::thread_rng();
///     let draw = DeterministicRng::<RT>::spawn_blocking(move || rng.random::<u64>());
///     draw.await.unwrap()
/// }
/// ```
///
/// # Reusing an instance
///
/// A `block_on()` that returns saves the advanced seed, so the next call continues the sequence.
/// A root future that panics saves nothing: after the panic is caught, the next `block_on()`
/// starts again from the seed the failed call started with and repeats its draws. A harness that
/// reuses an instance after a failed case should call [`Self::set_seed`] with the seed it wants
/// for the next case.
#[since(version = "0.10.2", change = "`block_on()` sets its seed only for the root future")]
pub struct DeterministicRng<RT>
where RT: AsyncRuntime
{
    inner: RT,
    seed: u64,
}

impl<RT> DeterministicRng<RT>
where RT: AsyncRuntime
{
    /// Set the seed for this runtime instance.
    ///
    /// Call this before `block_on` to ensure deterministic behavior.
    pub fn set_seed(&mut self, seed: u64) {
        self.seed = seed;
    }

    /// Run a future with the given seed set as the task-local.
    ///
    /// Use this to enter a deterministic RNG context from async code
    /// without needing `block_on`.
    pub fn scope<F>(seed: u64, f: F) -> crate::task_local::TaskLocalFuture<Cell<u64>, F>
    where F: Future {
        DETSIM_SEED.scope(Cell::new(seed), f)
    }
}

impl<RT> Debug for DeterministicRng<RT>
where RT: AsyncRuntime
{
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("DeterministicRng").field("inner", &self.inner).finish()
    }
}

impl<RT> AsyncRuntime for DeterministicRng<RT>
where RT: AsyncRuntime
{
    type JoinError = RT::JoinError;
    type JoinHandle<T: OptionalSend + 'static> = RT::JoinHandle<T>;
    type Sleep = RT::Sleep;
    type Instant = RT::Instant;
    type TimeoutError = RT::TimeoutError;
    type Timeout<R, T: Future<Output = R> + OptionalSend> = RT::Timeout<R, T>;
    type ThreadLocalRng = SmallRng;

    #[inline]
    fn spawn<T>(future: T) -> Self::JoinHandle<T::Output>
    where
        T: Future + OptionalSend + 'static,
        T::Output: OptionalSend + 'static,
    {
        let child_seed = derive_spawn_seed(take_and_advance_seed());
        RT::spawn(DETSIM_SEED.scope(Cell::new(child_seed), future))
    }

    #[inline]
    fn sleep(duration: Duration) -> Self::Sleep {
        RT::sleep(duration)
    }

    #[inline]
    fn sleep_until(deadline: Self::Instant) -> Self::Sleep {
        RT::sleep_until(deadline)
    }

    #[inline]
    fn timeout<R, F>(duration: Duration, future: F) -> Self::Timeout<R, F>
    where F: Future<Output = R> + OptionalSend {
        RT::timeout(duration, future)
    }

    #[inline]
    fn timeout_at<R, F>(deadline: Self::Instant, future: F) -> Self::Timeout<R, F>
    where F: Future<Output = R> + OptionalSend {
        RT::timeout_at(deadline, future)
    }

    fn select2<A, B>(a: A, b: B) -> impl Future<Output = Select2<A::Output, B::Output>> + OptionalSend
    where
        A: Future + OptionalSend,
        B: Future + OptionalSend,
    {
        RT::select2(a, b)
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
        RT::select3(a, b, c)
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
        RT::select4(a, b, c, d)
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
        RT::select5(a, b, c, d, e)
    }

    #[inline]
    fn is_panic(join_error: &Self::JoinError) -> bool {
        RT::is_panic(join_error)
    }

    #[inline]
    fn thread_rng() -> Self::ThreadLocalRng {
        SmallRng::seed_from_u64(take_and_advance_seed())
    }

    type Mpsc = RT::Mpsc;
    type Watch = RT::Watch;
    type Oneshot = RT::Oneshot;
    type Mutex<T: OptionalSend + 'static> = RT::Mutex<T>;

    fn new(threads: usize) -> Self {
        DeterministicRng {
            inner: RT::new(threads),
            seed: 0,
        }
    }

    fn block_on<F, T>(&mut self, future: F) -> T
    where F: Future<Output = T> {
        // The seed is set only while the root future is polled: a task that the inner runtime
        // polls on its own cannot draw from it, and when `RT` is itself a `DeterministicRng`,
        // this scope is inside the inner one, so this instance's seed is the one in effect.
        let mut root = pin!(DETSIM_SEED.scope(Cell::new(self.seed), future));
        let output = self.inner.block_on(root.as_mut());
        if let Some(seed) = root.as_mut().take_value() {
            self.seed = seed.get();
        }
        output
    }

    fn spawn_blocking<F, T>(f: F) -> impl Future<Output = Result<T, io::Error>> + Send
    where
        F: FnOnce() -> T + Send + 'static,
        T: Send + 'static,
    {
        RT::spawn_blocking(f)
    }
}
