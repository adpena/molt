//! Derive backend capability predicates and source publication identity.

#![expect(
    clippy::disallowed_methods,
    reason = "Cargo hands a build script its target and features through the environment"
)]

use std::path::PathBuf;

use sha2::{Digest, Sha256};

#[path = "build_support/source_publication_inputs.rs"]
mod source_publication_inputs;

const _: Option<&str> = option_env!("MOLT_CARGO_INPUT_MOLT_BACKEND");

fn main() {
    println!("cargo:rerun-if-env-changed=MOLT_CARGO_INPUT_MOLT_BACKEND");
    let root = PathBuf::from(std::env::var_os("CARGO_MANIFEST_DIR").expect("Cargo manifest"));
    let inputs = source_publication_inputs::producer_inputs(&root)
        .expect("source publication inputs are readable");
    // Build scripts can be shared across checkouts. Derive paths at execution.
    println!("cargo:rerun-if-env-changed=CARGO_MANIFEST_DIR");
    for path in &inputs {
        println!("cargo:rerun-if-changed={}", path.display());
    }
    for (directory, _) in source_publication_inputs::enumerated_directories(&root)
        .expect("source publication inputs are readable")
    {
        println!("cargo:rerun-if-changed={}", directory.display());
    }
    let mut hasher = Sha256::new();
    source_publication_inputs::feed_producer_inputs(
        source_publication_inputs::workspace_root(&root).expect("workspace root"),
        &inputs,
        &mut |bytes| hasher.update(bytes),
    )
    .expect("source publication inputs are readable");
    let digest: String = hasher
        .finalize()
        .iter()
        .map(|byte| format!("{byte:02x}"))
        .collect();
    println!("cargo:rustc-env=MOLT_DISCOVERY_PRODUCER={digest}");

    // The compile daemon serves native and WASM jobs over a Unix domain
    // socket. Emit `molt_backend_daemon` only for a Unix target with a backend
    // the daemon can run; other builds refuse `--daemon` when they parse it.
    println!("cargo:rustc-check-cfg=cfg(molt_backend_daemon)");
    let unix = std::env::var("CARGO_CFG_TARGET_FAMILY")
        .is_ok_and(|families| families.split(',').any(|family| family == "unix"));
    let daemon_backend = std::env::var_os("CARGO_FEATURE_NATIVE_BACKEND").is_some();
    if unix && daemon_backend {
        println!("cargo:rustc-cfg=molt_backend_daemon");
    }
}
