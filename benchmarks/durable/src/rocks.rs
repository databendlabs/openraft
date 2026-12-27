use std::sync::Arc;

use openraft::impls::HotTailCache;
use openraft::impls::HotTailCacheReader;
use openraft::storage::RaftLogStorage;
use raft_kv_rocksdb as rocks;

use crate::Options;
use crate::faults::Faults;
use crate::http_server::Server;
use crate::network::Factory;

type LogReader = HotTailCacheReader<rocks::TypeConfig, rocks::LogStore>;

pub(crate) async fn run(options: &Options, faults: Arc<Faults>) -> std::io::Result<()> {
    let directory = options.data_dir.join("sm");
    let (app, reader) = app(options, faults).await?;
    let rpc = rocks::network::Server::new(app.raft.clone(), directory).run(options.raft_addr.clone());
    let http = http(app, reader, options.rocks_tail_cache_entries.unwrap_or_default()).run(options.api_addr.clone());
    tokio::try_join!(http, rpc)?;
    Ok(())
}

fn config(options: &Options) -> std::io::Result<openraft::Config> {
    let mut config = rocks::example_config();
    if let Some(logs) = options.snapshot_logs {
        config.snapshot_policy = openraft::SnapshotPolicy::LogsSinceLast(logs);
    }
    if let Some(keep) = options.snapshot_keep {
        config.max_in_snapshot_log_to_keep = keep;
    }
    config.validate().map_err(std::io::Error::other)
}

async fn app(options: &Options, faults: Arc<Faults>) -> std::io::Result<(Arc<rocks::app::App>, LogReader)> {
    let config = config(options)?;
    let store = rocks::LogStore::open(options.data_dir.join("log"))?;
    let mut log = HotTailCache::new(store, options.rocks_tail_cache_entries.unwrap_or_default());
    let reader = log.get_log_reader().await;
    let directory = options.data_dir.join("sm");
    let machine = rocks::StateMachineStore::open(&directory)?;
    let network = Factory::new(rocks::network::NetworkFactory::new(), faults);
    let raft = rocks::Raft::new(options.id, Arc::new(config), network, log, machine)
        .await
        .map_err(std::io::Error::other)?;
    let app = rocks::app::App::new(
        options.id,
        options.api_addr.clone(),
        options.raft_addr.clone(),
        raft,
        (),
    );
    Ok((Arc::new(app), reader))
}

fn http(app: Arc<rocks::app::App>, reader: LogReader, cache_entries: usize) -> Server<rocks::app::App> {
    Server::new(app)
        .add_openraft_routes()
        .benchmark_routes(serde_json::json!({"backend":"rocks",
            "durability":"sync_RocksDB_log_and_state_machine_batches", "state_machine":"persistent_RocksDB",
            "snapshots":"checkpoint", "apply_delay_us":0, "rocks_tail_cache_entries":cache_entries}))
        .get("/benchmark/log_cache", move |_| {
            let reads = reader.stats();
            async move { Ok::<_, String>(serde_json::json!({"reads":reads,"peak_rss_bytes":peak_rss_bytes()})) }
        })
        .post_fallible("/read", rocks::http_api::read)
        .post_fallible("/linearizable_read", rocks::http_api::linearizable_read)
        .post_fallible("/follower_read", follower_read)
}

/// The process high-water mark since startup, including RocksDB's own memory.
fn peak_rss_bytes() -> Option<u64> {
    #[cfg(any(target_os = "linux", target_os = "macos"))]
    {
        let mut usage = std::mem::MaybeUninit::<libc::rusage>::uninit();
        // SAFETY: `getrusage` initializes `usage` on success.
        let result = unsafe { libc::getrusage(libc::RUSAGE_SELF, usage.as_mut_ptr()) };
        if result != 0 {
            return None;
        }
        // SAFETY: The call returned success.
        let rss = unsafe { usage.assume_init() }.ru_maxrss as u64;
        Some(if cfg!(target_os = "macos") { rss } else { rss * 1024 })
    }
    #[cfg(not(any(target_os = "linux", target_os = "macos")))]
    {
        None
    }
}

/// Read `key` as `/read` does, once this node may serve follower reads. A node that is not ready
/// gets the JSON of the refusal; a failed read a server error.
async fn follower_read(
    app: Arc<rocks::app::App>,
    key: String,
) -> Result<Result<types_kv::Response, app_http::FollowerReadError<rocks::TypeConfig>>, rocks::ReadError> {
    if let Err(refused) = app.ensure_follower_read_ready(app_http::FOLLOWER_READ_TIMEOUT).await {
        return Ok(Err(refused));
    }
    let Ok(response) = rocks::http_api::read(app, key).await?;
    Ok(Ok(response))
}

#[cfg(test)]
mod tests {
    use clap::Parser;

    use super::*;

    #[test]
    fn retention_override_does_not_require_a_snapshot_threshold() -> std::io::Result<()> {
        let options = Options::try_parse_from([
            "node",
            "--id",
            "1",
            "--api-addr",
            "127.0.0.1:1",
            "--raft-addr",
            "127.0.0.1:2",
            "--benchmark-control-addr",
            "127.0.0.1:3",
            "--data-dir",
            "unused",
            "--backend",
            "rocks",
            "--snapshot-keep",
            "7",
        ])
        .map_err(std::io::Error::other)?;
        let actual = config(&options)?;
        let default = rocks::example_config();
        assert_eq!(7, actual.max_in_snapshot_log_to_keep);
        assert_eq!(default.snapshot_policy, actual.snapshot_policy);
        Ok(())
    }
}
