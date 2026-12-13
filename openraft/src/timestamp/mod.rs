//! Timestamps that log entries can carry.
//!
//! An entry or payload type that implements [`Timestamped`] stores a timestamp of a type that
//! implements [`RaftTimestamp`], such as `u64` milliseconds. The trait is optional: the default
//! [`EntryPayload`] stores no timestamp, and the default [`Entry`] implements [`Timestamped`] when
//! its payload does.
//!
//! A node stamps the entries it appends as leader once a [`TimestampSource`] is installed with
//! [`UnstartedRaft::with_timestamp_source()`].
//!
//! [`EntryPayload`]: crate::impls::EntryPayload
//! [`Entry`]: crate::impls::Entry
//! [`UnstartedRaft::with_timestamp_source()`]: crate::UnstartedRaft::with_timestamp_source

mod raft_timestamp;
mod timestamp_source;
mod timestamped;

pub use raft_timestamp::RaftTimestamp;
pub use timestamp_source::TimestampSource;
pub use timestamped::Timestamped;
