//! The build-record check: "this invocation's record still holds" (HF-250).
//!
//! This is the one implementation of the check (invariant I1). Python writes a
//! record after an eligible build; the native launcher reads it here before any
//! Python process starts. A hit needs every row to hold; the lowest changed row
//! decides the miss, independent of thread timing (I5).

use std::collections::BTreeMap;
use std::fs::{self, File, Metadata, OpenOptions};
use std::io::{self, Cursor, Read};
use std::os::unix::ffi::{OsStrExt, OsStringExt};
use std::os::unix::fs::{MetadataExt, OpenOptionsExt};
use std::path::{Component, Path, PathBuf};
use std::sync::atomic::{AtomicU32, Ordering};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use serde::{Deserialize, Serialize};
use serde_json::Value;
use sha2::{Digest, Sha256};

use super::native_run::{NativeRunHit, NativeRunPlan, PublishedBuildCertificate};
use super::publication::publication_residue;
use super::realpath::{LstatMemo, ProbeOutcome, resolved_probe};
use super::schema_generated::{
    BuildRecord, EntryKind, FileValidation, ListingEntry, MAINTENANCE_INTERVAL_NS,
    MAX_BUILD_RECORD_BYTES, MissKind, NO_PATH, ProbeKind, ProbeRow, RECORD_REFRESH_INTERVAL_NS,
    SCHEMA_DIGEST, StatToken,
};

/// A current record: what the success line names, and the environment stamp
/// a hit renews.
#[derive(Debug, PartialEq, Eq)]
pub struct Hit {
    pub consumer: PathBuf,
    pub quiet: bool,
    pub result_json: Option<String>,
    pub use_stamp: Option<PathBuf>,
    pub native_run: Option<Box<NativeRunHit>>,
    pub publication: Option<Box<PublishedBuildCertificate>>,
}

/// Why a record does not hold: the first failing check, and its path.
#[derive(Debug, PartialEq, Eq)]
pub struct Miss {
    pub kind: MissKind,
    pub path: Option<PathBuf>,
}

#[derive(Debug, PartialEq, Eq)]
pub enum Verdict {
    Hit(Hit),
    Miss(Miss),
}

fn miss(kind: MissKind, path: Option<&Path>) -> Verdict {
    Verdict::Miss(Miss::at(kind, path))
}

impl Miss {
    fn at(kind: MissKind, path: Option<&Path>) -> Self {
        Self {
            kind,
            path: path.map(Path::to_path_buf),
        }
    }
}

/// The token of `path`, following links (`molt.input_report.stat_token`).
pub fn stat_token(path: &Path) -> Option<StatToken> {
    metadata_token(&fs::metadata(path).ok()?)
}

fn metadata_token(metadata: &Metadata) -> Option<StatToken> {
    if metadata.ino() == 0 {
        return None;
    }
    Some(StatToken {
        inode_hi: 0,
        inode_lo: metadata.ino(),
        mode: metadata.mode(),
        size: metadata.size(),
        mtime_ns: metadata.mtime() * 1_000_000_000 + metadata.mtime_nsec(),
        ctime_ns: metadata.ctime() * 1_000_000_000 + metadata.ctime_nsec(),
    })
}

fn open_regular(path: &Path) -> io::Result<File> {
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
    token: StatToken,
    device: u64,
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
            None => open_regular(path),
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
        let token = metadata_token(&initial).ok_or_else(changed)?;
        let mut bytes = Vec::new();
        let mut reader = file.take(token.size.saturating_add(1));
        reader.read_to_end(&mut bytes)?;
        let device = initial.dev();
        let same = |metadata: Metadata| {
            metadata.dev() == device && metadata_token(&metadata).as_ref() == Some(&token)
        };
        if bytes.len() as u64 != token.size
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
                token,
                device,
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
        self.current(&self.path)
    }

    fn current(&self, path: &Path) -> bool {
        Self::path_metadata(path, self.root()).is_ok_and(|metadata| {
            metadata.dev() == self.device && metadata_token(&metadata).as_ref() == Some(&self.token)
        })
    }
}

/// The SHA-256 of a regular file whose open handle and pathname held still.
fn stable_sha256(path: &Path, current: &StatToken) -> Option<[u8; 32]> {
    let mut file = open_regular(path).ok()?;
    let initial = file.metadata().ok()?;
    if metadata_token(&initial).as_ref() != Some(current) {
        return None;
    }
    let size = current.size;
    let mut digest = Sha256::new();
    let mut buffer = vec![0u8; 1 << 16];
    let mut read = 0u64;
    loop {
        let count = file.read(&mut buffer).ok()?;
        if count == 0 {
            break;
        }
        read += count as u64;
        if read > size {
            return None;
        }
        digest.update(&buffer[..count]);
    }
    let same_file = |metadata: Metadata| {
        metadata.dev() == initial.dev() && metadata_token(&metadata).as_ref() == Some(current)
    };
    (read == size && same_file(file.metadata().ok()?) && same_file(fs::metadata(path).ok()?))
        .then(|| digest.finalize().into())
}

