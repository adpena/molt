//! Same-directory atomic artifact publication shared by Molt's Rust producers.
//!
//! A publication stages a private temporary file beside its destination and
//! renames it into place, so readers see the old or the new file, never a torn
//! one. It issues no durability barrier. Every Rust producer writes a compiler
//! intermediate or a reconstructible cache entry: the CLI stages backend output
//! to its final path under `molt.file_publication.PublicationDurability.DURABLE`,
//! and the system linker writes native binaries. Cache readers verify what they
//! serve. This is the `RECONSTRUCTIBLE` policy of the Python producers and
//! CPython's bytecode cache (`importlib._bootstrap_external._write_atomic`). On
//! Apple platforms `File::sync_all` is `F_FULLFSYNC`, which cost 4 ms on an
//! internal SSD and 23 ms on a disk-image build volume per call (HF-249).
//!
//! Multi-file producers report a partial publication with
//! [`PublicationState::Replaced`]; preserve it through error chains and never
//! treat it as a rollback.

// rustc records option_env! in Cargo dep-info. A changed source-content digest
// rebuilds this crate and its dependents without invalidating registry crates.
const _: Option<&str> = option_env!("MOLT_CARGO_INPUT_MOLT_ARTIFACT_PUBLISH");

use std::ffi::{OsStr, OsString};
use std::fs::{File, OpenOptions, Permissions};
use std::io::{self, BufWriter, Write};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};

mod regular_file;
pub use regular_file::open_regular_artifact;

#[cfg(windows)]
#[path = "../../build_support/windows_file_identity.rs"]
mod windows_identity;
#[cfg(windows)]
pub use windows_identity::{FileIdentityFacts, file_identity_facts};

static PUBLICATION_NONCE: AtomicU64 = AtomicU64::new(0);

/// Replacement and durability are separate state transitions. A failed parent
/// directory sync cannot undo a successful replacement or restore its old bytes.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum PublicationState {
    Unchanged,
    Replaced,
}

#[derive(Debug)]
pub struct AtomicPublicationError {
    destination: PathBuf,
    state: PublicationState,
    source: io::Error,
    cleanup_errors: Vec<String>,
}

impl AtomicPublicationError {
    pub fn new(destination: &Path, state: PublicationState, source: io::Error) -> Self {
        Self {
            destination: destination.to_path_buf(),
            state,
            source,
            cleanup_errors: Vec::new(),
        }
    }

    pub fn state(&self) -> PublicationState {
        self.state
    }

    pub fn record_cleanup_error(&mut self, error: io::Error) {
        self.cleanup_errors.push(error.to_string());
    }

    fn remove_temporary(&mut self, temporary: &Path) {
        if let Err(error) = remove_publication_temporary(temporary) {
            self.cleanup_errors.push(format!(
                "temporary cleanup failed for '{}': {error}",
                temporary.display()
            ));
        }
    }
}

impl std::fmt::Display for AtomicPublicationError {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let state = match self.state {
            PublicationState::Unchanged => "destination unchanged",
            PublicationState::Replaced => {
                "destination replaced; prior generation no longer owns this path"
            }
        };
        write!(
            formatter,
            "atomic publication of '{}' failed ({state}): {}",
            self.destination.display(),
            self.source
        )?;
        for error in &self.cleanup_errors {
            write!(formatter, "; {error}")?;
        }
        Ok(())
    }
}

impl std::error::Error for AtomicPublicationError {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        Some(&self.source)
    }
}

impl From<AtomicPublicationError> for io::Error {
    fn from(error: AtomicPublicationError) -> Self {
        io::Error::new(error.source.kind(), error)
    }
}

/// Keep cleanup evidence without replacing the primary error or its source
/// chain. Callers own the temporary; this helper never touches the destination.
pub fn cleanup_temporary_after_error(temporary: &Path, error: io::Error) -> io::Error {
    match remove_publication_temporary(temporary) {
        Ok(()) => error,
        Err(cleanup) => {
            #[derive(Debug)]
            struct CleanupError {
                source: io::Error,
                temporary: PathBuf,
                cleanup: io::Error,
            }
            impl std::fmt::Display for CleanupError {
                fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
                    write!(
                        formatter,
                        "{}; temporary cleanup failed for '{}': {}",
                        self.source,
                        self.temporary.display(),
                        self.cleanup
                    )
                }
            }
            impl std::error::Error for CleanupError {
                fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
                    Some(&self.source)
                }
            }
            io::Error::new(
                error.kind(),
                CleanupError {
                    source: error,
                    temporary: temporary.to_path_buf(),
                    cleanup,
                },
            )
        }
    }
}

