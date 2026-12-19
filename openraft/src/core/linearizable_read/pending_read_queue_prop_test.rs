//! A property test of [`PendingReadQueue`] against a model list of reads.
//!
//! A read answered before a quorum acknowledgement newer than its threshold returns stale data,
//! and a read that the queue drops without an answer hangs its client. The test interleaves
//! pushes, expiries, acknowledgements and the loss of leadership, with times and heartbeat rounds
//! from small ranges so that ties are common. After each step it checks every read's channel.

use std::time::Duration;

use proptest::option;
use proptest::prop_assert;
use proptest::prop_assert_eq;
use proptest::prop_oneof;
use proptest::proptest;
use proptest::strategy::Just;
use proptest::strategy::Strategy;
use proptest::test_runner::TestCaseError;
use tokio::sync::oneshot::error::TryRecvError;

use super::PendingRead;
use super::PendingReadQueue;
use crate::engine::testing::UTConfig;
use crate::engine::testing::log_id;
use crate::errors::ForwardToLeader;
use crate::errors::LinearizableReadError;
use crate::proposer::SendStamp;
use crate::raft::linearizable_read::Linearizer;
use crate::type_config::TypeConfigExt;
use crate::type_config::alias::InstantOf;
use crate::type_config::alias::LogIdOf;
use crate::type_config::alias::OneshotReceiverOf;

type C = UTConfig;
type ReadResult = Result<Linearizer<C>, LinearizableReadError<C>>;

/// The error that expiry answers a read with.
fn expired() -> ForwardToLeader<C> {
    ForwardToLeader::new(1, ())
}

/// The error that the loss of leadership answers every read with.
fn lost() -> ForwardToLeader<C> {
    ForwardToLeader::new(2, ())
}

#[derive(Debug, Clone)]
enum Step {
    /// Queue a read whose threshold is the stamp at `time` in heartbeat `round`, with a deadline
    /// at `deadline`, or none.
    Push {
        time: u64,
        round: u64,
        deadline: Option<u64>,
    },
    /// Expire the reads whose deadline is at or before `now`.
    Expire { now: u64 },
    /// A quorum acknowledged the stamp at `time` in heartbeat `round`, and the state machine has
    /// applied the log up to `applied`.
    Ack {
        time: u64,
        round: u64,
        applied: Option<u64>,
    },
    /// Leadership is lost, and every read fails.
    Lose,
}

/// Steps over times 0 to 5 ms and heartbeat rounds 0 to 2.
fn step() -> impl Strategy<Value = Step> {
    prop_oneof![
        4 => (0u64..4, 0u64..3, option::of(0u64..5)).prop_map(|(time, round, deadline)| Step::Push { time, round, deadline }),
        2 => (0u64..6).prop_map(|now| Step::Expire { now }),
        2 => (0u64..5, 0u64..3, option::of(1u64..4)).prop_map(|(time, round, applied)| Step::Ack { time, round, applied }),
        1 => Just(Step::Lose),
    ]
}

/// What a read has been answered with, in the model.
#[derive(Debug, Clone, PartialEq)]
enum Answer {
    Linearizer { applied: Option<LogIdOf<C>> },
    Error(ForwardToLeader<C>),
}

/// A read of the model: what the queue holds for it, and the receiver of its answer.
struct Read {
    threshold: SendStamp<InstantOf<C>>,
    deadline: Option<InstantOf<C>>,
    answered: bool,
    rx: OneshotReceiverOf<C, ReadResult>,
}

