//! Turmoil-based network implementation for OpenRaft.

mod append_reply;

use std::future::Future;
use std::io;
use std::io::Cursor;
use std::io::ErrorKind;
use std::sync::Arc;
use std::time::Duration;

use openraft::error::RPCError;
use openraft::error::ReplicationClosed;
use openraft::error::StreamingError;
use openraft::error::Unreachable;
use openraft::network::RPCOption;
use openraft::network::RaftNetworkFactory;
use openraft::network::v2::RaftNetworkV2;
use serde::Deserialize;
use serde::Serialize;
use tokio::io::AsyncReadExt;
use tokio::io::AsyncWriteExt;
use turmoil::net::TcpStream;

use self::append_reply::AppendReply;
use crate::typ::*;

/// Payload budget for both directions, with room for the simulator's full snapshots.
const MAX_FRAME_LEN: u32 = 1024 * 1024;

/// RPC message types for the wire protocol.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[repr(u8)]
enum RpcType {
    AppendEntries = 1,
    Vote = 2,
    InstallSnapshot = 3,
    PreVote = 4,
}

/// Snapshot request for wire transmission.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SnapshotRequest {
    pub vote: Vote,
    pub meta: SnapshotMeta,
    pub data: Vec<u8>,
}

fn to_unreachable(e: &(impl std::error::Error + 'static)) -> RPCError<TypeConfig> {
    RPCError::Unreachable(Unreachable::new(e))
}

fn check_frame_len(len: u32) -> io::Result<()> {
    if len > MAX_FRAME_LEN {
        return Err(io::Error::new(
            ErrorKind::InvalidData,
            format!("RPC frame length {len} exceeds the {MAX_FRAME_LEN}-byte limit"),
        ));
    }
    Ok(())
}

fn encode_frame_len(len: usize) -> io::Result<u32> {
    let len = u32::try_from(len).map_err(|e| io::Error::new(ErrorKind::InvalidData, e))?;
    check_frame_len(len)?;
    Ok(len)
}

fn decode_frame_len(len: u32) -> io::Result<usize> {
    check_frame_len(len)?;
    usize::try_from(len).map_err(|e| io::Error::new(ErrorKind::InvalidData, e))
}

/// Network factory that creates turmoil-based connections.
#[derive(Clone)]
pub struct TurmoilNetwork;

impl RaftNetworkFactory<TypeConfig> for TurmoilNetwork {
    type Network = TurmoilConnection;

    async fn new_client(&mut self, _target: NodeId, node: &Node) -> Self::Network {
        TurmoilConnection {
            addr: node.addr.clone(),
            stream: None,
        }
    }
}

/// A single connection to a target node using turmoil's simulated TCP.
pub struct TurmoilConnection {
    addr: String,
    stream: Option<TcpStream>,
}

impl TurmoilConnection {
    /// Send an RPC and receive a response, bounded by `ttl`.
    ///
    /// The timeout is essential for liveness, not a nicety: turmoil TCP does
    /// not retransmit, so a partition can eat an in-flight response while the
    /// connection stays open. Without a deadline the response read would pend
    /// forever and wedge the replication stream past the point where the
    /// network heals.
    async fn send_rpc<Req, Resp>(
        &mut self,
        rpc_type: RpcType,
        req: &Req,
        ttl: Duration,
    ) -> Result<Resp, RPCError<TypeConfig>>
    where
        Req: Serialize,
        Resp: for<'de> Deserialize<'de>,
    {
        match tokio::time::timeout(ttl, self.send_rpc_attempts(rpc_type, req)).await {
            Ok(result) => result,
            Err(_elapsed) => {
                // The response may still arrive later. The timed-out attempt
                // owned the stream and dropped it, so the late response
                // cannot desync the framing of the next request.
                let e = io::Error::new(ErrorKind::TimedOut, format!("{rpc_type:?} RPC timed out after {ttl:?}"));
                Err(to_unreachable(&e))
            }
        }
    }

    /// Send an RPC, reconnecting and retrying once if a reused stream fails.
    async fn send_rpc_attempts<Req, Resp>(&mut self, rpc_type: RpcType, req: &Req) -> Result<Resp, RPCError<TypeConfig>>
    where
        Req: Serialize,
        Resp: for<'de> Deserialize<'de>,
    {
        let payload = bincode::serialize(req).map_err(|e| to_unreachable(&*e))?;

        let was_connected = self.stream.is_some();
        match self.send_payload(rpc_type, &payload).await {
            // A locally rejected payload leaves the cached stream untouched.
            Err(_) if was_connected && self.stream.is_none() => self.send_payload(rpc_type, &payload).await,
            result => result,
        }
    }

    /// Send one request and read its response on the cached stream, or on a
    /// new connection when none is cached.
    ///
    /// The attempt owns the stream and caches it again only after the
    /// complete exchange succeeds. An attempt that fails, or whose future is
    /// dropped mid-exchange by a timeout, a cancellation, or the caller, drops
    /// the stream with it: its request or response may be partly transferred,
    /// or its response may still arrive, so the stream is unsafe for the next
    /// request.
    async fn send_payload<Resp>(&mut self, rpc_type: RpcType, payload: &[u8]) -> Result<Resp, RPCError<TypeConfig>>
    where Resp: for<'de> Deserialize<'de> {
        let payload_len = encode_frame_len(payload.len()).map_err(|e| to_unreachable(&e))?;
        let mut stream = match self.stream.take() {
            Some(stream) => stream,
            None => TcpStream::connect(&self.addr).await.map_err(|e| to_unreachable(&e))?,
        };

        stream.write_u8(rpc_type as u8).await.map_err(|e| to_unreachable(&e))?;
        stream.write_u32(payload_len).await.map_err(|e| to_unreachable(&e))?;
        stream.write_all(payload).await.map_err(|e| to_unreachable(&e))?;

        let resp_len = stream.read_u32().await.map_err(|e| to_unreachable(&e))?;
        let resp_len = decode_frame_len(resp_len).map_err(|e| to_unreachable(&e))?;
        let mut resp_buf = vec![0u8; resp_len];
        stream.read_exact(&mut resp_buf).await.map_err(|e| to_unreachable(&e))?;

        let resp = bincode::deserialize(&resp_buf).map_err(|e| to_unreachable(&*e))?;
        self.stream = Some(stream);
        Ok(resp)
    }
}

impl RaftNetworkV2<TypeConfig> for TurmoilConnection {
    type SnapshotData = SnapshotData;

    async fn append_entries(
        &mut self,
        rpc: AppendEntriesRequest,
        option: RPCOption,
    ) -> Result<AppendResult, RPCError<TypeConfig>> {
        let reply: AppendReply = self.send_rpc(RpcType::AppendEntries, &rpc, option.soft_ttl()).await?;
        Ok(reply.into())
    }

    async fn vote(&mut self, rpc: VoteRequest, option: RPCOption) -> Result<VoteResponse, RPCError<TypeConfig>> {
        self.send_rpc(RpcType::Vote, &rpc, option.soft_ttl()).await
    }

    async fn pre_vote(&mut self, rpc: VoteRequest, option: RPCOption) -> Result<VoteResponse, RPCError<TypeConfig>> {
        // The default implementation grants unconditionally (a no-op Pre-Vote);
        // send a real RPC so `enable_pre_vote` exercises the actual protocol.
        self.send_rpc(RpcType::PreVote, &rpc, option.soft_ttl()).await
    }

    async fn full_snapshot(
        &mut self,
        vote: Vote,
        snapshot: Snapshot,
        cancel: impl Future<Output = ReplicationClosed> + Send + 'static,
        option: RPCOption,
    ) -> Result<SnapshotResponse, StreamingError<TypeConfig>> {
        let req = SnapshotRequest {
            vote,
            meta: snapshot.meta,
            data: snapshot.snapshot.into_inner(),
        };

        // Poll `cancel` first, so a transfer that is canceled stops even when
        // its response is ready. Losing the race drops the exchange together
        // with its stream, see `send_payload`.
        let result = tokio::select! {
            biased;
            closed = cancel => return Err(StreamingError::Closed(closed)),
            result = self.send_rpc(RpcType::InstallSnapshot, &req, option.soft_ttl()) => result,
        };

        result.map_err(|e| match e {
            RPCError::Unreachable(u) => StreamingError::Unreachable(u),
            RPCError::Network(n) => StreamingError::Network(n),
            RPCError::Timeout(t) => StreamingError::Timeout(t),
            RPCError::RemoteError(r) => StreamingError::Unreachable(Unreachable::new(&r)),
        })
    }
}

fn deser<T>(payload: &[u8]) -> io::Result<T>
where T: for<'de> Deserialize<'de> {
    bincode::deserialize(payload).map_err(|e| io::Error::new(ErrorKind::InvalidData, e))
}

fn ser<T>(resp: &T) -> io::Result<Vec<u8>>
where T: Serialize {
    bincode::serialize(resp).map_err(|e| io::Error::new(ErrorKind::InvalidData, e))
}

/// Handle incoming RPCs on a node.
pub async fn handle_rpc(raft: Arc<Raft>, mut stream: TcpStream) -> io::Result<()> {
    loop {
        let rpc_type = match stream.read_u8().await {
            Ok(rpc_type) => rpc_type,
            Err(e) if e.kind() == ErrorKind::UnexpectedEof || e.kind() == ErrorKind::ConnectionReset => {
                return Ok(());
            }
            Err(e) => return Err(e),
        };

        let len = decode_frame_len(stream.read_u32().await?)?;
        let mut payload = vec![0u8; len];
        stream.read_exact(&mut payload).await?;

        let response: Vec<u8> = match rpc_type {
            x if x == RpcType::AppendEntries as u8 => {
                let req: AppendEntriesRequest = deser(&payload)?;
                let result = raft.append_entries(req).await.map_err(io::Error::other)?;
                ser(&AppendReply::from(result))?
            }
            x if x == RpcType::Vote as u8 => {
                let req: VoteRequest = deser(&payload)?;
                ser(&raft.vote(req).await.map_err(io::Error::other)?)?
            }
            x if x == RpcType::PreVote as u8 => {
                let req: VoteRequest = deser(&payload)?;
                ser(&raft.pre_vote(req).await.map_err(io::Error::other)?)?
            }
            x if x == RpcType::InstallSnapshot as u8 => {
                let req: SnapshotRequest = deser(&payload)?;
                let snapshot = Snapshot {
                    meta: req.meta,
                    snapshot: Cursor::new(req.data),
                };
                ser(&raft.install_full_snapshot(req.vote, snapshot).await.map_err(io::Error::other)?)?
            }
            _ => {
                return Err(io::Error::new(
                    ErrorKind::InvalidData,
                    format!("Unknown RPC type: {rpc_type}"),
                ));
            }
        };

        stream.write_u32(encode_frame_len(response.len())?).await?;
        stream.write_all(&response).await?;
    }
}

#[cfg(test)]
mod network_test;
