//! Build-record schema, its check and its Rust writer.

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
