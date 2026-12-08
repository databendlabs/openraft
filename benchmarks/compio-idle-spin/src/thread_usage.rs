//! The CPU time of a thread, and how often it blocked, read from another thread.

use std::time::Duration;

/// A thread of this process whose usage another thread can read.
#[derive(Debug, Clone, Copy)]
pub struct Thread {
    /// The `pthread_t`, kept as an integer so that the handle can move between threads.
    pthread: u64,
    kernel_tid: i64,
}

/// What a thread has used so far.
#[derive(Debug, Clone, Copy, Default)]
pub struct Usage {
    pub cpu: Duration,

    /// Voluntary context switches: each one is the thread blocking until something wakes it.
    pub blocks: u64,
}

impl Usage {
    /// What was used between `earlier` and `self`.
    pub fn since(&self, earlier: &Usage) -> Usage {
        Usage {
            cpu: self.cpu.saturating_sub(earlier.cpu),
            blocks: self.blocks.saturating_sub(earlier.blocks),
        }
    }
}

impl Thread {
    /// The calling thread.
    pub fn current() -> Self {
        Thread {
            pthread: unsafe { libc::pthread_self() } as usize as u64,
            #[cfg(target_os = "linux")]
            kernel_tid: unsafe { libc::gettid() } as i64,
            #[cfg(not(target_os = "linux"))]
            kernel_tid: 0,
        }
    }

    /// The usage of the thread so far, which must still be running.
    ///
    /// Both values are zero off Linux, which lacks `pthread_getcpuclockid` and `/proc`.
    pub fn usage(&self) -> Usage {
        Usage {
            cpu: self.cpu(),
            blocks: self.blocks(),
        }
    }

    /// The thread's POSIX CPU-time clock.
    #[cfg(target_os = "linux")]
    fn cpu(&self) -> Duration {
        let mut clock: libc::clockid_t = 0;
        let rc = unsafe { libc::pthread_getcpuclockid(self.pthread as libc::pthread_t, &mut clock) };
        assert_eq!(rc, 0, "pthread_getcpuclockid failed");

        let mut ts = libc::timespec { tv_sec: 0, tv_nsec: 0 };
        let rc = unsafe { libc::clock_gettime(clock, &mut ts) };
        assert_eq!(rc, 0, "clock_gettime failed");
        Duration::new(ts.tv_sec as u64, ts.tv_nsec as u32)
    }

    #[cfg(not(target_os = "linux"))]
    fn cpu(&self) -> Duration {
        let _ = self.pthread;
        Duration::ZERO
    }

    /// `voluntary_ctxt_switches` of `/proc/self/task/<tid>/status`.
    fn blocks(&self) -> u64 {
        let path = format!("/proc/self/task/{}/status", self.kernel_tid);
        let Ok(status) = std::fs::read_to_string(path) else {
            return 0;
        };
        status
            .lines()
            .find_map(|line| line.strip_prefix("voluntary_ctxt_switches:"))
            .and_then(|count| count.trim().parse().ok())
            .unwrap_or(0)
    }
}

/// The CPU time of this process's io_uring SQPOLL threads, which the kernel names `iou-sqp-<pid>`.
///
/// They are threads of the process, but no runtime thread runs them, so a runtime thread's
/// [`Usage`] leaves them out. Zero off Linux, and while no runtime has SQPOLL on.
pub fn sqpoll_cpu() -> Duration {
    let Ok(tasks) = std::fs::read_dir("/proc/self/task") else {
        return Duration::ZERO;
    };
    let mut total = Duration::ZERO;
    for task in tasks.flatten() {
        let path = task.path();
        let is_sqpoll = std::fs::read_to_string(path.join("comm")).is_ok_and(|comm| comm.starts_with("iou-sqp"));
        if !is_sqpoll {
            continue;
        }
        // The first field of `schedstat` is the time the task has run on a CPU, in ns.
        let ns = std::fs::read_to_string(path.join("schedstat"))
            .ok()
            .and_then(|s| s.split_whitespace().next().and_then(|ns| ns.parse().ok()))
            .unwrap_or(0);
        total += Duration::from_nanos(ns);
    }
    total
}

#[cfg(all(test, target_os = "linux"))]
mod tests {
    use std::sync::mpsc;
    use std::time::Duration;
    use std::time::Instant;

    use super::Thread;

    #[test]
    fn another_thread_reads_cpu_time_and_blocks() {
        let (thread_tx, thread_rx) = mpsc::channel();
        let (go_tx, go_rx) = mpsc::channel::<()>();
        let worker = std::thread::spawn(move || {
            thread_tx.send(Thread::current()).unwrap();
            // Block for each of the first 10 messages, spin for 20 ms, then wait for the last one,
            // so that the thread still runs when it is measured.
            for _ in 0..10 {
                go_rx.recv().unwrap();
            }
            let start = Instant::now();
            while start.elapsed() < Duration::from_millis(20) {
                std::hint::spin_loop();
            }
            go_rx.recv().unwrap();
        });
        let thread = thread_rx.recv().unwrap();
        let before = thread.usage();
        for _ in 0..10 {
            std::thread::sleep(Duration::from_millis(1));
            go_tx.send(()).unwrap();
        }
        std::thread::sleep(Duration::from_millis(40));
        let used = thread.usage().since(&before);
        go_tx.send(()).unwrap();
        worker.join().unwrap();

        assert!(used.cpu >= Duration::from_millis(15), "cpu {:?}", used.cpu);
        assert!(used.blocks >= 5, "blocks {}", used.blocks);
    }
}
