use std::fmt;
use std::fmt::Formatter;

use display_more::DisplayOptionExt;

use crate::RaftTypeConfig;
use crate::core::ApplyResult;
use crate::type_config::alias::SnapshotMetaOf;

/// The result of a successful state machine command.
#[derive(Debug, PartialEq, Eq)]
pub(crate) enum Response<C>
where C: RaftTypeConfig
{
    /// Snapshot building completed or was deferred.
    ///
    /// - `Some(meta)`: Snapshot was successfully built with the given metadata.
    /// - `None`: State machine deferred snapshot creation via `try_create_snapshot_builder()`.
    BuildSnapshotDone(Option<SnapshotMetaOf<C>>),

    /// A full snapshot is installed.
    ///
    /// The state machine task publishes the snapshot's `LogIOId` on the local I/O completion
    /// watch before sending this response. RaftCore reads the watch independently, as `LocalIO`,
    /// to advance log I/O progress. RaftCore uses this metadata to advance apply and snapshot
    /// progress and release the install request.
    InstallSnapshot(SnapshotMetaOf<C>),

    /// Send back applied result to RaftCore.
    Apply(ApplyResult<C>),
}

impl<C> fmt::Display for Response<C>
where C: RaftTypeConfig
{
    fn fmt(&self, f: &mut Formatter<'_>) -> fmt::Result {
        match self {
            Self::BuildSnapshotDone(meta) => {
                write!(f, "BuildSnapshotDone({})", meta.display())
            }
            Self::InstallSnapshot(meta) => write!(f, "InstallSnapshot(meta:{})", meta),
            Self::Apply(result) => {
                write!(f, "{}", result)
            }
        }
    }
}
