use std::fmt::Debug;

use crate::OptionalSend;
use crate::RaftTypeConfig;

/// Stamps the entries that the Engine appends, and tracks the greatest timestamp in the log.
///
/// The Engine holds it as `Box<dyn EntryStamper<C>>`. No method names the timestamp type, so the
/// Engine calls it without a `C::Entry: Timestamped` bound: [`Stamper`], which implements it, is
/// created where that bound holds.
///
/// [`Stamper`]: crate::engine::Stamper
pub(crate) trait EntryStamper<C>
where
    Self: OptionalSend + Debug,
    C: RaftTypeConfig,
{
    /// Stamp `entry`, the first entry of a batch, with `TimestampSource::now()`, which must not be
    /// less than `last`, and set `last` to it.
    fn stamp_first(&mut self, entry: &mut C::Entry);

    /// Stamp `entry`, a later entry of the batch, with `TimestampSource::next()` of `last`, the
    /// timestamp of the previous entry, which it must be greater than, and set `last` to it.
    fn stamp_next(&mut self, entry: &mut C::Entry);

    /// Raise `last` to the timestamp of `entry`, the last entry of a batch that this node received
    /// or holds. Timestamps do not decrease in log order, so the last entry carries the newest.
    fn observe(&mut self, entry: &C::Entry);
}
