use std::sync::Arc;
use std::sync::Mutex;

use crate::RaftTypeConfig;
use crate::errors::ReplicationClosed;
use crate::replication::inflight_append_queue::InflightAppendQueue;
use crate::replication::stream_state::StreamState;
use crate::storage::RaftLogStorage;
use crate::type_config::alias::MutexOf;
use crate::type_config::alias::WatchReceiverOf;

/// Context passed through the AppendEntries request stream.
///
/// This struct is used with `futures_util::stream::unfold` to generate
/// AppendEntries requests. It holds both the mutable state for reading
/// log entries and a queue for tracking in-flight requests.
pub(crate) struct StreamContext<C, LS>
where
    C: RaftTypeConfig,
    LS: RaftLogStorage<C>,
{
    /// Closed when this stream_append session ends, even if the transport keeps polling.
    pub(crate) session_rx: WatchReceiverOf<C, ()>,

    /// The state for generating the next request, which only this session's request stream uses.
    pub(crate) stream_state: StreamState<C, LS>,

    /// Tracks in-flight requests for RTT measurement.
    pub(crate) inflight_append_queue: Arc<Mutex<InflightAppendQueue<C>>>,

    /// Fatal error found while generating the request stream.
    pub(crate) fatal_error: Arc<MutexOf<C, Option<ReplicationClosed>>>,
}
