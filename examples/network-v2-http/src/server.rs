use std::convert::Infallible;
use std::error::Error;
use std::fmt::Display;
use std::io::Cursor;
use std::sync::Arc;

use bytes::Bytes;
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
use openraft::NodeInfo;
use openraft::RaftTypeConfig;
use openraft::Snapshot;
use openraft::errors::RaftError;
use openraft::macros::since;
use openraft::raft::SnapshotResponse;
use openraft::raft::TransferLeaderResponse;
use openraft::storage::RaftStateMachine;
use serde::Serialize;
use tokio::net::TcpListener;

use crate::AppendReply;

/// The body limit of every RPC except a full snapshot, 16 MiB.
const DEFAULT_MAX_RPC_BODY_SIZE: usize = 16 * 1024 * 1024;

/// The body limit of a full snapshot, 256 MiB.
///
/// The JSON body encodes each snapshot byte as a decimal number and a comma, so it holds a
/// snapshot of at least 64 MiB.
const DEFAULT_MAX_SNAPSHOT_BODY_SIZE: usize = 256 * 1024 * 1024;

pub struct Server<C, SM>
where
    C: RaftTypeConfig<Node = NodeInfo>,
    SM: RaftStateMachine<C, SnapshotData = Cursor<Vec<u8>>>,
{
    raft: Arc<openraft::Raft<C, SM>>,
    max_rpc_body_size: usize,
    max_snapshot_body_size: usize,
}

