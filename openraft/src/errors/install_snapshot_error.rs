/// **REMOVED**: Use `openraft_legacy::network_v1::InstallSnapshotError` instead.
///
/// The v1 chunk-based `InstallSnapshotError` has been moved to the `openraft-legacy` crate.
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
/// use openraft_legacy::network_v1::InstallSnapshotError;
/// ```
#[deprecated(
    since = "0.10.0",
    note = "InstallSnapshotError has been moved to the `openraft-legacy` crate. \
            Add `openraft-legacy` to your dependencies and use \
            `openraft_legacy::network_v1::InstallSnapshotError` instead."
)]
pub enum InstallSnapshotError {}
