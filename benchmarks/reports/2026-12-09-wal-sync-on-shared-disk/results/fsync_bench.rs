//! Time `fdatasync` of paced 300-byte writes from one or more writer threads, each on its own
//! file in one directory, as the WAL flush workers of nodes that share one disk sync their logs.
//!
//! Usage: fsync-bench MODE WRITERS INTERVAL_US COUNT DIR [OFFSET_US]
//!   grow:      write each record at the end of a file that grows, as a WAL appends
//!   overwrite: write each record into a file written and synced in full first, so that no sync
//!              changes the file's size
//! Writer k starts OFFSET_US × k after writer 0, 150 µs by default, like followers that append
//! after the leader. Prints the sync latency of each writer and of all writers together.
use std::fs::File;
use std::fs::OpenOptions;
use std::io::Write;
use std::os::unix::fs::FileExt;
use std::path::PathBuf;
use std::time::Duration;
use std::time::Instant;

const RECORD: usize = 300;

fn main() {
    let args: Vec<String> = std::env::args().collect();
    let mode = args.get(1).cloned().unwrap_or_else(|| "grow".to_string());
    assert!(mode == "grow" || mode == "overwrite", "MODE is grow or overwrite");
    let writers: usize = args.get(2).map_or(1, |a| a.parse().unwrap());
    let interval = Duration::from_micros(args.get(3).map_or(5000, |a| a.parse().unwrap()));
    let count: usize = args.get(4).map_or(6000, |a| a.parse().unwrap());
    let dir = PathBuf::from(args.get(5).expect("DIR"));
    let offset = Duration::from_micros(args.get(6).map_or(150, |a| a.parse().unwrap()));

    std::fs::create_dir_all(&dir).unwrap();
    let paths: Vec<PathBuf> = (0..writers).map(|k| dir.join(format!("fsync-bench-{k}.dat"))).collect();
    let files: Vec<File> = paths
        .iter()
        .map(|path| {
            let options = OpenOptions::new().create(true).truncate(true).write(true).clone();
            let mut file = options.open(path).unwrap();
            if mode == "overwrite" {
                file.write_all(&vec![0; RECORD * count]).unwrap();
                file.sync_all().unwrap();
            }
            file
        })
        .collect();
    // Make the new files' directory entries durable before the timed syncs.
    File::open(&dir).unwrap().sync_all().unwrap();

    let start = Instant::now() + Duration::from_millis(100);
    let threads: Vec<_> = files
        .into_iter()
        .enumerate()
        .map(|(k, file)| {
            std::thread::spawn(move || {
                let record = [b'x'; RECORD];
                let mut syncs = Vec::with_capacity(count);
                for i in 0..count {
                    wait_until(start + offset * k as u32 + interval * i as u32);
                    file.write_all_at(&record, (i * RECORD) as u64).unwrap();
                    let syncing = Instant::now();
                    file.sync_data().unwrap();
                    syncs.push(syncing.elapsed().as_nanos() as u64);
                }
                syncs
            })
        })
        .collect();
    let per_writer: Vec<Vec<u64>> = threads.into_iter().map(|t| t.join().unwrap()).collect();
    for path in &paths {
        std::fs::remove_file(path).unwrap();
    }

    let interval_us = interval.as_micros();
    for (k, syncs) in per_writer.iter().enumerate() {
        report(&format!("{mode} writers {writers} interval {interval_us} us  writer {k}"), syncs.clone());
    }
    report(&format!("{mode} writers {writers} interval {interval_us} us  all     "), per_writer.concat());
}

/// Sleep until 100 µs before `due`, then spin, so that each write starts on time.
fn wait_until(due: Instant) {
    let now = Instant::now();
    if due > now + Duration::from_micros(100) {
        std::thread::sleep(due - now - Duration::from_micros(100));
    }
    while Instant::now() < due {
        std::hint::spin_loop();
    }
}

fn report(label: &str, mut v: Vec<u64>) {
    v.sort_unstable();
    let p = |q: f64| v[((v.len() as f64 * q) as usize).min(v.len() - 1)] as f64 / 1000.0;
    let mean = v.iter().sum::<u64>() as f64 / v.len() as f64 / 1000.0;
    println!("{label}  n {:>5}  sync p50 {:7.1} us  p90 {:7.1}  p99 {:7.1}  mean {:7.1}",
        v.len(), p(0.5), p(0.9), p(0.99), mean);
}
