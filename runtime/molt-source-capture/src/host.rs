//! The one place where the builder and the build record ask the host about a path.
//!
//! Each answer has three values. "The host does not say" is never "nothing is
//! there": a build that cannot read a directory cannot know the program.
//! `clippy.toml` of `molt-backend`, of `molt-build-record` and of `molt-discovery`
//! refuses each other way to ask.

use std::ffi::OsString;
use std::fmt;
use std::fs::{self, File, Metadata, OpenOptions};
use std::io;
use std::path::{Path, PathBuf};
use std::sync::Arc;

/// What the host says about one path.
#[derive(Debug)]
#[must_use]
pub enum Host<T> {
    Present(T),
    /// Nothing has this path, by `is_absent`.
    Absent,
    Fault(HostFault),
}

/// The host did not do what the build asked. It has no conversion to a refusal
/// of a program.
#[derive(Clone, Debug)]
pub struct HostFault {
    path: PathBuf,
    error: Arc<io::Error>,
}

impl HostFault {
    pub fn new(path: &Path, error: io::Error) -> Self {
        Self {
            path: path.to_owned(),
            error: Arc::new(error),
        }
    }

    pub fn path(&self) -> &Path {
        &self.path
    }

    /// The number of the host's own error.
    pub fn errno(&self) -> Option<i32> {
        self.error.raw_os_error()
    }
}

impl fmt::Display for HostFault {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}: {}", self.path.display(), self.error)
    }
}

impl std::error::Error for HostFault {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        Some(&*self.error)
    }
}

impl From<HostFault> for io::Error {
    fn from(fault: HostFault) -> Self {
        Self::new(fault.error.kind(), fault)
    }
}

/// The one rule for an error that says that nothing is there. A parent of the path
/// can be a regular file (`NotADirectory`). The host can also refuse the path as too
/// long (`InvalidFilename`): no file has so long a name, and a file below so long a
/// path is out of reach by that path, for a build as for CPython.
fn is_absent(error: &io::Error) -> bool {
    matches!(
        error.kind(),
        io::ErrorKind::NotFound | io::ErrorKind::NotADirectory | io::ErrorKind::InvalidFilename
    )
}

impl<T> Host<T> {
    pub fn of(path: &Path, result: io::Result<T>) -> Self {
        match result {
            Ok(value) => Self::Present(value),
            Err(error) if is_absent(&error) => Self::Absent,
            Err(error) => Self::Fault(HostFault::new(path, error)),
        }
    }

    pub fn map<U>(self, change: impl FnOnce(T) -> U) -> Host<U> {
        match self {
            Self::Present(value) => Host::Present(change(value)),
            Self::Absent => Host::Absent,
            Self::Fault(fault) => Host::Fault(fault),
        }
    }

    /// None: nothing is there.
    pub fn found(self) -> Result<Option<T>, HostFault> {
        match self {
            Self::Present(value) => Ok(Some(value)),
            Self::Absent => Ok(None),
            Self::Fault(fault) => Err(fault),
        }
    }

