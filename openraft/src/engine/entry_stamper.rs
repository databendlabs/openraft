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
    /// Read the timestamp for the next batch of entries, which must not be less than `last`, and
    /// set `last` to it.
    fn begin_batch(&mut self);

    /// Store the timestamp of the current batch in `entry`.
    fn stamp(&mut self, entry: &mut C::Entry);

    /// Raise `last` to the newest timestamp of `entries`, consecutive entries that this node
    /// received or holds. Timestamps do not decrease in log order, so the newest is that of the
    /// last entry that carries one.
    fn observe(&mut self, entries: &[C::Entry]);
}
