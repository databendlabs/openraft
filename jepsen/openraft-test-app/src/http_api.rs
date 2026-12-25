use std::collections::BTreeMap;
use std::collections::BTreeSet;
use std::io;
use std::sync::Arc;
use std::time::Duration;

use app_http::FollowerReadError;
use openraft::ReadPolicy;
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

/// How long a follower read may wait for the leader's answer and for this node to apply the read
/// log ID. It is shorter than the 5-second request timeout of the Jepsen client, `client.clj`, so
/// the client receives this node's error instead of its own timeout.
const FOLLOWER_READ_TIMEOUT: Duration = Duration::from_secs(3);

pub async fn linearizable_read(app: Arc<App>, key: String) -> Result<types_kv::Response, RaftError<ReadError>> {
    app.ensure_linearizable().await.map_err(linearizable_read_error)?;

    let value = get(&app, key).await?;

    Ok(types_kv::Response { value })
}

/// Read on the leader with [`ReadPolicy::LeaseRead`]: while its lease holds, the leader serves the
/// read without a heartbeat round. An expired lease fails the read with `QuorumNotEnough`.
pub async fn lease_read(app: Arc<App>, key: String) -> Result<types_kv::Response, RaftError<ReadError>> {
    app.raft.ensure_linearizable(ReadPolicy::LeaseRead).await.map_err(linearizable_read_error)?;

    let value = get(&app, key).await?;

    Ok(types_kv::Response { value })
}

/// Read on this node, which may be a follower: the leader authorizes the read with `ReadIndex`,
/// and this node waits until it applies the read log ID; see
/// [`App::ensure_follower_read_ready`](app_http::App::ensure_follower_read_ready).
pub async fn follower_read(app: Arc<App>, key: String) -> Result<types_kv::Response, RaftError<ReadError>> {
    app.ensure_follower_read_ready(FOLLOWER_READ_TIMEOUT).await.map_err(follower_read_error)?;

    let value = get(&app, key).await?;

    Ok(types_kv::Response { value })
}

fn linearizable_read_error(error: RaftError<LinearizableReadError>) -> RaftError<ReadError> {
    match error {
        RaftError::APIError(error) => RaftError::APIError(ReadError::LinearizableRead(error)),
        RaftError::Fatal(fatal) => RaftError::Fatal(fatal),
    }
}

/// A stopped Raft is the [`Fatal`] error of every read endpoint; any other reason is
/// [`ReadError::FollowerRead`].
fn follower_read_error(error: FollowerReadError<TypeConfig>) -> RaftError<ReadError> {
    match error {
        FollowerReadError::Fatal(fatal) => RaftError::Fatal(fatal),
        error => RaftError::APIError(ReadError::FollowerRead(error)),
    }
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
        .membership
        .last
        .iter()
        .flat_map(|entry| entry.payload.nodes())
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

    use app_http::FollowerReadError;

    use super::follower_read_error;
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

    #[test]
    fn stopped_raft_fails_a_follower_read_as_fatal() {
        let error = follower_read_error(FollowerReadError::Fatal(Fatal::Stopped));
        assert_eq!(Some(&Fatal::Stopped), error.fatal());
    }

    #[test]
    fn refused_follower_read_is_an_api_error() {
        let error = follower_read_error(FollowerReadError::NoLeader);
        let Some(ReadError::FollowerRead(FollowerReadError::NoLeader)) = error.api_error() else {
            panic!("expected a follower read error, got {error:?}");
        };
    }
}
