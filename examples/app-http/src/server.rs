use std::collections::BTreeMap;
use std::collections::HashMap;
use std::convert::Infallible;
use std::error::Error;
use std::fmt::Display;
use std::future::Future;
use std::pin::Pin;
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
use openraft::alias::MembershipEditOf;
use openraft::errors::RaftError;
use openraft::errors::decompose::DecomposeResult;
use openraft::impls::ChangeMembers;
use openraft::macros::since;
use openraft::membership::RaftMembershipEditOps;
use openraft::storage::RaftStateMachine;
use serde::Serialize;
use serde::de::DeserializeOwned;
use tokio::net::TcpListener;

use crate::App;

type HandlerFuture = Pin<Box<dyn Future<Output = Response<Full<Bytes>>> + Send>>;
type Handler = Arc<dyn Fn(Bytes) -> HandlerFuture + Send + Sync>;
type Routes = Arc<HashMap<(Method, String), Handler>>;

/// The request body limit of a new [`Server`], 2 MiB.
const DEFAULT_MAX_BODY_SIZE: usize = 2 * 1024 * 1024;

pub struct Server<D>
where D: Send + Sync + 'static
{
    app: Arc<D>,
    routes: Routes,
    max_body_size: usize,
}

impl<D> Server<D>
where D: Send + Sync + 'static
{
    pub fn new(app: Arc<D>) -> Self {
        Self {
            app,
            routes: Arc::new(HashMap::new()),
            max_body_size: DEFAULT_MAX_BODY_SIZE,
        }
    }

    /// Set the largest request body, in bytes, that a POST route accepts. The default is 2 MiB.
    ///
    /// The server stops reading a body as soon as it grows past `bytes`, and answers
    /// `413 Payload Too Large` without calling the route's handler. GET routes read no body.
    #[since(version = "0.10.3")]
    pub fn max_body_size(mut self, bytes: usize) -> Self {
        self.max_body_size = bytes;
        self
    }

    pub fn post<Req, Resp, Fut, F>(mut self, path: impl Into<String>, handler: F) -> Self
    where
        Req: DeserializeOwned + Send + 'static,
        Resp: Serialize + Send + 'static,
        Fut: Future<Output = Resp> + Send + 'static,
        F: Fn(Arc<D>, Req) -> Fut + Send + Sync + 'static,
    {
        let route = wrap(self.app.clone(), handler, |resp: Resp| json_response(&resp));
        Arc::make_mut(&mut self.routes).insert((Method::POST, normalize_path(path)), route);
        self
    }

    pub fn get<Resp, Fut, F>(mut self, path: impl Into<String>, handler: F) -> Self
    where
        Resp: Serialize + Send + 'static,
        Fut: Future<Output = Resp> + Send + 'static,
        F: Fn(Arc<D>) -> Fut + Send + Sync + 'static,
    {
        let route = wrap(
            self.app.clone(),
            move |app, ()| handler(app),
            |resp: Resp| json_response(&resp),
        );
        Arc::make_mut(&mut self.routes).insert((Method::GET, normalize_path(path)), route);
        self
    }

    /// Add a POST route whose handler calls Raft and may get a fatal error.
    ///
    /// The body of a reply is the JSON of `Result<Resp, E>`, the same as a [`Self::post`] route
    /// sends, with the API error of a [`RaftError`] as `E`. A [`RaftError::Fatal`] means that Raft
    /// stopped on this node, so no such reply exists: the route answers it with
    /// `500 Internal Server Error` and the error's message.
    #[since(version = "0.10.3")]
    pub fn post_raft<C, Req, Resp, E, Fut, F>(mut self, path: impl Into<String>, handler: F) -> Self
    where
        C: RaftTypeConfig,
        Req: DeserializeOwned + Send + 'static,
        Resp: Serialize + Send + 'static,
        E: Serialize + Send + 'static,
        Fut: Future<Output = Result<Resp, RaftError<C, E>>> + Send + 'static,
        F: Fn(Arc<D>, Req) -> Fut + Send + Sync + 'static,
    {
        let route = wrap(self.app.clone(), handler, raft_response);
        Arc::make_mut(&mut self.routes).insert((Method::POST, normalize_path(path)), route);
        self
    }

    /// Add a GET route whose handler calls Raft and may get a fatal error; see
    /// [`Self::post_raft`].
    #[since(version = "0.10.3")]
    pub fn get_raft<C, Resp, E, Fut, F>(mut self, path: impl Into<String>, handler: F) -> Self
    where
        C: RaftTypeConfig,
        Resp: Serialize + Send + 'static,
        E: Serialize + Send + 'static,
        Fut: Future<Output = Result<Resp, RaftError<C, E>>> + Send + 'static,
        F: Fn(Arc<D>) -> Fut + Send + Sync + 'static,
    {
        let route = wrap(self.app.clone(), move |app, ()| handler(app), raft_response);
        Arc::make_mut(&mut self.routes).insert((Method::GET, normalize_path(path)), route);
        self
    }

    /// Add a POST route whose handler may fail with no reply to send, for example because a
    /// storage read failed.
    ///
    /// The body of a reply is the JSON of `Resp`, the same as a [`Self::post`] route sends, so
    /// `Resp` is usually the `Result<T, E>` that the client decodes. An `Err` of the handler is
    /// answered with `500 Internal Server Error` and the error's message.
    #[since(version = "0.10.3")]
    pub fn post_fallible<Req, Resp, Err, Fut, F>(mut self, path: impl Into<String>, handler: F) -> Self
    where
        Req: DeserializeOwned + Send + 'static,
        Resp: Serialize + Send + 'static,
        Err: Display + Send + 'static,
        Fut: Future<Output = Result<Resp, Err>> + Send + 'static,
        F: Fn(Arc<D>, Req) -> Fut + Send + Sync + 'static,
    {
        let route = wrap(self.app.clone(), handler, fallible_response);
        Arc::make_mut(&mut self.routes).insert((Method::POST, normalize_path(path)), route);
        self
    }

    #[since(
        version = "0.10.3",
        change = "answer 413 to a request body larger than `max_body_size()`"
    )]
    pub async fn run(self, addr: impl Into<String>) -> std::io::Result<()> {
        let listener = TcpListener::bind(addr.into()).await?;
        self.serve(listener).await
    }

    /// Serve the routes on `listener`, which the caller has bound. It returns only when accepting
    /// a connection fails. [`Self::run`] binds the listener itself.
    ///
    /// A test that must not use a fixed port binds port 0, and reads the port that the OS chose
    /// with [`TcpListener::local_addr()`] before it serves.
    #[since(version = "0.10.3")]
    pub async fn serve(self, listener: TcpListener) -> std::io::Result<()> {
        loop {
            let (stream, _) = listener.accept().await?;
            let io = TokioIo::new(stream);
            let routes = self.routes.clone();
            let max_body_size = self.max_body_size;

            tokio::spawn(async move {
                let service = service_fn(move |req: Request<Incoming>| handle(routes.clone(), max_body_size, req));

                if let Err(e) = http1::Builder::new().serve_connection(io, service).await {
                    log::warn!("HTTP connection error: {}", e);
                }
            });
        }
    }
}

