use std::time::Duration;

use tokio::sync::oneshot::error::TryRecvError;

use super::*;
use crate::engine::testing::UTConfig;
use crate::engine::testing::log_id;
use crate::errors::ForwardToLeader;
use crate::errors::LinearizableReadError;
use crate::proposer::SendStamp;
use crate::raft::linearizable_read::Linearizer;
use crate::raft::linearizable_read::ReadLogId;
use crate::type_config::TypeConfigExt;
use crate::type_config::alias::InstantOf;
use crate::type_config::alias::OneshotReceiverOf;

type C = UTConfig;
type ReadResult = Result<Linearizer<C>, LinearizableReadError<C>>;
type ReadRx = OneshotReceiverOf<C, ReadResult>;

const CLOCK_ADVANCE: Duration = Duration::from_nanos(1);

/// A threshold or acknowledgement at `time` without a heartbeat round.
fn stamp(time: InstantOf<C>) -> SendStamp<InstantOf<C>> {
    SendStamp::new(time, 0)
}

struct PendingReadSpec {
    min_quorum_acked_at: InstantOf<C>,
    deadline: InstantOf<C>,
    node_id: u64,
}

fn push_read(queue: &mut PendingReadQueue<C>, read_log_id: &ReadLogId<C>, spec: PendingReadSpec) -> ReadRx {
    let (tx, rx) = C::oneshot();
    let linearizer = Linearizer::new(spec.node_id, *read_log_id.log_id(), None, None);
    let pending_read = PendingRead::new(Some(spec.deadline), linearizer, tx);
    queue.push(stamp(spec.min_quorum_acked_at), pending_read);
    rx
}

/// Queue a read whose threshold is the complete `min_quorum_acked_at` stamp, heartbeat round
/// included.
fn push_stamped_read(
    queue: &mut PendingReadQueue<C>,
    read_log_id: &ReadLogId<C>,
    min_quorum_acked_at: SendStamp<InstantOf<C>>,
    deadline: InstantOf<C>,
    node_id: u64,
) -> ReadRx {
    let (tx, rx) = C::oneshot();
    let linearizer = Linearizer::new(node_id, *read_log_id.log_id(), None, None);
    let pending_read = PendingRead::new(Some(deadline), linearizer, tx);
    queue.push(min_quorum_acked_at, pending_read);
    rx
}

fn assert_linearizer(rx: &mut ReadRx, node_id: u64, read_log_id: &ReadLogId<C>) {
    let linearizer = rx.try_recv().unwrap().unwrap();
    assert_eq!(&node_id, linearizer.node_id());
    assert_eq!(*read_log_id, linearizer.read_log_id());
    assert_eq!(None, linearizer.applied());
}

#[test]
fn test_drain_all_with_error() {
    let mut queue = PendingReadQueue::<C>::default();
    let linearizer = Linearizer::new(1, log_id(1, 1, 1), None, None);
    let now = C::now();
    let mut receivers = Vec::new();

    for _ in 0..2 {
        let (tx, rx) = C::oneshot::<ReadResult>();
        let pending_read = PendingRead::new(Some(now), linearizer.clone(), tx);
        queue.push(stamp(now), pending_read);
        receivers.push(rx);
    }

    let want = ForwardToLeader::new(2, ());
    let err = LinearizableReadError::ForwardToLeader(want.clone());
    queue.drain_all_with_error(err);

    assert!(queue.is_empty());
    for receiver in &mut receivers {
        let response = receiver.try_recv().unwrap();
        let err = response.unwrap_err();
        let LinearizableReadError::ForwardToLeader(got) = err else {
            panic!("expected ForwardToLeader");
        };
        assert_eq!(want, got);
    }
}

