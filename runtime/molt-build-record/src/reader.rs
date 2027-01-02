//! The build-record check: "this invocation's record still holds" (HF-250).
//!
//! This is the one implementation of the check (invariant I1). Python or the
//! compiler (`writer`) writes a record after a build; the native launcher reads it here before any
//! Python process starts. A hit needs every row to hold; the lowest changed row
//! decides the miss, independent of thread timing (I5).

use std::collections::{BTreeMap, BTreeSet};
use std::ffi::OsString;
use std::fs::{File, Metadata};
use std::io::Read;
use std::os::unix::ffi::{OsStrExt, OsStringExt};
use std::os::unix::fs::MetadataExt;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use molt_source_capture::host::{self, Host, Kind};
use molt_source_capture::{SourceCapture, open_regular_source};
use serde::Deserialize;
use sha2::{Digest, Sha256};

use super::native_run::{NativeRunHit, NativeRunPlan, PublishedBuildCertificate};
use super::publication::publication_residue;
use super::realpath::{ProbeMemo, ProbeOutcome, resolved_probe};
use super::report::{BuildCacheTier, BuildReport, RecordedCommand};
use super::schema_generated::{
    BuildRecord, EntryKind, FileValidation, ListingEntry, MAINTENANCE_INTERVAL_NS,
    MAX_BUILD_RECORD_BYTES, MissKind, NO_PATH, PathNode, ProbeKind, ProbeRow,
    RECORD_REFRESH_INTERVAL_NS, SCHEMA_DIGEST, StatToken,
};
use super::writer::Answer;

/// A current record: what the success line names, and the environment stamp
/// a hit renews.
#[derive(Debug, PartialEq, Eq)]
pub struct Hit {
    pub consumer: PathBuf,
    pub result_json: Option<String>,
    /// What the build printed to stderr, for each hit to print again.
    pub warnings: Vec<String>,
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
    metadata_token(&host::metadata(path).found().ok()??)
}

// The wire stores signed nanoseconds. Negative seconds may need a
// positive fractional part to bring the result back into range.
fn stat_ns(seconds: i64, nanos: i64) -> Option<i64> {
    i64::try_from(i128::from(seconds) * 1_000_000_000 + i128::from(nanos)).ok()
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
        mtime_ns: stat_ns(metadata.mtime(), metadata.mtime_nsec())?,
        ctime_ns: stat_ns(metadata.ctime(), metadata.ctime_nsec())?,
    })
}

/// The token of the bytes that `capture` read.
pub(crate) fn capture_token(capture: &SourceCapture) -> Option<StatToken> {
    let held = capture.generation();
    Some(StatToken {
        inode_hi: 0,
        inode_lo: held.inode,
        mode: held.mode,
        size: held.size,
        mtime_ns: stat_ns(held.mtime.0, held.mtime.1)?,
        ctime_ns: stat_ns(held.ctime.0, held.ctime.1)?,
    })
}

