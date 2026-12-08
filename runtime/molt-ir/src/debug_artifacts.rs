//! Backend debug artifacts and scratch objects live under one directory that
//! the caller names in `MOLT_DEBUG_ARTIFACT_DIR`. The molt CLI resolves it
//! through `molt.dx.scratch_dir` and always passes it (HF-111). The backend
//! never derives a Molt root, a checkout path or a working-directory path
//! itself; a backend started without the variable (a Rust test, a manual run)
//! uses the platform temp directory.

use std::ffi::OsStr;
use std::fs::{self, OpenOptions};
use std::io::{self, Write};
use std::path::{Path, PathBuf};
use std::sync::Once;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{SystemTime, UNIX_EPOCH};

use crate::backend_environment::{BackendEnv, BackendEnvironment};

const DEFAULT_DIRNAME: &str = "molt-backend";

/// Diagnostic output selected by one compiler invocation.
pub struct DebugArtifacts {
    root: PathBuf,
    sequence: AtomicU64,
    announced: Once,
}

/// The debug artifact root for a `MOLT_DEBUG_ARTIFACT_DIR` value: the value
/// itself, or `<platform temp dir>/molt-backend` when it is unset or empty.
pub fn debug_artifact_root(explicit: Option<&OsStr>) -> PathBuf {
    match explicit {
        Some(dir) if !dir.is_empty() => PathBuf::from(dir),
        _ => std::env::temp_dir().join(DEFAULT_DIRNAME),
    }
}

fn ensure_parent(path: &Path) -> io::Result<()> {
    if let Some(parent) = path.parent()
        && !parent.as_os_str().is_empty()
    {
        fs::create_dir_all(parent)?;
    }
    Ok(())
}

fn prepare_under(root: &Path, relative_path: &Path) -> io::Result<PathBuf> {
    let path = root.join(relative_path);
    ensure_parent(&path)?;
    Ok(path)
}

impl DebugArtifacts {
    pub(crate) fn for_environment(environment: &BackendEnvironment) -> Self {
        Self::new(
            environment
                .var_os(BackendEnv::MOLT_DEBUG_ARTIFACT_DIR)
                .as_deref(),
        )
    }

    fn new(explicit: Option<&OsStr>) -> Self {
        Self {
            root: debug_artifact_root(explicit),
            sequence: AtomicU64::new(0),
            announced: Once::new(),
        }
    }

    pub fn prepare_path(&self, relative_path: impl AsRef<Path>) -> io::Result<PathBuf> {
        prepare_under(&self.root, relative_path.as_ref())
    }

    pub fn reserve_file(&self, relative_path: impl AsRef<Path>) -> io::Result<PathBuf> {
        self.reserve(relative_path.as_ref(), |path| {
            fs::File::create_new(path).map(drop)
        })
    }

    pub fn reserve_directory(&self, relative_path: impl AsRef<Path>) -> io::Result<PathBuf> {
        self.reserve(relative_path.as_ref(), |path| fs::create_dir(path))
    }

    fn reserve(
        &self,
        relative_path: &Path,
        mut create: impl FnMut(&Path) -> io::Result<()>,
    ) -> io::Result<PathBuf> {
        let base = self.prepare_path(relative_path)?;
        let nanos = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap_or_default()
            .as_nanos();
        let stem = base.file_stem().unwrap_or_else(|| OsStr::new("artifact"));
        loop {
            let sequence = self.sequence.fetch_add(1, Ordering::Relaxed);
            let mut name = stem.to_owned();
            name.push(format!(".{}.{nanos}-{sequence}.tmp", std::process::id()));
            if let Some(extension) = base.extension() {
                name.push(".");
                name.push(extension);
            }
            let path = base.with_file_name(name);
            match create(&path) {
                Ok(()) => return Ok(path),
                Err(error) if error.kind() == io::ErrorKind::AlreadyExists => continue,
                Err(error) => return Err(error),
            }
        }
    }

    /// An enabled diagnostic names this invocation's root once and reports
    /// each failed artifact publication.
    fn reported(&self, relative_path: &Path, result: io::Result<PathBuf>) -> io::Result<PathBuf> {
        match &result {
            Ok(_) => self.announced.call_once(|| {
                eprintln!(
                    "molt-backend: debug artifacts under {}",
                    self.root.display()
                );
            }),
            Err(err) => eprintln!(
                "molt-backend: debug artifact {} not written: {err}",
                relative_path.display()
            ),
        }
        result
    }

    pub fn write(
        &self,
        relative_path: impl AsRef<Path>,
        bytes: impl AsRef<[u8]>,
    ) -> io::Result<PathBuf> {
        let relative_path = relative_path.as_ref();
        let written = self
            .prepare_path(relative_path)
            .and_then(|path| fs::write(&path, bytes).map(|()| path));
        self.reported(relative_path, written)
    }

    pub fn append(
        &self,
        relative_path: impl AsRef<Path>,
        bytes: impl AsRef<[u8]>,
    ) -> io::Result<PathBuf> {
        let relative_path = relative_path.as_ref();
        let appended = self.prepare_path(relative_path).and_then(|path| {
            let mut file = OpenOptions::new().create(true).append(true).open(&path)?;
            file.write_all(bytes.as_ref())?;
            Ok(path)
        });
        self.reported(relative_path, appended)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    struct ScratchRoot(PathBuf);

    impl ScratchRoot {
        fn new(name: &str) -> Self {
            let path = std::env::temp_dir().join(format!(
                "molt-ir-debug-artifacts-{name}-{}",
                std::process::id()
            ));
            let _ = fs::remove_dir_all(&path);
            Self(path)
        }
    }

    impl Drop for ScratchRoot {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0);
        }
    }

    #[test]
    fn explicit_directory_is_the_root() {
        let explicit = Path::new("/explicit/backend-debug");
        assert_eq!(
            debug_artifact_root(Some(explicit.as_os_str())),
            explicit.to_path_buf()
        );
    }

    #[test]
    fn unset_or_empty_directory_uses_the_platform_temp_directory() {
        let fallback = std::env::temp_dir().join("molt-backend");
        assert_eq!(debug_artifact_root(None), fallback);
        assert_eq!(debug_artifact_root(Some(OsStr::new(""))), fallback);
    }

    #[test]
    fn prepared_paths_create_their_parent_under_the_root() {
        let root = ScratchRoot::new("prepare");
        let path = prepare_under(&root.0, Path::new("tir/roundtrip/example.txt")).unwrap();
        assert_eq!(
            path,
            root.0.join("tir").join("roundtrip").join("example.txt")
        );
        assert!(root.0.join("tir").join("roundtrip").is_dir());
        assert!(!path.exists());
    }

    #[test]
    fn unique_paths_are_distinct_siblings_of_the_base() {
        let root = ScratchRoot::new("unique");
        let artifacts = DebugArtifacts::new(Some(root.0.as_os_str()));
        let a = artifacts.reserve_file("llvm/output.o").unwrap();
        let b = artifacts.reserve_file("llvm/output.o").unwrap();
        assert_ne!(a, b);
        for path in [&a, &b] {
            assert_eq!(path.parent(), Some(root.0.join("llvm").as_path()));
            let name = path.file_name().unwrap().to_string_lossy();
            assert!(name.starts_with("output."), "{name}");
            assert!(name.ends_with(".tmp.o"), "{name}");
        }
    }
}
