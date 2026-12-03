use std::collections::BTreeMap;
use std::sync::Arc;
use std::sync::Mutex;

use futures::SinkExt;
use futures::channel::oneshot;
use openraft::errors::Unreachable;

use crate::NodeId;
use crate::TypeConfig;
use crate::app::RequestTx;
use crate::decode;
use crate::encode;
use crate::typ::RaftError;

/// Simulate a network router.
#[derive(Clone, Default)]
pub struct Router {
    pub targets: Arc<Mutex<BTreeMap<NodeId, RequestTx>>>,
}

impl Router {
    /// Send request `Req` to target node `to`, and wait for response `Result<Resp, RaftError>`.
    ///
    /// A target that is not registered, whose inbox is closed, or that drops the request without
    /// replying returns an [`Unreachable`] error that names `to` and `path`. An error that the
    /// target replies with also returns an [`Unreachable`] error.
    pub async fn send<Req, Resp>(&self, to: NodeId, path: &str, req: Req) -> Result<Resp, Unreachable<TypeConfig>>
    where
        Req: serde::Serialize,
        Result<Resp, RaftError>: serde::de::DeserializeOwned,
    {
        let (resp_tx, resp_rx) = oneshot::channel();

        let encoded_req = encode(req);
        tracing::debug!("send to: {}, {}, {}", to, path, encoded_req);

        let mut tx = {
            let targets = self.targets.lock().unwrap();
            let tx = targets.get(&to).ok_or_else(|| {
                Unreachable::from_string(format!(
                    "cannot send {} to node {}: the node is not registered",
                    path, to
                ))
            })?;
            tx.clone()
        };

        tx.send((path.to_string(), encoded_req, resp_tx))
            .await
            .map_err(|e| Unreachable::from_string(format!("cannot send {} to node {}: {}", path, to, e)))?;

        let resp_str = resp_rx.await.map_err(|_| {
            Unreachable::from_string(format!("node {} dropped the {} request without a reply", to, path))
        })?;
        tracing::debug!("resp from: {}, {}, {}", to, path, resp_str);

        let res = decode::<Result<Resp, RaftError>>(&resp_str);
        res.map_err(|e| Unreachable::new(&e))
    }
}

#[cfg(test)]
mod tests {
    use futures::StreamExt;
    use futures::channel::mpsc;
    use openraft::errors::Unreachable;
    use openraft::type_config::TypeConfigExt;

    use super::Router;
    use crate::TypeConfig;
    use crate::encode;
    use crate::typ::Fatal;
    use crate::typ::RaftError;

    /// A request to a node without a registered inbox returns `Unreachable`.
    #[test]
    fn send_to_an_unregistered_node_returns_unreachable() {
        TypeConfig::run(async {
            let router = Router::default();

            tracing::info!("--- send to node 2, which never registered an inbox");
            {
                let res = router.send::<_, String>(2, "/app/read", "foo").await;

                assert_eq!(
                    "Unreachable node: cannot send /app/read to node 2: the node is not registered",
                    res.unwrap_err().to_string()
                );
            }
        });
    }

    /// A request to a node whose inbox is closed returns `Unreachable`.
    #[test]
    fn send_to_a_closed_inbox_returns_unreachable() {
        TypeConfig::run(async {
            let (tx, rx) = mpsc::channel(1);
            let router = Router::default();
            router.targets.lock().unwrap().insert(2, tx);

            tracing::info!("--- close the inbox of node 2, then send to it");
            {
                drop(rx);

                let res = router.send::<_, String>(2, "/app/read", "foo").await;

                assert_eq!(
                    "Unreachable node: cannot send /app/read to node 2: send failed because receiver is gone",
                    res.unwrap_err().to_string()
                );
            }
        });
    }

    /// A request that the node drops without replying returns `Unreachable`.
    #[test]
    fn send_without_a_reply_returns_unreachable() {
        TypeConfig::run(async {
            let (tx, mut rx) = mpsc::channel(1);
            let router = Router::default();
            router.targets.lock().unwrap().insert(2, tx);

            tracing::info!("--- node 2 takes the request and drops it without a reply");
            {
                let target = async move {
                    let (_path, _payload, resp_tx) = rx.next().await.unwrap();
                    drop(resp_tx);
                };

                let (res, ()) = futures::join!(router.send::<_, String>(2, "/app/read", "foo"), target);

                assert_eq!(
                    "Unreachable node: node 2 dropped the /app/read request without a reply",
                    res.unwrap_err().to_string()
                );
            }
        });
    }

    /// A registered node's reply is returned: a value as `Ok`, and an error as `Unreachable`.
    #[test]
    fn send_returns_the_reply_of_a_registered_node() {
        TypeConfig::run(async {
            let (tx, mut rx) = mpsc::channel(1);
            let router = Router::default();
            router.targets.lock().unwrap().insert(2, tx);

            tracing::info!("--- node 2 replies with a value");
            {
                let target = async {
                    let (path, _payload, resp_tx) = rx.next().await.unwrap();
                    let resp: Result<String, RaftError> = Ok("bar".to_string());
                    resp_tx.send(encode(resp)).unwrap();
                    path
                };

                let (res, path) = futures::join!(router.send::<_, String>(2, "/app/read", "foo"), target);

                assert_eq!("bar", res.unwrap());
                assert_eq!("/app/read", path);
            }

            tracing::info!("--- node 2 replies with an error");
            {
                let remote_err: RaftError = RaftError::Fatal(Fatal::Stopped);
                let target = async {
                    let (_path, _payload, resp_tx) = rx.next().await.unwrap();
                    let resp: Result<String, RaftError> = Err(remote_err.clone());
                    resp_tx.send(encode(resp)).unwrap();
                };

                let (res, ()) = futures::join!(router.send::<_, String>(2, "/app/read", "foo"), target);

                assert_eq!(
                    Unreachable::<TypeConfig>::new(&remote_err).to_string(),
                    res.unwrap_err().to_string()
                );
            }
        });
    }
}