fn remove_publication_temporary(temporary: &Path) -> io::Result<()> {
    match std::fs::remove_file(temporary) {
        Ok(()) => Ok(()),
        Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(()),
        Err(error) => Err(error),
    }
}

/// A same-directory atomic file publication.
///
/// The complete payload becomes visible in one rename. Dropping an uncommitted
/// publication removes its private temporary file.
pub struct AtomicFilePublication {
    destination: PathBuf,
    temporary: PathBuf,
    writer: Option<BufWriter<File>>,
    inherited_permissions: Option<Permissions>,
}

impl AtomicFilePublication {
    pub fn new(destination: &Path) -> io::Result<Self> {
        let parent = publication_parent(destination);
        std::fs::create_dir_all(parent)?;
        let inherited_permissions = destination_permissions(destination)?;
        let (temporary, file) = reserve_temporary_file(destination)?;
        Ok(Self {
            destination: destination.to_path_buf(),
            temporary,
            writer: Some(BufWriter::new(file)),
            inherited_permissions,
        })
    }

    pub fn writer(&mut self) -> &mut BufWriter<File> {
        self.writer
            .as_mut()
            .expect("atomic publication writer is unavailable after commit")
    }

    pub fn commit(mut self) -> Result<(), AtomicPublicationError> {
        let prepared = (|| -> io::Result<()> {
            let mut writer = self
                .writer
                .take()
                .expect("atomic publication cannot be committed twice");
            let flushed = writer.flush();
            // Always dismantle the buffer before propagating a write failure:
            // BufWriter::drop otherwise retries buffered writes during abort.
            let (file, _) = writer.into_parts();
            flushed?;
            if let Some(permissions) = self.inherited_permissions.take() {
                file.set_permissions(permissions)?;
            }
            Ok(())
        })();
        if let Err(error) = prepared {
            return Err(self.abort(error));
        }
        let result = replace(&self.temporary, &self.destination);
        if let Err(mut error) = result {
            if error.state() == PublicationState::Unchanged {
                error.remove_temporary(&self.temporary);
            }
            self.temporary.clear();
            return Err(error);
        }
        self.temporary.clear();
        Ok(())
    }

    pub fn abort(mut self, source: io::Error) -> AtomicPublicationError {
        // Close before unlinking (required on Windows); do not retry a buffered
        // write while aborting. No failed payload may become a publication.
        if let Some(writer) = self.writer.take() {
            let (file, _) = writer.into_parts();
            drop(file);
        }
        let mut error =
            AtomicPublicationError::new(&self.destination, PublicationState::Unchanged, source);
        error.remove_temporary(&self.temporary);
        self.temporary.clear();
        error
    }
}

impl Drop for AtomicFilePublication {
    fn drop(&mut self) {
        if !self.temporary.as_os_str().is_empty() {
            if let Some(writer) = self.writer.take() {
                let (file, _) = writer.into_parts();
                drop(file);
            }
            if let Err(error) = remove_publication_temporary(&self.temporary) {
                // Explicit error paths report through their Result. Drop also
                // covers unwinding and abandonment, where no Result is possible.
                eprintln!(
                    "MOLT_ARTIFACT_PUBLISH: abandoned publication temporary cleanup failed for '{}': {error}",
                    self.temporary.display()
                );
            }
        }
    }
}

pub fn write_bytes_atomically(destination: &Path, bytes: &[u8]) -> io::Result<()> {
    write_atomically(destination, |writer| writer.write_all(bytes))
}

