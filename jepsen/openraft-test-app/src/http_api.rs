use std::collections::BTreeMap;
use std::collections::BTreeSet;
use std::io;
use std::sync::Arc;

use openraft::alias::ErrorSourceOf;
use openraft::async_runtime::WatchReceiver;
use openraft::errors::MembershipError;
use openraft::errors::decompose::DecomposeResult;

use crate::StateMachineStore;
use crate::app::App;
use crate::read_error::ReadError;
use crate::typ::*;

pub async fn read(app: Arc<App>, key: String) -> Result<types_kv::Response, RaftError<ReadError>> {
    let value = get(&app, key).await?;

    Ok(types_kv::Response { value })
}

pub async fn linearizable_read(app: Arc<App>, key: String) -> Result<types_kv::Response, RaftError<ReadError>> {
    app.ensure_linearizable().await.map_err(|error| match error {
        RaftError::APIError(error) => RaftError::APIError(ReadError::LinearizableRead(error)),
        RaftError::Fatal(fatal) => RaftError::Fatal(fatal),
    })?;

    let value = get(&app, key).await?;

    Ok(types_kv::Response { value })
}

/// Read through the worker so snapshot installation cannot leave a stale database handle.
async fn get(app: &App, key: String) -> Result<Option<types_kv::VersionedValue>, RaftError<ReadError>> {
    let read = app.raft.with_state_machine(move |sm: &mut StateMachineStore| Box::pin(async move { sm.get(&key) }));
    read_reply(read.await)
}

/// Turn the worker's answer into a read result: a missing key is `Ok(None)`, a worker that cannot
/// answer because it or Raft stopped is the [`Fatal`] error, and a failed database read is
/// [`ReadError::StateMachineRead`], which leaves Raft running.
fn read_reply(
    read: Result<io::Result<Option<types_kv::VersionedValue>>, Fatal>,
) -> Result<Option<types_kv::VersionedValue>, RaftError<ReadError>> {
    let value = read?;
    value.map_err(|error| RaftError::APIError(ReadError::StateMachineRead(error.to_string())))
}

/// Ask this node, if it leads, to hand leadership to `to`. A non-leader ignores the request, so
/// the caller observes the outcome in the metrics.
pub async fn transfer_leader(app: Arc<App>, to: crate::NodeId) -> Result<(), Fatal> {
    app.raft.trigger().transfer_leader(to).await
}

/// Append one explicit membership, allowing a test to separate joint and final entries.
pub(crate) async fn append_membership(
    app: Arc<App>,
    configs: Vec<BTreeSet<crate::NodeId>>,
) -> Result<ClientWriteResponse, ClientWriteError> {
    let metrics = app.raft.metrics().borrow_watched().clone();
    let nodes = metrics
        .membership_config
        .membership()
        .nodes()
        .map(|(id, node)| (id.clone(), node.clone()))
        .collect::<BTreeMap<_, _>>();
    let membership = openraft::Membership::new(configs, nodes);
    let membership = membership.map_err(|error| {
        let membership_error = MembershipError::<_, ErrorSourceOf<TypeConfig>>::from(error);
        let change_error = membership_error.into();
        ClientWriteError::ChangeMembershipError(change_error)
    })?;
    app.raft.append_membership(membership, openraft::EntryPayload::Blank, []).await.decompose().unwrap()
}

#[cfg(test)]
mod tests {
    use std::io;

    use super::read_reply;
    use crate::read_error::ReadError;
    use crate::typ::*;

    #[test]
    fn missing_key_is_an_empty_value() {
        let reply = read_reply(Ok(Ok(None))).unwrap();
        assert_eq!(None, reply);
    }

    #[test]
    fn stopped_worker_is_fatal() {
        let error = read_reply(Err(Fatal::Stopped)).unwrap_err();
        assert_eq!(Some(&Fatal::Stopped), error.fatal());
    }

    #[test]
    fn failed_database_read_is_an_api_error() {
        let failure = io::Error::other("disk failed");
        let error = read_reply(Ok(Err(failure))).unwrap_err();
        let Some(ReadError::StateMachineRead(message)) = error.api_error() else {
            panic!("expected a state machine read error, got {error:?}");
        };
        assert_eq!("disk failed", message);
    }
}
