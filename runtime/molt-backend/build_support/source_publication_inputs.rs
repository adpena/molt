//! Inputs of the backend's source publication fingerprint.
//!
//! Stored per-module tables are keyed by the fingerprint, so it must cover
//! every file that decides them and nothing else:
//!
//! - discovery's manifest and Rust sources, including inline tests;
//! - the backend projections that publish the syntax, owner and body records;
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
    "runtime/molt-python-identity/Cargo.toml",
    "runtime/molt-codegen-abi/src/code_location.rs",
    "runtime/molt-codegen-abi/src/exception_kinds_generated.rs",
    "runtime/molt-codegen-abi/src/exception_layout.rs",
    "runtime/molt-codegen-abi/src/lib.rs",
    "runtime/molt-codegen-abi/src/method_site.rs",
    "runtime/molt-codegen-abi/src/object_lifecycle.rs",
    "runtime/molt-codegen-abi/src/task_site.rs",
    "runtime/molt-ir/src/addressed_program.rs",
    "runtime/molt-ir/src/call_argument_form.rs",
    "runtime/molt-ir/src/call_binding.rs",
    "runtime/molt-ir/src/code_slots.rs",
    "runtime/molt-ir/src/compiled_declaration_generated.rs",
    "runtime/molt-ir/src/content_digest.rs",
    "runtime/molt-ir/src/deterministic_hash.rs",
    "runtime/molt-ir/src/frame_entry.rs",
    "runtime/molt-ir/src/ir.rs",
    "runtime/molt-ir/src/ir/op_fields_generated.rs",
    "runtime/molt-ir/src/lib.rs",
    "runtime/molt-ir/src/literal_payload.rs",
    "runtime/molt-ir/src/runtime_fn_generated.rs",
    "runtime/molt-ir/src/tir/lowering_model.rs",
    "runtime/molt-ir/src/tir/numeric_facts.rs",
    "runtime/molt-ir/src/tir/op_kinds_generated.rs",
];

