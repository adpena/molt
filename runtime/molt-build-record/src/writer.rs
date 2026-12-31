//! The record of a build that the compiler made without Python (HF-250).
//!
//! The build reads the file system through [`Reads`], or states there what a
//! stage of it read. So the record has each fact on which the program depends.
//! It also has the rows of the toolchain step's record: one check then answers
//! the whole build, and no process asks again if the compiler is current.

use std::collections::BTreeMap;
use std::io;
use std::path::{Path, PathBuf};

use serde::Deserialize;
use sha2::{Digest, Sha256};

use super::schema_generated::StatToken;

/// Where a record is, and the request that it answers.
#[derive(Clone, Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct RecordName {
    pub record_path: PathBuf,
    pub key: [u8; 32],
}

/// What a lookup of a path gave.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Found {
    Absent,
    File,
    Directory,
    /// The physical path.
    At(PathBuf),
}

/// What one build read.
#[derive(Default)]
pub struct Reads {
    /// The digest is of the bytes that the build used.
    files: BTreeMap<PathBuf, [u8; 32]>,
    directories: BTreeMap<PathBuf, StatToken>,
    /// An exact lookup compares the name with the directory's entry, also on a
    /// file system that folds case.
    lookups: BTreeMap<(PathBuf, bool), Found>,
    steps: Vec<RecordName>,
    /// The first read that no record can hold.
    refusal: Option<String>,
}

impl Reads {
    pub fn refuse(&mut self, cause: impl Into<String>) {
        self.refusal.get_or_insert_with(|| cause.into());
    }

    pub fn file(&mut self, path: &Path, sha256: [u8; 32]) {
        if *self.files.entry(path.to_owned()).or_insert(sha256) != sha256 {
            self.changed(path);
        }
    }

    pub fn lookup(&mut self, path: &Path, exact: bool, found: Found) {
        let key = (path.to_owned(), exact);
        if *self.lookups.entry(key).or_insert_with(|| found.clone()) != found {
            self.changed(path);
        }
    }

    /// The step that provided a part of the toolchain, by its own record.
    pub fn step(&mut self, record: Option<RecordName>) {
        match record {
            Some(record) => self.steps.push(record),
            None => self.refuse("the toolchain step has no record"),
        }
    }

    fn changed(&mut self, path: &Path) {
        self.refuse(changed(path));
    }

    /// The content of a file. None: there is no file.
    pub fn read(&mut self, path: &Path) -> io::Result<Option<Vec<u8>>> {
        match std::fs::read(path) {
            Ok(bytes) => {
                self.file(path, Sha256::digest(&bytes).into());
                Ok(Some(bytes))
            }
            Err(error) if is_absent(&error) => {
                self.lookup(path, false, Found::Absent);
                Ok(None)
            }
            Err(error) => {
                self.refuse(format!("cannot read {}: {error}", path.display()));
                Err(error)
            }
        }
    }

    /// The physical path of a file or a directory. None: there is nothing.
    pub fn look(&mut self, path: &Path) -> io::Result<Option<PathBuf>> {
        match path.canonicalize() {
            Ok(physical) => {
                self.lookup(path, false, Found::At(physical.clone()));
                Ok(Some(physical))
            }
            Err(error) if is_absent(&error) => {
                self.lookup(path, false, Found::Absent);
                Ok(None)
            }
            Err(error) => {
                self.refuse(format!("cannot look up {}: {error}", path.display()));
                Err(error)
            }
        }
    }

    /// The names in a directory. Its token is from before the read, so a later
    /// change of the names is a miss.
    pub fn names(&mut self, directory: &Path) -> io::Result<Vec<std::ffi::OsString>> {
        match generation(directory) {
            Some(token) => {
                let held = self.directories.entry(directory.to_owned());
                if *held.or_insert_with(|| token.clone()) != token {
                    self.changed(directory);
                }
            }
            None => self.refuse(format!("no generation of {}", directory.display())),
        }
        std::fs::read_dir(directory)?
            .map(|entry| Ok(entry?.file_name()))
            .collect()
    }
}

fn changed(path: &Path) -> String {
    format!("input changed during the build: {}", path.display())
}

/// As the check of a record sees it: `ENOTDIR` is also an absent path.
fn is_absent(error: &io::Error) -> bool {
    matches!(
        error.kind(),
        io::ErrorKind::NotFound | io::ErrorKind::NotADirectory
    )
}

/// The generation of a file or a directory, where the host has a port.
pub fn generation(path: &Path) -> Option<StatToken> {
    #[cfg(unix)]
    return super::reader::stat_token(path);
    #[cfg(not(unix))]
    {
        let _ = path;
        None
    }
}

/// One published file of the build.
// No record of a Windows build has a row yet (HF-1040).
#[cfg_attr(not(unix), allow(dead_code))]
pub struct Product {
    path: PathBuf,
    token: Option<StatToken>,
}

