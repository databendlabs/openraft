fn main() -> Result<(), Box<dyn std::error::Error>> {
    // The generated bindings depend only on the schemas under `proto`.
    println!("cargo:rerun-if-changed=proto");

    let mut config = prost_build::Config::new();
    // Use the vendored protoc binary so builds need no system protoc install.
    config.protoc_executable(protoc_bin_vendored::protoc_bin_path()?);
    config.protoc_arg("--experimental_allow_proto3_optional");
    let proto_files = ["proto/raft.proto", "proto/app_types.proto", "proto/app.proto"];
    tonic_prost_build::configure()
        .btree_map(".")
        .type_attribute("openraftpb.NodeIdSet", "#[derive(Eq)]")
        .type_attribute("openraftpb.Membership", "#[derive(Eq)]")
        .type_attribute("openraftpb.Entry", "#[derive(Eq)]")
        .compile_with_config(config, &proto_files, &["proto"])?;
    Ok(())
}
