//! A model test of a [`RaftLogStorage`]: random sequences of the calls that Openraft makes run on a
//! fresh store, and after each call the store must read back what a model of it holds.
//!
//! The model holds the purge boundary, the entries after it, the vote and the committed log ID.
//! The calls keep to what Openraft does: entries are appended after the last log ID, a truncation
//! keeps every committed and purged entry, a purge removes only committed entries unless it passes
//! the last log ID as a snapshot install does, and neither the vote nor the committed log ID goes
//! back. A call may also close the store and open it again with [`StoreBuilder::reopen`], after
//! which the store must read back every call that returned before.

use std::any::Any;
use std::collections::BTreeMap;
use std::collections::BTreeSet;
use std::collections::hash_map::RandomState;
use std::fmt::Debug;
use std::future::Future;
use std::hash::BuildHasher;
use std::io;
use std::ops::Range;
use std::panic::AssertUnwindSafe;

use futures_util::FutureExt;
use futures_util::StreamExt;
use proptest::arbitrary::any;
use proptest::bool::weighted;
use proptest::collection::vec;
use proptest::prop_assert_eq;
use proptest::prop_oneof;
use proptest::strategy::Just;
use proptest::strategy::Strategy;
use proptest::strategy::ValueTree;
use proptest::test_runner::Config;
use proptest::test_runner::RngSeed;
use proptest::test_runner::TestCaseError;
use proptest::test_runner::TestRunner;

use super::Suite;
use super::append;
use super::log_id;
use super::voters;
use crate::LogIdOptionExt;
use crate::RaftLogReader;
use crate::RaftTypeConfig;
use crate::entry::RaftEntry;
use crate::storage::RaftLogStorage;
use crate::storage::RaftStateMachine;
use crate::testing::log::StoreBuilder;
use crate::type_config::alias::EntryOf;
use crate::type_config::alias::LogIdOf;
use crate::type_config::alias::VoteOf;
use crate::vote::raft_vote::RaftVoteExt;

/// The number of call sequences that the model test runs unless `PROPTEST_CASES` sets it. Each
/// sequence runs on a new store, and takes up to 0.2 s on the stores on disk of the examples.
const DEFAULT_CASES: u32 = 64;

/// A call to the store. Its numbers pick among the calls that the model allows next, so that every
/// sequence, and every sequence that shrinking makes of it, keeps to what Openraft does.
#[derive(Debug, Clone)]
enum Call {
    /// Append an entry for each item after the last log ID, a membership entry for each `true`.
    /// With `new_leader`, the entries are of a leader with a greater term.
    Append { new_leader: bool, memberships: Vec<bool> },
    /// Truncate after a log ID at or after the committed log ID and the purge boundary.
    TruncateAfter(u8),
    /// Purge up to a committed log ID after the purge boundary.
    Purge(u8),
    /// Purge up to a log ID `by` indexes past the last log ID, as a follower that installs a
    /// snapshot does. With `new_leader`, the log ID is of a leader with a greater term.
    PurgePastEnd { new_leader: bool, by: u64 },
    /// Save a vote of a greater term, or the last vote, committed if either is.
    SaveVote {
        term_bump: u64,
        node_id: u64,
        committed: bool,
    },
    /// Save a committed log ID at or after the last one.
    SaveCommitted(u8),
    /// Close the store and open it again from its data, with [`StoreBuilder::reopen`].
    Reopen,
}

/// A call, and the start and length that pick the range of log indexes to read after it.
#[derive(Debug, Clone)]
struct Step {
    call: Call,
    read: (u8, u8),
}

fn call() -> impl Strategy<Value = Call> {
    let append = (weighted(0.3), vec(weighted(0.25), 1..=4));
    let past_end = (weighted(0.5), 1u64..=3);
    let vote = (0u64..=2, 0u64..3, weighted(0.5));
    prop_oneof![
        4 => append.prop_map(|(new_leader, memberships)| Call::Append { new_leader, memberships }),
        2 => any::<u8>().prop_map(Call::TruncateAfter),
        2 => any::<u8>().prop_map(Call::Purge),
        1 => past_end.prop_map(|(new_leader, by)| Call::PurgePastEnd { new_leader, by }),
        1 => vote.prop_map(|(term_bump, node_id, committed)| Call::SaveVote { term_bump, node_id, committed }),
        2 => any::<u8>().prop_map(Call::SaveCommitted),
        1 => Just(Call::Reopen),
    ]
}

fn steps() -> impl Strategy<Value = Vec<Step>> {
    let step = (call(), any::<(u8, u8)>()).prop_map(|(call, read)| Step { call, read });
    vec(step, 1..=24)
}

