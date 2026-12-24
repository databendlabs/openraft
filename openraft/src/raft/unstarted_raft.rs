use std::fmt;
use std::sync::Arc;
use std::sync::Mutex;

use openraft_macros::since;

use crate::Raft;
use crate::RaftTypeConfig;
use crate::engine::EntryStamper;
use crate::engine::Stamper;
use crate::storage::RaftStateMachine;
use crate::timestamp::TimestampSource;
use crate::timestamp::Timestamped;
use crate::type_config::alias::EntryOf;
use crate::type_config::alias::TimestampOf;

/// Holds the stamper that [`UnstartedRaft::with_timestamp_source()`] creates, until the start
/// closure that [`Raft::build()`] creates moves it into the Engine.
pub(in crate::raft) type StamperSlot<C> = Arc<Mutex<Option<Box<dyn EntryStamper<C>>>>>;

/// A Raft node that [`Raft::build()`] has built but not started.
///
/// [`Raft::build()`] reads storage and recovers the initial state, but starts no Raft task. Until
/// [`run()`](Self::run) starts them, RaftCore handles no request and the node does not campaign.
/// A request sent through [`raft()`](Self::raft) waits until then.
///
/// Before 0.10.3, [`Raft::build()`] returned the [`Raft`] handle itself, and `Raft::run()`
/// started it. Now only this value can start the node: `run()` consumes it, and it is not
/// [`Clone`]:
///
/// ```compile_fail,E0277
/// use openraft::RaftTypeConfig;
/// use openraft::UnstartedRaft;
/// use openraft::storage::RaftStateMachine;
///
/// fn assert_clone<T>()
/// where T: Clone {
/// }
///
/// fn check<C, SM>()
/// where
///     C: RaftTypeConfig,
///     SM: RaftStateMachine<C>,
/// {
///     assert_clone::<UnstartedRaft<C, SM>>();
/// }
/// ```
///
/// [`Raft`] has no public `run()`, so a handle that [`raft()`](Self::raft) returns cannot start
/// the node:
///
/// ```compile_fail,E0624
/// use openraft::Raft;
/// use openraft::RaftTypeConfig;
/// use openraft::storage::RaftStateMachine;
///
/// fn start<C, SM>(raft: &Raft<C, SM>)
/// where
///     C: RaftTypeConfig,
///     SM: RaftStateMachine<C>,
/// {
///     raft.run();
/// }
/// ```
///
/// Dropping this value without calling `run()` leaves the node unstarted.
#[since(version = "0.10.3")]
pub struct UnstartedRaft<C, SM>
where
    C: RaftTypeConfig,
    SM: RaftStateMachine<C>,
{
    raft: Raft<C, SM>,
    stamper_slot: StamperSlot<C>,
}