fn decoded_paths(record: &BuildRecord) -> Option<Vec<PathBuf>> {
    let mut paths: Vec<Vec<u8>> = Vec::with_capacity(record.paths.len());
    let mut bytes_total = 0;
    for (index, node) in record.paths.iter().enumerate() {
        if node.name.contains(&0) || node.name.contains(&b'/') {
            return None;
        }
        let path = if node.parent == NO_PATH {
            node.name.to_vec()
        } else if (node.parent as usize) < index {
            let mut path = paths[node.parent as usize].clone();
            path.push(b'/');
            path.extend_from_slice(&node.name);
            path
        } else {
            return None;
        };
        bytes_total += path.len();
        if path.len() >= libc::PATH_MAX as usize
            || bytes_total > MAX_BUILD_RECORD_BYTES as usize * 4
        {
            return None;
        }
        paths.push(path);
    }
    Some(
        paths
            .into_iter()
            .map(|bytes| PathBuf::from(<std::ffi::OsString as OsStringExt>::from_vec(bytes)))
            .collect(),
    )
}

fn listing(directory: &Path) -> Option<Vec<ListingEntry>> {
    let mut entries: Vec<ListingEntry> = fs::read_dir(directory)
        .ok()?
        .map(|entry| {
            let entry = entry.ok()?;
            let mut file_type = entry.file_type().ok()?;
            if file_type.is_symlink() {
                match fs::metadata(entry.path()) {
                    Ok(target) => file_type = target.file_type(),
                    Err(error) if error.kind() == io::ErrorKind::NotFound => {}
                    Err(_) => return None,
                }
            }
            let kind = if file_type.is_dir() {
                EntryKind::Directory
            } else if file_type.is_file() {
                EntryKind::File
            } else {
                EntryKind::Other
            };
            Some(ListingEntry {
                name: serde_bytes::ByteBuf::from(entry.file_name().as_bytes().to_vec()),
                kind,
            })
        })
        .collect::<Option<Vec<_>>>()?;
    entries.sort_by(|left, right| left.name.cmp(&right.name));
    Some(entries)
}

fn probe_outcome(row: &ProbeRow, paths: &[PathBuf]) -> Option<ProbeOutcome> {
    Some(match row.kind {
        ProbeKind::Absent => ProbeOutcome::Absent,
        ProbeKind::Failed => ProbeOutcome::Failed(row.errno),
        ProbeKind::Resolved => ProbeOutcome::Resolved {
            path: paths
                .get(row.target as usize)?
                .as_os_str()
                .as_bytes()
                .to_vec(),
            file_type: row.file_type,
        },
    })
}

