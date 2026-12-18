//! A model of the watch channel: the value, a version that a notifying change increments, the live
//! senders, and the receivers with the version each one has seen.

use std::pin::pin;

use proptest::arbitrary::any;
use proptest::collection::vec;
use proptest::prop_assert;
use proptest::prop_assert_eq;
use proptest::prop_oneof;
use proptest::strategy::Strategy;
use proptest::test_runner::TestCaseError;

use super::Suite;
use super::poll_in_place;
use super::run_property;
use crate::AsyncRuntime;
use crate::watch::SendError;
use crate::watch::Watch;
use crate::watch::WatchReceiver;
use crate::watch::WatchSender;

/// One step on the channel. An index picks a sender or a receiver modulo their count; a step on
/// a sender when none is left does nothing.
#[derive(Debug, Clone)]
enum Op {
    Send(usize, u64),
    /// `send_if_modified()` with a closure that sets the value and returns the flag.
    SendIfModified(usize, u64, bool),
    SendIfDifferent(usize, u64),
    SendIfGreater(usize, u64),
    BorrowSender(usize),
    Borrow(usize),
    BorrowAndUpdate(usize),
    /// `changed()` is awaited when the model says it completes, and polled once otherwise.
    Changed(usize),
    /// `wait_until_ge()` is awaited when the model says it completes, and skipped otherwise.
    WaitUntilGe(usize, u64),
    Subscribe(usize),
    CloneSender(usize),
    DropSender(usize),
    /// Drops a receiver unless it is the last one, so that a send always has a receiver.
    DropReceiver(usize),
}

fn op_strategy() -> impl Strategy<Value = Op> {
    let index = || 0usize..4;
    let value = || 0u64..8;
    prop_oneof![
        3 => (index(), value()).prop_map(|(i, v)| Op::Send(i, v)),
        2 => (index(), value(), any::<bool>()).prop_map(|(i, v, notify)| Op::SendIfModified(i, v, notify)),
        1 => (index(), value()).prop_map(|(i, v)| Op::SendIfDifferent(i, v)),
        1 => (index(), value()).prop_map(|(i, v)| Op::SendIfGreater(i, v)),
        1 => index().prop_map(Op::BorrowSender),
        2 => index().prop_map(Op::Borrow),
        2 => index().prop_map(Op::BorrowAndUpdate),
        3 => index().prop_map(Op::Changed),
        2 => (index(), value()).prop_map(|(i, v)| Op::WaitUntilGe(i, v)),
        1 => index().prop_map(Op::Subscribe),
        1 => index().prop_map(Op::CloneSender),
        1 => index().prop_map(Op::DropSender),
        1 => index().prop_map(Op::DropReceiver),
    ]
}

impl<Rt: AsyncRuntime> Suite<Rt> {
    /// Every handle borrows the latest value. A receiver's `changed()` returns at once for a
    /// version it has not seen and then marks it seen, waits while it has seen the latest one,
    /// and fails once every sender is dropped and it has seen the final value.
    /// `borrow_and_update()` marks the latest version seen, and `borrow_watched()` and a
    /// `wait_until_ge()` that returns at once do not. A new receiver from `subscribe()` has seen
    /// the latest version, and a send fails once every receiver is dropped.
    pub(super) fn test_watch_matches_the_model(rt: &mut Rt) {
        let strategy = (0u64..8, vec(op_strategy(), 0..40));
        run_property(rt, "watch", &strategy, |(init, ops)| Self::check_watch_ops(init, ops));
    }

    async fn check_watch_ops(init: u64, ops: Vec<Op>) -> Result<(), TestCaseError> {
        let (tx, rx) = Rt::Watch::channel(init);
        let mut senders = vec![tx];
        let mut receivers = vec![(rx, 0u64)];
        let mut value = init;
        let mut version = 0u64;

        for op in ops {
            let sender_count = senders.len().max(1);
            let receiver_count = receivers.len();
            match op {
                Op::Send(i, v) => {
                    let Some(tx) = senders.get(i % sender_count) else {
                        continue;
                    };
                    prop_assert_eq!(tx.send(v), Ok(()));
                    value = v;
                    version += 1;
                }
                Op::SendIfModified(i, v, notify) => {
                    let Some(tx) = senders.get(i % sender_count) else {
                        continue;
                    };
                    let notified = tx.send_if_modified(|current| {
                        *current = v;
                        notify
                    });
                    prop_assert_eq!(notified, notify, "send_if_modified() returns the flag");
                    value = v;
                    version += u64::from(notify);
                }
                Op::SendIfDifferent(i, v) => {
                    let Some(tx) = senders.get(i % sender_count) else {
                        continue;
                    };
                    let want = v != value;
                    prop_assert_eq!(tx.send_if_different(v), want, "send_if_different({}) on {}", v, value);
                    if want {
                        value = v;
                        version += 1;
                    }
                }
                Op::SendIfGreater(i, v) => {
                    let Some(tx) = senders.get(i % sender_count) else {
                        continue;
                    };
                    let want = v > value;
                    prop_assert_eq!(tx.send_if_greater(v), want, "send_if_greater({}) on {}", v, value);
                    if want {
                        value = v;
                        version += 1;
                    }
                }
                Op::BorrowSender(i) => {
                    if let Some(tx) = senders.get(i % sender_count) {
                        prop_assert_eq!(*tx.borrow_watched(), value);
                    }
                }
                Op::Borrow(i) => {
                    let (rx, _) = &receivers[i % receiver_count];
                    prop_assert_eq!(*rx.borrow_watched(), value);
                }
                Op::BorrowAndUpdate(i) => {
                    let (rx, seen) = &mut receivers[i % receiver_count];
                    prop_assert_eq!(*rx.borrow_and_update(), value);
                    *seen = version;
                }
                Op::Changed(i) => {
                    let (rx, seen) = &mut receivers[i % receiver_count];
                    if *seen < version {
                        prop_assert_eq!(rx.changed().await, Ok(()), "changed() for an unseen version");
                        *seen = version;
                    } else if senders.is_empty() {
                        prop_assert!(rx.changed().await.is_err(), "changed() after every sender is dropped");
                    } else {
                        let changed = pin!(rx.changed());
                        prop_assert!(poll_in_place(changed).is_pending(), "changed() for a seen version");
                    }
                }
                Op::WaitUntilGe(i, target) => {
                    let (rx, seen) = &mut receivers[i % receiver_count];
                    if value >= target {
                        prop_assert_eq!(rx.wait_until_ge(&target).await, Ok(value));
                    } else if senders.is_empty() {
                        prop_assert!(
                            rx.wait_until_ge(&target).await.is_err(),
                            "the value never reaches {}",
                            target
                        );
                        *seen = version;
                    }
                }
                Op::Subscribe(i) => {
                    if let Some(tx) = senders.get(i % sender_count) {
                        receivers.push((tx.subscribe(), version));
                    }
                }
                Op::CloneSender(i) => {
                    if let Some(tx) = senders.get(i % sender_count) {
                        senders.push(tx.clone());
                    }
                }
                Op::DropSender(i) => {
                    if !senders.is_empty() {
                        senders.remove(i % senders.len());
                    }
                }
                Op::DropReceiver(i) => {
                    if receiver_count > 1 {
                        receivers.remove(i % receiver_count);
                    }
                }
            }
        }

        receivers.clear();
        if let Some(tx) = senders.first() {
            prop_assert_eq!(
                tx.send(value + 1),
                Err(SendError(value + 1)),
                "send() without a receiver"
            );
        }
        Ok(())
    }
}
