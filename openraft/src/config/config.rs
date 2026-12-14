//! Raft runtime configuration.

use std::ops::Deref;
use std::ops::RangeInclusive;
use std::time::Duration;

use backoff_series::BackoffSeries;
#[cfg(feature = "clap")]
use clap::Parser;
use openraft_macros::since;
use rand::RngExt;

use crate::AsyncRuntime;
use crate::LogId;
use crate::LogIdOptionExt;
use crate::config::InvalidValueReason;
use crate::config::StepDownPolicy;
use crate::config::error::ConfigError;
#[cfg(feature = "clap")]
use crate::config::parser::parse_bytes_with_unit;
#[cfg(feature = "clap")]
use crate::config::parser::parse_snapshot_policy;
#[cfg(feature = "clap")]
use crate::config::parser::parse_step_down_policy;
use crate::network::Backoff;
use crate::raft_state::LogStateReader;
use crate::vote::RaftCommittedLeaderId;

/// Default values for [`Config`] fields.
///
/// Shared between the [`Default`] impl and (when enabled) the clap
/// `default_value_t` / `default_value` attributes, so the two stay in sync.
pub(crate) struct Defaults {
    pub cluster_name: &'static str,
    pub election_timeout_min: u64,
    pub election_timeout_max: u64,
    pub heartbeat_interval: u64,
    pub heartbeat_min_interval: u64,
    pub install_snapshot_timeout: u64,
    pub max_payload_entries: u64,
    pub max_append_entries: u64,
    pub replication_lag_threshold: u64,
    pub snapshot_policy: SnapshotPolicy,
    pub snapshot_max_chunk_size: u64,
    pub max_in_snapshot_log_to_keep: u64,
    pub purge_batch_size: u64,
    pub api_channel_size: u64,
    pub api_batch_capacity: u64,
    pub api_batch_linger_ms: u64,
    pub notification_channel_size: u64,
    pub state_machine_channel_size: u64,
    pub backoff: &'static str,
    pub enable_tick: bool,
    pub enable_heartbeat: bool,
    pub enable_elect: bool,
    pub removed_leader_step_down: StepDownPolicy,
    pub quorum_loss_probe_interval: Option<u64>,
    pub enable_pre_vote: Option<bool>,
}

pub(crate) const DEFAULTS: Defaults = Defaults {
    cluster_name: "foo",
    election_timeout_min: 150,
    election_timeout_max: 300,
    heartbeat_interval: 50,
    heartbeat_min_interval: 0,
    install_snapshot_timeout: 200,
    max_payload_entries: 300,
    max_append_entries: 4096,
    replication_lag_threshold: 5000,
    snapshot_policy: SnapshotPolicy::LogsSinceLast(5000),
    snapshot_max_chunk_size: 3 * 1024 * 1024,
    max_in_snapshot_log_to_keep: 1000,
    purge_batch_size: 1,
    api_channel_size: 65536,
    api_batch_capacity: 4096,
    api_batch_linger_ms: 0,
    notification_channel_size: 65536,
    state_machine_channel_size: 1024,
    backoff: "200ms",
    enable_tick: true,
    enable_heartbeat: true,
    enable_elect: true,
    removed_leader_step_down: StepDownPolicy::After(150),
    quorum_loss_probe_interval: None,
    enable_pre_vote: None,
};

/// How long log replication holds a commit-only AppendEntries when [`Config::commit_linger`] is
/// not set.
const DEFAULT_COMMIT_LINGER: Duration = Duration::from_millis(1);

/// The serde default for [`Config::removed_leader_step_down`]: it is used when the field is
/// absent, so that config files written before this field existed keep the default behavior.
#[cfg(feature = "serde")]
fn default_removed_leader_step_down() -> StepDownPolicy {
    DEFAULTS.removed_leader_step_down.clone()
}

/// Log compaction and snapshot policy.
///
/// This governs when periodic snapshots will be taken. It does not decide when a leader sends a
/// follower a snapshot instead of log entries: the leader does that when the entries the follower
/// needs are already purged. See [snapshot replication].
///
/// [snapshot replication]: crate::docs::protocol::replication::snapshot_replication
///
/// Additional policies may become available in the future.
#[derive(Clone, Debug)]
#[derive(PartialEq, Eq)]
#[cfg_attr(feature = "serde", derive(serde::Deserialize, serde::Serialize))]
pub enum SnapshotPolicy {
    /// A snapshot will be generated once the log has grown the specified number of logs since
    /// the last snapshot.
    ///
    /// The threshold must be at least 1, and validation rejects 0. `LogsSinceLast(1)` attempts a
    /// snapshot once the committed log grows past the last snapshot or attempt; an attempt that
    /// completes or is refused at a committed position is not repeated there. To turn automatic
    /// snapshots off, use [`Never`](Self::Never).
    LogsSinceLast(u64),

    /// Openraft will never trigger a snapshot building.
    /// With this option, the application calls
    /// [`Raft::trigger().snapshot()`](`crate::raft::trigger::Trigger::snapshot`) to manually
    /// trigger a snapshot.
    Never,
}

impl SnapshotPolicy {
    pub(crate) fn should_snapshot<CLID>(
        &self,
        state: &impl Deref<Target = impl LogStateReader<CLID>>,
        last_tried_at: Option<&LogId<CLID>>,
    ) -> Option<LogId<CLID>>
    where
        CLID: RaftCommittedLeaderId,
    {
        match self {
            SnapshotPolicy::LogsSinceLast(threshold) => {
                let committed_next = state.committed().next_index();
                let base_log_id = last_tried_at.max(state.snapshot_last_log_id());

                if committed_next >= base_log_id.next_index().saturating_add(*threshold) {
                    state.committed().cloned()
                } else {
                    None
                }
            }
            SnapshotPolicy::Never => None,
        }
    }
}

/// Runtime configuration for a Raft node.
///
/// `Config` controls tunable parameters for Raft operation including election timeouts, heartbeat
/// intervals, replication settings, snapshot policies, and log compaction behavior.
///
/// # Usage
///
/// Create a configuration, optionally customize fields, validate it, and pass to [`Raft::new`]:
///
/// ```ignore
/// use openraft::Config;
/// use std::sync::Arc;
///
/// let config = Config {
///     cluster_name: "my-cluster".to_string(),
///     heartbeat_interval: 50,
///     election_timeout_min: 150,
///     election_timeout_max: 300,
///     ..Default::default()
/// };
///
/// let config = Arc::new(config.validate()?);
/// let raft = Raft::new(node_id, config, network, log_store, state_machine).await?;
/// ```
///
/// # Timing Constraints
///
/// Follow the Raft timing inequality: `broadcastTime ≪ electionTimeout ≪ MTBF`
///
/// **Rule of thumb**: Set `heartbeat_interval ≈ election_timeout / 3` and ensure election timeout
/// is 10-20× your typical network round-trip time.
///
/// # See Also
///
/// - [Raft specification §5.6](https://raft.github.io/raft.pdf) for timing guidance
/// - [`SnapshotPolicy`] for snapshot triggering strategies
///
/// [`Raft::new`]: crate::Raft::new
#[since(version = "0.10.3", change = "added `commit_linger` option")]
#[since(version = "0.10.3", change = "added `append_entries_timeout` option")]
#[since(
    version = "0.10.1",
    change = "`enable_tick` no longer stops elections; `enable_elect` controls them"
)]
#[since(version = "0.10.1", change = "add opt-in relaxed leader reads")]
#[since(
    version = "0.10.0",
    change = "made `api_batch_capacity`, `api_batch_linger_ms` and `backoff` optional"
)]
#[since(
    version = "0.10.0",
    change = "removed `send_snapshot_timeout`, deprecated since 0.9.0"
)]
#[since(version = "0.10.0", change = "add opt-in local lease reads")]
#[since(version = "0.10.0", change = "add opt-in unbounded state-machine buffering")]
#[since(version = "0.10.0", change = "added broadcast_submitted_on_append option")]
#[since(version = "0.10.0", change = "added reset_backoff_on_transfer_leader option")]
#[since(version = "0.10.0", change = "added opt-in quorum-loss inactivity setting")]
#[derive(Clone, Debug)]
#[cfg_attr(feature = "clap", derive(Parser))]
#[cfg_attr(feature = "serde", derive(serde::Deserialize, serde::Serialize))]
pub struct Config {
    /// The application-specific name of this Raft cluster
    #[cfg_attr(feature = "clap", clap(long, default_value = DEFAULTS.cluster_name))]
    pub cluster_name: String,

