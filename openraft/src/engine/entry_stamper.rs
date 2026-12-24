use std::fmt::Debug;

use crate::OptionalSend;
use crate::RaftTypeConfig;
use crate::type_config::alias::EntryOf;
use crate::type_config::alias::SnapshotMetaOf;

/// Stamps the entries that the Engine appends, and tracks the greatest timestamp in the log.
///
/// The Engine holds it as `Box<dyn EntryStamper<C>>`. No method needs
/// `C::Payload: Timestamped`, so the Engine calls it without that bound: [`Stamper`], which
/// implements it, is created where the bound holds.
///
/// [`Stamper`]: crate::engine::Stamper
pub(crate) trait EntryStamper<C>
where
    Self: OptionalSend + Debug,
    C: RaftTypeConfig,
{
    /// Stamp `entry`, the first entry of a batch, with `TimestampSource::now()`, which must not be
    /// less than `last`, and set `last` to it.
    fn stamp_first(&mut self, entry: &mut EntryOf<C>);

    /// Stamp `entry`, a later entry of the batch, with `TimestampSource::next()` of `last`, the
    /// timestamp of the previous entry, which it must be greater than, and set `last` to it.
    fn stamp_next(&mut self, entry: &mut EntryOf<C>);

    /// Raise `last` to the timestamp of `entry`, the last entry of a batch that this node received
    /// or holds. Timestamps do not decrease in log order, so the last entry carries the newest.
    fn observe(&mut self, entry: &EntryOf<C>);

    /// Raise `last` to the `last_timestamp` of `meta`, the metadata of a snapshot that this node
    /// holds or installs. The snapshot covers entries that this node may never have received.
    fn observe_snapshot(&mut self, meta: &SnapshotMetaOf<C>);

    /// In debug builds, panic if an entry of `entries`, a batch that this node received, has a
    /// timestamp less than that of the entry before it, when neither is the default.
    ///
    /// An entry without a timestamp, which returns the default, ends the comparison: a leader
    /// without a source wrote it, and a node that restarts on a log ending in such an entry no
    /// longer knows `last`. Release builds check nothing.
    fn assert_ascending(&self, entries: &[EntryOf<C>]);
}
