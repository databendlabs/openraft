use std::fmt;

use crate::RaftTypeConfig;
use crate::progress::entry::ProgressEntry;

/// Replication progress state for a single target node.
#[derive(Debug)]
#[derive(PartialEq, Eq)]
pub(crate) struct TargetProgress<C: RaftTypeConfig> {
    /// The node info of the replication target.
    pub(crate) target_node: C::Node,

    /// The current replication progress to this target. Its `id` is the target's node ID.
    pub(crate) progress: ProgressEntry<C>,
}

impl<C> fmt::Display for TargetProgress<C>
where C: RaftTypeConfig
{
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "TargetProgress({}={})", self.progress.id, self.progress)
    }
}

#[cfg(test)]
mod tests {
    use super::TargetProgress;
    use crate::engine::testing::UTConfig;
    use crate::progress::entry::ProgressEntry;
    use crate::progress::stream_id::StreamId;

    #[test]
    fn test_display() {
        let target = TargetProgress::<UTConfig> {
            target_node: (),
            progress: ProgressEntry::empty(2, StreamId::new(3), 20),
        };
        assert_eq!(
            "TargetProgress(2={P(StreamId(3))[None, 20), inflight:None})",
            target.to_string()
        );
    }
}
