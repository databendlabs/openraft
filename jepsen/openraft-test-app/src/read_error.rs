use serde::Serialize;

use crate::typ::LinearizableReadError;

/// Why a read endpoint returned no value while Raft keeps running.
///
/// A reply carries it in the `Err` arm of its JSON. A stopped Raft is not one of these: the route
/// answers it with `500 Internal Server Error`.
#[derive(Debug, Serialize)]
pub enum ReadError {
    /// The state machine database failed to read the key; the text is the database error.
    StateMachineRead(String),

    /// This node cannot serve a linearizable read.
    ///
    /// Only `/linearizable_read` returns it. Its JSON is that of the [`LinearizableReadError`]
    /// alone, such as `{"ForwardToLeader": ...}`, so a client tells these errors apart by the
    /// same variant names as before.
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
    fn state_machine_read_error_names_its_variant() {
        let error = ReadError::StateMachineRead("disk failed".to_string());
        let actual = serde_json::to_value(error).unwrap();
        assert_eq!(json!({ "StateMachineRead": "disk failed" }), actual);
    }
}
