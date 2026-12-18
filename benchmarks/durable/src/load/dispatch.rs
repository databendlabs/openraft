//! Hands each arrival to an idle worker, without a lock that every worker polls.
//!
//! The generator thread owns a [`Dispatcher`]: the backlog of arrivals no worker has taken, up to
//! its capacity, and the idle workers, each waiting on a slot of its own. An arrival goes to the
//! longest idle worker, or to the end of the backlog when none is idle, and is refused when the
//! backlog is full. A worker that finishes reports itself idle through [`Arrivals::next()`] and
//! takes the oldest arrival of the backlog, or waits on its slot for the next one.
//!
//! The workers share only the channel they report on. A report takes no lock while the generator
//! is not waiting on the channel, which it does only while the backlog holds arrivals.

use std::collections::VecDeque;
use std::sync::mpsc;
use std::sync::mpsc::RecvTimeoutError;
use std::time::Duration;
use std::time::Instant;

use tokio::sync::oneshot;

/// The generator's side: the backlog and the idle workers.
pub(crate) struct Dispatcher<T> {
    capacity: usize,
    /// Arrivals no worker has taken, oldest first. It is empty while a worker is idle.
    backlog: VecDeque<T>,
    /// The slots of the idle workers, longest idle first.
    idle: VecDeque<oneshot::Sender<T>>,
    /// The slots of the workers that reported themselves idle since the last collection.
    reports: mpsc::Receiver<oneshot::Sender<T>>,
}

/// A worker's side: each worker waits on its own clone for its next arrival.
#[derive(Clone)]
pub(crate) struct Arrivals<T> {
    report: mpsc::Sender<oneshot::Sender<T>>,
}

impl<T> Dispatcher<T> {
    /// A dispatcher with a backlog of `capacity` arrivals, and the handle its workers clone.
    pub(crate) fn new(capacity: usize) -> (Self, Arrivals<T>) {
        let (report, reports) = mpsc::channel();
        let dispatcher = Self {
            capacity,
            backlog: VecDeque::new(),
            idle: VecDeque::new(),
            reports,
        };
        (dispatcher, Arrivals { report })
    }

    /// The number of arrivals that wait for a worker.
    pub(crate) fn backlog(&self) -> usize {
        self.backlog.len()
    }

    /// Give `arrival` to the longest idle worker, or else to the backlog; give it back when the
    /// backlog is full.
    pub(crate) fn offer(&mut self, arrival: T) -> Result<(), T> {
        self.collect();
        let arrival = match self.hand(arrival) {
            Ok(()) => return Ok(()),
            Err(arrival) => arrival,
        };
        if self.backlog.len() >= self.capacity {
            return Err(arrival);
        }
        self.backlog.push_back(arrival);
        Ok(())
    }

    /// Wait for `duration`, and meanwhile give the backlog to the workers that become idle.
    pub(crate) fn wait_for(&mut self, duration: Duration) {
        let deadline = Instant::now() + duration;
        loop {
            self.collect();
            let remaining = deadline.saturating_duration_since(Instant::now());
            if remaining.is_zero() {
                return;
            }
            if self.backlog.is_empty() {
                std::thread::sleep(remaining);
                return;
            }
            match self.reports.recv_timeout(remaining) {
                Ok(slot) => self.report(slot),
                Err(RecvTimeoutError::Timeout) => return,
                // No worker is left to take the backlog.
                Err(RecvTimeoutError::Disconnected) => {
                    std::thread::sleep(remaining);
                    return;
                }
            }
        }
    }

    /// Give the rest of the backlog to the workers as they become idle, then end every worker's
    /// [`Arrivals::next()`].
    pub(crate) fn finish(mut self) {
        self.collect();
        while !self.backlog.is_empty() {
            let Ok(slot) = self.reports.recv() else {
                return;
            };
            self.report(slot);
        }
    }

    /// Take the reports that wait in the channel.
    fn collect(&mut self) {
        while let Ok(slot) = self.reports.try_recv() {
            self.report(slot);
        }
    }

