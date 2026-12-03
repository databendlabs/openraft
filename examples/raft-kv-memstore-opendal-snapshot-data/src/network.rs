use std::future::Future;

use openraft::BasicNode;
use openraft::OptionalSend;
use openraft::RaftNetworkFactory;
use openraft::async_runtime::Select2;
use openraft::errors::ReplicationClosed;
use openraft::network::RPCOption;
use openraft::network::v2::RaftNetworkV2;
use openraft::type_config::TypeConfigExt;

use crate::NodeId;
use crate::TypeConfig;
use crate::append_reply::AppendReply;
use crate::router::Router;
use crate::typ::*;

pub struct Connection {
    router: Router,
    target: NodeId,
}

impl RaftNetworkFactory<TypeConfig> for Router {
    type Network = Connection;

    async fn new_client(&mut self, target: NodeId, _node: &BasicNode) -> Self::Network {
        Connection {
            router: self.clone(),
            target,
        }
    }
}

impl RaftNetworkV2<TypeConfig> for Connection {
    type SnapshotData = crate::SnapshotData;

    async fn append_entries(
        &mut self,
        req: AppendEntriesRequest,
        _option: RPCOption,
    ) -> Result<AppendResult, RPCError> {
        let reply: AppendReply<TypeConfig> = self.router.send(self.target, "/raft/append", req).await?;
        Ok(AppendResult::from(reply))
    }

    /// A real application should replace this method with customized implementation.
    async fn full_snapshot(
        &mut self,
        vote: Vote,
        snapshot: Snapshot,
        cancel: impl Future<Output = ReplicationClosed> + OptionalSend + 'static,
        _option: RPCOption,
    ) -> Result<SnapshotResponse, StreamingError> {
        let send = self.router.send(self.target, "/raft/snapshot", (vote, snapshot.meta, snapshot.snapshot));

        // Once replication closes, stop waiting for the reply. The target may already hold the
        // request and may still install the snapshot.
        match TypeConfig::select2(cancel, send).await {
            Select2::First(closed) => Err(StreamingError::Closed(closed)),
            Select2::Second(resp) => Ok(resp?),
        }
    }

    async fn vote(&mut self, req: VoteRequest, _option: RPCOption) -> Result<VoteResponse, RPCError> {
        let resp = self.router.send(self.target, "/raft/vote", req).await?;
        Ok(resp)
    }

    async fn pre_vote(&mut self, req: VoteRequest, _option: RPCOption) -> Result<VoteResponse, RPCError> {
        let resp = self.router.send(self.target, "/raft/pre-vote", req).await?;
        Ok(resp)
    }
}

#[cfg(test)]
mod tests {
    use std::future::pending;
    use std::time::Duration;

    use futures::StreamExt;
    use futures::channel::mpsc;
    use futures::channel::oneshot;
    use openraft::errors::ReplicationClosed;
    use openraft::network::RPCOption;
    use openraft::network::v2::RaftNetworkV2;
    use openraft::type_config::TypeConfigExt;

    use super::Connection;
    use crate::TypeConfig;
    use crate::decode;
    use crate::encode;
    use crate::router::Router;
    use crate::typ::*;

    /// A delivered snapshot returns the response that the target sends back.
    #[test]
    fn full_snapshot_returns_the_target_response() {
        TypeConfig::run(async {
            let (tx, mut rx) = mpsc::channel(1);
            let router = Router::default();
            router.targets.lock().unwrap().insert(2, tx);
            let mut connection = Connection { router, target: 2 };

            tracing::info!("--- send a snapshot to node 2, which answers with its own vote");
            {
                let snapshot = Snapshot {
                    meta: SnapshotMeta::default(),
                    snapshot: "snapshot-1".to_string(),
                };
                let target = async move {
                    let (path, payload, resp_tx) = rx.next().await.unwrap();
                    let resp: Result<SnapshotResponse, RaftError> = Ok(SnapshotResponse::new(Vote::new(4, 2)));
                    resp_tx.send(encode(resp)).unwrap();
                    (path, payload)
                };
                let send = connection.full_snapshot(
                    Vote::new_committed(3, 1),
                    snapshot,
                    pending(),
                    RPCOption::new(Duration::from_secs(60)),
                );

                let (resp, (path, payload)) = futures::join!(send, target);

                assert_eq!(SnapshotResponse::new(Vote::new(4, 2)), resp.unwrap());
                assert_eq!("/raft/snapshot", path);
                let (vote, meta, data): (Vote, SnapshotMeta, SnapshotData) = decode(&payload);
                assert_eq!(Vote::new_committed(3, 1), vote);
                assert_eq!(SnapshotMeta::default(), meta);
                assert_eq!("snapshot-1", data);
            }
        });
    }

    /// Closing replication while the reply is pending returns `Closed` and drops the reply wait.
    #[test]
    fn full_snapshot_returns_closed_while_the_reply_is_pending() {
        TypeConfig::run(async {
            let (tx, mut rx) = mpsc::channel(1);
            let router = Router::default();
            router.targets.lock().unwrap().insert(2, tx);
            let mut connection = Connection { router, target: 2 };
            let (held_tx, held_rx) = oneshot::channel();

            tracing::info!("--- close replication once node 2 holds the request without answering");
            {
                let snapshot = Snapshot {
                    meta: SnapshotMeta::default(),
                    snapshot: "snapshot-1".to_string(),
                };
                let cancel = async move {
                    let (path, _payload, resp_tx) = rx.next().await.unwrap();
                    held_tx.send((path, resp_tx)).unwrap();
                    ReplicationClosed::new("closed by the test")
                };
                let send = connection.full_snapshot(
                    Vote::new_committed(3, 1),
                    snapshot,
                    cancel,
                    RPCOption::new(Duration::from_secs(60)),
                );

                let resp = TypeConfig::timeout(Duration::from_secs(10), send).await;

                let resp = resp.expect("full_snapshot() must return once replication closes");
                assert_eq!(
                    StreamingError::Closed(ReplicationClosed::new("closed by the test")),
                    resp.unwrap_err()
                );
            }

            tracing::info!("--- node 1 no longer waits for the reply that node 2 holds");
            {
                let (path, resp_tx) = held_rx.await.unwrap();
                assert_eq!("/raft/snapshot", path);
                assert!(resp_tx.is_canceled());
            }
        });
    }
}
