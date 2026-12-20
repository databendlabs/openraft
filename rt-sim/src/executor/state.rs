//! The executor state: virtual time, tasks, the run queue, timers and the trace.

use std::collections::BTreeMap;
use std::collections::HashSet;
use std::collections::VecDeque;
use std::task::Waker;

use openraft_rt::BoxFuture;

use crate::Schedule;
use crate::executor::EPOCH_NANOS;
use crate::executor::MAIN_TASK;
use crate::executor::TaskId;

/// Polls allowed while virtual time stands still before the executor reports a busy loop.
const MAX_POLLS_PER_INSTANT: u64 = 100_000;

/// Sets the draw numbers of [`Schedule::Random`] apart from those of `thread_rng()`, which stay
/// below it.
const SCHEDULE_STREAM: u64 = 1 << 63;

pub(crate) struct State {
    /// Virtual time in nanoseconds.
    pub(crate) now: u64,
    /// The task being polled; `None` while the executor itself fires timers.
    pub(super) current: Option<TaskId>,
    pub(super) next_task_id: TaskId,
    next_timer_seq: u64,

    run_queue: VecDeque<TaskId>,
    /// Exactly the IDs in `run_queue`. Never iterated: only `pop_runnable` determines poll order.
    queued: HashSet<TaskId>,

    /// `None` while the task is out of the map being polled.
    pub(super) tasks: BTreeMap<TaskId, Option<BoxFuture<'static, ()>>>,

    pub(super) timers: BTreeMap<(u64, u64), Waker>,

    pub(super) seed: u64,
    rng_draws: u64,

    pub(super) schedule: Schedule,
    /// Draws made for [`Schedule::Random`].
    schedule_draws: u64,

    /// Polls since the clock last advanced or the current `block_on` started, whichever is later.
    pub(super) polls_at_instant: u64,
    /// Whether events are recorded; formatting every poll is too costly to leave on by default.
    pub(super) record: bool,
    pub(super) trace: Vec<String>,
}

impl State {
    pub(super) fn new(seed: u64) -> Self {
        State {
            now: EPOCH_NANOS,
            current: None,
            next_task_id: MAIN_TASK + 1,
            next_timer_seq: 0,
            run_queue: VecDeque::new(),
            queued: HashSet::new(),
            tasks: BTreeMap::new(),
            timers: BTreeMap::new(),
            seed,
            rng_draws: 0,
            schedule: Schedule::Fifo,
            schedule_draws: 0,
            polls_at_instant: 0,
            record: false,
            trace: Vec::new(),
        }
    }

    /// Appends an event to the trace. The event is only formatted while recording.
    pub(super) fn trace(&mut self, event: impl FnOnce(&Self) -> String) {
        if self.record {
            let event = event(self);
            self.trace.push(event);
        }
    }

    pub(super) fn who(&self) -> String {
        match self.current {
            Some(id) => format!("t{id}"),
            None => "exec".to_string(),
        }
    }

    pub(super) fn enqueue(&mut self, id: TaskId) -> bool {
        if !self.queued.insert(id) {
            return false;
        }
        self.run_queue.push_back(id);
        true
    }

    pub(super) fn wake(&mut self, id: TaskId) {
        // `MAIN_TASK` is never in `tasks`, because `block_on` holds the main future. Any other id
        // is missing when a waker outlives its task. For example, `drop_tasks` takes every task out
        // of `tasks` before dropping them, and dropping one task wakes another by closing a channel
        // that the other task waits on. Ignoring such a wake keeps a task that no longer exists out
        // of the run queue and the trace.
        if id != MAIN_TASK && !self.tasks.contains_key(&id) {
            return;
        }
        if self.enqueue(id) {
            self.trace(|st| format!("wake t{id} by {}", st.who()));
        }
    }

    /// Takes the next task to poll: the first in the run queue, or under [`Schedule::Random`], one
    /// drawn from it.
    pub(super) fn pop_runnable(&mut self) -> Option<TaskId> {
        let index = match self.schedule {
            Schedule::Fifo => 0,
            Schedule::Random => self.draw_index(self.run_queue.len())?,
        };
        let id = self.run_queue.remove(index)?;
        self.queued.remove(&id);
        Some(id)
    }

    /// Orders timers that fire at the same instant: under [`Schedule::Random`], in an order drawn
    /// from the seed, and otherwise as they are.
    pub(super) fn order_due_timers<T>(&mut self, due: &mut [T]) {
        if self.schedule != Schedule::Random {
            return;
        }
        // Fisher-Yates: each position takes one of the items not placed yet.
        for last in (1..due.len()).rev() {
            if let Some(pick) = self.draw_index(last + 1) {
                due.swap(last, pick);
            }
        }
    }

    /// Draws an index below `len` for [`Schedule::Random`]; `None` if `len` is 0. A single choice
    /// consumes no draw.
    fn draw_index(&mut self, len: usize) -> Option<usize> {
        if len <= 1 {
            return (len == 1).then_some(0);
        }
        let draw = self.schedule_draws;
        self.schedule_draws += 1;
        let value = splitmix64(self.seed ^ splitmix64(draw | SCHEDULE_STREAM));
        // The high bits of `value * len` spread the draws evenly over `0..len`.
        Some(((u128::from(value) * len as u128) >> 64) as usize)
    }

    pub(super) fn clear_runnable(&mut self) {
        self.run_queue.clear();
        self.queued.clear();
    }

