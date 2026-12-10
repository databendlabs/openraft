//! TCP echo round trips on loopback, to measure the delay netem adds to a port.
//!
//! Usage: echo_probe <port> <count> <gap_us> [payload_bytes]
//!
//! A server thread echoes each message on 127.0.0.1:<port>; the client sends one message every
//! <gap_us>, waits for its echo and records the round trip. Both sockets set TCP_NODELAY. Run it
//! once without netem and once with it on the port; half the difference of the round trips is
//! what netem adds each way, timer overshoot included.

use std::io::Read;
use std::io::Write;
use std::net::TcpListener;
use std::net::TcpStream;
use std::thread;
use std::time::Duration;
use std::time::Instant;

fn main() {
    let args: Vec<String> = std::env::args().collect();
    if args.len() < 4 {
        eprintln!("usage: echo_probe <port> <count> <gap_us> [payload_bytes]");
        std::process::exit(2);
    }
    let port: u16 = args[1].parse().expect("port");
    let count: usize = args[2].parse().expect("count");
    let gap = Duration::from_micros(args[3].parse().expect("gap_us"));
    let size: usize = args.get(4).map_or(64, |s| s.parse().expect("payload_bytes"));

    let listener = TcpListener::bind(("127.0.0.1", port)).expect("bind");
    let server = thread::spawn(move || {
        let (mut stream, _) = listener.accept().expect("accept");
        stream.set_nodelay(true).unwrap();
        let mut buf = vec![0u8; size];
        while stream.read_exact(&mut buf).is_ok() {
            stream.write_all(&buf).unwrap();
        }
    });

    let mut stream = TcpStream::connect(("127.0.0.1", port)).expect("connect");
    stream.set_nodelay(true).unwrap();
    let mut buf = vec![7u8; size];
    let warmup = 100;
    let mut rtts = Vec::with_capacity(count);
    for i in 0..warmup + count {
        thread::sleep(gap);
        let start = Instant::now();
        stream.write_all(&buf).unwrap();
        stream.read_exact(&mut buf).unwrap();
        let rtt = start.elapsed();
        if i >= warmup {
            rtts.push(rtt.as_nanos() as f64 / 1000.0);
        }
    }
    drop(stream);
    server.join().unwrap();

    rtts.sort_by(|a, b| a.partial_cmp(b).unwrap());
    let at = |q: f64| rtts[((rtts.len() - 1) as f64 * q).round() as usize];
    let mean = rtts.iter().sum::<f64>() / rtts.len() as f64;
    println!(
        "port {port} n {count} gap {} us payload {size} B  rtt us: min {:.1} p50 {:.1} p90 {:.1} p99 {:.1} max {:.1} mean {:.1}",
        gap.as_micros(),
        rtts[0],
        at(0.5),
        at(0.9),
        at(0.99),
        rtts[rtts.len() - 1],
        mean
    );
}
