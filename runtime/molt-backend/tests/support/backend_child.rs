// Start a backend child whose environment the test owns.

use std::ffi::OsStr;
use std::path::Path;
use std::process::Command;

/// The backend executable Cargo built for this test target.
pub(crate) fn backend_executable() -> &'static Path {
    Path::new(env!("CARGO_BIN_EXE_molt-backend"))
}

/// `program` (a backend executable) without the selectors that move where a
/// child publishes shared products. With `MOLT_RUN_WORKSPACE` set and the
/// archive's cache root inside it, the backend keeps native objects under
/// `MOLT_CACHE` (83dd51653a). A gate sets both, and on a host whose Cargo
/// target lies inside the run workspace an inherited pair sends the test's
/// products to the gate's cache. A test that means either sets it itself.
pub(crate) fn backend_command(program: impl AsRef<OsStr>) -> Command {
    let mut command = Command::new(program);
    command
        .env_remove("MOLT_RUN_WORKSPACE")
        .env_remove("MOLT_CACHE");
    command
}
