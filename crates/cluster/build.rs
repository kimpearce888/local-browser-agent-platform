//! Build script: generate the tonic service code from
//! `proto/cluster.proto`. protoc comes from `protoc-bin-vendored` so the
//! build is identical in the dev sandbox and CI — no system protobuf
//! dependency (ADR-042 §1).

fn main() -> Result<(), Box<dyn std::error::Error>> {
    let protoc = protoc_bin_vendored::protoc_bin_path()?;
    // SAFETY: build scripts are single-threaded here; the env var is
    // the documented way to point prost-build at a protoc binary.
    unsafe {
        std::env::set_var("PROTOC", protoc);
    }
    tonic_prost_build::compile_protos("proto/cluster.proto")?;
    Ok(())
}
