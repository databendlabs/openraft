use super::*;

#[test]
fn test_display() {
    let mut progress = IOProgress::new_synchronized(Some(10), 1, "log");
    progress.accept(12);
    progress.submit(11);
    assert_eq!(
        "id=1      log:(flushed/submitted:(10, 11], accepted: 12)",
        progress.to_string()
    );
}

#[test]
fn test_monotonic_updates() {
    let mut progress = IOProgress::new_synchronized(Some(10), 1, "test");

    // Monotonic updates should work
    progress.accept(11);
    assert_eq!(Some(&11), progress.accepted());

    progress.submit(11);
    assert_eq!(Some(&11), progress.submitted());

    progress.try_flush(11);
    assert_eq!(Some(&11), progress.flushed());
}

#[test]
fn test_direct_updates_accept_an_equal_value() {
    let mut progress = IOProgress::new_synchronized(Some(10), 1, "test");

    progress.accept(10);
    progress.submit(10);
    progress.flush(10);

    assert_eq!(Some(&10), progress.accepted());
    assert_eq!(Some(&10), progress.submitted());
    assert_eq!(Some(&10), progress.flushed());
}

#[test]
#[should_panic(expected = "expect accepted:11 <= new_accepted:10")]
#[cfg(debug_assertions)]
fn test_accept_rejects_a_smaller_value() {
    let mut progress = IOProgress::new_synchronized(Some(10), 1, "test");
    progress.accept(11);
    progress.accept(10); // Should panic - out of order
}

#[test]
#[should_panic(expected = "expect submitted:11 <= new_submitted:10")]
#[cfg(debug_assertions)]
fn test_submit_rejects_a_smaller_value() {
    let mut progress = IOProgress::new_synchronized(Some(10), 1, "test");
    progress.submit(11);
    progress.submit(10); // Should panic - out of order
}

#[test]
#[should_panic(expected = "expect flushed:11 <= new_flushed:10")]
#[cfg(debug_assertions)]
fn test_flush_rejects_a_smaller_value() {
    let mut progress = IOProgress::new_synchronized(Some(10), 1, "test");
    progress.flush(11);
    progress.flush(10); // Should panic - out of order
}

#[test]
fn test_flush_tolerates_out_of_order() {
    let mut progress = IOProgress::new_synchronized(Some(10), 1, "test");

    // Flush uses conditional update logic
    progress.try_flush(11);
    assert_eq!(Some(&11), progress.flushed());

    // Out-of-order flush is ignored
    progress.try_flush(7);
    assert_eq!(Some(&11), progress.flushed()); // Remains 11, doesn't revert to 7
}

#[test]
fn test_try_update_all() {
    let mut progress = IOProgress::new_synchronized(Some(10), 1, "test");
    progress.try_update_all(15);
    assert_eq!(Some(&15), progress.accepted());
    assert_eq!(Some(&15), progress.submitted());
    assert_eq!(Some(&15), progress.flushed());

    // Try update with smaller value - should not update
    progress.try_update_all(12);
    assert_eq!(Some(&15), progress.accepted());
    assert_eq!(Some(&15), progress.submitted());
    assert_eq!(Some(&15), progress.flushed());

    // A value between the cursors moves only the cursors behind it
    let mut progress = IOProgress::new_synchronized(Some(10), 1, "test");
    progress.accept(20);
    progress.submit(15);
    progress.try_update_all(17);
    assert_eq!(Some(&20), progress.accepted());
    assert_eq!(Some(&17), progress.submitted());
    assert_eq!(Some(&17), progress.flushed());
}

#[test]
fn test_try_accept() {
    let mut progress = IOProgress::new_synchronized(Some(10), 1, "test");

    // Update with greater value - should update
    progress.try_accept(15);
    assert_eq!(Some(&15), progress.accepted());

    // Update with smaller value - should not update
    progress.try_accept(12);
    assert_eq!(Some(&15), progress.accepted());

    // Update with equal value - should not update
    progress.try_accept(15);
    assert_eq!(Some(&15), progress.accepted());

    // Update with greater value again - should update
    progress.try_accept(20);
    assert_eq!(Some(&20), progress.accepted());
}

#[test]
fn test_try_submit() {
    let mut progress = IOProgress::new_synchronized(Some(10), 1, "test");

    // Update with greater value - should update
    progress.try_submit(15);
    assert_eq!(Some(&15), progress.submitted());

    // Update with smaller value - should not update
    progress.try_submit(12);
    assert_eq!(Some(&15), progress.submitted());

    // Update with equal value - should not update
    progress.try_submit(15);
    assert_eq!(Some(&15), progress.submitted());

    // Update with greater value again - should update
    progress.try_submit(20);
    assert_eq!(Some(&20), progress.submitted());
}

#[test]
fn test_try_flush() {
    let mut progress = IOProgress::new_synchronized(Some(10), 1, "test");

    // Update with greater value - should update
    progress.try_flush(15);
    assert_eq!(Some(&15), progress.flushed());

    // Update with smaller value - should not update
    progress.try_flush(12);
    assert_eq!(Some(&15), progress.flushed());

    // Update with equal value - should not update
    progress.try_flush(15);
    assert_eq!(Some(&15), progress.flushed());

    // Update with greater value again - should update
    progress.try_flush(20);
    assert_eq!(Some(&20), progress.flushed());
}
