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
    /// The worker reports the log I/O on the completion watch first. RaftCore uses the metadata
    /// to advance apply and snapshot progress and release the installation request.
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
