//! Runs the storage [`Suite`] against the store in memory of [`crate::storage::testing`].
//!
//! The suite checks [`StorageHelper`](crate::storage::StorageHelper) and the default methods of
//! the storage traits, but only a store crate ran it. Running it here makes the unit tests of
//! this crate check them too.

use crate::engine::testing::UTConfig;
use crate::storage::testing::MemStoreBuilder;
use crate::testing::log::Suite;
use crate::type_config::TypeConfigExt;

#[test]
fn suite_passes_on_a_store_in_memory() {
    UTConfig::<()>::run(async {
        Suite::test_all(MemStoreBuilder).await.unwrap();
    });
}