#[test]
fn test_drain_satisfied_requires_newer_ack_and_keeps_duplicates() {
    let mut queue = PendingReadQueue::<C>::default();
    let read_log_id = ReadLogId::from_log_id(log_id(1, 1, 1));
    let now = C::now();
    let deadline = now + Duration::from_secs(1);
    let lower_threshold = now + Duration::from_millis(10);
    let higher_threshold = now + Duration::from_millis(20);

    let mut rx1 = push_read(&mut queue, &read_log_id, PendingReadSpec {
        min_quorum_acked_at: higher_threshold,
        deadline,
        node_id: 1,
    });
    let mut rx2 = push_read(&mut queue, &read_log_id, PendingReadSpec {
        min_quorum_acked_at: lower_threshold,
        deadline,
        node_id: 2,
    });
    let mut rx3 = push_read(&mut queue, &read_log_id, PendingReadSpec {
        min_quorum_acked_at: lower_threshold,
        deadline,
        node_id: 3,
    });

    queue.drain_satisfied(stamp(lower_threshold), None);

    assert!(rx1.try_recv().is_err());
    assert!(rx2.try_recv().is_err());
    assert!(rx3.try_recv().is_err());

    let lower_acked_at = lower_threshold + CLOCK_ADVANCE;
    queue.drain_satisfied(stamp(lower_acked_at), None);

    assert!(rx1.try_recv().is_err());
    assert_linearizer(&mut rx2, 2, &read_log_id);
    assert_linearizer(&mut rx3, 3, &read_log_id);

    let higher_acked_at = higher_threshold + CLOCK_ADVANCE;
    queue.drain_satisfied(stamp(higher_acked_at), None);

    assert_linearizer(&mut rx1, 1, &read_log_id);
    assert!(queue.is_empty());
}

#[test]
fn test_drain_expired_removes_expired_prefix() {
    let mut queue = PendingReadQueue::<C>::default();
    let read_log_id = ReadLogId::from_log_id(log_id(1, 1, 1));
    let now = C::now();
    let timeout = Duration::from_millis(100);
    let threshold1 = now;
    let threshold2 = now + Duration::from_millis(10);
    let threshold3 = now + Duration::from_millis(20);
    let deadline1 = threshold1 + timeout;
    let deadline2 = threshold2 + timeout;
    let deadline3 = threshold3 + timeout;

    let mut rx1 = push_read(&mut queue, &read_log_id, PendingReadSpec {
        min_quorum_acked_at: threshold1,
        deadline: deadline1,
        node_id: 1,
    });
    let mut rx2 = push_read(&mut queue, &read_log_id, PendingReadSpec {
        min_quorum_acked_at: threshold2,
        deadline: deadline2,
        node_id: 2,
    });
    let mut rx3 = push_read(&mut queue, &read_log_id, PendingReadSpec {
        min_quorum_acked_at: threshold3,
        deadline: deadline3,
        node_id: 3,
    });

    assert_eq!(Some(deadline1), queue.earliest_deadline());

    let want = ForwardToLeader::new(4, ());
    let mut thresholds = Vec::new();
    queue.drain_expired(deadline2, |min_quorum_acked_at| {
        thresholds.push(min_quorum_acked_at.time);
        LinearizableReadError::ForwardToLeader(want.clone())
    });

    assert_eq!(vec![threshold1, threshold2], thresholds);

    for receiver in [&mut rx1, &mut rx2] {
        let response = receiver.try_recv().unwrap();
        let LinearizableReadError::ForwardToLeader(got) = response.unwrap_err() else {
            panic!("expected ForwardToLeader");
        };
        assert_eq!(want, got);
    }
    assert_eq!(Some(deadline3), queue.earliest_deadline());

    let quorum_acked_at = threshold3 + CLOCK_ADVANCE;
    queue.drain_satisfied(stamp(quorum_acked_at), None);
    assert_linearizer(&mut rx3, 3, &read_log_id);
    assert!(queue.is_empty());
}

