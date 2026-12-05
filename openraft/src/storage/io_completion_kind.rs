/// The operation that reported local vote or log I/O progress.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum IOCompletionKind {
    /// Storage flushed newly appended log entries.
    LogAppend,
    /// A vote write, snapshot installation, or confirmation of logs already stored.
    Progress,
}
