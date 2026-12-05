//! Build-record schema and retained compiler-input admission.

#[cfg(unix)]
pub mod native_run;
#[cfg(unix)]
pub mod publication;
#[cfg(unix)]
pub mod reader;
#[cfg(unix)]
mod realpath;
pub mod schema_generated;

#[cfg(all(test, unix))]
mod cargo_test_artifacts {
    include!(concat!(
        env!("CARGO_MANIFEST_DIR"),
        "/../test_support/cargo_test_artifact_directory.rs"
    ));
}
