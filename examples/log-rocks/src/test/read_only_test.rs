use openraft::RaftLogReader;
use openraft::storage::RaftLogStorage;
use openraft::testing::blank_ent;
use openraft::testing::log_id;
use openraft::type_config::TypeConfigExt;
use openraft_memstore::TypeConfig;
use rocksdb::ColumnFamilyDescriptor;
use rocksdb::DB;
use rocksdb::Options;
use tempfile::TempDir;

use crate::RocksLogStore;
use crate::id_to_bin;

#[test]
fn read_only_open_does_not_repair_purged_entries() {
    TypeConfig::run(async {
        let temp_dir = TempDir::new().unwrap();
        let path = temp_dir.path();
        let mut store = RocksLogStore::<TypeConfig>::open(path).unwrap();
        let entry = blank_ent::<TypeConfig>(1, 1, 1);
        super::append(&mut store, 1, [1]).await;
        store.purge(log_id::<TypeConfig>(1, 1, 1)).await.unwrap();
        drop(store);

        let mut options = Options::default();
        options.create_if_missing(false);
        options.create_missing_column_families(false);
        let descriptors =
            ["meta", "logs"].into_iter().map(|name| ColumnFamilyDescriptor::new(name, Options::default()));
        let db = DB::open_cf_descriptors(&options, path, descriptors).unwrap();
        let logs = db.cf_handle("logs").unwrap();
        let bytes = serde_json::to_vec(&entry).unwrap();
        db.put_cf(logs, id_to_bin(1), bytes).unwrap();
        drop(db);

        let mut read_only = RocksLogStore::<TypeConfig>::open_read_only(path).unwrap();
        let entries = read_only.try_get_log_entries(1..=1).await.unwrap();
        assert_eq!(
            vec![entry.log_id()],
            entries.iter().map(|entry| entry.log_id()).collect::<Vec<_>>()
        );
    });
}
