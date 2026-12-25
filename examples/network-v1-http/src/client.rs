use std::fmt::Display;
use std::marker::PhantomData;

use openraft::NodeInfo;
use openraft::OptionalSend;
use openraft::RaftTypeConfig;
use openraft::errors::Infallible;
use openraft::errors::NetworkError;
use openraft::errors::RPCError;
use openraft::errors::RaftError;
use openraft::errors::RemoteError;
use openraft::errors::Unreachable;
use openraft::network::RPCOption;
use openraft::network::RaftNetworkFactory;
use openraft::raft::AppendEntriesRequest;
use openraft::raft::VoteRequest;
use openraft::raft::VoteResponse;
use openraft_legacy::prelude::*;
use reqwest::Client;
use serde::Serialize;
use serde::de::DeserializeOwned;
use tokio::io::AsyncRead;
use tokio::io::AsyncSeek;
use tokio::io::AsyncWrite;

pub struct NetworkFactory<SD> {
    _p: PhantomData<fn() -> SD>,
}

impl<SD> NetworkFactory<SD> {
    pub fn new() -> Self {
        Self { _p: PhantomData }
    }
}

impl<SD> Default for NetworkFactory<SD> {
    fn default() -> Self {
        Self::new()
    }
}

impl<C, SD> RaftNetworkFactory<C> for NetworkFactory<SD>
where
    C: RaftTypeConfig<Node = NodeInfo>,
    // RaftNetwork requires the snapshot to be a file-like object that can be seeked, read from, and
    // written to.
    SD: AsyncRead + AsyncWrite + AsyncSeek + Unpin + OptionalSend + 'static,
{
    type Network = Adapter<C, Network<C>, SD>;

    #[tracing::instrument(level = "debug", skip_all)]
    async fn new_client(&mut self, target: C::NodeId, node: &NodeInfo) -> Self::Network {
        let addr = node.raft_addr.clone();

        let client = Client::builder().no_proxy().build().unwrap();

        Network { addr, client, target }.into_v2()
    }
}

pub struct Network<C>
where C: RaftTypeConfig
{
    addr: String,
    client: Client,
    target: C::NodeId,
}

impl<C> Network<C>
where C: RaftTypeConfig
{
    async fn request<Req, Resp, Err>(
        &mut self,
        uri: impl Display,
        req: Req,
        option: &RPCOption,
    ) -> Result<Result<Resp, Err>, RPCError<C>>
    where
        Req: Serialize + 'static,
        Resp: Serialize + DeserializeOwned,
        Err: std::error::Error + Serialize + DeserializeOwned,
    {
        let url = format!("http://{}/{}", self.addr, uri);
        // println!(
        //     ">>> network send request to {}: {}",
        //     url,
        //     serde_json::to_string_pretty(&req).unwrap()
        // );

        let resp = self.client.post(url.clone()).json(&req).timeout(option.soft_ttl()).send().await.map_err(|e| {
            if e.is_connect() {
                // `Unreachable` informs the caller to backoff for a short while to avoid error log
                // flush.
                RPCError::Unreachable(Unreachable::new(&e))
            } else {
                RPCError::Network(NetworkError::new(&e))
            }
        })?;

        // The server answers a request it could not handle with a non-success status. Such a
        // response is no RPC reply, even when its body decodes as one, so it is never decoded.
        let status = resp.status();
        if !status.is_success() {
            return Err(RPCError::Network(NetworkError::from_string(format!(
                "HTTP {status} from {url}"
            ))));
        }

        let res: Result<Resp, Err> = resp.json().await.map_err(|e| NetworkError::new(&e))?;
        // println!(
        //     "<<< network recv reply from {}: {}",
        //     url,
        //     serde_json::to_string_pretty(&res).unwrap()
        // );

        Ok(res)
    }
}

#[allow(clippy::blocks_in_conditions)]
impl<C> RaftNetwork<C> for Network<C>
where C: RaftTypeConfig
{
    #[tracing::instrument(level = "debug", skip_all, err(Debug))]
    async fn append_entries(
        &mut self,
        req: AppendEntriesRequest<C>,
        option: RPCOption,
    ) -> Result<AppendEntriesResponse<C>, RPCError<C, RaftError<C>>> {
        let res = self.request::<_, _, Infallible>("append", req, &option).await.map_err(RPCError::with_raft_error)?;
        Ok(res.unwrap())
    }

    #[tracing::instrument(level = "debug", skip_all, err(Debug))]
    async fn install_snapshot(
        &mut self,
        req: InstallSnapshotRequest<C>,
        option: RPCOption,
    ) -> Result<InstallSnapshotResponse<C>, RPCError<C, RaftError<C, InstallSnapshotError>>> {
        let res = self.request("snapshot", req, &option).await.map_err(RPCError::with_raft_error)?;
        match res {
            Ok(resp) => Ok(resp),
            Err(e) => Err(RPCError::RemoteError(RemoteError::new(
                self.target.clone(),
                RaftError::APIError(e),
            ))),
        }
    }

    #[tracing::instrument(level = "debug", skip_all, err(Debug))]
    async fn vote(
        &mut self,
        req: VoteRequest<C>,
        option: RPCOption,
    ) -> Result<VoteResponse<C>, RPCError<C, RaftError<C>>> {
        let res = self.request::<_, _, Infallible>("vote", req, &option).await.map_err(RPCError::with_raft_error)?;
        Ok(res.unwrap())
    }
}

#[cfg(test)]
mod tests {
    use std::error::Error;
    use std::time::Duration;