pub fn write_atomically<T>(
    destination: &Path,
    write: impl FnOnce(&mut BufWriter<File>) -> io::Result<T>,
) -> io::Result<T> {
    let mut publication = AtomicFilePublication::new(destination)?;
    let value = match write(publication.writer()) {
        Ok(value) => value,
        Err(error) => return Err(publication.abort(error).into()),
    };
    publication.commit()?;
    Ok(value)
}

pub fn write_text_atomically(destination: &Path, contents: &str) -> io::Result<()> {
    write_bytes_atomically(destination, contents.as_bytes())
}

/// Publish a copy of `source` at `destination` through the same rename boundary.
///
/// The copy is the platform's file copy (`std::fs::copy`): a copy-on-write
/// clone on APFS (`fclonefileat`), a reflink on btrfs and XFS
/// (`copy_file_range`), block cloning on ReFS (`CopyFileExW`), and an in-kernel
/// copy elsewhere. A clone writes no data blocks, so republishing an immutable
/// 67 MB archive costs metadata, not bandwidth. `admit` inspects the private
/// copy before commit; its error leaves the destination unchanged.
///
/// A clone is made only into a missing path, so the copy lands in a private
/// stage directory that this call creates exclusively beside the destination.
/// No other process can name that path, whatever its process id.
pub fn copy_file_atomically<T>(
    source: &Path,
    destination: &Path,
    admit: impl FnOnce(&Path) -> io::Result<T>,
) -> io::Result<T> {
    let inherited_permissions = destination_permissions(destination)?;
    let stage = reserve_stage_directory(destination)?;
    let temporary = stage.join(destination.file_name().expect("reserved destination name"));
    let staged = (|| -> io::Result<T> {
        std::fs::copy(source, &temporary)?;
        if let Some(permissions) = inherited_permissions {
            std::fs::set_permissions(&temporary, permissions)?;
        }
        admit(&temporary)
    })();
    let result = match staged {
        Ok(value) => replace(&temporary, destination).map(|()| value),
        Err(error) => Err(AtomicPublicationError::new(
            destination,
            PublicationState::Unchanged,
            error,
        )),
    };
    let cleanup =
        remove_publication_temporary(&temporary).and_then(|()| std::fs::remove_dir(&stage));
    match (result, cleanup) {
        (Ok(value), Ok(())) => Ok(value),
        (Ok(_), Err(error)) => {
            Err(AtomicPublicationError::new(destination, PublicationState::Replaced, error).into())
        }
        (Err(mut error), Err(cleanup)) => {
            error.record_cleanup_error(cleanup);
            Err(error.into())
        }
        (Err(error), Ok(())) => Err(error.into()),
    }
}

fn reserve_stage_directory(destination: &Path) -> io::Result<PathBuf> {
    let file_name = destination.file_name().ok_or_else(|| {
        io::Error::new(
            io::ErrorKind::InvalidInput,
            format!(
                "atomic publication destination has no file name: {}",
                destination.display()
            ),
        )
    })?;
    std::fs::create_dir_all(publication_parent(destination))?;
    let pid = std::process::id();
    for _ in 0..1024 {
        let nonce = PUBLICATION_NONCE.fetch_add(1, Ordering::Relaxed);
        let stage = destination.with_file_name(temporary_name(file_name, pid, nonce));
        match std::fs::create_dir(&stage) {
            Ok(()) => return Ok(stage),
            Err(error) if error.kind() == io::ErrorKind::AlreadyExists => continue,
            Err(error) => return Err(error),
        }
    }
    Err(io::Error::new(
        io::ErrorKind::AlreadyExists,
        format!(
            "cannot reserve a copy stage beside {} after 1024 attempts",
            destination.display()
        ),
    ))
}

/// Commit a producer-owned temporary file through the same rename used by
/// direct artifact output. The producer must place the file on the destination
/// filesystem so replacement stays atomic.
pub fn commit_existing_file_atomically(
    temporary: &Path,
    destination: &Path,
) -> Result<(), AtomicPublicationError> {
    let prepare = || -> io::Result<()> {
        let parent = publication_parent(destination);
        std::fs::create_dir_all(parent)?;
        if publication_parent(temporary) != publication_parent(destination) {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                format!(
                    "atomic publication requires a same-directory temporary file: {} -> {}",
                    temporary.display(),
                    destination.display()
                ),
            ));
        }
        let file = OpenOptions::new().read(true).write(true).open(temporary)?;
        if let Some(permissions) = destination_permissions(destination)? {
            file.set_permissions(permissions)?;
        }
        drop(file);
        Ok(())
    };
    prepare().map_err(|error| {
        AtomicPublicationError::new(destination, PublicationState::Unchanged, error)
    })?;
    replace(temporary, destination)
}

