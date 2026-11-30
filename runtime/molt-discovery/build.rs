//! Embed the producer fingerprint: the digest of every file that decides the
//! stored per-module tables.
//!
//! `src/producer_inputs.rs` names those files: this crate's `Cargo.toml`
//! (the Ruff pin), `build.rs` and `src/**/*.rs`, plus the admission inputs
//! outside the crate. Other files tools leave beside them neither change the
//! fingerprint nor become build inputs.

use std::path::PathBuf;

use sha2::{Digest, Sha256};

#[path = "src/producer_inputs.rs"]
mod producer_inputs;

fn main() {
    // Read when the script runs, not compiled in: Cargo hashes a path
    // package's units relative to its workspace, so two checkouts sharing one
    // target directory share this compiled script (HF-999).
    let root = PathBuf::from(
        std::env::var_os("CARGO_MANIFEST_DIR").expect("Cargo sets CARGO_MANIFEST_DIR"),
    );
    // The fingerprint reads the inputs below this directory.
    println!("cargo:rerun-if-env-changed=CARGO_MANIFEST_DIR");
    let inputs = producer_inputs::producer_inputs(&root).expect("producer inputs are readable");
    for path in &inputs {
        println!("cargo:rerun-if-changed={}", path.display());
    }
    // A new source file changes the directory, so the fingerprint is redone.
    println!("cargo:rerun-if-changed={}", root.join("src").display());
    let workspace = producer_inputs::workspace_root(&root).expect("workspace root");
    let mut hasher = Sha256::new();
    producer_inputs::feed_producer_inputs(workspace, &inputs, &mut |bytes| hasher.update(bytes))
        .expect("producer inputs are readable");
    let digest: String = hasher
        .finalize()
        .iter()
        .map(|byte| format!("{byte:02x}"))
        .collect();
    println!("cargo:rustc-env=MOLT_DISCOVERY_PRODUCER={digest}");
}
