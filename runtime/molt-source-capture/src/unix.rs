use std::fs::{self, File, Metadata, OpenOptions};
use std::io;
use std::os::unix::fs::{MetadataExt, OpenOptionsExt};
use std::path::{Component, Path};

use crate::capture::{outside_root, rooted_components};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct FileGeneration {
    device: u64,
    pub inode: u64,
    pub mode: u32,
    pub size: u64,
    /// Seconds and nanoseconds, as in `ctime`.
    pub mtime: (i64, i64),
    pub ctime: (i64, i64),
}

impl FileGeneration {
    fn of(metadata: &Metadata) -> io::Result<Self> {
        if !metadata.is_file() || metadata.ino() == 0 {
            return Err(io::Error::other("source changed during capture"));
        }
        Ok(Self {
            device: metadata.dev(),
            inode: metadata.ino(),
            mode: metadata.mode(),
            size: metadata.size(),
            mtime: (metadata.mtime(), metadata.mtime_nsec()),
            ctime: (metadata.ctime(), metadata.ctime_nsec()),
        })
    }
}

pub(super) fn file_generation(file: &File) -> io::Result<FileGeneration> {
    FileGeneration::of(&file.metadata()?)
}

pub(super) fn path_generation(path: &Path, root: Option<&Path>) -> io::Result<FileGeneration> {
    match root {
        Some(root) => file_generation(&open_rooted(root, path, false)?),
        None => FileGeneration::of(&fs::metadata(path)?),
    }
}

pub fn open_regular_source(path: &Path) -> io::Result<File> {
    // A concurrently substituted FIFO must never block the launcher.
    let file = OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_NONBLOCK)
        .open(path)?;
    if !file.metadata()?.is_file() {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            "not a regular file",
        ));
    }
    Ok(file)
}

pub(super) fn open_rooted(root: &Path, path: &Path, directory: bool) -> io::Result<File> {
    use rustix::fs::{Mode, OFlags, open, openat};

    let mut components = rooted_components(root, path)?;
    let access = OFlags::RDONLY | OFlags::NOFOLLOW | OFlags::CLOEXEC;
    let subdirectory = access | OFlags::DIRECTORY;
    let mut parent = open(root, subdirectory, Mode::empty())?;
    while let Some(component) = components.next() {
        let Component::Normal(name) = component else {
            return Err(outside_root());
        };
        if !directory && components.peek().is_none() {
            let file = File::from(openat(
                &parent,
                name,
                access | OFlags::NONBLOCK,
                Mode::empty(),
            )?);
            if !file.metadata()?.is_file() {
                return Err(io::Error::new(
                    io::ErrorKind::InvalidData,
                    "not a regular source file",
                ));
            }
            return Ok(file);
        }
        parent = openat(&parent, name, subdirectory, Mode::empty())?;
    }
    if !directory {
        return Err(outside_root());
    }
    Ok(File::from(parent))
}
