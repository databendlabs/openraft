/// Which fields a successful I/O completion can advance in [`IOCompletions`](crate::storage::IOCompletions).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum IOCompletionKind {
    /// A log-store append completed. RaftCore can record the entries' persistence time.
    AppendEntries,
    /// A saved vote, matching log, or installed snapshot can advance the flushed I/O position.
    UpdateIOProgress,
}
