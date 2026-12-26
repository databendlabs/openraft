use std::io;

use futures_util::Stream;
use openraft_macros::add_async_trait;
use openraft_macros::since;

use crate::OptionalSend;
use crate::OptionalSync;
use crate::RaftSnapshotBuilder;
use crate::RaftTypeConfig;
use crate::storage::AppliedState;
use crate::storage::EntryResponder;
use crate::type_config::alias::SnapshotMetaOf;
use crate::type_config::alias::SnapshotOf;

/// API for state machine and snapshot.
///
/// Snapshot is part of the state machine, because usually a snapshot is the persisted state of the
/// state machine.
///
/// ## Related Types
///
/// - [`RaftLogStorage`](crate::storage::RaftLogStorage) - For log storage operations
/// - [`RaftNetworkFactory`](crate::network::RaftNetworkFactory) - For network communication
/// - [`Config`](crate::config::Config) - For configuration options
///
/// See: [`StateMachine`](crate::docs::components::state_machine)
#[since(version = "0.10.3", change = "`applied_state()` returns timestamped state")]
#[add_async_trait]
pub trait RaftStateMachine<C>: OptionalSend + OptionalSync + 'static
where C: RaftTypeConfig
{
    /// An opaque handle to snapshot contents, owned by the application.
    ///
    /// The generic core does not prepare directories, open files, flush writers, or rewind readers.
    /// The transport prepares a private receive target and completes and validates its transfer
    /// before passing the handle to
    /// [`Raft::install_full_snapshot`](crate::Raft::install_full_snapshot). A file transport
    /// must create missing parent directories, open for reading and writing, finish buffered
    /// writes, and position the handle where installation expects to read.
    /// [`Self::install_snapshot`] then validates the snapshot format and metadata and owns durable
    /// publication. Keep backing files alive for every reader, builder, transfer, and database
    /// handle that still uses them. Peer snapshot IDs are opaque protocol values, not local paths
    /// or evidence that a directory is safe to remove.
    ///
    /// See the [storage chapter of the guide][sto] for details on log compaction / snapshotting.
    ///
    /// [sto]: crate::docs::getting_started#3-implement-raftlogstorage-and-raftstatemachine
    #[since(version = "0.10.0", change = "moved from RaftTypeConfig to RaftStateMachine")]
    type SnapshotData: OptionalSend + 'static;

    /// Snapshot builder type.
    #[since(version = "0.10.0", change = "uses the state machine SnapshotData")]
    type SnapshotBuilder: RaftSnapshotBuilder<C, SnapshotData = Self::SnapshotData>;

    /// Returns the last applied log position and stored membership, with their timestamps.
    ///
    /// The log position carries the greatest timestamp in the applied prefix, even when the
    /// last entry was unstamped. The membership carries the timestamp of its own log entry.
    /// A timestamp not recorded by an older store or snapshot is the default.
    ///
    /// ### Correctness requirements
    ///
    /// Membership may be ahead of the last-applied position if the logs from that position
    /// are retained for membership recovery. Do not include that membership's timestamp in the
    /// applied watermark until its log is in the applied prefix.
    /// Application state must match the reported position and watermark after recovery, so
    /// replay neither skips missing effects nor repeats effects already represented there.
    async fn applied_state(&mut self) -> Result<AppliedState<C>, io::Error>;

    /// Apply the given payload of entries to the state machine.
    ///
    /// The Raft protocol guarantees that only logs which have been _committed_, that is, logs which
    /// have been replicated to a quorum of the cluster, will be applied to the state machine.
    ///
    /// This is where the business logic of interacting with your application's state machine
    /// should live. This is 100% application-specific. Perhaps this is where an
    /// application-specific transaction is being started, or perhaps committed. This may be
    /// where a key/value is being stored.
    ///
    /// For every entry to apply, an implementation must:
    /// - Store its log ID and the greatest timestamp of the applied prefix together.
    /// - Deal with the business logic log.
    /// - If `Entry::get_membership()` returns `Some`, store the membership with that entry's log ID
    ///   and timestamp.
    /// - Call [`ApplyResponder::send`](crate::storage::ApplyResponder::send) with the response
    ///   after applying the entry. Without it, [`Raft::client_write`](crate::Raft::client_write)
    ///   waits as long as the responder is kept, and returns an error once the responder is
    ///   dropped, without telling whether the entry was applied. See
    ///   [`ApplyResponder`](crate::storage::ApplyResponder#missing-response).
    ///
    /// With relaxed reads
    /// ([`LinearizerOption::with_relaxed`](crate::raft::linearizable_read::LinearizerOption::with_relaxed)),
    /// state-machine reads after a successful write response must include that entry's updates.
    /// Sending a response does not wait for `apply()` to return. If a transaction is
    /// published only at the end of `apply()`, delay responses or the client-visible
    /// acknowledgement until publication.
    ///
    /// The membership in an entry needs nothing beyond being stored. With the default
    /// [`EntryPayload`], a membership entry carries no application data, so storing its
    /// membership is all it needs. A custom payload may carry application data beside the
    /// membership, because [`RaftPayload::with_membership()`] may keep the payload's other
    /// fields: apply that data as for any other entry.
    ///
    /// Openraft calls `apply()` at most once at a time. One call may cover several commit
    /// advances: while a call runs, the commits that arrive queue up, and the worker applies the
    /// queued ones together in a later call. Batches therefore grow with load: an implementation
    /// that sizes a transaction or a group commit by `apply()` call should expect one entry when
    /// writes arrive one at a time and hundreds when many clients write at once. With the
    /// `runtime-stats` feature, `RuntimeStats::apply_batch` reports the observed number of
    /// entries per call, and so does [`MetricsRecorder::record_apply_batch()`].
    ///
    /// The entries arrive while this call runs: the worker reads them from the log in chunks with
    /// [`RaftLogReader::try_get_log_entries()`], and the stream waits for a chunk that is not read
    /// yet. While it waits on the stream, an implementation must therefore not hold a lock that
    /// its log reader needs: the read could not finish, and neither could this call. A lock that
    /// only the state machine uses is safe, but it is held while the log is read, so readers of the
    /// state machine may wait longer for it.
    ///
    /// An implementation may persist either the state machine or its snapshots:
    ///
    /// - A persistent state machine must durably store each acknowledged prefix's application
    ///   effects and apply progress before sending responses. Snapshots may be rebuilt from that
    ///   durable state. Atomic visibility alone does not establish machine-failure durability.
    /// - A transient state machine must publish effects to readers before sending responses and
    ///   retain durable logs needed after its last persistent snapshot. On restart, Openraft
    ///   installs that snapshot and replays logs through the persisted committed position.
    ///   Implement [`RaftLogStorage::save_committed()`] for this automatic replay.
    ///
    /// An `apply()` stream may commit successive prefixes. A later error may leave an earlier
    /// prefix durable; the entire call need not roll back. `Ok(())` must account for the whole
    /// supplied stream: an `Ok(())` returned before the stream ends fails the worker with a storage
    /// error, and no entry of the call is reported as applied. Durable state, snapshots, and
    /// retained committed logs must reconstruct every acknowledged entry. The membership-ahead
    /// allowance in [`Self::applied_state`] still applies when the required logs remain available.
    ///
    /// ### Persisting in the background
    ///
    /// Openraft calls `apply()` for the next batch only after the current call returns, so a call
    /// that waits for its own I/O keeps the next batch from starting. A state machine can overlap
    /// the I/O of successive calls with the current API, using bounded background work:
    ///
    /// 1. Apply the entries in log order and publish their effects to readers, then release the
    ///    state-machine lock.
    /// 2. Wait until fewer than a fixed number of tasks are pending, then hand the persistence of
    ///    the published entries and their responders to a new background task, and return.
    /// 3. In each task, send the responses only once its entries meet the store's visibility and
    ///    durability requirements above, and only after every earlier task has sent its own, so the
    ///    acknowledged entries are always a prefix of the log.
    ///
    /// The [deferred acknowledgement](crate::storage::ApplyResponder#deferred-acknowledgement)
    /// example of [`ApplyResponder`](crate::storage::ApplyResponder) follows these steps, with one
    /// task that sends the responses of every batch in log order.
    ///
    /// Returning from `apply()` advances Openraft's applied progress: a read that waits for an
    /// applied index reads the state machine then, and Openraft may build a snapshot of it. It does
    /// not tell Openraft that the entries are durable. Keep waiting inside `apply()` when an
    /// entry's effects cannot be published before its I/O finishes, for example when an update must
    /// read stored data to compute its new value.
    ///
    /// A restart must still recover every acknowledged entry, and replay must not skip any entry:
    ///
    /// - Durable state must always reflect a prefix of the log. Tasks may overlap their I/O, but a
    ///   task's apply position may become durable only after the effects of every earlier task are
    ///   durable, and a late write of an earlier task must not overwrite the effects of a later
    ///   one. For example, submit the writes in log order to a backend that keeps that order and
    ///   overlap only their flushes, or record the range of each task and recover the end of the
    ///   longest durable prefix.
    /// - [`Self::applied_state`] waits for the pending tasks, then reports the end of that prefix.
    ///   Openraft calls it at startup, also right after replaying logs through `apply()`, and
    ///   [`Suite`] expects it to cover every `apply()` call that has returned. On restart Openraft
    ///   replays the committed logs after that position, which needs
    ///   [`RaftLogStorage::save_committed()`].
    /// - Openraft purges only logs that the current snapshot covers, so
    ///   [`RaftSnapshotBuilder::build_snapshot()`] must let a restart recover without them. A
    ///   snapshot built from published state can cover entries whose background I/O has not
    ///   finished: make that snapshot durable and select it for recovery, or wait for the pending
    ///   tasks before returning.
    /// - [`Self::install_snapshot`] replaces the state, and work for earlier entries must not
    ///   overwrite it. First wait for the pending tasks, or fence them so that their writes cannot
    ///   land. Aborting a task does not fence it: a write that the task has already submitted still
    ///   lands.
    ///
    /// The API has no dedicated way to report a background failure. A store can drop the responders
    /// of the failed task and of every later one, and return the failure from its next method call,
    /// such as the next `apply()`. The clients of the dropped responders get the error that
    /// [Missing response](crate::storage::ApplyResponder#missing-response) describes. If no call
    /// arrives while the worker is idle, nothing reports the failure to Openraft.
    ///
    /// The bound sets how many batches' I/O can overlap. In the [background apply I/O
    /// benchmark](https://github.com/databendlabs/openraft/blob/main/benchmarks/reports/2026-12-03-background-apply-io/report-full.md),
    /// 256 clients wrote with 500 to 2,000 µs of simulated, independent I/O per call:
    ///
    /// - A bound of one task gave about 33% fewer writes per second than waiting inside `apply()`:
    ///   each call waited for the previous task, so its entries waited for two I/O delays.
    /// - A bound of two gave 9% to 13% more writes per second, and four gave 62% to 65% more.
    ///
    /// These are results of one benchmark, not a default. Measure the real backend, especially
    /// one that serializes flushes or uses group commit, where concurrent tasks may not overlap
    /// their I/O.
    ///
    /// [`EntryPayload`]: crate::entry::EntryPayload
    /// [`RaftPayload::with_membership()`]: crate::entry::RaftPayload::with_membership
    /// [`RaftLogStorage::save_committed()`]: crate::storage::RaftLogStorage::save_committed
    /// [`RaftSnapshotBuilder::build_snapshot()`]: crate::storage::RaftSnapshotBuilder::build_snapshot
    /// [`Suite`]: crate::testing::log::Suite
    /// [`MetricsRecorder::record_apply_batch()`]: crate::metrics::MetricsRecorder::record_apply_batch
    /// [`RaftLogReader::try_get_log_entries()`]: crate::storage::RaftLogReader::try_get_log_entries
    #[since(
        version = "0.10.3",
        change = "entries arrive while apply() runs; an early Ok(()) fails the worker"
    )]
    #[since(version = "0.10.0", change = "Entry-Responder-Result stream")]
    async fn apply<Strm>(&mut self, entries: Strm) -> Result<(), io::Error>
    where Strm: Stream<Item = Result<EntryResponder<C>, io::Error>> + Unpin + OptionalSend;

    /// Try to create a snapshot builder for the state machine.
    ///
    /// Returns a snapshot view of the state machine, or `None` to decline this snapshot attempt.
    ///
    /// Declining lets an application avoid building a snapshot during high write load, heavy I/O,
    /// or other operational constraints. Openraft schedules no retry for a declined attempt: no
    /// timer runs, and a quieter period alone does not make Openraft call this method again. See
    /// "Retry after declining" below.
    ///
    /// # Arguments
    ///
    /// - `force`: Controls whether the attempt can be declined:
    ///   - `true`: Implementation **must** return `Some(builder)`. Openraft passes `true` only at
    ///     startup, from [`StorageHelper::get_initial_state()`], when the current snapshot does not
    ///     cover the purged logs, such as when the snapshot was never persisted. A follower that
    ///     needs purged logs does not force a build: replication sends it the snapshot that
    ///     [`Self::get_current_snapshot`] returns.
    ///   - `false`: Implementation **may** return `None`. Openraft passes `false` for an attempt
    ///     that [`SnapshotPolicy`] starts and for one that [`Trigger::snapshot()`] requests.
    ///
    /// # Retry after declining
    ///
    /// [`SnapshotPolicy::LogsSinceLast(n)`] starts the next attempt once the committed log grows
    /// `n` entries past the later of the current snapshot and the last attempt the policy
    /// started, whether that attempt built a snapshot or returned `None`. For example, with
    /// `LogsSinceLast(5)` and no snapshot, the policy starts an attempt when index 4 is
    /// committed. If this method returns `None` there, the next policy attempt waits until index
    /// 9 is committed, however soon the application becomes ready to build. Openraft keeps the
    /// last attempt in memory only, so after a restart the count starts from the current
    /// snapshot.
    ///
    /// To build earlier, call [`Trigger::snapshot()`] once the application is ready. It only
    /// queues a request, and its `Ok(())` does not mean that a snapshot was built. If a build is
    /// outstanding when Openraft handles the request, no second build starts. Otherwise Openraft
    /// calls this method with `force = false`, which may decline again. To learn that a snapshot
    /// was built, watch [`RaftMetrics::snapshot`] for the needed log id or a later one.
    ///
    /// # Default Implementation
    ///
    /// Returns `Some` with the builder from [`Self::get_snapshot_builder`], so it never declines.
    /// [`Self::get_snapshot_builder`] has no default body: every implementation must provide it,
    /// whether or not it overrides this method.
    ///
    /// To decline non-forced attempts, also override this method: return `None` when `force` is
    /// `false` and the application is not ready to build, and otherwise return `Some` with the
    /// builder that [`Self::get_snapshot_builder`] creates.
    ///
    /// [`StorageHelper::get_initial_state()`]: crate::StorageHelper::get_initial_state
    /// [`SnapshotPolicy`]: crate::SnapshotPolicy
    /// [`SnapshotPolicy::LogsSinceLast(n)`]: crate::SnapshotPolicy::LogsSinceLast
    /// [`Trigger::snapshot()`]: crate::raft::trigger::Trigger::snapshot
    /// [`RaftMetrics::snapshot`]: crate::RaftMetrics::snapshot
    #[since(version = "0.10.0")]
    async fn try_create_snapshot_builder(&mut self, force: bool) -> Option<Self::SnapshotBuilder> {
        let _ = force;
        Some(self.get_snapshot_builder().await)
    }

    /// Get the snapshot builder for the state machine.
    ///
    /// Returns a snapshot view of the state machine (subsequent changes won't affect the view).
    ///
    /// This method is deprecated in favor of [`Self::try_create_snapshot_builder`], but every
    /// implementation must still provide it, because it has no default body. Openraft never calls
    /// it directly: it calls [`Self::try_create_snapshot_builder`], whose default implementation
    /// calls this method. A future release will replace this method with
    /// [`Self::try_create_snapshot_builder`].
    #[since(version = "0.10.0", change = "deprecated, use `try_create_snapshot_builder` instead")]
    async fn get_snapshot_builder(&mut self) -> Self::SnapshotBuilder;

    /// Install a snapshot which has finished streaming from the leader.
    ///
    /// This method is called in two scenarios:
    /// 1. **During replication**: When receiving a snapshot from the leader
    /// 2. **On restart**: Automatically called by [`StorageHelper::get_initial_state()`] to restore
    ///    transient state machines from the last persistent snapshot before creating [`Raft`]
    ///
    /// Validate the candidate's contents and metadata before replacing the live state. Prepare
    /// the replacement, durably select it, then publish its live handles. Before returning success,
    /// application state, [`Self::applied_state`], and [`Self::get_current_snapshot`] must describe
    /// the installed snapshot consistently.
    ///
    /// A persistent state machine must durably publish the replacement state; its snapshot files
    /// may be rebuilt after restart. A transient state machine must durably publish the replacement
    /// snapshot before covered logs can be purged. Retain the previous recovery state until its
    /// replacement is durable. If publication has an uncertain outcome, preserve every possibly
    /// selected generation and return the error so startup can resolve selection safely.
    /// Retired snapshots can be reclaimed after their last reader, builder, outgoing transfer,
    /// or database handle releases them.
    ///
    /// ### snapshot
    ///
    /// A complete snapshot to install: either received from the leader or returned by
    /// [`Self::get_current_snapshot`] when restoring on startup.
    ///
    /// [`StorageHelper::get_initial_state()`]: crate::StorageHelper::get_initial_state
    /// [`Raft`]: crate::Raft
    #[since(version = "0.10.0", change = "SnapshotData without Box")]
    async fn install_snapshot(
        &mut self,
        meta: &SnapshotMetaOf<C>,
        snapshot: Self::SnapshotData,
    ) -> Result<(), io::Error>;

    /// Get a readable handle to the current snapshot.
    ///
    /// After restart, a persistent state machine may return `None` until it builds a snapshot.
    /// [`StorageHelper::get_initial_state`](crate::StorageHelper::get_initial_state) requests a
    /// new snapshot when purged logs require one. A transient state machine must expose its
    /// persistent recovery snapshot so startup can restore the state before replaying logs.
    ///
    /// Select the current snapshot explicitly; several retired snapshots may still have live
    /// owners. For file-backed recovery, use a durable selection record such as `CURRENT`,
    /// rather than inferring the selected generation from directory names or timestamps.
    /// Reclaim startup orphans only after opening and validating the selected generation under
    /// exclusive ownership of the storage directory.
    ///
    /// A proper snapshot implementation will store last-applied-log-id and the
    /// last-applied-membership config as part of the snapshot, which should be decoded for
    /// creating this method's response data.
    async fn get_current_snapshot(&mut self) -> Result<Option<SnapshotOf<C, Self::SnapshotData>>, io::Error>;
}