/// One row of the record, in row-index order.
enum Row<'a> {
    File(&'a super::schema_generated::FileRow),
    Directory(&'a super::schema_generated::DirectoryRow),
    Probe(&'a ProbeRow),
    Listing(&'a super::schema_generated::ListingRow),
}

impl Row<'_> {
    fn path(&self) -> u32 {
        match self {
            Row::File(row) => row.path,
            Row::Directory(row) => row.path,
            Row::Probe(row) => row.path,
            Row::Listing(row) => row.path,
        }
    }

    /// The miss this row reports, or None while it holds.
    fn changed(
        &self,
        paths: &[PathBuf],
        cwd: &Path,
        memo: &mut LstatMemo,
        captures: &BTreeMap<&Path, &SourceCapture>,
    ) -> Option<MissKind> {
        let Some(path) = paths.get(self.path() as usize) else {
            return Some(MissKind::Unreadable);
        };
        let anchored;
        let path = if path.is_absolute() {
            path
        } else {
            anchored = cwd.join(path);
            &anchored
        };
        match self {
            Row::File(row) => {
                if let Some(capture) = captures.get(path.as_path()) {
                    let holds = capture.token.size == row.token.size
                        && row
                            .sha256
                            .as_ref()
                            .is_some_and(|digest| &**digest == capture.sha256())
                        && capture.current(path);
                    return (!holds).then_some(MissKind::FileChanged);
                }
                let current = stat_token(path);
                let digest_holds = || {
                    row.sha256.as_ref().is_some_and(|expected| {
                        current.as_ref().is_some_and(|token| {
                            token.size == row.token.size
                                && stable_sha256(path, token).as_ref() == Some(&**expected)
                        })
                    })
                };
                let holds = match row.validation {
                    FileValidation::Checksum => digest_holds(),
                    FileValidation::Metadata => {
                        current.as_ref() == Some(&row.token) || digest_holds()
                    }
                };
                (!holds).then_some(MissKind::FileChanged)
            }
            Row::Directory(row) => (stat_token(path).as_ref() != Some(&row.token))
                .then_some(MissKind::DirectoryChanged),
            Row::Probe(row) => {
                let expected = probe_outcome(row, paths);
                let current = resolved_probe(
                    path.as_os_str().as_bytes(),
                    cwd.as_os_str().as_bytes(),
                    memo,
                );
                (expected.as_ref() != Some(&current)).then_some(MissKind::LookupChanged)
            }
            Row::Listing(row) => {
                (listing(path).as_ref() != Some(&row.entries)).then_some(MissKind::ListingChanged)
            }
        }
    }
}

const WORKERS: usize = 8;

/// Check every row over scoped threads; the lowest changed index and its kind.
fn first_changed_row(
    rows: &[Row<'_>],
    paths: &[PathBuf],
    cwd: &Path,
    captures: &BTreeMap<&Path, &SourceCapture>,
) -> Option<(usize, MissKind)> {
    let lowest = AtomicU32::new(u32::MAX);
    let workers = std::thread::available_parallelism()
        .map_or(1, usize::from)
        .clamp(1, WORKERS)
        .min(rows.len().max(1));
    let chunk = rows.len().div_ceil(workers).max(1);
    let found: Vec<Option<(usize, MissKind)>> = std::thread::scope(|scope| {
        let handles: Vec<_> = rows
            .chunks(chunk)
            .enumerate()
            .map(|(part, slice)| {
                let lowest = &lowest;
                std::thread::Builder::new().spawn_scoped(scope, move || {
                    let mut memo = LstatMemo::default();
                    for (offset, row) in slice.iter().enumerate() {
                        let index = part * chunk + offset;
                        if index as u32 > lowest.load(Ordering::Relaxed) {
                            return None;
                        }
                        if let Some(kind) = row.changed(paths, cwd, &mut memo, captures) {
                            lowest.fetch_min(index as u32, Ordering::Relaxed);
                            return Some((index, kind));
                        }
                    }
                    None
                })
            })
            .collect();
        handles
            .into_iter()
            .map(|handle| {
                handle.map_or(Some((0, MissKind::Unreadable)), |thread| {
                    thread.join().unwrap_or(Some((0, MissKind::Unreadable)))
                })
            })
            .collect()
    });
    found.into_iter().flatten().min_by_key(|(index, _)| *index)
}

fn now_ns() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |elapsed| elapsed.as_nanos() as i64)
}

/// The one build-record check (I1, I5, I6). Never panics.
pub fn check(record_path: &Path, key: &[u8; 32], cwd: &Path) -> Verdict {
    check_before_close(record_path, key, cwd, false, || {})
}

pub fn check_with_publication(record_path: &Path, key: &[u8; 32], cwd: &Path) -> Verdict {
    check_before_close(record_path, key, cwd, true, || {})
}

/// The input observations of a build record admitted under the exact request
/// key. A compiler can validate those observations even if the executable
/// has been removed or replaced.
pub struct BuildInputCertificate {
    record: BuildRecord,
    paths: Vec<PathBuf>,
    publication_sha256: Option<[u8; 32]>,
}

impl BuildInputCertificate {
    /// Read the exact record already issued for this compiler operation.
    pub fn read_published(
        record_path: &Path,
        key: &[u8; 32],
        publication_sha256: &[u8; 32],
    ) -> Result<Self, Miss> {
        open_record(record_path, key, Some(publication_sha256), false)
            .map(|(certificate, _, _)| certificate)
    }

    pub fn validate(&self, cwd: &Path) -> Result<(), Miss> {
        self.validate_observations(cwd, &BTreeMap::new())
    }

    fn validate_observations(
        &self,
        cwd: &Path,
        captures: &BTreeMap<&Path, &SourceCapture>,
    ) -> Result<(), Miss> {
        let record = &self.record;
        let rows: Vec<Row<'_>> = record
            .files
            .iter()
            .map(Row::File)
            .chain(record.directories.iter().map(Row::Directory))
            .chain(record.probes.iter().map(Row::Probe))
            .chain(record.listings.iter().map(Row::Listing))
            .collect();
        if let Some((index, kind)) = first_changed_row(&rows, &self.paths, cwd, captures) {
            return Err(Miss::at(
                kind,
                self.paths
                    .get(rows[index].path() as usize)
                    .map(PathBuf::as_path),
            ));
        }
        Ok(())
    }

    /// Check the published input ledger selected by the nested build and
    /// bind its guest to the exact admitted outer product generation.
    fn validate_native_product(
        &self,
        cwd: &Path,
        consumer: &Path,
        generation: &StatToken,
    ) -> Result<(), Miss> {
        let record = &self.record;
        let token = if record.consumer == record.output {
            Some(&record.output_token)
        } else {
            record
                .products
                .iter()
                .find(|row| row.path == record.consumer)
                .map(|row| &row.token)
        };
        if self
            .paths
            .get(record.consumer as usize)
            .is_none_or(|path| path != consumer)
            || token != Some(generation)
        {
            return Err(Miss::at(MissKind::ProductChanged, Some(consumer)));
        }
        self.validate(cwd)
    }

    /// Check that the compiler's source leases consumed the bytes recorded
    /// for these paths, then revalidate the record's inputs. An unchanged
    /// captured descriptor supplies the checksum without reading it again.
    pub fn validate_source_captures<'a>(
        &self,
        cwd: &Path,
        captures: impl IntoIterator<Item = &'a SourceCapture>,
    ) -> Result<(), Miss> {
        let mut pending = BTreeMap::new();
        for capture in captures {
            if let Some(previous) = pending.insert(capture.path(), capture)
                && previous != capture
            {
                return Err(Miss::at(MissKind::FileChanged, Some(capture.path())));
            }
        }
        let mut matched = BTreeMap::new();
        for row in &self.record.files {
            let Some(path) = self.paths.get(row.path as usize) else {
                return Err(Miss::at(MissKind::Unreadable, None));
            };
            let anchored;
            let path = if path.is_absolute() {
                path.as_path()
            } else {
                anchored = cwd.join(path);
                &anchored
            };
            if let Some(capture) = pending.remove(path) {
                matched.insert(capture.path(), capture);
            }
        }
        if let Some((&path, _)) = pending.first_key_value() {
            return Err(Miss::at(MissKind::FileChanged, Some(path)));
        }
        self.validate_observations(cwd, &matched)
    }
}

