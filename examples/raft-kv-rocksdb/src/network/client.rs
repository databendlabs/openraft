use std::future::Future;
use std::io;

use dir_transfer::DirFrameProducer;
use openraft::NodeInfo;
use openraft::OptionalSend;
use openraft::errors::NetworkError;
use openraft::errors::ReplicationClosed;
use openraft::errors::Unreachable;
use openraft::network::RPCOption;
use openraft::network::RaftNetworkFactory;
use openraft::network::v2::RaftNetworkV2;
use openraft::raft::TransferLeaderRequest;
use openraft::raft::TransferLeaderResponse;
use openraft::type_config::TypeConfigExt;
use reqwest::Client as HttpClient;
use tokio::sync::oneshot;

use super::snapshot_stream;
use crate::NodeId;
use crate::TypeConfig;
use crate::typ::*;

/// Size of one `Chunk` frame when the RPC option names no snapshot chunk size.
const DEFAULT_CHUNK_SIZE: usize = 1024 * 1024;

/// Creates one [`Network`] per target node.
pub struct NetworkFactory {
    inner: network_v2_http::NetworkFactory,
    client: HttpClient,
}

impl Default for NetworkFactory {
    fn default() -> Self {
        Self::new()
    }
}

impl NetworkFactory {
    pub fn new() -> Self {
        Self {
            inner: network_v2_http::NetworkFactory::new(),
            client: HttpClient::builder().no_proxy().build().unwrap(),
        }
    }
}

impl RaftNetworkFactory<TypeConfig> for NetworkFactory {
    type Network = Network;

    async fn new_client(&mut self, target: NodeId, node: &NodeInfo) -> Self::Network {
        Network {
            inner: RaftNetworkFactory::<TypeConfig>::new_client(&mut self.inner, target, node).await,
            snapshot_url: format!("http://{}/snapshot", node.raft_addr),
            client: self.client.clone(),
        }
    }
}

/// The connection to one node.
///
/// JSON RPCs are delegated to the `network-v2-http` client. `full_snapshot` streams the
/// checkpoint directory of a [`SnapshotData`] as `dir-transfer` frames.
pub struct Network {
    inner: network_v2_http::Client<TypeConfig>,
    snapshot_url: String,
    client: HttpClient,
}

impl RaftNetworkV2<TypeConfig> for Network {
    type SnapshotData = SnapshotData;

    async fn append_entries(&mut self, req: AppendEntriesRequest, option: RPCOption) -> Result<AppendResult, RPCError> {
        self.inner.append_entries(req, option).await
    }

    async fn full_snapshot(
        &mut self,
        vote: Vote,
        snapshot: Snapshot,
        cancel: impl Future<Output = ReplicationClosed> + OptionalSend + 'static,
        option: RPCOption,
    ) -> Result<SnapshotResponse, StreamingError> {
        let configured_chunk_size = option.snapshot_chunk_size().unwrap_or(DEFAULT_CHUNK_SIZE);
        let chunk_size = configured_chunk_size.min(dir_transfer::MAX_CHUNK_SIZE);

        // A chunk size of 0 is a configuration error, which `DirFrameProducer::new` would also
        // report. Reject it here, so that every error of the scan below comes from reading the
        // checkpoint.
        if chunk_size == 0 {
            let message = "snapshot chunk size is 0";
            return Err(StreamingError::Network(NetworkError::from_string(message)));
        }

        // A failure to read the local checkpoint is a failure of this node's storage: RaftCore
        // stops on it, instead of retrying the transfer as it does for a transport failure.
        let signature = snapshot.meta.signature();
        let read_error = |error: &io::Error| {
            let source = TypeConfig::err_from_error(error);
            StreamingError::StorageError(StorageError::read_snapshot(Some(signature.clone()), source))
        };

        // Scanning the checkpoint lists the directory and reads every file's metadata, so it runs
        // on the blocking pool instead of this runtime worker. The clone keeps the directory alive
        // until the scan ends, even if `cancel` resolves first.
        let checkpoint = snapshot.snapshot.clone();
        let scan = TypeConfig::spawn_blocking(move || DirFrameProducer::new(checkpoint.db_path(), chunk_size));

        tokio::pin!(cancel);
        let scanned = tokio::select! {
            closed = &mut cancel => return Err(StreamingError::Closed(closed)),
            scanned = scan => scanned,
        };
        // The outer error is a failure of the blocking task, such as a panic, not a failed read.
        let scanned = scanned.map_err(|e| NetworkError::new(&e))?;
        let producer = scanned.map_err(|e| read_error(&e))?;

        let (read_failure_tx, mut read_failure_rx) = oneshot::channel();
        let start = (vote, snapshot.meta);
        let body = snapshot_stream::request_body(&start, producer, read_failure_tx).await;
        // Apart from a failed read, the body fails to build only when the snapshot does not encode,
        // such as a manifest too large for the receiver. Sending the same snapshot again fails the
        // same way, so the replication backs off instead of retrying at once.
        let body = body.map_err(|e| match read_failure_rx.try_recv() {
            Ok(error) => read_error(&error),
            Err(_) => StreamingError::Unreachable(Unreachable::new(&e)),
        })?;
        let request = self.client.post(&self.snapshot_url).body(body).timeout(option.soft_ttl()).send();

        let response = tokio::select! {
            closed = &mut cancel => return Err(StreamingError::Closed(closed)),
            response = request => response,
        };

        // When the body fails to read the checkpoint, the HTTP client fails the request with an
        // error of its own. A body that failed was not delivered whole, so report the read
        // failure, whatever the response is.
        if let Ok(error) = read_failure_rx.try_recv() {
            return Err(read_error(&error));
        }

        let response = response.map_err(|e| {
            if e.is_connect() {
                StreamingError::Unreachable(Unreachable::new(&e))
            } else {
                StreamingError::Network(NetworkError::new(&e))
            }
        })?;

        let status = response.status();
        if !status.is_success() {
            let message = format!("HTTP {status} from {}", self.snapshot_url);
            return Err(StreamingError::Network(NetworkError::from_string(message)));
        }

        // The receiver can send the headers before the JSON body, so `cancel` also stops the wait
        // for the body, which the `soft_ttl()` deadline still bounds.
        let decode = response.json::<Result<SnapshotResponse, RaftError>>();
        let decoded = tokio::select! {
            closed = &mut cancel => return Err(StreamingError::Closed(closed)),
            decoded = decode => decoded,
        };
        let result = decoded.map_err(|e| NetworkError::new(&e))?;
        result.map_err(|e| StreamingError::Unreachable(Unreachable::new(&e)))
    }

    async fn transfer_leader(
        &mut self,
        req: TransferLeaderRequest<TypeConfig>,
        option: RPCOption,
    ) -> Result<TransferLeaderResponse<TypeConfig>, RPCError> {
        self.inner.transfer_leader(req, option).await
    }

    async fn vote(&mut self, req: VoteRequest, option: RPCOption) -> Result<VoteResponse, RPCError> {
        self.inner.vote(req, option).await
    }

    async fn pre_vote(&mut self, req: VoteRequest, option: RPCOption) -> Result<VoteResponse, RPCError> {
        self.inner.pre_vote(req, option).await
    }
}
