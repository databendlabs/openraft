use std::fmt;

use openraft_macros::since;

use crate::base::OptionalSend;
use crate::membership::RaftMembership;
use crate::storage::SnapshotMeta;
use crate::timestamp::RaftTimestamp;
use crate::vote::RaftCommittedLeaderId;

/// The data associated with the current snapshot.
#[since(
    version = "0.10.3",
    change = "from `Snapshot<CLID, Mem, SD>` to `Snapshot<CLID, Mem, T, SD>`"
)]
#[since(version = "0.10.0", change = "from `Snapshot<C>` to `Snapshot<CLID, Mem, SD>`")]
#[since(version = "0.10.0", change = "SnapshotData without Box")]
#[derive(Debug, Clone)]
pub struct Snapshot<CLID, Mem, T, SD>
where
    CLID: RaftCommittedLeaderId,
    Mem: RaftMembership,
    T: RaftTimestamp,
    SD: OptionalSend + 'static,
{
    /// metadata of a snapshot
    pub meta: SnapshotMeta<CLID, Mem, T>,

    /// A read handle to the associated snapshot.
    pub snapshot: SD,
}

impl<CLID, Mem, T, SD> Snapshot<CLID, Mem, T, SD>
where
    CLID: RaftCommittedLeaderId,
    Mem: RaftMembership,
    T: RaftTimestamp,
    SD: OptionalSend + 'static,
{
    #[allow(dead_code)]
    pub(crate) fn new(meta: SnapshotMeta<CLID, Mem, T>, snapshot: SD) -> Self {
        Self { meta, snapshot }
    }
}

impl<CLID, Mem, T, SD> fmt::Display for Snapshot<CLID, Mem, T, SD>
where
    CLID: RaftCommittedLeaderId,
    Mem: RaftMembership,
    T: RaftTimestamp,
    SD: OptionalSend + 'static,
{
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "Snapshot{{meta: {}}}", self.meta)
    }
}