fn open_record(
    record_path: &Path,
    key: &[u8; 32],
    publication_sha256: Option<&[u8; 32]>,
    capture_publication: bool,
) -> Result<(BuildInputCertificate, File, Metadata), Miss> {
    let unreadable = || Miss::at(MissKind::Unreadable, Some(record_path));
    let record_file = match open_regular(record_path) {
        Ok(file) => file,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
            return Err(Miss::at(MissKind::NoRecord, None));
        }
        _ => return Err(unreadable()),
    };
    let limit = u64::from(MAX_BUILD_RECORD_BYTES);
    let Ok(metadata) = record_file.metadata() else {
        return Err(unreadable());
    };
    if metadata.len() > limit {
        return Err(unreadable());
    }
    let mut bytes = Vec::with_capacity(metadata.len() as usize);
    if (&record_file)
        .take(limit + 1)
        .read_to_end(&mut bytes)
        .is_err()
        || bytes.len() as u64 > limit
    {
        return Err(unreadable());
    }
    let unchanged = |current: Metadata| {
        current.dev() == metadata.dev() && metadata_token(&current) == metadata_token(&metadata)
    };
    if !record_file.metadata().is_ok_and(&unchanged)
        || !fs::metadata(record_path).is_ok_and(unchanged)
    {
        return Err(unreadable());
    }
    let digest = (publication_sha256.is_some() || capture_publication)
        .then(|| <[u8; 32]>::from(Sha256::digest(&bytes)));
    if publication_sha256.is_some_and(|expected| digest.as_ref() != Some(expected)) {
        return Err(unreadable());
    }
    let mut decoder = rmp_serde::Deserializer::new(Cursor::new(&bytes));
    let record = match BuildRecord::deserialize(&mut decoder) {
        Ok(record) if decoder.position() == bytes.len() as u64 => record,
        _ => return Err(unreadable()),
    };
    if *record.schema_digest != SCHEMA_DIGEST {
        return Err(Miss::at(MissKind::SchemaMismatch, None));
    }
    if &*record.key != key {
        return Err(Miss::at(MissKind::KeyMismatch, None));
    }
    let Some(paths) = decoded_paths(&record) else {
        return Err(unreadable());
    };
    Ok((
        BuildInputCertificate {
            record,
            paths,
            publication_sha256: digest,
        },
        record_file,
        metadata,
    ))
}

fn check_before_close(
    record_path: &Path,
    key: &[u8; 32],
    cwd: &Path,
    capture_publication: bool,
    before_close: impl FnOnce(),
) -> Verdict {
    let (certificate, record_file, metadata) =
        match open_record(record_path, key, None, capture_publication) {
            Ok(opened) => opened,
            Err(reason) => return Verdict::Miss(reason),
        };
    let BuildInputCertificate {
        record,
        paths,
        publication_sha256,
    } = &certificate;
    let path = |index: u32| paths.get(index as usize).filter(|path| path.is_absolute());
    let (Some(output), Some(consumer)) = (path(record.output), path(record.consumer)) else {
        return miss(MissKind::Unreadable, Some(record_path));
    };
    if stat_token(output).as_ref() != Some(&record.output_token) {
        return miss(MissKind::OutputChanged, Some(output.as_path()));
    }
    if record.consumer != record.output
        && !record
            .products
            .iter()
            .any(|row| row.path == record.consumer)
    {
        return miss(MissKind::Unreadable, Some(record_path));
    }
    let mut parents: Vec<&Path> = output.parent().into_iter().collect();
    for row in &record.products {
        let Some(product) = path(row.path) else {
            return miss(MissKind::Unreadable, Some(record_path));
        };
        if stat_token(product).as_ref() != Some(&row.token) {
            return miss(MissKind::ProductChanged, Some(product.as_path()));
        }
        if let Some(parent) = product.parent()
            && !parents.contains(&parent)
        {
            parents.push(parent);
        }
    }
    for parent in parents {
        match publication_residue(parent) {
            Ok(Some(residue)) => return miss(MissKind::PublicationResidue, Some(&residue)),
            Ok(None) => {}
            Err(_) => return miss(MissKind::Unreadable, Some(parent)),
        }
    }
    if let Err(reason) = certificate.validate(cwd) {
        return Verdict::Miss(reason);
    }
    let now = now_ns();
    if !(0..=MAINTENANCE_INTERVAL_NS).contains(&now.saturating_sub(record.maintained_at_ns)) {
        return miss(MissKind::MaintenanceDue, None);
    }
    let (result_json, native_plan) = match record.result_json.as_deref() {
        Some(text) => {
            let Some((rendered, native_plan)) =
                render_build_result(text, output, consumer, record, paths)
            else {
                return miss(MissKind::Unreadable, Some(record_path));
            };
            (Some(rendered), native_plan)
        }
        None => (None, None),
    };
    if let Some(plan) = &native_plan
        && let Some(reference) = &plan.build_certificate
    {
        let token = if record.consumer == record.output {
            &record.output_token
        } else {
            let Some(product) = record
                .products
                .iter()
                .find(|row| row.path == record.consumer)
            else {
                return miss(MissKind::Unreadable, Some(record_path));
            };
            &product.token
        };
        if !reference.record_path.is_absolute()
            || reference.record_path == record_path
            || reference.key == *key
        {
            return miss(MissKind::Unreadable, Some(&reference.record_path));
        }
        let admitted = BuildInputCertificate::read_published(
            &reference.record_path,
            &reference.key,
            &reference.sha256,
        )
        .and_then(|certificate| certificate.validate_native_product(&plan.cwd, consumer, token));
        if let Err(reason) = admitted {
            return Verdict::Miss(reason);
        }
    }
    before_close();
    // A different build can publish a journal-free atomic replacement while
    // input validation runs. Fence every published generation at the decision.
    if stat_token(output).as_ref() != Some(&record.output_token) {
        return miss(MissKind::OutputChanged, Some(output));
    }
    for row in &record.products {
        let Some(product) = path(row.path) else {
            return miss(MissKind::Unreadable, Some(record_path));
        };
        if stat_token(product).as_ref() != Some(&row.token) {
            return miss(MissKind::ProductChanged, Some(product));
        }
    }
    if metadata
        .modified()
        .ok()
        .and_then(|modified| SystemTime::now().duration_since(modified).ok())
        .is_some_and(|age| age > Duration::from_nanos(RECORD_REFRESH_INTERVAL_NS as u64))
    {
        // Keep the nonblocking admitted handle: reopening the pathname for
        // writing could block on a FIFO substituted after the check.
        let _ = record_file.set_modified(SystemTime::now());
    }
    let native_run = native_plan.map(|plan| {
        let mut products = vec![(output.clone(), record.output_token.clone())];
        products.extend(record.products.iter().filter_map(|row| {
            let product = path(row.path)?;
            (product != output).then(|| (product.clone(), row.token.clone()))
        }));
        Box::new(NativeRunHit { plan, products })
    });
    Verdict::Hit(Hit {
        consumer: consumer.clone(),
        quiet: record.quiet,
        result_json,
        use_stamp: record
            .use_stamp
            .as_ref()
            .map(|stamp| PathBuf::from(std::ffi::OsStr::from_bytes(stamp))),
        native_run,
        publication: publication_sha256.map(|sha256| {
            Box::new(PublishedBuildCertificate {
                record_path: record_path.to_path_buf(),
                key: *key,
                sha256,
            })
        }),
    })
}

