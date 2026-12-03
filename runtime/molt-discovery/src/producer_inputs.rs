//! The inputs of the producer fingerprint, shared by `build.rs` and the tests.
//!
//! Stored per-module tables are keyed by the fingerprint, so it must cover
//! every file that decides them and nothing else:
//!
//! - this crate's `Cargo.toml` (the Ruff pin), `build.rs` and every `.rs`
//!   file under `src/` (inline test modules included: a test edit costs one
//!   cold store, which is cheaper than a second list of files to trust);
//! - the admission inputs outside the crate: each minor's Unicode database in
//!   `molt-obj-model` and the vendored, repaired `ruff_unicode_names2` that the
//!   workspace `[patch]` selects.
//!
//! Tools leave other files beside these (the generator's
//! `.molt-artifact-publication.lock` next to `catalog_generated.rs`). A
//! fingerprint that read them would change without a source change, and Cargo
//! would report them as build inputs the backend identity does not cover, so
//! publication would refuse every build that asks for syntax facts.

use std::ffi::OsStr;
use std::fs;
use std::io;
use std::path::{Path, PathBuf};

const SOURCE_BODY_INPUTS: &[&str] = &[
    "runtime/molt-backend/src/source_bodies.rs",
    "runtime/molt-backend/src/source_bodies/module_initializer.rs",
    "runtime/molt-backend/src/source_bodies/module_initializer/declaration.rs",
    "runtime/molt-backend/src/source_bodies/module_initializer/imports.rs",
    "runtime/molt-backend/src/source_bodies/publication.rs",
    "runtime/molt-ir/src/call_binding.rs",
    "runtime/molt-ir/src/compiled_declaration_generated.rs",
    "runtime/molt-ir/src/frame_entry.rs",
    "runtime/molt-ir/src/ir.rs",
    "runtime/molt-ir/src/lib.rs",
    "runtime/molt-ir/src/tir/numeric_facts.rs",
    "runtime/molt-ir/src/tir/op_kinds_generated.rs",
];

/// The files that decide stored tables, in a fixed order: the crate's own
/// inputs, then the admission inputs. `crate_root` is this crate's manifest
/// directory, two levels below the workspace root.
pub fn producer_inputs(crate_root: &Path) -> io::Result<Vec<PathBuf>> {
    let workspace = workspace_root(crate_root)?;
    let mut inputs = vec![crate_root.join("Cargo.toml"), crate_root.join("build.rs")];
    files_with_extension(&crate_root.join("src"), "rs", &mut inputs)?;
    // These projections choose which Rust facts become public scan records.
    let carrier = workspace.join("runtime/molt-backend/src/backend_process");
    inputs.push(carrier.join("protocol/schema_generated.rs"));
    inputs.push(carrier.join("syntax_facts.rs"));
    files_with_extension(&carrier.join("owner_scans"), "rs", &mut inputs)?;
    inputs.extend(SOURCE_BODY_INPUTS.iter().map(|path| workspace.join(path)));
    let unicode = workspace.join("runtime/molt-obj-model/src");
    inputs.push(unicode.join("unicode.rs"));
    inputs.push(unicode.join("unicode_generated.rs"));
    let names = workspace.join("vendor/rust/ruff_unicode_names2");
    inputs.push(names.join("Cargo.toml"));
    inputs.push(names.join("build.rs"));
    files_with_extension(&names.join("src"), "rs", &mut inputs)?;
    files_with_extension(&names.join("data"), "txt", &mut inputs)?;
    Ok(inputs)
}

/// The workspace root: the fingerprint names inputs relative to it.
pub fn workspace_root(crate_root: &Path) -> io::Result<&Path> {
    crate_root
        .parent()
        .and_then(Path::parent)
        .ok_or_else(|| io::Error::other("the crate lies two levels below the workspace"))
}

fn files_with_extension(dir: &Path, extension: &str, out: &mut Vec<PathBuf>) -> io::Result<()> {
    let mut entries = fs::read_dir(dir)?
        .map(|entry| entry.map(|entry| entry.path()))
        .collect::<io::Result<Vec<PathBuf>>>()?;
    entries.sort();
    for path in entries {
        if path.is_dir() {
            files_with_extension(&path, extension, out)?;
        } else if path.extension() == Some(OsStr::new(extension)) {
            out.push(path);
        }
    }
    Ok(())
}

