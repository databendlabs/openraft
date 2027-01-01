#![allow(clippy::uninlined_format_args)]
#![deny(unused_qualifications)]

use std::num::NonZeroU64;
use std::path::PathBuf;
use std::sync::Arc;

use clap::Parser;
use openraft::Config;
use openraft::NodeInfo as Node;
use openraft::SnapshotPolicy;
use openraft::StepDownPolicy;
use openraft::storage::RaftLogStorage;

use crate::app::App;

pub mod app;
pub mod http_api;
pub mod read_error;

// Share the RocksDB example's checkpoint transport with Jepsen's type configuration.
#[path = "../../../examples/raft-kv-rocksdb/src/network/mod.rs"]
pub mod network;

pub type NodeId = String;
pub type SnapshotData = sm_rocks::RocksSnapshotData;

openraft::declare_raft_types!(
    pub TypeConfig:
        D = types_kv::Request,
        R = types_kv::Response,
        NodeId = NodeId,
        Node = Node,
);

pub type LogStore = log_rocks::RocksLogStore<TypeConfig>;
pub type StateMachineStore = sm_rocks::RocksStateMachine<TypeConfig>;
pub type Raft = openraft::Raft<TypeConfig, StateMachineStore>;

#[derive(Parser, Clone, Debug)]
#[clap(author, version, about, long_about = None)]
pub struct Opt {
    #[clap(long)]
    id: String,

    #[clap(long)]
    api_addr: String,

    #[clap(long)]
    raft_addr: String,

    #[clap(long, value_name = "PATH")]
    data_dir: Option<PathBuf>,

    #[clap(long)]
    snapshot_threshold: Option<NonZeroU64>,

    /// Logs to keep behind the latest snapshot; 0 purges every log the snapshot covers.
    #[clap(long)]
    max_in_snapshot_log_to_keep: Option<u64>,

    #[clap(long)]
    enable_pre_vote: bool,

    /// Allow CI storage/scheduling stalls without electing a new leader.
    #[clap(long)]
    stable_leader_timing: bool,

    #[clap(long)]
    disable_leader_restore: bool,

    #[clap(long)]
    disable_removed_leader_step_down: bool,
}

#[path = "../../../examples/utils/declare_types.rs"]
pub mod typ;

/// Keep fast failover for fault-recovery tests, but leave margin beyond the two-leaf
/// scenario's 3-second progress bound when it requires an unchanged leader and term.
fn timing_config(stable_leader: bool) -> Config {
    let election_timeout_max = if stable_leader { 5_000 } else { 300 };
    Config {
        heartbeat_interval: 50,
        election_timeout_min: election_timeout_max - 1,
        election_timeout_max,
        // Leave a quiet phase longer than leader lease + max election timeout.
        quorum_loss_probe_interval: Some(2 * election_timeout_max + 100),
        ..Default::default()
    }
}