impl<C, SM, Data> Server<App<C, SM, Data>>
where
    C: RaftTypeConfig<Node = NodeInfo>,
    C::Membership: From<BTreeMap<C::NodeId, NodeInfo>>,
    MembershipEditOf<C>: From<ChangeMembers<C::NodeId, C::Node>> + RaftMembershipEditOps<C::Membership>,
    SM: RaftStateMachine<C>,
    App<C, SM, Data>: Send + Sync + 'static,
{
    /// Add the routes of the handlers of [`App`].
    ///
    /// A route that calls Raft answers a fatal error with a server error; see
    /// [`Self::post_raft`].
    #[since(version = "0.10.3", change = "answer a fatal Raft error with a server error")]
    pub fn add_openraft_routes(self) -> Self {
        self.post_raft("/init", App::<C, SM, Data>::init)
            .post_raft("/add-learner", App::<C, SM, Data>::add_learner)
            .post_raft("/change-membership", App::<C, SM, Data>::change_membership)
            .get("/metrics", App::<C, SM, Data>::metrics)
            .get("/readiness", App::<C, SM, Data>::readiness)
            .get_raft("/get_linearizer", App::<C, SM, Data>::get_linearizer)
            .post_raft("/write", App::<C, SM, Data>::write)
    }
}

impl<C, SM, Data> Server<App<C, SM, Data>>
where
    C: RaftTypeConfig<
            Node = NodeInfo,
            Membership = openraft::Membership<openraft::alias::NodeIdOf<C>, NodeInfo>,
            MembershipEdit = ChangeMembers<openraft::alias::NodeIdOf<C>, NodeInfo>,
        >,
    SM: RaftStateMachine<C>,
    App<C, SM, Data>: Send + Sync + 'static,
{
    /// Add `POST /promote-learners` for the default majority membership type.
    /// See [`crate::promote_learners`] for the request and retry contract.
    #[since(version = "0.10.3")]
    pub fn add_learner_promotion_route(self) -> Self {
        self.post(
            "/promote-learners",
            |app: Arc<App<C, SM, Data>>, learners: BTreeMap<C::NodeId, Option<NodeInfo>>| async move {
                let report = crate::promote_learners(&app.raft, &learners, std::time::Duration::from_secs(3)).await;
                Ok::<_, openraft::errors::Infallible>(report)
            },
        )
    }
}

