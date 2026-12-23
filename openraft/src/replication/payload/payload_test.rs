use super::Payload;
use crate::engine::testing::UTConfig;
use crate::engine::testing::log_id;
use crate::log_id_range::LogIdRange;

#[test]
fn test_display() {
    let range = LogIdRange::<UTConfig>::new(Some(log_id(1, 1, 52)), Some(log_id(1, 1, 60)));
    assert_eq!(
        "Probe{(T1-N1.52, T1-N1.60]}",
        Payload::Probe { log_id_range: range }.to_string()
    );

    let logs_since = Payload::<UTConfig>::LogsSince {
        prev: Some(log_id(1, 1, 52)),
    };
    assert_eq!("LogsSince{T1-N1.52}", logs_since.to_string());

    let logs_since = Payload::<UTConfig>::LogsSince { prev: None };
    assert_eq!("LogsSince{None}", logs_since.to_string());
}

#[test]
fn probe_completes_after_any_request() {
    let range = LogIdRange::<UTConfig>::new(Some(log_id(1, 1, 52)), Some(log_id(1, 1, 60)));
    let payload = Payload::Probe { log_id_range: range };

    let updated = payload.update_sent(range.prev);
    assert_eq!(None, updated);

    let payload = Payload::Probe { log_id_range: range };
    let updated = payload.update_sent(Some(log_id(1, 1, 53)));
    assert_eq!(None, updated);
}

#[test]
fn probe_completes_when_prev_is_acknowledged() {
    let range = LogIdRange::<UTConfig>::new(Some(log_id(1, 1, 52)), Some(log_id(1, 1, 60)));
    let payload = Payload::Probe { log_id_range: range };

    let updated = payload.update_matching(Some(log_id(1, 1, 51)));
    assert_eq!(Some(Payload::Probe { log_id_range: range }), updated);

    let payload = updated.unwrap();
    let updated = payload.update_matching(range.prev);
    assert_eq!(None, updated);
}

#[test]
fn fresh_learner_probe_completes_on_empty_acknowledgement() {
    let range = LogIdRange::<UTConfig>::new(None, Some(log_id(1, 1, 8)));
    let payload = Payload::Probe { log_id_range: range };

    let updated = payload.update_matching(None);
    assert_eq!(None, updated);
}

#[test]
fn empty_probe_sends_one_commit_only_request() {
    let matching = Some(log_id(1, 1, 52));
    let range = LogIdRange::<UTConfig>::new(matching, matching);
    let payload = Payload::Probe { log_id_range: range };

    let updated = payload.update_sent(matching);
    assert_eq!(None, updated);

    let payload = Payload::Probe { log_id_range: range };
    let updated = payload.update_matching(matching);
    assert_eq!(None, updated);
}

#[test]
fn pipeline_stays_open() {
    let prev = Some(log_id(1, 1, 52));
    let matching = Some(log_id(1, 1, 60));
    let pipeline = Payload::<UTConfig>::LogsSince { prev };

    let updated = pipeline.update_matching(matching);
    assert_eq!(Some(Payload::LogsSince { prev: matching }), updated);
}
