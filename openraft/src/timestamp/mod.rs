//! Timestamps that log entries can carry.
//!
//! [`RaftTypeConfig::Timestamp`] names the timestamp type of a config, which defaults to
//! [`NoTimestamp`], and [`SnapshotMeta`] records the greatest timestamp of the entries a snapshot
//! includes.
//!
//! Each [`Entry`] holds a timestamp of that type, which implements [`RaftTimestamp`], such as
//! `u64` milliseconds, in its `timestamp` field. With `NoTimestamp`, the field holds nothing.
//!
//! A node stamps the entries it appends as leader once a [`TimestampSource`] is installed with
//! [`UnstartedRaft::with_timestamp_source()`].
//!
//! [`RaftTypeConfig::Timestamp`]: crate::RaftTypeConfig::Timestamp
//! [`SnapshotMeta`]: crate::storage::SnapshotMeta
//! [`Entry`]: crate::impls::Entry
//! [`UnstartedRaft::with_timestamp_source()`]: crate::UnstartedRaft::with_timestamp_source

mod no_timestamp;
mod raft_timestamp;
mod timestamp_source;

pub use no_timestamp::NoTimestamp;
#[cfg(feature = "serde")]
pub(crate) use no_timestamp::is_no_timestamp;
pub use raft_timestamp::RaftTimestamp;
pub use timestamp_source::TimestampSource;