/// What the store must hold after the calls so far.
struct Model<C>
where C: RaftTypeConfig
{
    /// The log ID of the last `purge()`.
    purged: Option<LogIdOf<C>>,
    /// Each entry after the purge boundary, in index order, with the voters of its membership.
    entries: Vec<(LogIdOf<C>, Option<BTreeSet<u64>>)>,
    /// The term, node ID and committed flag of the last saved vote.
    vote: Option<(u64, u64, bool)>,
    /// The log ID of the last `save_committed()`.
    committed: Option<LogIdOf<C>>,
    /// The term of the leader whose entries the next append writes. Its node ID is `term % 3`.
    term: u64,
    /// Whether `read_committed()` has returned a log ID. A store that does not save the committed
    /// log ID returns `None` every time.
    reads_committed: bool,
}

impl<C> Model<C>
where
    C: RaftTypeConfig,
    C::Term: From<u64>,
    C::NodeId: From<u64>,
{
    fn new() -> Self {
        Self {
            purged: None,
            entries: vec![],
            vote: None,
            committed: None,
            term: 1,
            reads_committed: false,
        }
    }

    /// The log ID of the last entry, or the purge boundary if no entry follows it.
    fn last_log_id(&self) -> Option<LogIdOf<C>> {
        let last = self.entries.last().map(|(log_id, _)| log_id.clone());
        last.or_else(|| self.purged.clone())
    }

    /// The log IDs that a call can name: the purge boundary and the log ID of each entry.
    fn log_ids(&self) -> Vec<LogIdOf<C>> {
        let entries = self.entries.iter().map(|(log_id, _)| log_id.clone());
        self.purged.clone().into_iter().chain(entries).collect()
    }

    /// The range of log indexes that `start` and `len` pick. It starts from two indexes before
    /// the first entry after the purge boundary to two indexes past the last log ID, so that reads
    /// also cover purged indexes and indexes past the log.
    fn read_range(&self, (start, len): (u8, u8)) -> Range<u64> {
        let first = self.purged.next_index().saturating_sub(2);
        let span = self.last_log_id().next_index() + 3 - first;
        let start = first + u64::from(start) % span;
        start..start + u64::from(len) % (span + 1)
    }

    /// The log ID at `index` of the leader whose entries the next append writes.
    fn leader_log_id(&self, index: u64) -> LogIdOf<C> {
        log_id::<C>(self.term, self.term % 3, index)
    }
}

/// Makes `call` on `store` and on `model`.
async fn make_call<C, LS>(store: &mut LS, model: &mut Model<C>, call: &Call) -> Result<(), io::Error>
where
    C: RaftTypeConfig,
    C::Membership: From<BTreeMap<C::NodeId, C::Node>>,
    C::Term: From<u64>,
    C::NodeId: From<u64>,
    C::Node: Default,
    LS: RaftLogStorage<C>,
{
    match call {
        Call::Append {
            new_leader,
            memberships,
        } => {
            if *new_leader {
                model.term += 1;
            }
            let first = model.last_log_id().next_index();
            let mut entries = Vec::with_capacity(memberships.len());
            for (index, membership) in (first..).zip(memberships) {
                let log_id = model.leader_log_id(index);
                let ids = membership.then(|| BTreeSet::from([1, 2, 3 + index % 3]));
                entries.push(match &ids {
                    Some(ids) => EntryOf::<C>::new_membership(log_id.clone(), membership_of::<C>(ids)),
                    None => EntryOf::<C>::new_blank(log_id.clone()),
                });
                model.entries.push((log_id, ids));
            }
            append(store, entries).await
        }
        Call::TruncateAfter(pick) => {
            // The truncation keeps every committed entry and the purge boundary. With neither, it
            // can remove every entry.
            let floor = std::cmp::max(model.committed.index(), model.purged.index());
            let mut kept =
                model.log_ids().into_iter().filter(|id| Some(id.index()) >= floor).map(Some).collect::<Vec<_>>();
            if floor.is_none() {
                kept.insert(0, None);
            }
            let Some(last_kept) = pick_one(&kept, *pick) else {
                return Ok(());
            };
            let first_removed = last_kept.next_index();
            model.entries.retain(|(id, _)| id.index() < first_removed);
            // A newer leader writes the entries that replace the removed ones.
            model.term += 1;
            store.truncate_after(last_kept).await
        }
        Call::Purge(pick) => {
            // Only applied entries are purged, and an entry is applied only after it is committed.
            let committed = model.committed.index();
            let entries = model.entries.iter().map(|(id, _)| id.clone());
            let purgeable = entries.filter(|id| Some(id.index()) <= committed).collect::<Vec<_>>();
            let Some(upto) = pick_one(&purgeable, *pick) else {
                return Ok(());
            };
            model.entries.retain(|(id, _)| id.index() > upto.index());
            model.purged = Some(upto.clone());
            store.purge(upto).await
        }
        Call::PurgePastEnd { new_leader, by } => {
            if *new_leader {
                model.term += 1;
            }
            let upto = model.leader_log_id(model.last_log_id().next_index() + by - 1);
            model.entries.clear();
            model.purged = Some(upto.clone());
            store.purge(upto).await
        }
        Call::SaveVote {
            term_bump,
            node_id,
            committed,
        } => {
            let vote = match model.vote {
                Some((term, node_id, was_committed)) if *term_bump == 0 => (term, node_id, was_committed || *committed),
                Some((term, _, _)) => (term + term_bump, *node_id, *committed),
                None => (*term_bump, *node_id, *committed),
            };
            model.vote = Some(vote);
            store.save_vote(&vote_of::<C>(vote)).await
        }
        Call::SaveCommitted(pick) => {
            let committed = model.committed.index();
            let later = model.log_ids().into_iter().filter(|id| Some(id.index()) >= committed).collect::<Vec<_>>();
            let Some(committed) = pick_one(&later, *pick) else {
                return Ok(());
            };
            model.committed = Some(committed.clone());
            store.save_committed(Some(committed)).await
        }
        Call::Reopen => unreachable!("the caller reopens the store, which needs the builder"),
    }
}

