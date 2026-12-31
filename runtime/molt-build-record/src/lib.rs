//! Build-record schema, its check and its Rust writer.

/// The variable that names where a nested build puts the proof of its hit. It is
/// for that build only: no step that the build starts takes it.
pub const PUBLICATION_VARIABLE: &str = "MOLT_BUILD_RECORD_PUBLICATION";

pub mod native_run;
#[cfg(unix)]
pub mod publication;
#[cfg(unix)]
pub mod reader;
#[cfg(unix)]
mod realpath;
pub mod report;
pub mod schema_generated;
pub mod writer;

#[cfg(all(test, unix))]
mod cargo_test_artifacts {
    include!(concat!(
        env!("CARGO_MANIFEST_DIR"),
        "/../test_support/cargo_test_artifact_directory.rs"
    ));
}
