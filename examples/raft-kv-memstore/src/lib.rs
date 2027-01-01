#![allow(clippy::uninlined_format_args)]
#![deny(unused_qualifications)]

use std::sync::Arc;

use openraft::Config;
use openraft::ConfigError;
use openraft::NodeInfo as Node;
use openraft::errors::RaftError;

use crate::app::App;

pub mod app;
pub mod http_api;
pub mod store;
#[cfg(test)]
mod test;

pub type NodeId = u64;
pub type SnapshotData = std::io::Cursor<Vec<u8>>;

openraft::declare_raft_types!(
    /// Declare the type configuration for example K/V store.
    pub TypeConfig:
        D = types_kv::Request,
        R = types_kv::Response,
        Node = Node,
);

pub type LogStore = store::LogStore<TypeConfig>;
pub type StateMachineStore = store::StateMachineStore<TypeConfig>;
pub type Raft = openraft::Raft<TypeConfig, StateMachineStore>;

#[path = "../../utils/declare_types.rs"]
pub mod typ;

pub async fn start_example_raft_node(node_id: NodeId, api_addr: String, raft_addr: String) -> std::io::Result<()> {
    start_example_raft_node_with_config(node_id, api_addr, raft_addr, example_config()).await
}

/// Same as [`start_example_raft_node`] but with a caller-provided [`Config`].
///
/// Tests use it to reach behaviors [`example_config()`] never triggers, such as snapshot
/// replication to a learner.
///
/// # Errors
///
/// Returns an error of kind [`std::io::ErrorKind::InvalidInput`], before either server binds its
/// address, when `config` fails validation. Returns any other error when Raft fails to start, or
/// when a server fails to bind or stops.
pub async fn start_example_raft_node_with_config(
    node_id: NodeId,
    api_addr: String,
    raft_addr: String,
    config: Config,
) -> std::io::Result<()> {
    let (raft, state_machine_store) = new_raft_node(node_id, config).await?;

    let app = Arc::new(App::new(
        node_id,
        api_addr.clone(),
        raft_addr.clone(),
        raft,
        state_machine_store,
    ));

    let raft_server = network_v2_http::Server::new(app.raft.clone()).run(raft_addr);
    let app_server = new_http_server(app).run(api_addr);

    tokio::try_join!(raft_server, app_server)?;
    Ok(())
}

/// The timing settings this example runs with.
pub fn example_config() -> Config {
    Config {
        heartbeat_interval: 500,
        election_timeout_min: 1500,
        election_timeout_max: 3000,
        enable_pre_vote: Some(true),
        ..Default::default()
    }
}

/// Create the `Raft` instance from its building blocks. The `StateMachineStore` is returned
/// alongside so it can be reused as the application's data handle.
///
/// A `config` that fails validation, here or in [`openraft::Raft::new`], returns an error of kind
/// [`std::io::ErrorKind::InvalidInput`].
async fn new_raft_node(node_id: NodeId, config: Config) -> std::io::Result<(Raft, StateMachineStore)> {
    let config = config.validate().map_err(invalid_config)?;
    let config = Arc::new(config);

    // Create an instance of where the Raft logs will be stored.
    let log_store = LogStore::default();
    // Create an instance of where the Raft data will be stored.
    let state_machine_store = StateMachineStore::default();

    // Create the network layer that will connect and communicate the raft instances and
    // will be used in conjunction with the store created above.
    let network = network_v2_http::NetworkFactory::new();

    // Create a local raft instance.
    let raft = openraft::Raft::new(node_id, config, network, log_store, state_machine_store.clone())
        .await
        .map_err(|e| match e {
            RaftError::APIError(e) => invalid_config(e),
            RaftError::Fatal(e) => std::io::Error::other(e),
        })?;

    Ok((raft, state_machine_store))
}

fn invalid_config(e: ConfigError) -> std::io::Error {
    std::io::Error::new(std::io::ErrorKind::InvalidInput, e)
}

/// Build the application HTTP server: OpenRaft's admin/write routes plus this example's reads.
fn new_http_server(app: Arc<App>) -> app_http::Server<App> {
    app_http::Server::new(app)
        .add_openraft_routes()
        .add_learner_promotion_route()
        .post("/read", http_api::read)
        .post_raft("/linearizable_read", http_api::linearizable_read)
        .post("/follower_read", http_api::follower_read)
}

#[cfg(test)]
mod read_guarantees_test;
#[cfg(test)]
mod stopped_raft_test;
