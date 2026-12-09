use std::future::Future;
use std::sync::Arc;
use std::sync::Mutex;

use futures::SinkExt;
use futures::Stream;
use futures::StreamExt;
use openraft::OptionalSend;
use openraft::RaftTypeConfig;
use openraft::Vote;
use openraft::alias::EntryOf;
use openraft::alias::SnapshotOf;
use openraft::async_runtime::Mutex as AsyncMutex;
use openraft::base::BoxFuture;
use openraft::base::BoxStream;
use openraft::errors::Infallible;
use openraft::errors::RPCError;
use openraft::errors::ReplicationClosed;
use openraft::errors::StreamingError;
use openraft::errors::Unreachable;
use openraft::network::RPCOption;
use openraft::network::RaftNetworkFactory;
use openraft::network::stream_append_sequential;
use openraft::network::v2::RaftNetworkV2;
use openraft::raft::AppendEntriesRequest;
use openraft::raft::AppendError;
use openraft::raft::AppendResult;
use openraft::raft::SnapshotResponse;
use openraft::raft::StreamAppendError;
use openraft::raft::TransferLeaderRequest;
use openraft::raft::TransferLeaderResponse;
use openraft::raft::VoteRequest;
use openraft::raft::VoteResponse;
use openraft::type_config::TypeConfigExt;
use openraft::type_config::alias::MutexOf;
use openraft::vote::RaftLeaderIdExt;
use openraft_legacy::network_v1::InstallSnapshotRequest;
use openraft_legacy::network_v1::RaftNetwork as LegacyRaftNetwork;
use openraft_memstore::MemNodeId;
use openraft_memstore::TypeConfig as MemConfig;

use crate::fixtures::MemRaft;
use crate::fixtures::MemSnapshotData;
use crate::fixtures::RaftRouter;
use crate::fixtures::TestingVoteExt;
use crate::fixtures::chunked_network::ChunkedNetwork;
use crate::fixtures::rpc_request::RpcRequest;
use crate::fixtures::rpc_response::RpcResponse;

impl RaftNetworkFactory<MemConfig> for RaftRouter {
    type Network = RaftRouterNetwork;

    async fn new_client(&mut self, target: MemNodeId, _node: &()) -> Self::Network {
        RaftRouterNetwork {
            target,
            owner: self.clone(),
            append_entries_lock: Arc::new(MemConfig::mutex(())),
            is_heartbeat: false,
        }
    }

    async fn new_heartbeat_client(&mut self, target: MemNodeId, node: &()) -> Self::Network {
        let mut client = self.new_client(target, node).await;
        client.is_heartbeat = true;
        client
    }
}

#[derive(Clone)]
pub struct RaftRouterNetwork {
    target: MemNodeId,
    owner: RaftRouter,
    append_entries_lock: Arc<MutexOf<MemConfig, ()>>,
    /// Whether `new_heartbeat_client()` created this client.
    is_heartbeat: bool,
}

impl RaftNetworkV2<MemConfig> for RaftRouterNetwork {
    type SnapshotData = MemSnapshotData;