    /// A worker reported itself idle: give it the oldest arrival of the backlog, or keep its slot.
    fn report(&mut self, slot: oneshot::Sender<T>) {
        let Some(arrival) = self.backlog.pop_front() else {
            self.idle.push_back(slot);
            return;
        };
        if let Err(arrival) = slot.send(arrival) {
            self.backlog.push_front(arrival);
        }
    }

    /// Give `arrival` to the longest idle worker; give it back when none is idle.
    fn hand(&mut self, mut arrival: T) -> Result<(), T> {
        while let Some(slot) = self.idle.pop_front() {
            match slot.send(arrival) {
                Ok(()) => return Ok(()),
                // The worker is gone; try the next one.
                Err(back) => arrival = back,
            }
        }
        Err(arrival)
    }
}

impl<T> Arrivals<T> {
    /// Report this worker idle and wait for its next arrival; `None` once the dispatcher is done.
    pub(crate) async fn next(&self) -> Option<T> {
        let (slot, arrival) = oneshot::channel();
        self.report.send(slot).ok()?;
        arrival.await.ok()
    }
}

#[cfg(test)]
mod tests {
    use std::pin::pin;
    use std::task::Poll;

    use futures::executor::block_on;
    use futures::poll;

    use super::*;

    #[test]
    fn an_arrival_goes_to_an_idle_worker_then_to_the_backlog() {
        let (mut dispatcher, arrivals) = Dispatcher::new(2);
        let mut first = pin!(arrivals.next());
        let mut second = pin!(arrivals.next());

        block_on(async {
            assert!(poll!(&mut first).is_pending());
            assert!(poll!(&mut second).is_pending());

            assert_eq!(Ok(()), dispatcher.offer(1));
            assert_eq!(Ok(()), dispatcher.offer(2));
            assert_eq!(
                0,
                dispatcher.backlog(),
                "the idle workers take both, longest idle first"
            );
            assert_eq!(Poll::Ready(Some(1)), poll!(&mut first));
            assert_eq!(Poll::Ready(Some(2)), poll!(&mut second));

            assert_eq!(Ok(()), dispatcher.offer(3));
            assert_eq!(Ok(()), dispatcher.offer(4));
            assert_eq!(2, dispatcher.backlog());
            assert_eq!(Err(5), dispatcher.offer(5), "a full backlog refuses an arrival");
        });
    }

    #[test]
    fn a_worker_that_becomes_idle_takes_the_oldest_arrival() {
        let (mut dispatcher, arrivals) = Dispatcher::new(2);
        dispatcher.offer(1).unwrap();
        dispatcher.offer(2).unwrap();
        let mut worker = pin!(arrivals.next());

        block_on(async {
            assert!(poll!(&mut worker).is_pending());
            dispatcher.wait_for(Duration::from_millis(1));
            assert_eq!(Poll::Ready(Some(1)), poll!(&mut worker));
            assert_eq!(1, dispatcher.backlog());
        });
    }

    #[test]
    fn a_dropped_worker_does_not_lose_an_arrival() {
        let (mut dispatcher, arrivals) = Dispatcher::new(1);
        let mut gone = Box::pin(arrivals.next());
        let mut worker = pin!(arrivals.next());

        block_on(async {
            assert!(poll!(&mut gone).is_pending());
            assert!(poll!(&mut worker).is_pending());
            drop(gone);

            assert_eq!(Ok(()), dispatcher.offer(1));
            assert_eq!(Poll::Ready(Some(1)), poll!(&mut worker));
        });
    }

    #[test]
    fn finish_hands_out_the_backlog_and_ends_the_workers() {
        let (mut dispatcher, arrivals) = Dispatcher::new(1);
        let mut first = pin!(arrivals.next());
        let mut second = pin!(arrivals.next());

        block_on(async {
            assert!(poll!(&mut first).is_pending());
            dispatcher.offer(1).unwrap();
            assert_eq!(Poll::Ready(Some(1)), poll!(&mut first));
            dispatcher.offer(2).unwrap();
            assert!(poll!(&mut second).is_pending());

            dispatcher.finish();
            assert_eq!(Poll::Ready(Some(2)), poll!(&mut second), "finish gives out the backlog");
            assert_eq!(None, arrivals.next().await, "a worker idle after finish gets none");
        });
    }
}
