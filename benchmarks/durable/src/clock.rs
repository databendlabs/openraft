//! The host's monotonic clock: `CLOCK_UPTIME_RAW` on macOS and `CLOCK_MONOTONIC` elsewhere, the
//! clock that Python's `time.monotonic_ns()` reads.
//!
//! The nodes stamp the write trace with it and the load generator its writes, so that the stamps
//! of different processes on one host compare directly.

#[cfg(target_os = "macos")]
const CLOCK: libc::clockid_t = libc::CLOCK_UPTIME_RAW;
#[cfg(target_os = "macos")]
pub(crate) const CLOCK_NAME: &str = "CLOCK_UPTIME_RAW";

#[cfg(not(target_os = "macos"))]
const CLOCK: libc::clockid_t = libc::CLOCK_MONOTONIC;
#[cfg(not(target_os = "macos"))]
pub(crate) const CLOCK_NAME: &str = "CLOCK_MONOTONIC";

/// The current time on the host's monotonic clock, in nanoseconds.
pub(crate) fn monotonic_ns() -> u64 {
    let mut time = libc::timespec { tv_sec: 0, tv_nsec: 0 };
    // SAFETY: `time` is a valid `timespec` for the call to write, and `CLOCK` is a clock that
    // every supported host provides.
    let result = unsafe { libc::clock_gettime(CLOCK, &mut time) };
    assert_eq!(0, result, "clock_gettime({CLOCK_NAME}) failed");
    time.tv_sec as u64 * 1_000_000_000 + time.tv_nsec as u64
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_clock_does_not_go_back() {
        let first = monotonic_ns();
        let second = monotonic_ns();
        assert!(first <= second);
    }
}