    fn stream_append<'s, S>(
        &'s mut self,
        input: S,
        option: RPCOption,
    ) -> BoxFuture<'s, Result<BoxStream<'s, Result<AppendResult<MemConfig>, RPCError<MemConfig>>>, RPCError<MemConfig>>>
    where
        S: Stream<Item = AppendEntriesRequest<MemConfig>> + OptionalSend + Unpin + 'static,
    {
        if self.owner.pulled_append {
            let (mut pulled, requests) = futures::channel::mpsc::channel(0);
            let (keep_open, closed) = MemConfig::oneshot::<()>();
            let forward = async move {
                let mut input = input;
                while let Some(request) = input.next().await {
                    if pulled.send(request).await.is_err() {
                        break;
                    }
                }
            };
            #[allow(clippy::let_underscore_future)]
            let _ = MemConfig::spawn(MemConfig::cancellable_by(forward, closed));

            // Dropping the request receiver cancels the forwarder even while it waits for input.
            let requests = requests.inspect(move |_| {
                let _keep_open = &keep_open;
            });
            return stream_append_sequential(self, requests, option);
        }
        if !self.owner.pipelined_append {
            return stream_append_sequential(self, input, option);
        }
        const PIPELINE_CAPACITY: usize = 64;
        let network = self.clone();
        let requests = input.map(move |request| {
            let network = network.clone();
            let option = option.clone();
            network.append_stream_request(request, option)
        });
        let responses = requests.buffered(PIPELINE_CAPACITY);
        let responses: BoxStream<'s, _> = Box::pin(responses);
        Box::pin(futures::future::ready(Ok(responses)))
    }

    /// Send an AppendEntries RPC to the target Raft node (§5).
    async fn append_entries(
        &mut self,
        mut rpc: AppendEntriesRequest<MemConfig>,
        _option: RPCOption,
    ) -> Result<AppendResult<MemConfig>, RPCError<MemConfig>> {
        let delivery = self.append_entries_lock.lock().await;
        let from_id = rpc.vote.to_leader_node_id();

        tracing::debug!("append_entries to id={} {}", self.target, rpc);
        self.owner.before_rpc::<Infallible>(rpc.clone(), from_id, self.target).await?;

        // decrease quota if quota is set
        let truncated = self.truncate_entries_by_quota(&mut rpc.entries);

        {
            let x = self.owner.append_entries_quota.lock().unwrap();
            tracing::debug!("quota after consumption: {:?}", *x);
        }
        tracing::debug!("append_entries truncated: {:?}", truncated);

        let node = self.owner.get_raft_handle(&self.target)?;

        let resp = node.append_entries(rpc.clone()).await;

        tracing::debug!("append_entries: recv resp from id={} {:?}", self.target, resp);
        let result = resp.map_err(|e| {
            RPCError::Unreachable(Unreachable::<MemConfig>::from_string(format!(
                "error: {} target={}",
                e, self.target
            )))
        })?;

        // Without hints, the reply takes the `StreamAppendError` format, which drops the hint.
        let result = if self.owner.conflict_hints {
            result
        } else {
            result.map_err(StreamAppendError::from).map_err(AppendError::from)
        };

        // Response hooks may block while later requests are delivered in order.
        drop(delivery);
        self.owner.call_rpc_post_hook(rpc, result.clone(), from_id, self.target, self.is_heartbeat).await?;
        Ok(result)
    }

    async fn full_snapshot(
        &mut self,
        vote: Vote<<MemConfig as RaftTypeConfig>::LeaderId>,
        snapshot: SnapshotOf<MemConfig, Self::SnapshotData>,
        cancel: impl Future<Output = ReplicationClosed> + OptionalSend + 'static,
        option: RPCOption,
    ) -> Result<SnapshotResponse<MemConfig>, StreamingError<MemConfig>> {
        let from_id = vote.leader_id().to_node_id();
        let operation = self.transmit_full_snapshot(vote, snapshot, from_id, option);
        let cancel = std::pin::pin!(cancel);
        let operation = std::pin::pin!(operation);
        let raced = futures::future::select(cancel, operation).await;
        match raced {
            futures::future::Either::Left((closed, _operation)) => Err(StreamingError::Closed(closed)),
            futures::future::Either::Right((result, _cancel)) => result,
        }
    }

    /// Send a RequestVote RPC to the target Raft node (§5).
    async fn vote(
        &mut self,
        rpc: VoteRequest<MemConfig>,
        _option: RPCOption,
    ) -> Result<VoteResponse<MemConfig>, RPCError<MemConfig>> {
        let from_id = rpc.vote.leader_id().to_node_id();

        self.owner.before_rpc::<Infallible>(rpc.clone(), from_id, self.target).await?;

        let node = self.owner.get_raft_handle(&self.target)?;

        let resp = node.vote(rpc.clone()).await;
        let resp = resp.map_err(|e| {
            RPCError::Unreachable(Unreachable::<MemConfig>::from_string(format!(
                "error: {} target={}",
                e, self.target
            )))
        })?;

        self.owner.call_rpc_post_hook(rpc, resp.clone(), from_id, self.target, self.is_heartbeat).await?;

        Ok(resp)
    }

    async fn pre_vote(
        &mut self,
        rpc: VoteRequest<MemConfig>,
        _option: RPCOption,
    ) -> Result<VoteResponse<MemConfig>, RPCError<MemConfig>> {
        let from_id = rpc.vote.leader_id().to_node_id();

        let request = RpcRequest::PreVote(rpc.clone());
        self.owner.before_rpc::<Infallible>(request, from_id, self.target).await?;

        let node = self.owner.get_raft_handle(&self.target)?;

        let resp = node.pre_vote(rpc.clone()).await;
        let resp = resp.map_err(|e| {
            RPCError::Unreachable(Unreachable::<MemConfig>::from_string(format!(
                "error: {} target={}",
                e, self.target
            )))
        })?;

        let request = RpcRequest::PreVote(rpc);
        let response = RpcResponse::PreVote(resp.clone());
        self.owner.call_rpc_post_hook(request, response, from_id, self.target, self.is_heartbeat).await?;

        Ok(resp)
    }

    async fn transfer_leader(
        &mut self,
        rpc: TransferLeaderRequest<MemConfig>,
        _option: RPCOption,
    ) -> Result<TransferLeaderResponse<MemConfig>, RPCError<MemConfig>> {
        let from_id = rpc.from_leader().leader_id().to_node_id();

        self.owner.before_rpc::<Infallible>(rpc.clone(), from_id, self.target).await?;

        let node = self.owner.get_raft_handle(&self.target)?;

        let resp = node.handle_transfer_leader(rpc.clone()).await;
        let resp = resp.map_err(|err| {
            RPCError::Unreachable(Unreachable::<MemConfig>::from_string(format!(
                "error: {} target={}",
                err, self.target
            )))
        })?;

        self.owner.call_rpc_post_hook(rpc, resp.clone(), from_id, self.target, self.is_heartbeat).await?;

        Ok(resp)
    }
}

