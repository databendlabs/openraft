# Golden bytes

`<version>/` holds the JSON and bincode encodings of persisted types, as the released crate of
that version writes them. `tests/tests/snapshot_streaming/t10_golden_bytes.rs` decodes them with
the current crate, and checks that it writes the same bytes.

To add a release, in `gen/`:

1. Depend on the released crate, as
   `openraft-vX-Y-Z = { package = "openraft", version = "=X.Y.Z", features = ["serde"] }`.
2. Add a module that builds the same values with its API, and call it from `main()`.
3. Run `cargo run --manifest-path tests/golden/gen/Cargo.toml`, and commit the new directory.
4. Add a test for the new directory to `t10_golden_bytes.rs`.
