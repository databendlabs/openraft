use openraft::type_config::TypeConfigExt;
use openraft::type_config::alias::SnapshotMetaOf;
use openraft::type_config::alias::VoteOf;
use tokio::io::AsyncReadExt;

use super::*;
use crate::network_v1::SnapshotMeta;

openraft::declare_raft_types!(TestConfig);

#[test]
fn received_file_reads_from_the_beginning() {
    TestConfig::run(async {
        let file = tempfile::tempfile().unwrap();
        let file = tokio::fs::File::from_std(file);
        let meta = SnapshotMeta::new(SnapshotMetaOf::<TestConfig>::default(), "transfer".to_string());
        let request = InstallSnapshotRequest::<TestConfig> {
            vote: VoteOf::<TestConfig>::new(1, 1),
            meta,
            offset: 0,
            data: b"complete snapshot".to_vec(),
            done: true,
        };
        let mut streaming = Streaming::<TestConfig, _>::new("transfer".to_string(), file);
        streaming.receive_chunk(&request).await.unwrap();
        let mut installed = streaming.finish(request.meta.signature()).await.unwrap();
        let mut actual = Vec::new();
        installed.read_to_end(&mut actual).await.unwrap();
        assert_eq!(actual, request.data);
    });
}