/// The directories whose files ``producer_inputs`` enumerates, each with
/// the extension it selects. A build script watches each directory too:
/// watching only the files present would miss a file added later.
pub fn enumerated_directories(backend: &Path) -> io::Result<[(PathBuf, &'static str); 7]> {
    let names = workspace_root(backend)?.join("vendor/rust/ruff_unicode_names2");
    Ok([
        (backend.with_file_name("molt-discovery").join("src"), "rs"),
        (backend.join("src/backend_process/owner_scans"), "rs"),
        (backend.join("src/source_bodies"), "rs"),
        (
            backend.with_file_name("molt-python-identity").join("src"),
            "rs",
        ),
        (
            backend
                .with_file_name("molt-ir")
                .join("src/tir/lowering_model"),
            "rs",
        ),
        (names.join("src"), "rs"),
        (names.join("data"), "txt"),
    ])
}

/// Required source files in the order used by the publication digest.
pub fn producer_inputs(backend: &Path) -> io::Result<Vec<PathBuf>> {
    let workspace = workspace_root(backend)?;
    let directories = enumerated_directories(backend)?;
    let [_, _, _, _, _, names_src, names_data] = &directories;
    let discovery = backend.with_file_name("molt-discovery");
    let mut inputs = vec![
        discovery.join("Cargo.toml"),
        backend.join("build.rs"),
        backend.join("build_support/source_publication_inputs.rs"),
    ];
    // These projections choose which Rust facts become public scan records.
    let carrier = backend.join("src/backend_process");
    inputs.push(carrier.join("protocol/schema_generated.rs"));
    inputs.push(carrier.join("syntax_facts.rs"));
    inputs.push(carrier.join("stdlib_members_generated.rs"));
    for (tree, ext) in &directories[..5] {
        files_with_extension(tree, ext, &mut inputs)?;
    }
    inputs.extend(SOURCE_BODY_INPUTS.iter().map(|path| workspace.join(path)));
    let unicode = workspace.join("runtime/molt-obj-model/src");
    inputs.push(unicode.join("unicode.rs"));
    inputs.push(unicode.join("unicode_generated.rs"));
    let names = workspace.join("vendor/rust/ruff_unicode_names2");
    inputs.push(names.join("Cargo.toml"));
    inputs.push(names.join("build.rs"));
    files_with_extension(&names_src.0, names_src.1, &mut inputs)?;
    files_with_extension(&names_data.0, names_data.1, &mut inputs)?;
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

    fn covered(backend: &Path) -> (Vec<PathBuf>, Vec<u8>) {
        let inputs = producer_inputs(backend).expect("inputs");
        let mut bytes = Vec::new();
        let workspace = workspace_root(backend).expect("workspace");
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
        let discovery = workspace.join("runtime/molt-discovery");
        let backend = workspace.join("runtime/molt-backend");
        let unicode = workspace.join("runtime/molt-obj-model/src");
        let names = workspace.join("vendor/rust/ruff_unicode_names2");
        write(&discovery.join("Cargo.toml"), "[package]\n");
        write(&backend.join("build.rs"), "fn main() {}\n");
        write(
            &backend.join("build_support/source_publication_inputs.rs"),
            "\n",
        );
        write(&discovery.join("src/lib.rs"), "pub mod facts;\n");
        write(&discovery.join("src/facts/mod.rs"), "\n");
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
        write(&carrier.join("stdlib_members_generated.rs"), "\n");
        write(&carrier.join("owner_scans/mod.rs"), "\n");
        let nested = backend.join("src/source_bodies/suite/cleanup.rs");
        write(&nested, "fn enter() {}");
        let identity = workspace.join("runtime/molt-python-identity/src/lib.rs");
        let model = workspace.join("runtime/molt-ir/src/tir/lowering_model/regions.rs");
        write(&identity, "\n");
        write(&model, "\n");
        for input in SOURCE_BODY_INPUTS {
            write(&workspace.join(input), "\n");
        }
        let (clean_inputs, clean_bytes) = covered(&backend);
        assert_eq!(
            clean_inputs,
            vec![
                discovery.join("Cargo.toml"),
                backend.join("build.rs"),
                backend.join("build_support/source_publication_inputs.rs"),
                protocol.clone(),
                carrier.join("syntax_facts.rs"),
                carrier.join("stdlib_members_generated.rs"),
                discovery.join("src/facts/mod.rs"),
                discovery.join("src/lib.rs"),
                carrier.join("owner_scans/mod.rs"),
                nested.clone(),
                identity,
                model,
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
        write(&discovery.join("src/.molt-artifact-publication.lock"), "");
        write(&discovery.join("src/facts/notes.txt"), "scratch");
        write(&names.join("data/.molt-artifact-publication.lock"), "");
        write(&backend.join("src/main.rs"), "fn main() {}\n");
        let (stray_inputs, stray_bytes) = covered(&backend);
        assert_eq!(stray_inputs, clean_inputs);
        assert_eq!(stray_bytes, clean_bytes);

        // An edit to a nested body emitter alone must retire stored IR.
        write(&nested, "fn exit() {}");
        let (_, emitter_edit) = covered(&backend);
        assert_ne!(emitter_edit, clean_bytes);
        write(
            &discovery.join("src/facts/mod.rs"),
            "pub const X: u8 = 1;\n",
        );
        let (_, source_edit) = covered(&backend);
        assert_ne!(source_edit, emitter_edit);
        write(
            &names.join("data/UnicodeData.txt"),
            "0042;LATIN CAPITAL LETTER B\n",
        );
        let (_, admission_edit) = covered(&backend);
        assert_ne!(admission_edit, source_edit);
        write(&protocol, "pub struct OwnerScanAnswer { field: bool }\n");
        assert_ne!(covered(&backend).1, admission_edit);
        fs::remove_dir_all(&workspace).expect("cleanup");
    }

    #[test]
    fn backend_fingerprints_the_sources_of_its_publications() {
        let backend = Path::new(env!("CARGO_MANIFEST_DIR"));
        let (inputs, _) = covered(backend);
        let workspace = workspace_root(backend).expect("workspace");
        assert!(inputs.contains(&workspace.join("runtime/molt-discovery/src/lib.rs")));
        assert!(inputs.contains(&backend.join("src/backend_process/syntax_facts.rs")));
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
