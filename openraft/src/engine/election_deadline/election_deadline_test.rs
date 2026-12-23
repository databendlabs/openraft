use std::time::Duration;
use std::time::Instant;

use super::ElectionDeadline;

const NANO: Duration = Duration::from_nanos(1);

#[test]
fn test_display() {
    let deadline = ElectionDeadline::<Instant> {
        lease_expires_at: None,
        pre_vote_retry_at: None,
    };
    assert_eq!(
        "ElectionDeadline{lease_expires_at: None, pre_vote_retry_at: None}",
        deadline.to_string()
    );
}

#[test]
fn test_no_wait_is_due_at_once() {
    let deadline = ElectionDeadline::<Instant> {
        lease_expires_at: None,
        pre_vote_retry_at: None,
    };
    assert!(deadline.is_due(Instant::now()));
}

#[test]
fn test_lease_is_due_strictly_after_its_boundary() {
    let boundary = Instant::now();
    let deadline = ElectionDeadline {
        lease_expires_at: Some(boundary),
        pre_vote_retry_at: None,
    };

    assert!(!deadline.is_due(boundary - NANO));
    assert!(!deadline.is_due(boundary), "the lease is still valid at its boundary");
    assert!(deadline.is_due(boundary + NANO));
}

#[test]
fn test_pre_vote_retry_is_due_at_its_boundary() {
    let retry_at = Instant::now();
    let deadline = ElectionDeadline {
        lease_expires_at: None,
        pre_vote_retry_at: Some(retry_at),
    };

    assert!(!deadline.is_due(retry_at - NANO));
    assert!(deadline.is_due(retry_at));
}

#[test]
fn test_both_waits_must_pass() {
    let t0 = Instant::now();
    let early = t0 + Duration::from_millis(10);
    let late = t0 + Duration::from_millis(20);

    let lease_first = ElectionDeadline {
        lease_expires_at: Some(early),
        pre_vote_retry_at: Some(late),
    };
    assert!(!lease_first.is_due(early + NANO), "the Pre-Vote retry is not due yet");
    assert!(lease_first.is_due(late));

    let retry_first = ElectionDeadline {
        lease_expires_at: Some(late),
        pre_vote_retry_at: Some(early),
    };
    assert!(!retry_first.is_due(late), "the lease has not expired yet");
    assert!(retry_first.is_due(late + NANO));
}

#[test]
fn test_earliest_due_at_is_the_first_due_instant() {
    let t0 = Instant::now();
    let early = t0 + Duration::from_millis(10);
    let late = t0 + Duration::from_millis(20);

    let no_wait = ElectionDeadline::<Instant> {
        lease_expires_at: None,
        pre_vote_retry_at: None,
    };
    assert_eq!(None, no_wait.earliest_due_at());

    let cases = [
        (Some(early), None, early + NANO),
        (None, Some(early), early),
        (Some(early), Some(late), late),
        (Some(late), Some(early), late + NANO),
    ];

    for (lease_expires_at, pre_vote_retry_at, want) in cases {
        let deadline = ElectionDeadline {
            lease_expires_at,
            pre_vote_retry_at,
        };
        assert_eq!(Some(want), deadline.earliest_due_at(), "{deadline:?}");
        assert!(deadline.is_due(want), "{deadline:?}");
        assert!(!deadline.is_due(want - NANO), "{deadline:?}");
    }
}
