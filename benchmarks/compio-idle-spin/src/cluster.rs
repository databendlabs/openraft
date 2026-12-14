//! Writes to a 3-node Raft cluster on Compio, one runtime thread per node.
//!
//! Each node runs its own `CompioRuntime` on its own thread, with the in-memory log of
//! [`LogStore`] and the state machine of [`StateMachine`]. The nodes talk through the in-process
//! network of [`Router`], so every RPC crosses threads, as it would over a socket. With
//! `--net-delay-us`, each RPC and each reply arrives that long after it was sent. The clients are
//! tasks on the leader's runtime and write in a closed loop.

use std::cell::Cell;
use std::cell::RefCell;
use std::collections::BTreeMap;
use std::rc::Rc;
use std::sync::Arc;
use std::sync::Barrier;
use std::sync::Mutex;
use std::sync::atomic::AtomicU64;
use std::sync::atomic::Ordering;
use std::time::Duration;
use std::time::Instant;

use openraft::AsyncRuntime;
use openraft::BasicNode;
use openraft::Config;
use openraft::SnapshotPolicy;
use openraft_rt_compio::CompioRuntime;

use crate::Common;
use crate::log_store::LogStore;
use crate::network::Router;
use crate::network::Rpc;
use crate::network::serve;
use crate::percentiles::Percentiles;
use crate::state_machine::StateMachine;
use crate::thread_usage::Thread;
use crate::thread_usage::Usage;
use crate::thread_usage::sqpoll_cpu;
use crate::type_config::Raft;
use crate::wire::Wire;

const NODES: u64 = 3;

#[derive(clap::Args, Clone, Debug)]
pub struct Args {
    #[command(flatten)]
    pub common: Common,

    /// The clients writing in a closed loop; 0 leaves the cluster idle.
    #[arg(long, default_value_t = 1)]
    pub clients: u64,

    /// Seconds of writes before the measured window.
    #[arg(long, default_value_t = 2)]
    pub warmup_s: u64,

    /// Seconds of the measured window.
    #[arg(long, default_value_t = 10)]
    pub secs: u64,

    /// The one-way delay of every RPC and every reply between nodes, in µs. A thread of its own
    /// spins to hand each one over on time; 0 hands them over at once, without that thread.
    #[arg(long, default_value_t = 0)]
    pub net_delay_us: u64,

    /// Replicate with Openraft's default, `stream_append_sequential()`, which sends one
    /// AppendEntries and waits for its reply before it sends the next, instead of streaming.
    #[arg(long)]
    pub sequential: bool,

    /// How long log replication holds an AppendEntries that would carry only a newer commit
    /// index, in µs; Openraft's default when not given. See `Config::commit_linger`.
    #[arg(long)]
    pub commit_linger_us: Option<u64>,
}

#[derive(Debug, serde::Serialize)]
pub struct Report {
    bench: &'static str,
    control: String,
    window_us: u64,
    sqpoll_idle_ms: u64,
    net_delay_us: u64,
    sequential: bool,
    commit_linger_us: Option<u64>,
    clients: u64,
    secs: u64,
    /// The writes that started in the measured window.
    pub writes: usize,
    /// Writes the leader rejected, which the client retried after 1 ms.
    pub rejected: u64,
    writes_per_s: f64,
    latency: Percentiles,
    /// The CPU time of each node's runtime thread over the measured window, in cores.
    pub node_cores: BTreeMap<u64, f64>,
    /// How often each node's runtime thread blocked in the kernel, per write.
    node_blocks_per_write: BTreeMap<u64, f64>,
    /// The CPU time of all node threads per write.
    cpu_us_per_write: f64,
    /// The AppendEntries requests each follower handled per write, heartbeats included.
    follower_appends_per_write: f64,
    /// The CPU time of the nodes' SQPOLL threads over the measured window, in cores; not in
    /// `node_cores` or `cpu_us_per_write`.
    sqpoll_cores: f64,
}

