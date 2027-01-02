//! Build-record schema, its check and its Rust writer.
#![cfg_attr(test, allow(clippy::disallowed_methods))]

/// The compiler cannot reuse this crate from a build of another source tree.
const _: Option<&str> = option_env!("MOLT_CARGO_INPUT_MOLT_BUILD_RECORD");

/// The variable that names where a nested build puts the proof of its hit. It is
/// for that build only: no step that the build starts takes it.
pub const PUBLICATION_VARIABLE: &str = "MOLT_BUILD_RECORD_PUBLICATION";

mod environment_generated;
pub mod native_run;
#[cfg(unix)]
pub mod publication;
#[cfg(unix)]
pub mod reader;
#[cfg(unix)]
mod realpath;
pub mod report;
pub mod request;
pub mod schema_generated;
pub mod writer;

#[cfg(all(test, unix))]
mod cargo_test_artifacts {
    include!(concat!(
        env!("CARGO_MANIFEST_DIR"),
        "/../test_support/cargo_test_artifact_directory.rs"
    ));
}
