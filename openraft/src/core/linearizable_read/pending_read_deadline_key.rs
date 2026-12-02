use std::cmp::Ordering;

/// Orders pending reads by response deadline and insertion sequence.
///
/// A read's deadline is independent of its quorum-acknowledgement threshold, because
/// [`LinearizerOption::wait_timeout`] is chosen per request. This key therefore forms a secondary
/// index over the same reads, ordered by the instant at which each read must be answered.
///
/// A read without a deadline, whose wait the runtime's clock cannot represent, sorts after every
/// read that has one, so expiry, which takes reads from the front, never reaches it.
///
/// [`LinearizerOption::wait_timeout`]: crate::raft::linearizable_read::LinearizerOption
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) struct PendingReadDeadlineKey<I> {
    pub(super) deadline: Option<I>,
    pub(super) sequence: u64,
}

impl<I> PendingReadDeadlineKey<I>
where I: Ord
{
    /// Return the tuple that orders keys: `None` deadlines after all others, then by deadline and
    /// sequence.
    fn order_key(&self) -> (bool, &Option<I>, u64) {
        (self.deadline.is_none(), &self.deadline, self.sequence)
    }
}

impl<I> Ord for PendingReadDeadlineKey<I>
where I: Ord
{
    fn cmp(&self, other: &Self) -> Ordering {
        self.order_key().cmp(&other.order_key())
    }
}

impl<I> PartialOrd for PendingReadDeadlineKey<I>
where I: Ord
{
    fn partial_cmp(&self, other: &Self) -> Option<Ordering> {
        Some(self.cmp(other))
    }
}
