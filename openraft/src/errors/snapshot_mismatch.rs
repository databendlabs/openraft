/// **REMOVED**: Use `openraft_legacy::network_v1::SnapshotMismatch` instead.
///
/// The v1 chunk-based `SnapshotMismatch` has been moved to the `openraft-legacy` crate.
///
/// # Migration
///
/// Add to `Cargo.toml`:
/// ```toml
/// [dependencies]
/// openraft-legacy = "0.10"
/// ```
///
/// Update imports:
/// ```ignore
/// use openraft_legacy::network_v1::SnapshotMismatch;
/// ```
#[deprecated(
    since = "0.10.0",
    note = "SnapshotMismatch has been moved to the `openraft-legacy` crate. \
            Add `openraft-legacy` to your dependencies and use \
            `openraft_legacy::network_v1::SnapshotMismatch` instead."
)]
pub struct SnapshotMismatch {}