/// The SHA-256 of a regular file whose open handle and pathname held still.
fn stable_sha256(path: &Path, current: &StatToken, buffer: &mut Vec<u8>) -> Option<[u8; 32]> {
    let mut file = open_regular_source(path).ok()?;
    let initial = file.metadata().ok()?;
    if metadata_token(&initial).as_ref() != Some(current) {
        return None;
    }
    let size = current.size;
    let mut digest = Sha256::new();
    buffer.resize(1 << 16, 0);
    let mut read = 0u64;
    loop {
        let count = file.read(buffer).ok()?;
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
    (read == size
        && same_file(file.metadata().ok()?)
        && same_file(host::metadata(path).found().ok()??))
    .then(|| digest.finalize().into())
}

/// Why no record can have a table of paths.
#[derive(Debug)]
pub(super) enum PathRefusal {
    /// The path of this node breaks a rule of its own.
    Path(usize),
    /// Each path holds, and their lengths add up to more than [`MAX_PATH_BYTES`].
    Sum,
}

/// The bytes of all paths that a reader expands.
pub(super) const MAX_PATH_BYTES: usize = MAX_BUILD_RECORD_BYTES as usize * 4;

/// Validate the entire parent-before-child table and its expansion limits
/// before consulting the filesystem. Only a demanded path needs its bytes. The
/// writer asks here too, so no record has a path that a reader refuses.
pub(super) fn path_lengths(nodes: &[PathNode]) -> Result<Vec<u16>, PathRefusal> {
    let mut lengths: Vec<u16> = Vec::with_capacity(nodes.len());
    let mut total = 0;
    for (index, node) in nodes.iter().enumerate() {
        if node.name.iter().any(|&byte| byte == 0 || byte == b'/') {
            return Err(PathRefusal::Path(index));
        }
        let mut len = node.name.len();
        if node.parent != NO_PATH {
            let parent = lengths.get(node.parent as usize);
            len += usize::from(*parent.ok_or(PathRefusal::Path(index))?) + 1;
        }
        if len >= libc::PATH_MAX as usize {
            return Err(PathRefusal::Path(index));
        }
        total += len;
        if total > MAX_PATH_BYTES {
            return Err(PathRefusal::Sum);
        }
        lengths.push(u16::try_from(len).map_err(|_| PathRefusal::Path(index))?);
    }
    Ok(lengths)
}

fn listing(directory: &Path) -> Option<Vec<ListingEntry>> {
    let mut entries: Vec<ListingEntry> = host::entries(directory)
        .found()
        .ok()??
        .into_iter()
        .map(|entry| {
            let kind = match entry.kind {
                Some(kind) => kind,
                // A link that names nothing is no file and no directory.
                None => match host::kind(&directory.join(&entry.name)) {
                    Host::Present(kind) => kind,
                    Host::Absent => Kind::Other,
                    Host::Fault(_) => return None,
                },
            };
            Some(ListingEntry {
                name: serde_bytes::ByteBuf::from(entry.name.into_vec()),
                kind: match kind {
                    Kind::Directory => EntryKind::Directory,
                    Kind::File => EntryKind::File,
                    Kind::Other => EntryKind::Other,
                },
            })
        })
        .collect::<Option<Vec<_>>>()?;
    entries.sort_unstable_by(|left, right| left.name.cmp(&right.name));
    Some(entries)
}

#[derive(Default)]
struct PathScratch {
    bytes: Vec<u8>,
    parent: Option<u32>,
}

#[derive(Default)]
struct RowScratch {
    path: PathScratch,
    target: PathScratch,
    digest_buffer: Vec<u8>,
    memo: ProbeMemo,
    names: EntryNames,
}

/// Directory names are case-sensitive import facts even on a folding
/// filesystem. Read each demanded parent at most once per checking worker.
/// An unsuccessful enumeration cannot certify either presence or absence.
#[derive(Default)]
pub(super) struct EntryNames(BTreeMap<u32, BTreeSet<OsString>>);

impl EntryNames {
    pub(super) fn contains(&mut self, parent: u32, path: &Path) -> Option<bool> {
        use std::collections::btree_map::Entry;
        let names = match self.0.entry(parent) {
            Entry::Occupied(entry) => entry.into_mut(),
            Entry::Vacant(entry) => {
                let names = host::entries(path.parent()?).found().ok()??;
                entry.insert(names.into_iter().map(|entry| entry.name).collect())
            }
        };
        Some(names.contains(path.file_name()?))
    }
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
        certificate: &BuildInputCertificate,
        cwd: &Path,
        scratch: &mut RowScratch,
        capture: Option<&SourceCapture>,
    ) -> Option<MissKind> {
        let Some(path) = certificate.expand(self.path(), &mut scratch.path) else {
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
                if let Some(capture) = capture {
                    let holds = capture.size() == row.token.size
                        && row
                            .sha256
                            .as_ref()
                            .is_some_and(|digest| &**digest == capture.sha256())
                        && capture.is_current();
                    return (!holds).then_some(MissKind::FileChanged);
                }
                let current = stat_token(path);
                let mut digest_holds = || {
                    row.sha256.as_ref().is_some_and(|expected| {
                        current.as_ref().is_some_and(|token| {
                            token.size == row.token.size
                                && stable_sha256(path, token, &mut scratch.digest_buffer).as_ref()
                                    == Some(&**expected)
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
                let node = &certificate.record.paths[row.path as usize];
                let current = resolved_probe(
                    node,
                    path.as_os_str().as_bytes(),
                    cwd.as_os_str().as_bytes(),
                    &mut scratch.memo,
                );
                let holds = match (row.kind, current) {
                    (ProbeKind::Absent | ProbeKind::EntryAbsent, ProbeOutcome::Absent) => true,
                    // A differently spelled sibling can satisfy stat() even
                    // though the importer's exact entry is still absent.
                    (ProbeKind::EntryAbsent, ProbeOutcome::Resolved { .. }) => {
                        scratch.names.contains(node.parent, path) == Some(false)
                    }
                    (ProbeKind::Failed, ProbeOutcome::Failed(errno)) => row.errno == errno,
                    (
                        ProbeKind::Resolved | ProbeKind::EntryResolved,
                        ProbeOutcome::Resolved {
                            path: resolved,
                            file_type,
                        },
                    ) => {
                        row.file_type == file_type
                            && (row.kind != ProbeKind::EntryResolved
                                || scratch.names.contains(node.parent, path) == Some(true))
                            && if row.target == row.path {
                                scratch.path.bytes == resolved
                            } else {
                                certificate
                                    .expand(row.target, &mut scratch.target)
                                    .is_some_and(|expected| {
                                        expected.as_os_str().as_bytes() == resolved
                                    })
                            }
                    }
                    _ => false,
                };
                (!holds).then_some(MissKind::LookupChanged)
            }
            Row::Listing(row) => {
                (listing(path).as_ref() != Some(&row.entries)).then_some(MissKind::ListingChanged)
            }
        }
    }
}

const WORKERS: usize = 8;

pub(super) fn now_ns() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |elapsed| elapsed.as_nanos() as i64)
}

/// The one build-record check (I1, I5, I6). Never panics.
pub fn check(record_path: &Path, key: &[u8; 32], cwd: &Path) -> Verdict {
    check_before_close(record_path, key, cwd, Asker::Launcher, || {})
}

pub fn check_with_publication(record_path: &Path, key: &[u8; 32], cwd: &Path) -> Verdict {
    check_before_close(record_path, key, cwd, Asker::Publication, || {})
}

/// Who asks, and so what a hit gives.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Asker {
    /// It prints the report of the build, and it starts the maintenance that is
    /// due by a miss.
    Launcher,
    /// Also the proof of the hit, for the build that started this one.
    Publication,
    /// The compiler, whose own report the record has. It maintains nothing.
    Compiler,
}

/// The report in a record that the compiler wrote for itself.
pub(super) fn check_own(record_path: &Path, key: &[u8; 32], cwd: &Path) -> Result<Answer, Miss> {
    match check_before_close(record_path, key, cwd, Asker::Compiler, || {}) {
        Verdict::Hit(hit) => match hit.result_json {
            Some(reply) => Ok(Answer {
                reply,
                warnings: hit.warnings,
            }),
            None => Err(Miss::at(MissKind::Unreadable, Some(record_path))),
        },
        Verdict::Miss(miss) => Err(miss),
    }
}

/// The input observations of a build record admitted under the exact request
/// key. A compiler can validate those observations even if the executable
/// has been removed or replaced.
pub struct BuildInputCertificate {
    pub(super) record: BuildRecord,
    path_lengths: Vec<u16>,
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
        self.validate_observations(cwd, &[])
    }

    /// Fill a worker's byte buffer backwards. Siblings have identical parent
    /// bytes and separator, so only the leaf changes. Preserve empty names,
    /// repeated separators and dot entries verbatim.
    fn expand<'a>(&self, mut index: u32, scratch: &'a mut PathScratch) -> Option<&'a Path> {
        let mut end = usize::from(*self.path_lengths.get(index as usize)?);
        let bytes = &mut scratch.bytes;
        bytes.resize(end, 0);
        let parent = self.record.paths[index as usize].parent;
        let sibling = scratch.parent.replace(parent) == Some(parent);
        loop {
            let node = &self.record.paths[index as usize];
            let start = end - node.name.len();
            bytes[start..end].copy_from_slice(&node.name);
            if sibling || node.parent == NO_PATH {
                break;
            }
            end = start - 1;
            bytes[end] = b'/';
            index = node.parent;
        }
        Some(Path::new(std::ffi::OsStr::from_bytes(bytes)))
    }

    fn owned_path(&self, index: u32) -> Option<PathBuf> {
        let mut path = PathScratch::default();
        self.expand(index, &mut path)?;
        Some(PathBuf::from(std::ffi::OsString::from_vec(path.bytes)))
    }

    fn row(&self, mut index: usize) -> Row<'_> {
        let r = &self.record;
        if let Some(file) = r.files.get(index) {
            return Row::File(file);
        }
        index -= r.files.len();
        if let Some(directory) = r.directories.get(index) {
            return Row::Directory(directory);
        }
        index -= r.directories.len();
        if let Some(probe) = r.probes.get(index) {
            return Row::Probe(probe);
        }
        Row::Listing(&r.listings[index - r.probes.len()])
    }

    fn validate_observations(
        &self,
        cwd: &Path,
        captures: &[Option<&SourceCapture>],
    ) -> Result<(), Miss> {
        let r = &self.record;
        let count = r.files.len() + r.directories.len() + r.probes.len() + r.listings.len();
        if count == 0 {
            return Ok(());
        }
        let reason = |index, kind| Miss {
            kind,
            path: self.owned_path(self.row(index).path()),
        };
        let changed = |index, scratch: &mut RowScratch| {
            self.row(index)
                .changed(self, cwd, scratch, captures.get(index).copied().flatten())
        };
        // Resolve the first possible miss before starting any workers.
        let mut scratch = RowScratch::default();
        if let Some(kind) = changed(0, &mut scratch) {
            return Err(reason(0, kind));
        }
        if count == 1 {
            return Ok(());
        }
        let workers = std::thread::available_parallelism()
            .map_or(1, usize::from)
            .min(WORKERS)
            .min(count - 1);
        let chunk = (count - 1).div_ceil(workers);
        let lowest = AtomicUsize::new(count);
        let run = |start: usize, mut scratch: RowScratch| {
            for index in start..(start + chunk).min(count) {
                if index >= lowest.load(Ordering::Relaxed) {
                    return None;
                }
                if let Some(kind) = changed(index, &mut scratch) {
                    lowest.fetch_min(index, Ordering::Relaxed);
                    return Some((index, kind));
                }
            }
            None
        };
        // The caller takes the first contiguous chunk. Every earlier chunk
        // finishes through the lowest reported index, regardless of timing.
        let first_miss = std::thread::scope(|scope| {
            let handles: Vec<_> = (1 + chunk..count)
                .step_by(chunk)
                .map(|start| {
                    let run = &run;
                    std::thread::Builder::new()
                        .spawn_scoped(scope, move || run(start, RowScratch::default()))
                })
                .collect();
            let first = run(1, scratch);
            handles
                .into_iter()
                .map(|handle| {
                    handle
                        .ok()
                        .and_then(|thread| thread.join().ok())
                        .unwrap_or(Some((0, MissKind::Unreadable)))
                })
                .chain([first])
                .flatten()
                .min_by_key(|(index, _)| *index)
        });
        match first_miss {
            Some((index, kind)) => Err(reason(index, kind)),
            None => Ok(()),
        }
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
        if self.owned_path(record.consumer).as_deref() != Some(consumer)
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
            if let Some(previous) = pending.insert(capture.path(), (capture, false))
                && previous.0 != capture
            {
                return Err(Miss::at(MissKind::FileChanged, Some(capture.path())));
            }
        }
        // Bind once by file row, retaining aliases and duplicate observations.
        // Missing leases and malformed paths still precede filesystem changes.
        let mut matched = Vec::with_capacity(self.record.files.len());
        let mut bytes = PathScratch::default();
        for row in &self.record.files {
            let Some(path) = self.expand(row.path, &mut bytes) else {
                return Err(Miss::at(MissKind::Unreadable, None));
            };
            let anchored;
            let path = if path.is_absolute() {
                path
            } else {
                anchored = cwd.join(path);
                &anchored
            };
            matched.push(pending.get_mut(path).map(|(capture, seen)| {
                *seen = true;
                *capture
            }));
        }
        if let Some((&path, _)) = pending.iter().find(|(_, (_, seen))| !*seen) {
            return Err(Miss::at(MissKind::FileChanged, Some(path)));
        }
        self.validate_observations(cwd, &matched)
    }
}

