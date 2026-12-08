//! Measure what `CompioRuntime::with_idle_spin()` changes: the latency of a hand-off into a Compio
//! runtime, and the writes of a 3-node Raft cluster whose nodes each run on their own runtime.
//!
//! Each run prints one JSON line; `scripts/run_grid.sh` runs the grid of the report and
//! `scripts/summarize.py` turns its output into tables.

mod cluster;
mod handoff;
mod log_store;
mod network;
mod percentiles;
mod state_machine;
mod thread_usage;
mod type_config;
mod wire;

use std::time::Duration;

use clap::Parser;
use clap::Subcommand;
use openraft::AsyncRuntime;
use openraft_rt_compio::CompioRuntime;
use openraft_rt_compio::compio::driver::ProactorBuilder;
use openraft_rt_compio::compio::runtime::RuntimeBuilder;

#[derive(Parser)]
#[command(about = "Compare CompioRuntime with and without an idle spin window")]
struct Cli {
    #[command(subcommand)]
    bench: Bench,
}

#[derive(Subcommand)]
enum Bench {
    /// One-way latency of messages sent from a plain thread to a task of a Compio runtime.
    Handoff(handoff::Args),
    /// Writes to a 3-node Raft cluster, one Compio runtime thread per node.
    Cluster(cluster::Args),
}

/// The options both benchmarks take.
#[derive(clap::Args, Clone, Debug)]
pub struct Common {
    /// How long each runtime keeps polling after a task last ran, in µs; 0 turns spinning off.
    #[arg(long, default_value_t = 0)]
    pub window_us: u64,

    /// Give each runtime's io_uring a kernel thread that polls its submission queue (SQPOLL), and
    /// sleeps after this many ms without a submission; 0 leaves SQPOLL off. Off Linux, Compio
    /// ignores it.
    #[arg(long, default_value_t = 0)]
    pub sqpoll_idle_ms: u64,

    /// A label copied to the output, such as `busy` for a run beside busy loops.
    #[arg(long, default_value = "none")]
    pub control: String,
}

/// A single-threaded Compio runtime with the spin window and SQPOLL setting of `common`.
pub fn runtime(common: &Common) -> CompioRuntime {
    let rt = match common.sqpoll_idle_ms {
        0 => CompioRuntime::new(1),
        idle_ms => {
            let mut proactor = ProactorBuilder::new();
            proactor.sqpoll_idle(Duration::from_millis(idle_ms));
            let rt = RuntimeBuilder::new().with_proactor(proactor).build().expect("build a Compio runtime with SQPOLL");
            CompioRuntime::from_runtime(rt)
        }
    };
    rt.with_idle_spin(Duration::from_micros(common.window_us))
}

fn main() {
    let line = match Cli::parse().bench {
        Bench::Handoff(args) => serde_json::to_string(&handoff::run(&args)),
        Bench::Cluster(args) => serde_json::to_string(&cluster::run(&args)),
    };
    println!("{}", line.expect("a report serializes to JSON"));
}