type ReportMetadata = serde_json::Map<String, Value>;

#[derive(Deserialize, Serialize)]
enum ReportVersion {
    #[serde(rename = "1.0")]
    V1,
}

#[derive(Deserialize, Serialize)]
#[serde(tag = "command", rename_all = "snake_case")]
enum RecordedCommand {
    Build(BuildReport),
}

#[derive(Deserialize, Serialize)]
#[serde(tag = "status", rename_all = "snake_case")]
enum BuildReport {
    Ok {
        schema_version: ReportVersion,
        errors: [String; 0],
        data: BuildReportData,
        #[serde(flatten)]
        metadata: ReportMetadata,
    },
}

#[derive(Deserialize, Serialize)]
struct BuildReportData {
    output: PathBuf,
    consumer_output: PathBuf,
    artifacts: BTreeMap<String, PathBuf>,
    cache: BuildReportCache,
    #[serde(skip_serializing_if = "Option::is_none")]
    link: Option<BuildReportLink>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    native_run: Option<NativeRunPlan>,
    #[serde(flatten)]
    metadata: ReportMetadata,
}

#[derive(Deserialize, Serialize)]
struct BuildReportCache {
    hit: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    hit_tier: Option<BuildCacheTier>,
    #[serde(flatten)]
    metadata: ReportMetadata,
}

#[derive(Deserialize, Serialize)]
#[serde(rename_all = "snake_case")]
enum BuildCacheTier {
    Module,
    Function,
    BuildRecord,
}

#[derive(Deserialize, Serialize)]
struct BuildReportLink {
    skipped: bool,
    #[serde(flatten)]
    metadata: ReportMetadata,
}

/// Replay a complete build report after admitting its recorded products.
fn render_build_result(
    text: &str,
    output: &Path,
    consumer: &Path,
    record: &BuildRecord,
    paths: &[PathBuf],
) -> Option<(String, Option<NativeRunPlan>)> {
    let mut result: RecordedCommand = serde_json::from_str(text).ok()?;
    let RecordedCommand::Build(BuildReport::Ok { data, .. }) = &mut result;
    let published = |path: &Path| {
        path == output
            || record.products.iter().any(|row| {
                paths
                    .get(row.path as usize)
                    .is_some_and(|entry| entry == path)
            })
    };
    if !published(&data.output)
        || data.consumer_output != consumer
        || !data.artifacts.values().all(|path| published(path))
    {
        return None;
    }
    data.cache.hit = true;
    data.cache.hit_tier = Some(BuildCacheTier::BuildRecord);
    for field in ["daemon", "path", "function_path"] {
        data.cache.metadata.remove(field);
    }
    data.metadata.remove("stdout");
    data.metadata.remove("stderr");
    if let Some(link) = &mut data.link {
        link.skipped = true;
    }
    let native_run = data.native_run.take();
    // Python's command readers split on Unicode line separators. Match the
    // fresh JSON encoder's treatment of those code points.
    let report = serde_json::to_string(&result).ok()?;
    if !report.contains(['\u{85}', '\u{2028}', '\u{2029}']) {
        return Some((report, native_run));
    }
    let mut escaped = String::with_capacity(report.len());
    for character in report.chars() {
        match character {
            '\u{85}' => escaped.push_str(r"\u0085"),
            '\u{2028}' => escaped.push_str(r"\u2028"),
            '\u{2029}' => escaped.push_str(r"\u2029"),
            _ => escaped.push(character),
        }
    }
    Some((escaped, native_run))
}

