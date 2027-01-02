//! The file system of Ruff's database: Molt's one reader of the host.
//!
//! Ruff reads "the host does not say" as "nothing is there". So each fault is
//! kept here, and the search asks for it before it takes an answer.

use std::any::Any;
use std::collections::BTreeMap;
use std::io;
use std::sync::{Arc, Mutex, PoisonError};
use std::time::UNIX_EPOCH;

use molt_source_capture::host::{self, Entry, Host, HostFault, Kind};
use ruff_db::file_revision::FileRevision;
use ruff_db::system::walk_directory::WalkDirectoryBuilder;
use ruff_db::system::{
    DirectoryEntry, FileType, MemoryFileSystem, Metadata, System, SystemPath, SystemPathBuf,
    SystemVirtualPath, WhichError, WhichResult, WritableSystem,
};
use ruff_notebook::{Notebook, NotebookError};

/// The faults have the life of the database that this is a part of. Salsa keeps
/// an answer and does not ask again, so a fault must last as long. It cannot be
/// Salsa's own: a `System` gets no database to accumulate into, and a `File` has
/// one status for an absent path and for a refused one.
#[derive(Clone, Debug)]
pub(super) struct MoltSystem {
    cwd: SystemPathBuf,
    store: Store,
    faults: Arc<Mutex<BTreeMap<SystemPathBuf, HostFault>>>,
}

#[derive(Clone, Debug)]
pub(super) enum Store {
    Host,
    #[cfg(test)]
    Memory(tests::Memory),
}

impl Store {
    /// A pipe, a socket or a device supplies no module, as in CPython's finder.
    fn metadata(&self, path: &SystemPath) -> Host<Metadata> {
        let found = match self {
            Self::Host => host::metadata(path.as_std_path()),
            #[cfg(test)]
            Self::Memory(memory) => return memory.metadata(path),
        };
        let metadata = match found {
            Host::Present(metadata) => metadata,
            Host::Absent => return Host::Absent,
            Host::Fault(fault) => return Host::Fault(fault),
        };
        let file_type = match Kind::of(&metadata) {
            Kind::File => FileType::File,
            Kind::Directory => FileType::Directory,
            Kind::Other => return Host::Absent,
        };
        #[cfg(unix)]
        let permissions = Some(std::os::unix::fs::MetadataExt::mode(&metadata));
        #[cfg(not(unix))]
        let permissions = None;
        Host::of(path.as_std_path(), metadata.modified()).map(|time| {
            let revision = match time.duration_since(UNIX_EPOCH) {
                Ok(after) => after.as_nanos(),
                Err(before) => !before.duration().as_nanos(),
            };
            Metadata::new(FileRevision::new(revision), permissions, file_type)
        })
    }

    fn entries(&self, directory: &SystemPath) -> Host<Vec<Entry>> {
        match self {
            Self::Host => host::entries(directory.as_std_path()),
            #[cfg(test)]
            Self::Memory(memory) => memory.entries(directory),
        }
    }
}

impl MoltSystem {
    pub(super) fn new(cwd: SystemPathBuf, store: Store) -> Self {
        Self {
            cwd,
            store,
            faults: Arc::default(),
        }
    }

    pub(super) fn store(&self) -> &Store {
        &self.store
    }

    /// Why this database has no answer for `path`.
    pub(super) fn fault(&self, path: &SystemPath) -> Option<HostFault> {
        let path = SystemPath::absolute(path, &self.cwd);
        let faults = self.faults.lock().unwrap_or_else(PoisonError::into_inner);
        faults.get(&path).cloned()
    }

    pub(super) fn has_fault(&self) -> bool {
        let faults = self.faults.lock().unwrap_or_else(PoisonError::into_inner);
        !faults.is_empty()
    }

    /// The answer as Ruff takes it, after its fault is kept.
    fn told<T>(&self, path: &SystemPath, answer: Result<Option<T>, HostFault>) -> io::Result<T> {
        match answer {
            Ok(Some(value)) => Ok(value),
            Ok(None) => Err(io::ErrorKind::NotFound.into()),
            Err(fault) => {
                let path = SystemPath::absolute(path, &self.cwd);
                let mut faults = self.faults.lock().unwrap_or_else(PoisonError::into_inner);
                faults.insert(path, fault.clone());
                Err(fault.into())
            }
        }
    }
}

impl System for MoltSystem {
    fn path_metadata(&self, path: &SystemPath) -> io::Result<Metadata> {
        self.told(path, self.store.metadata(path).found())
    }

