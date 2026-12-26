use crate::RaftTypeConfig;
use crate::storage::v2::apply_responder_inner::ApplyResponderInner;

/// Responder for sending client write responses after applying an entry.
///
/// This wrapper enables zero-allocation response handling by allowing state machines
/// to send responses immediately after applying each entry, rather than buffering
/// them in a Vec.
///
/// # Construction
///
/// This type cannot be constructed by user code. Instances are provided by
/// Openraft when entries are passed to [`RaftStateMachine::apply`](super::RaftStateMachine::apply).
/// State machine implementations must call [`send()`](Self::send) for each entry once its effects
/// meet the store's visibility and durability requirements. The call may come from `apply()`, or
/// after `apply()` returns, from background work that the responder was moved into: see
/// "Persisting in the background" in [`RaftStateMachine::apply`](super::RaftStateMachine::apply),
/// and the [deferred acknowledgement](#deferred-acknowledgement) example below.
///
/// # Missing response
///
/// If the state machine does not call `send()`, the client gets no response. What the client
/// observes depends on what happens to the responder:
///
/// - While the state machine keeps the responder without calling `send()`, the client keeps
///   waiting: [`Raft::client_write`](crate::Raft::client_write) does not return.
/// - Dropping the responder without calling `send()` closes the response channel, and
///   `client_write` returns a [`Fatal`] error instead of the response. If RaftCore stops within one
///   second, the error is the one that stopped it; otherwise it is [`Fatal::Stopped`], even though
///   RaftCore is still running. [`Raft::client_write_many`](crate::Raft::client_write_many) yields
///   the same error in place of the entry's result, and ends its stream.
///
/// In neither case does the client learn whether the entry was applied: the state machine may
/// have applied it before it lost the responder. For a write submitted through
/// [`Raft::client_write_ff`](crate::Raft::client_write_ff) with a custom responder, dropping this
/// type drops that responder without a result; the [`Responder`] lifecycle contract describes how
/// such a responder should notify its waiter.
///
/// [`Fatal`]: crate::errors::Fatal
/// [`Fatal::Stopped`]: crate::errors::Fatal::Stopped
/// [`Responder`]: crate::raft::responder::Responder#lifecycle-callbacks
///
/// # Examples
///
/// ## Inline acknowledgement
///
/// A transient state machine that keeps one string value in memory. For each entry, it records
/// the entry's log ID as the last applied one and applies the payload, which for a membership
/// entry means storing the membership. Only then does it send the entry's response. No reader sees
/// the state while `apply()` holds `&mut self`, so every read after a response includes that
/// entry's updates. A persistent state machine instead sends the responses only after it durably
/// stores their entries' effects and apply progress, as
/// [`RaftStateMachine::apply`](super::RaftStateMachine::apply) requires: either before `apply()`
/// returns, or in the background, as the next example does.
///
/// ```no_run
/// use std::io;
///
/// use futures_util::Stream;
/// use futures_util::TryStreamExt;
/// use openraft::EntryPayload;
/// use openraft::OptionalSend;
/// use openraft::StoredMembership;
/// use openraft::storage::AppliedState;
/// use openraft::storage::EntryResponder;
/// use openraft::storage::RaftStateMachine;
/// use openraft::type_config::alias::AtLogPositionOf;
/// use openraft::type_config::alias::LogIdOf;
/// use openraft::type_config::alias::StoredMembershipOf;
/// # use openraft::RaftSnapshotBuilder;
/// # use openraft::type_config::alias::SnapshotMetaOf;
/// # use openraft::type_config::alias::SnapshotOf;
///
/// // A write carries the new value and responds with the value it replaced.
/// openraft::declare_raft_types!(pub TypeConfig: D = String, R = Option<String>);
///
/// pub struct StateMachine {
///     value: Option<String>,
///     last_applied: Option<LogIdOf<TypeConfig>>,
///     last_membership: StoredMembershipOf<TypeConfig>,
/// }
///
/// impl RaftStateMachine<TypeConfig> for StateMachine {
/// #   type SnapshotData = ();
/// #   type SnapshotBuilder = SnapshotBuilder;
/// #
///     async fn apply<Strm>(&mut self, mut entries: Strm) -> Result<(), io::Error>
///     where Strm: Stream<Item = Result<EntryResponder<TypeConfig>, io::Error>> + Unpin + OptionalSend {
///         // `?` returns the error of an entry that could not be read.
///         while let Some((entry, responder)) = entries.try_next().await? {
///             self.last_applied = Some(entry.log_id);
///
///             let response = match entry.payload {
///                 EntryPayload::Blank => None,
///                 EntryPayload::Normal(value) => self.value.replace(value),
///                 EntryPayload::Membership(membership) => {
///                     self.last_membership = StoredMembership::new(Some(entry.log_id), membership);
///                     None
///                 }
///             };
///
///             // `None` when no client waits for this entry, such as on a follower.
///             if let Some(responder) = responder {
///                 responder.send(response);
///             }
///         }
///         Ok(())
///     }
/// #
/// #   async fn applied_state(&mut self) -> Result<AppliedState<TypeConfig>, io::Error> {
/// #       let last_applied = self.last_applied.map(|log_id| AtLogPositionOf::<TypeConfig, ()>::new(log_id, ()));
/// #       Ok(AppliedState {
/// #           last_applied,
/// #           last_membership: self.last_membership.clone().try_into_entry(Default::default())?,
/// #       })
/// #   }
/// #
/// #   async fn get_snapshot_builder(&mut self) -> Self::SnapshotBuilder {
/// #       unimplemented!()
/// #   }
/// #
/// #   async fn install_snapshot(
/// #       &mut self,
/// #       _meta: &SnapshotMetaOf<TypeConfig>,
/// #       _snapshot: Self::SnapshotData,
/// #   ) -> Result<(), io::Error> {
/// #       unimplemented!()
/// #   }
/// #
/// #   async fn get_current_snapshot(&mut self) -> Result<Option<SnapshotOf<TypeConfig, ()>>, io::Error> {
/// #       unimplemented!()
/// #   }
/// }
/// #
/// # pub struct SnapshotBuilder;
/// #
/// # impl RaftSnapshotBuilder<TypeConfig> for SnapshotBuilder {
/// #   type SnapshotData = ();
/// #
/// #   async fn build_snapshot(&mut self) -> Result<SnapshotOf<TypeConfig, ()>, io::Error> {
/// #       unimplemented!()
/// #   }
/// # }
/// ```
///
/// ## Deferred acknowledgement
///
/// The same state machine, made persistent without waiting for its I/O in `apply()`, as
/// "Persisting in the background" in [`RaftStateMachine::apply`](super::RaftStateMachine::apply)
/// describes. `apply()` publishes each entry to readers in log order, releasing the lock after
/// each one. It then submits the batch's state to the backend, which writes records in the order
/// it receives them, so the durable state is always a prefix of the log. Last, it queues the
/// write's completion with the batch's responders, and returns.
///
/// One task sends every response. It takes the batches from the queue in the order `apply()`
/// queued them, which is log order, and sends a batch's responses once its write is durable. A
/// batch whose write finishes early still waits for every earlier batch, so clients get their
/// responses in log order across batches. The queue is bounded: when the backend falls behind,
/// `apply()` waits for room in it.
///
/// `applied_state()` first waits for the queue to drain, so it reports only durable progress. A
/// real store also drains it in `install_snapshot()`, and in `build_snapshot()` unless it makes the
/// snapshot durable; this example leaves those methods out.
///
/// ```no_run
/// use std::io;
/// use std::sync::Arc;
/// use std::sync::Mutex;
///
/// use futures_util::Stream;
/// use futures_util::TryStreamExt;
/// use openraft::EntryPayload;
/// use openraft::OptionalSend;
/// use openraft::StoredMembership;
/// use openraft::async_runtime::MpscReceiver;
/// use openraft::async_runtime::MpscSender;
/// use openraft::async_runtime::OneshotSender;
/// use openraft::storage::ApplyResponder;
/// use openraft::storage::AppliedState;
/// use openraft::storage::EntryResponder;
/// use openraft::storage::RaftStateMachine;
/// use openraft::type_config::TypeConfigExt;
/// use openraft::type_config::alias::AtLogPositionOf;
/// use openraft::type_config::alias::LogIdOf;
/// use openraft::type_config::alias::MpscReceiverOf;
/// use openraft::type_config::alias::MpscSenderOf;
/// use openraft::type_config::alias::OneshotReceiverOf;
/// use openraft::type_config::alias::OneshotSenderOf;
/// use openraft::type_config::alias::StoredMembershipOf;
/// # use openraft::RaftSnapshotBuilder;
/// # use openraft::type_config::alias::SnapshotMetaOf;
/// # use openraft::type_config::alias::SnapshotOf;
///
/// openraft::declare_raft_types!(pub TypeConfig: D = String, R = Option<String>);
///
/// /// Batches whose write may still be pending.
/// const QUEUE: usize = 4;
///
/// #[derive(Clone, Default)]
/// pub struct State {
///     value: Option<String>,
///     last_applied: Option<LogIdOf<TypeConfig>>,
///     last_membership: StoredMembershipOf<TypeConfig>,
/// }
///
/// /// Stands in for the store's backend: it writes records durably on its own thread, in the
/// /// order `submit()` received them.
/// pub struct Backend;
///
/// impl Backend {
///     /// Queue `state` to be written; the receiver resolves once it is durable.
///     pub fn submit(&self, state: State) -> OneshotReceiverOf<TypeConfig, io::Result<()>> {
///         // Hand `state` to the writer thread, with the sender of the returned receiver.
/// #       let _ = state;
/// #       unimplemented!()
///     }
/// }
///
/// type Responses = Vec<(ApplyResponder<TypeConfig>, Option<String>)>;
///
/// enum Pending {
///     /// A batch's write, and the responses to send once it is durable.
///     Batch(OneshotReceiverOf<TypeConfig, io::Result<()>>, Responses),
///     /// Completed once every earlier batch is durable and answered.
///     Drained(OneshotSenderOf<TypeConfig, ()>),
/// }
///
/// pub struct StateMachine {
///     /// What readers see.
///     state: Arc<Mutex<State>>,
///     backend: Backend,
///     queue: MpscSenderOf<TypeConfig, Pending>,
/// }
///
/// impl StateMachine {
///     pub fn new(state: State, backend: Backend) -> Self {
///         let (queue, rx) = TypeConfig::mpsc(QUEUE);
///         let _ = TypeConfig::spawn(respond(rx));
///         let state = Arc::new(Mutex::new(state));
///         Self { state, backend, queue }
///     }
///
///     /// Wait until every batch queued so far is durable and answered.
///     async fn drain(&self) -> Result<(), io::Error> {
///         let (tx, rx) = TypeConfig::oneshot();
///         self.queue.send(Pending::Drained(tx)).await.map_err(|_| failed())?;
///         rx.await.map_err(|_| failed())
///     }
/// }
///
/// /// Send each batch's responses once its write is durable, in the order the batches were queued.
/// async fn respond(mut queue: MpscReceiverOf<TypeConfig, Pending>) {
///     while let Some(pending) = queue.recv().await {
///         match pending {
///             Pending::Batch(durable, responses) => {
///                 // After a failed write, return: that drops the responders of this batch and of
///                 // every later one, and makes the next call that queues something fail.
///                 let Ok(Ok(())) = durable.await else { return };
///                 for (responder, response) in responses {
///                     responder.send(response);
///                 }
///             }
///             Pending::Drained(tx) => {
///                 let _ = tx.send(());
///             }
///         }
///     }
/// }
///
/// fn failed() -> io::Error {
///     io::Error::other("a background write failed")
/// }
///
/// impl RaftStateMachine<TypeConfig> for StateMachine {
/// #   type SnapshotData = ();
/// #   type SnapshotBuilder = SnapshotBuilder;
/// #
///     async fn apply<Strm>(&mut self, mut entries: Strm) -> Result<(), io::Error>
///     where Strm: Stream<Item = Result<EntryResponder<TypeConfig>, io::Error>> + Unpin + OptionalSend {
///         let mut responses = Vec::new();
///         while let Some((entry, responder)) = entries.try_next().await? {
///             // Publish the entry to readers, then release the lock.
///             let response = {
///                 let mut state = self.state.lock().unwrap();
///                 state.last_applied = Some(entry.log_id);
///                 match entry.payload {
///                     EntryPayload::Blank => None,
///                     EntryPayload::Normal(value) => state.value.replace(value),
///                     EntryPayload::Membership(membership) => {
///                         state.last_membership = StoredMembership::new(Some(entry.log_id), membership);
///                         None
///                     }
///                 }
///             };
///             if let Some(responder) = responder {
///                 responses.push((responder, response));
///             }
///         }
///
///         // Batches reach the backend in log order, so its durable state is a prefix of the log.
///         let state = self.state.lock().unwrap().clone();
///         let durable = self.backend.submit(state);
///
///         // Waits while the queue is full. Returning advances the applied progress, but the
///         // responses wait for the write.
///         self.queue.send(Pending::Batch(durable, responses)).await.map_err(|_| failed())
///     }
///
///     async fn applied_state(&mut self) -> Result<AppliedState<TypeConfig>, io::Error> {
///         // Once drained, the published state is durable.
///         self.drain().await?;
///         let state = self.state.lock().unwrap();
///         let last_applied = state.last_applied.map(|log_id| AtLogPositionOf::<TypeConfig, ()>::new(log_id, ()));
///         Ok(AppliedState {
///             last_applied,
///             last_membership: state.last_membership.clone().try_into_entry(Default::default())?,
///         })
///     }
/// #
/// #   async fn get_snapshot_builder(&mut self) -> Self::SnapshotBuilder {
/// #       unimplemented!()
/// #   }
/// #
/// #   async fn install_snapshot(
/// #       &mut self,
/// #       _meta: &SnapshotMetaOf<TypeConfig>,
/// #       _snapshot: Self::SnapshotData,
/// #   ) -> Result<(), io::Error> {
/// #       unimplemented!()
/// #   }
/// #
/// #   async fn get_current_snapshot(&mut self) -> Result<Option<SnapshotOf<TypeConfig, ()>>, io::Error> {
/// #       unimplemented!()
/// #   }
/// }
/// #
/// # pub struct SnapshotBuilder;
/// #
/// # impl RaftSnapshotBuilder<TypeConfig> for SnapshotBuilder {
/// #   type SnapshotData = ();
/// #
/// #   async fn build_snapshot(&mut self) -> Result<SnapshotOf<TypeConfig, ()>, io::Error> {
/// #       unimplemented!()
/// #   }
/// # }
/// ```
pub struct ApplyResponder<C: RaftTypeConfig> {
    pub(crate) inner: ApplyResponderInner<C>,
}

impl<C: RaftTypeConfig> ApplyResponder<C> {
    /// Send the response after applying an entry.
    ///
    /// The response will be returned by [`Raft::client_write`](crate::Raft::client_write).
    /// Call it once the entry meets the visibility and durability requirements of
    /// [`RaftStateMachine::apply`](super::RaftStateMachine::apply), either from `apply()` or, after
    /// it returns, from background work that the responder was moved into, as the
    /// [deferred acknowledgement](ApplyResponder#deferred-acknowledgement) example does.
    /// Without it, `client_write` waits as long as the responder is kept, and returns an error
    /// once the responder is dropped, as [Missing response](ApplyResponder#missing-response)
    /// describes. Neither outcome tells the client whether the entry was applied.
    ///
    /// This can complete `client_write` before `apply()` returns. With relaxed reads
    /// ([`LinearizerOption::with_relaxed`](crate::raft::linearizable_read::LinearizerOption::with_relaxed)), state-machine reads after a successful write response must
    /// include this entry's updates.
    /// If a transaction is published later in `apply()`, delay this call or the client-visible
    /// acknowledgement until publication.
    pub fn send(self, response: C::R) {
        self.inner.send(response)
    }
}