#[cfg(test)]
mod tests {
    use super::super::schema_generated::{DirectoryRow, FileRow, PathNode, ProductRow};
    use super::*;
    use serde_bytes::{ByteArray, ByteBuf};

    struct Scratch(PathBuf);

    impl Scratch {
        fn new(name: &str) -> Self {
            let artifacts = super::super::cargo_test_artifacts::CargoTestArtifacts::new(&format!(
                "molt-launcher-record-{name}"
            ))
            .expect("Cargo-owned scratch");
            Self(artifacts.path().to_path_buf())
        }
    }

    /// A record over one source file, its directory and one absent lookup,
    /// interning each path as the Python writer does (one node per component).
    fn record_for(root: &Path, output: &Path, source: &Path, key: [u8; 32]) -> BuildRecord {
        let mut nodes: Vec<PathNode> = Vec::new();
        let mut intern = |path: &Path| -> u32 {
            let mut parent = NO_PATH;
            for name in path.as_os_str().as_bytes().split(|&byte| byte == b'/') {
                let found = nodes
                    .iter()
                    .position(|node| node.parent == parent && node.name.as_slice() == name);
                parent = match found {
                    Some(index) => index as u32,
                    None => {
                        nodes.push(PathNode {
                            parent,
                            name: ByteBuf::from(name.to_vec()),
                        });
                        (nodes.len() - 1) as u32
                    }
                };
            }
            parent
        };
        let output_id = intern(output);
        let source_id = intern(source);
        let directory_id = intern(root);
        let absent_id = intern(&root.join("absent.py"));
        BuildRecord {
            schema_digest: ByteArray::new(SCHEMA_DIGEST),
            key: ByteArray::new(key),
            paths: nodes,
            output: output_id,
            output_token: stat_token(output).expect("output token"),
            consumer: output_id,
            quiet: false,
            result_json: None,
            products: Vec::<ProductRow>::new(),
            files: vec![FileRow {
                path: source_id,
                token: stat_token(source).expect("source token"),
                validation: FileValidation::Checksum,
                sha256: Some(ByteArray::new(
                    stable_sha256(source, &stat_token(source).expect("source token"))
                        .expect("digest"),
                )),
            }],
            directories: vec![DirectoryRow {
                path: directory_id,
                token: stat_token(root).expect("directory token"),
            }],
            probes: vec![ProbeRow {
                path: absent_id,
                kind: ProbeKind::Absent,
                errno: 0,
                target: NO_PATH,
                file_type: 0,
            }],
            listings: Vec::new(),
            use_stamp: None,
            maintained_at_ns: now_ns(),
        }
    }

    #[test]
    fn structured_result_only_replays_for_its_admitted_product_generation() {
        let scratch = Scratch::new("structured-result");
        let root = scratch.0;
        let output = root.join("application");
        let source = root.join("source.py");
        let record_path = root.join("record");
        fs::write(&output, "binary").expect("output");
        fs::write(&source, "print(1)").expect("source");
        fs::write(&record_path, "").expect("reserve record path");
        let key = [10; 32];
        let mut record = record_for(&root, &output, &source, key);
        let report = serde_json::json!({
            "schema_version": "1.0",
            "command": "build",
            "status": "ok",
            "errors": [],
            "data": {
                "output": output,
                "consumer_output": output,
                "artifacts": {"binary": output},
                "cache": {"hit": false, "daemon": {"cached": false}},
                "link": {"skipped": false},
                "stderr": "fresh link only",
                "entry": "source\u{2028}name.py"
            }
        });
        record.result_json = Some(report.to_string());
        fs::write(&record_path, rmp_serde::to_vec(&record).unwrap()).unwrap();
        let Verdict::Hit(hit) = check(&record_path, &key, &root) else {
            panic!("matching structured report should hit");
        };
        let replayed = hit.result_json.expect("structured report");
        assert!(replayed.contains(r"\u2028"));
        let result: serde_json::Value = serde_json::from_str(&replayed).unwrap();
        assert_eq!(result["data"]["cache"]["hit_tier"], "build_record");
        assert_eq!(result["data"]["cache"]["hit"], true);
        assert_eq!(result["data"]["link"]["skipped"], true);
        assert!(result["data"]["cache"].get("daemon").is_none());
        assert!(result["data"].get("stderr").is_none());

        let mut mismatched = report;
        mismatched["data"]["artifacts"]["unrecorded"] = serde_json::json!(source);
        record.result_json = Some(mismatched.to_string());
        fs::write(&record_path, rmp_serde::to_vec(&record).unwrap()).unwrap();
        assert!(matches!(
            check(&record_path, &key, &root),
            Verdict::Miss(Miss {
                kind: MissKind::Unreadable,
                ..
            })
        ));

        fs::write(&output, "other generation").expect("replace binary");
        assert!(matches!(
            check(&record_path, &key, &root),
            Verdict::Miss(Miss {
                kind: MissKind::OutputChanged,
                ..
            })
        ));
    }

