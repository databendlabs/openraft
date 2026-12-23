use std::fmt;
use std::time::Duration;

use display_more::DisplayOptionExt;

use crate::Instant;
use crate::display_ext::DisplayInstantExt;

/// When the election timing permits this node to start its next election.
///
/// It covers timing only. The caller still checks the server state, campaign eligibility, and
/// runtime flags before it starts an election.
#[derive(Debug, Clone, Copy)]
#[derive(PartialEq, Eq)]
pub(crate) struct ElectionDeadline<I>
where I: Instant
{
    /// An election is due only strictly after this instant, when the vote lease extended by the
    /// election timeout has expired. See
    /// [`Leased::expires_at()`](crate::utime::Leased::expires_at).
    ///
    /// `None` imposes no lease wait: the vote was never updated, or this node is the single
    /// campaigner.
    pub(crate) lease_expires_at: Option<I>,

    /// An election is due only at or after this instant, when the in-flight Pre-Vote round has
    /// been pending for an election timeout.
    ///
    /// `None` when the next election skips Pre-Vote or no Pre-Vote round is in flight.
    pub(crate) pre_vote_retry_at: Option<I>,
}

impl<I> ElectionDeadline<I>
where I: Instant
{
    /// Whether the election timing permits starting an election at `now`.
    pub(crate) fn is_due(&self, now: I) -> bool {
        let lease_expired = self.lease_expires_at.is_none_or(|t| now > t);
        let retry_allowed = self.pre_vote_retry_at.is_none_or(|t| now >= t);
        lease_expired && retry_allowed
    }

    /// Return the earliest instant at which [`Self::is_due()`] holds, or `None` when it holds at
    /// every instant.
    ///
    /// The lease wait ends one nanosecond after `lease_expires_at`, the smallest step past its
    /// strict boundary.
    pub(crate) fn earliest_due_at(&self) -> Option<I> {
        let after_lease = self.lease_expires_at.map(|t| t + Duration::from_nanos(1));
        after_lease.max(self.pre_vote_retry_at)
    }
}

impl<I> fmt::Display for ElectionDeadline<I>
where I: Instant
{
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(
            f,
            "ElectionDeadline{{lease_expires_at: {}, pre_vote_retry_at: {}}}",
            self.lease_expires_at.as_ref().map(|t| t.display()).display(),
            self.pre_vote_retry_at.as_ref().map(|t| t.display()).display(),
        )
    }
}

#[cfg(test)]
mod election_deadline_test;
