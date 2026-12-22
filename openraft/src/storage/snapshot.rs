use std::fmt;

use openraft_macros::since;

use crate::base::OptionalSend;
use crate::membership::RaftMembership;
use crate::storage::SnapshotMeta;
use crate::timestamp::RaftTimestamp;
use crate::vote::RaftCommittedLeaderId;

/// The data associated with the current snapshot.
///
/// `T` is the timestamp type of the config. It defaults to
/// [`NoTimestamp`](crate::impls::NoTimestamp), so `Snapshot<CLID, Mem, SD>` names the snapshot of a
/// config without timestamps.
#[since(
    version = "0.10.3",
    change = "added the timestamp type `T`, which defaults to `NoTimestamp`"
)]
#[since(version = "0.10.0", change = "from `Snapshot<C>` to `Snapshot<CLID, Mem, SD>`")]
#[since(version = "0.10.0", change = "SnapshotData without Box")]
#[derive(Debug, Clone)]
pub struct Snapshot<CLID, Mem, SD, T = crate::impls::NoTimestamp>
where
    CLID: RaftCommittedLeaderId,
    Mem: RaftMembership,
    SD: OptionalSend + 'static,
    T: RaftTimestamp,
{
    /// metadata of a snapshot
    pub meta: SnapshotMeta<CLID, Mem, T>,

    /// A read handle to the associated snapshot.
    pub snapshot: SD,
}

impl<CLID, Mem, SD, T> Snapshot<CLID, Mem, SD, T>
where
    CLID: RaftCommittedLeaderId,
    Mem: RaftMembership,
    SD: OptionalSend + 'static,
    T: RaftTimestamp,
{
    #[allow(dead_code)]
    pub(crate) fn new(meta: SnapshotMeta<CLID, Mem, T>, snapshot: SD) -> Self {
        Self { meta, snapshot }
    }
}

impl<CLID, Mem, SD, T> fmt::Display for Snapshot<CLID, Mem, SD, T>
where
    CLID: RaftCommittedLeaderId,
    Mem: RaftMembership,
    SD: OptionalSend + 'static,
    T: RaftTimestamp,
{
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "Snapshot{{meta: {}}}", self.meta)
    }
}

#[cfg(test)]
mod tests {
    use super::Snapshot;
    use crate::engine::testing::UTConfig;
    use crate::engine::testing::log_id;
    use crate::type_config::alias::SnapshotMetaOf;

    #[test]
    fn test_display() {
        let meta = SnapshotMetaOf::<UTConfig> {
            last_log_id: Some(log_id(1, 2, 3)),
            ..Default::default()
        };
        let snapshot = Snapshot::new(meta.clone(), ());
        assert_eq!(format!("Snapshot{{meta: {}}}", meta), snapshot.to_string());
    }
}
