use std::sync::Arc;

use crate::ReadError;
use crate::StateMachineStore;
use crate::app::App;
use crate::typ::*;

/// Read `key` from this node's state machine, without asking a leader.
///
/// The inner `Result` is the JSON reply; a [`ReadError`] is answered with a server error.
pub async fn read(app: Arc<App>, key: String) -> Result<Result<types_kv::Response, Infallible>, ReadError> {
    let value = get(&app, key).await?;

    Ok(Ok(types_kv::Response { value }))
}

/// Read `key` on the leader after it confirms its leadership and applies every committed entry.
///
/// A refusal such as `ForwardToLeader` is the JSON reply; a [`ReadError`] is answered with a
/// server error.
pub async fn linearizable_read(
    app: Arc<App>,
    key: String,
) -> Result<Result<types_kv::Response, LinearizableReadError>, ReadError> {
    match app.ensure_linearizable().await {
        Ok(()) => {}
        Err(RaftError::APIError(e)) => return Ok(Err(e)),
        Err(RaftError::Fatal(fatal)) => return Err(ReadError::Fatal(fatal)),
    }
    let value = get(&app, key).await?;

    Ok(Ok(types_kv::Response { value }))
}

/// Raft owns the state machine, so a read runs on the state-machine worker.
async fn get(app: &App, key: String) -> Result<Option<types_kv::VersionedValue>, ReadError> {
    let read = app.raft.with_state_machine(move |sm: &mut StateMachineStore| Box::pin(async move { sm.get(&key) }));
    let value = read.await.map_err(ReadError::Fatal)?;
    value.map_err(ReadError::StateMachine)
}
