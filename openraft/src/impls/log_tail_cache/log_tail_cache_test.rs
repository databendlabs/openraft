use std::io;
use std::ops::Bound;

use super::LogTailCache;
use crate::engine::testing::UTConfig;
use crate::testing::blank_ent;

#[test]
fn retains_only_a_bounded_contiguous_suffix() {
    let cache = LogTailCache::<UTConfig>::new(3);

    tracing::info!(capacity = 3, "stage an append larger than the cache");
    {
        let mut staged = cache.stage_append();
        for index in 1..=6 {
            staged.push(blank_ent::<UTConfig>(1, 1, index));
            assert!(staged.entries.len() <= 3);
        }
        cache.append(staged, || Ok(())).unwrap();
        let entries = cache.try_get(&(4..=6)).unwrap();
        assert_eq!(vec![4, 5, 6], entries.iter().map(|e| e.index()).collect::<Vec<_>>());
        assert!(cache.limited_get(3, 6).is_none());
    }

    tracing::info!(first = 8, "start a new cached suffix rather than span a gap");
    {
        let mut staged = cache.stage_append();
        staged.push(blank_ent::<UTConfig>(1, 1, 8));
        cache.append(staged, || Ok(())).unwrap();
        assert!(cache.try_get(&(6..=8)).is_none());
        assert!(cache.try_get(&(6..=6)).is_none());
        assert_eq!(8, cache.limited_get(8, 9).unwrap()[0].index());
    }
}

#[test]
fn overwrites_and_invalidates_persisted_ranges() {
    let cache = LogTailCache::<UTConfig>::new(3);
    let mut staged = cache.stage_append();
    for index in 7..=9 {
        staged.push(blank_ent::<UTConfig>(1, 1, index));
    }
    cache.append(staged, || Ok(())).unwrap();

    tracing::info!(first = 7, last = 10, "overwrite old entries with a new term");
    {
        let mut staged = cache.stage_append();
        for index in 7..=10 {
            staged.push(blank_ent::<UTConfig>(2, 1, index));
        }
        cache.append(staged, || Ok(())).unwrap();
        let entries = cache.try_get(&(8..=10)).unwrap();
        assert_eq!(blank_ent::<UTConfig>(2, 1, 9), entries[1]);
        assert!(cache.try_get(&(7..=8)).is_none());
    }

    tracing::info!(first = 10, through = 8, "truncate a suffix and purge a prefix");
    {
        cache.truncate_from(10, || Ok(())).unwrap();
        cache.purge_through(8, || Ok(())).unwrap();
        assert!(cache.try_get(&(8..=9)).is_none());
        assert!(cache.try_get(&(9..=10)).is_none());
        assert_eq!(blank_ent::<UTConfig>(2, 1, 9), cache.limited_get(9, 10).unwrap()[0]);
    }

    tracing::info!(first = 9, "clear the cache when an attempted write fails");
    {
        let error = cache.truncate_from(9, || Err::<(), _>(io::Error::other("write failed"))).unwrap_err();
        assert_eq!("write failed", error.to_string());
        assert!(cache.limited_get(9, 10).is_none());
    }
}

#[test]
fn handles_zero_capacity_and_index_boundaries() {
    tracing::info!("zero capacity still runs the store write");
    {
        let cache = LogTailCache::<UTConfig>::new(0);
        let mut staged = cache.stage_append();
        staged.push(blank_ent::<UTConfig>(1, 1, 0));
        assert!(staged.entries.is_empty());
        assert_eq!(7, cache.append(staged, || Ok(7)).unwrap());
        assert!(cache.try_get(&(0..1)).is_none());
    }

    tracing::info!(index = u64::MAX, "serve the last representable index without overflow");
    {
        let cache = LogTailCache::<UTConfig>::new(2);
        let mut staged = cache.stage_append();
        staged.push(blank_ent::<UTConfig>(1, 1, u64::MAX));
        cache.append(staged, || Ok(())).unwrap();
        assert_eq!(u64::MAX, cache.try_get(&(u64::MAX..=u64::MAX)).unwrap()[0].index());
        assert!(cache.try_get(&(Bound::Excluded(u64::MAX), Bound::Included(u64::MAX))).is_none());
        assert!(cache.try_get(&(..=u64::MAX)).is_none());
        assert!(cache.limited_get(0, 0).is_none());
        cache.purge_through(u64::MAX, || Ok(())).unwrap();
        assert!(cache.try_get(&(u64::MAX..=u64::MAX)).is_none());
    }
}
