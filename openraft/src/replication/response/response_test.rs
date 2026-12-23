use crate::engine::testing::UTConfig;
use crate::engine::testing::log_id;
use crate::replication::response::Progress;
use crate::replication::response::ReplicationResult;

#[test]
fn test_progress_display() {
    let progress = Progress::<UTConfig> {
        target: 2,
        result: Ok(ReplicationResult(Ok(Some(log_id(1, 2, 3))))),
        hint: None,
    };
    assert_eq!(
        "replication::Progress: target=2, result: Ok((Match:T1-N2.3))",
        progress.to_string()
    );

    let progress = Progress::<UTConfig> {
        target: 2,
        result: Err("timeout".to_string()),
        hint: None,
    };
    assert_eq!(
        "replication::Progress: target=2, result: Err(timeout)",
        progress.to_string()
    );
}

#[test]
fn test_replication_result_display() {
    let displayed = ReplicationResult::<UTConfig>(Ok(Some(log_id(1, 2, 3)))).to_string();
    assert_eq!(displayed, format!("(Match:{})", log_id(1, 2, 3)));

    let displayed = ReplicationResult::<UTConfig>(Err(log_id(1, 2, 3))).to_string();
    assert_eq!(displayed, format!("(Conflict:{})", log_id(1, 2, 3)));

    let displayed = ReplicationResult::<UTConfig>(Ok(None)).to_string();
    assert_eq!(displayed, "(Match:None)");
}
