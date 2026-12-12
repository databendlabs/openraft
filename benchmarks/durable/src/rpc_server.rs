//! The Raft RPC server of a WAL node.
//!
//! A copy of `network_v2_http::Server`, with the same routes, body limits and JSON wire format, so
//! that the transport costs what it cost in the earlier reports, plus [`append_stream::PATH`],
//! which serves a streamed AppendEntries session. The copy adds what the benchmark
//! measures and the example leaves out to stay short: with the write trace on, an AppendEntries
//! request that carries entries records a `request_decode` step, while its JSON is decoded, and a
//! `response_encode` step, while the reply's JSON is encoded.

use std::collections::VecDeque;
use std::convert::Infallible;
use std::error::Error;
use std::fmt::Display;
use std::io::Cursor;
use std::sync::Arc;
use std::sync::Mutex as StdMutex;

use bytes::Bytes;
use futures::SinkExt;
use futures::StreamExt;
use http_body_util::BodyExt;
use http_body_util::Full;
use http_body_util::LengthLimitError;
use http_body_util::Limited;
use hyper::Method;
use hyper::Request;
use hyper::Response;
use hyper::StatusCode;
use hyper::body::Body;
use hyper::body::Incoming;
use hyper::header;
use hyper::header::HeaderValue;
use hyper::server::conn::http1;
use hyper::service::service_fn;
use hyper_util::rt::TokioIo;
use openraft::RaftTypeConfig;
use openraft::Snapshot;
use openraft::errors::RaftError;
use openraft::raft::AppendEntriesRequest;
use openraft::raft::SnapshotResponse;
use openraft::raft::TransferLeaderResponse;
use openraft::storage::RaftStateMachine;
use serde::Serialize;
use tokio::net::TcpListener;
use tokio_util::codec::FramedRead;
use tokio_util::codec::FramedWrite;

use crate::append_reply::AppendReply;
use crate::append_stream;
use crate::write_trace;

/// The body limit of every RPC except a full snapshot, 16 MiB, as in the example.
const MAX_RPC_BODY_SIZE: usize = 16 * 1024 * 1024;

/// The body limit of a full snapshot, 256 MiB, as in the example.
const MAX_SNAPSHOT_BODY_SIZE: usize = 256 * 1024 * 1024;

pub(crate) struct Server<C, SM>
where
    C: RaftTypeConfig,
    SM: RaftStateMachine<C, SnapshotData = Cursor<Vec<u8>>>,
{
    raft: Arc<openraft::Raft<C, SM>>,
}

impl<C, SM> Server<C, SM>
where
    C: RaftTypeConfig,
    SM: RaftStateMachine<C, SnapshotData = Cursor<Vec<u8>>> + 'static,
{
    pub(crate) fn new(raft: openraft::Raft<C, SM>) -> Self {
        Self { raft: Arc::new(raft) }
    }

    pub(crate) async fn run(self, addr: impl Into<String>) -> std::io::Result<()> {
        let listener = TcpListener::bind(addr.into()).await?;
        self.run_listener(listener).await
    }

    async fn run_listener(self, listener: TcpListener) -> std::io::Result<()> {
        let server = Arc::new(self);
        loop {
            let (stream, _) = listener.accept().await?;
            // A streamed session writes many small replies; Nagle's algorithm would hold each one
            // back until the previous one is acknowledged.
            if let Err(e) = stream.set_nodelay(true) {
                log::warn!("TCP_NODELAY: {}", e);
            }
            let io = TokioIo::new(stream);
            let server = server.clone();

            tokio::spawn(async move {
                let service = service_fn(move |req: Request<Incoming>| handle(server.clone(), req));

                if let Err(e) = http1::Builder::new().serve_connection(io, service).with_upgrades().await {
                    log::warn!("HTTP connection error: {}", e);
                }
            });
        }
    }
}

/// The Raft RPC that a request asks for.
#[derive(Debug, Clone, Copy)]
enum Route {
    Append,
    Snapshot,
    TransferLeader,
    Vote,
    PreVote,
}

