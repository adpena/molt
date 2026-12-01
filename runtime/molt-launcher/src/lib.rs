//! The native `molt` launcher: launch layouts, the request key, the record
//! location and the one build-record check (HF-250, design invariants I1-I9).
//!
//! The check, its key and its record location are POSIX in this slice; on
//! Windows the launcher execs Python with no handoff, so nothing is recorded
//! or read there until the Windows stat and realpath ports land.

#[cfg(unix)]
mod key;
pub mod launch;
#[cfg(unix)]
mod publication;
#[cfg(unix)]
mod realpath;
#[cfg(unix)]
pub mod record;
#[cfg(unix)]
pub mod root;
pub mod schema_generated;
#[cfg(unix)]
mod selection_generated;

#[cfg(all(test, unix))]
mod cargo_test_artifacts {
    include!(concat!(
        env!("CARGO_MANIFEST_DIR"),
        "/../test_support/cargo_test_artifact_directory.rs"
    ));
}
