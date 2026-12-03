use crate::RaftTypeConfig;
use crate::raft::responder::core_responder::CoreResponder;
use crate::type_config::alias::LogIdOf;

/// A range of committed entries that the state-machine worker applies with one `apply()` call.
///
/// It holds no entry: the feeder reads the entries of the range in chunks, and `apply()` takes
/// them as they arrive.
pub(crate) struct ApplyBatch<C>
where C: RaftTypeConfig
{
    /// The first log id to apply, inclusive.
    pub(crate) first: LogIdOf<C>,

    /// The last log id to apply, inclusive.
    pub(crate) last: LogIdOf<C>,

    /// Client responders as `(log_index, responder)` pairs, sorted by log index.
    pub(crate) client_resp_channels: Vec<(u64, CoreResponder<C>)>,
}

impl<C> ApplyBatch<C>
where C: RaftTypeConfig
{
    pub(crate) fn new(first: LogIdOf<C>, last: LogIdOf<C>, client_resp_channels: Vec<(u64, CoreResponder<C>)>) -> Self {
        Self {
            first,
            last,
            client_resp_channels,
        }
    }

    /// The index of the first entry, inclusive.
    pub(crate) fn since(&self) -> u64 {
        self.first.index()
    }

    /// The index after the last entry, exclusive.
    pub(crate) fn end(&self) -> u64 {
        self.last.index() + 1
    }

    /// Append `next`, a batch that starts at [`Self::end`], with its responders.
    pub(crate) fn extend(&mut self, next: ApplyBatch<C>) {
        debug_assert_eq!(self.end(), next.since(), "an extension continues the batch");
        self.last = next.last;
        self.client_resp_channels.extend(next.client_resp_channels);
    }
}