/// A per-request wait timeout lets the read with the earlier threshold hold the later deadline,
/// so expiry must follow deadline order instead of threshold order.
#[test]
fn test_drain_expired_follows_deadline_order_not_threshold_order() {
    let mut queue = PendingReadQueue::<C>::default();
    let read_log_id = ReadLogId::from_log_id(log_id(1, 1, 1));
    let now = C::now();

    let threshold1 = now + Duration::from_millis(10);
    let deadline1 = now + Duration::from_millis(300);
    let threshold2 = now + Duration::from_millis(20);
    let deadline2 = now + Duration::from_millis(100);

    let mut rx1 = push_read(&mut queue, &read_log_id, PendingReadSpec {
        min_quorum_acked_at: threshold1,
        deadline: deadline1,
        node_id: 1,
    });
    let mut rx2 = push_read(&mut queue, &read_log_id, PendingReadSpec {
        min_quorum_acked_at: threshold2,
        deadline: deadline2,
        node_id: 2,
    });

    assert_eq!(Some(deadline2), queue.earliest_deadline());

    let want = ForwardToLeader::new(3, ());
    let mut thresholds = Vec::new();
    queue.drain_expired(deadline2, |min_quorum_acked_at| {
        thresholds.push(min_quorum_acked_at.time);
        LinearizableReadError::ForwardToLeader(want.clone())
    });

    assert_eq!(vec![threshold2], thresholds);

    let response = rx2.try_recv().unwrap();
    let LinearizableReadError::ForwardToLeader(got) = response.unwrap_err() else {
        panic!("expected ForwardToLeader");
    };
    assert_eq!(want, got);

    assert!(rx1.try_recv().is_err());
    assert_eq!(Some(deadline1), queue.earliest_deadline());

    let quorum_acked_at = threshold1 + CLOCK_ADVANCE;
    queue.drain_satisfied(stamp(quorum_acked_at), None);
    assert_linearizer(&mut rx1, 1, &read_log_id);
    assert!(queue.is_empty());
}

/// Answering a read from the middle of the deadline order must leave both indexes describing the
/// same remaining reads.
#[test]
fn test_satisfied_removes_read_from_the_middle_of_deadline_order() {
    let mut queue = PendingReadQueue::<C>::default();
    let read_log_id = ReadLogId::from_log_id(log_id(1, 1, 1));
    let now = C::now();

    let threshold1 = now + Duration::from_millis(10);
    let deadline1 = now + Duration::from_millis(200);
    let threshold2 = now + Duration::from_millis(20);
    let deadline2 = now + Duration::from_millis(100);
    let threshold3 = now + Duration::from_millis(30);
    let deadline3 = now + Duration::from_millis(300);

    let mut rx1 = push_read(&mut queue, &read_log_id, PendingReadSpec {
        min_quorum_acked_at: threshold1,
        deadline: deadline1,
        node_id: 1,
    });
    let mut rx2 = push_read(&mut queue, &read_log_id, PendingReadSpec {
        min_quorum_acked_at: threshold2,
        deadline: deadline2,
        node_id: 2,
    });
    let mut rx3 = push_read(&mut queue, &read_log_id, PendingReadSpec {
        min_quorum_acked_at: threshold3,
        deadline: deadline3,
        node_id: 3,
    });

    let quorum_acked_at = threshold1 + CLOCK_ADVANCE;
    queue.drain_satisfied(stamp(quorum_acked_at), None);
    assert_linearizer(&mut rx1, 1, &read_log_id);
    assert_eq!(Some(deadline2), queue.earliest_deadline());

    let want = ForwardToLeader::new(4, ());
    let mut thresholds = Vec::new();
    queue.drain_expired(deadline3, |min_quorum_acked_at| {
        thresholds.push(min_quorum_acked_at.time);
        LinearizableReadError::ForwardToLeader(want.clone())
    });

    assert_eq!(vec![threshold2, threshold3], thresholds);

    for receiver in [&mut rx2, &mut rx3] {
        let response = receiver.try_recv().unwrap();
        let LinearizableReadError::ForwardToLeader(got) = response.unwrap_err() else {
            panic!("expected ForwardToLeader");
        };
        assert_eq!(want, got);
    }

    assert_eq!(None, queue.earliest_deadline());
    assert!(queue.is_empty());
}

