use std::sync::Arc;
use std::time::Duration;

use app_http::FOLLOWER_READ_TIMEOUT;
use app_http::FollowerReadError;
use openraft::LogIdOptionExt;
use raft_kv_log_wal_sm_mem as wal;
use wal::TypeConfig;
use wal::typ::ClientWriteError;
use wal::typ::ClientWriteResponse;
use wal::typ::Infallible;
use wal::typ::LinearizableReadError;
use wal::typ::RaftError;

use crate::Options;
use crate::faults::Faults;
use crate::http_server::Server;
use crate::network::Factory;
use crate::slow_apply::SlowApply;
use crate::traced_log::TracedLog;
use crate::write_trace;

/// The wait of `raft-log`'s flush worker for more writes before it syncs a batch, when unset.
const DEFAULT_FLUSH_BATCH_WAIT_US: u64 = 1_000;

/// The example's in-memory state machine, with the delay of `--apply-delay-us` in every `apply()`.
type Machine = SlowApply<wal::StateMachineStore>;
type App = app_http::App<TypeConfig, Machine, wal::StateMachineStore>;

pub(crate) async fn run(options: &Options, faults: Arc<Faults>) -> std::io::Result<()> {
    let app = app(options, faults).await?;
    let rpc = network_v2_http::Server::new(app.raft.clone()).run(options.raft_addr.clone());
    let http = http(app, options).run(options.api_addr.clone());
    tokio::try_join!(http, rpc)?;
    Ok(())
}

async fn app(options: &Options, faults: Arc<Faults>) -> std::io::Result<Arc<App>> {
    let config = wal::example_config().validate().map_err(std::io::Error::other)?;
    let mut log_config = raft_log::Config::new(options.data_dir.display());
    log_config.wal.flush_batch_wait = options.wal_flush_batch_wait_us.map(Duration::from_micros);
    let log = TracedLog::new(wal::LogStore::open_with_config(log_config)?);
    let data = wal::StateMachineStore::default();
    let machine = SlowApply::new(data.clone(), Duration::from_micros(options.apply_delay_us));
    let network = Factory::new(network_v2_http::NetworkFactory::new(), faults);
    let raft = openraft::Raft::new(options.id, Arc::new(config), network, log, machine)
        .await
        .map_err(std::io::Error::other)?;
    let app = App::new(
        options.id,
        options.api_addr.clone(),
        options.raft_addr.clone(),
        raft,
        data,
    );
    Ok(Arc::new(app))
}

fn http(app: Arc<App>, options: &Options) -> Server<App> {
    let storage = serde_json::json!({"backend":"wal", "durability":"sync_WAL_append_flush",
        "state_machine":"volatile_replayed_from_retained_WAL", "snapshots":"disabled",
        "apply_delay_us":options.apply_delay_us,
        "wal_flush_batch_wait_us":options.wal_flush_batch_wait_us.unwrap_or(DEFAULT_FLUSH_BATCH_WAIT_US)});
    Server::new(app)
        .add_openraft_routes()
        .benchmark_routes(storage)
        // Replaces the `/write` route of `add_openraft_routes()`, to time each write.
        .post_raft("/write", write)
        .post("/read", read)
        .post_raft("/linearizable_read", linearizable_read)
        .post("/follower_read", follower_read)
}

/// `App::write`, with a `write` step from the handler's start to its end when the write trace is
/// on.
async fn write(app: Arc<App>, request: types_kv::Request) -> Result<ClientWriteResponse, RaftError<ClientWriteError>> {
    let start = write_trace::now();
    let result = app.write(request).await;
    if let Ok(response) = &result {
        let index = Some(&response.log_id).index().expect("a written entry has a log id");
        write_trace::span("write", index, index, None, start);
    }
    result
}

// The read handlers of `raft_kv_log_wal_sm_mem::http_api`, for an `App` whose state machine is
// wrapped in `SlowApply`.

async fn read(app: Arc<App>, key: String) -> Result<types_kv::Response, Infallible> {
    let value = app.data.get(&key).await;
    Ok(types_kv::Response { value })
}

async fn linearizable_read(app: Arc<App>, key: String) -> Result<types_kv::Response, RaftError<LinearizableReadError>> {
    app.ensure_linearizable().await?;
    let value = app.data.get(&key).await;
    Ok(types_kv::Response { value })
}

async fn follower_read(app: Arc<App>, key: String) -> Result<types_kv::Response, FollowerReadError<TypeConfig>> {
    app.ensure_follower_read_ready(FOLLOWER_READ_TIMEOUT).await?;
    let value = app.data.get(&key).await;
    Ok(types_kv::Response { value })
}
