//! Measure the clock of a CPU just after it wakes from an idle gap (#2728).
//!
//!     wake_probe <gap_us> <wakes> <slice_ns> <slices> [--spin]
//!
//! The probe thread pins nothing itself: run it under `taskset`. Each wake sleeps `gap_us` with
//! `clock_nanosleep`, then runs `slices` slices of a fixed dependent loop and records how long each
//! slice took. The loop's iterations per slice are calibrated once, after 200 ms of spinning, so
//! that one slice takes `slice_ns` at the clock reached then. A slice's speed is calibration time
//! over its time: 1.0 at that clock, 0.5 at half of it. `--spin` busy-waits the gap instead of
//! sleeping, as a CPU kept out of every idle state would.
//!
//! Prints one header line, then for each slice index the p10, p50 and p90 of its speed over the
//! wakes, and the wake latency: how late `clock_nanosleep` returned, p50 and p99, µs.
//!
//! `--log PATH` writes one line per wake to PATH: the wake's CLOCK_MONOTONIC time, ns, how
//! late it was, ns, and the time until its first slice of at least 0.6 speed, ns, from the wake, or
//! -1 if none of its slices reached it.
//!
//! `--neighbor CPU OFFSET_US BUSY_US` also runs a thread on CPU, which wakes OFFSET_US before each
//! of the probe's wakes and spins BUSY_US, so that another core of the socket is busy shortly
//! before the probe wakes. Both threads then sleep to absolute deadlines one period apart, the gap
//! plus 1 ms, with a timer slack of 1 ns; the probe thread runs on the first CPU of its affinity.

use std::hint::black_box;
use std::time::Duration;
use std::time::Instant;

extern "C" {
    fn prctl(option: i32, arg2: u64, arg3: u64, arg4: u64, arg5: u64) -> i32;
    fn sched_setaffinity(pid: i32, size: usize, mask: *const u64) -> i32;
}

#[repr(C)]
struct Timespec {
    tv_sec: i64,
    tv_nsec: i64,
}

extern "C" {
    fn clock_gettime(clock: i32, ts: *mut Timespec) -> i32;
}

fn monotonic_ns() -> i128 {
    let mut ts = Timespec { tv_sec: 0, tv_nsec: 0 };
    // CLOCK_MONOTONIC
    assert_eq!(unsafe { clock_gettime(1, &mut ts) }, 0);
    ts.tv_sec as i128 * 1_000_000_000 + ts.tv_nsec as i128
}

fn pin(cpu: usize) {
    let mut mask = [0u64; 16];
    mask[cpu / 64] |= 1 << (cpu % 64);
    let ret = unsafe { sched_setaffinity(0, std::mem::size_of_val(&mask), mask.as_ptr()) };
    assert_eq!(ret, 0, "sched_setaffinity({cpu})");
}

fn no_timer_slack() {
    // PR_SET_TIMERSLACK
    let ret = unsafe { prctl(29, 1, 0, 0, 0) };
    assert_eq!(ret, 0, "prctl(PR_SET_TIMERSLACK)");
}

fn work(iterations: u64) -> u64 {
    let mut x = 0x9e37_79b9_7f4a_7c15u64;
    for _ in 0..iterations {
        x = x.wrapping_mul(6364136223846793005).wrapping_add(1442695040888963407);
        x ^= x >> 29;
    }
    black_box(x)
}

fn sleep_until(deadline: Instant, spin: bool) {
    if spin {
        while Instant::now() < deadline {
            std::hint::spin_loop();
        }
        return;
    }
    let now = Instant::now();
    if deadline > now {
        std::thread::sleep(deadline - now);
    }
}

fn pct(sorted: &[f64], q: f64) -> f64 {
    let i = ((sorted.len() as f64 - 1.0) * q).round() as usize;
    sorted[i]
}