impl Route {
    /// Return the route of a POST to `path`, or `None` when no RPC is served at `path`.
    fn of(path: &str) -> Option<Self> {
        match path {
            "/append" => Some(Self::Append),
            "/snapshot" => Some(Self::Snapshot),
            "/transfer-leader" => Some(Self::TransferLeader),
            "/vote" => Some(Self::Vote),
            "/pre-vote" => Some(Self::PreVote),
            _ => None,
        }
    }

    /// The largest request body of this route, in bytes.
    fn max_body_size(self) -> usize {
        match self {
            Self::Snapshot => MAX_SNAPSHOT_BODY_SIZE,
            Self::Append | Self::TransferLeader | Self::Vote | Self::PreVote => MAX_RPC_BODY_SIZE,
        }
    }
}

/// Resolve the route of `req`, then read at most that route's body limit of its body.
async fn handle<C, SM, B>(server: Arc<Server<C, SM>>, mut req: Request<B>) -> Result<Response<Full<Bytes>>, Infallible>
where
    C: RaftTypeConfig,
    SM: RaftStateMachine<C, SnapshotData = Cursor<Vec<u8>>> + 'static,
    B: Body,
    B::Error: Into<Box<dyn Error + Send + Sync>>,
{
    if req.uri().path() == append_stream::PATH && req.method() == Method::POST {
        let upgrade = req.headers().get(header::UPGRADE).map(HeaderValue::as_bytes);
        if upgrade != Some(append_stream::PROTOCOL.as_bytes()) {
            let message = format!("{} needs `Upgrade: {}`", append_stream::PATH, append_stream::PROTOCOL);
            return Ok(error_response(StatusCode::BAD_REQUEST, message));
        }
        let upgrading = hyper::upgrade::on(&mut req);
        let raft = server.raft.clone();
        tokio::spawn(async move {
            match upgrading.await {
                Ok(upgraded) => serve_append_stream(raft, TokioIo::new(upgraded)).await,
                Err(e) => log::warn!("{} upgrade failed: {}", append_stream::PATH, e),
            }
        });
        let mut resp = Response::new(Full::new(Bytes::new()));
        *resp.status_mut() = StatusCode::SWITCHING_PROTOCOLS;
        resp.headers_mut().insert(header::CONNECTION, HeaderValue::from_static("upgrade"));
        resp.headers_mut().insert(header::UPGRADE, HeaderValue::from_static(append_stream::PROTOCOL));
        return Ok(resp);
    }

    let route = match Route::of(req.uri().path()) {
        Some(route) if req.method() == Method::POST => route,
        _ => return Ok(error_response(StatusCode::NOT_FOUND, "not found")),
    };

    let max_body_size = route.max_body_size();
    let body = match Limited::new(req.into_body(), max_body_size).collect().await {
        Ok(body) => body.to_bytes(),
        Err(e) if e.is::<LengthLimitError>() => {
            let message = format!("request body exceeds {max_body_size} bytes");
            return Ok(error_response(StatusCode::PAYLOAD_TOO_LARGE, message));
        }
        Err(e) => return Ok(error_response(StatusCode::BAD_REQUEST, e)),
    };

    let response = match handle_raft_rpc(server.raft.clone(), route, body).await {
        Ok(resp) | Err(resp) => resp,
    };

    Ok(response)
}

