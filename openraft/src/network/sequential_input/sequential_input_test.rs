use std::time::Duration;

use futures_util::Stream;
use futures_util::StreamExt;

use super::SequentialInput;
use crate::engine::testing::UTConfig;
use crate::engine::testing::log_id;
use crate::engine::testing::run_paused;
use crate::entry::RaftEntry;
use crate::raft::AppendEntriesRequest;
use crate::type_config::TypeConfigExt;
use crate::type_config::alias::EntryOf;
use crate::type_config::alias::InstantOf;
use crate::type_config::alias::VoteOf;

/// The hold of the tests: Tokio's timers fire at millisecond ticks, so the delays below are whole
/// milliseconds, well apart from it.
const HOLD: Duration = Duration::from_millis(10);

/// A request of term 1 after `prev`, with blank entries through `last` and the commit index
/// `commit`; no entries if `last == prev`.
fn request(prev: u64, last: u64, commit: u64) -> AppendEntriesRequest<UTConfig> {
    AppendEntriesRequest {
        vote: VoteOf::<UTConfig>::new_committed(1, 1),
        prev_log_id: Some(log_id(1, 1, prev)),
        leader_commit: Some(log_id(1, 1, commit)),
        entries: (prev + 1..=last).map(|i| EntryOf::<UTConfig>::new_blank(log_id(1, 1, i))).collect(),
    }
}

/// `(prev, last, commit)` of `request`, by index.
fn shape(request: &AppendEntriesRequest<UTConfig>) -> (u64, u64, u64) {
    let index = |log_id: Option<crate::type_config::alias::LogIdOf<UTConfig>>| log_id.map(|id| id.index).unwrap();
    (
        index(request.prev_log_id),
        index(request.last_log_id()),
        index(request.leader_commit),
    )
}

/// A stream that yields each request once its delay after the previous one has passed.
fn delayed(
    items: Vec<(Duration, AppendEntriesRequest<UTConfig>)>,
) -> impl Stream<Item = AppendEntriesRequest<UTConfig>> + Unpin {
    Box::pin(futures_util::stream::unfold(
        items.into_iter(),
        |mut items| async move {
            let (delay, request) = items.next()?;
            UTConfig::<()>::sleep(delay).await;
            Some((request, items))
        },
    ))
}

/// Return the shape of each request `input` yields, with how long after `started` it came out.
async fn drain<S>(
    mut input: SequentialInput<UTConfig, S>,
    started: InstantOf<UTConfig>,
) -> Vec<((u64, u64, u64), Duration)>
where
    S: Stream<Item = AppendEntriesRequest<UTConfig>> + Send + Unpin,
{
    let mut out = vec![];
    while let Some(request) = input.next_request().await {
        out.push((shape(&request), UTConfig::<()>::now() - started));
    }
    out
}

/// A commit-only request is held, and the append that follows it within the hold goes out in its
/// place with the commit index, at once.
#[test]
fn append_within_the_hold_carries_the_commit() {
    run_paused(async {
        let started = UTConfig::<()>::now();
        let input = delayed(vec![
            (Duration::ZERO, request(5, 6, 5)),
            (Duration::ZERO, request(6, 6, 6)),
            (Duration::from_millis(3), request(6, 7, 6)),
        ]);

        let got = drain(SequentialInput::with_hold(input, HOLD), started).await;

        assert_eq!(
            vec![((5, 6, 5), Duration::ZERO), ((6, 7, 6), Duration::from_millis(3))],
            got
        );
    });
}

/// A newer commit-only request replaces the held one, and the append after it carries the newest
/// commit index.
#[test]
fn newer_commit_replaces_the_held_one() {
    run_paused(async {
        let started = UTConfig::<()>::now();
        let input = delayed(vec![
            (Duration::ZERO, request(5, 6, 4)),
            (Duration::ZERO, request(6, 6, 5)),
            (Duration::from_millis(2), request(6, 6, 6)),
            (Duration::from_millis(2), request(6, 7, 5)),
        ]);

        let got = drain(SequentialInput::with_hold(input, HOLD), started).await;

        assert_eq!(
            vec![((5, 6, 4), Duration::ZERO), ((6, 7, 6), Duration::from_millis(4))],
            got
        );
    });
}

