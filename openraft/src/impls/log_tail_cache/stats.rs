use openraft_macros::since;

/// Cumulative range read counts for a [`LogTailCache`](super::LogTailCache).
///
/// The counters are sampled independently and count calls, not entries. Streams are not counted.
#[since(version = "0.10.3")]
#[derive(Debug)]
#[cfg_attr(feature = "serde", derive(serde::Serialize))]
pub struct LogTailCacheStats {
    /// Calls to `try_get_log_entries()` served from the cache.
    pub try_get_hits: u64,
    /// Calls to `try_get_log_entries()` forwarded to the inner reader.
    pub try_get_misses: u64,
    /// Calls to `limited_get_log_entries()` served from the cache.
    pub limited_get_hits: u64,
    /// Calls to `limited_get_log_entries()` forwarded to the inner reader.
    pub limited_get_misses: u64,
}