// Test-only: an unconditional impl would downgrade a missing-state-machine mistake from a compile
// error to a runtime `Fatal`.
#[cfg(any(test, feature = "bench"))]
fn unit_state_machine_error() -> io::Error {
    io::Error::new(
        io::ErrorKind::Unsupported,
        "unit type does not implement a usable state machine",
    )
}

#[cfg(any(test, feature = "bench"))]
impl<C> RaftSnapshotBuilder<C> for ()
where C: RaftTypeConfig
{
    type SnapshotData = ();

    async fn build_snapshot(&mut self) -> Result<SnapshotOf<C, ()>, io::Error> {
        Err(unit_state_machine_error())
    }
}

#[cfg(any(test, feature = "bench"))]
impl<C> RaftStateMachine<C> for ()
where C: RaftTypeConfig
{
    type SnapshotData = ();

    type SnapshotBuilder = ();

    async fn applied_state(&mut self) -> Result<AppliedState<C>, io::Error> {
        Err(unit_state_machine_error())
    }

    async fn apply<Strm>(&mut self, _entries: Strm) -> Result<(), io::Error>
    where Strm: Stream<Item = Result<EntryResponder<C>, io::Error>> + Unpin + OptionalSend {
        Err(unit_state_machine_error())
    }

    async fn get_snapshot_builder(&mut self) -> Self::SnapshotBuilder {}

    async fn install_snapshot(
        &mut self,
        _meta: &SnapshotMetaOf<C>,
        _snapshot: Self::SnapshotData,
    ) -> Result<(), io::Error> {
        Err(unit_state_machine_error())
    }

    async fn get_current_snapshot(&mut self) -> Result<Option<SnapshotOf<C, Self::SnapshotData>>, io::Error> {
        Err(unit_state_machine_error())
    }
}