/// Checks that the reads `answers` names got exactly that answer, and every other unanswered read
/// got none, then marks the named reads answered.
fn check_answers(reads: &mut [Read], answers: &[(usize, Answer)]) -> Result<(), TestCaseError> {
    for (index, read) in reads.iter_mut().enumerate() {
        if read.answered {
            continue;
        }
        let want = answers.iter().find(|(i, _)| *i == index).map(|(_, answer)| answer.clone());
        let got = match read.rx.try_recv() {
            Ok(Ok(linearizer)) => {
                prop_assert_eq!(
                    linearizer.node_id(),
                    &(index as u64),
                    "read {} got another read's answer",
                    index
                );
                Some(Answer::Linearizer {
                    applied: linearizer.applied().copied(),
                })
            }
            Ok(Err(LinearizableReadError::ForwardToLeader(err))) => Some(Answer::Error(err)),
            Ok(Err(err)) => {
                prop_assert!(false, "read {} got an unexpected error: {}", index, err);
                unreachable!()
            }
            Err(TryRecvError::Empty) => None,
            Err(TryRecvError::Closed) => {
                prop_assert!(false, "read {} was dropped without an answer", index);
                unreachable!()
            }
        };
        prop_assert_eq!(&got, &want, "read {}", index);
        read.answered = got.is_some();
    }
    Ok(())
}

proptest! {
    /// Each read gets exactly one answer. A linearizer comes only from an acknowledgement newer
    /// than the read's threshold, with the applied log ID of that acknowledgement. Expiry answers
    /// the reads whose deadline is at or before `now`, earliest deadline first, and never a read
    /// without a deadline. `earliest_deadline()` is the earliest deadline of an unanswered read.
    #[test]
    fn prop_pending_reads_are_answered_once(steps in proptest::collection::vec(step(), 1..40)) {
        let base = C::now();
        let at = |millis: u64| base + Duration::from_millis(millis);

        let mut queue = PendingReadQueue::<C>::default();
        let mut reads: Vec<Read> = Vec::new();

        for step in steps {
            let mut answers = Vec::new();
            match step {
                Step::Push { time, round, deadline } => {
                    let (tx, rx) = C::oneshot();
                    let node_id = reads.len() as u64;
                    let linearizer = Linearizer::new(node_id, log_id(1, 1, 1), None, None);
                    let threshold = SendStamp::new(at(time), round);
                    let deadline = deadline.map(at);
                    queue.push(threshold, PendingRead::new(deadline, linearizer, tx));
                    reads.push(Read { threshold, deadline, answered: false, rx });
                }
                Step::Expire { now } => {
                    let now = at(now);
                    let mut thresholds = Vec::new();
                    queue.drain_expired(now, |threshold| {
                        thresholds.push(threshold);
                        LinearizableReadError::ForwardToLeader(expired())
                    });

                    // Expiry takes the earliest deadline first, and the earlier push among equal ones.
                    let mut expiring = (0..reads.len())
                        .filter(|i| !reads[*i].answered && reads[*i].deadline.is_some_and(|d| d <= now))
                        .collect::<Vec<_>>();
                    expiring.sort_by_key(|i| (reads[*i].deadline, *i));
                    let want = expiring.iter().map(|i| reads[*i].threshold).collect::<Vec<_>>();
                    prop_assert_eq!(thresholds, want);
                    answers = expiring.into_iter().map(|i| (i, Answer::Error(expired()))).collect();
                }
                Step::Ack { time, round, applied } => {
                    let stamp = SendStamp::new(at(time), round);
                    let applied = applied.map(|index| log_id(1, 1, index));
                    queue.drain_satisfied(stamp, applied);

                    let satisfied = (0..reads.len()).filter(|i| !reads[*i].answered && reads[*i].threshold < stamp);
                    answers = satisfied.map(|i| (i, Answer::Linearizer { applied })).collect();
                }
                Step::Lose => {
                    queue.drain_all_with_error(LinearizableReadError::ForwardToLeader(lost()));
                    let unanswered = (0..reads.len()).filter(|i| !reads[*i].answered);
                    answers = unanswered.map(|i| (i, Answer::Error(lost()))).collect();
                }
            }

            check_answers(&mut reads, &answers)?;

            let earliest = reads.iter().filter(|read| !read.answered).filter_map(|read| read.deadline).min();
            prop_assert_eq!(queue.earliest_deadline(), earliest);
            prop_assert_eq!(queue.is_empty(), reads.iter().all(|read| read.answered));
        }
    }
}
