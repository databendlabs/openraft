use std::time::Duration;

use openraft::RaftLogReader;
use openraft::Vote;
use openraft::storage::IOFlushed;
use openraft::storage::RaftLogStorage;
use openraft::testing::blank_ent;
use openraft::type_config::TypeConfigExt;
use openraft_memstore::TypeConfig;
use tempfile::TempDir;

use crate::RocksLogStore;

#[test]
fn wal_sync_errors_reach_the_caller_and_callback() {
    TypeConfig::run(async {
        let dir = TempDir::new().unwrap();
        let mut store = RocksLogStore::<TypeConfig>::open(dir.path()).unwrap();
        let message = "injected WAL sync failure";
        store.wal_sync_error = Some(message);

        let vote = Vote::new(1, 1);
        tracing::info!(%vote, "--- the vote is written but save_vote must report the sync failure");
        {
            let error = store.save_vote(&vote).await.expect_err("the vote is not known to be durable");
            assert_eq!(message, error.to_string());
            assert_eq!(Some(vote), store.read_vote().await.unwrap());
        }

        tracing::info!(
            index = 0,
            "--- an append is readable on return but its completion must report the sync failure"
        );
        {
            let entry = blank_ent::<TypeConfig>(1, 1, 0);
            let log_id = entry.log_id();
            let (tx, rx) = TypeConfig::oneshot();
            store.append([entry], IOFlushed::signal(tx)).await.unwrap();
            let read = store.try_get_log_entries(0..1).await.unwrap();
            assert_eq!(1, read.len());
            assert_eq!(log_id, read[0].log_id());
            let error = TypeConfig::timeout(Duration::from_secs(5), rx)
                .await
                .expect("the callback completes")
                .expect("the callback sends a result")
                .expect_err("the log entry is not known to be durable");
            assert_eq!(message, error.to_string());
        }
    });
}
