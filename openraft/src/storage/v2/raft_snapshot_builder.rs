use std::io;

use openraft_macros::add_async_trait;
use openraft_macros::since;

use crate::OptionalSend;
use crate::OptionalSync;
use crate::RaftTypeConfig;
use crate::type_config::alias::SnapshotOf;
/// A trait defining the interface for a Raft state machine snapshot subsystem.
///
/// A builder reads application state and writes snapshot storage. It must not change the
/// application state, but a successful [`Self::build_snapshot`] stores the snapshot it built and
/// selects it as the one [`RaftStateMachine::get_current_snapshot`] returns, unless a newer
/// snapshot is already selected.
///
/// Openraft creates a builder in the state-machine worker, then runs [`Self::build_snapshot`] in a
/// separate task while the worker goes on applying logs and installing snapshots. A build can
/// therefore finish after a newer snapshot is installed, even when every access to shared state is
/// synchronized. [`Self::build_snapshot`] describes how its publication must be ordered against
/// such an installation.
///
/// Typically, the snapshot implementation as such will be hidden behind a reference type like
/// `Arc<T>` or `Box<T>` and this interface implemented on the reference type. It can be
/// co-implemented with [`RaftStateMachine`] interface on the same cloneable object if the
/// underlying state machine is anyway synchronized.
///
/// [`RaftStateMachine`]: crate::storage::RaftStateMachine
/// [`RaftStateMachine::get_current_snapshot`]: crate::storage::RaftStateMachine::get_current_snapshot
#[add_async_trait]
pub trait RaftSnapshotBuilder<C>: OptionalSend + OptionalSync + 'static
where C: RaftTypeConfig
{
    /// Snapshot data this builder produces.
    #[since(version = "0.10.0", change = "added SnapshotData associated type")]
    type SnapshotData: OptionalSend + 'static;

    /// Build a snapshot and publish it as the current snapshot.
    ///
    /// A snapshot has to contain the state of every log applied up to its `last_log_id`, including
    /// membership. Usually it is just a serialized state machine.
    ///
    /// Building snapshot can be done by:
    /// - Performing log compaction, e.g., merge log entries that operate on the same key, like an
    ///   LSM-tree does,
    /// - or by fetching a snapshot from the state machine.
    ///
    /// ### Publication before success
    ///
    /// Openraft does not store the returned snapshot: it keeps only the metadata and drops the
    /// data. After it records the metadata, it may purge the logs that the snapshot covers,
    /// keeping at most [`Config::max_in_snapshot_log_to_keep`] of them. Before returning `Ok`, the
    /// builder must therefore:
    ///
    /// - Make the built snapshot, or a newer one that is already selected, readable through
    ///   [`RaftStateMachine::get_current_snapshot`], which Openraft reads to send a snapshot to a
    ///   follower. The data must stay readable after Openraft drops the returned handle.
    /// - Make sure a restart can recover without the covered logs, as the persistent and transient
    ///   cases of [`RaftStateMachine::apply`] require. A transient state machine must durably
    ///   select that snapshot as its recovery snapshot, as [`RaftStateMachine::install_snapshot`]
    ///   does for an installed one. A persistent state machine recovers from its durable
    ///   application state, so its snapshot need not be durable: after a restart,
    ///   [`StorageHelper::get_initial_state`] builds a new snapshot when purged logs require one.
    ///
    /// Return an [`io::Error`] when either cannot be established. Openraft treats it as a fatal
    /// storage error and does not record the snapshot. To defer a build, return `None` from
    /// [`RaftStateMachine::try_create_snapshot_builder`] instead.
    ///
    /// ### Ordering against installation
    ///
    /// The build overlaps [`RaftStateMachine::apply`] and [`RaftStateMachine::install_snapshot`].
    /// The returned data, `last_log_id`, and membership must describe one coherent prefix of the
    /// applied logs, such as the state captured when the builder was created. Logs applied after
    /// that capture need not be included.
    ///
    /// Installation may select a newer snapshot before the build publishes its own. Publication
    /// must keep that newer snapshot: select the built snapshot only if the selected one does not
    /// have a greater `last_log_id`. Compare and select under the same lock, or other
    /// synchronization, that installation uses to select its snapshot, so that no installation
    /// lands between the two. Encoding the snapshot does not need that lock. For example, when a
    /// build through index 10 finishes after a snapshot through index 20 is installed, the
    /// snapshot through 20 stays selected.
    ///
    /// Installation itself needs no comparison: Openraft installs a snapshot only when it goes
    /// beyond every log the state machine has applied, so it is newer than every snapshot built
    /// from the state before it. A builder that publishes when it is created, in
    /// [`RaftStateMachine::try_create_snapshot_builder`], is already ordered against installation,
    /// because the worker runs the two one at a time.
    ///
    /// A superseded build may still return `Ok` with its older snapshot. Openraft ignores
    /// completion metadata that is not newer than the snapshot it has recorded, so it purges no
    /// logs for it. A snapshot that a newer one replaces must stay readable as long as a reader or
    /// a transfer still uses it.
    ///
    /// [`Config::max_in_snapshot_log_to_keep`]: crate::Config::max_in_snapshot_log_to_keep
    /// [`RaftStateMachine::apply`]: crate::storage::RaftStateMachine::apply
    /// [`RaftStateMachine::get_current_snapshot`]: crate::storage::RaftStateMachine::get_current_snapshot
    /// [`RaftStateMachine::install_snapshot`]: crate::storage::RaftStateMachine::install_snapshot
    /// [`RaftStateMachine::try_create_snapshot_builder`]: crate::storage::RaftStateMachine::try_create_snapshot_builder
    /// [`StorageHelper::get_initial_state`]: crate::StorageHelper::get_initial_state
    async fn build_snapshot(&mut self) -> Result<SnapshotOf<C, Self::SnapshotData>, io::Error>;

    // NOTES:
    // This interface is geared toward small file-based snapshots. However, not all snapshots can
    // be easily represented as a file. Probably a more generic interface will be needed to address
    // also other needs.
}
