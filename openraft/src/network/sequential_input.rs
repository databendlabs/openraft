use std::cmp::max;
use std::time::Duration;

use futures_util::Stream;
use futures_util::StreamExt;

use crate::OptionalSend;
use crate::RaftTypeConfig;
use crate::raft::AppendEntriesRequest;
use crate::rt::Instant;
use crate::type_config::TypeConfigExt;
use crate::type_config::alias::LogIdOf;
use crate::type_config::alias::VoteOf;

/// How long [`stream_append_sequential()`] holds a request that only advances the commit index.
///
/// A lone client's next write usually reaches the leader within this time of its previous write's
/// commit.
///
/// [`stream_append_sequential()`]: crate::network::stream_append_sequential
pub(crate) const COMMIT_HOLD: Duration = Duration::from_millis(1);

/// The input of [`stream_append_sequential()`], which yields its requests one at a time and holds
/// a request that only advances the commit index, so that the next append carries the commit.
///
/// The adapter sends a request only once the one before is answered, so a request in flight holds
/// back the next. Once a write commits and no newer entry waits, log replication sends a request
/// without entries that carries the new commit index, and the next write, which usually follows
/// just after, would wait for its response. Such a request is held instead, for [`COMMIT_HOLD`]:
///
/// - an append that follows it, at the same vote and `prev_log_id`, is sent in its place, with the
///   latest commit index;
/// - a newer commit-only request replaces it;
/// - anything else, the end of the input, or the end of the hold sends it alone, first.
///
/// A request that only advances the commit index has no entries, the vote of the request sent last
/// before it, and that request's last log id as `prev_log_id`. Every other request goes out at
/// once: a heartbeat or a probe is the only request of its stream.
///
/// [`stream_append_sequential()`]: crate::network::stream_append_sequential
pub(crate) struct SequentialInput<C, S>
where C: RaftTypeConfig
{
    input: S,

    /// How long a request that only advances the commit index is held.
    hold: Duration,

    /// The vote, the last log id and the commit index of the request returned last.
    last_sent: Option<(VoteOf<C>, Option<LogIdOf<C>>, Option<LogIdOf<C>>)>,

    /// What a hold read from `input` but did not send: `Some(Some(req))` is the request to send
    /// next, `Some(None)` the end of `input`, which must not be polled again.
    unsent: Option<Option<AppendEntriesRequest<C>>>,
}

impl<C, S> SequentialInput<C, S>
where
    C: RaftTypeConfig,
    S: Stream<Item = AppendEntriesRequest<C>> + OptionalSend + Unpin,
{
    pub(crate) fn new(input: S) -> Self {
        Self::with_hold(input, COMMIT_HOLD)
    }

    /// Hold a request that only advances the commit index for `hold`.
    pub(crate) fn with_hold(input: S, hold: Duration) -> Self {
        Self {
            input,
            hold,
            last_sent: None,
            unsent: None,
        }
    }

    /// Return the next request to send, or `None` once the input has ended.
    pub(crate) async fn next_request(&mut self) -> Option<AppendEntriesRequest<C>> {
        let request = match self.unsent.take() {
            Some(unsent) => unsent?,
            None => self.input.next().await?,
        };

        let request = if self.only_advances_commit(&request) {
            self.hold(request).await
        } else {
            request
        };

        self.last_sent = Some((
            request.vote.clone(),
            request.last_log_id(),
            request.leader_commit.clone(),
        ));
        Some(request)
    }

    /// Whether `request` carries no entries, only a newer commit index for the log the request sent
    /// last ends at.
    fn only_advances_commit(&self, request: &AppendEntriesRequest<C>) -> bool {
        let Some((vote, last_log_id, leader_commit)) = &self.last_sent else {
            return false;
        };
        request.entries.is_empty()
            && &request.vote == vote
            && &request.prev_log_id == last_log_id
            && &request.leader_commit > leader_commit
    }

    /// Hold `held`, a request that only advances the commit index, for up to `self.hold`, and
    /// return what to send instead: the append that follows it, or `held` itself.
    async fn hold(&mut self, mut held: AppendEntriesRequest<C>) -> AppendEntriesRequest<C> {
        let Some(deadline) = C::now().checked_add(self.hold) else {
            return held;
        };

        loop {
            let Ok(next) = C::timeout_at(deadline, self.input.next()).await else {
                return held;
            };
            let Some(mut next) = next else {
                self.unsent = Some(None);
                return held;
            };

            let follows = next.vote == held.vote && next.prev_log_id == held.prev_log_id;
            if !follows {
                self.unsent = Some(Some(next));
                return held;
            }

            next.leader_commit = max(next.leader_commit, held.leader_commit);
            if !next.entries.is_empty() {
                return next;
            }
            held = next;
        }
    }
}

#[cfg(test)]
mod sequential_input_test;
