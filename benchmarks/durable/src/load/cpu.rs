//! The CPU time this process uses over the measured window, which `process_profile.py` counts as
//! its driver's.

use std::io;
use std::thread::JoinHandle;
use std::time::Duration;

use serde::Serialize;

use crate::clock;
use crate::stats::Window;

/// User and system CPU seconds.
#[derive(Debug, Clone, Copy, Default, PartialEq, Serialize)]
pub(crate) struct CpuTime {
    pub(crate) user_s: f64,
    pub(crate) system_s: f64,
}

impl CpuTime {
    /// What this process has used so far.
    pub(crate) fn of_process() -> io::Result<Self> {
        let mut usage = std::mem::MaybeUninit::<libc::rusage>::zeroed();
        // SAFETY: `getrusage` fills in the `rusage` it is given a pointer to, and on success it is
        // initialized.
        let usage = unsafe {
            if libc::getrusage(libc::RUSAGE_SELF, usage.as_mut_ptr()) != 0 {
                return Err(io::Error::last_os_error());
            }
            usage.assume_init()
        };
        let seconds = |time: libc::timeval| time.tv_sec as f64 + time.tv_usec as f64 / 1e6;
        Ok(Self {
            user_s: seconds(usage.ru_utime),
            system_s: seconds(usage.ru_stime),
        })
    }

    fn since(self, earlier: Self) -> Self {
        Self {
            user_s: self.user_s - earlier.user_s,
            system_s: self.system_s - earlier.system_s,
        }
    }
}

/// Read this process's CPU time when `window` starts and when it ends, on a thread of its own, so
/// that a busy runtime does not delay the readings; the thread returns what was used in between,
/// or `None` when the process started after the window did.
pub(crate) fn measure_window(origin_ns: u64, window: Window) -> JoinHandle<io::Result<Option<CpuTime>>> {
    std::thread::spawn(move || {
        let since_origin = || clock::monotonic_ns().saturating_sub(origin_ns);
        if since_origin() > window.start {
            return Ok(None);
        }
        std::thread::sleep(Duration::from_nanos(window.start - since_origin()));
        let start = CpuTime::of_process()?;
        std::thread::sleep(Duration::from_nanos(window.end.saturating_sub(since_origin())));
        Ok(Some(CpuTime::of_process()?.since(start)))
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_window_counts_the_cpu_used_inside_it() -> io::Result<()> {
        let origin = clock::monotonic_ns();
        let window = Window {
            start: 20_000_000,
            end: 120_000_000,
            deadline: 120_000_000,
        };
        let measured = measure_window(origin, window);
        let busy_until = std::time::Instant::now() + Duration::from_millis(200);
        while std::time::Instant::now() < busy_until {
            std::hint::spin_loop();
        }
        let used = measured.join().unwrap()?.unwrap();
        // Tests running alongside add their CPU time, so only the spinning thread's is certain.
        assert!(
            used.user_s + used.system_s >= 0.05,
            "a thread spun through the 100 ms window: {used:?}"
        );

        let late = measure_window(origin, Window { start: 0, ..window });
        assert_eq!(None, late.join().unwrap()?, "the window started before the process");
        Ok(())
    }
}