fn replace(temporary: &Path, destination: &Path) -> Result<(), AtomicPublicationError> {
    replace_file(temporary, destination).map_err(|error| {
        AtomicPublicationError::new(destination, PublicationState::Unchanged, error)
    })
}

fn publication_parent(path: &Path) -> &Path {
    path.parent()
        .filter(|parent| !parent.as_os_str().is_empty())
        .unwrap_or_else(|| Path::new("."))
}

fn destination_permissions(path: &Path) -> io::Result<Option<Permissions>> {
    match std::fs::metadata(path) {
        Ok(metadata) => Ok(Some(metadata.permissions())),
        Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(None),
        Err(error) => Err(error),
    }
}

fn reserve_temporary_file(destination: &Path) -> io::Result<(PathBuf, File)> {
    let file_name = destination.file_name().ok_or_else(|| {
        io::Error::new(
            io::ErrorKind::InvalidInput,
            format!(
                "atomic publication destination has no file name: {}",
                destination.display()
            ),
        )
    })?;
    let pid = std::process::id();
    for _ in 0..1024 {
        let nonce = PUBLICATION_NONCE.fetch_add(1, Ordering::Relaxed);
        let temporary = destination.with_file_name(temporary_name(file_name, pid, nonce));
        match OpenOptions::new()
            .read(true)
            .write(true)
            .create_new(true)
            .open(&temporary)
        {
            Ok(file) => return Ok((temporary, file)),
            Err(error) if error.kind() == io::ErrorKind::AlreadyExists => continue,
            Err(error) => return Err(error),
        }
    }
    Err(io::Error::new(
        io::ErrorKind::AlreadyExists,
        format!(
            "cannot reserve atomic publication beside {} after 1024 attempts",
            destination.display()
        ),
    ))
}

fn temporary_name(file_name: &OsStr, pid: u32, nonce: u64) -> OsString {
    let mut name = OsString::from(".");
    name.push(file_name);
    name.push(format!(".{pid}.{nonce}.tmp"));
    name
}

#[cfg(windows)]
/// Encode an entry for a Win32 namespace operation, independently of the host
/// executable's long-path manifest. Resolve the parent, never the final entry:
/// replacement must replace a symlink itself rather than its referent.
pub fn windows_namespace_path_wide(path: &Path) -> io::Result<Vec<u16>> {
    use std::os::windows::ffi::OsStrExt as _;

    if path.as_os_str().encode_wide().any(|unit| unit == 0) {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "Windows namespace path contains a NUL",
        ));
    }
    // GetFullPathNameW semantics normalize ordinary relative paths, separators
    // and trailing dots/spaces before conversion to verbatim form. Explicit
    // verbatim paths keep their distinct spelling and semantics.
    let absolute = std::path::absolute(path)?;
    let name = absolute.file_name().ok_or_else(|| {
        io::Error::new(
            io::ErrorKind::InvalidInput,
            "namespace path must name a file",
        )
    })?;
    let parent = std::fs::canonicalize(publication_parent(&absolute))?;
    Ok(parent
        .join(name)
        .as_os_str()
        .encode_wide()
        .chain(std::iter::once(0))
        .collect())
}

/// Install an already staged directory on the same volume without replacing
/// any existing name, including an empty directory. Like file publication,
/// this is an atomic, reconstructible operation with no durability barrier.
pub fn publish_directory_exclusive(source: &Path, destination: &Path) -> io::Result<()> {
    move_path_exclusive(source, destination)
}

/// Move a regular artifact on the same volume without replacing a name.
pub fn move_regular_file_exclusive(source: &Path, destination: &Path) -> io::Result<()> {
    let source_file = open_regular_artifact(source)?;
    #[cfg(windows)]
    drop(source_file);
    #[cfg(not(windows))]
    let _source_file = source_file;
    move_path_exclusive(source, destination)
}