    /// The minimum election timeout in milliseconds
    #[cfg_attr(feature = "clap", clap(long, default_value_t = DEFAULTS.election_timeout_min))]
    pub election_timeout_min: u64,

    /// The maximum election timeout in milliseconds
    #[cfg_attr(feature = "clap", clap(long, default_value_t = DEFAULTS.election_timeout_max))]
    pub election_timeout_max: u64,

    /// The heartbeat interval in milliseconds at which leaders will send heartbeats to followers
    ///
    /// A leader's heartbeat timer fires this interval after the previous round of heartbeats, and
    /// the next round goes out then. Replication also uses it as the deadline of an AppendEntries
    /// RPC when [`append_entries_timeout`](Self::append_entries_timeout) is not set.
    ///
    /// It must be at least 1, and validation rejects 0, even with heartbeats turned off: a runtime
    /// switch can turn them on later. To turn automatic heartbeats off, use
    /// [`enable_heartbeat`](Self::enable_heartbeat) or
    /// [`RuntimeConfigHandle::heartbeat()`](crate::raft::RuntimeConfigHandle::heartbeat).
    #[since(
        version = "0.10.1",
        change = "heartbeats go out at their deadline, not at the next tick"
    )]
    #[cfg_attr(feature = "clap", clap(long, default_value_t = DEFAULTS.heartbeat_interval))]
    pub heartbeat_interval: u64,

    /// The timeout for an AppendEntries replication RPC.
    ///
    /// Replication passes this value as [`RPCOption::hard_ttl()`] to
    /// [`NetStreamAppend::stream_append()`]. Network implementations typically apply
    /// [`RPCOption::soft_ttl()`] (currently 3/4 of `hard_ttl`) to each request or stream progress
    /// deadline.
    ///
    /// Unlike heartbeats, log replication writes and syncs entries to the follower's log store,
    /// which on slow disks can exceed [`heartbeat_interval`](Self::heartbeat_interval). Setting
    /// this field decouples the AppendEntries RPC deadline from `heartbeat_interval`.
    ///
    /// In CLI arguments and human-readable config formats (such as JSON), accepts a duration
    /// string with a unit suffix (`ns`, `us`, `µs`, `ms`, `s`, `m`, `h`), such as `"5s"`,
    /// `"100 ms"`, or `"1.5s"`.
    ///
    /// When `None` (the default), falls back to [`heartbeat_interval`](Self::heartbeat_interval).
    /// Must be greater than zero when set.
    ///
    /// [`RPCOption::hard_ttl()`]: crate::network::RPCOption::hard_ttl
    /// [`RPCOption::soft_ttl()`]: crate::network::RPCOption::soft_ttl
    /// [`NetStreamAppend::stream_append()`]: crate::network::NetStreamAppend::stream_append
    #[since(version = "0.10.3")]
    #[cfg_attr(feature = "clap", clap(long, value_parser = crate::config::duration::parse_duration))]
    #[cfg_attr(feature = "serde", serde(default, with = "crate::config::duration::option_serde"))]
    pub append_entries_timeout: Option<Duration>,

    /// How long log replication holds an AppendEntries request that would carry only a newer
    /// commit index, so that a log entry submitted meanwhile carries it instead.
    ///
    /// Once a write commits and no newer entry waits, the leader sends each follower the new
    /// commit index in a request without entries. With the default
    /// [`RaftNetworkV2::stream_append()`], which sends one request and waits for its response
    /// before it sends the next, a write that arrives while that request is out waits for its
    /// response, about one more round trip. Held, the commit index goes out with the next write's
    /// entries instead. A follower to which the leader sends nothing more learns the commit index
    /// this much later.
    ///
    /// The request is held only when the transport asks for it with no request unanswered, as the
    /// default does. A transport that asks while a request is in flight sends it without waiting
    /// for that request's response, so the commit index goes out at once.
    ///
    /// Accepts a duration string as [`append_entries_timeout`](Self::append_entries_timeout)
    /// does. `Some(Duration::ZERO)` sends the commit index at once. When `None` (the default), it
    /// holds the request for 1 ms.
    ///
    /// [`RaftNetworkV2::stream_append()`]: crate::network::v2::RaftNetworkV2::stream_append
    #[since(version = "0.10.3")]
    #[cfg_attr(feature = "clap", clap(long, value_parser = crate::config::duration::parse_duration))]
    #[cfg_attr(feature = "serde", serde(default, with = "crate::config::duration::option_serde"))]
    pub commit_linger: Option<Duration>,

    /// The minimum interval in milliseconds between two heartbeats to the same follower.
    ///
    /// A successful replication response proves the same liveness facts as a heartbeat response
    /// and also updates the leader lease clock. When a follower has acknowledged an RPC
    /// (replication or heartbeat) that was sent within the last `heartbeat_min_interval`
    /// milliseconds, the periodic heartbeat to this follower is suppressed, since it would be
    /// redundant. Under sustained writes this eliminates most heartbeat RPCs; heartbeats resume
    /// automatically once replication idles.
    ///
    /// A suppressed heartbeat resumes at the first round of heartbeats after the suppression ends,
    /// so it must hold that `heartbeat_interval + heartbeat_min_interval` is smaller than
    /// `election_timeout_min`, so that suppression can never delay a heartbeat past a follower's
    /// election timeout.
    ///
    /// Defaults to 0, which disables suppression: every round sends a heartbeat to every follower.
    #[since(version = "0.10.1", change = "the bound no longer adds a tick interval")]
    #[since(version = "0.10.0")]
    #[cfg_attr(feature = "clap", clap(long, default_value = "0"))]
    pub heartbeat_min_interval: Option<u64>,

    /// The timeout for sending then installing a snapshot, in milliseconds.
    #[cfg_attr(feature = "clap", clap(long, default_value_t = DEFAULTS.install_snapshot_timeout))]
    pub install_snapshot_timeout: u64,

    /// The maximum number of entries per payload allowed to be transmitted during replication
    ///
    /// If this is too low, it will take longer for the nodes to be brought up to
    /// consistency with the rest of the cluster.
    #[cfg_attr(feature = "clap", clap(long, default_value_t = DEFAULTS.max_payload_entries))]
    pub max_payload_entries: u64,

    /// The maximum number of log entries that merging puts into one append I/O operation.
    ///
    /// When multiple `AppendEntries` commands are queued, Openraft can merge adjacent ones into a
    /// single storage write to improve throughput. It merges the next command only while the total
    /// stays within this limit, to prevent excessively large writes that could cause high storage
    /// latency.
    ///
    /// It limits merging, not each storage write: a command that already holds more entries, such
    /// as a multi-entry client write, is appended whole. With a limit of 1, a two-entry command is
    /// still one two-entry append.
    ///
    /// This is separate from `max_payload_entries` which controls network replication payload size.
    /// Storage typically has higher throughput than network, so this value can be larger.
    ///
    /// Defaults to 4096.
    #[since(version = "0.10.0")]
    #[cfg_attr(feature = "clap", clap(long, default_value = "4096"))]
    pub max_append_entries: Option<u64>,

    /// How far behind the leader's last log a new learner may be when a blocking
    /// [`Raft::add_learner`](crate::Raft::add_learner) returns.
    ///
    /// With `blocking` set, `add_learner` waits until the learner has replicated the membership log
    /// that adds it, and is at most this many log entries behind the leader's last log.
    ///
    /// It does not decide whether a follower gets log entries or a snapshot. The leader sends a
    /// snapshot when the entries a follower needs are already purged; see
    /// [snapshot replication](crate::docs::protocol::replication::snapshot_replication).
    #[cfg_attr(feature = "clap", clap(long, default_value_t = DEFAULTS.replication_lag_threshold))]
    pub replication_lag_threshold: u64,

    /// The snapshot policy to use for a Raft node.
    #[cfg_attr(feature = "clap", clap(
        long,
        default_value = "since_last:5000",
        value_parser=parse_snapshot_policy
    ))]
    pub snapshot_policy: SnapshotPolicy,

    /// The maximum snapshot chunk size allowed when transmitting snapshots (in bytes)
    ///
    /// It must be at least 1 and at most `isize::MAX`, the largest byte buffer this target can
    /// allocate; validation rejects other values. The default is 3 MiB.
    #[cfg_attr(feature = "clap", clap(long, default_value = "3MiB", value_parser=parse_bytes_with_unit))]
    pub snapshot_max_chunk_size: u64,

    /// The maximum number of logs to keep that are already included in **snapshot**.
    ///
    /// Logs that are not in a snapshot will never be purged.
    #[cfg_attr(feature = "clap", clap(long, default_value_t = DEFAULTS.max_in_snapshot_log_to_keep))]
    pub max_in_snapshot_log_to_keep: u64,

    /// The minimal number of applied logs to purge in a batch.
    #[cfg_attr(feature = "clap", clap(long, default_value_t = DEFAULTS.purge_batch_size))]
    pub purge_batch_size: u64,

    /// The size of the bounded API channel for sending messages to RaftCore.
    ///
    /// This controls backpressure for client requests. When the channel is full,
    /// new API calls will block until space becomes available.
    ///
    /// The runtime's channels must accept the size, as given by
    /// [`Mpsc::buffer_size_range()`](crate::async_runtime::Mpsc::buffer_size_range): the
    /// Tokio-backed runtimes accept 1 to `tokio::sync::Semaphore::MAX_PERMITS`. For a size outside
    /// it, [`Raft::new`](crate::Raft::new) returns [`ConfigError::ChannelSizeOutOfRange`] instead
    /// of starting.
    #[since(version = "0.10.0")]
    #[cfg_attr(feature = "clap", clap(long, default_value = "65536"))]
    pub api_channel_size: Option<u64>,

    /// `RaftMsg::ClientWrite` batch before it is processed.
    /// Then the batched `ClientWrite` requests will be submitted to `RaftStorage` in one shot.
    ///
    /// Defaults to 4096 if not specified.
    #[since(version = "0.10.0")]
    #[cfg_attr(feature = "clap", clap(long, default_value = "4096"))]
    pub api_batch_capacity: Option<u64>,

    /// Maximum amount of milliseconds that RaftCore waits for the next API message before it
    /// handles the message it received.
    ///
    /// Consecutive client writes merge into one batch, which RaftCore handles once it is full,
    /// once the next message does not merge into it, or once this time has passed since its
    /// first write. Every other API message, such as `AppendEntries` or a vote request, merges
    /// with nothing, but also waits until the next message arrives or this time passes.
    ///
    /// Defaults to 0 if not specified: RaftCore merges only the messages already queued.
    #[since(version = "0.10.3", change = "every API message waits, not only client writes")]
    #[since(version = "0.10.0")]
    #[cfg_attr(feature = "clap", clap(long, default_value = "0"))]
    pub api_batch_linger_ms: Option<u64>,
    /// The size of the bounded notification channel for internal events.
    ///
    /// This channel carries internal notifications like IO completion, replication progress,
    /// and tick events. When full, internal components will block until space is available.
    ///
    /// The runtime's channels must accept the size, as given by
    /// [`Mpsc::buffer_size_range()`](crate::async_runtime::Mpsc::buffer_size_range): the
    /// Tokio-backed runtimes accept 1 to `tokio::sync::Semaphore::MAX_PERMITS`. For a size outside
    /// it, [`Raft::new`](crate::Raft::new) returns [`ConfigError::ChannelSizeOutOfRange`] instead
    /// of starting.
    #[since(version = "0.10.0")]
    #[cfg_attr(feature = "clap", clap(long, default_value = "65536"))]
    pub notification_channel_size: Option<u64>,

    /// The size of the bounded channel for sending commands to the state machine worker.
    ///
    /// This channel carries commands like Apply, BuildSnapshot, and InstallSnapshot.
    /// By default, a full channel applies backpressure to RaftCore while it keeps receiving
    /// notifications. With
    /// [`enable_unbounded_state_machine_buffer`](Self::enable_unbounded_state_machine_buffer),
    /// this setting bounds only the input channel, not the number of pending commands.
    ///
    /// The runtime's channels must accept the size, as given by
    /// [`Mpsc::buffer_size_range()`](crate::async_runtime::Mpsc::buffer_size_range): the
    /// Tokio-backed runtimes accept 1 to `tokio::sync::Semaphore::MAX_PERMITS`. For a size outside
    /// it, [`Raft::new`](crate::Raft::new) returns [`ConfigError::ChannelSizeOutOfRange`] instead
    /// of starting.
    #[since(version = "0.10.0")]
    #[cfg_attr(feature = "clap", clap(long, default_value = "1024"))]
    pub state_machine_channel_size: Option<u64>,

    /// Buffer state-machine commands without a backlog limit in a background receiver task.
    ///
    /// Defaults to `None`, which evaluates to `false`: the bounded worker channel applies
    /// backpressure to RaftCore.
    /// Enabling this lets RaftCore process other requests while the state machine is busy,
    /// at the cost of an extra task handoff and memory growth when commands outpace the worker.
    ///
    /// In a local `benchmarks/minimal` release benchmark on an Apple M3 Max, enabling this
    /// setting changed performance as shown below. The changes compare medians of five
    /// interleaved runs on the same build, using `false` as the baseline. The benchmark used
    /// in-memory storage, no I/O delays, batch size 1, one client thread, and four server threads.
    ///
    /// | Nodes | Clients | Throughput change | Median write latency change |
    /// | --- | --- | --- | --- |
    /// | 1 | 1 | -13.4% | +1.92 µs |
    /// | 3 | 1 | -8.2% | +1.58 µs |
    /// | 1 | 1,024 | +10.2% | -6.75 µs |
    /// | 3 | 1,024 | -3.5% | -1.75 µs |
    ///
    /// These results depend on workload and scheduling; concurrent runs showed wide variation.
    #[since(version = "0.10.0")]
    #[cfg_attr(feature = "clap", clap(long,
           action = clap::ArgAction::Set,
           num_args = 0..=1,
           default_missing_value = "true"
    ))]
    pub enable_unbounded_state_machine_buffer: Option<bool>,

    /// The capacity of the ring buffer used to track lifecycle latency per stage.
    ///
    /// Each of the 6 lifecycle stages (proposed, received, submitted, persisted,
    /// committed, applied) maintains a fixed-capacity ring buffer of this size.
    /// Only used when the `runtime-stats` feature is enabled.
    ///
    /// Must be greater than 0, and fit in `usize` on this target; validation rejects other
    /// values. Defaults to 1024 if not specified.
    #[since(version = "0.10.0")]
    #[cfg_attr(feature = "clap", clap(long))]
    pub log_stage_capacity: Option<u64>,

    /// Publish submitted logs to replication as soon as [`RaftLogStorage::append`] returns.
    ///
    /// By default, RaftCore publishes the logs it submitted at the end of a loop pass, after it has
    /// handled the queued API messages, such as client writes, and notifications, so replication
    /// sends the logs of the whole pass together. With this option, RaftCore publishes them after
    /// each append. It also stops reading queued API messages, after at least one, as soon as a
    /// notification is waiting.
    ///
    /// This trades CPU for write throughput and latency. Replication starts on the first append of
    /// a loop pass instead of after the whole pass, but each append holds fewer entries, and
    /// replication is woken and sends requests for each one. It makes no difference to a single
    /// writer, whose loop pass holds one append anyway. Consider it when many writers run at once
    /// and CPU is spare. Leave it disabled when CPU limits throughput, or when one process runs
    /// many Raft groups.
    ///
    /// `benchmarks/minimal/scripts/write_path.py` measured it against the default, with three nodes
    /// in one process:
    ///
    /// - 256 clients, no storage or network delay: 26% more writes/s, 25% lower p50, and 18% more
    ///   CPU per write.
    /// - 16 clients, 100 µs network delay each way and 200 µs flushes: 5.2% more writes/s, and 3.2
    ///   times the CPU per write.
    /// - 256 clients, with the 16-client delays: no significant change in writes/s, and 5.7 times
    ///   the CPU per write.
    /// - 1,024 clients, 250 µs appends and flushes and 500 µs network delay each way: 6.2% more
    ///   writes/s, and 85% more CPU per write.
    /// - 1 client, with or without delays: no change in writes/s or CPU.
    ///
    /// The benchmark simulates network delay with a sleep in the same process, so the CPU cost of
    /// each extra request on a real network can differ.
    ///
    /// Disabled by default.
    ///
    /// [`RaftLogStorage::append`]: crate::storage::RaftLogStorage::append
    #[since(version = "0.10.0")]
    #[cfg_attr(feature = "clap", clap(long,
           action = clap::ArgAction::Set,
           num_args = 0..=1,
           default_missing_value = "true"
    ))]
    pub broadcast_submitted_on_append: Option<bool>,

    /// Enable or disable a leader's heartbeat timer.
    ///
    /// If it is disabled, a leader won't send heartbeats on its own.
    ///
    /// Elections do not depend on this timer: they run on a separate election timer that
    /// [`enable_elect`](Self::enable_elect) controls. To stop every automatic election, disable
    /// `enable_elect` as well.
    ///
    /// This flag is mainly used for testing, or to drive the heartbeats of many nodes from one
    /// application timer through [`Trigger::tick`].
    /// The value of this config is evaluated as follows:
    /// - being absent: true
    /// - `--enable-tick`: true
    /// - `--enable-tick=true`: true
    /// - `--enable-tick=false`: false
    ///
    /// [`Trigger::tick`]: crate::raft::trigger::Trigger::tick
    // clap 4 requires `num_args = 0..=1`, or it complains about missing arg error
    // https://github.com/clap-rs/clap/discussions/4374
    #[since(version = "0.10.1", change = "controls the heartbeat timer that replaces the ticker")]
    #[cfg_attr(feature = "clap", clap(long,
           default_value_t = true,
           action = clap::ArgAction::Set,
           num_args = 0..=1,
           default_missing_value = "true"
    ))]
    pub enable_tick: bool,

    /// Whether a leader sends heartbeat logs to following nodes, i.e., followers and learners.
    // clap 4 requires `num_args = 0..=1`, or it complains about missing arg error
    // https://github.com/clap-rs/clap/discussions/4374
    #[cfg_attr(feature = "clap", clap(long,
           default_value_t = true,
           action = clap::ArgAction::Set,
           num_args = 0..=1,
           default_missing_value = "true"
    ))]
    pub enable_heartbeat: bool,

    /// Whether a follower starts an election if it receives no message from the leader for a
    /// while.
    ///
    /// When enabled (`true`), followers elect a new leader on their own, which automatic failover
    /// needs when a leader becomes unavailable. A follower starts an election once it has received
    /// nothing from the leader for the leader lease plus its election timeout. Each
    /// `AppendEntries` or `InstallSnapshot` request from the leader renews the lease for
    /// [`election_timeout_max`](Self::election_timeout_max). The election timeout is a random
    /// value from [`election_timeout_min`](Self::election_timeout_min) up to
    /// `election_timeout_max`, sampled again for each election and each Pre-Vote round. So the
    /// follower waits from `election_timeout_min + election_timeout_max` up to
    /// `2 × election_timeout_max` after the leader's last message. When a peer answered this
    /// node's previous vote or Pre-Vote request with a greater last log id, the next wait grows by
    /// `2 × election_timeout_max`.
    ///
    /// When the wait has passed, the follower enters the `Candidate` state and requests votes.
    /// With [`enable_pre_vote`](Self::enable_pre_vote) on, it first runs a Pre-Vote round, which
    /// changes neither its term nor its vote, and becomes a candidate only after a quorum would
    /// grant its vote. A Pre-Vote round that gets no quorum, and an election that the node does
    /// not win, are retried after another election timeout. Only a node that may campaign in its
    /// membership starts an election, as the default membership lets every voter. See the FAQ
    /// [How do leader elections get triggered?][election-faq].
    ///
    /// When disabled (`false`), followers will never initiate elections, even if the leader fails.
    /// This setting is primarily for testing or building custom consensus systems.
    ///
    /// Automatic elections run on their own election timer, which this setting controls whatever
    /// [`enable_tick`](Self::enable_tick) says. It covers a follower's or a learner's election
    /// after its leader lease expires, a candidate's retry, and the election of a leader whose
    /// leadership transfer timed out.
    ///
    /// [election-faq]: crate::docs::faq#how-do-leader-elections-get-triggered
    // clap 4 requires `num_args = 0..=1`, or it complains about missing arg error
    // https://github.com/clap-rs/clap/discussions/4374
    #[cfg_attr(feature = "clap", clap(long,
           default_value_t = true,
           action = clap::ArgAction::Set,
           num_args = 0..=1,
           default_missing_value = "true"
    ))]
    pub enable_elect: bool,

    /// Whether [`Raft::get_local_read_linearizer`] may use the published leader snapshot.
    ///
    /// `None` (the default) and `Some(false)` make that method use the core path.
    /// `Some(true)` permits caller-side lease checks; cache misses still use the core path.
    /// [`Raft::get_read_linearizer`] and [`Raft::ensure_linearizable`] always use the core path.
    ///
    /// The cache costs work on the leader: with `Some(true)`, RaftCore rebuilds and compares the
    /// snapshot after every notification and command batch, and allocates a new one whenever the
    /// quorum acknowledgement time or the commit index changes.
    ///
    /// [`Raft::get_local_read_linearizer`]: crate::Raft::get_local_read_linearizer
    /// [`Raft::get_read_linearizer`]: crate::Raft::get_read_linearizer
    /// [`Raft::ensure_linearizable`]: crate::Raft::ensure_linearizable
    #[since(version = "0.10.0")]
    #[cfg_attr(feature = "clap", clap(long,
           action = clap::ArgAction::Set,
           num_args = 0..=1,
           default_missing_value = "true"
    ))]
    pub enable_local_lease_read: Option<bool>,

    /// Enable relaxed reads requested with [`LinearizerOption::with_relaxed`]. Only `Some(true)`
    /// enables them; `None` is the default. Otherwise a relaxed request gets the standard barrier.
    /// Existing read-barrier APIs are unchanged, and follower reads with the standard barrier from
    /// [`Raft::get_read_linearizer`] remain correct.
    ///
    /// # Optimization
    ///
    /// Standard reads wait for `max(noop_log_id, committed)` to be applied. Relaxed reads wait
    /// only for the current leadership's no-op. This reduces latency when apply lags behind
    /// replication. It cannot bypass query locks or I/O and helps little without an apply backlog.
    ///
    /// Completed writes are already visible to state-machine reads. Previous leaders' committed
    /// entries precede the no-op. Unfinished writes may follow an overlapping read without
    /// violating linearizability. Quorum confirmation and lease assumptions stay unchanged.
    /// [`Self::enable_local_lease_read`] independently enables lease checks outside RaftCore.
    ///
    /// # Replication change
    ///
    /// A leader with this setting sends followers its applied log ID, instead of its committed log
    /// ID, as `leader_commit`: the bound they may apply up to. It sends the bound again whenever
    /// its state machine applies more entries. No node then applies an entry before the leader
    /// does. Otherwise a follower, including a leader that stepped down during a read, could
    /// expose an entry the current leader has not applied, and a later relaxed read would return
    /// older state. Commitment is unchanged; followers only apply later, and their reported
    /// cluster-committed log ID lags the quorum-granted commit.
    ///
    /// This delays followers by about one leader apply plus one round of propagation, and
    /// standard follower reads wait as long. After a failover, the new leader has applied less
    /// as a follower, so it has more entries to apply before its no-op and its first reads wait
    /// longer.
    ///
    /// # Safety requirements
    ///
    /// - Enable this on every node before any node serves relaxed reads. A leader without it lets
    ///   followers apply ahead of it. This setting both bounds followers and lets a leader grant
    ///   relaxed requests, so roll it out in two steps: restart every node with the setting, and
    ///   only then let the application call [`LinearizerOption::with_relaxed`] with `true`.
    /// - A successful write response must mean that later state-machine reads include the write.
    ///   `ApplyResponder::send` can complete `client_write` before `apply()` returns. If the store
    ///   publishes a transaction at the end of `apply()`, delay responses or the client-visible
    ///   acknowledgement until publication.
    ///
    /// See [ReadIndex: Less Latency through Relaxed Ordering] for the rationale and the
    /// [Openraft read protocol] for details.
    ///
    /// [`LinearizerOption::with_relaxed`]: crate::raft::linearizable_read::LinearizerOption::with_relaxed
    /// [`Raft::get_read_linearizer`]: crate::Raft::get_read_linearizer
    /// [ReadIndex: Less Latency through Relaxed Ordering]: https://github.com/drmingdrmer/consensus-essence/blob/main/src/list/raft-read-index-relaxed-order/raft-read-index-relaxed-order.md
    /// [Openraft read protocol]: crate::docs::protocol::read
    #[since(version = "0.10.1")]
    #[cfg_attr(feature = "clap", clap(long,
           action = clap::ArgAction::Set,
           num_args = 0..=1,
           default_missing_value = "true"
    ))]
    pub enable_relaxed_read: Option<bool>,

    /// The policy for stepping down a Leader that is removed from a committed membership config.
    ///
    /// - [`After(ms)`](StepDownPolicy::After): wait `ms` milliseconds after the membership config
    ///   that removes this Leader is committed. During that delay, the Leader keeps serving so that
    ///   in-flight requests and the membership commit notification can still reach the followers.
    ///   If the node is still a removed Leader after the delay, it attempts to transfer leadership
    ///   to the most up-to-date voter, if one is available. With or without a target, it waits one
    ///   more [`heartbeat_interval`](Self::heartbeat_interval) before requesting a fallback role
    ///   refresh to become a learner. The refresh does nothing if the vote or effective membership
    ///   has changed since the removal was rechecked. `After(0)` skips only the initial delay.
    /// - [`Never`](StepDownPolicy::Never): the removed Leader keeps leading, until the application
    ///   reverts it manually with [`Trigger::refresh_server_state()`].
    ///
    /// In CLI it is either a "never" literal (`never`, `no`, `none`, `off` or `false`,
    /// case-insensitive) or the number of milliseconds, e.g.,
    /// `--removed-leader-step-down=never` or `--removed-leader-step-down=150`.
    ///
    /// Defaults to `After(150)`.
    ///
    /// [`Trigger::refresh_server_state()`]: crate::raft::trigger::Trigger::refresh_server_state
    #[since(version = "0.10.0")]
    #[cfg_attr(feature = "clap", clap(long, default_value = "150", value_parser = parse_step_down_policy))]
    #[cfg_attr(feature = "serde", serde(default = "default_removed_leader_step_down"))]
    pub removed_leader_step_down: StepDownPolicy,

    /// Duration in milliseconds of each suppression or send phase after quorum loss.
    ///
    /// `None` preserves existing behavior. `Some(R)` starts with a suppression phase after the
    /// Leader lease expires, then alternates suppression and send phases of length `R`. Before the
    /// first quorum acknowledgement, the current Vote's last-modified time is used. A suppression
    /// phase holds back heartbeats, log replication and snapshot transmission.
    ///
    /// `R` must be at least `leader_lease + election_timeout_max`. See
    /// [`CheckQuorum`](crate::docs::protocol::check_quorum).
    #[since(version = "0.10.0", change = "suppress log replication and snapshots too")]
    #[since(version = "0.10.0", change = "added quorum-loss heartbeat phase interval")]
    #[cfg_attr(feature = "clap", clap(long))]
    #[cfg_attr(feature = "serde", serde(default))]
    pub quorum_loss_probe_interval: Option<u64>,

    /// Whether a follower runs a Pre-Vote round before incrementing its term and starting a real
    /// election.
    ///
    /// When enabled (`Some(true)`), a follower whose election timer fires first asks peers whether
    /// they *would* grant it a vote at `term + 1`, without persisting any vote or bumping its term.
    /// Only after a quorum would grant does it run the real election. This prevents a node that
    /// cannot currently win — e.g. one that was partitioned, restarted, or has a stale log — from
    /// inflating its term and disrupting a healthy leader once it reconnects.
    ///
    /// When disabled (`Some(false)`), a follower increments its term and votes for itself
    /// immediately on election timeout, the historical Openraft behavior. The leader-lease already
    /// rejects such a candidate's vote requests, so Pre-Vote is an optional refinement rather than
    /// a correctness requirement.
    ///
    /// `None` (the default) leaves the choice to Openraft, which currently treats it as disabled.
    /// Leaving it unset lets a future release change this default without breaking configs that
    /// never opted in.
    ///
    /// Pre-Vote uses a separate network RPC
    /// ([`RaftNetworkV2::pre_vote`](crate::network::v2::RaftNetworkV2::pre_vote)). A peer whose
    /// network does not implement it is counted as granting the Pre-Vote, so a cluster mid-upgrade
    /// stays live.
    #[since(version = "0.10.0")]
    // clap 4 requires `num_args = 0..=1`, or it complains about missing arg error
    // https://github.com/clap-rs/clap/discussions/4374
    #[cfg_attr(feature = "clap", clap(long,
           action = clap::ArgAction::Set,
           num_args = 0..=1,
           default_missing_value = "true"
    ))]
    pub enable_pre_vote: Option<bool>,

    /// Default backoff policy used when
    /// [`RaftNetworkV2::backoff`](crate::network::RaftNetworkV2::backoff) returns `None`.
    ///
    /// Defaults to `"200ms"` if not specified.
    ///
    /// The string lists the first few retry delays explicitly. After those, the sequence
    /// continues automatically — smoothly extended from **at most the last three explicit
    /// delays** by either an exponential `k · aˣ + t` or linear `k · x + t` form, whichever
    /// fits the tail. A trailing `..<max>` or `...<max>` caps every extrapolated delay at
    /// `<max>` (defaults to `1000ms`).
    ///
    /// # Syntax
    ///
    /// `<dur>` values separated by `,` or whitespace; an optional `..` or `...` before the
    /// last value marks it as the **max cap**. `<dur>` is a number with a unit suffix:
    /// `ns`, `us`, `ms`, `s`, `m`, `h`.
    ///
    /// # Examples
    ///
    /// **Doubling from a single anchor** — this is the default, `"200ms"`:
    ///
    /// ```text
    /// 200  400  800  1000  1000  1000  …    (ms; cap = 1000)
    /// ```
    ///
    /// **Exponential growth**, `"100ms 200ms 400ms ...5s"`:
    ///
    /// ```text
    /// 100  200  400  800  1600  3200  5000  5000  …    (ms; cap = 5000)
    /// ```
    ///
    /// **Linear growth**, `"1ms 2ms 3ms ...1500ms"` — the tail has constant difference, so the
    /// sequence continues that line until it hits the cap:
    ///
    /// ```text
    /// 1  2  3  4  5  6  …  1499  1500  1500  1500  …    (ms; cap = 1500)
    /// ```
    ///
    /// **Constant delay**, `"500ms 500ms 500ms"` — a flat tail stays flat:
    ///
    /// ```text
    /// 500  500  500  500  …    (ms)
    /// ```
    ///
    /// **Short warm-up, then extrapolate**, `"10ms 20ms ...2s"` — two anchors imply a doubling
    /// rate, extended automatically:
    ///
    /// ```text
    /// 10  20  40  80  160  320  640  1280  2000  2000  …    (ms; cap = 2000)
    /// ```
    ///
    /// Because only the last few explicit delays shape what follows, you can prepend any
    /// number of custom warm-up values without changing the long-run behavior.
    #[since(version = "0.10.0")]
    #[cfg_attr(feature = "clap", clap(long, default_value = DEFAULTS.backoff))]
    pub backoff: Option<String>,

    /// Whether transferring leadership resets the target's active replication backoff.
    ///
    /// `None` (the default) enables the reset. Set this to `Some(false)` to keep the target's
    /// current backoff delay during a leadership transfer.
    #[since(version = "0.10.0")]
    #[cfg_attr(feature = "clap", clap(long,
           action = clap::ArgAction::Set,
           num_args = 0..=1,
           default_missing_value = "true"
    ))]
    pub reset_backoff_on_transfer_leader: Option<bool>,

    /// Whether to allow to reset the replication progress to `None`, when the
    /// follower's log is found reverted to an early state. **Do not enable this in production**
    /// unless you know what you are doing.
    ///
    /// Although log state reversion is typically seen as a bug, enabling it can be
    /// useful for testing or other special scenarios. It only lets the replication progress reset:
    /// it adds no quorum-safety check and no recovery, so it does not make erasing a node's data
    /// safe. For the narrow case where erasing one voter cannot lose committed data, see the
    /// [FAQ][wipe-one-node].
    ///
    /// For one-shot log reversion, use
    /// [`Raft::trigger().allow_next_revert()`](crate::raft::trigger::Trigger::allow_next_revert).
    ///
    /// [wipe-one-node]: crate::docs::faq#can-i-wipe-out-the-data-of-one-node-and-wait-for-the-leader-to-replicate-all-data-to-it-again
    #[since(version = "0.10.0")]
    #[cfg_attr(feature = "clap", clap(long,
           action = clap::ArgAction::Set,
           num_args = 0..=1,
           default_missing_value = "true"
    ))]
    pub allow_log_reversion: Option<bool>,

    /// Whether a restarted former leader immediately campaigns to regain leadership.
    ///
    /// Enabled by default. A node whose saved vote identifies it as the former leader starts an
    /// election in a higher term if its membership permits campaigning. It becomes leader only
    /// after winning the election quorum. The campaign follows the usual log-freshness and
    /// leader-lease checks, so voters may reject it.
    ///
    /// This startup campaign runs independently of [`enable_tick`](Self::enable_tick) and
    /// [`enable_elect`](Self::enable_elect), without waiting for an election timeout. When disabled
    /// (`false`), the former leader starts as a follower or learner and follows normal election
    /// timing. The setting leaves follower, learner, and unfinished-candidate startup unchanged.
    ///
    /// The higher term prevents reuse of a log ID for different entries if the old leader
    /// replicated an entry but crashed before its local flush. Winning the election appends a
    /// blank entry in the new term, increasing the log index before the next client write. See
    /// [issue #2167](https://github.com/databendlabs/openraft/issues/2167) and
    /// [PR #2172](https://github.com/databendlabs/openraft/pull/2172).
    /// [`RaftLogStorage::append`] may still return before local persistence completes; its
    /// completion callback reports durability.
    ///
    /// **State-machine recovery**: If [`RaftStateMachine::apply`] does not flush state and the last
    /// committed log ID is not persisted, restart may restore an older state machine. Persist the
    /// committed log ID through [`RaftLogStorage::save_committed`], or call
    /// [`Raft::wait_for_recovery`] before serving reads. See [`docs::data::log_pointers`].
    ///
    /// [`Raft::wait_for_recovery`]: `crate::Raft::wait_for_recovery`
    /// [`RaftLogStorage::append`]: `crate::storage::RaftLogStorage::append`
    /// [`RaftLogStorage::save_committed`]: `crate::storage::RaftLogStorage::save_committed`
    /// [`RaftStateMachine::apply`]: `crate::storage::RaftStateMachine::apply`
    /// [`docs::data::log_pointers`]: `crate::docs::data::log_pointers#optionally-persisted-committed`
    // clap 4 requires `num_args = 0..=1`, or it complains about missing arg error
    // https://github.com/clap-rs/clap/discussions/4374
    #[since(version = "0.10.0", change = "restore leadership through a higher-term election")]
    #[since(version = "0.10.0")]
    #[cfg_attr(feature = "clap", clap(long,
           action = clap::ArgAction::Set,
           num_args = 0..=1,
           default_missing_value = "true"
    ))]
    pub enable_leader_restore: Option<bool>,
}