    use bytes::Bytes;
    use http_body_util::BodyExt;
    use http_body_util::Full;
    use hyper::Request;
    use hyper::Response;
    use hyper::StatusCode;
    use hyper::body::Incoming;
    use hyper::server::conn::http1;
    use hyper::service::service_fn;
    use hyper_util::rt::TokioIo;
    use openraft::StoredMembership;
    use openraft::Vote;
    use tokio::net::TcpListener;

    use super::*;

    openraft::declare_raft_types!(TypeConfig);

    /// Starts an HTTP server that answers every request with `status` and `body` encoded as JSON,
    /// and returns a [`Network`] to node 1 that sends to it.
    async fn serve<T>(status: StatusCode, body: &T) -> Result<Network<TypeConfig>, Box<dyn Error>>
    where T: Serialize {
        let body = Bytes::from(serde_json::to_vec(body)?);
        let listener = TcpListener::bind("127.0.0.1:0").await?;
        let addr = listener.local_addr()?.to_string();

        tokio::spawn(async move {
            while let Ok((stream, _)) = listener.accept().await {
                let body = body.clone();
                let service = service_fn(move |req: Request<Incoming>| {
                    let body = body.clone();
                    async move {
                        // Read the whole request, so that closing the connection does not reset it
                        // before the client reads the response.
                        req.into_body().collect().await?;
                        let mut resp = Response::new(Full::new(body));
                        *resp.status_mut() = status;
                        Ok::<_, hyper::Error>(resp)
                    }
                });
                tokio::spawn(http1::Builder::new().serve_connection(TokioIo::new(stream), service));
            }
        });

        Ok(Network {
            addr,
            client: Client::builder().no_proxy().build()?,
            target: 1,
        })
    }

    fn option() -> RPCOption {
        RPCOption::new(Duration::from_secs(5))
    }

    fn snapshot_request() -> InstallSnapshotRequest<TypeConfig> {
        InstallSnapshotRequest {
            vote: Vote::new_committed(1, 2),
            meta: SnapshotMeta {
                last_log_id: None,
                last_membership: StoredMembership::default(),
                snapshot_id: "snap".to_string(),
                last_timestamp: Default::default(),
                last_membership_timestamp: Default::default(),
            },
            offset: 0,
            data: vec![1, 2, 3],
            done: true,
        }
    }

    /// The transport error of a 500 response from `network` to `endpoint`.
    fn internal_server_error<E>(network: &Network<TypeConfig>, endpoint: &str) -> RPCError<TypeConfig, E>
    where E: Error {
        RPCError::Network(NetworkError::from_string(format!(
            "HTTP 500 Internal Server Error from http://{}/{endpoint}",
            network.addr
        )))
    }

    /// A 500 response does not grant the vote, even when its body is a granting reply.
    #[tokio::test]
    async fn non_success_status_does_not_grant_a_vote() -> Result<(), Box<dyn Error>> {
        let granted = VoteResponse::<TypeConfig>::new(Vote::new(1, 2), None, true);
        let mut network = serve(StatusCode::INTERNAL_SERVER_ERROR, &Ok::<_, Infallible>(granted)).await?;

        let res = network.vote(VoteRequest::new(Vote::new(1, 2), None), option()).await;

        assert_eq!(Err(internal_server_error(&network, "vote")), res);
        Ok(())
    }

    /// A 500 response does not acknowledge the entries, even when its body is a success reply.
    #[tokio::test]
    async fn non_success_status_does_not_acknowledge_entries() -> Result<(), Box<dyn Error>> {
        let success = AppendEntriesResponse::<TypeConfig>::Success;
        let mut network = serve(StatusCode::INTERNAL_SERVER_ERROR, &Ok::<_, Infallible>(success)).await?;

        let req = AppendEntriesRequest {
            vote: Vote::new_committed(1, 2),
            prev_log_id: None,
            entries: vec![],
            leader_commit: None,
        };
        let res = network.append_entries(req, option()).await;

        assert_eq!(Err(internal_server_error(&network, "append")), res);
        Ok(())
    }

    /// A 500 response does not acknowledge the snapshot chunk, even when its body is a success
    /// reply.
    #[tokio::test]
    async fn non_success_status_does_not_acknowledge_a_snapshot_chunk() -> Result<(), Box<dyn Error>> {
        let installed = InstallSnapshotResponse::<TypeConfig> {
            vote: Vote::new_committed(1, 2),
        };
        let body = Ok::<_, InstallSnapshotError>(installed);
        let mut network = serve(StatusCode::INTERNAL_SERVER_ERROR, &body).await?;

        let res = network.install_snapshot(snapshot_request(), option()).await;

        assert_eq!(Err(internal_server_error(&network, "snapshot")), res);
        Ok(())
    }

    /// A `SnapshotMismatch` in a 200 response reaches the caller as a typed remote error.
    #[tokio::test]
    async fn snapshot_mismatch_stays_a_typed_remote_error() -> Result<(), Box<dyn Error>> {
        let mismatch = SnapshotMismatch {
            expect: SnapshotSegmentId::from(("snap", 3)),
            got: SnapshotSegmentId::from(("snap", 0)),
        };
        let body = Err::<InstallSnapshotResponse<TypeConfig>, _>(InstallSnapshotError::from(mismatch.clone()));
        let mut network = serve(StatusCode::OK, &body).await?;

        let res = network.install_snapshot(snapshot_request(), option()).await;

        let want = RemoteError::new(1, RaftError::APIError(InstallSnapshotError::SnapshotMismatch(mismatch)));
        assert_eq!(Err(RPCError::RemoteError(want)), res);
        Ok(())
    }
}