fn main() {
    let args: Vec<String> = std::env::args().collect();
    if args.len() < 5 {
        eprintln!("usage: wake_probe <gap_us> <wakes> <slice_ns> <slices> [--spin]");
        std::process::exit(2);
    }
    let gap = Duration::from_micros(args[1].parse().expect("gap_us"));
    let wakes: usize = args[2].parse().expect("wakes");
    let slice_ns: f64 = args[3].parse().expect("slice_ns");
    let slices: usize = args[4].parse().expect("slices");
    let spin = args.iter().any(|a| a == "--spin");
    let log_path = args.iter().position(|a| a == "--log").map(|i| args[i + 1].clone());
    let mut log = Vec::with_capacity(wakes);
    let neighbor = args.iter().position(|a| a == "--neighbor").map(|i| {
        let cpu: usize = args[i + 1].parse().expect("neighbor cpu");
        let offset = Duration::from_micros(args[i + 2].parse().expect("offset_us"));
        let busy = Duration::from_micros(args[i + 3].parse().expect("busy_us"));
        (cpu, offset, busy)
    });

    // Reach the highest clock first, then size a slice at it.
    let warm = Instant::now();
    while warm.elapsed() < Duration::from_millis(200) {
        work(10_000);
    }
    let probe = 1_000_000;
    let mut best = f64::MAX;
    for _ in 0..20 {
        let t = Instant::now();
        work(probe);
        best = best.min(t.elapsed().as_nanos() as f64);
    }
    let iterations = ((probe as f64) * slice_ns / best).max(1.0) as u64;
    let calibrated = {
        let mut best = f64::MAX;
        for _ in 0..50 {
            let t = Instant::now();
            work(iterations);
            best = best.min(t.elapsed().as_nanos() as f64);
        }
        best
    };

    let mut speed = vec![Vec::with_capacity(wakes); slices];
    let mut late = Vec::with_capacity(wakes);
    let period = gap + Duration::from_millis(1);
    let start = Instant::now() + Duration::from_millis(20);
    let mut neighbor_thread = None;
    if let Some((cpu, offset, busy)) = neighbor {
        no_timer_slack();
        neighbor_thread = Some(std::thread::spawn(move || {
            pin(cpu);
            no_timer_slack();
            for k in 1..=wakes as u32 {
                let wake = start + period * k - offset;
                sleep_until(wake, false);
                let until = Instant::now() + busy;
                while Instant::now() < until {
                    std::hint::spin_loop();
                }
            }
        }));
    }
    let mut deadline = if neighbor.is_some() { start + period } else { Instant::now() + gap };
    for k in 1..=wakes as u32 {
        if neighbor.is_some() {
            deadline = start + period * k;
        }
        sleep_until(deadline, spin);
        let woke = Instant::now();
        late.push(woke.saturating_duration_since(deadline).as_nanos() as f64 / 1000.0);
        let mut last = woke;
        let mut fast_at: i64 = -1;
        for s in speed.iter_mut() {
            work(iterations);
            let now = Instant::now();
            let v = calibrated / (now - last).as_nanos() as f64;
            if fast_at < 0 && v >= 0.6 {
                fast_at = (last - woke).as_nanos() as i64;
            }
            s.push(v);
            last = now;
        }
        log.push((woke, woke.saturating_duration_since(deadline).as_nanos(), fast_at));
        if neighbor.is_none() {
            deadline = Instant::now() + gap;
        }
    }
    if let Some(t) = neighbor_thread {
        t.join().unwrap();
    }

    if let Some(path) = log_path {
        // Instant is CLOCK_MONOTONIC on Linux: read both together once, then convert.
        let (base, base_ns) = (Instant::now(), monotonic_ns());
        let mut text = String::new();
        for (woke, late, fast_at) in &log {
            let since = base_ns - (base - *woke).as_nanos() as i128;
            text.push_str(&format!("{since}\t{late}\t{fast_at}\n"));
        }
        std::fs::write(path, text).expect("write log");
    }
    late.sort_by(f64::total_cmp);
    println!(
        "gap_us={} neighbor={:?} wakes={} slice_ns={:.0} iterations={} spin={} late_p50_us={:.1} late_p99_us={:.1}",
        gap.as_micros(),
        neighbor.map(|(cpu, offset, busy)| (cpu, offset.as_micros(), busy.as_micros())),
        wakes,
        calibrated,
        iterations,
        spin,
        pct(&late, 0.5),
        pct(&late, 0.99)
    );
    for (i, s) in speed.iter_mut().enumerate() {
        s.sort_by(f64::total_cmp);
        println!("{}\t{:.3}\t{:.3}\t{:.3}", i, pct(s, 0.1), pct(s, 0.5), pct(s, 0.9));
    }
}
