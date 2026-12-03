use std::fmt::Display;
use std::future::Future;
use std::io::Cursor;

use openraft::NodeInfo;
use openraft::OptionalSend;
use openraft::RaftTypeConfig;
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
use serde::Serialize;
use serde::de::DeserializeOwned;

use crate::AppendReply;

pub struct NetworkFactory {
    client: HttpClient,
}

impl Default for NetworkFactory {
    fn default() -> Self {
        Self::new()
    }
}

impl NetworkFactory {
    pub fn new() -> Self {
        Self {
            client: HttpClient::builder().no_proxy().build().unwrap(),
        }
    }
}

impl<C> RaftNetworkFactory<C> for NetworkFactory
where C: RaftTypeConfig<Node = NodeInfo>
{
    type Network = Client<C>;

    async fn new_client(&mut self, target: C::NodeId, node: &NodeInfo) -> Self::Network {
        Client {
            target,
            addr: node.raft_addr.clone(),
            client: self.client.clone(),
        }
    }
}

pub struct Client<C>
where C: RaftTypeConfig
{
    /// The node this client sends to, which a [`Timeout`] error names as the target.
    target: C::NodeId,
    addr: String,
    client: HttpClient,
}

impl<C> Client<C>
where C: RaftTypeConfig
{
    /// Posts `req` as JSON to the `uri` route of the target, and returns the decoded response.
    ///
    /// `action` and `from` identify the request in the [`Timeout`] error that an expired deadline
    /// returns. `from` is the node that sends `req`, the leader of the vote that `req` carries.
    async fn request<Req, Resp>(
        &mut self,
        action: RPCTypes,
        from: C::NodeId,
        uri: impl Display,
        req: Req,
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
        let rpc_error = |e: reqwest::Error| {
            if e.is_timeout() {
                RPCError::Timeout(Timeout {
                    action,
                    id: from.clone(),
                    target: self.target.clone(),
                    timeout,
                })
            } else if e.is_connect() {
                RPCError::Unreachable(Unreachable::new(&e))
            } else {
                RPCError::Network(NetworkError::new(&e))
            }
        };

        let resp = self.client.post(url.clone()).json(&req).timeout(timeout).send().await.map_err(rpc_error)?;

        let status = resp.status();
        if !status.is_success() {
            return Err(RPCError::Network(NetworkError::from_string(format!(
                "HTTP {status} from {url}"
            ))));
        }

        let res: Result<Resp, RaftError<C>> = resp.json().await.map_err(rpc_error)?;
        res.map_err(|e| RPCError::Unreachable(Unreachable::new(&e)))
    }
}

impl<C> RaftNetworkV2<C> for Client<C>
where C: RaftTypeConfig<Node = NodeInfo>
{
    type SnapshotData = Cursor<Vec<u8>>;

    async fn append_entries(
        &mut self,
        req: AppendEntriesRequest<C>,
        option: RPCOption,
    ) -> Result<AppendResult<C>, RPCError<C>> {
        let from = req.vote.leader_id().node_id().clone();
        let reply: AppendReply<C> = self.request(RPCTypes::AppendEntries, from, "append", req, &option).await?;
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
            res = self.request(RPCTypes::InstallSnapshot, from, "snapshot", req, &option) => Ok(res?),
        }
    }

    async fn transfer_leader(
        &mut self,
        req: TransferLeaderRequest<C>,
        option: RPCOption,
    ) -> Result<TransferLeaderResponse<C>, RPCError<C>> {
        let from = req.from_leader().leader_id().node_id().clone();
        self.request(RPCTypes::TransferLeader, from, "transfer-leader", req, &option).await
    }

    async fn vote(&mut self, req: VoteRequest<C>, option: RPCOption) -> Result<VoteResponse<C>, RPCError<C>> {
        let from = req.vote.leader_id().node_id().clone();
        self.request(RPCTypes::Vote, from, "vote", req, &option).await
    }

    async fn pre_vote(&mut self, req: VoteRequest<C>, option: RPCOption) -> Result<VoteResponse<C>, RPCError<C>> {
        let from = req.vote.leader_id().node_id().clone();
        self.request(RPCTypes::PreVote, from, "pre-vote", req, &option).await
    }
}

#[cfg(test)]
mod tests {
    use std::future::pending;
    use std::io::Cursor;
    use std::time::Duration;