/// Checks that `store` reads back what `model` holds, reading the entries at the indexes in `read`.
async fn check<C, LS>(store: &mut LS, model: &mut Model<C>, read: &Range<u64>) -> Result<(), TestCaseError>
where
    C: RaftTypeConfig,
    C::Membership: From<BTreeMap<C::NodeId, C::Node>>,
    C::Term: From<u64>,
    C::NodeId: From<u64>,
    C::Node: Default,
    LS: RaftLogStorage<C>,
{
    let state = store.get_log_state().await.map_err(io_failure)?;
    prop_assert_eq!(
        &state.last_purged_log_id,
        &model.purged,
        "last_purged_log_id of get_log_state()"
    );
    prop_assert_eq!(
        &state.last_log_id,
        &model.last_log_id(),
        "last_log_id of get_log_state()"
    );

    let in_read = model.entries.iter().filter(|(id, _)| read.contains(&id.index()));
    let want = in_read.map(|(id, ids)| (id.clone(), ids.as_ref().map(membership_of::<C>))).collect::<Vec<_>>();

    let mut reader = store.get_log_reader().await;
    let entries = reader.try_get_log_entries(read.clone()).await.map_err(io_failure)?;
    prop_assert_eq!(parts::<C>(entries), want.clone(), "try_get_log_entries({:?})", read);

    let stream = reader.entries_stream(read.clone()).await;
    let entries = stream.collect::<Vec<_>>().await.into_iter().collect::<Result<Vec<_>, _>>();
    prop_assert_eq!(
        parts::<C>(entries.map_err(io_failure)?),
        want,
        "entries_stream({:?})",
        read
    );

    let vote = reader.read_vote().await.map_err(io_failure)?;
    prop_assert_eq!(vote, model.vote.map(vote_of::<C>), "read_vote()");

    // A store may skip saving the committed log ID, and then always reads back `None`.
    let committed = store.read_committed().await.map_err(io_failure)?;
    if committed.is_some() || model.reads_committed {
        model.reads_committed = true;
        prop_assert_eq!(committed, model.committed.clone(), "read_committed()");
    }
    Ok(())
}

/// The log ID and the membership of each entry.
fn parts<C>(entries: Vec<EntryOf<C>>) -> Vec<(LogIdOf<C>, Option<C::Membership>)>
where C: RaftTypeConfig {
    entries.into_iter().map(|entry| (entry.log_id(), entry.get_membership())).collect()
}

/// A membership whose voters are `ids`.
fn membership_of<C>(ids: &BTreeSet<u64>) -> C::Membership
where
    C: RaftTypeConfig,
    C::Membership: From<BTreeMap<C::NodeId, C::Node>>,
    C::NodeId: From<u64>,
    C::Node: Default,
{
    voters::<C>(ids.iter().map(|id| C::NodeId::from(*id)).collect())
}

fn vote_of<C>((term, node_id, committed): (u64, u64, bool)) -> VoteOf<C>
where
    C: RaftTypeConfig,
    C::Term: From<u64>,
    C::NodeId: From<u64>,
{
    VoteOf::<C>::from_term_node_id_committed(term.into(), node_id.into(), committed)
}

fn pick_one<T: Clone>(items: &[T], pick: u8) -> Option<T> {
    let len = items.len();
    (len > 0).then(|| items[pick as usize % len].clone())
}

fn io_failure(e: io::Error) -> TestCaseError {
    TestCaseError::fail(format!("I/O error: {e}"))
}