impl Default for Config {
    fn default() -> Self {
        Self {
            cluster_name: DEFAULTS.cluster_name.to_string(),
            election_timeout_min: DEFAULTS.election_timeout_min,
            election_timeout_max: DEFAULTS.election_timeout_max,
            heartbeat_interval: DEFAULTS.heartbeat_interval,
            append_entries_timeout: None,
            commit_linger: None,
            heartbeat_min_interval: Some(DEFAULTS.heartbeat_min_interval),
            install_snapshot_timeout: DEFAULTS.install_snapshot_timeout,
            max_payload_entries: DEFAULTS.max_payload_entries,
            max_append_entries: Some(DEFAULTS.max_append_entries),
            replication_lag_threshold: DEFAULTS.replication_lag_threshold,
            snapshot_policy: DEFAULTS.snapshot_policy.clone(),
            snapshot_max_chunk_size: DEFAULTS.snapshot_max_chunk_size,
            max_in_snapshot_log_to_keep: DEFAULTS.max_in_snapshot_log_to_keep,
            purge_batch_size: DEFAULTS.purge_batch_size,
            api_channel_size: Some(DEFAULTS.api_channel_size),
            api_batch_capacity: Some(DEFAULTS.api_batch_capacity),
            api_batch_linger_ms: Some(DEFAULTS.api_batch_linger_ms),
            notification_channel_size: Some(DEFAULTS.notification_channel_size),
            state_machine_channel_size: Some(DEFAULTS.state_machine_channel_size),
            enable_unbounded_state_machine_buffer: None,
            log_stage_capacity: None,
            broadcast_submitted_on_append: None,
            enable_tick: DEFAULTS.enable_tick,
            enable_heartbeat: DEFAULTS.enable_heartbeat,
            enable_elect: DEFAULTS.enable_elect,
            enable_local_lease_read: None,
            enable_relaxed_read: None,
            removed_leader_step_down: DEFAULTS.removed_leader_step_down.clone(),
            quorum_loss_probe_interval: DEFAULTS.quorum_loss_probe_interval,
            enable_pre_vote: DEFAULTS.enable_pre_vote,
            backoff: Some(DEFAULTS.backoff.to_string()),
            reset_backoff_on_transfer_leader: None,
            allow_log_reversion: None,
            enable_leader_restore: None,
        }
    }
}

