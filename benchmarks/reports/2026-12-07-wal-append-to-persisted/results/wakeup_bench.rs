//! Time from a send on `std::sync::mpsc::sync_channel` to the receiving thread running, as
//! chunked-wal's flush worker receives a write request. One request every `interval_us`.
//!
//! Usage: wakeup-bench MODE INTERVAL_US COUNT
//!   block: the receiver blocks in `recv()`, as the flush worker does
//!   spin:  the receiver polls `try_recv()` without sleeping, the floor of a hand-off
use std::sync::mpsc::{sync_channel, TryRecvError};
use std::time::{Duration, Instant};

fn main() {
    let args: Vec<String> = std::env::args().collect();
    let mode = args.get(1).cloned().unwrap_or_else(|| "block".to_string());
    let interval = Duration::from_micros(args.get(2).map_or(5000, |a| a.parse().unwrap()));
    let count: usize = args.get(3).map_or(6000, |a| a.parse().unwrap());
    let (tx, rx) = sync_channel::<Instant>(1024);
    let (done_tx, done_rx) = sync_channel::<u64>(count + 1);
    let spin = mode == "spin";
    let worker = std::thread::spawn(move || loop {
        let sent = if spin {
            loop {
                match rx.try_recv() {
                    Ok(sent) => break Some(sent),
                    Err(TryRecvError::Empty) => std::hint::spin_loop(),
                    Err(TryRecvError::Disconnected) => break None,
                }
            }
        } else {
            rx.recv().ok()
        };
        let Some(sent) = sent else { return };
        done_tx.send(sent.elapsed().as_nanos() as u64).unwrap();
    });
    let mut next = Instant::now() + interval;
    for _ in 0..count {
        // Sleep to the next send without drifting, then spin the last 100 µs, so the sender is
        // running when it sends, as RaftCore's thread is.
        let now = Instant::now();
        if next > now + Duration::from_micros(100) {
            std::thread::sleep(next - now - Duration::from_micros(100));
        }
        while Instant::now() < next {
            std::hint::spin_loop();
        }
        tx.send(Instant::now()).unwrap();
        next += interval;
    }
    drop(tx);
    worker.join().unwrap();
    let mut v: Vec<u64> = done_rx.try_iter().collect();
    v.sort_unstable();
    let p = |q: f64| v[((v.len() as f64 * q) as usize).min(v.len() - 1)] as f64 / 1000.0;
    let mean = v.iter().sum::<u64>() as f64 / v.len() as f64 / 1000.0;
    println!("{mode:5} interval {:>6} us  n {:>5}  p50 {:7.1} us  p90 {:7.1}  p99 {:7.1}  mean {:7.1}",
        interval.as_micros(), v.len(), p(0.5), p(0.9), p(0.99), mean);
}