#[allow(unused)]
impl<C, LS, SM, B, G> Suite<C, LS, SM, B, G>
where
    C: RaftTypeConfig,
    C::Membership: From<BTreeMap<C::NodeId, C::Node>>,
    C::D: Debug,
    C::R: Debug,
    C::Term: From<u64>,
    C::NodeId: From<u64>,
    C::Node: Default,
    LS: RaftLogStorage<C>,
    SM: RaftStateMachine<C>,
    B: StoreBuilder<C, LS, SM, G>,
    G: Send + Sync,
{
    /// Runs random sequences of calls on fresh stores, and checks after each call that the store
    /// reads back what the model holds.
    pub(super) async fn test_log_store_matches_the_model(builder: &B) {
        let name = "the log store matches the model";
        run_property(name, &steps(), |steps| {
            Self::log_store_matches_the_model(builder, steps)
        })
        .await;
    }

    async fn log_store_matches_the_model(builder: &B, steps: Vec<Step>) -> Result<(), TestCaseError> {
        let built = builder.build().await;
        let (guard, mut store, _sm) = built.map_err(|e| TestCaseError::fail(format!("build a store: {e}")))?;

        let mut model = Model::<C>::new();
        for (i, step) in steps.iter().enumerate() {
            let at = |why: String| TestCaseError::fail(format!("step {i}, {:?}: {why}", step.call));
            match step.call {
                Call::Reopen => store = builder.reopen(&guard, store).await.map_err(|e| at(e.to_string()))?,
                _ => make_call(&mut store, &mut model, &step.call).await.map_err(|e| at(e.to_string()))?,
            }
            let read = model.read_range(step.read);
            check(&mut store, &mut model, &read).await.map_err(|e| at(reason(e)))?;
        }
        Ok(())
    }
}

/// Runs the async property `case` once for each input that `strategy` generates, and panics with
/// the shrunk failing input and the seed that reproduces it. A case fails when it returns an error
/// or panics. `PROPTEST_CASES`, [`DEFAULT_CASES`] if unset, and `PROPTEST_RNG_SEED` apply; no
/// failure is persisted to a file.
async fn run_property<S, F, Fut>(name: &str, strategy: &S, case: F)
where
    S: Strategy,
    F: Fn(S::Value) -> Fut,
    Fut: Future<Output = Result<(), TestCaseError>>,
{
    let mut config = Config {
        failure_persistence: None,
        ..Config::default()
    };
    if std::env::var_os("PROPTEST_CASES").is_none() {
        config.cases = DEFAULT_CASES;
    }
    let seed = match config.rng_seed {
        RngSeed::Fixed(seed) => seed,
        RngSeed::Random => RandomState::new().hash_one(name),
    };
    config.rng_seed = RngSeed::Fixed(seed);
    let (cases, max_shrink_iters) = (config.cases, config.max_shrink_iters);
    let mut runner = TestRunner::new(config);

    for _ in 0..cases {
        let mut tree = strategy.new_tree(&mut runner).unwrap_or_else(|e| panic!("{name}: {e}"));
        let Err(mut reason) = run_case(&case, tree.current()).await else {
            continue;
        };

        // Shrink as proptest does: simplify while the input fails, and complicate when it passes.
        let mut minimal = format!("{:#?}", tree.current());
        let mut iterations = 0;
        let mut shrinking = tree.simplify();
        while shrinking && iterations < max_shrink_iters {
            iterations += 1;
            let input = tree.current();
            let text = format!("{input:#?}");
            match run_case(&case, input).await {
                Err(why) => {
                    (reason, minimal) = (why, text);
                    shrinking = tree.simplify();
                }
                Ok(()) => shrinking = tree.complicate(),
            }
        }
        panic!("{name}: {reason}\nminimal failing input: {minimal}\nreproduce with PROPTEST_RNG_SEED={seed}");
    }
}

/// Runs `case` on `input`, and returns why it failed: an error or a panic.
async fn run_case<V, F, Fut>(case: &F, input: V) -> Result<(), String>
where
    F: Fn(V) -> Fut,
    Fut: Future<Output = Result<(), TestCaseError>>,
{
    match AssertUnwindSafe(case(input)).catch_unwind().await {
        Ok(result) => result.map_err(reason),
        Err(panic) => Err(format!("panicked: {}", panic_message(&*panic))),
    }
}

/// The reason of a failed or rejected case, without the prefix that `TestCaseError` displays.
fn reason(e: TestCaseError) -> String {
    match e {
        TestCaseError::Fail(why) | TestCaseError::Reject(why) => why.to_string(),
    }
}

fn panic_message(panic: &(dyn Any + Send)) -> String {
    let message = panic.downcast_ref::<&str>().map(|s| s.to_string());
    let message = message.or_else(|| panic.downcast_ref::<String>().cloned());
    message.unwrap_or_else(|| "a payload that is not a string".to_string())
}
