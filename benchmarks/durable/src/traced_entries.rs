//! The entries that `apply()` reads, stamped for the write trace.

use std::io;
use std::pin::Pin;
use std::task::Context;
use std::task::Poll;

use futures::Stream;
use openraft::entry::RaftPayload;
use openraft::impls::Entry;
use openraft::timestamp::RaftTimestamp;
use openraft::vote::RaftCommittedLeaderId;

use crate::write_trace;

/// Pass the entries of `inner` on unchanged, and record two steps for each: `apply` when the state
/// machine takes the entry, and `responded` when it next polls the stream.
///
/// The example's state machine sends an entry's response before it asks for the next entry, so
/// `responded` is when the response was sent; for an entry without a responder, such as on a
/// follower, it is when the state machine finished the entry.
pub(crate) struct TracedEntries<S> {
    inner: S,
    /// The index of the entry taken last, whose `responded` step the next poll records.
    taken: Option<u64>,
}

impl<S> TracedEntries<S> {
    pub(crate) fn new(inner: S) -> Self {
        Self { inner, taken: None }
    }
}

impl<S, CLID, P, T, R> Stream for TracedEntries<S>
where
    S: Stream<Item = Result<(Entry<CLID, P, T>, R), io::Error>> + Unpin,
    CLID: RaftCommittedLeaderId,
    P: RaftPayload,
    T: RaftTimestamp,
{
    type Item = S::Item;

    fn poll_next(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<Option<Self::Item>> {
        if let Some(index) = self.taken.take() {
            write_trace::mark("responded", index, index);
        }
        let polled = Pin::new(&mut self.inner).poll_next(cx);
        if let Poll::Ready(Some(Ok((entry, _)))) = &polled {
            let index = entry.log_id().index();
            write_trace::mark("apply", index, index);
            self.taken = Some(index);
        }
        polled
    }
}

#[cfg(test)]
mod tests {
    use futures::StreamExt;
    use openraft::testing::blank_ent;
    use raft_kv_log_wal_sm_mem::TypeConfig;

    use super::*;

    #[tokio::test]
    async fn an_entry_is_responded_when_the_next_one_is_asked_for() {
        write_trace::enable(write_trace::DEFAULT_WRITES);
        let entries = [41, 42].map(|index| Ok::<_, io::Error>((blank_ent::<TypeConfig>(1, 1, index), ())));
        let mut traced = TracedEntries::new(futures::stream::iter(entries));

        let stamped = |name: &str, index: u64| {
            let report = write_trace::report();
            let steps = report["steps"].as_array().unwrap().clone();
            steps.iter().any(|step| step["step"] == name && step["first"] == index)
        };

        traced.next().await.unwrap().unwrap();
        assert!(stamped("apply", 41));
        assert!(
            !stamped("responded", 41),
            "the state machine has not asked for the next entry"
        );

        traced.next().await.unwrap().unwrap();
        assert!(stamped("responded", 41));
        assert!(!stamped("responded", 42));

        let end = traced.next().await;
        assert!(end.is_none());
        assert!(stamped("responded", 42), "asking past the last entry responds to it");
    }
}
