use std::fmt;
use std::sync::Arc;
use std::sync::Mutex;
use std::time::Duration;

use maplit::btreeset;
use openraft_rt_tokio::TokioRuntime;
use pretty_assertions::assert_eq;

use crate::Membership;
use crate::MembershipState;
use crate::Vote;
use crate::core::ServerState;
use crate::declare_raft_types;
use crate::engine::Command;
use crate::engine::Engine;
use crate::engine::LogIdList;
use crate::engine::Stamper;
use crate::engine::testing::log_id;
use crate::entry::RaftEntry;
use crate::entry::RaftPayload;
use crate::raft::LogSegment;
use crate::raft_state::LogStateReader;
use crate::timestamp::TimestampSource;
use crate::timestamp::Timestamped;
use crate::type_config::TypeConfigExt;
use crate::type_config::alias::EntryOf;
use crate::type_config::alias::LogIdOf;
use crate::type_config::alias::SnapshotMetaOf;
use crate::type_config::alias::SnapshotOf;
use crate::type_config::alias::StoredMembershipOf;
use crate::utime::Leased;

/// A payload that stores normal data, a membership and a `u64` timestamp.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
#[cfg_attr(feature = "serde", derive(serde::Deserialize, serde::Serialize))]
struct StampedPayload {
    normal: Option<u64>,
    membership: Option<Membership<u64, ()>>,
    timestamp: Option<u64>,
}

impl fmt::Display for StampedPayload {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "normal={:?}, timestamp={:?}", self.normal, self.timestamp)
    }
}

impl RaftPayload for StampedPayload {
    type D = u64;
    type Membership = Membership<u64, ()>;

    fn blank() -> Self {
        Self::default()
    }

    fn with_normal(mut self, data: u64) -> Self {
        self.normal = Some(data);
        self
    }

    fn with_membership(mut self, membership: Membership<u64, ()>) -> Self {
        self.membership = Some(membership);
        self
    }

    fn get_membership(&self) -> Option<Membership<u64, ()>> {
        self.membership.clone()
    }
}

impl Timestamped for StampedPayload {
    type Timestamp = u64;

    fn set_timestamp(&mut self, timestamp: u64) {
        self.timestamp = Some(timestamp);
    }

    fn get_timestamp(&self) -> Option<u64> {
        self.timestamp
    }
}

declare_raft_types!(
    TsConfig:
        D = u64,
        R = (),
        Node = (),
        Timestamp = u64,
        Payload = StampedPayload,
        // The default runtime exists only with the `tokio-rt` feature.
        AsyncRuntime = TokioRuntime,
);

/// A source that returns the time it is set to, records the `last` of each `now()` call, and steps
/// 1 ms from the previous timestamp in `next()`.
#[derive(Clone, Default)]
struct Clock {
    time: Arc<Mutex<u64>>,
    lasts: Arc<Mutex<Vec<Option<u64>>>>,
}

impl Clock {
    fn at(time: u64) -> Self {
        let clock = Self::default();
        clock.set(time);
        clock
    }

    fn set(&self, time: u64) {
        *self.time.lock().unwrap() = time;
    }

    fn lasts(&self) -> Vec<Option<u64>> {
        self.lasts.lock().unwrap().clone()
    }

    fn install(&self, eng: &mut Engine<TsConfig>) {
        eng.stamper = Some(Box::new(Stamper::<TsConfig, _>::new(self.clone())));
    }
}

impl TimestampSource<u64> for Clock {
    fn now(&mut self, last: Option<&u64>) -> u64 {
        self.lasts.lock().unwrap().push(last.copied());
        *self.time.lock().unwrap()
    }

    fn next(&mut self, prev: &u64) -> u64 {
        prev + 1
    }
}

fn m1() -> Membership<u64, ()> {
    Membership::new_with_defaults(vec![btreeset! {1}], [])
}

/// An entry of normal data, stamped with `timestamp`.
fn stamped(log_id: LogIdOf<TsConfig>, timestamp: u64) -> EntryOf<TsConfig> {
    let mut entry = EntryOf::<TsConfig>::new_normal(log_id, 0);
    entry.set_timestamp(timestamp);
    entry
}

/// Take the output commands, and return the timestamps of the entries of each `AppendEntries`.
fn take_appended_timestamps(eng: &mut Engine<TsConfig>) -> Vec<Vec<Option<u64>>> {
    let commands = eng.output.take_commands();
    let appended = commands.into_iter().filter_map(|command| match command {
        Command::AppendEntries { entries, .. } => Some(entries.into_iter().map(|e| e.get_timestamp()).collect()),
        _ => None,
    });
    appended.collect()
}

