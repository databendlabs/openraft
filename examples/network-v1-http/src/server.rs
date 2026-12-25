use std::convert::Infallible;
use std::error::Error;
use std::fmt::Display;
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
use openraft::RaftTypeConfig;
use openraft::errors::RaftError;
use openraft::errors::decompose::DecomposeResult;
use openraft::macros::since;
use openraft::storage::RaftStateMachine;
use openraft::type_config::alias::SnapshotDataOf;
use openraft_legacy::prelude::AppendEntriesResponse;
use openraft_legacy::prelude::ChunkedSnapshotReceiver;
use openraft_legacy::prelude::SnapshotReceiverFactory;
use serde::Serialize;
use serde::de::DeserializeOwned;
use tokio::io::AsyncSeek;
use tokio::io::AsyncWrite;
use tokio::net::TcpListener;

/// The request body limit of a new [`Server`], 4 MiB.
const DEFAULT_MAX_BODY_SIZE: usize = 4 * 1024 * 1024;

/// The most JSON bytes that one byte of snapshot chunk data takes: JSON encodes the chunk as an
/// array of decimal numbers, and `255,` is the longest element.
const JSON_BYTES_PER_CHUNK_BYTE: usize = 4;

/// The inbound half of the V1 network: serves the three RPCs a peer's
/// [`Network`](crate::Network) sends.
pub struct Server<C, SM>
where
    C: RaftTypeConfig,
    SM: RaftStateMachine<C>,
{
    raft: Arc<openraft::Raft<C, SM>>,
    max_body_size: usize,
}

impl<C, SM> Server<C, SM>
where
    C: RaftTypeConfig,
    SM: SnapshotReceiverFactory<C, SnapshotReceiver = SnapshotDataOf<C, SM>> + 'static,
    // The chunked V1 protocol assembles a snapshot chunk by chunk, so the receiving end
    // needs a file-like snapshot to seek in and write to.
    SnapshotDataOf<C, SM>: AsyncWrite + AsyncSeek + Unpin,
{
    pub fn new(raft: openraft::Raft<C, SM>) -> Self {
        Self {
            raft: Arc::new(raft),
            max_body_size: DEFAULT_MAX_BODY_SIZE,
        }
    }

    /// Set the largest request body, in bytes, that `/append` and `/vote` accept. The default is
    /// 4 MiB.
    ///
    /// A `/snapshot` body may be larger by the JSON of one snapshot chunk: 4 bytes for each byte of
    /// this node's [`Config::snapshot_max_chunk_size`]. The leader must send no larger chunks, so
    /// give every node the same chunk size.
    ///
    /// The server stops reading a body as soon as it grows past its limit, and answers
    /// `413 Payload Too Large` without calling Raft. The leader resends a rejected append request
    /// without shrinking it, so replication to this node stalls until the limit grows: set `bytes`
    /// above the largest request of [`Config::max_payload_entries`] entries that the application
    /// writes.
    ///
    /// [`Config::snapshot_max_chunk_size`]: openraft::Config::snapshot_max_chunk_size
    /// [`Config::max_payload_entries`]: openraft::Config::max_payload_entries
    #[since(version = "0.10.3")]
    pub fn max_body_size(mut self, bytes: usize) -> Self {
        self.max_body_size = bytes;
        self
    }

    #[since(
        version = "0.10.3",
        change = "answer 413 to a request body larger than its limit; see `max_body_size()`"
    )]
    pub async fn run(self, addr: impl Into<String>) -> std::io::Result<()> {
        let addr = addr.into();
        let listener = TcpListener::bind(&addr).await?;

        loop {
            let (stream, _) = listener.accept().await?;
            let io = TokioIo::new(stream);
            let raft = self.raft.clone();
            let max_body_size = self.max_body_size;

            tokio::spawn(async move {
                let service = service_fn(move |req| handle(raft.clone(), max_body_size, req));

                if let Err(e) = http1::Builder::new().serve_connection(io, service).await {
                    log::warn!("HTTP connection error: {}", e);
                }
            });
        }
    }
}

async fn handle<C, SM>(
    raft: Arc<openraft::Raft<C, SM>>,
    max_body_size: usize,
    req: Request<Incoming>,
) -> Result<Response<Full<Bytes>>, Infallible>
where
    C: RaftTypeConfig,
    SM: SnapshotReceiverFactory<C, SnapshotReceiver = SnapshotDataOf<C, SM>> + 'static,
    SnapshotDataOf<C, SM>: AsyncWrite + AsyncSeek + Unpin,
{
    if req.method() != Method::POST {
        return Ok(error_response(StatusCode::NOT_FOUND, "not found"));
    }

    let path = req.uri().path().to_string();

    let response = match handle_raft_rpc(raft, max_body_size, path.as_str(), req.into_body()).await {
        Ok(resp) | Err(resp) => resp,
    };

    Ok(response)
}

