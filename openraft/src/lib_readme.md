<!-- This page is rendered by docs.rs -->

<div align="center">
    <picture>
        <source media="(prefers-color-scheme: dark)" srcset="https://raw.githubusercontent.com/databendlabs/openraft/main/assets/logo/openraft-mark-dark.svg">
        <img src="https://raw.githubusercontent.com/databendlabs/openraft/main/assets/logo/openraft-mark.svg" alt="OpenRaft" width="140" height="140">
    </picture>
    <h1>Openraft</h1>
</div>

## API status

**Openraft API is currently unstable**.
Incompatibilities may arise in upgrades prior to `1.0.0`.
Refer to our [Change-Log](https://github.com/databendlabs/openraft/blob/main/change-log.md) for details.
[Upgrade Guides](crate::docs::upgrade_guide) explains how to upgrade.

Each commit message begins with a keyword indicating the type of change:

- `data-change:` changes on-disk data types and may require a manual upgrade.
- `change:` introduces incompatible changes.
- `feat:` adds compatible, non-breaking features.
- `fix:` contains only bug fixes.

## Feature flags

Openraft supports several feature flags to customize functionality:

**Default features**: `tokio-rt`, `clap`

**Runtime**:
- `tokio-rt` - Enable Tokio async runtime support (default)
- `single-threaded` - Disallow sharing Raft instance across threads

**Configuration**:
- `clap` - Build a [`Config`](crate::Config) from command-line arguments with
  `Config::build` (default). Without it, construct `Config` in code, such as
  with `Config::default()`.

**Serialization**:
- `serde` - Add `serde::Serialize` and `serde::Deserialize` bounds to data types

**Error handling**:
- `bt` - Enable error backtraces (requires nightly Rust)

**Development**:
- `bench` - Expose crate internals to the Criterion benchmarks in `openraft/benches/`,
  and enable `tokio-rt`. Run them with `cargo bench --features bench -p openraft`.

**Compatibility**:
- `compat` - Provide basic compatible types for upgrades
- `type-alias` - Export the `openraft::type_config::alias` type shortcuts as
  `openraft::alias` (unstable)

[Feature flags](crate::docs::feature_flags) describes every flag, including the
ones not listed here.

