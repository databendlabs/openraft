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
use crate::append_stream;
use crate::faults::Faults;
use crate::http_server::Server;
use crate::network::Factory;
use crate::rpc_client;
use crate::rpc_server;
use crate::slow_apply::SlowApply;
use crate::traced_log::TracedLog;
use crate::write_trace;

/// The wait of `raft-log`'s flush worker for more writes before it syncs a batch, when unset.
const DEFAULT_FLUSH_BATCH_WAIT_US: u64 = 1_000;

/// The example's in-memory state machine, with the delay of `--apply-delay-us` in every `apply()`.
type Machine = SlowApply<wal::StateMachineStore>;
type App = app_http::App<TypeConfig, Machine, wal::StateMachineStore>;

pub(crate) async fn run(options: &Options, faults: Arc<Faults>) -> std::io::Result<()> {
    let (app, store) = app(options, faults).await?;
    let rpc = rpc_server::Server::new(app.raft.clone()).run(options.raft_addr.clone());
    let http = http(app, store, options).run(options.api_addr.clone());
    tokio::try_join!(http, rpc)?;
    Ok(())
}

async fn app(options: &Options, faults: Arc<Faults>) -> std::io::Result<(Arc<App>, wal::LogStore)> {
    let mut config = wal::example_config();
    if options.write_trace {
        // One range per write of the trace's capacity, so that each traced write's Persisted time
        // can be matched.
        config.log_stage_capacity = Some(options.write_trace_capacity);
    }
    let config = config.validate().map_err(std::io::Error::other)?;
    let mut log_config = raft_log::Config::new(options.data_dir.display());
    log_config.wal.flush_batch_wait = options.wal_flush_batch_wait_us.map(Duration::from_micros);
    let mut store = wal::LogStore::open_with_config(log_config)?;
    if options.write_trace {
        // Runs on the flush worker thread, when the flush of an append finishes.
        let flushed = |first, last| write_trace::mark("flushed", first, last);
        store = store.with_flush_observer(log_wal::FlushObserver::new(flushed));
    }
    let log = TracedLog::new(store.clone());
    let data = wal::StateMachineStore::default();
    let machine = SlowApply::new(data.clone(), Duration::from_micros(options.apply_delay_us));
    let max_in_flight = options.append_max_in_flight.unwrap_or(append_stream::MAX_IN_FLIGHT);
    let rpc_client = rpc_client::NetworkFactory::new()?.with_max_in_flight(max_in_flight);
    let network = Factory::new(rpc_client, faults);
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
    Ok((Arc::new(app), store))
}

fn http(app: Arc<App>, store: wal::LogStore, options: &Options) -> Server<App> {
    let storage = serde_json::json!({"backend":"wal", "durability":"sync_WAL_append_flush",
        "state_machine":"volatile_replayed_from_retained_WAL", "snapshots":"disabled",
        "apply_delay_us":options.apply_delay_us,
        "wal_flush_batch_wait_us":options.wal_flush_batch_wait_us.unwrap_or(DEFAULT_FLUSH_BATCH_WAIT_US),
        "append_max_in_flight":options.append_max_in_flight.unwrap_or(append_stream::MAX_IN_FLIGHT)});
    Server::new(app)
        .add_openraft_routes()
        .benchmark_routes(storage)
        // Replaces the `/write` route of `add_openraft_routes()`, to time each write.
        .post_raft("/write", write)
        .get("/benchmark/write_trace", move |app: Arc<App>| {
            let store = store.clone();
            async move { write_trace_report(&app, &store).await }
        })
        .post("/read", read)
        .post_raft("/linearizable_read", linearizable_read)
        .post("/follower_read", follower_read)
}

/// The recorded write steps with each log range's `persisted` step, and the WAL flush worker's
/// metrics; `null` when the write trace is off.
async fn write_trace_report(app: &App, store: &wal::LogStore) -> Result<serde_json::Value, String> {
    if !write_trace::enabled() {
        return Ok(serde_json::Value::Null);
    }
    crate::runtime_stats::record_persisted(&app.raft).await?;
    let mut report = write_trace::report();
    report["wal_flush"] = flush_metrics(&store.flush_metrics().await);
    Ok(report)
}

/// The flush worker's counters and latency percentiles, in µs. `queued_wait` is per write request,
/// from its enqueue to the start of its batch's write; the others are per batch, and `batch` spans
/// the write and the sync but not the callbacks.
fn flush_metrics(metrics: &raft_log::FlushMetrics) -> serde_json::Value {
    let percentiles = |p: &raft_log::FlushLatencyPercentiles| serde_json::json!({"p50_us": p.p50_us, "p90_us": p.p90_us, "p99_us": p.p99_us});
    serde_json::json!({
        "batch_count": metrics.batch_count, "sync_batch_count": metrics.sync_batch_count,
        "write_request_count": metrics.write_request_count, "callback_count": metrics.callback_count,
        "group_wait_count": metrics.group_wait_count,
        "sum_us": {"group_wait": metrics.group_wait_us, "queued_wait": metrics.queued_wait_us,
            "write": metrics.write_us, "sync": metrics.sync_us, "batch": metrics.batch_us},
        "percentiles": {"group_wait": percentiles(&metrics.group_wait_percentiles),
            "queued_wait": percentiles(&metrics.queued_wait_percentiles),
            "write": percentiles(&metrics.write_percentiles), "sync": percentiles(&metrics.sync_percentiles),
            "batch": percentiles(&metrics.batch_percentiles)}})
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