/// Build a route that decodes the request body as `Req`, calls `handler`, and turns its output
/// into a response with `reply`.
fn wrap<D, Req, Out, Fut, F>(app: Arc<D>, handler: F, reply: fn(Out) -> Response<Full<Bytes>>) -> Handler
where
    D: Send + Sync + 'static,
    Req: DeserializeOwned + Send + 'static,
    Out: Send + 'static,
    Fut: Future<Output = Out> + Send + 'static,
    F: Fn(Arc<D>, Req) -> Fut + Send + Sync + 'static,
{
    let handler = Arc::new(handler);
    Arc::new(move |body| {
        let app = app.clone();
        let handler = handler.clone();

        Box::pin(async move {
            let req = match serde_json::from_slice(&body) {
                Ok(req) => req,
                Err(e) => return bad_request(e),
            };

            let out = handler(app, req).await;
            reply(out)
        })
    })
}

/// Answer a [`RaftError::Fatal`] with a server error, and any other result with the JSON of
/// `Result<Resp, E>`.
fn raft_response<C, Resp, E>(result: Result<Resp, RaftError<C, E>>) -> Response<Full<Bytes>>
where
    C: RaftTypeConfig,
    Resp: Serialize,
    E: Serialize,
{
    match result.decompose() {
        Ok(reply) => json_response(&reply),
        Err(fatal) => internal_server_error(format!("Raft stopped: {fatal}")),
    }
}

/// Answer an error with a server error, and a reply with its JSON.
fn fallible_response<Resp, Err>(result: Result<Resp, Err>) -> Response<Full<Bytes>>
where
    Resp: Serialize,
    Err: Display,
{
    match result {
        Ok(reply) => json_response(&reply),
        Err(e) => internal_server_error(e),
    }
}

/// Route `req` to its handler, reading at most `max_body_size` bytes of its body.
async fn handle<B>(routes: Routes, max_body_size: usize, req: Request<B>) -> Result<Response<Full<Bytes>>, Infallible>
where
    B: Body,
    B::Error: Into<Box<dyn Error + Send + Sync>>,
{
    let key = (req.method().clone(), req.uri().path().to_string());
    let Some(handler) = routes.get(&key).cloned() else {
        return Ok(error_response(StatusCode::NOT_FOUND, "not found"));
    };

    let body = if key.0 == Method::GET {
        Bytes::from_static(b"null")
    } else {
        match Limited::new(req.into_body(), max_body_size).collect().await {
            Ok(body) => body.to_bytes(),
            Err(e) if e.is::<LengthLimitError>() => return Ok(error_response(StatusCode::PAYLOAD_TOO_LARGE, e)),
            Err(e) => return Ok(error_response(StatusCode::BAD_REQUEST, e)),
        }
    };

    Ok(handler(body).await)
}

