use std::future::Future;
use std::io;

use openraft::OptionalSend;
use openraft::alias::VoteOf;
use openraft::errors::NetworkError;
use openraft::errors::RPCError;
use openraft::errors::ReplicationClosed;
use openraft::errors::StreamingError;
use openraft::errors::Timeout;
use openraft::errors::Unreachable;
use openraft::network::RPCOption;
use openraft::network::RPCTypes;
use openraft::network::v2::RaftNetworkV2;
use openraft::raft::AppendEntriesRequest;
use openraft::raft::AppendResult;
use openraft::raft::SnapshotResponse;
use openraft::raft::VoteRequest;
use openraft::raft::VoteResponse;

use crate::Raft;
use crate::Snapshot;
use crate::TypeConfig;
use crate::append_reply::AppendReply;
use crate::codec::Codec;
use crate::network::Network;

/// Sends the RPCs of one node to `target`, and reports each failure by its cause:
///
/// - `Unreachable`: no Raft is registered as `target`, or its Raft has stopped.
/// - `Timeout`: the RPC did not finish within [`RPCOption::soft_ttl()`].
/// - `Network`: the codec rejected the request or the reply, with the codec error as its cause. The
///   target may still be up, so replication retries without a backoff until several fail in a row.
pub(crate) struct Connection {
    pub(crate) network: Network,
    pub(crate) target: u64,
}

impl Connection {
    async fn target(&self) -> Result<Raft, RPCError<TypeConfig>> {
        let raft = self.network.0.read().await.get(&self.target).cloned();
        raft.ok_or_else(|| {
            RPCError::Unreachable(Unreachable::from_string(format!(
                "node {} is not connected",
                self.target
            )))
        })
    }

    /// For a fatal error of the target's Raft, such as having stopped: it will not answer soon.
    fn unreachable<E>(error: E) -> RPCError<TypeConfig>
    where E: std::error::Error + 'static {
        RPCError::Unreachable(Unreachable::new(&error))
    }

    fn codec_error(error: io::Error) -> RPCError<TypeConfig> {
        RPCError::Network(NetworkError::new(&error))
    }

    /// Runs one RPC, and returns a `Timeout` naming `action` when `soft_ttl()` elapses first.
    ///
    /// `from` is the node that sends the RPC: the leader of the vote that the request carries.
    async fn send<T>(
        &self,
        action: RPCTypes,
        from: u64,
        option: RPCOption,
        future: impl Future<Output = Result<T, RPCError<TypeConfig>>>,
    ) -> Result<T, RPCError<TypeConfig>> {
        let timeout = option.soft_ttl();
        tokio::time::timeout(timeout, future).await.map_err(|_elapsed| {
            RPCError::Timeout(Timeout {
                action,
                id: from,
                target: self.target,
                timeout,
            })
        })?
    }
}

impl RaftNetworkV2<TypeConfig> for Connection {
    type SnapshotData = io::Cursor<Vec<u8>>;

    async fn append_entries(
        &mut self,
        request: AppendEntriesRequest<TypeConfig>,
        option: RPCOption,
    ) -> Result<AppendResult<TypeConfig>, RPCError<TypeConfig>> {
        let from = request.vote.leader_id().node_id;
        self.send(RPCTypes::AppendEntries, from, option, async {
            let target = self.target().await?;
            // ArchiveBuffer's serde implementation copies its archived bytes, not its fields.
            // Decode constructs fresh, validated aligned buffers before calling the follower.
            let request = Codec::round_trip(&request).map_err(Self::codec_error)?;
            let result = target.append_entries(request).await.map_err(Self::unreachable)?;
            let reply: AppendReply<TypeConfig> =
                Codec::round_trip(&AppendReply::from(result)).map_err(Self::codec_error)?;
            Ok(AppendResult::from(reply))
        })
        .await
    }

    async fn vote(
        &mut self,
        request: VoteRequest<TypeConfig>,
        option: RPCOption,
    ) -> Result<VoteResponse<TypeConfig>, RPCError<TypeConfig>> {
        let from = request.vote.leader_id().node_id;
        self.send(RPCTypes::Vote, from, option, async {
            let target = self.target().await?;
            let request = Codec::round_trip(&request).map_err(Self::codec_error)?;
            let response = target.vote(request).await.map_err(Self::unreachable)?;
            Codec::round_trip(&response).map_err(Self::codec_error)
        })
        .await
    }

    async fn pre_vote(
        &mut self,
        request: VoteRequest<TypeConfig>,
        option: RPCOption,
    ) -> Result<VoteResponse<TypeConfig>, RPCError<TypeConfig>> {
        let from = request.vote.leader_id().node_id;
        self.send(RPCTypes::PreVote, from, option, async {
            let target = self.target().await?;
            let request = Codec::round_trip(&request).map_err(Self::codec_error)?;
            let response = target.pre_vote(request).await.map_err(Self::unreachable)?;
            Codec::round_trip(&response).map_err(Self::codec_error)
        })
        .await
    }

    async fn full_snapshot(
        &mut self,
        vote: VoteOf<TypeConfig>,
        snapshot: Snapshot,
        cancel: impl Future<Output = ReplicationClosed> + OptionalSend + 'static,
        option: RPCOption,
    ) -> Result<SnapshotResponse<TypeConfig>, StreamingError<TypeConfig>> {
        let from = vote.leader_id().node_id;
        let send = self.send(RPCTypes::InstallSnapshot, from, option, async {
            let target = self.target().await?;
            let (vote, meta, bytes) =
                Codec::round_trip(&(vote, snapshot.meta, snapshot.snapshot.into_inner())).map_err(Self::codec_error)?;
            let snapshot = Snapshot {
                meta,
                snapshot: io::Cursor::new(bytes),
            };
            let response = target.install_full_snapshot(vote, snapshot).await.map_err(Self::unreachable)?;
            Codec::round_trip(&response).map_err(Self::codec_error)
        });
        tokio::select! {
            result = send => result.map_err(StreamingError::from),
            closed = cancel => Err(StreamingError::Closed(closed)),
        }
    }
}

#[cfg(test)]
mod connection_test;