// Either branch is returned directly as a response; boxing only the error adds an allocation.
#[allow(clippy::result_large_err)]
async fn handle_raft_rpc<C, SM>(
    raft: Arc<openraft::Raft<C, SM>>,
    route: Route,
    body: Bytes,
) -> Result<Response<Full<Bytes>>, Response<Full<Bytes>>>
where
    C: RaftTypeConfig,
    SM: RaftStateMachine<C, SnapshotData = Cursor<Vec<u8>>>,
{
    match route {
        Route::Append => {
            let decoding = write_trace::now();
            let req: AppendEntriesRequest<C> = serde_json::from_slice(&body).map_err(bad_request)?;
            let entries = write_trace::indexes(&req.entries);
            if let Some((first, last)) = entries {
                write_trace::span("request_decode", first, last, None, decoding);
            }

            let result = raft.append_entries(req).await;

            let encoding = entries.and(write_trace::now());
            let response = json_response(&result.map(AppendReply::from));
            if let Some((first, last)) = entries {
                write_trace::span("response_encode", first, last, None, encoding);
            }
            Ok(response)
        }
        Route::Snapshot => {
            let (vote, meta, data) = serde_json::from_slice(&body).map_err(bad_request)?;
            let snapshot = Snapshot {
                meta,
                snapshot: Cursor::new(data),
            };
            let res: Result<SnapshotResponse<C>, RaftError<C>> =
                raft.install_full_snapshot(vote, snapshot).await.map_err(RaftError::Fatal);

            Ok(json_response(&res))
        }
        Route::TransferLeader => {
            let req = serde_json::from_slice(&body).map_err(bad_request)?;
            let res: Result<TransferLeaderResponse<C>, RaftError<C>> =
                raft.handle_transfer_leader(req).await.map_err(RaftError::Fatal);

            Ok(json_response(&res))
        }
        Route::Vote => {
            let req = serde_json::from_slice(&body).map_err(bad_request)?;

            Ok(json_response(&raft.vote(req).await))
        }
        Route::PreVote => {
            let req = serde_json::from_slice(&body).map_err(bad_request)?;

            Ok(json_response(&raft.pre_vote(req).await))
        }
    }
}

fn json_response<T>(value: &T) -> Response<Full<Bytes>>
where T: Serialize {
    match serde_json::to_vec(value) {
        Ok(body) => response(StatusCode::OK, "application/json", Bytes::from(body)),
        Err(e) => internal_server_error(e),
    }
}

/// Serve the streamed AppendEntries sessions of one connection on `io`, see [`append_stream`]: pass
/// each request to `Raft::stream_append()` and write its answers in order, until the leader closes
/// the connection, or `Raft::stream_append()` ends at a rejected request or an error.
async fn serve_append_stream<C, SM, IO>(raft: Arc<openraft::Raft<C, SM>>, io: IO)
where
    C: RaftTypeConfig,
    SM: RaftStateMachine<C>,
    IO: tokio::io::AsyncRead + tokio::io::AsyncWrite + Send + 'static,
{
    let (read, write) = tokio::io::split(io);
    let mut answers_out = FramedWrite::new(write, append_stream::codec());

    // The entries of each request read, oldest first, until its answer is written, so that the
    // answer's encoding is recorded under the request's indexes.
    let received = Arc::new(StdMutex::new(VecDeque::new()));
    let decoded = received.clone();
    let frames = FramedRead::new(read, append_stream::codec());
    let requests = futures::stream::unfold((frames, decoded), |(mut frames, decoded)| async move {
        let frame = match frames.next().await? {
            Ok(frame) => frame,
            Err(e) => {
                log::warn!("{} read error: {}", append_stream::PATH, e);
                return None;
            }
        };
        let decoding = write_trace::now();
        let request: AppendEntriesRequest<C> = match serde_json::from_slice(&frame) {
            Ok(request) => request,
            Err(e) => {
                log::warn!("{} bad request: {}", append_stream::PATH, e);
                return None;
            }
        };
        let entries = write_trace::indexes(&request.entries);
        if let Some((first, last)) = entries {
            write_trace::span("request_decode", first, last, None, decoding);
        }
        decoded.lock().unwrap().push_back(entries);
        Some((request, (frames, decoded)))
    });

    let answers = raft.stream_append(requests);
    tokio::pin!(answers);
    while let Some(answer) = answers.next().await {
        let entries = received.lock().unwrap().pop_front().flatten();
        let encoding = entries.and(write_trace::now());
        let answer: Result<AppendReply<C>, RaftError<C>> = answer.map(AppendReply::from).map_err(RaftError::Fatal);
        let body = match serde_json::to_vec(&answer) {
            Ok(body) => body,
            Err(e) => {
                log::warn!("{} cannot encode an answer: {}", append_stream::PATH, e);
                return;
            }
        };
        if let Some((first, last)) = entries {
            write_trace::span("response_encode", first, last, None, encoding);
        }
        if let Err(e) = answers_out.send(Bytes::from(body)).await {
            log::warn!("{} write error: {}", append_stream::PATH, e);
            return;
        }
    }
    SinkExt::<Bytes>::close(&mut answers_out).await.ok();
}