fn normalize_path(path: impl Into<String>) -> String {
    let path = path.into();
    if path.starts_with('/') {
        path
    } else {
        format!("/{path}")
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
    use std::collections::VecDeque;
    use std::sync::atomic::AtomicUsize;
    use std::sync::atomic::Ordering;
    use std::task::Context;
    use std::task::Poll;

    use hyper::body::Frame;
    use openraft::errors::Fatal;
    use openraft::errors::ForwardToLeader;
    use openraft::errors::LinearizableReadError;

    use super::*;

    const LIMIT: usize = 16;

    /// A server whose `/echo` route counts its calls in the app and returns the request string.
    fn echo_server() -> Server<AtomicUsize> {
        Server::new(Arc::new(AtomicUsize::new(0))).max_body_size(LIMIT).post(
            "/echo",
            |calls: Arc<AtomicUsize>, req: String| async move {
                calls.fetch_add(1, Ordering::SeqCst);
                req
            },
        )
    }

    /// The JSON string `"abc"`, padded with trailing whitespace to `len` bytes.
    fn padded_abc(len: usize) -> String {
        format!("{:<len$}", "\"abc\"")
    }

    /// POST `body` to `/echo`, and return the response status and body.
    async fn post<B>(server: &Server<AtomicUsize>, body: B) -> (StatusCode, Bytes)
    where
        B: Body,
        B::Error: Into<Box<dyn Error + Send + Sync>>,
    {
        let request = Request::post("/echo").body(body).unwrap();
        let response = handle(server.routes.clone(), server.max_body_size, request).await.unwrap();
        let status = response.status();
        let body = response.into_body().collect().await.unwrap().to_bytes();
        (status, body)
    }

    /// A request body that arrives in several frames, as a body read from a connection does.
    struct Frames(VecDeque<Bytes>);

    impl Body for Frames {
        type Data = Bytes;
        type Error = Infallible;

        fn poll_frame(
            mut self: Pin<&mut Self>,
            _cx: &mut Context<'_>,
        ) -> Poll<Option<Result<Frame<Bytes>, Infallible>>> {
            Poll::Ready(self.0.pop_front().map(|data| Ok(Frame::data(data))))
        }
    }

    #[tokio::test]
    async fn body_at_the_limit_reaches_the_handler() {
        let server = echo_server();
        let body = padded_abc(LIMIT);
        assert_eq!(LIMIT, body.len());
        let (status, response) = post(&server, Full::new(Bytes::from(body))).await;
        assert_eq!(StatusCode::OK, status);
        assert_eq!(b"\"abc\"".as_slice(), response.as_ref());
        let calls = server.app.load(Ordering::SeqCst);
        assert_eq!(1, calls);
    }

    #[tokio::test]
    async fn body_over_the_limit_is_rejected_before_the_handler() {
        let server = echo_server();
        let body = padded_abc(LIMIT + 1);
        let (status, response) = post(&server, Full::new(Bytes::from(body))).await;
        assert_eq!(StatusCode::PAYLOAD_TOO_LARGE, status);
        assert_eq!(b"length limit exceeded".as_slice(), response.as_ref());
        let calls = server.app.load(Ordering::SeqCst);
        assert_eq!(0, calls);
    }

    #[tokio::test]
    async fn limit_counts_the_bytes_of_every_frame() {
        let server = echo_server();
        let body = padded_abc(LIMIT + 1);
        let (first, rest) = body.split_at(LIMIT / 2);
        let frames = Frames(VecDeque::from([
            Bytes::from(first.to_string()),
            Bytes::from(rest.to_string()),
        ]));
        let (status, _) = post(&server, frames).await;
        assert_eq!(StatusCode::PAYLOAD_TOO_LARGE, status);
        let calls = server.app.load(Ordering::SeqCst);
        assert_eq!(0, calls);
    }

    #[tokio::test]
    async fn malformed_json_within_the_limit_is_a_bad_request() {
        let server = echo_server();
        let (status, _) = post(&server, Full::new(Bytes::from_static(b"{"))).await;
        assert_eq!(StatusCode::BAD_REQUEST, status);
        let calls = server.app.load(Ordering::SeqCst);
        assert_eq!(0, calls);
    }

    openraft::declare_raft_types!(C: Node = NodeInfo);

    type ReadResult = Result<String, LinearizableReadError<C>>;

    struct Unserializable;

    impl Serialize for Unserializable {
        fn serialize<S>(&self, _serializer: S) -> Result<S::Ok, S::Error>
        where S: serde::Serializer {
            Err(serde::ser::Error::custom("response encoding failed"))
        }
    }

    #[tokio::test]
    async fn serialization_failure_is_an_explicit_http_failure() {
        let response = json_response(&Unserializable);
        let status = response.status();
        assert_eq!(StatusCode::INTERNAL_SERVER_ERROR, status);
        let body = response.into_body().collect().await.unwrap();
        let bytes = body.to_bytes();
        assert_eq!(b"response encoding failed".as_slice(), bytes.as_ref());
    }

    /// Answer `"stopped"` with a fatal error, `"elsewhere"` with a redirect, and any other key with
    /// the key itself.
    async fn read(_app: Arc<()>, key: String) -> Result<String, RaftError<C, LinearizableReadError<C>>> {
        match key.as_str() {
            "stopped" => Err(Fatal::Stopped.into()),
            "elsewhere" => {
                let redirect = LinearizableReadError::ForwardToLeader(ForwardToLeader::empty());
                Err(RaftError::APIError(redirect))
            }
            _ => Ok(key),
        }
    }

    fn raft_routes() -> Server<()> {
        Server::new(Arc::new(()))
            .post_raft("/read", read)
            .get_raft("/stopped", |app| read(app, "stopped".to_string()))
    }

    /// Call the route at `method` and `path` with `body`, and return the status and body of the
    /// reply.
    async fn call(server: &Server<()>, method: Method, path: &str, body: &'static str) -> (StatusCode, Bytes) {
        let route = server.routes[&(method, path.to_string())].clone();
        let response = route(Bytes::from_static(body.as_bytes())).await;
        let status = response.status();
        let body = response.into_body().collect().await.unwrap();
        (status, body.to_bytes())
    }

    #[tokio::test]
    async fn raft_routes_answer_a_fatal_error_with_a_server_error() {
        let server = raft_routes();
        for (method, path, body) in [
            (Method::POST, "/read", r#""stopped""#),
            (Method::GET, "/stopped", "null"),
        ] {
            let (status, body) = call(&server, method, path, body).await;
            assert_eq!(StatusCode::INTERNAL_SERVER_ERROR, status);
            assert_eq!(b"Raft stopped: raft stopped".as_slice(), body.as_ref());
        }
    }

    #[tokio::test]
    async fn raft_routes_send_other_results_as_json_of_the_api_result() {
        let server = raft_routes();

        let (status, body) = call(&server, Method::POST, "/read", r#""value""#).await;
        assert_eq!(StatusCode::OK, status);
        let expected: ReadResult = Ok("value".to_string());
        assert_eq!(serde_json::to_vec(&expected).unwrap(), body.as_ref());

        let (status, body) = call(&server, Method::POST, "/read", r#""elsewhere""#).await;
        assert_eq!(StatusCode::OK, status);
        let expected: ReadResult = Err(LinearizableReadError::ForwardToLeader(ForwardToLeader::empty()));
        assert_eq!(serde_json::to_vec(&expected).unwrap(), body.as_ref());
    }

    #[tokio::test]
    async fn fallible_routes_answer_an_error_with_a_server_error() {
        let server = Server::new(Arc::new(())).post_fallible("/read", |_app: Arc<()>, key: String| async move {
            match key.as_str() {
                "broken" => Err("the read failed"),
                _ => Ok(Ok::<_, LinearizableReadError<C>>(key)),
            }
        });

        let (status, body) = call(&server, Method::POST, "/read", r#""value""#).await;
        assert_eq!(StatusCode::OK, status);
        let expected: ReadResult = Ok("value".to_string());
        assert_eq!(serde_json::to_vec(&expected).unwrap(), body.as_ref());

        let (status, body) = call(&server, Method::POST, "/read", r#""broken""#).await;
        assert_eq!(StatusCode::INTERNAL_SERVER_ERROR, status);
        assert_eq!(b"the read failed".as_slice(), body.as_ref());
    }
}
