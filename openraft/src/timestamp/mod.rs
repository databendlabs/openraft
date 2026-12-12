//! Timestamps that log entries can carry.
//!
//! [`RaftTypeConfig::Timestamp`] selects the type, and the configured payload stores it:
//! [`RaftPayload::with_timestamp()`] sets it, and [`RaftPayload::timestamp()`] and
//! [`RaftEntry::timestamp()`] read it. The default, [`NoTimestamp`], holds no time and takes no
//! space, and the default [`EntryPayload`] stores no timestamp.
//!
//! [`RaftTypeConfig::Timestamp`]: crate::RaftTypeConfig::Timestamp
//! [`RaftPayload::with_timestamp()`]: crate::entry::RaftPayload::with_timestamp
//! [`RaftPayload::timestamp()`]: crate::entry::RaftPayload::timestamp
//! [`RaftEntry::timestamp()`]: crate::entry::RaftEntry::timestamp
//! [`EntryPayload`]: crate::impls::EntryPayload

mod no_timestamp;
mod raft_timestamp;

pub use no_timestamp::NoTimestamp;
pub use raft_timestamp::RaftTimestamp;
