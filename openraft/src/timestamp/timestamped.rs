use openraft_macros::since;

use crate::timestamp::RaftTimestamp;

/// Read and write access to the timestamp that a log entry or its payload stores.
///
/// The trait is optional. Implement it for the payload of a config whose entries carry a
/// timestamp: the default [`Entry`] implements it by forwarding to its payload. A custom
/// [`RaftEntry`] implements it directly. The default [`EntryPayload`] stores no timestamp and does
/// not implement it. With a [`TimestampSource`] installed, the leader calls `set_timestamp()` on
/// each entry it appends, and each node calls `get_timestamp()` on the last entry of each batch it
/// receives. [`UnstartedRaft::with_timestamp_source()`] requires `Timestamp` to be the
/// [`RaftTypeConfig::Timestamp`] of the config.
///
/// The timestamp is part of the entry, so store it wherever the entry is persisted or sent, as the
/// log store and the network do.
///
/// # Examples
///
/// ```
/// use openraft::timestamp::Timestamped;
///
/// struct MyPayload {
///     data: Option<String>,
///     time_ms: Option<u64>,
/// }
///
/// impl Timestamped for MyPayload {
///     type Timestamp = u64;
///
///     fn set_timestamp(&mut self, timestamp: u64) {
///         self.time_ms = Some(timestamp);
///     }
///
///     fn get_timestamp(&self) -> Option<u64> {
///         self.time_ms
///     }
/// }
///
/// let mut payload = MyPayload {
///     data: Some("x".to_string()),
///     time_ms: None,
/// };
/// assert_eq!(None, payload.get_timestamp());
///
/// payload.set_timestamp(1_000);
/// assert_eq!(Some(1_000), payload.get_timestamp());
/// assert_eq!(Some("x"), payload.data.as_deref());
/// ```
///
/// [`Entry`]: crate::impls::Entry
/// [`RaftEntry`]: crate::entry::RaftEntry
/// [`EntryPayload`]: crate::impls::EntryPayload
/// [`TimestampSource`]: crate::timestamp::TimestampSource
/// [`UnstartedRaft::with_timestamp_source()`]: crate::UnstartedRaft::with_timestamp_source
/// [`RaftTypeConfig::Timestamp`]: crate::RaftTypeConfig::Timestamp
#[since(version = "0.10.3")]
pub trait Timestamped {
    /// The type of the stored timestamp.
    #[since(version = "0.10.3")]
    type Timestamp: RaftTimestamp;

    /// Store `timestamp`, replacing any timestamp stored before.
    #[since(version = "0.10.3")]
    fn set_timestamp(&mut self, timestamp: Self::Timestamp);

    /// Return the stored timestamp, or `None` if none is stored.
    ///
    /// Like [`RaftEntry::get_membership()`], it returns an owned value, so that an implementation
    /// may store the timestamp in another form, such as a protobuf field.
    ///
    /// [`RaftEntry::get_membership()`]: crate::entry::RaftEntry::get_membership
    #[since(version = "0.10.3")]
    fn get_timestamp(&self) -> Option<Self::Timestamp>;
}