/// Node 1, the established leader of term 3, whose log ends at index 3.
fn leader_eng() -> Engine<TsConfig> {
    let mut eng = Engine::testing_default(0);
    eng.state.enable_validation(false); // Disable validation for incomplete state

    eng.config.id = 1;
    eng.state.vote = Leased::new(TsConfig::now(), Duration::from_millis(500), Vote::new_committed(3, 1));
    eng.state.log_ids.append(log_id(2, 1, 3));
    eng.state.membership_state.set_effective(Arc::new(StoredMembershipOf::<TsConfig>::new(
        Some(log_id(1, 1, 1)),
        m1(),
    )));
    eng.testing_new_leader();
    eng.state.server_state = eng.calc_server_state();
    eng.output.take_commands();
    eng
}

/// Node 2, a follower of the leader of term 2, whose log ends at index 3.
fn follower_eng() -> Engine<TsConfig> {
    let mut eng = Engine::testing_default(0);
    eng.state.enable_validation(false); // Disable validation for incomplete state

    eng.config.id = 2;
    eng.state.vote = Leased::new(TsConfig::now(), Duration::from_millis(500), Vote::new(2, 1));
    // Last-per-leader format: leader 1's last at index 2, leader 2's last at index 3
    eng.state.log_ids.append(log_id(1, 1, 2));
    eng.state.log_ids.append(log_id(2, 1, 3));
    eng.state.membership_state = MembershipState::new(
        Arc::new(StoredMembershipOf::<TsConfig>::new(Some(log_id(1, 1, 1)), m1())),
        Arc::new(StoredMembershipOf::<TsConfig>::new(Some(log_id(1, 1, 1)), m1())),
    );
    eng.state.server_state = eng.calc_server_state();
    eng
}

#[test]
fn test_leader_reads_the_clock_once_per_batch() -> anyhow::Result<()> {
    let clock = Clock::at(1_000);
    let mut eng = leader_eng();
    clock.install(&mut eng);

    tracing::info!("--- the first entry of a batch gets now(), and each later entry next() of the previous one");
    {
        eng.try_leader_handler()?.leader_append_entries([
            StampedPayload::normal(1),
            StampedPayload::normal(2),
            StampedPayload::normal(3),
        ]);

        let want = vec![vec![Some(1_000), Some(1_001), Some(1_002)]];
        assert_eq!(want, take_appended_timestamps(&mut eng));
        assert_eq!(vec![None], clock.lasts(), "one reading of the clock per batch");
    }

    tracing::info!("--- the next batch gets the batch's last timestamp as last, and now() may equal it");
    {
        clock.set(1_002);
        eng.try_leader_handler()?.leader_append_entries([StampedPayload::blank()]);

        assert_eq!(vec![vec![Some(1_002)]], take_appended_timestamps(&mut eng));
        assert_eq!(vec![None, Some(1_002)], clock.lasts());
    }

    tracing::info!("--- a greater reading becomes last");
    {
        clock.set(1_100);
        eng.try_leader_handler()?.leader_append_entries([StampedPayload::blank()]);
        clock.set(1_200);
        eng.try_leader_handler()?.leader_append_entries([StampedPayload::blank()]);

        assert_eq!(
            vec![vec![Some(1_100)], vec![Some(1_200)]],
            take_appended_timestamps(&mut eng)
        );
        assert_eq!(vec![None, Some(1_002), Some(1_002), Some(1_100)], clock.lasts());
    }

    Ok(())
}

#[test]
#[cfg(debug_assertions)]
#[should_panic(expected = "TimestampSource::now() returned 900, less than last 1000")]
fn test_a_reading_less_than_last_panics_in_debug_builds() {
    let clock = Clock::at(1_000);
    let mut eng = leader_eng();
    clock.install(&mut eng);

    eng.try_leader_handler().unwrap().leader_append_entries([StampedPayload::blank()]);
    clock.set(900);
    eng.try_leader_handler().unwrap().leader_append_entries([StampedPayload::blank()]);
}

#[test]
#[cfg(not(debug_assertions))]
fn test_a_reading_less_than_last_is_replaced_by_last_in_release_builds() -> anyhow::Result<()> {
    let clock = Clock::at(1_000);
    let mut eng = leader_eng();
    clock.install(&mut eng);

    eng.try_leader_handler()?.leader_append_entries([StampedPayload::blank()]);
    clock.set(900);
    eng.try_leader_handler()?.leader_append_entries([StampedPayload::blank()]);

    assert_eq!(
        vec![vec![Some(1_000)], vec![Some(1_000)]],
        take_appended_timestamps(&mut eng)
    );
    Ok(())
}