impl Config {
    /// Generate a new random election timeout within the configured min and max values.
    pub fn new_rand_election_timeout<RT: AsyncRuntime>(&self) -> u64 {
        RT::thread_rng().random_range(self.election_timeout_min..self.election_timeout_max)
    }

    /// Get the timeout for an AppendEntries replication RPC.
    ///
    /// Returns [`append_entries_timeout`](Self::append_entries_timeout) if set; otherwise falls
    /// back to [`heartbeat_interval`](Self::heartbeat_interval).
    #[since(version = "0.10.3")]
    pub fn append_entries_timeout(&self) -> Duration {
        self.append_entries_timeout.unwrap_or_else(|| Duration::from_millis(self.heartbeat_interval))
    }

    /// Returns [`commit_linger`](Self::commit_linger) if set; otherwise 1 ms.
    pub(crate) fn commit_linger(&self) -> Duration {
        self.commit_linger.unwrap_or(DEFAULT_COMMIT_LINGER)
    }

    /// Get the timeout for sending and installing the last snapshot segment.
    pub fn install_snapshot_timeout(&self) -> Duration {
        Duration::from_millis(self.install_snapshot_timeout)
    }

    /// Whether to allow the replication to reset the state to `None` when a log state reversion is
    /// detected.
    ///
    /// By default, it does not allow log reversion, because it might indicate a bug in the system.
    #[since(version = "0.10.0")]
    pub(crate) fn get_allow_log_reversion(&self) -> bool {
        self.allow_log_reversion.unwrap_or(false)
    }

