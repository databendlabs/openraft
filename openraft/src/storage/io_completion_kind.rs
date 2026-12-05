/// How RaftCore handles a successful [`Notification::LocalIO`](crate::core::notification::Notification::LocalIO).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum IOCompletionKind {
    /// A log-store append completed. RaftCore can record the entries' persistence time.
    AppendEntries,
    /// A saved vote, matching log, or installed snapshot can advance the flushed I/O position.
    UpdateIOProgress,
}
