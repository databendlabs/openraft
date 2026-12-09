//! Time from a send on `std::sync::mpsc::sync_channel` to the receiving thread running, when the
//! receiver polls for a bounded window after each message before it blocks.
//!
//! Extends `benchmarks/reports/2026-12-07-wal-append-to-persisted/results/wakeup_bench.rs`, whose
//! receiver either always blocked or always polled.
//!
//! Usage: wakeup-bench SPIN_US INTERVAL_US COUNT [BURST GAP_US]
//!   SPIN_US      how long the receiver polls `try_recv()` after each message before it blocks in
//!                `recv()`: 0 blocks at once, `inf` never blocks
//!   INTERVAL_US  the time between the starts of two bursts
//!   COUNT        the number of bursts
//!   BURST GAP_US each burst has BURST messages, GAP_US apart, like the hops of one write; 1 and 0
//!                by default
//!
//! The first message of a burst follows the previous burst's last one by INTERVAL_US - (BURST - 1)
//! × GAP_US; each later one follows the message before it by GAP_US. The two are reported apart,
//! with the receiver's CPU time per message, which includes its polling, and how late the sender
//! sent, which must stay well below GAP_US for the gaps to hold.
use std::sync::mpsc::TryRecvError;
use std::sync::mpsc::sync_channel;
use std::time::Duration;
use std::time::Instant;

fn main() {
    let args: Vec<String> = std::env::args().collect();
    let spin_arg = args.get(1).cloned().unwrap_or_else(|| "0".to_string());
    let spin = if spin_arg == "inf" { None } else { Some(Duration::from_micros(spin_arg.parse().unwrap())) };
    let interval = Duration::from_micros(args.get(2).map_or(5000, |a| a.parse().unwrap()));
    let count: usize = args.get(3).map_or(2000, |a| a.parse().unwrap());
    let burst: usize = args.get(4).map_or(1, |a| a.parse().unwrap());
    let gap = Duration::from_micros(args.get(5).map_or(0, |a| a.parse().unwrap()));
    assert!(burst >= 1 && gap * (burst as u32 - 1) < interval, "a burst must fit in the interval");

    let (tx, rx) = sync_channel::<(Instant, usize)>(1024);
    let receiver = std::thread::spawn(move || {
        let mut latencies = (Vec::new(), Vec::new());
        // Of the first and of the later messages, how many a poll caught, without a wake-up.
        let mut polled = (0usize, 0usize);
        let mut last = Instant::now();
        let cpu_start = thread_cpu_ns();
        loop {
            let message = loop {
                match rx.try_recv() {
                    Ok(message) => break Some((message, true)),
                    Err(TryRecvError::Disconnected) => break None,
                    Err(TryRecvError::Empty) => {}
                }
                match spin {
                    Some(window) if last.elapsed() >= window => break rx.recv().ok().map(|m| (m, false)),
                    _ => std::hint::spin_loop(),
                }
            };
            let Some(((sent, position), by_poll)) = message else { break };
            last = Instant::now();
            let latency = (last - sent).as_nanos() as u64;
            if position == 0 {
                latencies.0.push(latency);
                polled.0 += by_poll as usize;
            } else {
                latencies.1.push(latency);
                polled.1 += by_poll as usize;
            }
        }
        (latencies, polled, thread_cpu_ns() - cpu_start)
    });

    let mut next = Instant::now() + interval;
    let mut late = Vec::with_capacity(count * burst);
    for _ in 0..count {
        for position in 0..burst {
            let due = next + gap * position as u32;
            wait_until(due);
            let sent = Instant::now();
            tx.send((sent, position)).unwrap();
            late.push((sent - due).as_nanos() as u64);
        }
        next += interval;
    }
    drop(tx);
    let ((first, later), polled, cpu_ns) = receiver.join().unwrap();

    let first_gap = interval - gap * (burst as u32 - 1);
    print!("spin {spin_arg:>3} us  burst {burst} gap {:>3} us  first(gap {:>4} us) polled {:>5} {}", gap.as_micros(),
        first_gap.as_micros(), polled.0, summary(first));
    if !later.is_empty() {
        print!("  later polled {:>5} {}", polled.1, summary(later));
    }
    let messages = (count * burst) as f64;
    late.sort_unstable();
    let late_p99 = late[(late.len() * 99 / 100).min(late.len() - 1)] as f64 / 1000.0;
    println!("  cpu/msg {:7.1} us  send late p99 {late_p99:.1} us", cpu_ns as f64 / messages / 1000.0);
}

/// Sleep until 1 ms before `due`, then spin, so that the sender is running when it sends, as
/// RaftCore's thread is, and sends on time: a sleep can overrun by more than 100 µs on macOS, and
/// the sender spins through each burst.
fn wait_until(due: Instant) {
    let now = Instant::now();
    if due > now + Duration::from_millis(1) {
        std::thread::sleep(due - now - Duration::from_millis(1));
    }
    while Instant::now() < due {
        std::hint::spin_loop();
    }
}

fn summary(mut v: Vec<u64>) -> String {
    v.sort_unstable();
    let p = |q: f64| v[((v.len() as f64 * q) as usize).min(v.len() - 1)] as f64 / 1000.0;
    let mean = v.iter().sum::<u64>() as f64 / v.len() as f64 / 1000.0;
    format!("n {:>5} p50 {:6.1} p90 {:6.1} p99 {:6.1} mean {:6.1}", v.len(), p(0.5), p(0.9), p(0.99), mean)
}

#[repr(C)]
struct Timespec {
    tv_sec: i64,
    tv_nsec: i64,
}

unsafe extern "C" {
    fn clock_gettime(clock: i32, time: *mut Timespec) -> i32;
}

#[cfg(target_os = "linux")]
const CLOCK_THREAD_CPUTIME_ID: i32 = 3;
#[cfg(target_os = "macos")]
const CLOCK_THREAD_CPUTIME_ID: i32 = 16;

/// The CPU time of the calling thread, in nanoseconds.
fn thread_cpu_ns() -> u64 {
    let mut time = Timespec { tv_sec: 0, tv_nsec: 0 };
    // SAFETY: `time` is a valid `timespec` for the call to write, and both supported hosts have a
    // per-thread CPU clock.
    let result = unsafe { clock_gettime(CLOCK_THREAD_CPUTIME_ID, &mut time) };
    assert_eq!(0, result, "clock_gettime(CLOCK_THREAD_CPUTIME_ID) failed");
    time.tv_sec as u64 * 1_000_000_000 + time.tv_nsec as u64
}
