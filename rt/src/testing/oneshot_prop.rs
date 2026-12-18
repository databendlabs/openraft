//! A model of the oneshot channel: whether the sender sent, dropped or still holds the value, and
//! whether the receiver is alive.

use std::pin::Pin;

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
use crate::Oneshot;
use crate::OneshotSender;

/// One step on the channel; a step on a handle that is gone does nothing.
#[derive(Debug, Clone, Copy)]
enum Op {
    Send(u64),
    DropSender,
    DropReceiver,
    /// The receiver is awaited when the model says it resolves, and polled once otherwise. A
    /// receiver that resolved is dropped, because a resolved future must not be polled again.
    Receive,
}

fn op_strategy() -> impl Strategy<Value = Op> {
    prop_oneof![
        (0u64..8).prop_map(Op::Send),
        Just(Op::DropSender),
        Just(Op::DropReceiver),
        Just(Op::Receive),
    ]
}

impl<Rt: AsyncRuntime> Suite<Rt> {
    /// A send succeeds exactly while the receiver is alive, and returns the value otherwise.
    /// The receiver resolves to the sent value, or to an error once the sender is dropped without
    /// sending; until then it is pending.
    pub(super) fn test_oneshot_matches_the_model(rt: &mut Rt) {
        let strategy = vec(op_strategy(), 0..8);
        run_property(rt, "oneshot", &strategy, Self::check_oneshot_ops);
    }

    async fn check_oneshot_ops(ops: Vec<Op>) -> Result<(), TestCaseError> {
        let (tx, rx) = Rt::Oneshot::channel::<u64>();
        let mut sender = Some(tx);
        let mut receiver = Some(rx);
        let mut sent = None;

        for op in ops {
            match op {
                Op::Send(value) => {
                    let Some(tx) = sender.take() else {
                        continue;
                    };
                    let result = tx.send(value);
                    if receiver.is_some() {
                        prop_assert_eq!(result, Ok(()));
                        sent = Some(value);
                    } else {
                        prop_assert_eq!(result, Err(value), "the receiver is dropped");
                    }
                }
                Op::DropSender => sender = None,
                Op::DropReceiver => receiver = None,
                Op::Receive => {
                    let Some(rx) = receiver.as_mut() else {
                        continue;
                    };
                    if sender.is_some() {
                        prop_assert!(
                            poll_in_place(Pin::new(rx)).is_pending(),
                            "the receiver resolves before a send"
                        );
                        continue;
                    }
                    let received = receiver.take().expect("a live receiver").await;
                    match sent {
                        Some(value) => prop_assert_eq!(received.ok(), Some(value)),
                        None => prop_assert!(received.is_err(), "the sender is dropped without sending"),
                    }
                }
            }
        }
        Ok(())
    }
}
