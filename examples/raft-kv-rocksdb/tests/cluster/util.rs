use std::backtrace::Backtrace;
use std::panic::PanicHookInfo;
use std::sync::Once;
use std::thread;

use app_http::Client;
use openraft::Config;
use openraft::async_runtime::AsyncRuntime;
use openraft::type_config::TypeConfigExt;
use openraft::type_config::alias::AsyncRuntimeOf;
use raft_kv_rocksdb::TypeConfig;
use raft_kv_rocksdb::start_example_raft_node_with_config;
use tempfile::TempDir;
use tracing_subscriber::EnvFilter;

use crate::node::POLL_INTERVAL;
use crate::node::TIMEOUT;

/// Install a panic hook and tracing subscriber, exactly once per test process.
///
/// `cargo test` runs every `#[test]` in one process on parallel threads, and the
/// global tracing subscriber may only be set once. `Once` keeps a second test
/// from panicking on a double init.
pub fn init_observability() {
    static INIT: Once = Once::new();
    INIT.call_once(|| {
        std::panic::set_hook(Box::new(log_panic));
        let _ = tracing_subscriber::fmt()
            .with_target(true)
            .with_thread_ids(true)
            .with_level(true)
            .with_ansi(false)
            .with_env_filter(EnvFilter::from_default_env())
            .try_init();
    });
}

fn log_panic(panic: &PanicHookInfo) {
    let backtrace = format!("{:?}", Backtrace::force_capture());

    eprintln!("{}", panic);

    if let Some(location) = panic.location() {
        tracing::error!(
            message = %panic,
            backtrace = %backtrace,
            panic.file = location.file(),
            panic.line = location.line(),
            panic.column = location.column(),
        );
        eprintln!("{}:{}:{}", location.file(), location.line(), location.column());
    } else {
        tracing::error!(message = %panic, backtrace = %backtrace);
    }

    eprintln!("{}", backtrace);
}

/// The client only knows node ids, so each test maps ids to addresses itself.
///
/// Every test file passes a distinct `base` so their clusters never share a
/// listening port when `cargo test` runs them in parallel.
///
/// Keep every port below 32768, where Linux's default ephemeral range starts:
/// an outgoing connection of another test may hold a port inside that range,
/// and binding it then fails with `EADDRINUSE`.
pub fn api_addr(base: u16, node_id: u64) -> String {
    format!("127.0.0.1:{}", base + node_id as u16)
}

pub fn raft_addr(base: u16, node_id: u64) -> String {
    format!("127.0.0.1:{}", base + 1000 + node_id as u16)
}

/// Start `count` example raft nodes running `config`, each on its own thread, runtime, and
/// temporary data directory, and wait for their API and Raft listeners.
pub async fn spawn_nodes_with_config(base: u16, count: u64, config: Config) -> anyhow::Result<()> {
    init_observability();

    for id in 1..=count {
        let config = config.clone();
        thread::spawn(move || {
            let dir = TempDir::new().unwrap();
            let mut rt = AsyncRuntimeOf::<TypeConfig>::new(1);
            let _ = rt.block_on(start_example_raft_node_with_config(
                id,
                dir.path(),
                api_addr(base, id),
                raft_addr(base, id),
                config,
            ));
        });
    }

    for id in 1..=count {
        let api_addr = api_addr(base, id);
        let raft_addr = raft_addr(base, id);
        wait_listening(&api_addr).await?;
        wait_listening(&raft_addr).await?;
    }
    Ok(())
}

/// Initialize node 1 as a single-node cluster and return a client once it leads.
///
/// Node 1 must lead within `TIMEOUT`, otherwise this fails with the leader and term of
/// the latest metrics node 1 reported. Each metrics request has the client's own
/// deadline, so a node that stops answering fails too.
pub async fn init_leader(base: u16) -> anyhow::Result<Client<TypeConfig>> {
    let leader = Client::<TypeConfig>::new(1, api_addr(base, 1));
    leader.init().await??;

    let deadline = TypeConfig::now() + TIMEOUT;
    loop {
        let metrics = leader.metrics().await?;
        if metrics.current_leader == Some(1) {
            return Ok(leader);
        }
        if TypeConfig::now() >= deadline {
            anyhow::bail!(
                "node 1 did not become leader within {:?}; latest metrics: leader {:?}, term {}",
                TIMEOUT,
                metrics.current_leader,
                metrics.current_term
            );
        }
        TypeConfig::sleep(POLL_INTERVAL).await;
    }
}

/// Wait for a TCP listener with a finite deadline, retrying only refused connections.
pub async fn wait_listening(addr: &str) -> anyhow::Result<()> {
    let wait = async {
        loop {
            let connected = tokio::net::TcpStream::connect(addr).await;
            match connected {
                Ok(_) => return Ok(()),
                Err(error) if error.kind() == std::io::ErrorKind::ConnectionRefused => {
                    tokio::time::sleep(POLL_INTERVAL).await;
                }
                Err(error) => return Err(error.into()),
            }
        }
    };
    let result: anyhow::Result<()> = tokio::time::timeout(TIMEOUT, wait).await?;
    result?;
    Ok(())
}