    /// Whether a former leader starts a higher-term election immediately after restart.
    ///
    /// Enabled by default; leadership still requires election quorum approval.
    #[since(version = "0.10.0")]
    pub(crate) fn enable_leader_restore(&self) -> bool {
        self.enable_leader_restore.unwrap_or(true)
    }

    /// Whether a leadership transfer resets the target's active replication backoff.
    pub(crate) fn get_reset_backoff_on_transfer_leader(&self) -> bool {
        self.reset_backoff_on_transfer_leader.unwrap_or(true)
    }

    /// Whether a follower runs a Pre-Vote round before starting a real election.
    ///
    /// Evaluates the [`enable_pre_vote`](Self::enable_pre_vote) option: `None` is treated as
    /// disabled (`false`), the current default.
    pub(crate) fn get_enable_pre_vote(&self) -> bool {
        self.enable_pre_vote.unwrap_or(false)
    }

    /// Whether to enable caller-side lease reads from the published leader state.
    pub(crate) fn get_enable_local_lease_read(&self) -> bool {
        self.enable_local_lease_read.unwrap_or(false)
    }

    /// Whether to permit local reads using the current leadership's no-op barrier.
    pub(crate) fn get_enable_relaxed_read(&self) -> bool {
        self.enable_relaxed_read.unwrap_or(false)
    }