/// A read queued before the state machine advanced must report the applied log id observed when it
/// is answered, not the one observed when it was queued.
#[test]
fn test_drain_satisfied_refreshes_applied() {
    let mut queue = PendingReadQueue::<C>::default();
    let read_log_id = ReadLogId::from_log_id(log_id(1, 1, 1));
    let now = C::now();

    let mut rx = push_read(&mut queue, &read_log_id, PendingReadSpec {
        min_quorum_acked_at: now,
        deadline: now + Duration::from_millis(100),
        node_id: 1,
    });

    let applied = log_id(1, 1, 5);
    let quorum_acked_at = now + CLOCK_ADVANCE;
    queue.drain_satisfied(stamp(quorum_acked_at), Some(applied));

    let linearizer = rx.try_recv().unwrap().unwrap();
    assert_eq!(&1, linearizer.node_id());
    assert_eq!(read_log_id, linearizer.read_log_id());
    assert_eq!(read_log_id.log_id(), linearizer.noop_log_id());
    assert_eq!(None, linearizer.committed());
    assert_eq!(Some(&log_id(1, 1, 5)), linearizer.applied());
}

#[test]
fn test_satisfied_takes_precedence_over_expired() {
    let mut queue = PendingReadQueue::<C>::default();
    let read_log_id = ReadLogId::from_log_id(log_id(1, 1, 1));
    let now = C::now();
    let mut rx = push_read(&mut queue, &read_log_id, PendingReadSpec {
        min_quorum_acked_at: now,
        deadline: now,
        node_id: 1,
    });

    let quorum_acked_at = now + CLOCK_ADVANCE;
    queue.drain_satisfied(stamp(quorum_acked_at), None);

    let err = LinearizableReadError::ForwardToLeader(ForwardToLeader::new(2, ()));
    queue.drain_expired(now, |_| err.clone());

    assert_linearizer(&mut rx, 1, &read_log_id);
    assert!(queue.is_empty());
}

/// Stamps that share a timestamp are ordered by heartbeat round: a heartbeat of a later round
/// answers a read queued at the same time, and an acknowledgement of the read's own round does not.
#[test]
fn test_drain_satisfied_orders_equal_times_by_heartbeat_round() {
    let mut queue = PendingReadQueue::<C>::default();
    let now = C::now();
    let deadline = now + Duration::from_secs(1);
    let read_log_id1 = ReadLogId::from_log_id(log_id(1, 1, 1));
    let read_log_id2 = ReadLogId::from_log_id(log_id(1, 1, 2));
    let read_log_id3 = ReadLogId::from_log_id(log_id(1, 1, 3));

    tracing::info!("queue a round-2 read before two round-1 reads, all at one timestamp");
    let mut rx1 = push_stamped_read(&mut queue, &read_log_id1, SendStamp::new(now, 2), deadline, 1);
    let mut rx2 = push_stamped_read(&mut queue, &read_log_id2, SendStamp::new(now, 1), deadline, 2);
    let mut rx3 = push_stamped_read(&mut queue, &read_log_id3, SendStamp::new(now, 1), deadline, 3);

    tracing::info!("an acknowledgement of round 1 does not exceed the round-1 thresholds");
    {
        queue.drain_satisfied(SendStamp::new(now, 1), None);
        for rx in [&mut rx1, &mut rx2, &mut rx3] {
            assert_eq!(Some(TryRecvError::Empty), rx.try_recv().err());
        }
        assert_eq!(Some(deadline), queue.earliest_deadline());
    }

    tracing::info!("round 2 at the same time answers both round-1 reads and keeps the round-2 read");
    {
        queue.drain_satisfied(SendStamp::new(now, 2), None);
        assert_linearizer(&mut rx2, 2, &read_log_id2);
        assert_linearizer(&mut rx3, 3, &read_log_id3);
        assert_eq!(Some(TryRecvError::Empty), rx1.try_recv().err());
        assert_eq!(Some(deadline), queue.earliest_deadline());
    }

    tracing::info!("round 3 at the same time answers the round-2 read");
    {
        queue.drain_satisfied(SendStamp::new(now, 3), None);
        assert_linearizer(&mut rx1, 1, &read_log_id1);
        assert_eq!(None, queue.earliest_deadline());
        assert!(queue.is_empty());
    }
}

