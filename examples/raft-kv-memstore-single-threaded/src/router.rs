use std::cell::RefCell;
use std::collections::BTreeMap;
use std::rc::Rc;

use futures::SinkExt;
use futures::channel::oneshot;
use openraft::error::RemoteError;
use openraft::error::Unreachable;

use crate::NodeId;
use crate::app::RequestTx;
use crate::decode;
use crate::encode;
use crate::typ::RPCError;
use crate::typ::RaftError;

/// Simulate a network router.
#[derive(Clone, Default)]
pub struct Router {
    pub targets: Rc<RefCell<BTreeMap<NodeId, RequestTx>>>,
}

impl Router {
    /// Send request `Req` to target node `to`, and wait for response `Result<Resp, E>`.
    ///
    /// A target that is not registered, whose inbox is closed, or that drops the request without
    /// replying returns [`RPCError::Unreachable`] with a message that names `to` and `path`. An
    /// API error that the target replies with returns [`RPCError::RemoteError`], and a fatal error
    /// returns [`RPCError::Unreachable`].
    pub async fn send<Req, Resp, E>(&self, to: NodeId, path: &str, req: Req) -> Result<Resp, RPCError<E>>
    where
        Req: serde::Serialize,
        Result<Resp, RaftError<E>>: serde::de::DeserializeOwned,
        E: std::error::Error,
    {
        let (resp_tx, resp_rx) = oneshot::channel();

        let encoded_req = encode(req);
        tracing::debug!("send to: {}, {}, {}", to, path, encoded_req);

        let mut tx = {
            let targets = self.targets.borrow();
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

        let res = decode::<Result<Resp, RaftError<E>>>(&resp_str);
        match res {
            Ok(r) => Ok(r),
            Err(e) => match e {
                RaftError::APIError(x) => Err(RPCError::RemoteError(RemoteError::new(to, x))),
                RaftError::Fatal(f) => Err(RPCError::Unreachable(Unreachable::new(&f))),
            },
        }
    }
}
