use std::collections::BTreeMap;
use std::collections::HashMap;
use std::convert::Infallible;
use std::fmt::Display;
use std::future::Future;
use std::pin::Pin;
use std::sync::Arc;

use app_http::App;
use bytes::Bytes;
use http_body_util::BodyExt;
use http_body_util::Full;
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
use openraft::membership::RaftMembershipEditOps;
use openraft::storage::RaftStateMachine;
use serde::Serialize;
use serde::de::DeserializeOwned;
use tokio::net::TcpListener;

type HandlerFuture = Pin<Box<dyn Future<Output = Response<Full<Bytes>>> + Send>>;
type Handler = Arc<dyn Fn(Bytes) -> HandlerFuture + Send + Sync>;
type Routes = Arc<HashMap<(Method, String), Handler>>;

pub(crate) struct Server<D>
where D: Send + Sync + 'static
{
    app: Arc<D>,
    routes: Routes,
}

impl<D> Server<D>
where D: Send + Sync + 'static
{
    pub(crate) fn new(app: Arc<D>) -> Self {
        Self {
            app,
            routes: Arc::new(HashMap::new()),
        }
    }

    pub(crate) fn post<Req, Resp, Fut, F>(mut self, path: impl Into<String>, handler: F) -> Self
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

    pub(crate) fn get<Resp, Fut, F>(mut self, path: impl Into<String>, handler: F) -> Self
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

    /// Add a POST route whose handler calls Raft, as `app_http::Server::post_raft` does: a fatal
    /// error gets `500 Internal Server Error`, any other result the JSON of `Result<Resp, E>`.
    pub(crate) fn post_raft<C, Req, Resp, E, Fut, F>(mut self, path: impl Into<String>, handler: F) -> Self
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

    /// Add a GET route whose handler calls Raft; see [`Self::post_raft`].
    pub(crate) fn get_raft<C, Resp, E, Fut, F>(mut self, path: impl Into<String>, handler: F) -> Self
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

    /// Add a POST route whose handler may fail with no reply to send, as
    /// `app_http::Server::post_fallible` does: an `Err` gets `500 Internal Server Error` and its
    /// message, an `Ok` the JSON of `Resp`. Only the RocksDB backend has such handlers.
    #[cfg(any(feature = "rocks", test))]
    pub(crate) fn post_fallible<Req, Resp, Err, Fut, F>(mut self, path: impl Into<String>, handler: F) -> Self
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

    pub(crate) async fn run(self, addr: impl Into<String>) -> std::io::Result<()> {
        let addr = addr.into();
        let listener = TcpListener::bind(&addr).await?;
        self.run_listener(listener).await
    }

    async fn run_listener(self, listener: TcpListener) -> std::io::Result<()> {
        loop {
            let (stream, _) = listener.accept().await?;
            let io = TokioIo::new(stream);
            let routes = self.routes.clone();

            tokio::spawn(async move {
                let service = service_fn(move |req| handle(routes.clone(), req));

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
    pub(crate) fn add_openraft_routes(self) -> Self {
        self.post_raft("/init", App::<C, SM, Data>::init)
            .post_raft("/add-learner", App::<C, SM, Data>::add_learner)
            .post_raft("/change-membership", App::<C, SM, Data>::change_membership)
            .get("/metrics", App::<C, SM, Data>::metrics)
            .get_raft("/get_linearizer", App::<C, SM, Data>::get_linearizer)
            .post_raft("/write", App::<C, SM, Data>::write)
    }

    /// Add the benchmark probes; `storage` describes the node's storage at `/benchmark/storage`.
    pub(crate) fn benchmark_routes(self, storage: serde_json::Value) -> Self {
        self.get("/benchmark/stats", |_app: Arc<App<C, SM, Data>>| async move {
            Ok::<_, String>(crate::benchmark_metrics::report())
        })
        .get("/benchmark/storage", move |_app: Arc<App<C, SM, Data>>| {
            let storage = storage.clone();
            async move { Ok::<_, String>(storage) }
        })
        .get("/benchmark/config", |app: Arc<App<C, SM, Data>>| async move {
            Ok::<_, String>(app.raft.config().as_ref().clone())
        })
        .get("/benchmark/runtime", |_app: Arc<App<C, SM, Data>>| async move {
            Ok::<_, String>(runtime_metadata())
        })
        .get("/benchmark/runtime_stats", |app: Arc<App<C, SM, Data>>| async move {
            crate::runtime_stats::report(&app.raft).await
        })
        .post(
            "/benchmark/transfer",
            |app: Arc<App<C, SM, Data>>, target: C::NodeId| async move {
                app.raft.trigger().transfer_leader(target).await.map_err(|error| error.to_string())
            },
        )
    }
}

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

/// Answer a fatal error with a server error, and any other result with the JSON of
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
#[cfg(any(feature = "rocks", test))]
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

async fn handle(routes: Routes, req: Request<Incoming>) -> Result<Response<Full<Bytes>>, Infallible> {
    let key = (req.method().clone(), req.uri().path().to_string());
    let Some(handler) = routes.get(&key).cloned() else {
        return Ok(error_response(StatusCode::NOT_FOUND, "not found"));
    };

    let received = match req.into_body().collect().await {
        Ok(body) => body.to_bytes(),
        Err(error) => return Ok(error_response(StatusCode::BAD_REQUEST, error)),
    };
    let request_bytes = received.len();
    crate::benchmark_metrics::request(key.1.clone(), request_bytes);
    let body = if key.0 == Method::GET {
        Bytes::from_static(b"null")
    } else {
        received
    };
    let response = handler(body).await;
    let response_bytes = response.body().size_hint().exact().expect("Full body has an exact length");
    crate::benchmark_metrics::response(&key.1, response_bytes as usize);
    Ok(response)
}

fn normalize_path(path: impl Into<String>) -> String {
    let path = path.into();
    if path.starts_with('/') {
        path
    } else {
        format!("/{path}")
    }
}

fn json_response<T>(value: &T) -> Response<Full<Bytes>>
where T: Serialize {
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

fn runtime_metadata() -> serde_json::Value {
    let handle = tokio::runtime::Handle::current();
    let workers = handle.metrics().num_workers();
    serde_json::json!({"server_worker_threads": workers, "compiled_rocks": cfg!(feature = "rocks"),
        "compiled_runtime_stats": cfg!(feature = "runtime-stats")})
}

#[cfg(test)]
mod tests {
    use super::*;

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

    #[tokio::test]
    async fn fallible_routes_answer_an_error_with_a_server_error() {
        let server = Server::new(Arc::new(())).post_fallible("/read", |_app: Arc<()>, key: String| async move {
            match key.as_str() {
                "broken" => Err("the read failed"),
                _ => Ok(Ok::<_, String>(key)),
            }
        });
        let route = server.routes[&(Method::POST, "/read".to_string())].clone();

        let response = route(Bytes::from_static(br#""value""#)).await;
        assert_eq!(StatusCode::OK, response.status());
        let body = response.into_body().collect().await.unwrap().to_bytes();
        assert_eq!(br#"{"Ok":"value"}"#.as_slice(), body.as_ref());

        let response = route(Bytes::from_static(br#""broken""#)).await;
        assert_eq!(StatusCode::INTERNAL_SERVER_ERROR, response.status());
        let body = response.into_body().collect().await.unwrap().to_bytes();
        assert_eq!(b"the read failed".as_slice(), body.as_ref());
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn runtime_metadata_reports_the_effective_worker_allocation() {
        let actual = runtime_metadata();
        let expected = serde_json::json!({"server_worker_threads": 2, "compiled_rocks": cfg!(feature = "rocks"),
            "compiled_runtime_stats": cfg!(feature = "runtime-stats")});
        assert_eq!(expected, actual);
    }

    #[tokio::test]
    async fn received_requests_are_counted_before_the_handler_finishes() -> std::io::Result<()> {
        use tokio::io::AsyncReadExt;
        use tokio::io::AsyncWriteExt;
        crate::benchmark_metrics::enable();
        let entered = Arc::new(tokio::sync::Notify::new());
        let release = Arc::new(tokio::sync::Notify::new());
        let notifying = entered.clone();
        let released = release.clone();
        let server = Server::new(Arc::new(())).get("/blocked", move |_| {
            let entered = notifying.clone();
            let release = released.clone();
            async move {
                entered.notify_one();
                release.notified().await;
                serde_json::json!({})
            }
        });
        let listener = TcpListener::bind("127.0.0.1:0").await?;
        let address = listener.local_addr()?;
        let running = tokio::spawn(server.run_listener(listener));
        let mut client = tokio::net::TcpStream::connect(address).await?;
        client.write_all(b"GET /blocked HTTP/1.1\r\nHost: localhost\r\nConnection: close\r\n\r\n").await?;
        entered.notified().await;
        let before = crate::benchmark_metrics::report();
        assert_eq!([1, 0, 0], before["/blocked"]);
        release.notify_one();
        let mut response = Vec::new();
        client.read_to_end(&mut response).await?;
        let body_matches = response.ends_with(b"{}");
        assert!(body_matches);
        let after = crate::benchmark_metrics::report();
        assert_eq!([1, 0, 2], after["/blocked"]);
        running.abort();
        let result = running.await;
        let error = result.unwrap_err();
        assert!(error.is_cancelled());
        Ok(())
    }
}
