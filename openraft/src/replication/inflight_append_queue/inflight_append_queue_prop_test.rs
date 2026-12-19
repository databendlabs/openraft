//! A property test of [`InflightAppendQueue`] against the requests of a generated stream session.
//!
//! The replication task credits the time that the queue returns for an answer to the leader's
//! clock progress, which decides whether a lease read may skip a quorum round. A time later than
//! the sending time of the request that the answer belongs to extends the lease past what the
//! follower granted. The test sends consecutive requests at increasing times, some of them without
//! entries, and answers them in order: full and partial acknowledgements, a conflict that ends the
//! session, and late copies of earlier acknowledgements. It knows which request each answer
//! belongs to.

use std::time::Duration;

use proptest::arbitrary::any;
use proptest::collection::vec;
use proptest::option;
use proptest::prop_assert;
use proptest::prop_assert_eq;
use proptest::proptest;

use super::InflightAppendQueue;
use crate::engine::testing::UTConfig;
use crate::engine::testing::log_id;
use crate::type_config::TypeConfigExt;
use crate::type_config::alias::InstantOf;
use crate::type_config::alias::LogIdOf;

type C = UTConfig;

/// Returns the log ID at `index`, or `None`, the position before the first entry.
fn lid(index: Option<u64>) -> Option<LogIdOf<C>> {
    index.map(|index| log_id(1, 1, index))
}

/// Returns one of `0..n`, as the next of `choices` selects, or `None` once they run out.
fn choose(choices: &mut impl Iterator<Item = u8>, n: u64) -> Option<u64> {
    choices.next().map(|choice| u64::from(choice) % n)
}

/// A request of the session: the entries after `prev` through `last`, sent at `sent_at`.
#[derive(Debug, Clone, Copy)]
struct Request {
    prev: Option<u64>,
    last: Option<u64>,
    sent_at: InstantOf<C>,
}

/// Returns the request ranges, each starting where the one before ends, with `lens` entries.
fn ranges(first_prev: Option<u64>, lens: &[u64]) -> Vec<(Option<u64>, Option<u64>)> {
    let mut prev = first_prev;
    let mut ranges = Vec::new();
    for len in lens {
        let last = match (prev, len) {
            (_, 0) => prev,
            (None, len) => Some(len - 1),
            (Some(prev), len) => Some(prev + len),
        };
        ranges.push((prev, last));
        prev = last;
    }
    ranges
}

/// Returns the earliest sending time of the requests that `covers` selects.
fn earliest(requests: &[Request], covers: impl Fn(&Request) -> bool) -> Option<InstantOf<C>> {
    requests.iter().filter(|request| covers(request)).map(|request| request.sent_at).min()
}

proptest! {
    /// No answer credits a time after the sending time of its request. An answer in order credits
    /// the earliest sending time among the requests that reach its log ID, which is its own
    /// request's time unless an earlier request ends there. A late answer behind the last fully
    /// acknowledged log ID credits nothing.
    #[test]
    fn prop_answers_credit_no_time_after_their_request(
        first_prev in option::of(0u64..3),
        lens in vec(0u64..=3, 1..=8),
        choices in vec(any::<u8>(), 64),
    ) {
        let base = C::now();
        let ranges = ranges(first_prev, &lens);
        let mut choices = choices.into_iter();

        let mut queue = InflightAppendQueue::<C>::new();
        let mut requests: Vec<Request> = Vec::new();
        // The request whose answers come next, and the greatest log ID they acknowledged.
        let mut answering = 0;
        let mut matched: Option<Option<u64>> = None;
        // The acknowledgements delivered so far, with the request each belongs to.
        let mut acks: Vec<(usize, Option<u64>)> = Vec::new();
        // The last log ID of the requests that the acknowledgements drained.
        let mut boundary: Option<Option<u64>> = None;

        while let Some(action) = choose(&mut choices, 4) {
            // Send the next request.
            if action == 0 || answering == requests.len() {
                let Some(&(prev, last)) = ranges.get(requests.len()) else { break };
                queue.push(lid(prev), lid(last));
                let sent_at = base + Duration::from_secs(requests.len() as u64 + 1);
                queue.queue.back_mut().expect("just pushed").sending_time = sent_at;
                requests.push(Request { prev, last, sent_at });
                continue;
            }

            // Deliver a late copy of an earlier acknowledgement.
            if action == 3 && !acks.is_empty() {
                let (owner, matching) = acks[choose(&mut choices, acks.len() as u64).unwrap_or(0) as usize];
                let credited = queue.drain_acked(&lid(matching));
                prop_assert!(credited.is_none_or(|t| t <= requests[owner].sent_at), "late ack of {:?} at {:?}", requests[owner], matching);
                if boundary.is_some_and(|boundary| lid(matching) < lid(boundary)) {
                    prop_assert_eq!(credited, None, "late ack at {:?} behind {:?}", matching, boundary);
                }
                continue;
            }

            // Answer the request in order: acknowledge some or all of its entries, or reject the
            // `prev` of one of its segments, at or after what its earlier answers acknowledged.
            let request = requests[answering];
            let from = matched.map_or(request.prev, |m| m.max(request.prev));
            let first = from.map_or(0, |from| from + 1);
            let span = request.last.map_or(0, |last| last + 1 - first.min(last + 1));
            let conflict = choose(&mut choices, 4) == Some(0) && request.last.is_some();

            if conflict {
                let low = from.unwrap_or(0);
                let index = low + choose(&mut choices, request.last.unwrap() - low + 1).unwrap_or(0);
                let credited = queue.drain_conflicted(&log_id(1, 1, index));
                let covers = |r: &Request| r.prev <= Some(index) && Some(index) <= r.last;
                prop_assert_eq!(credited, earliest(&requests, covers), "conflict at {} in {:?}", index, request);
                break;
            }

            // One of `from` and the `span` log IDs after it, up to `last`.
            let step = choose(&mut choices, span + 1).unwrap_or(span);
            let matching = match (from, step) {
                (_, 0) => from,
                (None, step) => Some(step - 1),
                (Some(from), step) => Some(from + step),
            };
            let credited = queue.drain_acked(&lid(matching));

            let own = earliest(&requests, |r| r.last == matching).unwrap_or(request.sent_at);
            prop_assert_eq!(credited, Some(own), "ack at {:?} of {:?}", matching, request);
            prop_assert!(own <= request.sent_at);

            let drained = requests.iter().map(|r| r.last).filter(|last| lid(*last) <= lid(matching)).max_by_key(|last| lid(*last));
            boundary = boundary.max(drained);
            acks.push((answering, matching));
            matched = Some(matching);
            if matching == request.last {
                answering += 1;
            }
        }
    }
}
