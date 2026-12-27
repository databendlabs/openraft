//! Separate-process benchmark node, reusing example stores. The WAL backend serves and sends Raft
//! RPCs with its own copy of `network-v2-http`, which the write trace stamps; the RocksDB backend
//! uses its example's transport.

use std::path::PathBuf;
use std::sync::Arc;

use clap::Parser;

#[path = "../../../examples/utils/append_reply.rs"]
mod append_reply;
mod append_session;
mod append_stream;
mod benchmark_metrics;
mod clock;
mod faults;
mod http_server;
mod network;
#[cfg(feature = "rocks")]
mod rocks;
mod rpc_client;
mod rpc_server;
mod runtime_stats;
mod slow_apply;
mod traced_entries;
mod traced_log;
mod traced_reader;
mod wal;
mod write_trace;

#[derive(Clone, Copy, clap::ValueEnum)]
enum Backend {
    Wal,
    Rocks,
}

#[derive(Parser)]
struct Options {
    #[arg(long)]
    id: u64,
    #[arg(long)]
    api_addr: String,
    #[arg(long)]
    raft_addr: String,
    #[arg(long)]
    benchmark_control_addr: String,
    #[arg(long)]
    data_dir: PathBuf,
    #[arg(long, value_enum, default_value = "wal")]
    backend: Backend,
    #[arg(long)]
    snapshot_logs: Option<u64>,
    #[arg(long)]
    snapshot_keep: Option<u64>,
    /// Decoded entries to retain per RocksDB log store. Zero disables caching.
    #[arg(long)]
    rocks_tail_cache_entries: Option<usize>,
    /// Delay every `apply()` call of the WAL backend's state machine by this many microseconds.
    #[arg(long, default_value_t = 0)]
    apply_delay_us: u64,
    /// How long, in microseconds, the WAL's flush worker waits for more writes before it syncs a
    /// batch; `raft-log`'s default, 1,000 µs, when unset. Requires the WAL backend.
    #[arg(long)]
    wal_flush_batch_wait_us: Option<u64>,
    /// How many streamed AppendEntries requests the leader sends to a follower before their
    /// answers, from 1 to 64; 64 when unset. Requires the WAL backend.
    #[arg(long, value_parser = clap::builder::RangedU64ValueParser::<usize>::new().range(1..=append_stream::MAX_IN_FLIGHT as u64))]
    append_max_in_flight: Option<usize>,
    /// Record when each write passes each step on this node, and serve the steps at
    /// `/benchmark/write_trace`. Requires the WAL backend.
    #[arg(long)]
    write_trace: bool,
    /// How many writes the write trace holds: 16 steps on this node and one range of
    /// runtime stats' log stages per write. Later steps are counted as dropped, older log stages
    /// evicted.
    #[arg(long, default_value_t = write_trace::DEFAULT_WRITES, value_parser = clap::value_parser!(u64).range(1..))]
    write_trace_capacity: u64,
}

#[tokio::main]
async fn main() -> std::io::Result<()> {
    let options = Options::parse();
    validate(&options)?;
    tracing_subscriber::fmt()
        .with_ansi(false)
        .with_env_filter(tracing_subscriber::EnvFilter::from_default_env())
        .init();
    benchmark_metrics::enable();
    if options.write_trace {
        write_trace::enable(options.write_trace_capacity);
    }
    let faults = faults::Faults::new();
    let node = run(&options, faults.clone());
    let control = faults.serve(options.benchmark_control_addr.clone());
    tokio::try_join!(node, control)?;
    Ok(())
}

fn validate(options: &Options) -> std::io::Result<()> {
    if options.snapshot_logs == Some(0) {
        return Err(std::io::Error::new(
            std::io::ErrorKind::InvalidInput,
            "snapshot-logs must be positive",
        ));
    }
    if matches!(options.backend, Backend::Wal) && (options.snapshot_logs.is_some() || options.snapshot_keep.is_some()) {
        return Err(std::io::Error::new(
            std::io::ErrorKind::InvalidInput,
            "WAL snapshots are disabled",
        ));
    }
    if matches!(options.backend, Backend::Wal) && options.rocks_tail_cache_entries.is_some() {
        return Err(std::io::Error::new(
            std::io::ErrorKind::InvalidInput,
            "rocks-tail-cache-entries requires the RocksDB backend",
        ));
    }
    if matches!(options.backend, Backend::Rocks) && options.wal_flush_batch_wait_us.is_some() {
        return Err(std::io::Error::new(
            std::io::ErrorKind::InvalidInput,
            "wal-flush-batch-wait-us requires the WAL backend",
        ));
    }
    if matches!(options.backend, Backend::Rocks) && options.append_max_in_flight.is_some() {
        return Err(std::io::Error::new(
            std::io::ErrorKind::InvalidInput,
            "append-max-in-flight requires the WAL backend",
        ));
    }
    if matches!(options.backend, Backend::Rocks) && options.write_trace {
        return Err(std::io::Error::new(
            std::io::ErrorKind::InvalidInput,
            "write-trace requires the WAL backend",
        ));
    }
    if matches!(options.backend, Backend::Rocks) && options.apply_delay_us > 0 {
        return Err(std::io::Error::new(
            std::io::ErrorKind::InvalidInput,
            "apply-delay-us requires the WAL backend",
        ));
    }
    Ok(())
}

async fn run(options: &Options, faults: Arc<faults::Faults>) -> std::io::Result<()> {
    match options.backend {
        Backend::Wal => wal::run(options, faults).await,
        Backend::Rocks => {
            #[cfg(feature = "rocks")]
            {
                rocks::run(options, faults).await
            }
            #[cfg(not(feature = "rocks"))]
            {
                Err(std::io::Error::new(
                    std::io::ErrorKind::Unsupported,
                    "build the durable node with --features rocks",
                ))
            }
        }
    }
}