    /// Get the API channel size for bounded MPSC channel.
    ///
    /// Defaults to 65536 if not specified.
    pub(crate) fn api_channel_size(&self) -> usize {
        saturating_usize(self.api_channel_size.unwrap_or(65536))
    }

    /// Get the maximum number of client writes that RaftCore merges into one batch.
    ///
    /// Defaults to 4096 if not specified.
    pub(crate) fn api_batch_capacity(&self) -> u64 {
        self.api_batch_capacity.unwrap_or(DEFAULTS.api_batch_capacity)
    }

    /// Get the milliseconds to wait for the next API message before handling the received one.
    ///
    /// Defaults to 0 if not specified.
    pub(crate) fn api_batch_linger_ms(&self) -> u64 {
        self.api_batch_linger_ms.unwrap_or(DEFAULTS.api_batch_linger_ms)
    }

    /// Get the default backoff policy string.
    ///
    /// Defaults to `"200ms"` if not specified.
    pub(crate) fn get_backoff(&self) -> &str {
        self.backoff.as_deref().unwrap_or(DEFAULTS.backoff)
    }

    /// Get the notification channel size for bounded MPSC channel.
    ///
    /// Defaults to 65536 if not specified.
    pub(crate) fn notification_channel_size(&self) -> usize {
        saturating_usize(self.notification_channel_size.unwrap_or(65536))
    }