/// Serve the RPC at `path`, reading `body` only after the path names an RPC, and only up to the
/// limit of that RPC.
// Either branch is returned directly as a response; boxing only the error adds an allocation.
#[allow(clippy::result_large_err)]
async fn handle_raft_rpc<C, SM, B>(
    raft: Arc<openraft::Raft<C, SM>>,
    max_body_size: usize,
    path: &str,
    body: B,
) -> Result<Response<Full<Bytes>>, Response<Full<Bytes>>>
where
    C: RaftTypeConfig,
    SM: SnapshotReceiverFactory<C, SnapshotReceiver = SnapshotDataOf<C, SM>>,
    SnapshotDataOf<C, SM>: AsyncWrite + AsyncSeek + Unpin,
    B: Body,
    B::Error: Into<Box<dyn Error + Send + Sync>>,
{
    match path {
        "/append" => {
            let req = read_json(body, max_body_size).await?;

            let result = raft.append_entries(req).await.map(AppendEntriesResponse::from);
            Ok(rpc_response("append_entries", result))
        }
        "/snapshot" => {
            let limit = snapshot_body_limit(max_body_size, raft.config().snapshot_max_chunk_size);
            let req = read_json(body, limit).await?;

            Ok(rpc_response("install_snapshot", raft.install_snapshot(req).await))
        }
        "/vote" => {
            let req = read_json(body, max_body_size).await?;

            Ok(rpc_response("vote", raft.vote(req).await))
        }
        _ => Err(error_response(StatusCode::NOT_FOUND, "not found")),
    }
}

/// The body limit of `/snapshot`: `max_body_size` for the request's other fields, and room for the
/// JSON of a chunk of `snapshot_max_chunk_size` bytes.
fn snapshot_body_limit(max_body_size: usize, snapshot_max_chunk_size: u64) -> usize {
    let chunk_size = usize::try_from(snapshot_max_chunk_size).unwrap_or(usize::MAX);
    max_body_size.saturating_add(chunk_size.saturating_mul(JSON_BYTES_PER_CHUNK_BYTE))
}

/// Decode a JSON request from `body`, reading at most `limit` bytes of it.
///
/// The read stops as soon as the body grows past `limit`, and the request is answered with
/// `413 Payload Too Large`. A body that fails to arrive, or holds no valid request, is answered
/// with `400 Bad Request`.
// The error is returned directly as a response; boxing it adds an allocation.
#[allow(clippy::result_large_err)]
async fn read_json<T, B>(body: B, limit: usize) -> Result<T, Response<Full<Bytes>>>
where
    T: DeserializeOwned,
    B: Body,
    B::Error: Into<Box<dyn Error + Send + Sync>>,
{
    let bytes = match Limited::new(body, limit).collect().await {
        Ok(collected) => collected.to_bytes(),
        Err(e) if e.is::<LengthLimitError>() => {
            let message = format!("request body exceeds the limit of {limit} bytes");
            return Err(error_response(StatusCode::PAYLOAD_TOO_LARGE, message));
        }
        Err(e) => return Err(bad_request(e)),
    };

    serde_json::from_slice(&bytes).map_err(bad_request)
}

