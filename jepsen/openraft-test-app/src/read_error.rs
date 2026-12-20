use app_http::FollowerReadError;
use serde::Serialize;

use crate::TypeConfig;
use crate::typ::LinearizableReadError;

/// Why a read endpoint returned no value while Raft keeps running.
///
/// A reply carries it in the `Err` arm of its JSON. A stopped Raft is not one of these: the route
/// answers it with `500 Internal Server Error`.
#[derive(Debug, Serialize)]
pub enum ReadError {
    /// The state machine database failed to read the key; the text is the database error.
    StateMachineRead(String),

    /// The leader did not authorize a follower read, or this node did not apply the read log ID
    /// in time. Only `/follower_read` returns it, as `{"FollowerRead": ...}`.
    FollowerRead(FollowerReadError<TypeConfig>),

    /// This node cannot serve a linearizable read.
    ///
    /// Only `/linearizable_read` and `/lease_read` return it. Its JSON is that of the
    /// [`LinearizableReadError`] alone, such as `{"ForwardToLeader": ...}`, so a client tells
    /// these errors apart by the same variant names as before. Serde requires an untagged
    /// variant to come last.
    #[serde(untagged)]
    LinearizableRead(LinearizableReadError),
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::ReadError;
    use crate::typ::ForwardToLeader;
    use crate::typ::LinearizableReadError;

    #[test]
    fn linearizable_read_error_keeps_its_json() {
        let error = LinearizableReadError::ForwardToLeader(ForwardToLeader::empty());
        let expected = serde_json::to_value(&error).unwrap();
        let actual = serde_json::to_value(ReadError::LinearizableRead(error)).unwrap();
        assert_eq!(expected, actual);
        assert!(actual.get("ForwardToLeader").is_some());
    }

    #[test]
    fn follower_read_error_names_its_variant() {
        let error = ReadError::FollowerRead(app_http::FollowerReadError::NoLeader);
        let actual = serde_json::to_value(error).unwrap();
        assert_eq!(json!({ "FollowerRead": "NoLeader" }), actual);
    }

    #[test]
    fn state_machine_read_error_names_its_variant() {
        let error = ReadError::StateMachineRead("disk failed".to_string());
        let actual = serde_json::to_value(error).unwrap();
        assert_eq!(json!({ "StateMachineRead": "disk failed" }), actual);
    }
}