    #[test]
    fn rooted_source_lease_refuses_file_and_directory_links() {
        let scratch = Scratch::new("rooted-source");
        let root = scratch.0.join("sdk");
        let directory = root.join("package");
        let source = directory.join("module.py");
        fs::create_dir_all(&directory).expect("source directory");
        fs::write(&source, b"value = 17\n").expect("source");
        let (capture, bytes) = SourceCapture::read_rooted(&root, &source).expect("capture");
        assert_eq!(bytes, b"value = 17\n");
        assert!(capture.is_current());

        let relocated = scratch.0.join("relocated");
        fs::rename(&directory, &relocated).expect("relocate directory");
        std::os::unix::fs::symlink(&relocated, &directory).expect("directory link");
        assert!(!capture.is_current());
        assert!(SourceCapture::rooted_directory(&root, &directory).is_err());
        assert!(SourceCapture::read_rooted(&root, &source).is_err());
        assert!(SourceCapture::read(&source).is_ok());
        fs::remove_file(&directory).expect("remove link");
        fs::create_dir(&directory).expect("restore direct directory");
        std::os::unix::fs::symlink(relocated.join("module.py"), &source).expect("file link");
        assert!(SourceCapture::read_rooted(&root, &source).is_err());
    }

    #[test]
    fn input_certificate_proves_sources_and_negative_lookups_after_an_output_miss() {
        let scratch = Scratch::new("input-certificate");
        let imports = scratch.0.join("imports");
        let source = imports.join("app.py");
        let absent = imports.join("absent.py");
        let output = scratch.0.join("app");
        let record_path = scratch.0.join("build.record");
        let key = [3; 32];
        fs::create_dir(&imports).expect("imports");
        fs::write(&source, b"value = 17\n").expect("source");
        fs::write(&output, b"binary").expect("output");
        let mut record = record_for(&imports, &output, &source, key);
        // Model an exact absent path probe without a directory listing.
        record.directories.clear();
        let bytes = rmp_serde::to_vec(&record).unwrap();
        let digest = Sha256::digest(&bytes).into();
        fs::write(&record_path, &bytes).expect("record");
        assert!(matches!(
            BuildInputCertificate::read_published(&record_path, &[4; 32], &digest),
            Err(Miss {
                kind: MissKind::KeyMismatch,
                ..
            })
        ));

        fs::remove_file(&output).expect("remove output");
        assert!(matches!(
            check(&record_path, &key, &scratch.0),
            Verdict::Miss(Miss {
                kind: MissKind::OutputChanged,
                ..
            })
        ));
        let certificate = BuildInputCertificate::read_published(&record_path, &key, &digest)
            .expect("same record and request");
        assert_eq!(certificate.validate(&scratch.0), Ok(()));
        let (captured, bytes) = SourceCapture::read(&source).expect("capture source");
        assert_eq!(bytes, b"value = 17\n");
        assert_eq!(
            certificate.validate_source_captures(&scratch.0, [&captured]),
            Ok(())
        );
        let unrelated = scratch.0.join("unrelated.py");
        fs::write(&unrelated, &bytes).expect("unrecorded source");
        let (unrecorded, _) = SourceCapture::read(&unrelated).expect("capture unrecorded source");
        assert_eq!(
            certificate.validate_source_captures(&scratch.0, [&unrecorded]),
            Err(Miss::at(MissKind::FileChanged, Some(&unrelated)))
        );

        record.quiet = !record.quiet;
        let replacement = scratch.0.join("replacement.record");
        fs::write(&replacement, rmp_serde::to_vec(&record).unwrap()).expect("replacement");
        fs::rename(&replacement, &record_path).expect("publish replacement");
        assert!(matches!(
            BuildInputCertificate::read_published(&record_path, &key, &digest),
            Err(Miss {
                kind: MissKind::Unreadable,
                ..
            })
        ));

        fs::write(&absent, b"value = 42\n").expect("provider added");
        assert_eq!(
            certificate.validate_source_captures(&scratch.0, [&captured]),
            Err(Miss::at(MissKind::LookupChanged, Some(&absent)))
        );
        fs::remove_file(&absent).expect("provider withdrawn");
        assert_eq!(certificate.validate(&scratch.0), Ok(()));

        let equal = imports.join("equal.py");
        fs::write(&equal, &bytes).expect("equivalent replacement");
        fs::rename(&equal, &source).expect("publish equivalent replacement");
        assert_eq!(certificate.validate(&scratch.0), Ok(()));
        assert_eq!(
            certificate.validate_source_captures(&scratch.0, [&captured]),
            Err(Miss::at(MissKind::FileChanged, Some(&source)))
        );

        fs::write(&source, b"value = 42\n").expect("same-size new source");
        let (different, _) = SourceCapture::read(&source).expect("capture different source");
        assert_eq!(
            certificate.validate_source_captures(&scratch.0, [&different]),
            Err(Miss::at(MissKind::FileChanged, Some(&source)))
        );
        assert_eq!(
            certificate.validate(&scratch.0),
            Err(Miss::at(MissKind::FileChanged, Some(&source)))
        );
        fs::write(&source, b"value = 17\n").expect("restore original source");
        assert_eq!(certificate.validate(&scratch.0), Ok(()));
    }

