//! Writes the serialized bytes of persisted Openraft types, as released crates write them, into
//! `tests/golden/<version>/`, one JSON and one bincode file for each value.
//! `tests/tests/snapshot_streaming/t10_golden_bytes.rs` decodes them with the current crate.
//!
//! Run it once for each release, after adding a dependency on the released crate and a module
//! that builds the same values with its API:
//!
//! ```sh
//! cargo run --manifest-path tests/golden/gen/Cargo.toml
//! ```

mod v0_10_2;
mod v0_9_26;

use std::fs;
use std::path::Path;

use serde::Serialize;

/// Writes `value` into `dir` as `<name>.json`, pretty-printed, and as `<name>.bincode`.
fn write<T>(dir: &Path, name: &str, value: &T)
where T: Serialize {
    fs::create_dir_all(dir).expect("create the golden directory");

    let mut json = serde_json::to_vec_pretty(value).expect("serialize to JSON");
    json.push(b'\n');
    fs::write(dir.join(format!("{name}.json")), json).expect("write the JSON file");

    let bincode = bincode::serialize(value).expect("serialize to bincode");
    fs::write(dir.join(format!("{name}.bincode")), bincode).expect("write the bincode file");
}

fn main() {
    let golden = Path::new(env!("CARGO_MANIFEST_DIR")).join("..");
    v0_9_26::write_all(&golden.join("v0.9.26"));
    v0_10_2::write_all(&golden.join("v0.10.2"));
}