/// What the leader measured over the window.
struct Measured {
    latencies: Vec<u64>,
    wall: Duration,
    used: BTreeMap<u64, Usage>,
    rejected: u64,
    /// The AppendEntries requests that the followers handled over the window.
    appends: u64,
    /// The CPU time of the SQPOLL threads over the window.
    sqpoll: Duration,
}

pub fn run(args: &Args) -> Report {
    let mut inboxes = BTreeMap::new();
    let mut receivers = BTreeMap::new();
    for id in 1..=NODES {
        let (tx, rx) = flume::unbounded();
        inboxes.insert(id, tx);
        receivers.insert(id, rx);
    }
    let (wire, wire_thread) = match args.net_delay_us {
        0 => (Wire::direct(), None),
        delay => {
            let (wire, thread) = Wire::delayed(Duration::from_micros(delay));
            (wire, Some(thread))
        }
    };
    let appends = Arc::new(AtomicU64::new(0));
    let router = Router {
        inboxes: Arc::new(inboxes),
        wire,
        sequential: args.sequential,
    };
    let threads = Arc::new(Mutex::new(BTreeMap::new()));
    let started = Arc::new(Barrier::new(NODES as usize));
    let (measured_tx, measured_rx) = std::sync::mpsc::channel();

    let handles: Vec<_> = (1..=NODES)
        .map(|id| {
            let router = router.clone();
            let router_wire = router.wire.clone();
            let appends = appends.clone();
            let inbox = receivers.remove(&id).unwrap();
            let threads = threads.clone();
            let started = started.clone();
            let measured_tx = measured_tx.clone();
            let args = args.clone();
            std::thread::spawn(move || {
                threads.lock().unwrap().insert(id, Thread::current());
                // Every node thread is registered before node 1 measures them.
                started.wait();

                let mut rt = crate::runtime(&args.common);
                rt.block_on(async move {
                    let config = Config {
                        heartbeat_interval: 100,
                        election_timeout_min: 300,
                        election_timeout_max: 600,
                        snapshot_policy: SnapshotPolicy::Never,
                        commit_linger: args.commit_linger_us.map(Duration::from_micros),
                        ..Default::default()
                    };
                    let config = Arc::new(config.validate().unwrap());
                    let log = Rc::new(LogStore::default());
                    let state_machine = Rc::new(StateMachine::default());
                    let raft = Raft::new(id, config, router, log, state_machine).await.unwrap();
                    let server = CompioRuntime::spawn(serve(raft.clone(), inbox, router_wire, appends.clone()));
                    if id == 1 {
                        let threads = threads.lock().unwrap().clone();
                        measured_tx.send(lead_and_write(&raft, &args, threads, &appends).await).unwrap();
                    }
                    server.await.unwrap();
                    raft.shutdown().await.unwrap();
                });
            })
        })
        .collect();

    let measured = measured_rx.recv().unwrap();
    for inbox in router.inboxes.values() {
        inbox.send(Rpc::Shutdown).ok();
    }
    for handle in handles {
        handle.join().unwrap();
    }
    if let Some(thread) = wire_thread {
        thread.stop();
    }
    report(args, measured)
}