/// Feed the bytes the fingerprint covers to `feed`: for each input, its
/// workspace-relative path with `/` separators, a NUL byte, its length (u64,
/// little endian) and its contents.
pub fn feed_producer_inputs(
    workspace: &Path,
    inputs: &[PathBuf],
    feed: &mut dyn FnMut(&[u8]),
) -> io::Result<()> {
    for path in inputs {
        let relative = path
            .strip_prefix(workspace)
            .map_err(|_| io::Error::other("a producer input lies outside the workspace"))?;
        let spelled = relative
            .components()
            .map(|component| component.as_os_str().to_string_lossy())
            .collect::<Vec<_>>()
            .join("/");
        feed(spelled.as_bytes());
        feed(&[0]);
        let bytes = fs::read(path)?;
        feed(&(bytes.len() as u64).to_le_bytes());
        feed(&bytes);
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::{SOURCE_BODY_INPUTS, feed_producer_inputs, producer_inputs, workspace_root};
    use std::fs;
    use std::path::{Path, PathBuf};

    fn covered(crate_root: &Path) -> (Vec<PathBuf>, Vec<u8>) {
        let inputs = producer_inputs(crate_root).expect("inputs");
        let mut bytes = Vec::new();
        let workspace = workspace_root(crate_root).expect("workspace");
        feed_producer_inputs(workspace, &inputs, &mut |chunk| {
            bytes.extend_from_slice(chunk)
        })
        .expect("feed");
        (inputs, bytes)
    }

    fn write(path: &Path, text: &str) {
        fs::create_dir_all(path.parent().expect("parent")).expect("dirs");
        fs::write(path, text).expect("write");
    }

    #[test]
    fn stray_files_do_not_enter_the_fingerprint() {
        let workspace = std::env::temp_dir().join(format!(
            "molt-discovery-producer-inputs-{}",
            std::process::id()
        ));
        let _ = fs::remove_dir_all(&workspace);
        let crate_root = workspace.join("runtime/molt-discovery");
        let unicode = workspace.join("runtime/molt-obj-model/src");
        let names = workspace.join("vendor/rust/ruff_unicode_names2");
        write(&crate_root.join("Cargo.toml"), "[package]\n");
        write(&crate_root.join("build.rs"), "fn main() {}\n");
        write(&crate_root.join("src/lib.rs"), "pub mod facts;\n");
        write(&crate_root.join("src/facts/mod.rs"), "\n");
        write(&unicode.join("unicode.rs"), "\n");
        write(&unicode.join("unicode_generated.rs"), "\n");
        write(&unicode.join("lib.rs"), "\n");
        write(&names.join("Cargo.toml"), "[package]\n");
        write(&names.join("build.rs"), "fn main() {}\n");
        write(&names.join("src/lib.rs"), "\n");
        write(
            &names.join("data/UnicodeData.txt"),
            "0041;LATIN CAPITAL LETTER A\n",
        );
        let carrier = workspace.join("runtime/molt-backend/src/backend_process");
        let protocol = carrier.join("protocol/schema_generated.rs");
        write(&protocol, "pub struct OwnerScanAnswer {}\n");
        write(&carrier.join("syntax_facts.rs"), "\n");
        write(&carrier.join("owner_scans/mod.rs"), "\n");
        for input in SOURCE_BODY_INPUTS {
            write(&workspace.join(input), "\n");
        }
        let (clean_inputs, clean_bytes) = covered(&crate_root);
        assert_eq!(
            clean_inputs,
            vec![
                crate_root.join("Cargo.toml"),
                crate_root.join("build.rs"),
                crate_root.join("src/facts/mod.rs"),
                crate_root.join("src/lib.rs"),
                protocol,
                carrier.join("syntax_facts.rs"),
                carrier.join("owner_scans/mod.rs"),
            ]
            .into_iter()
            .chain(SOURCE_BODY_INPUTS.iter().map(|path| workspace.join(path)))
            .chain([
                unicode.join("unicode.rs"),
                unicode.join("unicode_generated.rs"),
                names.join("Cargo.toml"),
                names.join("build.rs"),
                names.join("src/lib.rs"),
                names.join("data/UnicodeData.txt"),
            ])
            .collect::<Vec<_>>()
        );

        // What tools leave behind: the generator's publication lock and other
        // files that decide nothing, beside the sources and in subdirectories.
        write(&crate_root.join("src/.molt-artifact-publication.lock"), "");
        write(&crate_root.join("src/facts/notes.txt"), "scratch");
        write(&names.join("data/.molt-artifact-publication.lock"), "");
        let (stray_inputs, stray_bytes) = covered(&crate_root);
        assert_eq!(stray_inputs, clean_inputs);
        assert_eq!(stray_bytes, clean_bytes);

        // An edit to a crate source or to an admission input changes it.
        write(
            &crate_root.join("src/facts/mod.rs"),
            "pub const X: u8 = 1;\n",
        );
        let (_, source_edit) = covered(&crate_root);
        assert_ne!(source_edit, clean_bytes);
        write(
            &names.join("data/UnicodeData.txt"),
            "0042;LATIN CAPITAL LETTER B\n",
        );
        assert_ne!(covered(&crate_root).1, source_edit);
        fs::remove_dir_all(&workspace).expect("cleanup");
    }

    #[test]
    fn this_crate_fingerprints_its_sources_and_admission_inputs() {
        let crate_root = Path::new(env!("CARGO_MANIFEST_DIR"));
        let (inputs, _) = covered(crate_root);
        assert!(inputs.contains(&crate_root.join("src/lib.rs")));
        assert!(inputs.contains(&crate_root.join("src/producer_inputs.rs")));
        let workspace = workspace_root(crate_root).expect("workspace");
        assert!(
            inputs.contains(&workspace.join("runtime/molt-obj-model/src/unicode_generated.rs"))
        );
        assert!(
            inputs
                .contains(&workspace.join("vendor/rust/ruff_unicode_names2/data/UnicodeData.txt"))
        );
        assert!(inputs.iter().all(|path| {
            let name = path
                .file_name()
                .and_then(|name| name.to_str())
                .unwrap_or("");
            !name.starts_with('.')
        }));
    }
}