/// A source that gives every entry its own timestamp, across batches too, as a nanosecond clock
/// may need. It reads a clock that stays at the given time.
struct UniqueClock(u64);

impl TimestampSource<u64> for UniqueClock {
    fn now(&mut self, last: Option<&u64>) -> u64 {
        last.map_or(self.0, |last| self.0.max(last + 1))
    }

    fn next(&mut self, prev: &u64) -> u64 {
        prev + 1
    }
}

#[test]
fn test_a_source_can_make_timestamps_unique_across_batches() -> anyhow::Result<()> {
    let mut eng = leader_eng();
    eng.stamper = Some(Box::new(Stamper::<TsConfig, _>::new(UniqueClock(1_000))));

    eng.try_leader_handler()?.leader_append_entries([StampedPayload::blank(), StampedPayload::blank()]);
    eng.try_leader_handler()?.leader_append_entries([StampedPayload::blank()]);

    let want = vec![vec![Some(1_000), Some(1_001)], vec![Some(1_002)]];
    assert_eq!(want, take_appended_timestamps(&mut eng), "the clock has not moved");
    Ok(())
}

/// A source whose `next()` returns the previous timestamp, which `next()` must exceed.
struct RepeatingNext;

impl TimestampSource<u64> for RepeatingNext {
    fn now(&mut self, _last: Option<&u64>) -> u64 {
        1_000
    }

    fn next(&mut self, prev: &u64) -> u64 {
        *prev
    }
}

#[test]
#[cfg(debug_assertions)]
#[should_panic(expected = "TimestampSource::next() returned 1000, not greater than the previous timestamp 1000")]
fn test_a_next_not_greater_than_the_previous_timestamp_panics_in_debug_builds() {
    let mut eng = leader_eng();
    eng.stamper = Some(Box::new(Stamper::<TsConfig, _>::new(RepeatingNext)));

    let payloads = [StampedPayload::blank(), StampedPayload::blank()];
    eng.try_leader_handler().unwrap().leader_append_entries(payloads);
}

#[test]
#[cfg(not(debug_assertions))]
fn test_a_next_not_greater_than_the_previous_timestamp_does_not_decrease_in_release_builds() -> anyhow::Result<()> {
    let mut eng = leader_eng();
    eng.stamper = Some(Box::new(Stamper::<TsConfig, _>::new(RepeatingNext)));

    let payloads = [StampedPayload::blank(), StampedPayload::blank()];
    eng.try_leader_handler()?.leader_append_entries(payloads);

    assert_eq!(vec![vec![Some(1_000), Some(1_000)]], take_appended_timestamps(&mut eng));
    Ok(())
}

#[test]
fn test_initial_entry_and_blank_entry_of_a_new_leader_are_stamped() -> anyhow::Result<()> {
    tracing::info!("--- initialize() stamps the first membership entry");
    {
        let clock = Clock::at(500);
        let mut eng = Engine::<TsConfig>::testing_default(0);
        eng.state.enable_validation(false); // Disable validation for incomplete state
        eng.config.id = 1;
        eng.state.server_state = eng.calc_server_state();
        clock.install(&mut eng);

        eng.initialize(m1())?;

        assert_eq!(vec![vec![Some(500)]], take_appended_timestamps(&mut eng));
        assert_eq!(vec![None], clock.lasts());
    }

    tracing::info!("--- a candidate that becomes leader stamps its blank entry");
    {
        let clock = Clock::at(700);
        let mut eng = Engine::<TsConfig>::testing_default(0);
        eng.state.enable_validation(false); // Disable validation for incomplete state
        eng.config.id = 1;
        eng.state.vote = Leased::new(TsConfig::now(), Duration::from_millis(500), Vote::new_committed(2, 1));
        eng.state.server_state = ServerState::Candidate;
        eng.state.membership_state.set_effective(Arc::new(StoredMembershipOf::<TsConfig>::new(
            Some(log_id(1, 1, 1)),
            m1(),
        )));
        clock.install(&mut eng);

        eng.vote_handler().become_leader();

        assert_eq!(vec![vec![Some(700)]], take_appended_timestamps(&mut eng));
    }

    Ok(())
}