/// Elect node 1, run the clients on its runtime, and measure the window after the warm-up.
async fn lead_and_write(raft: &Raft, args: &Args, threads: BTreeMap<u64, Thread>, appends: &AtomicU64) -> Measured {
    let members: BTreeMap<u64, BasicNode> = (1..=NODES).map(|id| (id, BasicNode::default())).collect();
    raft.initialize(members).await.unwrap();
    // An elected leader rejects writes until a quorum has acknowledged it.
    raft.wait(Some(Duration::from_secs(10)))
        .leader_with_quorum_acked(None, "node 1 leads")
        .await
        .unwrap();

    let measure_from = Instant::now() + Duration::from_secs(args.warmup_s);
    let end = measure_from + Duration::from_secs(args.secs);
    let latencies = Rc::new(RefCell::new(Vec::new()));
    let rejected = Rc::new(Cell::new(0u64));
    let clients: Vec<_> = (0..args.clients)
        .map(|client| {
            let raft = raft.clone();
            let latencies = latencies.clone();
            let rejected = rejected.clone();
            CompioRuntime::spawn(async move {
                let mut value = client << 32;
                loop {
                    let t0 = Instant::now();
                    if t0 >= end {
                        break;
                    }
                    if let Err(e) = raft.client_write(value).await {
                        // A rejection, such as an expired lease, means the leader stalled.
                        eprintln!("client {client}: write rejected: {e}");
                        rejected.set(rejected.get() + 1);
                        CompioRuntime::sleep(Duration::from_millis(1)).await;
                        continue;
                    }
                    value += 1;
                    if t0 >= measure_from {
                        latencies.borrow_mut().push(t0.elapsed().as_nanos() as u64);
                    }
                }
            })
        })
        .collect();

    let usage = || threads.iter().map(|(id, thread)| (*id, thread.usage())).collect::<BTreeMap<_, _>>();
    CompioRuntime::sleep_until(measure_from).await;
    let (start, before, appends_before, sqpoll_before) =
        (Instant::now(), usage(), appends.load(Ordering::Relaxed), sqpoll_cpu());
    CompioRuntime::sleep_until(end).await;
    let (stop, after, appends_after, sqpoll_after) =
        (Instant::now(), usage(), appends.load(Ordering::Relaxed), sqpoll_cpu());
    for client in clients {
        client.await.unwrap();
    }

    Measured {
        latencies: latencies.take(),
        wall: stop - start,
        used: after.iter().map(|(id, usage)| (*id, usage.since(&before[id]))).collect(),
        rejected: rejected.get(),
        // The leader handles none; only the followers do.
        appends: appends_after - appends_before,
        sqpoll: sqpoll_after.saturating_sub(sqpoll_before),
    }
}

fn report(args: &Args, measured: Measured) -> Report {
    let Measured {
        mut latencies,
        wall,
        used,
        rejected,
        appends,
        sqpoll,
    } = measured;
    let writes = latencies.len();
    let cpu: Duration = used.values().map(|usage| usage.cpu).sum();
    Report {
        bench: "cluster",
        control: args.common.control.clone(),
        window_us: args.common.window_us,
        sqpoll_idle_ms: args.common.sqpoll_idle_ms,
        net_delay_us: args.net_delay_us,
        sequential: args.sequential,
        commit_linger_us: args.commit_linger_us,
        clients: args.clients,
        secs: args.secs,
        writes,
        rejected,
        writes_per_s: writes as f64 / args.secs as f64,
        latency: Percentiles::of(&mut latencies),
        node_cores: used.iter().map(|(id, usage)| (*id, usage.cpu.as_secs_f64() / wall.as_secs_f64())).collect(),
        node_blocks_per_write: used.iter().map(|(id, usage)| (*id, usage.blocks as f64 / writes as f64)).collect(),
        cpu_us_per_write: cpu.as_secs_f64() * 1e6 / writes as f64,
        follower_appends_per_write: appends as f64 / (NODES - 1) as f64 / writes as f64,
        sqpoll_cores: sqpoll.as_secs_f64() / wall.as_secs_f64(),
    }
}

#[cfg(test)]
mod tests {
    use super::Args;
    use super::run;
    use crate::Common;

    #[test]
    fn a_short_run_commits_writes_with_and_without_spinning_or_delay() {
        for (window_us, net_delay_us, sequential) in [(0, 0, false), (50, 0, false), (50, 200, false), (0, 200, true)] {
            let args = Args {
                common: Common {
                    window_us,
                    sqpoll_idle_ms: 0,
                    control: "none".to_string(),
                },
                clients: 2,
                warmup_s: 0,
                secs: 1,
                net_delay_us,
                sequential,
                commit_linger_us: None,
            };
            let report = run(&args);
            let case = format!("window {window_us} µs, delay {net_delay_us} µs, sequential {sequential}");
            assert!(report.writes > 0, "{case}: no write committed");
            assert_eq!(report.rejected, 0, "{case}");
            assert_eq!(report.node_cores.len(), 3, "{case}");
        }
    }
}