    /// Get the state machine command channel size for bounded MPSC channel.
    ///
    /// Defaults to 1024 if not specified.
    pub(crate) fn state_machine_channel_size(&self) -> usize {
        saturating_usize(self.state_machine_channel_size.unwrap_or(1024))
    }

    /// Whether to buffer state-machine commands without a backlog limit; defaults to `false`.
    pub(crate) fn enable_unbounded_state_machine_buffer(&self) -> bool {
        self.enable_unbounded_state_machine_buffer.unwrap_or(false)
    }

    /// Get the lifecycle latency ring buffer capacity per stage.
    ///
    /// Defaults to 1024 if not specified.
    pub(crate) fn log_stage_capacity(&self) -> usize {
        saturating_usize(self.log_stage_capacity.unwrap_or(1024))
    }

    /// Whether to publish submitted logs after each append; defaults to `false`.
    pub(crate) fn broadcast_submitted_on_append(&self) -> bool {
        self.broadcast_submitted_on_append.unwrap_or(false)
    }

    /// Get the maximum number of log entries that merging puts into one append I/O operation.
    ///
    /// Defaults to 4096 if not specified.
    pub(crate) fn max_append_entries(&self) -> u64 {
        self.max_append_entries.unwrap_or(4096)
    }

    /// Get the minimum interval in milliseconds between two heartbeats to the same follower.
    ///
    /// Defaults to 0 if not specified, meaning heartbeat suppression is disabled.
    pub(crate) fn heartbeat_min_interval(&self) -> u64 {
        self.heartbeat_min_interval.unwrap_or(0)
    }

