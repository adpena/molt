//! Embed the producer fingerprint: the digest of this crate's own sources.
//!
//! Stored per-module tables are keyed by it, so a change to any source that
//! computes them (or to the Ruff pin in `Cargo.toml`) misses every record.

use std::fs;
use std::path::{Path, PathBuf};

use sha2::{Digest, Sha256};

fn files(dir: &Path, out: &mut Vec<PathBuf>) {
    let mut entries: Vec<PathBuf> = fs::read_dir(dir)
        .expect("crate source directory is readable")
        .map(|entry| entry.expect("directory entry").path())
        .collect();
    entries.sort();
    for path in entries {
        if path.is_dir() {
            files(&path, out);
        } else {
            out.push(path);
        }
    }
}

fn main() {
    let root = PathBuf::from(env!("CARGO_MANIFEST_DIR"));
    let mut inputs = vec![root.join("Cargo.toml"), root.join("build.rs")];
    files(&root.join("src"), &mut inputs);
    let mut hasher = Sha256::new();
    for path in &inputs {
        println!("cargo:rerun-if-changed={}", path.display());
        let relative = path.strip_prefix(&root).expect("inputs live in the crate");
        hasher.update(relative.to_string_lossy().as_bytes());
        hasher.update([0]);
        let bytes = fs::read(path).expect("crate source is readable");
        hasher.update((bytes.len() as u64).to_le_bytes());
        hasher.update(&bytes);
    }
    println!("cargo:rerun-if-changed={}", root.join("src").display());
    let digest: String = hasher
        .finalize()
        .iter()
        .map(|byte| format!("{byte:02x}"))
        .collect();
    println!("cargo:rustc-env=MOLT_DISCOVERY_PRODUCER={digest}");
}