    #[test]
    fn a_record_holds_until_one_of_its_rows_changes() {
        let scratch = Scratch::new("rows");
        let root = scratch.0.join("project");
        fs::create_dir_all(&root).expect("project");
        let source = root.join("app.py");
        fs::write(&source, b"print(1)\n").expect("source");
        let output = scratch.0.join("app");
        fs::write(&output, b"binary").expect("output");
        let key = [7u8; 32];
        let record_path = scratch.0.join("record.rec");
        let record = record_for(&root, &output, &source, key);
        fs::write(&record_path, rmp_serde::to_vec(&record).expect("encode")).expect("record");

        let hit = check(&record_path, &key, &scratch.0);
        assert_eq!(
            hit,
            Verdict::Hit(Hit {
                consumer: output.clone(),
                quiet: false,
                result_json: None,
                use_stamp: None,
                native_run: None,
                publication: None,
            })
        );
        let kind = |verdict: Verdict| match verdict {
            Verdict::Miss(miss) => Some(miss.kind),
            Verdict::Hit(_) => None,
        };
        assert_eq!(
            kind(check(&record_path, &[8u8; 32], &scratch.0)),
            Some(MissKind::KeyMismatch)
        );
        assert_eq!(
            kind(check(&scratch.0.join("missing.rec"), &key, &scratch.0)),
            Some(MissKind::NoRecord)
        );
        // The lowest changed row decides: the file row precedes the directory.
        fs::write(root.join("absent.py"), b"").expect("create the absent lookup");
        assert_eq!(
            kind(check(&record_path, &key, &scratch.0)),
            Some(MissKind::DirectoryChanged)
        );
        fs::write(&source, b"print(2)\n").expect("edit");
        assert_eq!(
            kind(check(&record_path, &key, &scratch.0)),
            Some(MissKind::FileChanged)
        );

        let mut foreign = record.clone();
        foreign.schema_digest = ByteArray::new([0u8; 32]);
        fs::write(&record_path, rmp_serde::to_vec(&foreign).expect("encode")).expect("record");
        assert_eq!(
            kind(check(&record_path, &key, &scratch.0)),
            Some(MissKind::SchemaMismatch)
        );
        fs::write(&record_path, b"\xc1 not a record").expect("garbage");
        assert_eq!(
            kind(check(&record_path, &key, &scratch.0)),
            Some(MissKind::Unreadable)
        );
    }

    #[test]
    fn malformed_rows_and_expired_maintenance_refuse_replay() {
        let scratch = Scratch::new("malformed");
        let source = scratch.0.join("app.py");
        let output = scratch.0.join("app");
        let record_path = scratch.0.join("record.rec");
        fs::write(&source, b"print(1)\n").expect("source");
        fs::write(&output, b"binary").expect("output");
        fs::write(&record_path, b"").expect("record coordinate");
        let key = [7u8; 32];
        let mut record = record_for(&scratch.0, &output, &source, key);
        record.maintained_at_ns -= MAINTENANCE_INTERVAL_NS + 1;
        let reason = |record: &BuildRecord| {
            fs::write(&record_path, rmp_serde::to_vec(record).expect("encode")).expect("record");
            match check(&record_path, &key, &scratch.0) {
                Verdict::Miss(miss) => miss.kind,
                Verdict::Hit(_) => panic!("invalid record hit"),
            }
        };
        assert_eq!(reason(&record), MissKind::MaintenanceDue);
        record.maintained_at_ns = now_ns();
        record.files[0].path = NO_PATH;
        assert_eq!(reason(&record), MissKind::Unreadable);
    }

    #[test]
    fn a_publisher_replacing_any_product_during_validation_refuses_replay() {
        for additional in [false, true] {
            let scratch = Scratch::new("replacement");
            let source = scratch.0.join("app.py");
            let output = scratch.0.join("app");
            let product = scratch.0.join("linked");
            let record_path = scratch.0.join("record.rec");
            fs::write(&source, b"print(1)\n").expect("source");
            fs::write(&output, b"binary").expect("output");
            fs::write(&product, b"linked binary").expect("product");
            fs::write(&record_path, b"").expect("record coordinate");
            let key = [7u8; 32];
            let mut record = record_for(&scratch.0, &output, &source, key);
            if additional {
                let index = record.paths.len() as u32;
                record.paths.push(PathNode {
                    parent: record.paths[record.output as usize].parent,
                    name: ByteBuf::from(b"linked".to_vec()),
                });
                record.products.push(ProductRow {
                    path: index,
                    token: stat_token(&product).expect("product token"),
                });
            }
            fs::write(&record_path, rmp_serde::to_vec(&record).expect("encode")).expect("record");
            let replaced = if additional { &product } else { &output };
            let verdict = check_before_close(&record_path, &key, &scratch.0, false, || {
                // A legal single-output publisher can atomically replace its
                // destination without leaving a multi-product journal.
                let stage = scratch.0.join("replacement");
                fs::write(&stage, b"another build's binary").expect("stage");
                fs::rename(stage, replaced).expect("publish");
            });
            let Verdict::Miss(reason) = verdict else {
                panic!("replaced product replayed");
            };
            assert_eq!(
                reason.kind,
                if additional {
                    MissKind::ProductChanged
                } else {
                    MissKind::OutputChanged
                }
            );
        }
    }

    #[test]
    fn a_publication_journal_beside_a_product_is_residue() {
        let scratch = Scratch::new("residue");
        let output = scratch.0.join("app.wasm");
        fs::write(&output, b"module").expect("output");
        fs::write(
            scratch
                .0
                .join(".molt-artifact-publication-v3-0123456789abcdef0123456789abcdef.json"),
            b"{}",
        )
        .expect("journal");
        assert!(publication_residue(&scratch.0).expect("listing").is_some());
    }
}