impl Product {
    /// `made` is the generation before the rename that published the file. If
    /// another build published here since then, this one has no product.
    pub fn new(path: PathBuf, made: Option<StatToken>) -> Self {
        // A record names each file by its full path.
        let path = std::path::absolute(&path).unwrap_or(path);
        let token = generation(&path).zip(made).and_then(|(token, made)| {
            // A rename can change only the time of the inode's own change.
            let same = StatToken {
                ctime_ns: token.ctime_ns,
                ..made
            };
            (same == token).then_some(token)
        });
        Self { path, token }
    }
}

impl Reads {
    /// The record for `key`. Its first product is the output. A hit prints
    /// `report`, if there is one.
    pub fn encode(
        self,
        key: &[u8; 32],
        cwd: &Path,
        products: &[Product],
        report: Option<String>,
    ) -> Result<Vec<u8>, String> {
        #[cfg(unix)]
        return encoding::encode(self, key, cwd, products, report);
        #[cfg(not(unix))]
        {
            let _ = (self, key, cwd, products, report);
            Err("Windows stat and realpath checks are pending (HF-1040)".into())
        }
    }
}

#[cfg(unix)]
mod encoding {
    use std::collections::HashMap;
    use std::os::unix::ffi::OsStrExt;

    use serde_bytes::{ByteArray, ByteBuf};

    use super::super::reader::{EntryNames, open_record};
    use super::super::realpath::{ProbeMemo, ProbeOutcome, resolved_probe};
    use super::super::schema_generated::{
        BuildRecord, DirectoryRow, FileRow, FileValidation, ListingRow, MAX_BUILD_RECORD_BYTES,
        NO_PATH, PathNode, ProbeKind, ProbeRow, ProductRow, SCHEMA_DIGEST,
    };
    use super::*;

    const FILE_TYPE: u32 = libc::S_IFMT as u32;
    const REGULAR: u32 = libc::S_IFREG as u32;
    const DIRECTORY: u32 = libc::S_IFDIR as u32;

    /// Paths as parent-linked components, each once.
    #[derive(Default)]
    struct PathTable {
        nodes: Vec<PathNode>,
        index: HashMap<(u32, Vec<u8>), u32>,
    }

    impl PathTable {
        fn child(&mut self, parent: u32, name: &[u8]) -> u32 {
            *self
                .index
                .entry((parent, name.to_vec()))
                .or_insert_with(|| {
                    self.nodes.push(PathNode {
                        parent,
                        name: ByteBuf::from(name.to_vec()),
                    });
                    (self.nodes.len() - 1) as u32
                })
        }

        fn intern(&mut self, path: &[u8]) -> u32 {
            path.split(|&byte| byte == b'/')
                .fold(NO_PATH, |parent, name| self.child(parent, name))
        }
    }

    #[derive(Default)]
    struct Rows {
        paths: PathTable,
        files: Vec<FileRow>,
        directories: Vec<DirectoryRow>,
        probes: Vec<ProbeRow>,
        listings: Vec<ListingRow>,
        use_stamp: Option<ByteBuf>,
        maintained_at_ns: Option<i64>,
    }

    /// One row of each fact, in the order of the paths. Two steps of one
    /// toolchain read the same compiler.
    fn unique<T: PartialEq>(rows: &mut Vec<T>, path: impl Fn(&T) -> u32) {
        rows.sort_by_key(path);
        rows.dedup();
    }

    pub(super) fn encode(
        reads: Reads,
        key: &[u8; 32],
        cwd: &Path,
        products: &[Product],
        report: Option<String>,
    ) -> Result<Vec<u8>, String> {
        if let Some(cause) = reads.refusal {
            return Err(cause);
        }
        let mut rows = Rows::default();
        for step in &reads.steps {
            rows.step(step)?;
        }
        for (path, sha256) in &reads.files {
            rows.files.push(FileRow {
                path: rows.paths.intern(path.as_os_str().as_bytes()),
                token: generation(path).ok_or_else(|| changed(path))?,
                validation: FileValidation::Checksum,
                sha256: Some(ByteArray::new(*sha256)),
            });
        }
        for (path, token) in reads.directories {
            let path = rows.paths.intern(path.as_os_str().as_bytes());
            rows.directories.push(DirectoryRow { path, token });
        }
        rows.probes(&reads.lookups, cwd)?;
        let products = products
            .iter()
            .map(|product| {
                let token = product.token.clone();
                let path = &product.path;
                Ok(ProductRow {
                    path: rows.paths.intern(path.as_os_str().as_bytes()),
                    token: token.ok_or_else(|| format!("lost product {}", path.display()))?,
                })
            })
            .collect::<Result<Vec<_>, String>>()?;
        let output = products.first().ok_or("the build has no product")?.clone();
        unique(&mut rows.files, |row| row.path);
        unique(&mut rows.directories, |row| row.path);
        unique(&mut rows.probes, |row| row.path);
        unique(&mut rows.listings, |row| row.path);
        let record = BuildRecord {
            schema_digest: ByteArray::new(SCHEMA_DIGEST),
            key: ByteArray::new(*key),
            paths: rows.paths.nodes,
            output: output.path,
            output_token: output.token,
            consumer: output.path,
            products,
            files: rows.files,
            directories: rows.directories,
            probes: rows.probes,
            listings: rows.listings,
            use_stamp: rows.use_stamp,
            maintained_at_ns: rows
                .maintained_at_ns
                .ok_or("the build names no toolchain step")?,
            result_json: report,
            late_tir: None,
        };
        let bytes = rmp_serde::to_vec(&record).map_err(|error| error.to_string())?;
        if bytes.len() > MAX_BUILD_RECORD_BYTES as usize {
            return Err(format!(
                "the record has more than {MAX_BUILD_RECORD_BYTES} bytes"
            ));
        }
        Ok(bytes)
    }

