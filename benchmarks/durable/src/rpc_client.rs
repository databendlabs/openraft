//! The Raft RPC client of a WAL node.
//!
//! A copy of `network_v2_http`'s client, with the same requests, timeouts, error mapping and JSON
//! wire format, except that log replication streams its AppendEntries requests over one upgraded
//! connection, several at a time, see [`crate::append_stream`]; the example sends one request at
//! a time. With the write trace on, an AppendEntries request that carries entries also records
//! a `request_encode` step, while its JSON is encoded, and a `response_decode` step, while the
//! reply's JSON is decoded; the example encodes and decodes inside `reqwest`, where neither can be
//! timed.

use std::fmt::Display;
use std::future::Future;
use std::io;
use std::io::Cursor;
use std::sync::Mutex;
use std::sync::PoisonError;
use std::time::Duration;

use futures::Stream;
use openraft::NodeInfo;
use openraft::OptionalSend;
use openraft::RaftTypeConfig;
use openraft::base::BoxFuture;
use openraft::base::BoxStream;
use openraft::errors::NetworkError;
use openraft::errors::RPCError;
use openraft::errors::RaftError;
use openraft::errors::ReplicationClosed;
use openraft::errors::StreamingError;
use openraft::errors::Timeout;
use openraft::errors::Unreachable;
use openraft::network::RPCOption;
use openraft::network::RPCTypes;
use openraft::network::RaftNetworkFactory;
use openraft::network::v2::RaftNetworkV2;
use openraft::raft::AppendEntriesRequest;
use openraft::raft::AppendResult;
use openraft::raft::SnapshotResponse;
use openraft::raft::TransferLeaderRequest;
use openraft::raft::TransferLeaderResponse;
use openraft::raft::VoteRequest;
use openraft::raft::VoteResponse;
use openraft::type_config::alias::SnapshotOf;
use openraft::type_config::alias::VoteOf;
use openraft::vote::RaftLeaderId;
use openraft::vote::RaftVote;
use reqwest::Client as HttpClient;
use reqwest::header::CONTENT_TYPE;
use serde::Serialize;
use serde::de::DeserializeOwned;

use crate::append_reply::AppendReply;
use crate::append_session::AppendSession;
use crate::append_session::Connection;
use crate::append_stream;
use crate::write_trace;

pub(crate) struct NetworkFactory {
    client: HttpClient,
    /// How many streamed AppendEntries requests a session sends before their answers.
    max_in_flight: usize,
}

impl NetworkFactory {
    pub(crate) fn new() -> io::Result<Self> {
        let client = HttpClient::builder().no_proxy().build().map_err(io::Error::other)?;
        Ok(Self {
            client,
            max_in_flight: append_stream::MAX_IN_FLIGHT,
        })
    }

    /// Cap each session at `max_in_flight` requests sent and not answered, clamped to 1 through
    /// [`append_stream::MAX_IN_FLIGHT`].
    pub(crate) fn with_max_in_flight(mut self, max_in_flight: usize) -> Self {
        self.max_in_flight = max_in_flight.clamp(1, append_stream::MAX_IN_FLIGHT);
        self
    }
}

impl<C> RaftNetworkFactory<C> for NetworkFactory
where C: RaftTypeConfig<Node = NodeInfo>
{
    type Network = Client<C>;

    async fn new_client(&mut self, target: C::NodeId, node: &NodeInfo) -> Self::Network {
        Client {
            peer: target.to_string(),
            target,
            addr: node.raft_addr.clone(),
            client: self.client.clone(),
            max_in_flight: self.max_in_flight,
            idle: Mutex::new(None),
        }
    }
}

pub(crate) struct Client<C>
where C: RaftTypeConfig
{
    /// The node this client sends to, which a [`Timeout`] error names as the target.
    target: C::NodeId,
    /// `target` as the write trace names the peer of a step.
    peer: String,
    addr: String,
    client: HttpClient,
    /// How many streamed AppendEntries requests a session sends before their answers.
    max_in_flight: usize,
    /// The connection the last streamed session left open, which the next one reuses. Openraft
    /// sends each heartbeat as a session of its own, so without it each opened a connection.
    ///
    /// Only `&mut self` reaches it, through [`Mutex::get_mut()`]; the mutex makes the client
    /// `Sync`, as Openraft requires, though the connection is not.
    idle: Mutex<Option<Connection>>,
}