fn bad_request(e: impl Display) -> Response<Full<Bytes>> {
    error_response(StatusCode::BAD_REQUEST, e)
}

fn internal_server_error(e: impl Display) -> Response<Full<Bytes>> {
    error_response(StatusCode::INTERNAL_SERVER_ERROR, e)
}

fn error_response(status: StatusCode, message: impl Display) -> Response<Full<Bytes>> {
    response(status, "text/plain; charset=utf-8", Bytes::from(message.to_string()))
}

fn response(status: StatusCode, content_type: &'static str, body: Bytes) -> Response<Full<Bytes>> {
    let mut resp = Response::new(Full::from(body));
    *resp.status_mut() = status;
    resp.headers_mut().insert(header::CONTENT_TYPE, HeaderValue::from_static(content_type));
    resp
}

#[cfg(test)]
mod tests {
    use std::io;
    use std::time::Duration;

    use log_mem::LogStore;
    use openraft::Config;
    use openraft::NodeInfo;
    use openraft::network::RPCOption;
    use openraft::network::RaftNetworkFactory;
    use openraft::network::v2::RaftNetworkV2;
    use openraft::testing::blank_ent;
    use openraft::testing::log_id;
    use raft_kv_log_wal_sm_mem::StateMachineStore;
    use raft_kv_log_wal_sm_mem::TypeConfig;

    use super::*;
    use crate::rpc_client::NetworkFactory;

    /// Node 1, not initialized, which neither elects itself nor sends heartbeats.
    async fn follower() -> io::Result<openraft::Raft<TypeConfig, StateMachineStore>> {
        let config = Config {
            enable_tick: false,
            enable_heartbeat: false,
            enable_elect: false,
            ..Default::default()
        };
        let config = Arc::new(config.validate().map_err(io::Error::other)?);
        let log = LogStore::<TypeConfig>::default();
        let raft = openraft::Raft::new(1, config, NetworkFactory::new()?, log, StateMachineStore::default());
        raft.await.map_err(io::Error::other)
    }

    #[tokio::test]
    async fn an_append_records_its_json_coding_on_both_sides() -> io::Result<()> {
        write_trace::enable(write_trace::DEFAULT_WRITES);
        let listener = TcpListener::bind("127.0.0.1:0").await?;
        let node = NodeInfo {
            raft_addr: listener.local_addr()?.to_string(),
            data: String::new(),
        };
        let raft = follower().await?;
        let serving = tokio::spawn(Server::new(raft.clone()).run_listener(listener));

        tracing::info!("send node 1 the leader's first entry, at index 0, through the benchmark's client");
        {
            let mut client = RaftNetworkFactory::<TypeConfig>::new_client(&mut NetworkFactory::new()?, 1, &node).await;
            let request = AppendEntriesRequest {
                vote: openraft::impls::Vote::new_committed(1, 2),
                prev_log_id: None,
                entries: vec![blank_ent::<TypeConfig>(1, 2, 0)],
                leader_commit: None,
            };
            let option = RPCOption::new(Duration::from_secs(5));
            let reply = client.append_entries(request, option).await.map_err(io::Error::other)?;
            assert_eq!(Ok(Some(log_id::<TypeConfig>(1, 2, 0))), reply);
        }

        tracing::info!("the client and the server each stamped the JSON coding of index 0, in order");
        {
            let report = write_trace::report();
            let steps = report["steps"].as_array().unwrap();
            let step = |name: &str| {
                let found = steps.iter().find(|step| step["step"] == name && step["first"] == 0 && step["last"] == 0);
                found.unwrap_or_else(|| panic!("no {name} step for index 0")).clone()
            };
            let order = ["request_encode", "request_decode", "response_encode", "response_decode"].map(step);
            for (earlier, later) in order.iter().zip(&order[1..]) {
                assert!(
                    earlier["end_ns"].as_u64() <= later["start_ns"].as_u64(),
                    "{earlier} ends after {later}"
                );
            }
            let peers = order.map(|step| step.get("peer").cloned());
            let to_node_1 = Some(serde_json::json!("1"));
            assert_eq!(
                [to_node_1.clone(), None, None, to_node_1],
                peers,
                "the client names its target"
            );
        }

        raft.shutdown().await.map_err(io::Error::other)?;
        serving.abort();
        Ok(())
    }

