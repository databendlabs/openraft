//! A model of the bounded mpsc channel: a FIFO queue of the sent values, the live senders, the weak
//! senders and the receiver.

use std::collections::VecDeque;
use std::pin::pin;

use proptest::collection::vec;
use proptest::prop_assert;
use proptest::prop_assert_eq;
use proptest::prop_oneof;
use proptest::strategy::Just;
use proptest::strategy::Strategy;
use proptest::test_runner::TestCaseError;

use super::Suite;
use super::poll_in_place;
use super::run_property;
use crate::AsyncRuntime;
use crate::SendError;
use crate::mpsc::Mpsc;
use crate::mpsc::MpscReceiver;
use crate::mpsc::MpscSender;
use crate::mpsc::MpscWeakSender;
use crate::mpsc::TryRecvError;

/// One step on the channel. An index picks a sender or a weak sender modulo their count; a step
/// on a handle that does not exist does nothing.
#[derive(Debug, Clone)]
enum Op {
    /// A sender sends the next value. It is skipped while the channel is full, because a send
    /// future that is dropped after a poll can still deliver its value on Compio.
    Send(usize),
    TryRecv,
    /// `recv()` is awaited when the model says it completes, and polled once otherwise.
    Recv,
    Clone(usize),
    Drop(usize),
    Downgrade(usize),
    Upgrade(usize),
    DropWeak(usize),
    DropReceiver,
}

fn op_strategy() -> impl Strategy<Value = Op> {
    let index = || 0usize..4;
    prop_oneof![
        6 => index().prop_map(Op::Send),
        3 => Just(Op::TryRecv),
        3 => Just(Op::Recv),
        1 => index().prop_map(Op::Clone),
        1 => index().prop_map(Op::Drop),
        1 => index().prop_map(Op::Downgrade),
        1 => index().prop_map(Op::Upgrade),
        1 => index().prop_map(Op::DropWeak),
        1 => Just(Op::DropReceiver),
    ]
}

impl<Rt: AsyncRuntime> Suite<Rt> {
    /// Messages arrive in the order they were sent, none is lost or repeated, `try_recv()` and
    /// `recv()` report an empty or a closed channel as the model does, and a weak sender upgrades
    /// exactly while a sender is alive. After the last sender is dropped, the receiver drains the
    /// queue and then reports the close.
    pub(super) fn test_mpsc_matches_the_model(rt: &mut Rt) {
        let range = Rt::Mpsc::buffer_size_range();
        let capacity = (1usize..=4).prop_filter("a buffer size this runtime accepts", move |n| range.contains(n));
        let strategy = (capacity, vec(op_strategy(), 0..40));
        run_property(rt, "mpsc", &strategy, |(capacity, ops)| {
            Self::check_mpsc_ops(capacity, ops)
        });
    }

    async fn check_mpsc_ops(capacity: usize, ops: Vec<Op>) -> Result<(), TestCaseError> {
        let (tx, rx) = Rt::Mpsc::channel::<u64>(capacity);
        let mut senders = vec![tx];
        let mut weak_senders = Vec::new();
        let mut receiver = Some(rx);
        let mut queue = VecDeque::new();
        let mut next_value = 0u64;

        for op in ops {
            match op {
                Op::Send(i) => {
                    if senders.is_empty() || (receiver.is_some() && queue.len() >= capacity) {
                        continue;
                    }
                    let value = next_value;
                    next_value += 1;
                    let sent = senders[i % senders.len()].send(value).await;
                    if receiver.is_some() {
                        prop_assert_eq!(sent, Ok(()));
                        queue.push_back(value);
                    } else {
                        prop_assert_eq!(sent, Err(SendError(value)), "the receiver is dropped");
                    }
                }
                Op::TryRecv => {
                    let Some(rx) = receiver.as_mut() else {
                        continue;
                    };
                    let want = match queue.pop_front() {
                        Some(value) => Ok(value),
                        None if senders.is_empty() => Err(TryRecvError::Disconnected),
                        None => Err(TryRecvError::Empty),
                    };
                    prop_assert_eq!(rx.try_recv(), want);
                }
                Op::Recv => {
                    let Some(rx) = receiver.as_mut() else {
                        continue;
                    };
                    if queue.is_empty() && !senders.is_empty() {
                        let recv = pin!(rx.recv());
                        prop_assert!(
                            poll_in_place(recv).is_pending(),
                            "recv() completes on an open, empty channel"
                        );
                    } else {
                        prop_assert_eq!(rx.recv().await, queue.pop_front());
                    }
                }
                Op::Clone(i) => {
                    if let Some(sender) = senders.get(i % senders.len().max(1)) {
                        senders.push(sender.clone());
                    }
                }
                Op::Drop(i) => {
                    if !senders.is_empty() {
                        senders.remove(i % senders.len());
                    }
                }
                Op::Downgrade(i) => {
                    if let Some(sender) = senders.get(i % senders.len().max(1)) {
                        weak_senders.push(sender.downgrade());
                    }
                }
                Op::Upgrade(i) => {
                    let Some(weak) = weak_senders.get(i % weak_senders.len().max(1)) else {
                        continue;
                    };
                    let upgraded = weak.upgrade();
                    prop_assert_eq!(upgraded.is_some(), !senders.is_empty(), "upgrade() of a weak sender");
                    senders.extend(upgraded);
                }
                Op::DropWeak(i) => {
                    if !weak_senders.is_empty() {
                        weak_senders.remove(i % weak_senders.len());
                    }
                }
                Op::DropReceiver => {
                    receiver = None;
                    queue.clear();
                }
            }
        }

        senders.clear();
        for weak in &weak_senders {
            prop_assert!(weak.upgrade().is_none(), "upgrade() after the last sender is dropped");
        }
        if let Some(mut rx) = receiver {
            while let Some(value) = queue.pop_front() {
                prop_assert_eq!(rx.recv().await, Some(value));
            }
            prop_assert_eq!(rx.recv().await, None, "recv() after the last sender is dropped");
        }
        Ok(())
    }
}