impl RaftRouterNetwork {
    /// Consume the quota and return whether entries were removed.
    fn truncate_entries_by_quota(&self, entries: &mut Vec<EntryOf<MemConfig>>) -> bool {
        let mut quota = self.owner.append_entries_quota.lock().unwrap();
        let Some(remaining) = *quota else {
            return false;
        };

        let len = entries.len() as u64;
        if remaining >= len {
            *quota = Some(remaining - len);
            return false;
        }

        entries.truncate(remaining as usize);
        *quota = Some(0);
        true
    }

    async fn append_stream_request(
        mut self,
        request: AppendEntriesRequest<MemConfig>,
        option: RPCOption,
    ) -> Result<AppendResult<MemConfig>, RPCError<MemConfig>> {
        self.append_entries(request, option).await
    }

    async fn transmit_full_snapshot(
        &self,
        vote: Vote<<MemConfig as RaftTypeConfig>::LeaderId>,
        snapshot: SnapshotOf<MemConfig, MemSnapshotData>,
        from_id: MemNodeId,
        option: RPCOption,
    ) -> Result<SnapshotResponse<MemConfig>, StreamingError<MemConfig>> {
        self.owner.before_rpc::<Infallible>(snapshot.clone(), from_id, self.target).await?;
        let node = self.owner.get_raft_handle(&self.target)?;
        let chunks = self.owner.snapshot_chunks.clone();
        let resp = if let Some(requests) = chunks {
            self.deliver_chunked_snapshot(node, requests, vote, snapshot.clone(), option).await?
        } else {
            self.deliver_direct_snapshot(node, vote, snapshot.clone()).await?
        };
        self.owner
            .call_rpc_post_hook(snapshot, resp.clone(), from_id, self.target, self.is_heartbeat)
            .await?;
        Ok(resp)
    }

    async fn deliver_chunked_snapshot(
        &self,
        node: MemRaft,
        requests: Arc<Mutex<Vec<InstallSnapshotRequest<MemConfig>>>>,
        vote: Vote<<MemConfig as RaftTypeConfig>::LeaderId>,
        snapshot: SnapshotOf<MemConfig, MemSnapshotData>,
        option: RPCOption,
    ) -> Result<SnapshotResponse<MemConfig>, StreamingError<MemConfig>> {
        let network = ChunkedNetwork {
            node,
            owner: self.owner.clone(),
            requests,
        };
        let mut network = network.into_v2::<MemSnapshotData>();
        // The outer select owns cancellation. The adapter still requires a future.
        let cancel = std::future::pending::<ReplicationClosed>();
        network.full_snapshot(vote, snapshot, cancel, option).await
    }