#[test]
fn test_follower_raises_last_from_received_entries() -> anyhow::Result<()> {
    // Each phase reads `last` from the next `now()` call, by stamping an entry as the first of a
    // batch. The clock is set to the expected `last` first, because `stamp_first()` asserts that
    // `now()` returns at least `last`.
    let clock = Clock::at(30);
    let mut eng = follower_eng();
    clock.install(&mut eng);
    let read_last = |eng: &mut Engine<TsConfig>| {
        let mut entry = EntryOf::<TsConfig>::new_blank(log_id(9, 1, 9));
        eng.stamper.as_mut().unwrap().stamp_first(&mut entry);
    };

    tracing::info!("--- re-sent entries that the follower already holds raise last to their last entry");
    {
        let entries = vec![stamped(log_id(1, 1, 2), 20), stamped(log_id(2, 1, 3), 30)];
        eng.append_entries(
            &Vote::new_committed(2, 1),
            LogSegment::new(Some(log_id(1, 1, 1)), entries),
        )?;

        read_last(&mut eng);
        assert_eq!(vec![Some(30)], clock.lasts());
    }

    tracing::info!("--- a new leader replaces entry 3 with a smaller timestamp; last does not decrease");
    {
        let entries = vec![stamped(log_id(3, 1, 3), 25)];
        eng.append_entries(
            &Vote::new_committed(3, 1),
            LogSegment::new(Some(log_id(1, 1, 2)), entries),
        )?;
        assert_eq!(Some(&log_id(3, 1, 3)), eng.state.last_log_id(), "entry 3 is replaced");

        read_last(&mut eng);
        assert_eq!(vec![Some(30), Some(30)], clock.lasts());
    }

    tracing::info!("--- a later batch raises last to the timestamp of its last entry");
    {
        let entries = vec![stamped(log_id(3, 1, 4), 35), stamped(log_id(3, 1, 5), 40)];
        eng.append_entries(
            &Vote::new_committed(3, 1),
            LogSegment::new(Some(log_id(3, 1, 3)), entries),
        )?;

        clock.set(40);
        read_last(&mut eng);
        assert_eq!(vec![Some(30), Some(30), Some(40)], clock.lasts());
    }

    Ok(())
}

#[test]
fn test_without_a_source_entries_carry_no_timestamp() -> anyhow::Result<()> {
    let mut eng = leader_eng();

    eng.try_leader_handler()?
        .leader_append_entries([StampedPayload::normal(1), StampedPayload::blank()]);

    assert_eq!(vec![vec![None, None]], take_appended_timestamps(&mut eng));
    Ok(())
}

/// A source that reads a clock that stays at `time`, and returns at least `last`, as a correct
/// wall-clock source does. It records the `last` of each `now()` call.
#[derive(Clone, Default)]
struct MaxClock {
    time: u64,
    lasts: Arc<Mutex<Vec<Option<u64>>>>,
}

impl MaxClock {
    fn at(time: u64) -> Self {
        Self {
            time,
            lasts: Arc::default(),
        }
    }

    fn lasts(&self) -> Vec<Option<u64>> {
        self.lasts.lock().unwrap().clone()
    }

    fn install(&self, eng: &mut Engine<TsConfig>) {
        eng.stamper = Some(Box::new(Stamper::<TsConfig, _>::new(self.clone())));
    }
}

impl TimestampSource<u64> for MaxClock {
    fn now(&mut self, last: Option<&u64>) -> u64 {
        self.lasts.lock().unwrap().push(last.copied());
        last.map_or(self.time, |last| self.time.max(*last))
    }

    fn next(&mut self, prev: &u64) -> u64 {
        prev + 1
    }
}

/// Stamp an entry as the first of a batch, as a leader does, and return its timestamp.
fn stamp_one(eng: &mut Engine<TsConfig>) -> Option<u64> {
    let mut entry = EntryOf::<TsConfig>::new_blank(log_id(9, 1, 9));
    eng.stamper.as_mut().unwrap().stamp_first(&mut entry);
    entry.get_timestamp()
}

/// The metadata of a snapshot that includes the log up to `last_log_id`.
fn snapshot_meta(last_log_id: LogIdOf<TsConfig>, last_timestamp: Option<u64>) -> SnapshotMetaOf<TsConfig> {
    SnapshotMetaOf::<TsConfig> {
        last_log_id: Some(last_log_id),
        last_membership: StoredMembershipOf::<TsConfig>::new(Some(log_id(1, 1, 1)), m1()),
        last_timestamp,
    }
}