    pub(super) fn begin_poll(&mut self, id: TaskId) {
        self.current = Some(id);
        self.polls_at_instant += 1;
        if self.polls_at_instant > MAX_POLLS_PER_INSTANT {
            panic!(
                "rt-sim: {} polls at virtual time {}ns without time advancing: a task is busy-looping",
                MAX_POLLS_PER_INSTANT,
                self.now - EPOCH_NANOS
            );
        }
        self.trace(|st| format!("poll t{id} @{}", st.now - EPOCH_NANOS));
    }

    /// Returns the sequence number of a new timer. Timers sharing a deadline fire in this order.
    pub(crate) fn new_timer_seq(&mut self) -> u64 {
        let seq = self.next_timer_seq;
        self.next_timer_seq += 1;
        seq
    }

    /// Makes the timer `(deadline, seq)` wake `waker`, and adds the timer if it is not pending.
    pub(crate) fn set_timer(&mut self, deadline: u64, seq: u64, waker: &Waker) {
        let replaced = self.timers.insert((deadline, seq), waker.clone());
        if replaced.is_none() {
            self.trace(|st| format!("timer+ ({},{seq}) by {}", deadline - EPOCH_NANOS, st.who()));
        }
    }

    /// Removes a timer that has not fired yet.
    pub(crate) fn cancel_timer(&mut self, deadline: u64, seq: u64) {
        if self.timers.remove(&(deadline, seq)).is_some() {
            self.trace(|st| format!("timer- ({},{seq}) by {}", deadline - EPOCH_NANOS, st.who()));
        }
    }

    /// A seed for one `thread_rng()` call, derived from the runtime seed and the draw count.
    pub(crate) fn next_rng_seed(&mut self) -> u64 {
        let draw = self.rng_draws;
        self.rng_draws += 1;
        self.trace(|st| format!("rng #{draw} by {}", st.who()));
        splitmix64(self.seed ^ splitmix64(draw))
    }
}

/// SplitMix64, the same mixer `openraft_rt::deterministic_rng` uses.
fn splitmix64(seed: u64) -> u64 {
    let z = seed.wrapping_add(0x9e3779b97f4a7c15);
    let z = (z ^ (z >> 30)).wrapping_mul(0xbf58476d1ce4e5b9);
    let z = (z ^ (z >> 27)).wrapping_mul(0x94d049bb133111eb);
    z ^ (z >> 31)
}

#[cfg(test)]
mod tests {
    use std::future::poll_fn;
    use std::future::ready;
    use std::task::Poll;

    use super::MAX_POLLS_PER_INSTANT;
    use crate::executor::Shared;
    use crate::executor::block_on;

    #[test]
    fn duplicate_wakes_keep_the_first_fifo_position() {
        let shared = Shared::new(0);
        shared.set_record(true);

        #[cfg(feature = "sim-log")]
        tracing::info!("Wake t0 on both sides of enqueueing t2; poll t0 in its first FIFO position");
        {
            let mut repoll = false;
            let root = poll_fn(|cx| {
                if repoll {
                    return Poll::Ready(());
                }
                repoll = true;
                shared.spawn(Box::pin(ready(())));
                cx.waker().wake_by_ref();
                shared.spawn(Box::pin(ready(())));
                cx.waker().wake_by_ref();
                Poll::Pending
            });
            block_on(&shared, root);
        }

        #[cfg(feature = "sim-log")]
        tracing::info!("Drain t2 ahead of the next root and verify the wake and poll trace order");
        {
            block_on(&shared, ready(()));
            assert_eq!(shared.take_trace(), [
                "block_on",
                "poll t0 @0",
                "spawn t1 by t0",
                "wake t0 by t0",
                "spawn t2 by t0",
                "poll t1 @0",
                "ready t1",
                "poll t0 @0",
                "ready t0",
                "block_on",
                "poll t2 @0",
                "ready t2",
                "poll t0 @0",
                "ready t0",
            ]);
        }
    }

    #[test]
    fn teardown_clears_runnable_membership() {
        let shared = Shared::new(0);

        #[cfg(feature = "sim-log")]
        tracing::info!("Leave t1 and a self-woken t0 queued when the root completes");
        {
            let root = poll_fn(|cx| {
                shared.spawn(Box::pin(ready(())));
                cx.waker().wake_by_ref();
                Poll::Ready(())
            });
            block_on(&shared, root);
        }

        #[cfg(feature = "sim-log")]
        tracing::info!("Tear down the runtime and check both runnable structures are empty");
        {
            shared.drop_tasks();
            let mut st = shared.lock();
            assert_eq!(st.pop_runnable(), None);
            assert!(st.queued.is_empty());
        }
    }

    #[test]
    fn completed_root_runs_do_not_share_a_poll_allowance() {
        let shared = Shared::new(0);
        #[cfg(feature = "sim-log")]
        tracing::info!(
            runs = MAX_POLLS_PER_INSTANT + 1,
            "Complete root runs without advancing time"
        );
        {
            for _ in 0..=MAX_POLLS_PER_INSTANT {
                block_on(&shared, ready(()));
            }
        }
    }

    #[test]
    #[should_panic(expected = "a task is busy-looping")]
    fn one_root_run_still_panics_on_a_busy_loop() {
        let shared = Shared::new(0);
        #[cfg(feature = "sim-log")]
        tracing::info!(
            MAX_POLLS_PER_INSTANT,
            "Wake a pending root on every poll until the guard trips"
        );
        {
            let mut polls = 0;
            let busy_loop = poll_fn(|cx| {
                polls += 1;
                assert!(
                    polls <= MAX_POLLS_PER_INSTANT,
                    "the poll allowance did not stop the run"
                );
                cx.waker().wake_by_ref();
                Poll::<()>::Pending
            });
            block_on(&shared, busy_loop);
        }
    }
}