    use openraft::NodeInfo;
    use openraft::Snapshot;
    use openraft::SnapshotMeta;
    use openraft::Vote;
    use openraft::errors::RPCError;
    use openraft::errors::StreamingError;
    use openraft::errors::Timeout;
    use openraft::network::RPCOption;
    use openraft::network::RPCTypes;
    use openraft::network::RaftNetworkFactory;
    use openraft::network::v2::RaftNetworkV2;
    use openraft::raft::AppendEntriesRequest;
    use openraft::raft::TransferLeaderRequest;
    use openraft::raft::VoteRequest;
    use tokio::io::AsyncReadExt;
    use tokio::io::AsyncWriteExt;
    use tokio::net::TcpListener;

    use super::Client;
    use super::NetworkFactory;

    openraft::declare_raft_types!(TestConfig: Node = NodeInfo);

    /// The node the client sends to.
    const TARGET: u64 = 1;

    /// The node that sends: the leader of the vote in every request.
    const SENDER: u64 = 2;

    /// Accepts one connection, writes `response` once the request arrives, and then holds the
    /// connection open without writing more. Returns the address it listens on.
    async fn serve_once(response: &'static [u8]) -> String {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap().to_string();

        tokio::spawn(async move {
            let (mut stream, _) = listener.accept().await.unwrap();
            let mut request = vec![0; 64 * 1024];
            let n = stream.read(&mut request).await.unwrap();
            assert!(n > 0, "the client sends a request");
            stream.write_all(response).await.unwrap();
            pending::<()>().await;
        });

        addr
    }

    async fn client(addr: String) -> Client<TestConfig> {
        let node = NodeInfo {
            raft_addr: addr,
            data: String::new(),
        };
        RaftNetworkFactory::<TestConfig>::new_client(&mut NetworkFactory::new(), TARGET, &node).await
    }

    fn option() -> RPCOption {
        RPCOption::new(Duration::from_millis(200))
    }

    fn timeout(action: RPCTypes) -> Timeout<TestConfig> {
        Timeout {
            action,
            id: SENDER,
            target: TARGET,
            timeout: option().soft_ttl(),
        }
    }

    /// A deadline that expires before the response arrives returns a `Timeout` naming the request.
    #[tokio::test]
    async fn send_timeout_is_typed() {
        let mut client = client(serve_once(b"").await).await;
        let req = AppendEntriesRequest {
            vote: Vote::new_committed(1, SENDER),
            prev_log_id: None,
            entries: vec![],
            leader_commit: None,
        };

        let err = client.append_entries(req, option()).await.unwrap_err();
        assert_eq!(err, RPCError::Timeout(timeout(RPCTypes::AppendEntries)));
    }

    /// A deadline that expires while the response body is read returns a `Timeout` too.
    #[tokio::test]
    async fn body_timeout_is_typed() {
        let partial_body = b"HTTP/1.1 200 OK\r\ncontent-type: application/json\r\ncontent-length: 64\r\n\r\n{\"Ok\"";
        let mut client = client(serve_once(partial_body).await).await;
        let req = VoteRequest::new(Vote::new(1, SENDER), None);

        let err = client.vote(req, option()).await.unwrap_err();
        assert_eq!(err, RPCError::Timeout(timeout(RPCTypes::Vote)));
    }

    /// A snapshot whose deadline expires returns a `Timeout` for `InstallSnapshot`.
    #[tokio::test]
    async fn snapshot_timeout_is_typed() {
        let mut client = client(serve_once(b"").await).await;
        let snapshot = Snapshot {
            meta: SnapshotMeta::default(),
            snapshot: Cursor::new(vec![1, 2, 3]),
        };

        let res = client.full_snapshot(Vote::new_committed(1, SENDER), snapshot, pending(), option()).await;
        assert_eq!(
            res.unwrap_err(),
            StreamingError::Timeout(timeout(RPCTypes::InstallSnapshot))
        );
    }

    /// A refused connection is an unreachable node, not a timeout.
    #[tokio::test]
    async fn refused_connection_is_unreachable() {
        let addr = {
            let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
            listener.local_addr().unwrap().to_string()
        };
        let mut client = client(addr).await;
        let req = VoteRequest::new(Vote::new(1, SENDER), None);

        let err = client.pre_vote(req, option()).await.unwrap_err();
        assert!(matches!(err, RPCError::Unreachable(_)), "{err:?}");
    }

    /// A complete response that is not JSON is a network error, not a timeout.
    #[tokio::test]
    async fn invalid_json_is_network_error() {
        let response = b"HTTP/1.1 200 OK\r\ncontent-type: application/json\r\ncontent-length: 8\r\n\r\nnot json";
        let mut client = client(serve_once(response).await).await;
        let req = TransferLeaderRequest::new(Vote::new_committed(1, SENDER), 3, None);

        let err = client.transfer_leader(req, option()).await.unwrap_err();
        assert!(matches!(err, RPCError::Network(_)), "{err:?}");
    }
}
