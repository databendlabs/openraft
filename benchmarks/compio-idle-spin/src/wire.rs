//! A simulated network link that delivers each message a fixed delay after it was sent.

use std::cmp::Ordering;
use std::collections::BinaryHeap;
use std::hint::spin_loop;
use std::sync::Arc;
use std::sync::atomic::AtomicBool;
use std::sync::atomic::Ordering as AtomicOrdering;
use std::sync::mpsc;
use std::sync::mpsc::TryRecvError;
use std::thread::JoinHandle;
use std::time::Duration;
use std::time::Instant;

/// Sends one message into the channel of its receiver.
type Delivery = Box<dyn FnOnce() + Send>;

/// Where messages between nodes go: straight into the receiver's channel, or through a thread
/// that hands each one over `delay` after it was sent.
///
/// The thread spins instead of sleeping: `thread::sleep()` overshoots by tens of µs on a VM, as
/// much as the delays it would simulate. It hands a message over by sending it into the
/// receiver's channel, so a blocked receiver is woken by another thread at the moment of arrival,
/// as a packet arriving on a socket wakes it.
#[derive(Clone)]
pub struct Wire {
    delay: Duration,
    queue: Option<mpsc::Sender<(Instant, Delivery)>>,
}

/// The thread of a delayed [`Wire`]; [`WireThread::stop`] ends it.
pub struct WireThread {
    stop: Arc<AtomicBool>,
    handle: JoinHandle<()>,
}

impl Wire {
    /// A wire that hands each message over at once, on the sending thread.
    pub fn direct() -> Self {
        Wire {
            delay: Duration::ZERO,
            queue: None,
        }
    }

    /// A wire whose thread hands each message over `delay` after it was sent.
    pub fn delayed(delay: Duration) -> (Self, WireThread) {
        let (queue, sent) = mpsc::channel();
        let stop = Arc::new(AtomicBool::new(false));
        let handle = {
            let stop = stop.clone();
            std::thread::spawn(move || deliver_on_time(sent, &stop))
        };
        let wire = Wire {
            delay,
            queue: Some(queue),
        };
        (wire, WireThread { stop, handle })
    }

    /// Hand a message over through `deliver`, which sends it into the receiver's channel.
    pub fn send<F>(&self, deliver: F)
    where F: FnOnce() + Send + 'static {
        match &self.queue {
            None => deliver(),
            Some(queue) => {
                // The thread has stopped only after the run, when nothing waits for the message.
                let _ = queue.send((Instant::now() + self.delay, Box::new(deliver)));
            }
        }
    }
}

impl WireThread {
    /// Stop the thread and drop the messages it has not handed over yet.
    pub fn stop(self) {
        self.stop.store(true, AtomicOrdering::Release);
        self.handle.join().unwrap();
    }
}

/// A message waiting in the wire, ordered by when it is due, then by when it was sent.
struct Pending {
    due: Instant,
    seq: u64,
    deliver: Delivery,
}

impl PartialEq for Pending {
    fn eq(&self, other: &Self) -> bool {
        (self.due, self.seq) == (other.due, other.seq)
    }
}

impl Eq for Pending {}

impl PartialOrd for Pending {
    fn partial_cmp(&self, other: &Self) -> Option<Ordering> {
        Some(self.cmp(other))
    }
}

impl Ord for Pending {
    /// Reversed, so that the max-heap `BinaryHeap` pops the earliest message first.
    fn cmp(&self, other: &Self) -> Ordering {
        (other.due, other.seq).cmp(&(self.due, self.seq))
    }
}

fn deliver_on_time(sent: mpsc::Receiver<(Instant, Delivery)>, stop: &AtomicBool) {
    let mut pending = BinaryHeap::new();
    let mut seq = 0;
    while !stop.load(AtomicOrdering::Acquire) {
        loop {
            match sent.try_recv() {
                Ok((due, deliver)) => {
                    pending.push(Pending { due, seq, deliver });
                    seq += 1;
                }
                Err(TryRecvError::Empty | TryRecvError::Disconnected) => break,
            }
        }
        let now = Instant::now();
        while pending.peek().is_some_and(|p| p.due <= now) {
            let Some(p) = pending.pop() else { break };
            (p.deliver)();
        }
        spin_loop();
    }
}

#[cfg(test)]
mod tests {
    use std::sync::mpsc;
    use std::time::Duration;
    use std::time::Instant;

    use super::Wire;

    #[test]
    fn a_delayed_wire_hands_messages_over_in_order_after_the_delay() {
        let delay = Duration::from_millis(2);
        let (wire, thread) = Wire::delayed(delay);
        let (tx, rx) = mpsc::channel();
        let sent = Instant::now();
        for i in 0..10 {
            let tx = tx.clone();
            wire.send(move || tx.send((i, Instant::now())).unwrap());
        }
        let received: Vec<_> = (0..10).map(|_| rx.recv_timeout(Duration::from_secs(5)).unwrap()).collect();
        thread.stop();

        let order: Vec<_> = received.iter().map(|(i, _)| *i).collect();
        assert_eq!(order, (0..10).collect::<Vec<_>>());
        for (_, at) in received {
            assert!(at.duration_since(sent) >= delay, "a message arrived early");
        }
    }

    #[test]
    fn a_direct_wire_hands_messages_over_at_once() {
        let (tx, rx) = mpsc::channel();
        Wire::direct().send(move || tx.send(1).unwrap());
        assert_eq!(rx.try_recv(), Ok(1));
    }
}
