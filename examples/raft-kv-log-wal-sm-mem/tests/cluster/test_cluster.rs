use std::error::Error;
use std::thread;
use std::time::Duration;
use std::time::Instant;

use app_http::AddLearnerRequest;
use app_http::Client;
use maplit::btreeset;
use openraft::LogIdOptionExt;
use openraft::async_runtime::AsyncRuntime;
use openraft::type_config::TypeConfigExt;
use openraft::type_config::alias::AsyncRuntimeOf;
use raft_kv_log_wal_sm_mem::TypeConfig;
use raft_kv_log_wal_sm_mem::start_example_raft_node;
use tempfile::TempDir;
use tracing_subscriber::EnvFilter;

/// Node `n` serves the app API on `31100 + n` and Raft on `32100 + n`. No other
/// example test binds these ports. Keep them below 32768, where Linux's default
/// ephemeral range starts: an outgoing connection may hold a port inside that
/// range, and binding it then fails with `EADDRINUSE`.
const API_PORT_BASE: u16 = 31100;
const RAFT_PORT_BASE: u16 = 32100;

fn api_addr(node_id: u64) -> String {
    format!("127.0.0.1:{}", API_PORT_BASE + node_id as u16)
}

fn raft_addr(node_id: u64) -> String {
    format!("127.0.0.1:{}", RAFT_PORT_BASE + node_id as u16)
}

/// How long a wait polls for a node to reach an expected state.
const TIMEOUT: Duration = Duration::from_secs(10);
const POLL_INTERVAL: Duration = Duration::from_millis(100);

/// Poll `check` until it returns `Ok`, and fail once [`TIMEOUT`] has passed.
///
/// Until the expected state is reached, `check` returns `Err` with what it
/// saw, and the timeout error reports the last one. Each poll is one [`Client`]
/// request, which gives up after the client's own operation budget, so a wait
/// ends soon after the deadline.
async fn wait_for<T, F>(what: &str, mut check: F) -> Result<T, Box<dyn Error + Send + Sync>>
where F: AsyncFnMut() -> Result<T, String> {
    let deadline = Instant::now() + TIMEOUT;

    loop {
        let last = match check().await {
            Ok(value) => return Ok(value),
            Err(last) => last,
        };

        if Instant::now() >= deadline {
            return Err(format!("timeout after {:?}: {}; last seen: {}", TIMEOUT, what, last).into());
        }
        TypeConfig::sleep(POLL_INTERVAL).await;
    }
}

/// Form a 3-node cluster over HTTP, write one key, and read it back on every
/// node.
///
/// This is the only test that starts the example the way its README does, so it
/// is also what covers opening a WAL directory that does not exist yet.
#[test]
fn test_cluster() {
    TypeConfig::run(test_cluster_inner()).unwrap();
}

async fn test_cluster_inner() -> Result<(), Box<dyn Error + Send + Sync>> {
    let _ = tracing_subscriber::fmt()
        .with_target(true)
        .with_thread_ids(true)
        .with_level(true)
        .with_ansi(false)
        .with_env_filter(EnvFilter::from_default_env())
        .try_init();

    tracing::info!("start 3 nodes, each on its own thread, runtime and WAL directory");
    {
        for node_id in 1..=3u64 {
            let temp_dir = TempDir::new()?;
            // The WAL directory itself does not exist yet, matching what
            // `--data-dir` names on a first start.
            let data_dir = temp_dir.path().join("wal").display().to_string();

            thread::spawn(move || {
                // The node never returns, so moving `temp_dir` in keeps the
                // directory alive for as long as the node runs.
                let _temp_dir = temp_dir;

                let mut rt = AsyncRuntimeOf::<TypeConfig>::new(1);
                let res = rt.block_on(start_example_raft_node(
                    node_id,
                    data_dir,
                    api_addr(node_id),
                    raft_addr(node_id),
                ));
                tracing::info!("node {} exited: {:?}", node_id, res);
            });
        }

        for node_id in 1..=3u64 {
            let client = Client::<TypeConfig>::new(node_id, api_addr(node_id));
            let what = format!("node {} serves its API", node_id);
            wait_for(&what, async || {
                client.metrics().await.map(|_| ()).map_err(|e| e.to_string())
            })
            .await?;
        }
    }

    let leader = Client::<TypeConfig>::new(1, api_addr(1));

    tracing::info!("initialize node 1 and wait for leadership and committed membership");
    {
        leader.init().await??;

        wait_for("node 1 leads with its membership committed", async || {
            let metrics = leader.metrics().await.map_err(|e| e.to_string())?;
            let is_leader = metrics.current_leader == Some(1);
            let membership_committed =
                metrics.membership.last.is_some() && metrics.membership.last == metrics.membership.committed;
            if is_leader && membership_committed {
                return Ok(());
            }
            Err(format!(
                "current_leader: {:?}, membership: {:?}",
                metrics.current_leader, metrics.membership
            ))
        })
        .await?;
    }

    tracing::info!("add node 2 and 3 as learners, then turn all three into voters");
    {
        for node_id in [2, 3] {
            leader
                .add_learner(&AddLearnerRequest {
                    node_id,
                    api_addr: api_addr(node_id),
                    raft_addr: raft_addr(node_id),
                })
                .await??;
        }

        wait_for("both learners match the latest membership", async || {
            let metrics = leader.metrics().await.map_err(|e| e.to_string())?;
            let index = metrics.membership.last_log_id().map(|id| id.index());
            let caught_up = index.is_some()
                && metrics.replication.as_ref().is_some_and(|progress| {
                    [2, 3]
                        .iter()
                        .all(|id| progress.get(id).and_then(Option::as_ref).map(|matched| matched.index()) >= index)
                });
            if caught_up { Ok(()) } else { Err(metrics.to_string()) }
        })
        .await?;
        leader.change_membership(&btreeset! {1, 2, 3}).await??;

        let metrics = leader.metrics().await?;
        let joint_config = metrics.membership.last.as_ref().unwrap().payload.get_joint_config();
        assert_eq!(&vec![btreeset! {1, 2, 3}], joint_config);
    }

    let written = {
        tracing::info!("write foo=bar on the leader");

        leader.write(&types_kv::Request::set("foo", "bar")).await??
    };

    let write_index = written.log_id.index();
    tracing::info!(
        "read foo=bar back on every node, the two followers included, once it applies index {}",
        write_index
    );
    {
        for node_id in 1..=3u64 {
            let client = Client::<TypeConfig>::new(node_id, api_addr(node_id));
            let what = format!("node {} applies index {}", node_id, write_index);
            wait_for(&what, async || {
                let metrics = client.metrics().await.map_err(|e| e.to_string())?;
                let applied = metrics.last_applied.index();
                if applied >= Some(write_index) {
                    return Ok(());
                }
                Err(format!("last_applied index: {:?}", applied))
            })
            .await?;

            let got = client.read(&"foo".to_string()).await?;
            assert_eq!(written.data, got, "node {}", node_id);
        }
    }

    Ok(())
}