    #[tokio::test]
    async fn an_unknown_route_is_not_found() -> io::Result<()> {
        let server = Arc::new(Server::new(follower().await?));
        for request in [Request::post("/no-such-rpc"), Request::get("/vote")] {
            let request = request.body(Full::new(Bytes::new())).map_err(io::Error::other)?;
            let Ok(response) = handle(server.clone(), request).await;
            assert_eq!(StatusCode::NOT_FOUND, response.status());
        }
        server.raft.shutdown().await.map_err(io::Error::other)?;
        Ok(())
    }

    /// A request of the leader at vote (1, 2) whose entries are `first..=last`, after `first - 1`.
    fn request_of(first: u64, last: u64) -> AppendEntriesRequest<TypeConfig> {
        AppendEntriesRequest {
            vote: openraft::impls::Vote::new_committed(1, 2),
            prev_log_id: first.checked_sub(1).map(|prev| log_id::<TypeConfig>(1, 2, prev)),
            entries: (first..=last).map(|index| blank_ent::<TypeConfig>(1, 2, index)).collect(),
            leader_commit: None,
        }
    }

    #[tokio::test]
    async fn a_stream_answers_each_request_in_order_and_records_its_coding() -> io::Result<()> {
        write_trace::enable(write_trace::DEFAULT_WRITES);
        let listener = TcpListener::bind("127.0.0.1:0").await?;
        let node = NodeInfo {
            raft_addr: listener.local_addr()?.to_string(),
            data: String::new(),
        };
        let raft = follower().await?;
        let serving = tokio::spawn(Server::new(raft.clone()).run_listener(listener));

        tracing::info!("stream entries 0 to 3 in three requests to node 1, and end the requests");
        {
            // No request holds index 0 alone, which the unary test above looks for.
            let input = futures::stream::iter([request_of(0, 1), request_of(2, 2), request_of(3, 3)]);
            let mut client = RaftNetworkFactory::<TypeConfig>::new_client(&mut NetworkFactory::new()?, 1, &node).await;
            let option = RPCOption::new(Duration::from_secs(5));
            let replies = client.stream_append(input, option).await.map_err(io::Error::other)?;
            let replies: Vec<_> = replies.map(|reply| reply.map_err(|e| e.to_string())).collect().await;

            let accepted = |index| Ok(Ok(Some(log_id::<TypeConfig>(1, 2, index))));
            assert_eq!(
                vec![accepted(1), accepted(2), accepted(3)],
                replies,
                "one answer per request, in order, then the end"
            );
        }

        tracing::info!("both sides stamped the JSON coding of the request for index 3, in order");
        {
            let report = write_trace::report();
            let steps = report["steps"].as_array().unwrap();
            let step = |name: &str| {
                let found = steps.iter().find(|step| step["step"] == name && step["first"] == 3 && step["last"] == 3);
                found.unwrap_or_else(|| panic!("no {name} step for index 3")).clone()
            };
            let order = ["request_encode", "request_decode", "response_encode", "response_decode"].map(step);
            for (earlier, later) in order.iter().zip(&order[1..]) {
                assert!(
                    earlier["end_ns"].as_u64() <= later["start_ns"].as_u64(),
                    "{earlier} ends after {later}"
                );
            }
        }

        raft.shutdown().await.map_err(io::Error::other)?;
        serving.abort();
        Ok(())
    }

    #[tokio::test]
    async fn a_stream_needs_its_upgrade_header() -> io::Result<()> {
        let server = Arc::new(Server::new(follower().await?));
        let request = Request::post(append_stream::PATH).body(Full::new(Bytes::new())).map_err(io::Error::other)?;
        let Ok(response) = handle(server.clone(), request).await;
        assert_eq!(StatusCode::BAD_REQUEST, response.status());
        server.raft.shutdown().await.map_err(io::Error::other)?;
        Ok(())
    }
}