    impl Rows {
        /// Take what a step read. What it published is an input of this build.
        /// Its tokens are from before this build used it, so a change since
        /// then is a miss.
        fn step(&mut self, step: &RecordName) -> Result<(), String> {
            let (certificate, _, _) = open_record(&step.record_path, &step.key, None, false)
                .map_err(|miss| format!("the toolchain step has no record: {:?}", miss.kind))?;
            let record = certificate.record;
            let mut places = Vec::with_capacity(record.paths.len());
            for node in &record.paths {
                let parent = match node.parent {
                    NO_PATH => NO_PATH,
                    parent => places[parent as usize],
                };
                places.push(self.paths.child(parent, &node.name));
            }
            let place = |path: u32| {
                places
                    .get(path as usize)
                    .copied()
                    .ok_or("the record of the toolchain step names no path")
            };
            for row in record.products {
                self.files.push(FileRow {
                    path: place(row.path)?,
                    token: row.token,
                    validation: FileValidation::Metadata,
                    sha256: None,
                });
            }
            for row in record.files {
                let path = place(row.path)?;
                self.files.push(FileRow { path, ..row });
            }
            for row in record.directories {
                let path = place(row.path)?;
                self.directories.push(DirectoryRow { path, ..row });
            }
            for row in record.probes {
                self.probes.push(ProbeRow {
                    path: place(row.path)?,
                    target: match row.target {
                        NO_PATH => NO_PATH,
                        target => place(target)?,
                    },
                    ..row
                });
            }
            for row in record.listings {
                let path = place(row.path)?;
                self.listings.push(ListingRow { path, ..row });
            }
            self.use_stamp = self.use_stamp.take().or(record.use_stamp);
            // The step runs the maintenance that this build does not.
            let at = record.maintained_at_ns;
            self.maintained_at_ns = Some(self.maintained_at_ns.map_or(at, |held| held.min(at)));
            Ok(())
        }

        /// Look again at each path. The record then has what the check will
        /// see, and a path that changed since its use gives no record.
        fn probes(
            &mut self,
            lookups: &BTreeMap<(PathBuf, bool), Found>,
            cwd: &Path,
        ) -> Result<(), String> {
            let cwd = cwd.as_os_str().as_bytes();
            let mut memo = ProbeMemo::default();
            let mut names = EntryNames::default();
            for ((path, exact), found) in lookups {
                let bytes = path.as_os_str().as_bytes();
                let index = self.paths.intern(bytes);
                let node = &self.paths.nodes[index as usize];
                let resolved = match resolved_probe(node, bytes, cwd, &mut memo) {
                    ProbeOutcome::Absent => None,
                    ProbeOutcome::Failed(_) => return Err(changed(path)),
                    ProbeOutcome::Resolved { path, file_type } => Some((path.to_vec(), file_type)),
                };
                let holds = match (found, &resolved) {
                    (Found::Absent, None) => true,
                    // Another spelling of the name satisfies `stat`.
                    (Found::Absent, Some(_)) => {
                        *exact && names.contains(node.parent, path) == Some(false)
                    }
                    (Found::File, Some((_, kind))) => kind & FILE_TYPE == REGULAR,
                    (Found::Directory, Some((_, kind))) => kind & FILE_TYPE == DIRECTORY,
                    (Found::At(physical), Some((now, _))) => physical.as_os_str().as_bytes() == now,
                    (_, None) => false,
                };
                if !holds {
                    return Err(changed(path));
                }
                let resolved = resolved.filter(|_| *found != Found::Absent);
                self.probes.push(match resolved {
                    None => ProbeRow {
                        path: index,
                        kind: if *exact {
                            ProbeKind::EntryAbsent
                        } else {
                            ProbeKind::Absent
                        },
                        errno: 0,
                        target: NO_PATH,
                        file_type: 0,
                    },
                    Some((target, file_type)) => ProbeRow {
                        path: index,
                        kind: if *exact {
                            ProbeKind::EntryResolved
                        } else {
                            ProbeKind::Resolved
                        },
                        errno: 0,
                        target: self.paths.intern(&target),
                        file_type,
                    },
                });
            }
            Ok(())
        }
    }
}