impl<C, SM> Server<C, SM>
where
    C: RaftTypeConfig<Node = NodeInfo>,
    SM: RaftStateMachine<C, SnapshotData = Cursor<Vec<u8>>> + 'static,
{
    pub fn new(raft: openraft::Raft<C, SM>) -> Self {
        Self {
            raft: Arc::new(raft),
            max_rpc_body_size: DEFAULT_MAX_RPC_BODY_SIZE,
            max_snapshot_body_size: DEFAULT_MAX_SNAPSHOT_BODY_SIZE,
        }
    }

    /// Set the largest request body, in bytes, of every RPC except a full snapshot: append,
    /// vote, pre-vote and transfer-leader. The default is 16 MiB.
    ///
    /// The server stops reading a body as soon as it grows past `bytes`, and answers
    /// `413 Payload Too Large` without calling Raft. An append must hold the entries that the
    /// leader sends in one RPC, at most [`Config::max_payload_entries`] of them, encoded as JSON.
    ///
    /// [`Config::max_payload_entries`]: openraft::Config::max_payload_entries
    #[since(version = "0.10.3")]
    pub fn max_rpc_body_size(mut self, bytes: usize) -> Self {
        self.max_rpc_body_size = bytes;
        self
    }

    /// Set the largest request body, in bytes, of a full snapshot. The default is 256 MiB.
    ///
    /// The server stops reading a body as soon as it grows past `bytes`, and answers
    /// `413 Payload Too Large` without calling Raft. The JSON body encodes each snapshot byte as a
    /// decimal number and a comma, up to 4 bytes, so `bytes` must be about 4 times the size of the
    /// largest snapshot.
    #[since(version = "0.10.3")]
    pub fn max_snapshot_body_size(mut self, bytes: usize) -> Self {
        self.max_snapshot_body_size = bytes;
        self
    }

    #[since(
        version = "0.10.3",
        change = "answer 413 to a request body over its limit, and 404 to an unknown route before reading its body"
    )]
    pub async fn run(self, addr: impl Into<String>) -> std::io::Result<()> {
        let addr = addr.into();
        let listener = TcpListener::bind(&addr).await?;
        let server = Arc::new(self);

        loop {
            let (stream, _) = listener.accept().await?;
            let io = TokioIo::new(stream);
            let server = server.clone();

            tokio::spawn(async move {
                let service = service_fn(move |req: Request<Incoming>| handle(server.clone(), req));

                if let Err(e) = http1::Builder::new().serve_connection(io, service).await {
                    log::warn!("HTTP connection error: {}", e);
                }
            });
        }
    }

    /// Return the body limit of `route`.
    fn max_body_size(&self, route: Route) -> usize {
        match route {
            Route::Snapshot => self.max_snapshot_body_size,
            Route::Append | Route::TransferLeader | Route::Vote | Route::PreVote => self.max_rpc_body_size,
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
}

/// Resolve the route of `req`, then read at most that route's body limit of its body.
async fn handle<C, SM, B>(server: Arc<Server<C, SM>>, req: Request<B>) -> Result<Response<Full<Bytes>>, Infallible>
where
    C: RaftTypeConfig<Node = NodeInfo>,
    SM: RaftStateMachine<C, SnapshotData = Cursor<Vec<u8>>> + 'static,
    B: Body,
    B::Error: Into<Box<dyn Error + Send + Sync>>,
{
    let route = match Route::of(req.uri().path()) {
        Some(route) if req.method() == Method::POST => route,
        _ => return Ok(error_response(StatusCode::NOT_FOUND, "not found")),
    };

    let max_body_size = server.max_body_size(route);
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
    C: RaftTypeConfig<Node = NodeInfo>,
    SM: RaftStateMachine<C, SnapshotData = Cursor<Vec<u8>>>,
{
    match route {
        Route::Append => {
            let req = serde_json::from_slice(&body).map_err(bad_request)?;

            let result = raft.append_entries(req).await;
            Ok(json_response(&result.map(AppendReply::from)))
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

fn json_response<T: Serialize>(value: &T) -> Response<Full<Bytes>> {
    match serde_json::to_vec(value) {
        Ok(body) => response(StatusCode::OK, "application/json", Bytes::from(body)),
        Err(e) => internal_server_error(e),
    }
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
    use std::collections::BTreeSet;
    use std::io;
    use std::pin::Pin;
    use std::task::Context;
    use std::task::Poll;

    use hyper::body::Frame;
    use log_mem::LogStore;
    use openraft::Config;
    use openraft::Membership;
    use openraft::Raft;
    use openraft::StoredMembership;
    use openraft::Vote;
    use openraft::async_runtime::WatchReceiver;
    use openraft::impls::leader_id_adv::LeaderId;
    use openraft::raft::VoteRequest;
    use openraft::raft::VoteResponse;
    use openraft::type_config::alias::LogIdOf;
    use openraft::type_config::alias::SnapshotMetaOf;
    use openraft::vote::RaftLeaderId;
    use sm_mem::StateMachineData;
    use sm_mem::StateMachineStore;
    use types_kv::VersionedValue;

    use super::*;
    use crate::NetworkFactory;

    openraft::declare_raft_types!(
        TypeConfig:
            D = types_kv::Request,
            R = types_kv::Response,
            Node = NodeInfo,
    );

    type TestServer = Server<TypeConfig, StateMachineStore<TypeConfig>>;

    const MAX_RPC: usize = 256;
    const MAX_SNAPSHOT: usize = 4096;

    /// Serve node 1 with the test body limits, and return the server and node 1's state machine.
    ///
    /// Node 1 is not initialized, and neither elects itself nor sends heartbeats.
    async fn new_server() -> (Arc<TestServer>, StateMachineStore<TypeConfig>) {
        let config = Config {
            enable_tick: false,
            enable_heartbeat: false,
            enable_elect: false,
            ..Default::default()
        };
        let sm = StateMachineStore::default();
        let raft = Raft::new(
            1,
            Arc::new(config.validate().unwrap()),
            NetworkFactory::new(),
            LogStore::default(),
            sm.clone(),
        )
        .await
        .unwrap();
        let server = Server::new(raft).max_rpc_body_size(MAX_RPC).max_snapshot_body_size(MAX_SNAPSHOT);
        (Arc::new(server), sm)
    }

    /// POST `body` to `path`, and return the response status and body.
    async fn post<B>(server: &Arc<TestServer>, path: &str, body: B) -> (StatusCode, Bytes)
    where
        B: Body,
        B::Error: Into<Box<dyn Error + Send + Sync>>,
    {
        let request = Request::post(path).body(body).unwrap();
        let response = handle(server.clone(), request).await.unwrap();
        let status = response.status();
        let body = response.into_body().collect().await.unwrap().to_bytes();
        (status, body)
    }

    /// The JSON of `value`, padded with trailing whitespace to `len` bytes.
    fn json_of_len<T>(value: &T, len: usize) -> Full<Bytes>
    where T: Serialize {
        let mut json = serde_json::to_vec(value).unwrap();
        assert!(
            json.len() <= len,
            "the JSON takes {} bytes, more than {len}",
            json.len()
        );
        json.resize(len, b' ');
        Full::new(Bytes::from(json))
    }

    /// A body that fails when it is read.
    struct Unreadable;

    impl Body for Unreadable {
        type Data = Bytes;
        type Error = io::Error;

        fn poll_frame(self: Pin<&mut Self>, _cx: &mut Context<'_>) -> Poll<Option<Result<Frame<Bytes>, io::Error>>> {
            Poll::Ready(Some(Err(io::Error::other("the body was read"))))
        }
    }

    #[tokio::test]
    async fn unknown_route_is_not_found_before_its_body_is_read() {
        let (server, _sm) = new_server().await;

        let (status, _) = post(&server, "/vote", Unreadable).await;
        assert_eq!(StatusCode::BAD_REQUEST, status, "a known route reads the body");

        let (status, _) = post(&server, "/no-such-rpc", Unreadable).await;
        assert_eq!(StatusCode::NOT_FOUND, status);

        let request = Request::get("/vote").body(Unreadable).unwrap();
        let response = handle(server.clone(), request).await.unwrap();
        assert_eq!(StatusCode::NOT_FOUND, response.status());
    }

    #[tokio::test]
    async fn ordinary_rpcs_share_the_rpc_limit() {
        let (server, _sm) = new_server().await;

        for path in ["/append", "/transfer-leader", "/vote", "/pre-vote"] {
            let (status, _) = post(&server, path, json_of_len(&(), MAX_RPC + 1)).await;
            assert_eq!(StatusCode::PAYLOAD_TOO_LARGE, status, "{path} over the RPC limit");

            let (status, _) = post(&server, path, json_of_len(&(), MAX_RPC)).await;
            assert_eq!(
                StatusCode::BAD_REQUEST,
                status,
                "{path} decodes a body at the RPC limit"
            );
        }

        let (status, _) = post(&server, "/snapshot", json_of_len(&(), MAX_RPC + 1)).await;
        assert_eq!(
            StatusCode::BAD_REQUEST,
            status,
            "the RPC limit does not apply to a snapshot"
        );
    }

    #[tokio::test]
    async fn vote_within_the_rpc_limit_reaches_raft() {
        let (server, _sm) = new_server().await;
        let vote_before = server.raft.metrics().borrow_watched().vote;
        let vote = Vote::new(1, 2);
        let request = VoteRequest::<TypeConfig>::new(vote, None);

        let (status, body) = post(&server, "/vote", json_of_len(&request, MAX_RPC + 1)).await;
        assert_eq!(StatusCode::PAYLOAD_TOO_LARGE, status);
        assert_eq!(
            format!("request body exceeds {MAX_RPC} bytes").as_bytes(),
            body.as_ref()
        );
        let vote_after = server.raft.metrics().borrow_watched().vote;
        assert_eq!(vote_before, vote_after, "Raft did not handle the vote");

        let (status, body) = post(&server, "/vote", json_of_len(&request, MAX_RPC)).await;
        assert_eq!(StatusCode::OK, status);
        let response: Result<VoteResponse<TypeConfig>, RaftError<TypeConfig>> = serde_json::from_slice(&body).unwrap();
        assert_eq!(Ok(VoteResponse::new(vote, None, true)), response);
    }

    #[tokio::test]
    async fn snapshot_within_the_snapshot_limit_is_installed() {
        let (server, sm) = new_server().await;

        let value = VersionedValue {
            value: "v".to_string(),
            version: 3,
        };
        let mut data = StateMachineData::default();
        data.data.insert("k".to_string(), value.clone());

        let log_id = LogIdOf::<TypeConfig>::new(LeaderId::new(1, 2), 3);
        let membership = Membership::<u64, NodeInfo>::new_with_defaults(vec![BTreeSet::from([1, 2])], []);
        let meta = SnapshotMetaOf::<TypeConfig> {
            last_log_id: Some(log_id),
            last_membership: StoredMembership::new(Some(log_id), membership),
            last_timestamp: Default::default(),
        };
        let vote = Vote::new_committed(1, 2);
        let request = (vote, meta, serde_json::to_vec(&data).unwrap());
        let len = serde_json::to_vec(&request).unwrap().len();
        assert!(len > MAX_RPC, "the snapshot body of {len} bytes exceeds the RPC limit");

        let (status, _) = post(&server, "/snapshot", json_of_len(&request, MAX_SNAPSHOT + 1)).await;
        assert_eq!(StatusCode::PAYLOAD_TOO_LARGE, status);
        assert_eq!(None, sm.get("k").await, "Raft did not install the snapshot");

        let (status, body) = post(&server, "/snapshot", json_of_len(&request, MAX_SNAPSHOT)).await;
        assert_eq!(StatusCode::OK, status);
        let response: Result<SnapshotResponse<TypeConfig>, RaftError<TypeConfig>> =
            serde_json::from_slice(&body).unwrap();
        assert_eq!(Ok(SnapshotResponse::new(vote)), response);
        assert_eq!(Some(value), sm.get("k").await);
    }
}