impl<C> Client<C>
where C: RaftTypeConfig
{
    /// Posts `req` as JSON to the `uri` route of the target, and returns the decoded response.
    ///
    /// `action` and `from` identify the request in the [`Timeout`] error that an expired deadline
    /// returns. `from` is the node that sends `req`, the leader of the vote that `req` carries.
    /// `entries` holds the first and last index of the entries that `req` carries, if any: their
    /// encoding and decoding are recorded in the write trace.
    async fn request<Req, Resp>(
        &mut self,
        action: RPCTypes,
        from: C::NodeId,
        uri: impl Display,
        req: Req,
        entries: Option<(u64, u64)>,
        option: &RPCOption,
    ) -> Result<Resp, RPCError<C>>
    where
        Req: Serialize,
        Result<Resp, RaftError<C>>: DeserializeOwned,
    {
        let url = format!("http://{}/{}", self.addr, uri);
        let timeout = option.soft_ttl();

        // The deadline covers both sending the request and reading the response body. An error
        // from either phase is checked for an expired deadline first, so that a timed-out request
        // is not reported as a connection failure.
        let rpc_error = |e: reqwest::Error| rpc_error(action, from.clone(), &self.target, timeout, e);
        // `reqwest` reports a failed encoding or decoding of the JSON as a network error.
        let json_error = |e: serde_json::Error| RPCError::Network(NetworkError::new(&e));

        let encoding = entries.and(write_trace::now());
        let body = serde_json::to_vec(&req).map_err(json_error)?;
        if let Some((first, last)) = entries {
            write_trace::span("request_encode", first, last, Some(&self.peer), encoding);
        }

        let request = self.client.post(url.clone()).header(CONTENT_TYPE, "application/json").body(body);
        let resp = request.timeout(timeout).send().await.map_err(rpc_error)?;

        let status = resp.status();
        if !status.is_success() {
            return Err(RPCError::Network(NetworkError::from_string(format!(
                "HTTP {status} from {url}"
            ))));
        }

        let body = resp.bytes().await.map_err(rpc_error)?;
        let decoding = entries.and(write_trace::now());
        let res: Result<Resp, RaftError<C>> = serde_json::from_slice(&body).map_err(json_error)?;
        if let Some((first, last)) = entries {
            write_trace::span("response_decode", first, last, Some(&self.peer), decoding);
        }
        res.map_err(|e| RPCError::Unreachable(Unreachable::new(&e)))
    }
}

impl<C> RaftNetworkV2<C> for Client<C>
where C: RaftTypeConfig<Node = NodeInfo>
{
    type SnapshotData = Cursor<Vec<u8>>;

    /// Send the requests over one upgraded connection, up to `max_in_flight` at a time, see
    /// [`crate::append_stream`]; the follower answers each in order.
    fn stream_append<'s, S>(
        &'s mut self,
        input: S,
        option: RPCOption,
    ) -> BoxFuture<'s, Result<BoxStream<'s, Result<AppendResult<C>, RPCError<C>>>, RPCError<C>>>
    where
        S: Stream<Item = AppendEntriesRequest<C>> + OptionalSend + Unpin + 'static,
    {
        let session = AppendSession::new(
            input,
            self.idle.get_mut().unwrap_or_else(PoisonError::into_inner),
            self.client.clone(),
            &self.addr,
            self.target.clone(),
            self.peer.clone(),
            option.soft_ttl(),
            self.max_in_flight,
        );
        let replies: BoxStream<'s, _> = Box::pin(session.into_stream());
        Box::pin(std::future::ready(Ok(replies)))
    }

    async fn append_entries(
        &mut self,
        req: AppendEntriesRequest<C>,
        option: RPCOption,
    ) -> Result<AppendResult<C>, RPCError<C>> {
        let from = req.vote.leader_id().node_id().clone();
        let entries = write_trace::indexes(&req.entries);
        let reply: AppendReply<C> =
            self.request(RPCTypes::AppendEntries, from, "append", req, entries, &option).await?;
        Ok(reply.into())
    }

    async fn full_snapshot(
        &mut self,
        vote: VoteOf<C>,
        snapshot: SnapshotOf<C, Self::SnapshotData>,
        cancel: impl Future<Output = ReplicationClosed> + OptionalSend + 'static,
        option: RPCOption,
    ) -> Result<SnapshotResponse<C>, StreamingError<C>> {
        let from = vote.leader_id().node_id().clone();
        let req = (vote, snapshot.meta, snapshot.snapshot.into_inner());
        tokio::pin!(cancel);

        tokio::select! {
            closed = &mut cancel => Err(StreamingError::Closed(closed)),
            res = self.request(RPCTypes::InstallSnapshot, from, "snapshot", req, None, &option) => Ok(res?),
        }
    }

    async fn transfer_leader(
        &mut self,
        req: TransferLeaderRequest<C>,
        option: RPCOption,
    ) -> Result<TransferLeaderResponse<C>, RPCError<C>> {
        let from = req.from_leader().leader_id().node_id().clone();
        self.request(RPCTypes::TransferLeader, from, "transfer-leader", req, None, &option).await
    }

    async fn vote(&mut self, req: VoteRequest<C>, option: RPCOption) -> Result<VoteResponse<C>, RPCError<C>> {
        let from = req.vote.leader_id().node_id().clone();
        self.request(RPCTypes::Vote, from, "vote", req, None, &option).await
    }

    async fn pre_vote(&mut self, req: VoteRequest<C>, option: RPCOption) -> Result<VoteResponse<C>, RPCError<C>> {
        let from = req.vote.leader_id().node_id().clone();
        self.request(RPCTypes::PreVote, from, "pre-vote", req, None, &option).await
    }
}

/// Map a `reqwest` error of an `action` that `from` sends to `target` within `timeout`: an expired
/// deadline first, so that a timed-out request is not reported as a connection failure.
pub(crate) fn rpc_error<C>(
    action: RPCTypes,
    from: C::NodeId,
    target: &C::NodeId,
    timeout: Duration,
    e: reqwest::Error,
) -> RPCError<C>
where
    C: RaftTypeConfig,
{
    if e.is_timeout() {
        RPCError::Timeout(Timeout {
            action,
            id: from,
            target: target.clone(),
            timeout,
        })
    } else if e.is_connect() {
        RPCError::Unreachable(Unreachable::new(&e))
    } else {
        RPCError::Network(NetworkError::new(&e))
    }
}