/// The timestamp decides before the heartbeat round: no round at an earlier time answers a later
/// read, and a later time answers it even at round 0.
#[test]
fn test_drain_satisfied_orders_by_time_before_heartbeat_round() {
    let mut queue = PendingReadQueue::<C>::default();
    let now = C::now();
    let deadline = now + Duration::from_secs(1);
    let read_at = now + Duration::from_millis(10);
    let read_log_id = ReadLogId::from_log_id(log_id(1, 1, 1));

    tracing::info!("queue a round-0 read at a time after `now`");
    let mut rx = push_stamped_read(&mut queue, &read_log_id, SendStamp::new(read_at, 0), deadline, 1);

    tracing::info!("the highest round at `now` leaves the read pending");
    {
        queue.drain_satisfied(SendStamp::new(now, u64::MAX), None);
        assert_eq!(Some(TryRecvError::Empty), rx.try_recv().err());
        assert_eq!(Some(deadline), queue.earliest_deadline());
    }

    tracing::info!("round 0 at a time after the read's threshold answers it");
    {
        queue.drain_satisfied(SendStamp::new(read_at + CLOCK_ADVANCE, 0), None);
        assert_linearizer(&mut rx, 1, &read_log_id);
        assert_eq!(None, queue.earliest_deadline());
        assert!(queue.is_empty());
    }
}

/// A read without a deadline, whose wait the clock cannot represent, sorts after every bounded
/// read: expiry at any time leaves it queued and `earliest_deadline()` ignores it, while an
/// acknowledgement or the loss of leadership still answers it.
#[test]
fn test_read_without_deadline_never_expires() {
    let mut queue = PendingReadQueue::<C>::default();
    let read_log_id = ReadLogId::from_log_id(log_id(1, 1, 1));
    let now = C::now();
    let lower_threshold = now + Duration::from_millis(10);
    let higher_threshold = now + Duration::from_millis(20);
    let deadline = now + Duration::from_millis(100);

    let push_without_deadline = |queue: &mut PendingReadQueue<C>, threshold, node_id| {
        let (tx, rx) = C::oneshot();
        let linearizer = Linearizer::new(node_id, *read_log_id.log_id(), None, None);
        queue.push(stamp(threshold), PendingRead::new(None, linearizer, tx));
        rx
    };

    tracing::info!("queue reads without a deadline before and after a read with one");
    let mut rx1 = push_without_deadline(&mut queue, lower_threshold, 1);
    let mut rx2 = push_stamped_read(&mut queue, &read_log_id, stamp(lower_threshold), deadline, 2);
    let mut rx3 = push_without_deadline(&mut queue, higher_threshold, 3);

    tracing::info!("the earliest deadline is that of the only read with a deadline");
    {
        assert_eq!(Some(deadline), queue.earliest_deadline());
    }

    tracing::info!("expiry an hour after the deadline answers only the read with a deadline");
    {
        let want = ForwardToLeader::new(4, ());
        let mut expired = 0;
        queue.drain_expired(deadline + Duration::from_secs(3600), |_| {
            expired += 1;
            LinearizableReadError::ForwardToLeader(want.clone())
        });

        assert_eq!(1, expired);
        let LinearizableReadError::ForwardToLeader(got) = rx2.try_recv().unwrap().unwrap_err() else {
            panic!("expected ForwardToLeader");
        };
        assert_eq!(want, got);
        assert_eq!(Some(TryRecvError::Empty), rx1.try_recv().err());
        assert_eq!(Some(TryRecvError::Empty), rx3.try_recv().err());
        assert_eq!(None, queue.earliest_deadline());
    }

    tracing::info!("an acknowledgement after the lower threshold answers the read waiting on it");
    {
        queue.drain_satisfied(stamp(lower_threshold + CLOCK_ADVANCE), None);
        assert_linearizer(&mut rx1, 1, &read_log_id);
        assert_eq!(Some(TryRecvError::Empty), rx3.try_recv().err());
    }

    tracing::info!("the loss of leadership answers the remaining read");
    {
        let want = ForwardToLeader::new(4, ());
        queue.drain_all_with_error(LinearizableReadError::ForwardToLeader(want.clone()));
        let LinearizableReadError::ForwardToLeader(got) = rx3.try_recv().unwrap().unwrap_err() else {
            panic!("expected ForwardToLeader");
        };
        assert_eq!(want, got);
        assert!(queue.is_empty());
    }
}