    async fn deliver_direct_snapshot(
        &self,
        node: MemRaft,
        vote: Vote<<MemConfig as RaftTypeConfig>::LeaderId>,
        snapshot: SnapshotOf<MemConfig, MemSnapshotData>,
    ) -> Result<SnapshotResponse<MemConfig>, StreamingError<MemConfig>> {
        let response = node.install_full_snapshot(vote, snapshot).await;
        let resp = response.map_err(|error| {
            let message = format!("error: {} target={}", error, self.target);
            let unreachable = Unreachable::<MemConfig>::from_string(message);
            RPCError::Unreachable(unreachable)
        })?;
        Ok(resp)
    }
}

#[cfg(test)]
mod tests {
    use std::time::Duration;

    use anyhow::Context;
    use anyhow::Result;
    use openraft::Config;
    use openraft::Instant;
    use openraft::alias::VoteOf;
    use openraft::network::RPCOption;
    use openraft::network::RaftNetworkFactory;
    use openraft::network::v2::RaftNetworkV2;
    use openraft::raft::VoteRequest;
    use openraft::type_config::OneshotSender;
    use openraft::type_config::TypeConfigExt;
    use openraft_memstore::TypeConfig;

    use crate::fixtures::RaftRouter;
    use crate::fixtures::WAIT_TIMEOUT;
    use crate::fixtures::ut_harness;

    const SEND_DELAY_MS: u64 = 50;

    /// An idle input does not keep its forwarding task alive after the response stream is dropped.
    #[tracing::instrument]
    #[test_harness::test(harness = ut_harness)]
    async fn dropping_pulled_append_releases_idle_input() -> Result<()> {
        let mut router = RaftRouter::builder(Config::default())?.pulled_append().build();
        let mut client = RaftNetworkFactory::new_client(&mut router, 2, &()).await;

        tracing::info!(node = 2, "--- wait for the first poll of the idle input");
        let (responses, released) = {
            let (started_tx, started_rx) = TypeConfig::oneshot();
            let (hold, released) = TypeConfig::oneshot::<()>();
            let input = futures::stream::once(Box::pin(async move {
                let _hold = hold;
                started_tx.send(()).expect("the test waits for the first poll");
                std::future::pending().await
            }));
            let responses = client.stream_append(input, RPCOption::new(WAIT_TIMEOUT)).await?;
            TypeConfig::timeout(WAIT_TIMEOUT, started_rx).await.context("forwarder did not poll input")??;
            (responses, released)
        };

        tracing::info!(node = 2, "--- drop the response stream to release the input");
        {
            drop(responses);
            let release = TypeConfig::timeout(WAIT_TIMEOUT, released).await.context("idle input was not released")?;
            assert!(release.is_err(), "the input must drop its sender without sending");
        }
        Ok(())
    }

    /// One router RPC observes the send delay set after build.
    #[tracing::instrument]
    #[test_harness::test(harness = ut_harness)]
    async fn router_send_delay_bounds_one_rpc() -> Result<()> {
        let config = Config {
            enable_tick: false,
            enable_elect: false,
            ..Default::default()
        };
        let mut router = RaftRouter::new(config)?;
        router.new_raft_node(2).await?;
        router.network_send_delay(SEND_DELAY_MS);

        let mut client = RaftNetworkFactory::new_client(&mut router, 2, &()).await;
        let vote = VoteOf::<TypeConfig>::new(1, 1);
        let request = VoteRequest::new(vote, None);
        let option = RPCOption::new(Duration::from_secs(1));

        let started = TypeConfig::now();
        let _response = client.vote(request, option).await?;
        let finished = TypeConfig::now();
        let elapsed = finished.saturating_duration_since(started);
        let elapsed_ms = elapsed.as_millis();
        assert!(elapsed_ms >= 1, "elapsed {elapsed_ms} ms, expected at least 1");

        if cfg!(feature = "rt-sim") {
            let upper_ms = u128::from(SEND_DELAY_MS);
            assert!(
                elapsed_ms <= upper_ms,
                "elapsed {elapsed_ms} ms, expected at most {upper_ms}"
            );
        }
        Ok(())
    }
}
