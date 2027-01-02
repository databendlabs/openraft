use std::backtrace::Backtrace;
use std::io;
use std::panic::PanicHookInfo;
use std::sync::Once;
use std::thread;
use std::thread::JoinHandle;
use std::time::Duration;

use anyhow::Context;
use app_http::AddLearnerRequest;
use app_http::Client;
use maplit::btreeset;
use openraft::Config;
use openraft::async_runtime::AsyncRuntime;
use openraft::type_config::TypeConfigExt;
use openraft::type_config::alias::AsyncRuntimeOf;
use openraft::type_config::alias::InstantOf;
use raft_kv_memstore::TypeConfig;
use raft_kv_memstore::example_config;
use raft_kv_memstore::start_example_raft_node_with_config;
use tokio::net::TcpStream;
use tracing_subscriber::EnvFilter;

/// How long the spawned nodes have to serve, and, counted separately, how long node 1 has to
/// lead after `init`.
const TIMEOUT: Duration = Duration::from_secs(10);

/// How often a fixture checks again while it waits.
const POLL_INTERVAL: Duration = Duration::from_millis(10);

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
pub fn api_addr(base: u16, node_id: u64) -> String {
    format!("127.0.0.1:{}", base + node_id as u16)
}

pub fn raft_addr(base: u16, node_id: u64) -> String {
    format!("127.0.0.1:{}", base + 1000 + node_id as u16)
}

/// Start three example raft nodes, each on its own thread and runtime, and wait until each serves;
/// see [`spawn_nodes_with_config`].
pub async fn spawn_nodes(base: u16) -> anyhow::Result<()> {
    spawn_nodes_with_config(base, 3, example_config()).await
}

/// Start `count` example raft nodes running `config`, each on its own thread and runtime, and
/// wait until each node answers a metrics request on its API address and accepts a connection on
/// its Raft address.
///
/// The nodes have [`TIMEOUT`] to serve, otherwise this fails with the last probe error of the
/// first node that did not serve. A node that stops before it serves, such as one that cannot bind
/// an address, fails this with its error at once. A node that stops later logs its error.
pub async fn spawn_nodes_with_config(base: u16, count: u64, config: Config) -> anyhow::Result<()> {
    init_observability();

    let mut threads = Vec::new();
    for id in 1..=count {
        let config = config.clone();
        let thread = thread::spawn(move || {
            let mut rt = AsyncRuntimeOf::<TypeConfig>::new(1);
            let res = rt.block_on(start_example_raft_node_with_config(
                id,
                api_addr(base, id),
                raft_addr(base, id),
                config,
            ));
            if let Err(e) = &res {
                tracing::error!("node {id} stopped: {e}");
            }
            res
        });
        threads.push((id, thread));
    }

    let deadline = TypeConfig::now() + TIMEOUT;
    for (id, thread) in threads {
        wait_serving(base, id, thread, deadline).await?;
    }
    Ok(())
}

/// Wait until node `id`, which `thread` runs, answers a metrics request on its API address and
/// accepts a connection on its Raft address, and fail at `deadline`.
async fn wait_serving(
    base: u16,
    id: u64,
    thread: JoinHandle<io::Result<()>>,
    deadline: InstantOf<TypeConfig>,
) -> anyhow::Result<()> {
    let api_addr = api_addr(base, id);
    let raft_addr = raft_addr(base, id);
    let client = Client::<TypeConfig>::new(id, api_addr.clone());

    loop {
        if thread.is_finished() {
            let reason = match thread.join() {
                Ok(Ok(())) => "it returned without an error".to_string(),
                Ok(Err(e)) => e.to_string(),
                Err(_) => "it panicked; the panic hook logged the message".to_string(),
            };
            anyhow::bail!("node {id} stopped before it served: {reason}");
        }

        let probe = async {
            client.metrics().await.with_context(|| format!("metrics request to API address {api_addr}"))?;
            TcpStream::connect(&raft_addr)
                .await
                .with_context(|| format!("connect to Raft address {raft_addr}"))?;
            anyhow::Ok(())
        };
        let last_error = match TypeConfig::timeout_at(deadline, probe).await {
            Ok(Ok(())) => return Ok(()),
            Ok(Err(e)) => e,
            Err(_) => anyhow::anyhow!("the last probe was still running"),
        };

        anyhow::ensure!(
            TypeConfig::now() < deadline,
            "node {id} did not serve within {TIMEOUT:?}: {last_error:#}"
        );
        TypeConfig::sleep(POLL_INTERVAL).await;
    }
}

/// Initialize node 1 as a single-node cluster and return a client once it leads.
///
/// Node 1 has [`TIMEOUT`] from the end of `init` to lead, otherwise this fails with the latest
/// metrics node 1 reported.
pub async fn init_leader(base: u16) -> anyhow::Result<Client<TypeConfig>> {
    let leader = Client::<TypeConfig>::new(1, api_addr(base, 1));
    leader.init().await??;

    let deadline = TypeConfig::now() + TIMEOUT;
    loop {
        let Ok(metrics) = TypeConfig::timeout_at(deadline, leader.metrics()).await else {
            anyhow::bail!("node 1 did not lead within {TIMEOUT:?}: the last metrics request was still running");
        };
        let metrics = metrics.context("metrics request to node 1")?;
        if metrics.current_leader == Some(1) {
            return Ok(leader);
        }
        anyhow::ensure!(
            TypeConfig::now() < deadline,
            "node 1 did not lead within {TIMEOUT:?}; latest metrics: {metrics}"
        );
        TypeConfig::sleep(POLL_INTERVAL).await;
    }
}

/// Start a 3-node cluster and return a client to the leader (node 1).
///
/// Nodes 2 and 3 join as learners and are promoted to voters, so the returned
/// cluster is `{1, 2, 3}` and fully functional. Use this from tests that need a
/// running cluster but are not themselves testing how it is formed.
pub async fn bootstrap(base: u16) -> anyhow::Result<Client<TypeConfig>> {
    spawn_nodes(base).await?;

    let leader = init_leader(base).await?;

    leader
        .add_learner(&AddLearnerRequest {
            node_id: 2,
            api_addr: api_addr(base, 2),
            raft_addr: raft_addr(base, 2),
        })
        .await??;
    let last_admission = leader
        .add_learner(&AddLearnerRequest {
            node_id: 3,
            api_addr: api_addr(base, 3),
            raft_addr: raft_addr(base, 3),
        })
        .await??;

    wait_for_learners(&leader, last_admission.log_id.index()).await?;
    leader.change_membership(&btreeset! {1, 2, 3}).await??;

    Ok(leader)
}

/// Wait until the leader sees both learners match the latest admission.
pub async fn wait_for_learners(leader: &Client<TypeConfig>, index: u64) -> anyhow::Result<()> {
    let deadline = TypeConfig::now() + TIMEOUT;
    loop {
        let Ok(metrics) = TypeConfig::timeout_at(deadline, leader.metrics()).await else {
            anyhow::bail!("metrics request timed out waiting for learners 2 and 3 to match log index {index}");
        };
        let metrics = metrics?;
        if metrics.replication.as_ref().is_some_and(|progress| {
            [2, 3]
                .iter()
                .all(|id| progress.get(id).and_then(Option::as_ref).is_some_and(|matched| matched.index() >= index))
        }) {
            return Ok(());
        }
        anyhow::ensure!(
            TypeConfig::now() < deadline,
            "learners 2 and 3 did not match log index {index} within {TIMEOUT:?}: {metrics}"
        );
        TypeConfig::sleep(POLL_INTERVAL).await;
    }
}