    /// Ruff lists only a path that it knows as a directory. One that is gone now
    /// changed during the build, so it is a fault too.
    fn read_directory<'a>(
        &'a self,
        path: &SystemPath,
    ) -> io::Result<Box<dyn Iterator<Item = io::Result<DirectoryEntry>> + 'a>> {
        let entries = self.store.entries(path).required(path.as_std_path());
        let entries = self.told(path, entries.map(Some))?;
        let directory = path.to_path_buf();
        Ok(Box::new(entries.into_iter().filter_map(move |entry| {
            let file_type = match entry.kind {
                Some(Kind::File) => FileType::File,
                Some(Kind::Directory) => FileType::Directory,
                None => FileType::Symlink,
                Some(Kind::Other) => return None,
            };
            // No module has a name that is not text.
            let path = directory.join(entry.name.to_str()?);
            Some(Ok(DirectoryEntry::new(path, file_type)))
        })))
    }

    fn canonicalize_path(&self, path: &SystemPath) -> io::Result<SystemPathBuf> {
        let physical = self.told(path, host::physical(path.as_std_path()).found())?;
        SystemPathBuf::from_path_buf(physical).map_err(|_| io::ErrorKind::InvalidData.into())
    }

    fn is_same_file(&self, first: &SystemPath, second: &SystemPath) -> io::Result<bool> {
        Ok(self.canonicalize_path(first)? == self.canonicalize_path(second)?)
    }

    fn read_to_string(&self, path: &SystemPath) -> io::Result<String> {
        self.told(path, host::read_text(path.as_std_path()).found())
    }

    fn current_directory(&self) -> &SystemPath {
        &self.cwd
    }

    // The search has no notebook, editor, command or settings.

    fn read_to_notebook(&self, _: &SystemPath) -> Result<Notebook, NotebookError> {
        Err(io::Error::from(io::ErrorKind::Unsupported).into())
    }

    fn read_virtual_path_to_string(&self, _: &SystemVirtualPath) -> io::Result<String> {
        Err(io::ErrorKind::Unsupported.into())
    }

    fn read_virtual_path_to_notebook(
        &self,
        _: &SystemVirtualPath,
    ) -> Result<Notebook, NotebookError> {
        Err(io::Error::from(io::ErrorKind::Unsupported).into())
    }

    fn which(&self, _: &str) -> WhichResult {
        Err(WhichError::CannotFindBinaryPath)
    }

    fn user_config_directory(&self) -> Option<SystemPathBuf> {
        None
    }

    fn cache_dir(&self) -> Option<SystemPathBuf> {
        None
    }

    fn walk_directory(&self, path: &SystemPath) -> WalkDirectoryBuilder {
        // Nothing walks a tree here, and this one is empty.
        MemoryFileSystem::new().walk_directory(path)
    }

    fn as_writable(&self) -> Option<&dyn WritableSystem> {
        None
    }

    fn as_any(&self) -> &dyn Any {
        self
    }

    fn as_any_mut(&mut self) -> &mut dyn Any {
        self
    }

    fn dyn_clone(&self) -> Box<dyn System> {
        Box::new(self.clone())
    }
}

#[cfg(test)]
pub(super) mod tests {
    use super::*;
    use std::collections::BTreeSet;

    /// Ruff's file system in memory, with paths that it refuses to say anything
    /// of. A refused path is also an unreadable entry of its directory.
    #[derive(Clone, Debug)]
    pub(in crate::filesystem) struct Memory {
        pub(in crate::filesystem) files: MemoryFileSystem,
        pub(in crate::filesystem) refused: Arc<Mutex<BTreeSet<SystemPathBuf>>>,
    }

    impl Memory {
        fn asked(&self, path: &SystemPath) -> io::Result<()> {
            match self.refused.lock().unwrap().contains(path) {
                true => Err(io::ErrorKind::PermissionDenied.into()),
                false => Ok(()),
            }
        }

        pub(super) fn metadata(&self, path: &SystemPath) -> Host<Metadata> {
            let found = self.asked(path).and_then(|()| self.files.metadata(path));
            Host::of(path.as_std_path(), found)
        }

        pub(super) fn entries(&self, directory: &SystemPath) -> Host<Vec<Entry>> {
            let names = self.files.read_directory(directory).map(|names| {
                names.map(|entry| {
                    let entry = entry?;
                    self.asked(entry.path())?;
                    Ok(Entry {
                        name: entry.path().file_name().unwrap().into(),
                        kind: Some(match entry.file_type().is_directory() {
                            true => Kind::Directory,
                            false => Kind::File,
                        }),
                    })
                })
            });
            host::listed(directory.as_std_path(), names)
        }
    }
}
