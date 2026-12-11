// Shared placement for artifacts produced by Rust tests. The creator owns the
// lifetime: the guard removes its `<pid>-<seq>` directory when a passing test
// drops it, and keeps it when the test panics, for diagnosis. A declared
// reader takes a directory with `hand_over` and removes it after capture
// (runtime descendant streams: tools/runtime_descendant_receipts.py). Kept
// failures and crashed runs remain until the Cargo target collector
// (src/molt/artifact_index.py) finds their pid dead.

use std::io;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};

pub struct CargoTestArtifacts {
    path: PathBuf,
    handed_over: bool,
}

impl CargoTestArtifacts {
    pub fn new(label: &str) -> io::Result<Self> {
        if label.is_empty()
            || !label
                .bytes()
                .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'_' | b'-'))
        {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "artifact label must be a nonempty portable path component",
            ));
        }
        // Cargo resolved the invocation's target into this actual test image.
        // Reinterpreting inherited CARGO_TARGET_DIR here would use the package
        // test cwd, not Cargo's invocation cwd, and duplicate that authority.
        // In supervised execution, the existing supervisor independently owns
        // admission under the captured absolute, exclusive Cargo target.
        let executable = std::env::current_exe()?.canonicalize()?;
        let parent = executable.parent().ok_or_else(|| {
            io::Error::new(
                io::ErrorKind::InvalidInput,
                "test executable has no output parent",
            )
        })?;
        let root = parent.join("molt-test-artifacts");
        std::fs::create_dir_all(&root)?;
        let metadata = std::fs::symlink_metadata(&root)?;
        let redirected = metadata.file_type().is_symlink();
        #[cfg(windows)]
        let redirected = redirected || {
            use std::os::windows::fs::MetadataExt;
            // Junctions and other reparse points are redirections too.
            const FILE_ATTRIBUTE_REPARSE_POINT: u32 = 0x400;
            metadata.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT != 0
        };
        if redirected || !metadata.is_dir() {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "Cargo test artifact root must be a real directory, not a redirect",
            ));
        }
        let root = root.canonicalize()?;
        if root.parent() != Some(parent) {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "Cargo test artifact root escaped its test image's output parent",
            ));
        }
        static NEXT: AtomicU64 = AtomicU64::new(0);
        loop {
            let sequence = NEXT
                .try_update(Ordering::Relaxed, Ordering::Relaxed, |value| {
                    value.checked_add(1)
                })
                .map_err(|_| io::Error::other("Cargo test artifact sequence exhausted"))?;
            // Descriptive labels are retained as metadata, not directory names.
            // rustc appends crate/codegen-unit suffixes to its intermediate
            // objects, and relative linker arguments still consume the full
            // Windows path budget. Keep every caller's owner identity compact
            // without moving outputs outside the Cargo image's custody.
            let path = root.join(format!("{:x}-{sequence:x}", std::process::id()));
            match std::fs::create_dir(&path) {
                Ok(()) => {
                    std::fs::write(path.join("artifact-label.txt"), label)?;
                    return Ok(Self {
                        path,
                        handed_over: false,
                    });
                }
                // Another module or preserved prior run owns this name.
                // Exclusive creation never reuses or erases its contents.
                Err(error) if error.kind() == io::ErrorKind::AlreadyExists => continue,
                Err(error) => return Err(error),
            }
        }
    }

    pub fn path(&self) -> &Path {
        &self.path
    }

    /// Leave the directory to a declared reader, which removes it after capture.
    /// Most including crates have no reader, so they never call it.
    #[allow(dead_code)]
    pub fn hand_over(mut self) -> PathBuf {
        self.handed_over = true;
        self.path.clone()
    }
}

impl Drop for CargoTestArtifacts {
    fn drop(&mut self) {
        // A failure that cannot remove the directory leaves it to the collector.
        if !self.handed_over && !std::thread::panicking() {
            let _ = std::fs::remove_dir_all(&self.path);
        }
    }
}