    /// For a path that the build itself needs, so an absent one is a fault too.
    pub fn required(self, path: &Path) -> Result<T, HostFault> {
        self.found()?
            .ok_or_else(|| HostFault::new(path, io::ErrorKind::NotFound.into()))
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Kind {
    File,
    Directory,
    /// A pipe, a socket or a device. It is no source and no search root.
    Other,
}

impl Kind {
    pub fn of(metadata: &Metadata) -> Self {
        if metadata.is_file() {
            Self::File
        } else if metadata.is_dir() {
            Self::Directory
        } else {
            Self::Other
        }
    }
}

/// One name of a directory.
pub struct Entry {
    pub name: OsString,
    /// None: a link, and only [`kind`] says what it names.
    pub kind: Option<Kind>,
}

/// What a path names, through each link.
pub fn kind(path: &Path) -> Host<Kind> {
    metadata(path).map(|metadata| Kind::of(&metadata))
}

pub fn metadata(path: &Path) -> Host<Metadata> {
    Host::of(path, fs::metadata(path))
}

/// The path itself, also if it is a link.
pub fn link_metadata(path: &Path) -> Host<Metadata> {
    Host::of(path, fs::symlink_metadata(path))
}

/// The path without a link in it.
pub fn physical(path: &Path) -> Host<PathBuf> {
    Host::of(path, path.canonicalize())
}

pub fn read(path: &Path) -> Host<Vec<u8>> {
    Host::of(path, fs::read(path))
}

pub fn read_text(path: &Path) -> Host<String> {
    Host::of(path, fs::read_to_string(path))
}

pub fn open(path: &Path) -> Host<File> {
    Host::of(path, File::open(path))
}

pub fn open_with(options: &OpenOptions, path: &Path) -> Host<File> {
    Host::of(path, options.open(path))
}

/// What a link names, as it says it.
pub fn link_target(path: &Path) -> Host<PathBuf> {
    Host::of(path, fs::read_link(path))
}

/// Each name of a directory, in no order. One name without an answer is a fault
/// of the whole list.
pub fn entries(directory: &Path) -> Host<Vec<Entry>> {
    let names = fs::read_dir(directory).map(|names| {
        names.map(|entry| {
            let entry = entry?;
            let of = entry.file_type()?;
            let kind = if of.is_symlink() {
                None
            } else if of.is_file() {
                Some(Kind::File)
            } else if of.is_dir() {
                Some(Kind::Directory)
            } else {
                Some(Kind::Other)
            };
            Ok(Entry {
                name: entry.file_name(),
                kind,
            })
        })
    });
    listed(directory, names)
}

/// The names that a file system gives for `directory`. An entry that has gone
/// since is one without an answer, and the directory is still there.
pub fn listed(
    directory: &Path,
    names: io::Result<impl Iterator<Item = io::Result<Entry>>>,
) -> Host<Vec<Entry>> {
    match Host::of(directory, names) {
        Host::Present(names) => match names.collect() {
            Ok(names) => Host::Present(names),
            Err(error) => Host::Fault(HostFault::new(directory, error)),
        },
        Host::Absent => Host::Absent,
        Host::Fault(fault) => Host::Fault(fault),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A directory without rights. The host cannot remove one, so it opens again
    /// when the test ends, and when the test fails.
    #[cfg(unix)]
    struct Closed(PathBuf);

    #[cfg(unix)]
    impl Closed {
        fn new(directory: PathBuf) -> Self {
            fs::create_dir(&directory).unwrap();
            let closed = Self(directory);
            closed.give(0o000).unwrap();
            closed
        }

        fn give(&self, mode: u32) -> std::io::Result<()> {
            use std::os::unix::fs::PermissionsExt;
            fs::set_permissions(&self.0, fs::Permissions::from_mode(mode))
        }
    }

    #[cfg(unix)]
    impl Drop for Closed {
        fn drop(&mut self) {
            let _ = self.give(0o700);
        }
    }

    #[test]
    fn only_a_path_of_nothing_is_absent() {
        let root = tempfile::tempdir().unwrap();
        let file = root.path().join("file");
        fs::write(&file, "x").unwrap();
        assert!(matches!(kind(&file), Host::Present(Kind::File)));
        assert!(matches!(kind(root.path()), Host::Present(Kind::Directory)));
        assert!(matches!(kind(&root.path().join("none")), Host::Absent));
        assert!(matches!(kind(&file.join("below")), Host::Absent));
        let long = root.path().join("x".repeat(300));
        assert!(matches!(physical(&long), Host::Absent));
        // An entry that went away is no answer of its directory.
        let gone = Err(io::ErrorKind::NotFound.into());
        assert!(matches!(
            listed(root.path(), Ok([gone].into_iter())),
            Host::Fault(_)
        ));
        #[cfg(unix)]
        {
            use std::os::unix::fs::symlink;
            let link = root.path().join("link");
            symlink(&link, &link).unwrap();
            assert!(matches!(kind(&link), Host::Fault(_)));
            let closed = Closed::new(root.path().join("closed"));
            assert!(
                matches!(entries(&closed.0), Host::Fault(_)),
                "this user is root"
            );
            assert!(matches!(kind(&closed.0.join("any")), Host::Fault(_)));
        }
    }
}
