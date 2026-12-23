use super::Replicate;
use crate::engine::testing::UTConfig;
use crate::engine::testing::log_id;
use crate::log_id_range::LogIdRange;
use crate::progress::inflight_id::InflightId;

#[test]
fn test_display() {
    let inflight_id = InflightId::new(7);

    let range = LogIdRange::<UTConfig>::new(Some(log_id(1, 1, 52)), Some(log_id(1, 1, 60)));
    let replicate = Replicate::new_probe(range, inflight_id);
    assert_eq!(
        "Replicate{probe: (T1-N1.52, T1-N1.60], inflight_id: 7}",
        replicate.to_string()
    );

    let replicate = Replicate::<UTConfig>::new_logs_since(Some(log_id(1, 1, 52)), inflight_id);
    assert_eq!("Replicate{logs_since: T1-N1.52, inflight_id: 7}", replicate.to_string());

    let replicate = Replicate::<UTConfig>::new_clear(inflight_id);
    assert_eq!("Replicate{clear, inflight_id: 7}", replicate.to_string());
}