fn move_path_exclusive(source: &Path, destination: &Path) -> io::Result<()> {
    #[cfg(any(target_vendor = "apple", target_os = "linux", target_os = "android"))]
    {
        use std::ffi::CString;
        use std::os::unix::ffi::OsStrExt as _;

        let source = CString::new(source.as_os_str().as_bytes())?;
        let destination = CString::new(destination.as_os_str().as_bytes())?;
        #[cfg(target_vendor = "apple")]
        let result =
            unsafe { libc::renamex_np(source.as_ptr(), destination.as_ptr(), libc::RENAME_EXCL) };
        #[cfg(any(target_os = "linux", target_os = "android"))]
        let result = unsafe {
            libc::syscall(
                libc::SYS_renameat2,
                libc::AT_FDCWD,
                source.as_ptr(),
                libc::AT_FDCWD,
                destination.as_ptr(),
                libc::RENAME_NOREPLACE,
            )
        };
        if result == 0 {
            Ok(())
        } else {
            Err(io::Error::last_os_error())
        }
    }
    #[cfg(windows)]
    {
        move_file(source, destination, 0)
    }
    #[cfg(not(any(
        target_vendor = "apple",
        target_os = "linux",
        target_os = "android",
        windows
    )))]
    {
        let _ = (source, destination);
        Err(io::Error::new(
            io::ErrorKind::Unsupported,
            "exclusive directory publication is unavailable",
        ))
    }
}

#[cfg(windows)]
fn replace_file(source: &Path, destination: &Path) -> io::Result<()> {
    move_file(
        source,
        destination,
        windows_sys::Win32::Storage::FileSystem::MOVEFILE_REPLACE_EXISTING,
    )
}

#[cfg(windows)]
fn move_file(source: &Path, destination: &Path, flags: u32) -> io::Result<()> {
    use windows_sys::Win32::Storage::FileSystem::MoveFileExW;

    let source = windows_namespace_path_wide(source)?;
    let destination = windows_namespace_path_wide(destination)?;
    if unsafe { MoveFileExW(source.as_ptr(), destination.as_ptr(), flags) } == 0 {
        Err(io::Error::last_os_error())
    } else {
        Ok(())
    }
}

