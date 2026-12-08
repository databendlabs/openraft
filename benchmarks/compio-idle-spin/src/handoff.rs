//! One-way hand-off latency into a Compio runtime, from a thread that sends after a set gap.
//!
//! A task of the runtime waits on a flume channel, as Openraft's tasks wait on `AsyncRuntime`
//! channels. The sender waits until the task has handled the previous message, then for
//! `--gap-us` more, then sends the current time. The task records how long the message took to
//! reach it. With a spin window longer than the gap, the runtime is still polling when the message
//! arrives; with a shorter one, it has blocked in the kernel and must be woken.

use std::hint::spin_loop;
use std::sync::Arc;
use std::sync::atomic::AtomicU64;
use std::sync::atomic::Ordering;
use std::time::Duration;
use std::time::Instant;

use openraft::AsyncRuntime;
use openraft_rt_compio::CompioRuntime;

use crate::Common;
use crate::percentiles::Percentiles;
use crate::thread_usage::Thread;
use crate::thread_usage::sqpoll_cpu;

/// Below this gap the sender only spins; above it, it sleeps for the rest first.
const SPIN_ONLY_GAP: Duration = Duration::from_micros(300);

#[derive(clap::Args, Clone, Debug)]
pub struct Args {
    #[command(flatten)]
    pub common: Common,

    /// How long the sender waits after the task handled the previous message, in µs.
    #[arg(long, default_value_t = 0)]
    pub gap_us: u64,

    /// The number of messages.
    #[arg(long, default_value_t = 2000)]
    pub samples: usize,
}

#[derive(Debug, serde::Serialize)]
pub struct Report {
    bench: &'static str,
    control: String,
    window_us: u64,
    sqpoll_idle_ms: u64,
    gap_us: u64,
    /// From just before `send()` until the task ran with the message.
    pub latency: Percentiles,
    /// How long `send()` took on the sending thread, which wakes the runtime if it blocked.
    pub send_cost: Percentiles,
    /// The CPU time of the runtime thread over the run, as a share of one core.
    recv_cpu_pct: f64,
    /// How often the runtime thread blocked in the kernel, per message.
    pub recv_blocks_per_msg: f64,
    /// The CPU time of the runtime's SQPOLL thread over the run, as a share of one core.
    sqpoll_cpu_pct: f64,
    wall_s: f64,
}

pub fn run(args: &Args) -> Report {
    let gap = Duration::from_micros(args.gap_us);
    let samples = args.samples;

    let (tx, rx) = flume::unbounded::<(u64, Instant)>();
    let handled = Arc::new(AtomicU64::new(0));
    let (thread_tx, thread_rx) = std::sync::mpsc::channel();

    let receiver = {
        let handled = handled.clone();
        let common = args.common.clone();
        std::thread::spawn(move || {
            thread_tx.send(Thread::current()).unwrap();
            let mut rt = crate::runtime(&common);
            rt.block_on(async move {
                let task = CompioRuntime::spawn(async move {
                    let mut latencies = Vec::with_capacity(samples);
                    while let Ok((seq, sent)) = rx.recv_async().await {
                        latencies.push(sent.elapsed().as_nanos() as u64);
                        handled.store(seq, Ordering::Release);
                    }
                    latencies
                });
                task.await.unwrap()
            })
        })
    };
    let receiver_thread = thread_rx.recv().unwrap();

    // Let the runtime start and the spin window of its start pass.
    std::thread::sleep(Duration::from_millis(20));

    let mut send_cost = Vec::with_capacity(samples);
    let usage0 = receiver_thread.usage();
    let sqpoll0 = sqpoll_cpu();
    let t0 = Instant::now();
    for seq in 1..=samples as u64 {
        let deadline = Instant::now() + Duration::from_secs(5);
        while handled.load(Ordering::Acquire) != seq - 1 {
            assert!(
                Instant::now() < deadline,
                "message {} was not handled within 5 s",
                seq - 1
            );
            spin_loop();
        }
        let send_at = Instant::now() + gap;
        if gap > SPIN_ONLY_GAP {
            std::thread::sleep(gap - SPIN_ONLY_GAP);
        }
        while Instant::now() < send_at {
            spin_loop();
        }
        let sent = Instant::now();
        tx.send((seq, sent)).unwrap();
        send_cost.push(sent.elapsed().as_nanos() as u64);
    }
    while handled.load(Ordering::Acquire) != samples as u64 {
        spin_loop();
    }
    let wall = t0.elapsed();
    let used = receiver_thread.usage().since(&usage0);
    let sqpoll_used = sqpoll_cpu().saturating_sub(sqpoll0);
    drop(tx);

    let mut latencies = receiver.join().unwrap();
    Report {
        bench: "handoff",
        control: args.common.control.clone(),
        window_us: args.common.window_us,
        sqpoll_idle_ms: args.common.sqpoll_idle_ms,
        gap_us: args.gap_us,
        latency: Percentiles::of(&mut latencies),
        send_cost: Percentiles::of(&mut send_cost),
        recv_cpu_pct: used.cpu.as_secs_f64() / wall.as_secs_f64() * 100.0,
        recv_blocks_per_msg: used.blocks as f64 / samples as f64,
        sqpoll_cpu_pct: sqpoll_used.as_secs_f64() / wall.as_secs_f64() * 100.0,
        wall_s: wall.as_secs_f64(),
    }
}

#[cfg(test)]
mod tests {
    use super::Args;
    use super::run;
    use crate::Common;

    #[test]
    fn every_message_reaches_the_task() {
        for (window_us, sqpoll_idle_ms) in [(0, 0), (1000, 0), (0, 10)] {
            let args = Args {
                common: Common {
                    window_us,
                    sqpoll_idle_ms,
                    control: "none".to_string(),
                },
                gap_us: 20,
                samples: 200,
            };
            let report = run(&args);
            assert_eq!(report.latency.n, 200);
            assert_eq!(report.send_cost.n, 200);
            assert!(report.latency.p50_us > 0.0);
        }
    }
}
