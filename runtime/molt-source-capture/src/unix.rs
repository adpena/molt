use std::fs::{self, File, Metadata, OpenOptions};
use std::io::{self, Read};
use std::os::unix::fs::{MetadataExt, OpenOptionsExt};
use std::path::{Component, Path, PathBuf};

use sha2::{Digest, Sha256};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct FileGeneration {
    device: u64,
    inode: u64,
    mode: u32,
    size: u64,
    mtime: (i64, i64),
    ctime: (i64, i64),
}

impl FileGeneration {
    fn of(metadata: &Metadata) -> Option<Self> {
        (metadata.is_file() && metadata.ino() != 0).then(|| Self {
            device: metadata.dev(),
            inode: metadata.ino(),
            mode: metadata.mode(),
            size: metadata.size(),
            mtime: (metadata.mtime(), metadata.mtime_nsec()),
            ctime: (metadata.ctime(), metadata.ctime_nsec()),
        })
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

fn open_rooted(root: &Path, path: &Path, directory: bool) -> io::Result<File> {
    use rustix::fs::{Mode, OFlags, open, openat};

    let invalid_path = || io::Error::new(io::ErrorKind::InvalidInput, "source is outside its root");
    if !root.is_absolute() {
        return Err(invalid_path());
    }
    let mut components = path
        .strip_prefix(root)
        .map_err(|_| invalid_path())?
        .components()
        .peekable();
    let access = OFlags::RDONLY | OFlags::NOFOLLOW | OFlags::CLOEXEC;
    let subdirectory = access | OFlags::DIRECTORY;
    let mut parent = open(root, subdirectory, Mode::empty())?;
    while let Some(component) = components.next() {
        let Component::Normal(name) = component else {
            return Err(invalid_path());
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
        return Err(invalid_path());
    }
    Ok(File::from(parent))
}

/// The physical generation supplying one compiler source. Only a stable read
/// of the opened descriptor and its pathname can construct this witness.
#[derive(Debug, PartialEq, Eq)]
pub struct SourceCapture {
    path: PathBuf,
    root: Option<PathBuf>,
    generation: FileGeneration,
    sha256: [u8; 32],
}

impl SourceCapture {
    pub fn read(path: &Path) -> io::Result<(Self, Vec<u8>)> {
        Self::read_source(path, None)
    }

    pub fn read_rooted(root: &Path, path: &Path) -> io::Result<(Self, Vec<u8>)> {
        Self::read_source(path, Some(root))
    }

    /// Require an installed namespace portion to still be a direct directory.
    pub fn rooted_directory(root: &Path, path: &Path) -> io::Result<()> {
        open_rooted(root, path, true).map(drop)
    }

    fn open_source(path: &Path, root: Option<&Path>) -> io::Result<File> {
        match root {
            Some(root) => open_rooted(root, path, false),
            None => open_regular_source(path),
        }
    }

    fn path_metadata(path: &Path, root: Option<&Path>) -> io::Result<Metadata> {
        match root {
            Some(root) => open_rooted(root, path, false)?.metadata(),
            None => fs::metadata(path),
        }
    }

    fn read_source(path: &Path, root: Option<&Path>) -> io::Result<(Self, Vec<u8>)> {
        let changed = || io::Error::other("source changed during capture");
        let file = Self::open_source(path, root)?;
        let initial = file.metadata()?;
        let generation = FileGeneration::of(&initial).ok_or_else(changed)?;
        let mut bytes = Vec::new();
        let mut reader = file.take(generation.size.saturating_add(1));
        reader.read_to_end(&mut bytes)?;
        let same = |metadata: Metadata| FileGeneration::of(&metadata) == Some(generation);
        if bytes.len() as u64 != generation.size
            || !same(reader.get_ref().metadata()?)
            || !same(Self::path_metadata(path, root)?)
        {
            return Err(changed());
        }
        let sha256 = Sha256::digest(&bytes).into();
        Ok((
            Self {
                path: path.into(),
                root: root.map(Path::to_path_buf),
                generation,
                sha256,
            },
            bytes,
        ))
    }

    pub fn path(&self) -> &Path {
        &self.path
    }

    pub fn root(&self) -> Option<&Path> {
        self.root.as_deref()
    }

    pub fn sha256(&self) -> &[u8; 32] {
        &self.sha256
    }

    /// Fence the same physical source generation at build publication.
    pub fn is_current(&self) -> bool {
        Self::path_metadata(&self.path, self.root())
            .is_ok_and(|metadata| FileGeneration::of(&metadata) == Some(self.generation))
    }

    pub fn size(&self) -> u64 {
        self.generation.size
    }
}
