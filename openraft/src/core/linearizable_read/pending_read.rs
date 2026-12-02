use crate::RaftTypeConfig;
use crate::core::raft_msg::ClientReadTx;
use crate::raft::linearizable_read::Linearizer;
use crate::type_config::alias::InstantOf;

/// A linearizable read waiting for the quorum-acknowledgement clock to satisfy its threshold.
pub(crate) struct PendingRead<C>
where C: RaftTypeConfig
{
    /// The deadline for responding to this read request.
    ///
    /// `None` when the wait ends beyond the range of the runtime's clock. Such a read never
    /// expires: only a qualifying quorum acknowledgement or the loss of leadership answers it.
    pub(super) deadline: Option<InstantOf<C>>,

    /// The Linearizer to send back to the client.
    pub(super) linearizer: Linearizer<C>,

    /// The channel to send the linearizer back to the client.
    pub(super) response_tx: ClientReadTx<C>,
}

impl<C> PendingRead<C>
where C: RaftTypeConfig
{
    pub(crate) fn new(deadline: Option<InstantOf<C>>, linearizer: Linearizer<C>, response_tx: ClientReadTx<C>) -> Self {
        Self {
            deadline,
            linearizer,
            response_tx,
        }
    }
}