/// Install a snapshot with `meta` from the leader of term 2.
fn install_snapshot(eng: &mut Engine<TsConfig>, meta: SnapshotMetaOf<TsConfig>) {
    let (tx, _rx) = TsConfig::oneshot();
    let snapshot = SnapshotOf::<TsConfig, ()> { meta, snapshot: () };
    eng.handle_install_full_snapshot(Vote::new_committed(2, 1), snapshot, tx);
}

#[test]
fn test_startup_raises_last_from_the_snapshot() -> anyhow::Result<()> {
    let clock = MaxClock::at(1_000);
    let mut eng = follower_eng();
    clock.install(&mut eng);

    tracing::info!("--- start on a log purged up to index 3, which the snapshot includes at 5,000");
    {
        eng.state.log_ids = LogIdList::new(Some(log_id(2, 1, 3)), []);
        eng.state.snapshot_meta = snapshot_meta(log_id(2, 1, 3), Some(5_000));
        assert_eq!(Some(&log_id(2, 1, 3)), eng.state.last_log_id());

        eng.startup();
    }

    tracing::info!("--- stamping continues from the snapshot's timestamp, though the clock is at 1,000");
    {
        assert_eq!(Some(5_000), stamp_one(&mut eng));
        assert_eq!(vec![Some(5_000)], clock.lasts());
    }

    Ok(())
}

#[test]
fn test_installing_a_snapshot_raises_last() -> anyhow::Result<()> {
    let clock = MaxClock::at(1_000);
    let mut eng = follower_eng();
    clock.install(&mut eng);

    tracing::info!("--- a snapshot that includes index 3 at 5,000 raises last, though the clock is at 1,000");
    {
        install_snapshot(&mut eng, snapshot_meta(log_id(2, 1, 3), Some(5_000)));
        assert_eq!(Some(&log_id(2, 1, 3)), eng.state.snapshot_last_log_id(), "installed");

        assert_eq!(Some(5_000), stamp_one(&mut eng));
    }

    tracing::info!("--- later snapshots without a timestamp, or with a lower one, leave last as it is");
    {
        install_snapshot(&mut eng, snapshot_meta(log_id(2, 1, 5), None));
        install_snapshot(&mut eng, snapshot_meta(log_id(2, 1, 7), Some(4_000)));
        assert_eq!(Some(&log_id(2, 1, 7)), eng.state.snapshot_last_log_id(), "installed");

        assert_eq!(Some(5_000), stamp_one(&mut eng));
    }

    assert_eq!(vec![Some(5_000), Some(5_000)], clock.lasts());
    Ok(())
}

#[test]
#[cfg(debug_assertions)]
#[should_panic(expected = "has timestamp 40, less than 50 of the entry before it")]
fn test_a_received_batch_whose_timestamps_decrease_panics_in_debug_builds() {
    let clock = Clock::at(0);
    let mut eng = follower_eng();
    clock.install(&mut eng);

    let entries = vec![stamped(log_id(2, 1, 4), 50), stamped(log_id(2, 1, 5), 40)];
    let segment = LogSegment::new(Some(log_id(2, 1, 3)), entries);
    eng.append_entries(&Vote::new_committed(2, 1), segment).unwrap();
}

#[test]
#[cfg(not(debug_assertions))]
fn test_a_received_batch_whose_timestamps_decrease_is_accepted_in_release_builds() -> anyhow::Result<()> {
    let clock = Clock::at(0);
    let mut eng = follower_eng();
    clock.install(&mut eng);

    let entries = vec![stamped(log_id(2, 1, 4), 50), stamped(log_id(2, 1, 5), 40)];
    eng.append_entries(
        &Vote::new_committed(2, 1),
        LogSegment::new(Some(log_id(2, 1, 3)), entries),
    )?;

    assert_eq!(Some(&log_id(2, 1, 5)), eng.state.last_log_id());
    Ok(())
}

#[test]
fn test_an_entry_without_a_timestamp_ends_the_order_check() -> anyhow::Result<()> {
    let clock = Clock::at(0);
    let mut eng = follower_eng();
    clock.install(&mut eng);

    tracing::info!("--- entry 5 has no timestamp, so entry 6 below entry 4 is accepted in every build");
    {
        let entries = vec![
            stamped(log_id(2, 1, 4), 50),
            EntryOf::<TsConfig>::new_blank(log_id(2, 1, 5)),
            stamped(log_id(3, 1, 6), 40),
        ];
        eng.append_entries(
            &Vote::new_committed(3, 1),
            LogSegment::new(Some(log_id(2, 1, 3)), entries),
        )?;

        assert_eq!(Some(&log_id(3, 1, 6)), eng.state.last_log_id());
    }

    Ok(())
}