pub async fn start_raft_node(options: Opt) -> std::io::Result<()> {
    let Opt {
        id: node_id,
        api_addr,
        raft_addr,
        data_dir,
        snapshot_threshold,
        max_in_snapshot_log_to_keep,
        enable_pre_vote,
        stable_leader_timing,
        disable_leader_restore,
        disable_removed_leader_step_down,
    } = options;
    let dir = data_dir.unwrap_or_else(|| PathBuf::from(format!("{api_addr}.db")));

    // Create a configuration for the raft instance.
    let mut config = Config {
        // A snapshot transfers a whole RocksDB checkpoint in one request.
        install_snapshot_timeout: 10_000,
        enable_pre_vote: Some(enable_pre_vote),
        enable_leader_restore: disable_leader_restore.then_some(false),
        ..timing_config(stable_leader_timing)
    };

    if disable_removed_leader_step_down {
        config.removed_leader_step_down = StepDownPolicy::Never;
    }

    if let Some(threshold) = snapshot_threshold {
        config.snapshot_policy = SnapshotPolicy::LogsSinceLast(threshold.get());
    }

    if let Some(keep) = max_in_snapshot_log_to_keep {
        config.max_in_snapshot_log_to_keep = keep;
    }

    let config = config.validate().map_err(|e| std::io::Error::other(format!("invalid Raft config: {e}")))?;
    let config = Arc::new(config);

    let mut log_store = LogStore::open(dir.join("log"))?;
    let state_machine_dir = dir.join("sm");
    let state_machine_store = StateMachineStore::open(&state_machine_dir)?;
    let is_restart = log_store.get_log_state().await?.last_log_id.is_some();

    let network = network::NetworkFactory::new();

    // Create a local raft instance. Return a recovery error instead of panicking: the binary's
    // panic marker flags implementation panics only.
    let raft = openraft::Raft::new(node_id.clone(), config.clone(), network, log_store, state_machine_store)
        .await
        .map_err(|e| std::io::Error::other(format!("failed to start Raft node {node_id}: {e}")))?;

    let app = Arc::new(App::new(node_id, api_addr.clone(), raft_addr.clone(), raft, ()));

    let raft_server = network::Server::new(app.raft.clone(), state_machine_dir).run(raft_addr);
    let app_server = async move {
        if is_restart {
            // Jepsen bounds final cluster recovery externally. A local
            // deadline would terminate both servers while a restart is still
            // able to catch up.
            app.raft.wait_for_recovery(None).await.map_err(|e| std::io::Error::other(e.to_string()))?;
        }

        app_http::Server::new(app)
            .add_openraft_routes()
            .add_learner_promotion_route()
            .post("/append-membership", http_api::append_membership)
            .post_raft("/read", http_api::read)
            .post_raft("/linearizable_read", http_api::linearizable_read)
            .post_raft("/lease_read", http_api::lease_read)
            .post_raft("/follower_read", http_api::follower_read)
            .post("/transfer-leader", http_api::transfer_leader)
            .run(api_addr)
            .await
    };

    tokio::try_join!(raft_server, app_server)?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use std::num::NonZeroU64;

    use clap::Parser;

    use super::Opt;
    use super::start_raft_node;
    use super::timing_config;

    #[test]
    fn stable_leader_timing_is_opt_in_and_valid() {
        let args = [
            "openraft-jepsen-app",
            "--id",
            "n1",
            "--api-addr",
            "n1:21001",
            "--raft-addr",
            "n1:22001",
        ];
        for stable in [false, true] {
            let extra = stable.then_some("--stable-leader-timing");
            let options = Opt::try_parse_from(args.into_iter().chain(extra)).unwrap();
            assert_eq!(stable, options.stable_leader_timing);
            let config = timing_config(options.stable_leader_timing).validate().unwrap();
            assert_eq!(50, config.heartbeat_interval);
            assert_eq!(if stable { 4_999 } else { 299 }, config.election_timeout_min);
            assert_eq!(if stable { 5_000 } else { 300 }, config.election_timeout_max);
            assert_eq!(
                Some(if stable { 10_100 } else { 700 }),
                config.quorum_loss_probe_interval
            );
        }
    }

    #[test]
    fn removed_leader_step_down_is_disabled_only_when_requested() {
        let args = [
            "openraft-jepsen-app",
            "--id",
            "n1",
            "--api-addr",
            "n1:21001",
            "--raft-addr",
            "n1:22001",
        ];
        assert!(!Opt::try_parse_from(args).unwrap().disable_removed_leader_step_down);
        let options = Opt::try_parse_from(args.into_iter().chain(["--disable-removed-leader-step-down"])).unwrap();
        assert!(options.disable_removed_leader_step_down);
    }

    #[test]
    fn snapshot_threshold_must_be_positive() {
        let parse = |threshold| {
            Opt::try_parse_from([
                "openraft-jepsen-app",
                "--id",
                "n1",
                "--api-addr",
                "n1:21001",
                "--raft-addr",
                "n1:22001",
                "--snapshot-threshold",
                threshold,
            ])
        };

        let options = parse("100").unwrap();
        assert_eq!(NonZeroU64::new(100), options.snapshot_threshold);
        assert!(parse("0").is_err());
    }

    #[tokio::test]
    async fn recovery_failure_is_returned_as_an_error() {
        let data_dir = tempfile::tempdir().unwrap();
        let data_dir_arg = data_dir.path().to_str().unwrap();

        tracing::info!(?data_dir, "store a vote that does not decode, so that recovery fails");
        {
            let mut options = rocksdb::Options::default();
            options.create_if_missing(true);
            options.create_missing_column_families(true);
            let db = rocksdb::DB::open_cf(&options, data_dir.path().join("log"), ["meta", "logs"]).unwrap();
            db.put_cf(db.cf_handle("meta").unwrap(), "vote", b"not a vote").unwrap();
        }

        tracing::info!("start the node: Raft::new() must fail and the error must reach the caller");
        {
            let options = Opt::try_parse_from([
                "openraft-jepsen-app",
                "--id",
                "n1",
                "--api-addr",
                "n1:21001",
                "--raft-addr",
                "n1:22001",
                "--data-dir",
                data_dir_arg,
            ])
            .unwrap();

            let err = start_raft_node(options).await.unwrap_err();
            assert!(err.to_string().starts_with("failed to start Raft node n1: "), "{err}");
        }
    }
}