pub(super) fn open_record(
    record_path: &Path,
    key: &[u8; 32],
    publication_sha256: Option<&[u8; 32]>,
    capture_publication: bool,
) -> Result<(BuildInputCertificate, File, Metadata), Miss> {
    let unreadable = || Miss::at(MissKind::Unreadable, Some(record_path));
    let record_file = match open_regular_source(record_path) {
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
    let initial = metadata_token(&metadata).ok_or_else(unreadable)?;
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
        current.dev() == metadata.dev() && metadata_token(&current).as_ref() == Some(&initial)
    };
    if !record_file.metadata().is_ok_and(&unchanged)
        || !(host::metadata(record_path).found()).is_ok_and(|now| now.is_some_and(unchanged))
    {
        return Err(unreadable());
    }
    let digest = (publication_sha256.is_some() || capture_publication)
        .then(|| <[u8; 32]>::from(Sha256::digest(&bytes)));
    if publication_sha256.is_some_and(|expected| digest.as_ref() != Some(expected)) {
        return Err(unreadable());
    }
    let mut decoder = rmp_serde::Deserializer::new(bytes.as_slice());
    let record = match BuildRecord::deserialize(&mut decoder) {
        Ok(record) if decoder.get_ref().is_empty() => record,
        _ => return Err(unreadable()),
    };
    if *record.schema_digest != SCHEMA_DIGEST {
        return Err(Miss::at(MissKind::SchemaMismatch, None));
    }
    if &*record.key != key {
        return Err(Miss::at(MissKind::KeyMismatch, None));
    }
    let Ok(path_lengths) = path_lengths(&record.paths) else {
        return Err(unreadable());
    };
    Ok((
        BuildInputCertificate {
            record,
            path_lengths,
            publication_sha256: digest,
        },
        record_file,
        metadata,
    ))
}

