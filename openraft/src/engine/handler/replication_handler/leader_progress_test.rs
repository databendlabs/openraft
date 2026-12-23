//! Tests of the progress a leader keeps of its own: the clock that its lease starts from, and the
//! matching of its own log.

use std::sync::Arc;
use std::time::Duration;

use maplit::btreeset;

use crate::Membership;
use crate::MembershipState;
use crate::Vote;
use crate::engine::Engine;
use crate::engine::testing::UTConfig;
use crate::engine::testing::log_id;
use crate::progress::stream_id::StreamId;
use crate::proposer::send_stamp::SendStamp;
use crate::type_config::TypeConfigExt;
use crate::type_config::alias::StoredMembershipOf;
use crate::utime::Leased;

/// A leader, node 1, of the voters `{1,2,3}`.
fn eng() -> Engine<UTConfig> {
    let mut eng = Engine::testing_default(0);
    eng.state.enable_validation(false); // Disable validation for incomplete state
    eng.config.id = 1;
    eng.state.vote = Leased::new(
        UTConfig::<()>::now(),
        Duration::from_millis(500),
        Vote::new_committed(2, 1),
    );
    eng.state.log_ids.append(log_id(1, 1, 3));
    let membership = Membership::<u64, ()>::new_with_defaults(vec![btreeset! {1, 2, 3}], []);
    let stored = Arc::new(StoredMembershipOf::<UTConfig>::new(Some(log_id(1, 1, 1)), membership));
    eng.state.membership_state = MembershipState::new(stored.clone(), stored);
    eng.testing_new_leader();
    eng
}

/// An acknowledgment through the current stream of a target counts for the leader's clock, and
/// with the leader's own it makes a quorum. One through another stream is stale and is ignored.
#[test]
fn test_try_update_leader_clock_counts_only_the_current_stream() {
    let mut eng = eng();
    let stamp = SendStamp::new(UTConfig::<()>::now(), 1);
    let stream_id = eng.leader.as_ref().unwrap().progress.try_get(&2).unwrap().data.stream_id;
    assert_ne!(StreamId::new(999), stream_id);

    tracing::info!("--- an acknowledgment through another stream is ignored");
    {
        eng.replication_handler().try_update_leader_clock(StreamId::new(999), 2, stamp);

        assert_eq!(None, eng.leader.as_ref().unwrap().last_quorum_acked_stamp());
    }

    tracing::info!("--- one through the current stream completes a quorum with the leader's own");
    {
        eng.replication_handler().try_update_leader_clock(stream_id, 2, stamp);

        assert!(eng.leader.as_ref().unwrap().last_quorum_acked_stamp().is_some());
    }
}

/// A flush of the leader's own log raises the matching of its own progress, and never lowers it.
#[test]
fn test_update_local_progress_raises_the_leader_matching() {
    let mut eng = eng();
    let own_matching = |eng: &Engine<UTConfig>| {
        let leader = eng.leader.as_ref().unwrap();
        leader.progress.try_get(&1).unwrap().matching().cloned()
    };

    eng.replication_handler().update_local_progress(Some(log_id(1, 1, 3)));
    assert_eq!(Some(log_id(1, 1, 3)), own_matching(&eng));

    eng.replication_handler().update_local_progress(Some(log_id(1, 1, 2)));
    assert_eq!(Some(log_id(1, 1, 3)), own_matching(&eng));
}
