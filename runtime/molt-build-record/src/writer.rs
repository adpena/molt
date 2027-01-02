//! The record of a build that the compiler made without Python (HF-250).
//!
//! The build reads the file system through [`Reads`], or states there what a
//! stage of it read. So the record has each fact on which the program depends.
//! It also has the rows of the toolchain step's record: one check then answers
//! the whole build, and no process asks again if the compiler is current.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use molt_source_capture::SourceCapture;
use molt_source_capture::host::{self, Host, Kind};
use serde::{Deserialize, Serialize, Serializer};

use super::schema_generated::{MAX_BUILD_RECORD_BYTES, MissKind, StatToken};

/// Where a record is, and the request that it answers.
#[derive(Clone, Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct RecordName {
    pub record_path: PathBuf,
    pub key: [u8; 32],
}

/// Why a good build has no record. The next equal request builds again.
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
#[serde(tag = "kind", content = "detail", rename_all = "snake_case")]
pub enum Unrecorded {
    /// The input changed while the build used it.
    Changed(#[serde(serialize_with = "path_text")] PathBuf),
    /// The host does not say what is at the path.
    Unreadable {
        #[serde(serialize_with = "path_text")]
        path: PathBuf,
        error: String,
    },
    /// The path changed too short a time before the build, so an equal token
    /// does not prove an equal content.
    Recent(#[serde(serialize_with = "path_text")] PathBuf),
    /// The toolchain step wrote no record.
    Step,
    /// The linker does not list the files that it read.
    Linker,
    /// The record of the toolchain step is gone, or it does not hold together.
    StepRecord(#[serde(serialize_with = "path_text")] PathBuf),
    /// Another build published at the place of this product.
    Product(#[serde(serialize_with = "path_text")] PathBuf),
    /// The record would be larger than the reader takes.
    Size,
    /// The reader takes no path of this length.
    Path(#[serde(serialize_with = "path_text")] PathBuf),
    /// The reader takes no paths of this length in sum.
    Paths,
    /// The host has no port of the record's checks (HF-1040).
    Platform,
    /// The host did not take the file of the record.
    Write(String),
}

impl std::fmt::Display for Unrecorded {
    fn fmt(&self, out: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Changed(path) => {
                write!(out, "input changed during the build: {}", path.display())
            }
            Self::Unreadable { path, error } => {
                write!(out, "cannot read {}: {error}", path.display())
            }
            Self::Recent(path) => write!(
                out,
                "{} changed less than {} s before the build",
                path.display(),
                RACY_WINDOW.as_secs()
            ),
            Self::Step => write!(out, "the toolchain step has no record"),
            Self::Linker => write!(out, "the linker does not list the files that it read"),
            Self::StepRecord(path) => write!(
                out,
                "the record of the toolchain step does not hold: {}",
                path.display()
            ),
            Self::Product(path) => write!(out, "lost product {}", path.display()),
            Self::Size => write!(
                out,
                "the record has more than {MAX_BUILD_RECORD_BYTES} bytes"
            ),
            Self::Path(path) => write!(out, "a record cannot hold the path {}", path.display()),
            Self::Paths => write!(out, "the paths of the record have too many bytes in sum"),
            Self::Platform => write!(out, "this host has no check of a record (HF-1040)"),
            Self::Write(error) => write!(out, "cannot write the record: {error}"),
        }
    }
}

/// A path in a reply. JSON is text, and a path that is not text must not lose
/// the reply that names it.
pub fn path_text<S: Serializer>(path: &Path, encoder: S) -> Result<S::Ok, S::Error> {
    encoder.serialize_str(&path.to_string_lossy())
}

/// What a lookup of a path gave. One path has one answer, with each fact that a
/// reader took from it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Found {
    Absent,
    Present {
        kind: Kind,
        /// The path without a link in it. None: no reader asked for it.
        physical: Option<PathBuf>,
    },
}

impl Found {
    pub fn of(kind: Kind) -> Self {
        Self::Present {
            kind,
            physical: None,
        }
    }

    /// Both answers as one. None: one of them is not true now.
    fn joined(self, other: Self) -> Option<Self> {
        match (self, other) {
            (Self::Absent, Self::Absent) => Some(Self::Absent),
            (
                Self::Present { kind, physical },
                Self::Present {
                    kind: other,
                    physical: again,
                },
            ) => {
                let is_same = kind == other
                    && (physical.as_ref())
                        .zip(again.as_ref())
                        .is_none_or(|(held, found)| held == found);
                is_same.then(|| Self::Present {
                    kind,
                    physical: physical.or(again),
                })
            }
            _ => None,
        }
    }
}

/// A file or a directory that is there.
pub struct Place {
    /// The path without a link in it.
    pub physical: PathBuf,
    pub kind: Kind,
}

/// A content that changed this short a time before the build began can change
/// again with an equal token, because a file system rounds its times. The rule
/// is that of `docs/design/build_early_cutoff.md`.
const RACY_WINDOW: Duration = Duration::from_secs(2);

/// A file whose bytes the build used.
struct FileRead {
    sha256: [u8; 32],
    /// The token of the handle that gave the bytes. One of a later time would
    /// join another content to this digest. A host without a port of the record's
    /// checks has none (HF-1040).
    #[cfg(unix)]
    token: Option<StatToken>,
}

/// Why no record answers a request: the first row that does not hold.
#[derive(Debug, Serialize)]
pub struct Unanswered {
    #[serde(serialize_with = "miss_name")]
    kind: MissKind,
    #[serde(skip_serializing_if = "Option::is_none")]
    path: Option<String>,
}

fn miss_name<S: Serializer>(kind: &MissKind, encoder: S) -> Result<S::Ok, S::Error> {
    encoder.collect_str(&format_args!("{kind:?}"))
}

/// What a build reported.
pub struct Answer {
    pub reply: String,
    /// The texts that it printed to stderr. Who gives the answer prints them.
    pub warnings: Vec<String>,
}

/// What the build of an equal request reported, if each input and each product
/// is what that build left.
pub fn answer(record: &RecordName, cwd: &Path) -> Result<Answer, Unanswered> {
    #[cfg(unix)]
    return super::reader::check_own(&record.record_path, &record.key, cwd).map_err(|miss| {
        Unanswered {
            kind: miss.kind,
            path: miss.path.map(|path| path.to_string_lossy().into_owned()),
        }
    });
    #[cfg(not(unix))]
    {
        let _ = (record, cwd);
        Err(Unanswered {
            kind: MissKind::NoRecord,
            path: None,
        })
    }
}

/// What one build read. It exists before the first read.
pub struct Reads {
    began: SystemTime,
    files: BTreeMap<PathBuf, FileRead>,
    /// What a tool of the build read. Its content was never in this process.
    tool_files: BTreeMap<PathBuf, StatToken>,
    directories: BTreeMap<PathBuf, StatToken>,
    /// An exact lookup compares the name with the directory's entry, also on a
    /// file system that folds case.
    lookups: BTreeMap<(PathBuf, bool), Found>,
    steps: Vec<RecordName>,
    /// The first read that no record can hold.
    refusal: Option<Unrecorded>,
}

impl Default for Reads {
    fn default() -> Self {
        Self {
            began: SystemTime::now(),
            files: BTreeMap::new(),
            tool_files: BTreeMap::new(),
            directories: BTreeMap::new(),
            lookups: BTreeMap::new(),
            steps: Vec::new(),
            refusal: None,
        }
    }
}

impl Reads {
    pub fn refuse(&mut self, cause: Unrecorded) {
        self.refusal.get_or_insert(cause);
    }

    pub fn file(&mut self, capture: &SourceCapture) {
        let sha256 = *capture.sha256();
        let read = FileRead {
            sha256,
            #[cfg(unix)]
            token: super::reader::capture_token(capture),
        };
        let held = self.files.entry(capture.path().to_owned());
        if held.or_insert(read).sha256 != sha256 {
            self.changed(capture.path());
        }
    }

    /// A file that a tool read. `before` is its generation when the tool
    /// started, if the build knew the file then.
    pub fn tool_file(&mut self, path: &Path, before: Option<&StatToken>) {
        let Some(token) = generation(path) else {
            return self.unreadable(path, &"it has no generation");
        };
        if self.is_settled(&token) {
            self.tool_files.insert(path.to_owned(), token);
        } else if before != Some(&token) {
            self.refuse(Unrecorded::Recent(path.to_owned()));
        } else {
            // A new file, and the tool did not see another one. The digest binds
            // the content that a later write with an equal token would change.
            match SourceCapture::read(path) {
                Ok((capture, _)) => self.file(&capture),
                Err(error) => self.unreadable(path, &error),
            }
        }
    }

    /// If the token proves its content: no later write can have an equal one.
    fn is_settled(&self, token: &StatToken) -> bool {
        self.began
            .checked_sub(RACY_WINDOW)
            .and_then(|limit| limit.duration_since(UNIX_EPOCH).ok())
            .is_some_and(|limit| i128::from(token.ctime_ns) < limit.as_nanos() as i128)
    }

    /// What is no file and no directory is no input, and a record cannot hold it.
    pub fn lookup(&mut self, path: &Path, exact: bool, found: Found) {
        if matches!(
            found,
            Found::Present {
                kind: Kind::Other,
                ..
            }
        ) {
            return self.unreadable(path, &"it is no file and no directory");
        }
        let key = (path.to_owned(), exact);
        let found = match self.lookups.remove(&key) {
            Some(held) => held.joined(found),
            None => Some(found),
        };
        match found {
            Some(found) => {
                self.lookups.insert(key, found);
            }
            None => self.changed(path),
        }
    }

    /// The step that provided a part of the toolchain, by its own record.
    pub fn step(&mut self, record: Option<RecordName>) {
        match record {
            Some(record) => self.steps.push(record),
            None => self.refuse(Unrecorded::Step),
        }
    }

    fn changed(&mut self, path: &Path) {
        self.refuse(Unrecorded::Changed(path.to_owned()));
    }

    pub fn unreadable(&mut self, path: &Path, error: &dyn std::fmt::Display) {
        self.refuse(Unrecorded::Unreadable {
            path: path.to_owned(),
            error: error.to_string(),
        });
    }

    /// The content of a file.
    pub fn read(&mut self, path: &Path) -> Host<Vec<u8>> {
        let read = Host::of(path, SourceCapture::read(path));
        match &read {
            Host::Present(_) => {}
            Host::Absent => self.lookup(path, false, Found::Absent),
            Host::Fault(fault) => self.unreadable(path, fault),
        }
        read.map(|(capture, bytes)| {
            self.file(&capture);
            bytes
        })
    }

    /// What a path names, and where that is.
    pub fn look(&mut self, path: &Path) -> Host<Place> {
        let place = match host::physical(path) {
            Host::Present(physical) => host::kind(&physical).map(|kind| Place { physical, kind }),
            Host::Absent => Host::Absent,
            Host::Fault(fault) => Host::Fault(fault),
        };
        match &place {
            Host::Present(Place { physical, kind }) => {
                let physical = Some(physical.clone());
                self.lookup(
                    path,
                    false,
                    Found::Present {
                        kind: *kind,
                        physical,
                    },
                );
            }
            Host::Absent => self.lookup(path, false, Found::Absent),
            Host::Fault(fault) => self.unreadable(path, fault),
        }
        place
    }

    /// The names in a directory. Its token is from before the read, so a later
    /// change of the names is a miss.
    pub fn names(&mut self, directory: &Path) -> Host<Vec<std::ffi::OsString>> {
        match generation(directory) {
            Some(token) => {
                let held = self.directories.entry(directory.to_owned());
                if *held.or_insert_with(|| token.clone()) != token {
                    self.changed(directory);
                }
            }
            None => self.unreadable(directory, &"it has no generation"),
        }
        host::entries(directory).map(|all| all.into_iter().map(|entry| entry.name).collect())
    }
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
pub struct Product {
    path: PathBuf,
    token: Option<StatToken>,
}

impl Product {
    /// `made` is the generation before the rename that published the file. If
    /// another build published here since then, this one has no product.
    pub fn new(path: PathBuf, made: Option<StatToken>) -> Self {
        // A record names each file by its full path, or this is no product of one.
        let Ok(path) = std::path::absolute(&path) else {
            return Self { path, token: None };
        };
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
    /// `report`, if there is one, and always `warnings`.
    pub fn encode(
        self,
        key: &[u8; 32],
        cwd: &Path,
        products: &[Product],
        report: Option<String>,
        warnings: &[String],
    ) -> Result<Vec<u8>, Unrecorded> {
        #[cfg(unix)]
        return encoding::encode(self, key, cwd, products, report, warnings);
        #[cfg(not(unix))]
        {
            let _ = (self, key, cwd, products, report, warnings);
            Err(Unrecorded::Platform)
        }
    }
}

#[cfg(unix)]
mod encoding {
    use std::collections::HashMap;
    use std::ffi::OsString;
    use std::os::unix::ffi::{OsStrExt, OsStringExt};

    use serde_bytes::{ByteArray, ByteBuf};

    use super::super::reader::{EntryNames, PathRefusal, now_ns, open_record, path_lengths};
    use super::super::realpath::{ProbeMemo, ProbeOutcome, resolved_probe};
    use super::super::schema_generated::{
        BuildRecord, DirectoryRow, FileRow, FileValidation, ListingRow, NO_PATH, PathNode,
        ProbeKind, ProbeRow, ProductRow, SCHEMA_DIGEST,
    };
    use super::*;

    // `mode_t` has 16 bits on macOS and 32 on Linux.
    const FILE_TYPE: u32 = libc::S_IFMT as _;
    const REGULAR: u32 = libc::S_IFREG as _;
    const DIRECTORY: u32 = libc::S_IFDIR as _;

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

        fn path(&self, mut index: usize) -> PathBuf {
            let mut names = vec![self.nodes[index].name.as_slice()];
            while self.nodes[index].parent != NO_PATH {
                index = self.nodes[index].parent as usize;
                names.push(self.nodes[index].name.as_slice());
            }
            names.reverse();
            OsString::from_vec(names.join(&b'/')).into()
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
        warnings: &[String],
    ) -> Result<Vec<u8>, Unrecorded> {
        if let Some(cause) = reads.refusal {
            return Err(cause);
        }
        let mut rows = Rows::default();
        for step in &reads.steps {
            rows.step(step)?;
        }
        for (path, read) in &reads.files {
            let token = read
                .token
                .clone()
                .ok_or_else(|| Unrecorded::Changed(path.clone()))?;
            rows.files.push(FileRow {
                path: rows.paths.intern(path.as_os_str().as_bytes()),
                validation: if reads.is_settled(&token) {
                    FileValidation::Metadata
                } else {
                    FileValidation::Checksum
                },
                token,
                sha256: Some(ByteArray::new(read.sha256)),
            });
        }
        for (path, token) in &reads.tool_files {
            rows.files.push(FileRow {
                path: rows.paths.intern(path.as_os_str().as_bytes()),
                token: token.clone(),
                validation: FileValidation::Metadata,
                sha256: None,
            });
        }
        for (path, token) in &reads.directories {
            // A directory has no digest that can take the token's place.
            if !reads.is_settled(token) {
                return Err(Unrecorded::Recent(path.clone()));
            }
            let token = token.clone();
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
                    token: token.ok_or_else(|| Unrecorded::Product(path.clone()))?,
                })
            })
            .collect::<Result<Vec<_>, Unrecorded>>()?;
        let output = products.first().expect("a build has a product").clone();
        unique(&mut rows.files, |row| row.path);
        unique(&mut rows.directories, |row| row.path);
        unique(&mut rows.probes, |row| row.path);
        unique(&mut rows.listings, |row| row.path);
        path_lengths(&rows.paths.nodes).map_err(|refusal| match refusal {
            PathRefusal::Path(index) => Unrecorded::Path(rows.paths.path(index)),
            PathRefusal::Sum => Unrecorded::Paths,
        })?;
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
            maintained_at_ns: rows.maintained_at_ns.unwrap_or_else(now_ns),
            result_json: report,
            warnings: warnings.to_vec(),
            late_tir: None,
        };
        let bytes =
            rmp_serde::to_vec(&record).map_err(|error| Unrecorded::Write(error.to_string()))?;
        if bytes.len() > MAX_BUILD_RECORD_BYTES as usize {
            return Err(Unrecorded::Size);
        }
        Ok(bytes)
    }

    impl Rows {
        /// Take what a step read. What it published is an input of this build.
        /// Its tokens are from before this build used it, so a change since
        /// then is a miss.
        fn step(&mut self, step: &RecordName) -> Result<(), Unrecorded> {
            let broken = || Unrecorded::StepRecord(step.record_path.clone());
            let (certificate, _, _) =
                open_record(&step.record_path, &step.key, None, false).map_err(|_| broken())?;
            let record = certificate.record;
            let mut places = Vec::with_capacity(record.paths.len());
            for node in &record.paths {
                let parent = match node.parent {
                    NO_PATH => NO_PATH,
                    parent => places[parent as usize],
                };
                places.push(self.paths.child(parent, &node.name));
            }
            let place = |path: u32| places.get(path as usize).copied().ok_or_else(broken);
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
        ) -> Result<(), Unrecorded> {
            let cwd = cwd.as_os_str().as_bytes();
            let mut memo = ProbeMemo::default();
            let mut names = EntryNames::default();
            for ((path, exact), found) in lookups {
                let bytes = path.as_os_str().as_bytes();
                let index = self.paths.intern(bytes);
                let node = &self.paths.nodes[index as usize];
                let resolved = match resolved_probe(node, bytes, cwd, &mut memo) {
                    ProbeOutcome::Absent => None,
                    ProbeOutcome::Failed(_) => return Err(Unrecorded::Changed(path.clone())),
                    ProbeOutcome::Resolved { path, file_type } => Some((path.to_vec(), file_type)),
                };
                let holds = match (found, &resolved) {
                    (Found::Absent, None) => true,
                    // Another spelling of the name satisfies `stat`.
                    (Found::Absent, Some(_)) => {
                        *exact && names.contains(node.parent, path) == Some(false)
                    }
                    (Found::Present { kind, physical }, Some((now, file_type))) => {
                        let file_type = file_type & FILE_TYPE;
                        let is_kind = match kind {
                            Kind::File => file_type == REGULAR,
                            Kind::Directory => file_type == DIRECTORY,
                            Kind::Other => false,
                        };
                        let is_there = (physical.as_ref())
                            .is_none_or(|physical| physical.as_os_str().as_bytes() == now);
                        is_kind && is_there
                    }
                    (Found::Present { .. }, None) => false,
                };
                if !holds {
                    return Err(Unrecorded::Changed(path.clone()));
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

#[cfg(all(test, unix))]
#[test]
fn a_file_keeps_the_token_of_its_read_and_a_new_one_proves_nothing() {
    let path = std::env::temp_dir().join(format!("molt-read-{}", std::process::id()));
    std::fs::write(&path, "first").unwrap();
    let mut reads = Reads::default();
    assert_eq!(
        reads.read(&path).found().unwrap().as_deref(),
        Some(&b"first"[..])
    );
    let read = generation(&path);
    std::fs::write(&path, "another content").unwrap();
    let token = reads.files[&path].token.clone();
    assert_eq!(token, read);
    assert_ne!(token, generation(&path));
    std::fs::remove_file(&path).unwrap();
    let token = token.unwrap();
    assert!(!reads.is_settled(&token));
    reads.began += RACY_WINDOW * 2;
    assert!(reads.is_settled(&token));
}

/// A reader takes no path that a host call cannot take, so a record with one is no record.
#[cfg(all(test, unix))]
#[test]
fn a_record_has_no_path_that_its_reader_refuses() {
    let limit = libc::PATH_MAX as usize;
    let encode = |paths: &[PathBuf]| {
        let mut reads = Reads::default();
        for path in paths {
            reads.lookup(path, false, Found::Absent);
        }
        let product = Product {
            path: PathBuf::from("/out"),
            token: generation(Path::new("/")),
        };
        reads.encode(&[0; 32], Path::new("/"), &[product], None, &[])
    };
    let path = |length: usize| Path::new("/").join("a".repeat(length - 1));
    assert!(encode(&[path(limit - 1)]).is_ok());
    let long = path(limit);
    let encoded = encode(std::slice::from_ref(&long));
    assert!(matches!(encoded, Err(Unrecorded::Path(named)) if named == long));
    // Each of these is good, and the sum is not.
    let directory = path(limit - 10);
    let count = super::reader::MAX_PATH_BYTES / (limit - 10) + 1;
    let many: Vec<_> = (0..count)
        .map(|index| directory.join(format!("{index:06}")))
        .collect();
    assert!(encode(&many[..1]).is_ok());
    assert!(matches!(encode(&many), Err(Unrecorded::Paths)));
}