fn check_parents(parents: &[&Path]) -> Result<(), Miss> {
    for &parent in parents {
        match publication_residue(parent) {
            Ok(Some(residue)) => {
                return Err(Miss::at(MissKind::PublicationResidue, Some(&residue)));
            }
            Ok(None) => {}
            Err(_) => return Err(Miss::at(MissKind::Unreadable, Some(parent))),
        }
    }
    Ok(())
}

fn check_before_close(
    record_path: &Path,
    key: &[u8; 32],
    cwd: &Path,
    asker: Asker,
    before_close: impl FnOnce(),
) -> Verdict {
    let (certificate, record_file, metadata) =
        match open_record(record_path, key, None, asker == Asker::Publication) {
            Ok(opened) => opened,
            Err(reason) => return Verdict::Miss(reason),
        };
    let record = &certificate.record;
    let path = |index| {
        certificate
            .owned_path(index)
            .filter(|path| path.is_absolute())
    };
    let (Some(output), Some(consumer)) = (path(record.output), path(record.consumer)) else {
        return miss(MissKind::Unreadable, Some(record_path));
    };
    if stat_token(&output).as_ref() != Some(&record.output_token) {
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
    // Admit each ID once, in observation order. Repeated roles must
    // agree on the same generation, even when their path is unchanged.
    let mut products: Vec<(PathBuf, &StatToken)> = Vec::new();
    let mut positions = BTreeMap::<u32, usize>::new();
    for row in &record.products {
        match positions.entry(row.path) {
            std::collections::btree_map::Entry::Occupied(entry) => {
                let (product, token) = &products[*entry.get()];
                if *token != &row.token {
                    return miss(MissKind::ProductChanged, Some(product));
                }
            }
            std::collections::btree_map::Entry::Vacant(entry) => {
                let Some(product) = path(row.path) else {
                    return miss(MissKind::Unreadable, Some(record_path));
                };
                if stat_token(&product).as_ref() != Some(&row.token) {
                    return miss(MissKind::ProductChanged, Some(&product));
                }
                entry.insert(products.len());
                products.push((product, &row.token));
            }
        }
    }
    let mut seen = BTreeSet::new();
    let parents: Vec<_> = output
        .parent()
        .into_iter()
        .chain(products.iter().filter_map(|(product, _)| product.parent()))
        .filter(|parent| seen.insert(*parent))
        .collect();
    if let Err(reason) = check_parents(&parents) {
        return Verdict::Miss(reason);
    }
    if let Err(reason) = certificate.validate(cwd) {
        return Verdict::Miss(reason);
    }
    // Maintenance is due when the record's age has reached the period. A
    // stamp later than `now` is a clock fact, not age: a wall clock that
    // stepped back since the write (a VM host sync, NTP) is not due. A stamp
    // more than one period ahead is a wrong clock at write time; it would
    // otherwise never come due, so it is due (HF-1118).
    let age = now_ns().saturating_sub(record.maintained_at_ns);
    if asker != Asker::Compiler
        && !(-MAINTENANCE_INTERVAL_NS..MAINTENANCE_INTERVAL_NS).contains(&age)
    {
        return miss(MissKind::MaintenanceDue, None);
    }
    let (result_json, native_plan) = match record.result_json.as_deref() {
        Some(text) if asker == Asker::Compiler => (Some(text.to_owned()), None),
        Some(text) => {
            let Some((rendered, native_plan)) =
                render_build_result(text, &output, &consumer, &products)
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
            products[positions[&record.consumer]].1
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
        .and_then(|certificate| certificate.validate_native_product(&plan.cwd, &consumer, token));
        if let Err(reason) = admitted {
            return Verdict::Miss(reason);
        }
    }
    before_close();
    // A publisher may have staged a journal without replacing any file.
    // Scan before token checks so a replacement during the scan is fenced.
    if let Err(reason) = check_parents(&parents) {
        return Verdict::Miss(reason);
    }
    // A different build can publish a journal-free atomic replacement while
    // input validation runs. Fence every published generation at the decision.
    if stat_token(&output).as_ref() != Some(&record.output_token) {
        return miss(MissKind::OutputChanged, Some(&output));
    }
    for (product, token) in &products {
        if stat_token(product).as_ref() != Some(*token) {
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
    let native_run =
        native_plan.map(|plan| {
            let mut admitted = vec![(output.clone(), record.output_token.clone())];
            // Both fences checked every role. Transfer each distinct path ID
            // only once, even if many roles share the same published file.
            admitted.extend(products.into_iter().filter_map(|(product, token)| {
                (product != output).then(|| (product, token.clone()))
            }));
            Box::new(NativeRunHit {
                plan,
                products: admitted,
            })
        });
    Verdict::Hit(Hit {
        consumer,
        result_json,
        warnings: record.warnings.clone(),
        use_stamp: record
            .use_stamp
            .as_ref()
            .map(|stamp| PathBuf::from(std::ffi::OsStr::from_bytes(stamp))),
        native_run,
        publication: certificate.publication_sha256.map(|sha256| {
            Box::new(PublishedBuildCertificate {
                record_path: record_path.to_path_buf(),
                key: *key,
                sha256,
            })
        }),
    })
}

/// Replay a complete build report after admitting its recorded products.
fn render_build_result(
    text: &str,
    output: &Path,
    consumer: &Path,
    products: &[(PathBuf, &StatToken)],
) -> Option<(String, Option<NativeRunPlan>)> {
    let mut result: RecordedCommand = serde_json::from_str(text).ok()?;
    let RecordedCommand::Build(BuildReport::Ok { data, .. }) = &mut result;
    let paths: BTreeSet<_> = products.iter().map(|(path, _)| path.as_path()).collect();
    let published = |path: &Path| path == output || paths.contains(path);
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
    let report = result.encode().ok()?;
    Some((report, native_run))
}

#[cfg(test)]
mod tests {
    use super::super::schema_generated::{DirectoryRow, FileRow, ProductRow};
    use std::fs;

    use super::*;
    use serde_bytes::{ByteArray, ByteBuf};

    // The guard ends the directory's lifetime with the test.
    struct Scratch {
        path: PathBuf,
        _artifacts: super::super::cargo_test_artifacts::CargoTestArtifacts,
    }

    impl Scratch {
        fn new(name: &str) -> Self {
            let artifacts = super::super::cargo_test_artifacts::CargoTestArtifacts::new(&format!(
                "molt-launcher-record-{name}"
            ))
            .expect("Cargo-owned scratch");
            Self {
                path: artifacts.path().to_path_buf(),
                _artifacts: artifacts,
            }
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
            result_json: None,
            warnings: Vec::new(),
            late_tir: None,
            products: Vec::<ProductRow>::new(),
            files: vec![FileRow {
                path: source_id,
                token: stat_token(source).expect("source token"),
                validation: FileValidation::Checksum,
                sha256: Some(ByteArray::new(
                    stable_sha256(
                        source,
                        &stat_token(source).expect("source token"),
                        &mut Vec::new(),
                    )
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
        let root = scratch.path;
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
        let root = scratch.path.join("sdk");
        let directory = root.join("package");
        let source = directory.join("module.py");
        fs::create_dir_all(&directory).expect("source directory");
        fs::write(&source, b"value = 17\n").expect("source");
        let (capture, bytes) = SourceCapture::read_rooted(&root, &source).expect("capture");
        assert_eq!(bytes, b"value = 17\n");
        assert!(capture.is_current());

        let relocated = scratch.path.join("relocated");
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
        let imports = scratch.path.join("imports");
        let source = imports.join("app.py");
        let absent = imports.join("absent.py");
        let output = scratch.path.join("app");
        let record_path = scratch.path.join("build.record");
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
            check(&record_path, &key, &scratch.path),
            Verdict::Miss(Miss {
                kind: MissKind::OutputChanged,
                ..
            })
        ));
        let certificate = BuildInputCertificate::read_published(&record_path, &key, &digest)
            .expect("same record and request");
        assert_eq!(certificate.validate(&scratch.path), Ok(()));
        let (captured, bytes) = SourceCapture::read(&source).expect("capture source");
        assert_eq!(bytes, b"value = 17\n");
        assert_eq!(
            certificate.validate_source_captures(&scratch.path, [&captured, &captured]),
            Ok(())
        );
        let unrelated = scratch.path.join("unrelated.py");
        fs::write(&unrelated, &bytes).expect("unrecorded source");
        let (unrecorded, _) = SourceCapture::read(&unrelated).expect("capture unrecorded source");
        assert_eq!(
            certificate.validate_source_captures(&scratch.path, [&unrecorded]),
            Err(Miss::at(MissKind::FileChanged, Some(&unrelated)))
        );

        record.result_json = Some(String::from("{}"));
        let replacement = scratch.path.join("replacement.record");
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
            certificate.validate_source_captures(&scratch.path, [&captured]),
            Err(Miss::at(MissKind::LookupChanged, Some(&absent)))
        );
        fs::remove_file(&absent).expect("provider withdrawn");
        assert_eq!(certificate.validate(&scratch.path), Ok(()));

        let equal = imports.join("equal.py");
        fs::write(&equal, &bytes).expect("equivalent replacement");
        fs::rename(&equal, &source).expect("publish equivalent replacement");
        assert_eq!(certificate.validate(&scratch.path), Ok(()));
        assert_eq!(
            certificate.validate_source_captures(&scratch.path, [&captured]),
            Err(Miss::at(MissKind::FileChanged, Some(&source)))
        );

        fs::write(&source, b"value = 42\n").expect("same-size new source");
        let (different, _) = SourceCapture::read(&source).expect("capture different source");
        assert_eq!(
            certificate.validate_source_captures(&scratch.path, [&different]),
            Err(Miss::at(MissKind::FileChanged, Some(&source)))
        );
        assert_eq!(
            certificate.validate(&scratch.path),
            Err(Miss::at(MissKind::FileChanged, Some(&source)))
        );
        fs::write(&source, b"value = 17\n").expect("restore original source");
        assert_eq!(certificate.validate(&scratch.path), Ok(()));
    }

    #[test]
    fn a_record_holds_until_one_of_its_rows_changes() {
        let scratch = Scratch::new("rows");
        let root = scratch.path.join("project");
        fs::create_dir_all(&root).expect("project");
        let source = root.join("app.py");
        fs::write(&source, b"print(1)\n").expect("source");
        let output = scratch.path.join("app");
        fs::write(&output, b"binary").expect("output");
        let key = [7u8; 32];
        let record_path = scratch.path.join("record.rec");
        let record = record_for(&root, &output, &source, key);
        fs::write(&record_path, rmp_serde::to_vec(&record).expect("encode")).expect("record");

        let hit = check(&record_path, &key, &scratch.path);
        assert_eq!(
            hit,
            Verdict::Hit(Hit {
                consumer: output.clone(),
                result_json: None,
                warnings: Vec::new(),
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
            kind(check(&record_path, &[8u8; 32], &scratch.path)),
            Some(MissKind::KeyMismatch)
        );
        assert_eq!(
            kind(check(
                &scratch.path.join("missing.rec"),
                &key,
                &scratch.path
            )),
            Some(MissKind::NoRecord)
        );
        // The lowest changed row decides: the file row precedes the directory.
        fs::write(root.join("absent.py"), b"").expect("create the absent lookup");
        assert_eq!(
            kind(check(&record_path, &key, &scratch.path)),
            Some(MissKind::DirectoryChanged)
        );
        fs::write(&source, b"print(2)\n").expect("edit");
        assert_eq!(
            kind(check(&record_path, &key, &scratch.path)),
            Some(MissKind::FileChanged)
        );

        let mut foreign = record.clone();
        foreign.schema_digest = ByteArray::new([0u8; 32]);
        fs::write(&record_path, rmp_serde::to_vec(&foreign).expect("encode")).expect("record");
        assert_eq!(
            kind(check(&record_path, &key, &scratch.path)),
            Some(MissKind::SchemaMismatch)
        );
        fs::write(&record_path, b"\xc1 not a record").expect("garbage");
        assert_eq!(
            kind(check(&record_path, &key, &scratch.path)),
            Some(MissKind::Unreadable)
        );
    }

    #[test]
    fn exact_names_do_not_follow_case_only_renames() {
        let scratch = Scratch::new("case-rename");
        let root = scratch.path.canonicalize().unwrap();
        let old = root.join("widget.py");
        let new = root.join("Widget.py");
        let output = root.join("out");
        fs::write(&old, b"value = 1").unwrap();
        fs::write(&output, b"image").unwrap();
        let mut record = record_for(&root, &output, &old, [7; 32]);
        let path = record.files[0].path;
        record.directories.clear();
        record.probes[0].kind = ProbeKind::EntryAbsent;
        record.probes.push(ProbeRow {
            path,
            kind: ProbeKind::EntryResolved,
            errno: 0,
            target: path,
            file_type: 0o100000, // S_IFREG on both Darwin and Linux
        });
        let certificate = BuildInputCertificate {
            path_lengths: path_lengths(&record.paths).unwrap(),
            record,
            publication_sha256: None,
        };
        fs::write(root.join("Absent.py"), b"other spelling").unwrap();
        assert_eq!(certificate.validate(&root), Ok(()));
        fs::rename(&old, &new).unwrap();
        let reason = if old.exists() {
            MissKind::LookupChanged
        } else {
            MissKind::FileChanged
        };
        assert_eq!(
            certificate.validate(&root),
            Err(Miss::at(reason, Some(&old)))
        );
    }

    #[test]
    fn sibling_probes_keep_exact_parents_and_recheck_links() {
        use std::os::unix::fs::symlink;
        let scratch = Scratch::new("sibling-probes");
        let root = scratch.path.canonicalize().unwrap();
        let left = root.join("left");
        let right = root.join("right");
        let alias = root.join("alias");
        fs::create_dir(&left).unwrap();
        fs::create_dir(&right).unwrap();
        fs::write(left.join("longer-name"), b"").unwrap();
        fs::write(left.join("x"), b"").unwrap();
        fs::write(right.join("next"), b"").unwrap();
        symlink(&left, &alias).unwrap();
        symlink("../right/next", left.join("link")).unwrap();

        // Drive one memo in a fixed order independent of worker count.
        let mut memo = ProbeMemo::default();
        let mut check = |parent, directory: &Path, leaf: &str, expected: Option<PathBuf>| {
            let node = PathNode {
                parent,
                name: ByteBuf::from(leaf.as_bytes().to_vec()),
            };
            let probe = resolved_probe(
                &node,
                directory.join(leaf).as_os_str().as_bytes(),
                root.as_os_str().as_bytes(),
                &mut memo,
            );
            match (probe, expected) {
                (ProbeOutcome::Absent, None) => {}
                (ProbeOutcome::Resolved { path, .. }, Some(target)) => {
                    assert_eq!(path, target.as_os_str().as_bytes());
                }
                other => panic!("unexpected sibling probe for {leaf}: {other:?}"),
            }
        };
        check(0, &left, "longer-name", Some(left.join("longer-name")));
        check(0, &left, "x", Some(left.join("x")));
        check(0, &left, "missing", None);
        check(0, &left, "link", Some(right.join("next")));
        check(0, &left, "x", Some(left.join("x")));
        let missing_parent = left.join("absent");
        check(1, &missing_parent, "x", None);
        check(1, &missing_parent, "longer-name", None);
        check(2, &alias, "x", Some(left.join("x")));
        fs::remove_file(&alias).unwrap();
        symlink(&right, &alias).unwrap();
        check(2, &alias, "next", Some(right.join("next")));
    }

    #[test]
    fn stat_times_preserve_wire_boundaries_without_wrapping() {
        assert_eq!(stat_ns(-9_223_372_037, 145_224_191), None);
        assert_eq!(stat_ns(-9_223_372_037, 145_224_192), Some(i64::MIN));
        assert_eq!(stat_ns(9_223_372_036, 854_775_807), Some(i64::MAX));
        assert_eq!(stat_ns(9_223_372_036, 854_775_808), None);
        assert_eq!(stat_ns(i64::MAX, 0), None);
    }

    #[test]
    fn malformed_rows_and_expired_maintenance_refuse_replay() {
        let scratch = Scratch::new("malformed");
        let source = scratch.path.join("app.py");
        let output = scratch.path.join("app");
        let record_path = scratch.path.join("record.rec");
        fs::write(&source, b"print(1)\n").expect("source");
        fs::write(&output, b"binary").expect("output");
        fs::write(&record_path, b"").expect("record coordinate");
        let key = [7u8; 32];
        let mut record = record_for(&scratch.path, &output, &source, key);
        record.maintained_at_ns -= MAINTENANCE_INTERVAL_NS + 1;
        let reason = |record: &BuildRecord| {
            fs::write(&record_path, rmp_serde::to_vec(record).expect("encode")).expect("record");
            match check(&record_path, &key, &scratch.path) {
                Verdict::Miss(miss) => miss.kind,
                Verdict::Hit(_) => panic!("invalid record hit"),
            }
        };
        assert_eq!(reason(&record), MissKind::MaintenanceDue);
        record.maintained_at_ns = now_ns();
        let mut trailing = rmp_serde::to_vec(&record).unwrap();
        trailing.push(0xc1);
        fs::write(&record_path, trailing).unwrap();
        assert_eq!(
            check(&record_path, &key, &scratch.path),
            miss(MissKind::Unreadable, Some(&record_path))
        );

        // An unrelated invalid component must still reject the frame before
        // an otherwise actionable output miss, even if no row names it.
        record.output_token.size += 1;
        assert_eq!(reason(&record), MissKind::OutputChanged);
        for (parent, name) in [
            (record.paths.len() as u32, b"self".to_vec()),
            (NO_PATH, b"a/b".to_vec()),
            (NO_PATH, b"a\0b".to_vec()),
            (NO_PATH, vec![b'x'; libc::PATH_MAX as usize]),
        ] {
            record.paths.push(PathNode {
                parent,
                name: ByteBuf::from(name),
            });
            assert_eq!(reason(&record), MissKind::Unreadable);
            record.paths.pop();
        }
        record.output_token.size -= 1;
        record.files[0].path = NO_PATH;
        assert_eq!(reason(&record), MissKind::Unreadable);
    }

    #[test]
    fn a_record_stamped_after_now_is_current() {
        // A wall clock that steps back 160 ms every 10 s (a VM host sync)
        // leaves a fresh record stamped in the future (HF-1118).
        let scratch = Scratch::new("future-stamp");
        let source = scratch.path.join("app.py");
        let output = scratch.path.join("app");
        let record_path = scratch.path.join("record.rec");
        fs::write(&source, b"print(1)\n").expect("source");
        fs::write(&output, b"binary").expect("output");
        // The directory row binds the record file: reserve it first.
        fs::write(&record_path, b"").expect("record coordinate");
        let key = [7u8; 32];
        let mut record = record_for(&scratch.path, &output, &source, key);
        record.maintained_at_ns = now_ns() + 200_000_000;
        fs::write(&record_path, rmp_serde::to_vec(&record).expect("encode")).expect("record");
        assert!(matches!(
            check(&record_path, &key, &scratch.path),
            Verdict::Hit(_)
        ));
    }

    #[test]
    fn a_publisher_replacing_any_product_during_validation_refuses_replay() {
        for additional in [false, true] {
            let scratch = Scratch::new("replacement");
            let source = scratch.path.join("app.py");
            let output = scratch.path.join("app");
            let product = scratch.path.join("linked");
            let record_path = scratch.path.join("record.rec");
            fs::write(&source, b"print(1)\n").expect("source");
            fs::write(&output, b"binary").expect("output");
            fs::write(&product, b"linked binary").expect("product");
            fs::write(&record_path, b"").expect("record coordinate");
            let key = [7u8; 32];
            let mut record = record_for(&scratch.path, &output, &source, key);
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
            let verdict =
                check_before_close(&record_path, &key, &scratch.path, Asker::Launcher, || {
                    // A legal single-output publisher can atomically replace its
                    // destination without leaving a multi-product journal.
                    let stage = scratch.path.join("replacement");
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
    fn a_late_journal_in_a_product_only_parent_refuses_replay_without_refresh() {
        let scratch = Scratch::new("residue");
        let output = scratch.path.join("app.wasm");
        let source = scratch.path.join("app.py");
        let sidecars = scratch.path.join("sidecars");
        let product = sidecars.join("linked");
        let record_path = scratch.path.join("record.rec");
        fs::create_dir(&sidecars).unwrap();
        fs::write(&source, b"print(1)\n").unwrap();
        fs::write(&output, b"module").unwrap();
        fs::write(&product, b"linked").unwrap();
        fs::write(&record_path, []).unwrap();
        let key = [7; 32];
        let mut record = record_for(&scratch.path, &output, &source, key);
        let parent = record.paths.len() as u32;
        record.paths.push(PathNode {
            parent: record.paths[record.output as usize].parent,
            name: ByteBuf::from(b"sidecars".to_vec()),
        });
        record.paths.push(PathNode {
            parent,
            name: ByteBuf::from(b"linked".to_vec()),
        });
        let row = ProductRow {
            path: parent + 1,
            token: stat_token(&product).unwrap(),
        };
        record.products = vec![row.clone(), row];
        let journal =
            sidecars.join(".molt-artifact-publication-v3-0123456789abcdef0123456789abcdef.json");
        let stage = sidecars.join(".molt-artifact-publication-v3-0123456789abcdef0123456789abcdef.json.stage-0123456789abcdef0123456789abcdef.tmp");
        let file = File::create(&record_path).unwrap();
        fs::write(&record_path, rmp_serde::to_vec(&record).unwrap()).unwrap();
        for (asker, residue) in [(Asker::Publication, &stage), (Asker::Launcher, &journal)] {
            file.set_modified(UNIX_EPOCH).unwrap();
            let verdict = check_before_close(&record_path, &key, &scratch.path, asker, || {
                fs::write(residue, b"{}").unwrap();
            });
            assert_eq!(verdict, miss(MissKind::PublicationResidue, Some(residue)));
            assert_eq!(file.metadata().unwrap().modified().unwrap(), UNIX_EPOCH);
            fs::remove_file(residue).unwrap();
            assert!(matches!(
                check(&record_path, &key, &scratch.path),
                Verdict::Hit(_)
            ));
        }
        record.products[1].token.size += 1;
        fs::write(&record_path, rmp_serde::to_vec(&record).unwrap()).unwrap();
        assert_eq!(
            check(&record_path, &key, &scratch.path),
            miss(MissKind::ProductChanged, Some(&product))
        );
    }
}
