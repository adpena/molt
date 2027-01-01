use std::io::{self, Read};
use std::iter::Peekable;
use std::path::{Components, Path, PathBuf};

use sha2::{Digest, Sha256};

use crate::platform::{self, FileGeneration};

pub(super) fn outside_root() -> io::Error {
    io::Error::new(io::ErrorKind::InvalidInput, "source is outside its root")
}

pub(super) fn rooted_components<'a>(
    root: &Path,
    path: &'a Path,
) -> io::Result<Peekable<Components<'a>>> {
    if !root.is_absolute() {
        return Err(outside_root());
    }
    Ok(path
        .strip_prefix(root)
        .map_err(|_| outside_root())?
        .components()
        .peekable())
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
        platform::open_rooted(root, path, true).map(drop)
    }

    fn read_source(path: &Path, root: Option<&Path>) -> io::Result<(Self, Vec<u8>)> {
        let file = match root {
            Some(root) => platform::open_rooted(root, path, false)?,
            None => platform::open_regular_source(path)?,
        };
        let generation = platform::file_generation(&file)?;
        let mut bytes = Vec::new();
        let mut reader = file.take(generation.size.saturating_add(1));
        reader.read_to_end(&mut bytes)?;
        if bytes.len() as u64 != generation.size
            || platform::file_generation(reader.get_ref())? != generation
            || platform::path_generation(path, root)? != generation
        {
            return Err(io::Error::other("source changed during capture"));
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
        platform::path_generation(&self.path, self.root())
            .is_ok_and(|generation| generation == self.generation)
    }

    /// The generation of the handle that gave the bytes.
    #[cfg(unix)]
    pub fn generation(&self) -> &FileGeneration {
        &self.generation
    }

    pub fn size(&self) -> u64 {
        self.generation.size
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;

    #[test]
    fn a_rooted_capture_expires_after_equal_length_replacement() {
        let directory = tempfile::tempdir().unwrap();
        let root = directory.path().canonicalize().unwrap();
        let package = root.join("pkg");
        fs::create_dir(&package).unwrap();
        let path = package.join("module.py");
        fs::write(&path, b"x = 1\n").unwrap();
        let (captured, bytes) = SourceCapture::read_rooted(&root, &path).unwrap();
        assert_eq!(bytes, b"x = 1\n");
        assert!(captured.is_current());
        SourceCapture::rooted_directory(&root, &package).unwrap();

        fs::rename(&path, package.join("old.py")).unwrap();
        fs::write(&path, b"x = 2\n").unwrap();
        assert!(!captured.is_current());
        let (current, bytes) = SourceCapture::read_rooted(&root, &path).unwrap();
        assert_eq!(bytes, b"x = 2\n");
        assert!(current.is_current());
    }

    #[test]
    fn rooted_reads_cannot_escape_the_admitted_tree() {
        let directory = tempfile::tempdir().unwrap();
        let root = directory.path().canonicalize().unwrap();
        let inside = root.join("inside");
        fs::create_dir(&inside).unwrap();
        fs::write(root.join("module.py"), b"x = 1\n").unwrap();
        assert!(SourceCapture::read_rooted(&inside, &inside.join("../module.py")).is_err());

        #[cfg(windows)]
        assert_eq!(
            SourceCapture::read_rooted(&root, &root.join("module.py::$DATA"))
                .unwrap_err()
                .kind(),
            io::ErrorKind::InvalidInput
        );
    }

    #[test]
    fn a_rooted_capture_refuses_linked_directories_and_roots() {
        let directory = tempfile::tempdir().unwrap();
        let base = directory.path().canonicalize().unwrap();
        let root = base.join("source");
        let outside = base.join("outside");
        fs::create_dir(&root).unwrap();
        fs::create_dir(&outside).unwrap();
        fs::write(outside.join("module.py"), b"x = 1\n").unwrap();
        let alias = root.join("alias");

        #[cfg(unix)]
        std::os::unix::fs::symlink(&outside, &alias).unwrap();
        #[cfg(windows)]
        {
            let created = std::process::Command::new("cmd.exe")
                .args(["/d", "/c", "mklink", "/J"])
                .arg(directory.path().join("source").join("alias"))
                .arg(directory.path().join("outside"))
                .output()
                .unwrap();
            assert!(created.status.success(), "junction fixture: {created:?}");
        }

        let path = alias.join("module.py");
        assert_eq!(SourceCapture::read(&path).unwrap().1, b"x = 1\n");
        assert!(SourceCapture::read_rooted(&root, &path).is_err());
        assert!(SourceCapture::read_rooted(&alias, &path).is_err());
        assert!(SourceCapture::rooted_directory(&root, &alias).is_err());
    }
}