/// With nothing after it within the hold, the commit-only request goes out alone once the hold
/// ends; so it does when the input ends, or when a request that does not follow it comes.
#[test]
fn held_commit_goes_out_alone() {
    run_paused(async {
        tracing::info!("--- nothing within the hold: the commit goes out when the hold ends");
        {
            let started = UTConfig::<()>::now();
            let input = delayed(vec![
                (Duration::ZERO, request(5, 6, 5)),
                (Duration::ZERO, request(6, 6, 6)),
                (Duration::from_millis(15), request(6, 7, 6)),
            ]);

            let got = drain(SequentialInput::with_hold(input, HOLD), started).await;

            assert_eq!(
                vec![
                    ((5, 6, 5), Duration::ZERO),
                    ((6, 6, 6), HOLD),
                    ((6, 7, 6), Duration::from_millis(15)),
                ],
                got
            );
        }

        tracing::info!("--- the input ends within the hold: the commit goes out, then the input ends");
        {
            let started = UTConfig::<()>::now();
            let input = delayed(vec![
                (Duration::ZERO, request(5, 6, 5)),
                (Duration::ZERO, request(6, 6, 6)),
            ]);

            let got = drain(SequentialInput::with_hold(input, HOLD), started).await;

            assert_eq!(vec![((5, 6, 5), Duration::ZERO), ((6, 6, 6), Duration::ZERO)], got);
        }

        tracing::info!("--- a request at another prev_log_id: the commit goes out first, then the request");
        {
            let started = UTConfig::<()>::now();
            let input = delayed(vec![
                (Duration::ZERO, request(5, 6, 5)),
                (Duration::ZERO, request(6, 6, 6)),
                (Duration::from_millis(3), request(3, 4, 6)),
            ]);

            let got = drain(SequentialInput::with_hold(input, HOLD), started).await;

            let at = Duration::from_millis(3);
            assert_eq!(vec![((5, 6, 5), Duration::ZERO), ((6, 6, 6), at), ((3, 4, 6), at)], got);
        }
    });
}

/// An entry-less request goes out at once unless it only advances the commit index of the log the
/// request before it ended at: the first request of a stream, as a heartbeat or a probe is, one
/// at another `prev_log_id`, and one that carries no newer commit index.
#[test]
fn other_entry_less_requests_go_out_at_once() {
    run_paused(async {
        let pending = |requests: Vec<AppendEntriesRequest<UTConfig>>| {
            futures_util::stream::iter(requests).chain(futures_util::stream::pending())
        };

        tracing::info!("--- the first request of a stream");
        {
            let started = UTConfig::<()>::now();
            let mut input = SequentialInput::with_hold(pending(vec![request(6, 6, 6)]), HOLD);
            let first = input.next_request().await.unwrap();
            assert_eq!(
                ((6, 6, 6), Duration::ZERO),
                (shape(&first), UTConfig::<()>::now() - started)
            );
        }

        tracing::info!("--- a request at another prev_log_id, and one with no newer commit index");
        {
            let started = UTConfig::<()>::now();
            let requests = vec![request(5, 6, 5), request(4, 4, 6), request(4, 4, 6)];
            let mut input = SequentialInput::with_hold(pending(requests), HOLD);
            let mut got = vec![];
            for _ in 0..3 {
                let request = input.next_request().await.unwrap();
                got.push((shape(&request), UTConfig::<()>::now() - started));
            }
            assert_eq!(
                vec![
                    ((5, 6, 5), Duration::ZERO),
                    ((4, 4, 6), Duration::ZERO),
                    ((4, 4, 6), Duration::ZERO)
                ],
                got
            );
        }
    });
}