impl<C, SM> UnstartedRaft<C, SM>
where
    C: RaftTypeConfig,
    SM: RaftStateMachine<C>,
{
    pub(in crate::raft) fn new(raft: Raft<C, SM>, stamper_slot: StamperSlot<C>) -> Self {
        Self { raft, stamper_slot }
    }

    /// Stamp the entries that this node appends as leader with timestamps from `source`.
    ///
    /// The leader calls [`TimestampSource::now()`] for the first entry of each batch it appends,
    /// and [`TimestampSource::next()`] of the previous timestamp for each later entry: client
    /// writes, membership changes and the blank entry of a new leader. It stores each result with
    /// [`Timestamped::set_timestamp()`]. `now()` receives the greatest timestamp this node knows of
    /// in its log and must not return less, so a new leader whose clock is behind continues from
    /// the time of the previous leader.
    ///
    /// A second call replaces the source. A node that [`Raft::new()`] starts has no source, and
    /// its entries carry no timestamp. To start stamping on a running cluster, whose log store,
    /// snapshot store and network formats this changes, see [entry
    /// timestamps](crate::docs::data::entry_timestamp).
    ///
    /// ```ignore
    /// // `WallClockMs` is the example source of `TimestampSource`.
    /// let raft = Raft::build(id, config, network, log_store, state_machine)
    ///     .await?
    ///     .with_timestamp_source(WallClockMs)
    ///     .run();
    /// ```
    ///
    /// The payload of the config must store a timestamp of the config's
    /// [`Timestamp`](RaftTypeConfig::Timestamp) type. With the default
    /// [`EntryPayload`](crate::impls::EntryPayload), which stores none, the call does not compile:
    ///
    /// ```compile_fail,E0277
    /// use openraft::UnstartedRaft;
    /// use openraft::storage::RaftStateMachine;
    /// use openraft::timestamp::TimestampSource;
    ///
    /// openraft::declare_raft_types!(TypeConfig);
    ///
    /// struct Clock;
    ///
    /// impl TimestampSource<u64> for Clock {
    ///     fn now(&mut self, _last: &u64) -> u64 {
    ///         0
    ///     }
    ///
    ///     fn next(&mut self, prev: &u64) -> u64 {
    ///         prev + 1
    ///     }
    /// }
    ///
    /// fn install<SM>(unstarted: UnstartedRaft<TypeConfig, SM>) -> UnstartedRaft<TypeConfig, SM>
    /// where SM: RaftStateMachine<TypeConfig> {
    ///     unstarted.with_timestamp_source(Clock)
    /// }
    /// ```
    ///
    /// Nor does it compile when the payload stores `u64` timestamps but the config keeps the
    /// default [`NoTimestamp`](crate::impls::NoTimestamp); declare `Timestamp = u64` as well:
    ///
    /// ```compile_fail,E0271
    /// use openraft::RaftTypeConfig;
    /// use openraft::UnstartedRaft;
    /// use openraft::impls::NoTimestamp;
    /// use openraft::storage::RaftStateMachine;
    /// use openraft::timestamp::TimestampSource;
    /// use openraft::timestamp::Timestamped;
    ///
    /// fn install<C, SM, S>(unstarted: UnstartedRaft<C, SM>, source: S) -> UnstartedRaft<C, SM>
    /// where
    ///     C: RaftTypeConfig<Timestamp = NoTimestamp>,
    ///     C::Payload: Timestamped<Timestamp = u64>,
    ///     SM: RaftStateMachine<C>,
    ///     S: TimestampSource<NoTimestamp>,
    /// {
    ///     unstarted.with_timestamp_source(source)
    /// }
    /// ```
    #[since(version = "0.10.3")]
    pub fn with_timestamp_source<S>(self, source: S) -> Self
    where
        EntryOf<C>: Timestamped<Timestamp = TimestampOf<C>>,
        S: TimestampSource<TimestampOf<C>>,
    {
        let stamper: Box<dyn EntryStamper<C>> = Box::new(Stamper::<C, S>::new(source));
        *self.stamper_slot.lock().unwrap() = Some(stamper);
        self
    }

    /// Return the handle of the node, for the components that need it before the node starts.
    ///
    /// A clone of the handle keeps working after [`run()`](Self::run). A node shut down through
    /// it before `run()` stays stopped.
    #[since(version = "0.10.3")]
    pub fn raft(&self) -> &Raft<C, SM> {
        &self.raft
    }

    /// Start the Raft tasks of the node, and return its handle.
    ///
    /// A node shut down before this call stays stopped. The node stops once every [`Raft`]
    /// handle is dropped, so keep the returned handle or a clone of it.
    #[since(version = "0.10.3")]
    #[must_use = "the node stops once every `Raft` handle is dropped"]
    pub fn run(self) -> Raft<C, SM> {
        self.raft.run();
        self.raft
    }
}

impl<C, SM> fmt::Debug for UnstartedRaft<C, SM>
where
    C: RaftTypeConfig,
    SM: RaftStateMachine<C>,
{
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("UnstartedRaft").field("raft", &self.raft).finish()
    }
}
