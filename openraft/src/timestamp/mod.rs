//! Timestamps that log entries can carry.
//!
//! An entry or payload type that implements [`Timestamped`] stores a timestamp of a type that
//! implements [`RaftTimestamp`], such as `u64` milliseconds. The trait is optional: the default
//! [`EntryPayload`] stores no timestamp, and the default [`Entry`] implements [`Timestamped`] when
//! its payload does. Openraft does not stamp entries yet.
//!
//! [`EntryPayload`]: crate::impls::EntryPayload
//! [`Entry`]: crate::impls::Entry

mod raft_timestamp;
mod timestamped;

pub use raft_timestamp::RaftTimestamp;
pub use timestamped::Timestamped;
