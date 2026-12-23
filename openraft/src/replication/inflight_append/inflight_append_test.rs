use super::InflightAppend;
use crate::display_ext::DisplayInstantExt;
use crate::engine::testing::UTConfig;
use crate::engine::testing::log_id;
use crate::type_config::TypeConfigExt;

/// The instant shows as a wall-clock time, which `display()` computes from the current time on
/// each call: two displays of one instant can differ, so the text around it is checked.
#[test]
fn test_display() {
    let now = UTConfig::<()>::now();
    let inflight = InflightAppend::<UTConfig> {
        sending_time: now,
        prev_log_id: None,
        last_log_id: Some(log_id(1, 2, 3)),
    };
    let displayed = inflight.to_string();
    let time = displayed
        .strip_prefix("InflightAppend{sending_time:")
        .and_then(|rest| rest.strip_suffix(", prev_log_id:None, last_log_id:T1-N2.3}"))
        .unwrap_or_else(|| panic!("unexpected text: {displayed}"));
    assert_eq!(now.display().to_string().len(), time.len(), "the time in: {displayed}");
}