    /// Validate the state of this config.
    pub fn validate(self) -> Result<Config, ConfigError> {
        if self.election_timeout_min >= self.election_timeout_max {
            return Err(ConfigError::ElectionTimeout {
                min: self.election_timeout_min,
                max: self.election_timeout_max,
            });
        }

        if self.election_timeout_min <= self.heartbeat_interval {
            return Err(ConfigError::ElectionTimeoutLTHeartBeat {
                election_timeout_min: self.election_timeout_min,
                heartbeat_interval: self.heartbeat_interval,
            });
        }

        // An interval of 0 would make the heartbeat timer due at once after every round, and give
        // replication RPCs a deadline of 0.
        if self.heartbeat_interval == 0 {
            return Err(ConfigError::HeartbeatIntervalIs0);
        }

        if self.append_entries_timeout == Some(Duration::ZERO) {
            return Err(ConfigError::InvalidValue {
                field: "append_entries_timeout",
                reason: InvalidValueReason::MustBePositive,
            });
        }

        // A round of heartbeats goes out every `heartbeat_interval`, so heartbeats to a suppressed
        // follower are up to `heartbeat_min_interval + heartbeat_interval` apart.
        //
        // A `heartbeat_min_interval` of 0 disables suppression and leaves the heartbeat cadence
        // unchanged, so the constraint does not apply to it.
        //
        // Widen both operands before addition so the sum cannot overflow.
        let heartbeat_min_interval = self.heartbeat_min_interval();
        let suppression_enabled = heartbeat_min_interval > 0;
        let max_heartbeat_gap = u128::from(heartbeat_min_interval) + u128::from(self.heartbeat_interval);

        if suppression_enabled && u128::from(self.election_timeout_min) <= max_heartbeat_gap {
            return Err(ConfigError::HeartbeatMinIntervalTooLarge {
                election_timeout_min: self.election_timeout_min,
                heartbeat_interval: self.heartbeat_interval,
                heartbeat_min_interval,
            });
        }

        if self.max_payload_entries == 0 {
            return Err(ConfigError::MaxPayloadIs0);
        }

        // A threshold of 0 would start another build at the same committed position each time the
        // previous one completes or is refused.
        if self.snapshot_policy == SnapshotPolicy::LogsSinceLast(0) {
            return Err(ConfigError::SnapshotLogsSinceLastIs0);
        }

        // A transport reads each chunk into a byte buffer, whose capacity is at most `isize::MAX`.
        // A chunk size of 0 would send empty chunks that never finish the snapshot.
        if self.snapshot_max_chunk_size == 0 {
            return Err(ConfigError::SnapshotMaxChunkSizeIs0);
        }
        let max_chunk_size = u64::try_from(isize::MAX).unwrap_or(u64::MAX);
        check_fits("snapshot_max_chunk_size", self.snapshot_max_chunk_size, max_chunk_size)?;

        if self.log_stage_capacity == Some(0) {
            return Err(ConfigError::LogStageCapacityIs0);
        }

        // A capacity that does not fit `usize` would be truncated, on a 32-bit target possibly to
        // 0, which the zero check above would then miss.
        if let Some(capacity) = self.log_stage_capacity {
            let max_usize = u64::try_from(usize::MAX).unwrap_or(u64::MAX);
            check_fits("log_stage_capacity", capacity, max_usize)?;
        }

        // A channel size that does not fit `usize` would be truncated, possibly to 0. Whether the
        // runtime's channels accept a size is checked by `validate_channel_sizes()`, which
        // `Raft::new` runs before it builds any channel.
        let max_usize = u64::try_from(usize::MAX).unwrap_or(u64::MAX);
        for (field, size) in [
            ("api_channel_size", self.api_channel_size),
            ("notification_channel_size", self.notification_channel_size),
            ("state_machine_channel_size", self.state_machine_channel_size),
        ] {
            if let Some(size) = size {
                check_fits(field, size, max_usize)?;
            }
        }

        if let Some(probe_interval) = self.quorum_loss_probe_interval {
            // The Leader lease currently uses election_timeout_max. Leave time for that lease
            // to expire, then for one maximum election timeout before allowing heartbeats again.
            // Widen both operands before addition so the sum cannot overflow.
            let leader_lease = self.election_timeout_max;
            let min_probe_interval = u128::from(leader_lease) + u128::from(self.election_timeout_max);
            if u128::from(probe_interval) < min_probe_interval {
                return Err(ConfigError::QuorumLossProbeIntervalTooSmall {
                    election_timeout_max: self.election_timeout_max,
                    probe_interval,
                });
            }
        }

        // Validate the backoff policy string up-front so build_backoff() can assume it parses.
        BackoffSeries::parse(self.get_backoff())?;

        Ok(self)
    }

    /// Checks that the runtime's channels accept every channel size, given the sizes they
    /// accept, [`Mpsc::buffer_size_range()`](crate::async_runtime::Mpsc::buffer_size_range).
    ///
    /// [`validate()`](Self::validate) cannot check this, because a `Config` does not know the
    /// runtime. `Raft::new` runs it before it builds any channel, because `channel()` panics on a
    /// size outside the range.
    pub(crate) fn validate_channel_sizes(&self, accepted: RangeInclusive<usize>) -> Result<(), ConfigError> {
        for (field, size) in [
            ("api_channel_size", self.api_channel_size()),
            ("notification_channel_size", self.notification_channel_size()),
            ("state_machine_channel_size", self.state_machine_channel_size()),
        ] {
            if !accepted.contains(&size) {
                return Err(ConfigError::ChannelSizeOutOfRange { field, size, accepted });
            }
        }
        Ok(())
    }

    /// Build a [`Backoff`] iterator from the [`backoff`](Self::backoff) policy string.
    ///
    /// Panics if the policy is invalid — callers should obtain `Config` through [`Config::build`]
    /// or [`Config::validate`], which reject invalid policies up-front.
    #[since(version = "0.10.0")]
    pub fn build_backoff(&self) -> Backoff {
        let series =
            BackoffSeries::parse(self.get_backoff()).expect("backoff policy must be validated by Config::validate");
        Backoff::new(series.build())
    }
}

/// Returns [`ConfigError::TooLarge`] when `value` is greater than `max`, the largest value that
/// this target accepts for the setting `field`.
pub(super) fn check_fits(field: &'static str, value: u64, max: u64) -> Result<(), ConfigError> {
    if value > max {
        return Err(ConfigError::TooLarge { field, value, max });
    }
    Ok(())
}

/// Converts a size setting to `usize`, saturating at `usize::MAX`.
///
/// Validation rejects a size that does not fit. An unvalidated one saturates rather than wraps,
/// so that a runtime that cannot build a channel that large rejects it, instead of building a
/// smaller one.
fn saturating_usize(value: u64) -> usize {
    usize::try_from(value).unwrap_or(usize::MAX)
}