/// Answers the Raft operation `op` with the serialized `Result<R, E>` that `Network` decodes,
/// after splitting the API error `E` out of `RaftError`.
///
/// A fatal error means the Raft node has stopped and has no result to send. It is logged with `op`
/// and answered with HTTP 500, whose plain-text body `Network` reports as a network error.
fn rpc_response<C, R, E>(op: &str, result: Result<R, RaftError<C, E>>) -> Response<Full<Bytes>>
where
    C: RaftTypeConfig,
    R: Serialize,
    E: Serialize,
{
    match result.decompose() {
        Ok(res) => json_response(&res),
        Err(fatal) => {
            log::error!("{}: Raft returned a fatal error: {}", op, fatal);
            internal_server_error(fatal)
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
    use openraft::StoredMembership;
    use openraft::errors::Fatal;
    use openraft::impls::Vote;
    use openraft_legacy::prelude::InstallSnapshotError;
    use openraft_legacy::prelude::InstallSnapshotRequest;
    use openraft_legacy::prelude::InstallSnapshotResponse;
    use openraft_legacy::prelude::SnapshotMeta;
    use openraft_legacy::prelude::SnapshotMismatch;

    use super::*;

    openraft::declare_raft_types!(TestConfig);

    /// The `/append` and `/vote` body limit of the tests.
    const MAX_BODY_SIZE: usize = 256;

    /// The envelope `Network` decodes from an `install_snapshot` reply.
    type SnapshotEnvelope = Result<InstallSnapshotResponse<TestConfig>, InstallSnapshotError>;

    /// Map `result` as the `/snapshot` route does, and return the response status, content type,
    /// and body.
    async fn snapshot_reply(
        result: Result<InstallSnapshotResponse<TestConfig>, RaftError<TestConfig, InstallSnapshotError>>,
    ) -> (StatusCode, HeaderValue, Bytes) {
        let response = rpc_response("install_snapshot", result);
        let status = response.status();
        let content_type = response.headers()[header::CONTENT_TYPE].clone();
        let body = response.into_body().collect().await.unwrap().to_bytes();
        (status, content_type, body)
    }

    #[tokio::test]
    async fn reply_is_sent_as_ok_envelope() {
        let reply = InstallSnapshotResponse { vote: Vote::new(3, 1) };

        let (status, content_type, body) = snapshot_reply(Ok(reply)).await;

        assert_eq!(StatusCode::OK, status);
        assert_eq!("application/json", content_type);
        let envelope: SnapshotEnvelope = serde_json::from_slice(&body).unwrap();
        assert_eq!(Ok(InstallSnapshotResponse { vote: Vote::new(3, 1) }), envelope);
    }

    #[tokio::test]
    async fn api_error_is_sent_as_err_envelope() {
        let mismatch = SnapshotMismatch {
            expect: ("s1", 0).into(),
            got: ("s1", 10).into(),
        };
        let result = Err(RaftError::APIError(InstallSnapshotError::from(mismatch.clone())));

        let (status, content_type, body) = snapshot_reply(result).await;

        assert_eq!(StatusCode::OK, status);
        assert_eq!("application/json", content_type);
        let envelope: SnapshotEnvelope = serde_json::from_slice(&body).unwrap();
        assert_eq!(Err(InstallSnapshotError::SnapshotMismatch(mismatch)), envelope);
    }

    #[tokio::test]
    async fn fatal_error_is_sent_as_internal_server_error() {
        let (status, content_type, body) = snapshot_reply(Err(RaftError::Fatal(Fatal::Stopped))).await;

        assert_eq!(StatusCode::INTERNAL_SERVER_ERROR, status);
        assert_eq!("text/plain; charset=utf-8", content_type);
        assert_eq!("raft stopped", body);
    }

    /// The JSON string `"abc"`, padded with trailing whitespace to `len` bytes.
    fn padded_abc(len: usize) -> Full<Bytes> {
        Full::new(Bytes::from(format!("{:<len$}", "\"abc\"")))
    }

    #[tokio::test]
    async fn body_at_the_limit_is_decoded() {
        let req: String = read_json(padded_abc(MAX_BODY_SIZE), MAX_BODY_SIZE).await.unwrap();

        assert_eq!("abc", req);
    }

    #[tokio::test]
    async fn body_over_the_limit_is_payload_too_large() {
        let response = read_json::<String, _>(padded_abc(MAX_BODY_SIZE + 1), MAX_BODY_SIZE).await.unwrap_err();

        assert_eq!(StatusCode::PAYLOAD_TOO_LARGE, response.status());
        let body = response.into_body().collect().await.unwrap().to_bytes();
        assert_eq!("request body exceeds the limit of 256 bytes", body);
    }

    #[tokio::test]
    async fn malformed_body_within_the_limit_is_a_bad_request() {
        let body = Full::new(Bytes::from_static(b"{"));

        let response = read_json::<String, _>(body, MAX_BODY_SIZE).await.unwrap_err();

        assert_eq!(StatusCode::BAD_REQUEST, response.status());
    }

    #[test]
    fn snapshot_limit_adds_the_json_of_one_chunk() {
        assert_eq!(MAX_BODY_SIZE + 4 * 64, snapshot_body_limit(MAX_BODY_SIZE, 64));
        assert_eq!(usize::MAX, snapshot_body_limit(MAX_BODY_SIZE, u64::MAX));
    }

    /// Every chunk of a snapshot sent in chunks of the configured size reads within the
    /// `/snapshot` limit, with data bytes of the longest JSON encoding, although a full chunk is
    /// over the `/append` and `/vote` limit.
    #[tokio::test]
    async fn every_chunk_of_a_snapshot_fits_the_snapshot_limit() {
        let chunk_size = 64;
        let limit = snapshot_body_limit(MAX_BODY_SIZE, chunk_size as u64);
        let snapshot = vec![u8::MAX; chunk_size * 5 / 2];
        let meta = SnapshotMeta {
            last_log_id: None,
            last_membership: StoredMembership::default(),
            snapshot_id: "snap".to_string(),
            last_timestamp: Default::default(),
            last_membership_timestamp: Default::default(),
        };

        for (i, data) in snapshot.chunks(chunk_size).enumerate() {
            let offset = i * chunk_size;
            let req = InstallSnapshotRequest::<TestConfig> {
                vote: Vote::new_committed(1, 2),
                meta: meta.clone(),
                offset: offset as u64,
                data: data.to_vec(),
                done: offset + data.len() == snapshot.len(),
            };
            let json = Bytes::from(serde_json::to_vec(&req).unwrap());
            if data.len() == chunk_size {
                assert!(json.len() > MAX_BODY_SIZE, "chunk {i}: {} bytes", json.len());
            }

            let got: InstallSnapshotRequest<TestConfig> = read_json(Full::new(json), limit).await.unwrap();

            assert_eq!(req, got);
        }
    }
}