#[cfg(not(windows))]
fn replace_file(source: &Path, destination: &Path) -> io::Result<()> {
    std::fs::rename(source, destination)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn test_directory(name: &str) -> PathBuf {
        let nonce = PUBLICATION_NONCE.fetch_add(1, Ordering::Relaxed);
        let path = std::env::temp_dir().join(format!(
            "molt-atomic-publication-{name}-{}-{nonce}",
            std::process::id()
        ));
        std::fs::create_dir_all(&path).expect("create atomic publication test directory");
        path
    }

    #[test]
    fn publication_replaces_existing_payload_without_temporary_residue() {
        let directory = test_directory("replace");
        let output = directory.join("artifact.bin");
        std::fs::write(&output, b"old").expect("seed output");

        write_bytes_atomically(&output, b"new payload").expect("publish output");

        assert_eq!(std::fs::read(&output).expect("read output"), b"new payload");
        assert_eq!(
            std::fs::read_dir(&directory)
                .expect("list test directory")
                .count(),
            1
        );
        std::fs::remove_dir_all(directory).expect("remove test directory");
    }

    #[test]
    fn dropped_publication_removes_uncommitted_payload() {
        let directory = test_directory("drop");
        let output = directory.join("artifact.bin");
        {
            let mut publication = AtomicFilePublication::new(&output).expect("reserve output");
            publication
                .writer()
                .write_all(b"partial")
                .expect("write partial payload");
        }

        assert!(!output.exists());
        assert_eq!(
            std::fs::read_dir(&directory)
                .expect("list test directory")
                .count(),
            0
        );
        std::fs::remove_dir_all(directory).expect("remove test directory");
    }

    #[test]
    fn copy_publication_admits_private_copy_before_replacement() {
        let directory = test_directory("copy");
        let source = directory.join("source.bin");
        let output = directory.join("artifact.bin");
        std::fs::write(&source, b"immutable generation").expect("write source");
        std::fs::write(&output, b"old").expect("seed output");

        let refused = copy_file_atomically(&source, &output, |staged| {
            assert_eq!(std::fs::read(staged).unwrap(), b"immutable generation");
            Err::<(), _>(io::Error::new(io::ErrorKind::InvalidData, "refused"))
        })
        .expect_err("admission refuses the copy");
        assert!(refused.to_string().contains("destination unchanged"));
        assert_eq!(std::fs::read(&output).unwrap(), b"old");

        let length = copy_file_atomically(&source, &output, |staged| {
            Ok(std::fs::metadata(staged)?.len())
        })
        .expect("publish copy");
        assert_eq!(length, 20);
        assert_eq!(std::fs::read(&output).unwrap(), b"immutable generation");
        // The source keeps its own inode: a later replacement of either path
        // cannot reach the other.
        std::fs::write(&source, b"replaced").expect("rewrite source");
        assert_eq!(std::fs::read(&output).unwrap(), b"immutable generation");
        let mut names: Vec<_> = std::fs::read_dir(&directory)
            .unwrap()
            .map(|entry| entry.unwrap().file_name())
            .collect();
        names.sort();
        assert_eq!(names, ["artifact.bin", "source.bin"]);

        let missing = copy_file_atomically(&directory.join("absent"), &output, |_| Ok(()))
            .expect_err("missing source");
        assert_eq!(missing.kind(), io::ErrorKind::NotFound);
        assert_eq!(std::fs::read_dir(&directory).unwrap().count(), 2);
        std::fs::remove_dir_all(directory).expect("remove test directory");
    }

    #[test]
    fn existing_temporary_file_uses_the_same_commit_boundary() {
        let directory = test_directory("existing");
        let output = directory.join("artifact.bin");
        let temporary = directory.join(".artifact.bin.producer.tmp");
        std::fs::write(&temporary, b"producer payload").expect("write producer output");

        commit_existing_file_atomically(&temporary, &output).expect("commit producer output");

        assert_eq!(
            std::fs::read(&output).expect("read output"),
            b"producer payload"
        );
        assert!(!temporary.exists());
        std::fs::remove_dir_all(directory).expect("remove test directory");
    }

    #[test]
    fn deep_paths_publish_new_and_existing_files_through_both_commit_apis() {
        let root = test_directory("deep");
        let directory = root.join("nested-publication-directory/".repeat(12));
        let output = directory.join("artifact-\u{03bb}.bin");
        assert!(output.as_os_str().len() > 260);
        write_bytes_atomically(&output, b"new").expect("publish deep new file");
        write_bytes_atomically(&output, b"replacement").expect("replace deep file");
        assert_eq!(std::fs::read(&output).unwrap(), b"replacement");
        for name in ["producer-new.bin", "artifact-\u{03bb}.bin"] {
            let temporary = directory.join("producer.tmp");
            let destination = directory.join(name);
            std::fs::write(&temporary, b"producer").unwrap();
            commit_existing_file_atomically(&temporary, &destination)
                .expect("publish deep producer file");
            assert_eq!(std::fs::read(&destination).unwrap(), b"producer");
            assert!(!temporary.exists());
        }
        assert_eq!(std::fs::read_dir(&directory).unwrap().count(), 2);
        std::fs::remove_dir_all(root).expect("remove deep publication fixture");
    }

    #[cfg(windows)]
    #[test]
    fn windows_namespace_encoding_preserves_entry_identity_and_rejects_nul() {
        use std::os::windows::ffi::{OsStrExt as _, OsStringExt as _};

        let root = test_directory("encoding");
        let output = root.join("artifact.bin");
        let ordinary = windows_namespace_path_wide(&output).unwrap();
        assert_eq!(ordinary.last(), Some(&0));
        assert_eq!(ordinary.iter().filter(|&&unit| unit == 0).count(), 1);
        assert_eq!(
            windows_namespace_path_wide(&root.join("./artifact.bin. ")).unwrap(),
            ordinary,
            "ordinary Win32 leaf normalization must precede verbatim encoding"
        );
        let canonical_root = std::fs::canonicalize(&root).unwrap();
        let literal = canonical_root.join("artifact.bin. ");
        let literal_wide = windows_namespace_path_wide(&literal).unwrap();
        assert_eq!(
            literal_wide,
            literal
                .as_os_str()
                .encode_wide()
                .chain([0])
                .collect::<Vec<_>>()
        );
        let mut non_unicode_name = OsString::from_wide(&[0xd800]);
        non_unicode_name.push(".bin");
        let non_unicode = canonical_root.join(non_unicode_name);
        assert_eq!(
            windows_namespace_path_wide(&non_unicode).unwrap(),
            non_unicode
                .as_os_str()
                .encode_wide()
                .chain([0])
                .collect::<Vec<_>>()
        );
        let invalid = root.join(OsString::from_wide(&[b'x' as u16, 0, b'y' as u16]));
        assert_eq!(
            windows_namespace_path_wide(&invalid).unwrap_err().kind(),
            io::ErrorKind::InvalidInput
        );
        std::fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn relative_paths_share_the_normalized_current_directory_authority() {
        assert_eq!(
            publication_parent(Path::new("producer.tmp")),
            publication_parent(Path::new("./artifact.bin"))
        );
    }

    #[test]
    fn existing_file_reports_the_replacement_boundary() {
        let directory = test_directory("existing-sync-failure");
        let output = directory.join("artifact.bin");
        let temporary = directory.join("producer.tmp");
        std::fs::write(&output, b"old").expect("seed old generation");
        let before = commit_existing_file_atomically(&temporary, &output)
            .expect_err("missing producer fails before replacement");
        assert_eq!(before.state(), PublicationState::Unchanged);
        assert_eq!(
            std::fs::read(&output).expect("old generation survives"),
            b"old"
        );
        std::fs::write(&temporary, b"new").expect("write producer output");
        commit_existing_file_atomically(&temporary, &output).expect("replace");
        assert_eq!(
            std::fs::read(&output).expect("new generation survives"),
            b"new"
        );
        assert!(!temporary.exists());
        std::fs::remove_dir_all(directory).expect("remove fixture");
    }

    #[test]
    fn failed_payload_write_aborts_without_publishing_or_silent_cleanup() {
        let directory = test_directory("write-failure");
        let output = directory.join("artifact.bin");
        std::fs::write(&output, b"old").expect("seed old generation");
        let error = write_atomically(&output, |writer| -> io::Result<()> {
            writer.write_all(b"uncommitted payload")?;
            Err(io::Error::new(
                io::ErrorKind::InvalidData,
                "injected producer failure",
            ))
        })
        .expect_err("producer failure propagates");
        assert_eq!(error.kind(), io::ErrorKind::InvalidData);
        assert!(error.to_string().contains("destination unchanged"));
        assert_eq!(
            std::fs::read(&output).expect("old generation survives"),
            b"old"
        );
        assert_eq!(
            std::fs::read_dir(&directory).expect("list fixture").count(),
            1
        );
        std::fs::remove_dir_all(directory).expect("remove fixture");
    }

    #[test]
    fn failed_temporary_cleanup_keeps_primary_state_and_evidence() {
        let directory = test_directory("cleanup-failure");
        let temporary = directory.join("blocked.tmp");
        std::fs::create_dir(&temporary).expect("unremovable-as-file temporary");
        let primary = AtomicPublicationError::new(
            &directory.join("artifact.bin"),
            PublicationState::Replaced,
            io::Error::new(
                io::ErrorKind::PermissionDenied,
                "primary durability failure",
            ),
        );
        let error = cleanup_temporary_after_error(&temporary, primary.into());
        assert_eq!(error.kind(), io::ErrorKind::PermissionDenied);
        let detail = error.to_string();
        assert!(detail.contains("primary durability failure"));
        assert!(detail.contains("destination replaced"));
        assert!(detail.contains("temporary cleanup failed"));
        assert!(detail.contains("blocked.tmp"));
        assert!(std::error::Error::source(error.get_ref().expect("cleanup error")).is_some());
        std::fs::remove_dir_all(directory).expect("remove fixture");
    }
}
