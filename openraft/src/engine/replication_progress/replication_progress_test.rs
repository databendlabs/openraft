use super::TargetProgress;
use crate::engine::testing::UTConfig;
use crate::progress::entry::ProgressEntry;
use crate::progress::stream_id::StreamId;

#[test]
fn test_display() {
    let target = TargetProgress::<UTConfig> {
        target_node: (),
        progress: ProgressEntry::empty(2, StreamId::new(3), 20),
    };
    assert_eq!(
        "TargetProgress(2={P(StreamId(3))[None, 20), inflight:None})",
        target.to_string()
    );
}
