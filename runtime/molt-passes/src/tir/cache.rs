//! Incremental compilation cache for TIR functions.
//!
//! A content-addressed store: unchanged functions are not recompiled between
//! pipeline invocations, and concurrent compiler processes share the work.
//! Each artifact lives at `cache_dir/functions/<hash>.bin` as an authenticated
//! envelope (magic, kind, key, payload length, SHA-256 of the payload), so a
//! reader verifies everything it serves. Managed consumers share one namespace
//! lease with each other; publication needs no per-artifact lock or flush:
//!
//! - `put` publishes with a no-clobber hard link from a unique temporary file.
//!   The first writer wins; a later writer compares payloads. An equal payload
//!   is a reuse. A different payload quarantines the key: a poison sidecar
//!   (`<hash>.poison`) makes every later read miss and every later write fail.
//! - `get` verifies the envelope. Torn or corrupt files are crash residue; they
//!   are retired and read as misses.
//! - The writer owns managed cache capacity. Each active consumer holds a
//!   nonblocking shared namespace lease. One root budget covers every managed
//!   namespace: a writer reserves from the root ledger before it stages an
//!   artifact, and that reservation ends idle and least recently used
//!   namespaces nobody holds ([`ledger`]). Nothing sweeps.
//!
//! This is the design of Go's build cache (`cmd/go/internal/cache`: unlocked
//! reads and writes, checksum-verified reads, `trim.txt`-gated trimming,
//! hourly mtime refresh) and of ccache. Nothing is flushed to stable storage:
//! the cache is advisory, and verification turns any crash residue into a
//! miss. Opening a cache performs no I/O.

use std::borrow::BorrowMut;
use std::ffi::OsStr;
use std::fs::{File, Metadata};
use std::io::{self, Read, Write};
use std::ops::{Deref, Range};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, LazyLock, Mutex, MutexGuard, PoisonError};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use molt_ir::backend_environment::{BackendEnv, BackendEnvironment};
use molt_ir::backend_product::{
    BackendProductContext, ConstituentCacheOwnership, LoadedBackendProduct,
};
use molt_ir::content_digest::CompilationCacheKey;
use sha2::{Digest, Sha256};

use crate::resident_cache::ResidentCache;

const BACKEND_CACHE_NAMESPACE_VERSION: &str = "molt-backend-tir-cache-v9-ledger-bounded-root";
#[derive(serde::Deserialize)]
struct BackendCacheLayout {
    directory: String,
    tag: String,
    artifact_magic: String,
    max_entries: usize,
    disk_mib: u64,
}

// Immutable package metadata. Lazy initialization parses only the embedded
// distribution table and never consults a build, process setting, or file.
static MANAGED_LAYOUT: LazyLock<BackendCacheLayout> = LazyLock::new(|| {
    serde_json::from_str(include_str!(
        "../../../../src/molt/backend_cache_layout.json"
    ))
    .expect("valid packaged backend cache layout")
});
const CACHE_ARTIFACT_KEY_BYTES: usize = 64;
const CACHE_ARTIFACT_DIGEST_BYTES: usize = 32;
fn cache_artifact_header_bytes() -> usize {
    MANAGED_LAYOUT.artifact_magic.len()
        + 1
        + CACHE_ARTIFACT_KEY_BYTES
        + 8
        + CACHE_ARTIFACT_DIGEST_BYTES
}
const CACHE_FUNCTIONS_DIR: &str = "functions";
const CACHE_TRIM_STAMP_FILE: &str = "trim.txt";
const CACHE_TRIM_LOCK_FILE: &str = ".trim.lock";
/// The Cache Directory Tagging Specification (https://bford.info/cachedir/):
/// backup and archive tools skip a directory whose `CACHEDIR.TAG` starts with
/// the signature line, and lane retirement treats it as regenerable. Cargo
/// writes the same file into `target/`.
const CACHEDIR_TAG_FILE: &str = "CACHEDIR.TAG";
const CACHEDIR_TAG: &[u8] = b"Signature: 8a477f597d28d172789f06886806bc55\n\
# This file is a cache directory tag created by Molt.\n\
# For information about cache directory tags see https://bford.info/cachedir/\n";
/// Minimum time between trims of one namespace.
/// Granularity of on-disk recency: a hit rewrites an artifact's modification
/// time only when it is older than this, so hits stay read-only in practice.
const CACHE_RECENCY_INTERVAL: Duration = Duration::from_secs(60 * 60);
const DEFAULT_MEMORY_CACHE_BYTES_FALLBACK: usize = 64 * 1024 * 1024;
const DEFAULT_MEMORY_CACHE_AVAILABLE_BYTES_MIN: usize = 8 * 1024 * 1024;
const DEFAULT_MEMORY_CACHE_BYTES_MIN: usize = 32 * 1024 * 1024;
const DEFAULT_MEMORY_CACHE_BYTES_MAX: usize = 512 * 1024 * 1024;
const DEFAULT_MEMORY_CACHE_AVAILABLE_DIVISOR: usize = 128;
const DEFAULT_MEMORY_CACHE_TOTAL_DIVISOR: usize = 512;

enum NamespaceDisposition {
    Explicit,
    Managed {
        active: Option<File>,
        product: Option<Arc<LoadedBackendProduct>>,
    },
    Revoked,
}

/// Content-addressed cache for compiled TIR functions.
///
/// Key: hex-encoded hash of (cache namespace + function signature + body bytes).
/// Value: cached compilation artifact, resident in memory and stored on disk.
pub struct CompilationCache {
    /// Namespace directory (e.g. `.molt_cache/<namespace>/`).
    cache_dir: PathBuf,
    functions_dir: PathBuf,
    disposition: NamespaceDisposition,
    /// Whether the first write still has to tag `cache_dir`.
    tag_pending: bool,
    staging: Arc<CacheStaging>,

    /// Resident ownership: payloads, keys, quarantine paths and entry storage.
    resident: ResidentCache<Arc<str>, ResidentEntry>,
    artifact_header: Vec<u8>,

    /// Maximum ordinary artifacts on disk: of the whole managed root for a
    /// managed namespace, of this directory for an explicit cache's trim.
    max_entries: usize,
    /// Maximum bytes on disk, with the same scope. Only explicit caches
    /// may keep larger envelopes in their bounded resident store.
    max_persistent_bytes: u64,
    /// The unspent part of this consumer's root ledger reservations.
    reserved: ledger::Quota,
    /// A refused consumer retains only the diagnostic until close.
    refused: Option<String>,
    telemetry: CompilationCacheTelemetry,
}

/// The verified payload of a cache artifact. A disk hit retains its read
/// buffer and exposes only the admitted payload range.
#[derive(Clone, Debug)]
pub struct CachedArtifact(Arc<CachePayload>);

impl CachedArtifact {
    pub(crate) fn from_published_payload(bytes: Vec<u8>) -> Self {
        Self(Arc::new(CachePayload {
            bytes,
            payload_start: 0,
        }))
    }

    pub(crate) fn allocation_bytes(&self) -> usize {
        self.0
            .bytes
            .capacity()
            .saturating_add(std::mem::size_of::<CachePayload>())
            .saturating_add(2 * std::mem::size_of::<usize>())
    }
}

impl Deref for CachedArtifact {
    type Target = [u8];

    fn deref(&self) -> &[u8] {
        self.0.payload()
    }
}

#[derive(Debug)]
struct CachePayload {
    bytes: Vec<u8>,
    payload_start: usize,
}

impl CachePayload {
    fn payload(&self) -> &[u8] {
        &self.bytes[self.payload_start..]
    }
}

/// A resident artifact payload.
#[derive(Debug)]
struct ResidentEntry {
    data: CachedArtifact,
    /// Precomputed so the quarantine probe on a warm hit allocates nothing.
    poison_path: PathBuf,
    disk_check: Option<Box<ResidentDiskCheck>>,
}

impl ResidentEntry {
    fn matches_disk(&mut self, content_hash: &str, header: &mut Vec<u8>) -> bool {
        self.disk_check.as_mut().is_none_or(|resident| {
            if resident.custody == ResidentDiskCustody::Fenced {
                return false;
            }
            match read_artifact_digest(&resident.path, content_hash, header) {
                Ok(Some(digest)) if digest == resident.digest => {
                    resident.custody = ResidentDiskCustody::Published;
                    true
                }
                Ok(Some(_)) => {
                    resident.custody = ResidentDiskCustody::Fenced;
                    false
                }
                Ok(None) => resident.custody == ResidentDiskCustody::Provisional,
                Err(_) => false,
            }
        })
    }

    fn has_disk_conflict(&self) -> bool {
        self.disk_check
            .as_ref()
            .is_some_and(|resident| resident.custody == ResidentDiskCustody::Fenced)
    }
}

#[derive(Debug)]
struct ResidentDiskCheck {
    path: PathBuf,
    digest: [u8; CACHE_ARTIFACT_DIGEST_BYTES],
    custody: ResidentDiskCustody,
}

#[derive(Debug, PartialEq, Eq)]
enum ResidentDiskCustody {
    Provisional,
    Published,
    Fenced,
}

enum ResidentBacking {
    MemoryOnly(PathBuf),
    Published,
}

enum ResidentLookup {
    Vacant,
    Fenced,
    Hit(CachedArtifact),
}

enum ResidentWrite {
    CheckDisk,
    Fenced,
    Reuse(Option<CachedArtifact>),
    Conflict(CachedArtifact),
}

enum DiskLookup<T> {
    Miss,
    Hit(T),
    Corrupt { path: PathBuf, error: String },
}

pub struct CompilationCacheRead<T> {
    index: usize,
    resident: bool,
    lookup: DiskLookup<T>,
}

#[derive(Default)]
struct CacheStaging {
    next_sequence: AtomicU64,
}

impl CacheStaging {
    fn sequence(&self) -> u64 {
        self.next_sequence.fetch_add(1, Ordering::Relaxed)
    }
}

/// The files of one key. Their readers and writers in several processes and
/// threads agree by the order of links and sidecars, so no use holds a lock.
struct ArtifactFile {
    artifact: PathBuf,
    poison: PathBuf,
    max_bytes: u64,
}

/// A write that has its space and is not on disk.
struct PendingWrite {
    file: ArtifactFile,
    functions_dir: PathBuf,
    staging: Arc<CacheStaging>,
    quota: ledger::Quota,
}

enum BegunWrite {
    Reuse(Option<CachedArtifact>),
    Memory(PathBuf),
    File(PendingWrite),
}

enum Linked {
    Published,
    Equal,
    Poisoned,
    Differs(Vec<u8>),
}

struct LinkedWrite {
    corruptions: u64,
    outcome: Result<Linked, String>,
}

impl BegunWrite {
    fn link(&self, content_hash: &str, artifact: &[u8]) -> LinkedWrite {
        let mut corruptions = 0;
        let outcome = match self {
            Self::File(write) => write.link(content_hash, artifact, &mut corruptions),
            Self::Reuse(_) | Self::Memory(_) => Ok(Linked::Equal),
        };
        LinkedWrite {
            corruptions,
            outcome,
        }
    }
}

impl PendingWrite {
    fn link(
        &self,
        content_hash: &str,
        artifact: &[u8],
        corruptions: &mut u64,
    ) -> Result<Linked, String> {
        let envelope = encode_cache_envelope(content_hash, CacheEnvelopeKind::Artifact, artifact);
        let stem = format!("{content_hash}.bin");
        let temp = write_unique_temp_file(&self.staging, &self.functions_dir, &stem, &envelope)
            .map_err(|error| {
                format!(
                    "persistent compilation cache cannot stage {content_hash} in {}: {error}",
                    self.functions_dir.display()
                )
            })?;
        let linked = self.file.link(content_hash, &temp, artifact, corruptions);
        let _ = std::fs::remove_file(&temp);
        linked
    }
}

impl ArtifactFile {
    fn probe<T>(
        &self,
        content_hash: &str,
        project: impl FnOnce(CachePayload) -> T,
    ) -> DiskLookup<T> {
        let Ok(Some(envelope)) = read_file_bounded(&self.artifact, self.max_bytes) else {
            // A read budget or I/O failure is not evidence of corrupt bytes.
            return DiskLookup::Miss;
        };
        // A quarantine names the poison sidecar before it retires the
        // artifact, so a reader inside that window must still miss.
        if !matches!(quarantine_probe(&self.poison), Ok(false)) {
            return DiskLookup::Miss;
        }
        match decode_artifact_envelope(content_hash, &envelope.bytes) {
            Ok(payload) => {
                let payload_start = envelope.bytes.len() - payload.len();
                refresh_recency(&self.artifact, envelope.modified, SystemTime::now());
                DiskLookup::Hit(project(CachePayload {
                    bytes: envelope.bytes,
                    payload_start,
                }))
            }
            Err(error) => DiskLookup::Corrupt {
                path: self.artifact.clone(),
                error,
            },
        }
    }

    /// Link the staged envelope into place without replacing an incumbent.
    fn link(
        &self,
        content_hash: &str,
        temp: &Path,
        artifact: &[u8],
        corruptions: &mut u64,
    ) -> Result<Linked, String> {
        // A corrupt incumbent is crash residue: retire it and link once more.
        for _ in 0..2 {
            match std::fs::hard_link(temp, &self.artifact) {
                Ok(()) => {
                    // A quarantine names its poison sidecar before it retires
                    // the incumbent. A link that landed after that retirement
                    // therefore sees the sidecar here and must not stand.
                    if !matches!(quarantine_probe(&self.poison), Ok(false)) {
                        if let Err(error) = retire_cache_file(&self.artifact) {
                            eprintln!("MOLT_CACHE: {error}");
                        }
                        return Ok(Linked::Poisoned);
                    }
                    return Ok(Linked::Published);
                }
                Err(error) if error.kind() == std::io::ErrorKind::AlreadyExists => {}
                Err(error) => {
                    return Err(format!(
                        "cannot publish cache artifact {}: {error}",
                        self.artifact.display()
                    ));
                }
            }
            let Some(incumbent) = read_file_bounded(&self.artifact, self.max_bytes)
                .map_err(|error| error.to_string())?
            else {
                // Retired by a concurrent reader or trim: link again.
                continue;
            };
            match decode_artifact_envelope(content_hash, &incumbent.bytes) {
                Ok(existing) if existing == artifact => {
                    refresh_recency(&self.artifact, incumbent.modified, SystemTime::now());
                    return Ok(Linked::Equal);
                }
                Ok(existing) => return Ok(Linked::Differs(existing.to_vec())),
                Err(_) => {
                    *corruptions += 1;
                    retire_cache_file(&self.artifact)?;
                }
            }
        }
        Err(format!(
            "cache artifact {} changed during publication",
            self.artifact.display()
        ))
    }
}

#[derive(Debug, Clone, Copy, Default, Eq, PartialEq)]
pub struct CompilationCacheTelemetry {
    pub memory_hits: u64,
    pub disk_hits: u64,
    pub misses: u64,
    pub writes: u64,
    pub reuses: u64,
    pub corruptions: u64,
    pub nondeterminism_quarantines: u64,
    pub trims: u64,
    pub evicted_entries: u64,
    pub evicted_namespaces: u64,
    pub evicted_persistent_bytes: u64,
    pub temp_files_retired: u64,
}

#[derive(Debug, Clone, Copy, Default, Eq, PartialEq)]
pub struct CompilationCacheStats {
    pub resident_entries: usize,
    /// Charged key/path/payload/entry ownership, not process RSS.
    pub resident_bytes: usize,
    pub max_entries: usize,
    pub max_resident_bytes: usize,
    pub max_persistent_bytes: u64,
    pub telemetry: CompilationCacheTelemetry,
}

#[derive(Debug, Clone, Eq, PartialEq)]
pub enum CompilationCacheWriteError {
    Unavailable(String),
    Integrity(String),
}

impl std::fmt::Display for CompilationCacheWriteError {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Unavailable(detail) | Self::Integrity(detail) => formatter.write_str(detail),
        }
    }
}

#[derive(Debug, Clone, Copy, Eq, PartialEq)]
enum CacheEnvelopeKind {
    Artifact = 0,
    Poison = 1,
}

impl CacheEnvelopeKind {
    fn from_byte(byte: u8) -> Result<Self, String> {
        match byte {
            0 => Ok(Self::Artifact),
            1 => Ok(Self::Poison),
            _ => Err(format!("unknown cache envelope kind {byte}")),
        }
    }
}

// ---------------------------------------------------------------------------
// CompilationCache implementation
// ---------------------------------------------------------------------------

impl CompilationCache {
    /// Open the compilation cache rooted at `cache_dir` with default limits.
    pub fn open(environment: &BackendEnvironment, cache_dir: PathBuf) -> Self {
        Self::open_with_limits(
            cache_dir,
            default_memory_cache_limit_bytes(environment),
            default_persistent_cache_max_entries(environment),
            default_persistent_cache_max_bytes(environment),
        )
    }

    /// Open the namespace of the running backend binary under the process's
    /// cache root (see [`backend_cache_dir`]), or `None` when the process has no root.
    pub fn open_backend_namespace(
        environment: &BackendEnvironment,
        product: &BackendProductContext,
    ) -> Option<Self> {
        backend_cache_root(environment, product)
            .map(|root| Self::open_backend_namespace_under(environment, product, root))
    }

    /// Open the namespace of the running backend binary under `root`, for a
    /// process whose own environment and current directory do not name its
    /// cache (the JIT runner's are the program's).
    pub fn open_backend_namespace_under(
        environment: &BackendEnvironment,
        product: &BackendProductContext,
        root: PathBuf,
    ) -> Self {
        match backend_cache_namespace(environment, product, &root) {
            Some((directory, product)) => Self::open_managed(environment, directory, product),
            None => {
                let mut cache = Self::open(environment, root);
                cache.disposition = NamespaceDisposition::Revoked;
                cache
            }
        }
    }

    /// Open artifacts keyed by a shared producer contract and an optional
    /// explicit root. The namespace participates in ordinary cache retention.
    pub fn open_shared_backend_namespace(
        environment: &BackendEnvironment,
        product: &BackendProductContext,
        root: Option<PathBuf>,
        mut identity: CompilationCacheKey,
    ) -> Option<Self> {
        identity.field(
            b"backend-cache-namespace",
            BACKEND_CACHE_NAMESPACE_VERSION.as_bytes(),
        );
        let root = root.or_else(|| backend_cache_root(environment, product))?;
        Some(Self::open_managed(
            environment,
            root.join(&MANAGED_LAYOUT.directory)
                .join(identity.finish_hex()),
            None,
        ))
    }

    fn open_managed(
        environment: &BackendEnvironment,
        directory: PathBuf,
        product: Option<Arc<LoadedBackendProduct>>,
    ) -> Self {
        let mut cache = Self::open(environment, directory);
        cache.disposition = NamespaceDisposition::Managed {
            active: None,
            product,
        };
        cache
    }

    /// Open a compilation cache with an explicit in-memory cap.
    pub fn open_with_memory_limit(
        environment: &BackendEnvironment,
        cache_dir: PathBuf,
        max_memory_bytes: usize,
    ) -> Self {
        Self::open_with_limits(
            cache_dir,
            max_memory_bytes,
            default_persistent_cache_max_entries(environment),
            default_persistent_cache_max_bytes(environment),
        )
    }

    /// Open a compilation cache with explicit resident, entry and
    /// persistent-byte ceilings.
    pub fn open_with_limits(
        cache_dir: PathBuf,
        max_memory_bytes: usize,
        max_entries: usize,
        max_persistent_bytes: u64,
    ) -> Self {
        let functions_dir = cache_dir.join(CACHE_FUNCTIONS_DIR);
        Self {
            cache_dir,
            functions_dir,
            disposition: NamespaceDisposition::Explicit,
            tag_pending: true,
            staging: Arc::default(),
            resident: ResidentCache::new(Some(max_memory_bytes)),
            artifact_header: Vec::new(),
            max_entries,
            max_persistent_bytes,
            reserved: ledger::Quota::default(),
            refused: None,
            telemetry: CompilationCacheTelemetry::default(),
        }
    }

    /// Hold the namespace's existing trim lock for this cache consumer's lifetime.
    /// Readers and publishers share it. An exclusive eviction is a cache miss.
    /// Only the process that created the namespace may publish its disposition.
    fn activate_managed(&mut self, create: bool) -> std::io::Result<()> {
        let (active, product) = match &mut self.disposition {
            NamespaceDisposition::Managed { active, product } => (active, product),
            NamespaceDisposition::Explicit => return Ok(()),
            NamespaceDisposition::Revoked => return Err(revoked_product()),
        };
        if create
            && product
                .as_ref()
                .is_some_and(|product| !product.still_current())
        {
            self.return_grant();
            self.disposition = NamespaceDisposition::Revoked;
            return Err(revoked_product());
        }
        if active.is_some() {
            return Ok(());
        }
        let layout = self
            .cache_dir
            .parent()
            .expect("managed namespace has a layout");
        if create {
            std::fs::create_dir_all(layout.parent().expect("layout has a selected root"))?;
            match std::fs::create_dir(layout) {
                Err(error) if error.kind() == std::io::ErrorKind::AlreadyExists => (),
                result => result?,
            }
        }
        require_direct_directory(layout)?;
        match require_direct_directory(&self.cache_dir) {
            Err(error) if create && error.kind() == std::io::ErrorKind::NotFound => {
                ledger::insert(
                    layout,
                    &self.cache_dir,
                    self.max_entries,
                    &self.staging,
                    unix_seconds(SystemTime::now()),
                )?;
            }
            result => result?,
        }
        // Pin the name until its shared lease is held. Otherwise a waiter
        // could lock a deleted inode after eviction and use its replacement.
        let binding = ledger::bind(layout)?;
        require_direct_directory(&self.cache_dir)?;
        require_direct_directory(&self.functions_dir)?;
        let (lock, _) = open_regular_member(
            &self.cache_dir.join(CACHE_TRIM_LOCK_FILE),
            MemberAccess::Update,
        )?;
        lock.try_lock_shared().map_err(std::io::Error::from)?;
        require_managed_tag(&self.cache_dir)?;
        drop(binding);
        ledger::renew(
            layout,
            namespace_name(&self.cache_dir),
            unix_seconds(SystemTime::now()),
        )?;
        *active = Some(lock);
        Ok(())
    }

    /// A refused reservation fails before copying or staging the payload.
    /// Report the same failure for later writes without retrying a full root.
    /// The space that one write takes from the grant, until its file is there or
    /// the write gives it back.
    fn reserve_managed(
        &mut self,
        envelope_bytes: u64,
    ) -> Result<ledger::Quota, CompilationCacheWriteError> {
        let NamespaceDisposition::Managed { .. } = self.disposition else {
            return Ok(ledger::Quota::default());
        };
        if let Some(refusal) = &self.refused {
            return Err(CompilationCacheWriteError::Unavailable(refusal.clone()));
        }
        let need = ledger::Quota {
            bytes: envelope_bytes,
            entries: 1,
        };
        if need.bytes <= self.reserved.bytes && need.entries <= self.reserved.entries {
            self.reserved = self.reserved.minus(need);
            return Ok(need);
        }
        let missing = need.minus(self.reserved);
        let budget = ledger::Quota {
            bytes: self.max_persistent_bytes,
            entries: self.max_entries as u64,
        };
        let layout = self
            .cache_dir
            .parent()
            .expect("managed namespace has a layout");
        let now = unix_seconds(SystemTime::now());
        match ledger::reserve(
            layout,
            namespace_name(&self.cache_dir),
            missing,
            budget,
            now,
        ) {
            Ok((grant, evicted)) => {
                self.reserved = self.reserved.plus(grant).minus(need);
                self.telemetry.evicted_namespaces = self
                    .telemetry
                    .evicted_namespaces
                    .saturating_add(evicted.namespaces);
                self.telemetry.evicted_persistent_bytes = self
                    .telemetry
                    .evicted_persistent_bytes
                    .saturating_add(evicted.quota.bytes);
                Ok(need)
            }
            Err(refusal) => {
                self.refused = Some(refusal.clone());
                Err(CompilationCacheWriteError::Unavailable(refusal))
            }
        }
    }

    /// Return the verified payload cached under `content_hash`, if any.
    pub fn get(&mut self, content_hash: &str) -> Option<CachedArtifact> {
        if let Some(answer) = self.get_resident(content_hash) {
            return answer;
        }
        let lookup = self.read_artifact(content_hash);
        self.admit_read(content_hash, lookup)
    }

    /// [`Self::get`] for bodies on several threads. The file read and its
    /// checksum hold no lock.
    pub fn get_shared<S: BorrowMut<Self>>(
        store: &Mutex<S>,
        content_hash: &str,
    ) -> Option<CachedArtifact> {
        let file = {
            let mut store = Self::exclusive(store);
            let store = BorrowMut::<Self>::borrow_mut(&mut *store);
            if let Some(answer) = store.get_resident(content_hash) {
                return answer;
            }
            store.file(content_hash)
        };
        let lookup = file.map_or(DiskLookup::Miss, |file| {
            file.probe(content_hash, |payload| CachedArtifact(Arc::new(payload)))
        });
        BorrowMut::<Self>::borrow_mut(&mut *Self::exclusive(store)).admit_read(content_hash, lookup)
    }

    /// [`Self::put_owned`] for bodies on several threads. The checksum, the
    /// write and the link of the file hold no lock.
    pub fn put_shared<S: BorrowMut<Self>>(
        store: &Mutex<S>,
        content_hash: &str,
        artifact: Vec<u8>,
    ) -> Result<Option<CachedArtifact>, CompilationCacheWriteError> {
        let begun = {
            let mut store = Self::exclusive(store);
            BorrowMut::<Self>::borrow_mut(&mut *store).begin_put(content_hash, &artifact)?
        };
        let artifact = CachedArtifact::from_published_payload(artifact);
        let linked = begun.link(content_hash, &artifact);
        let mut store = Self::exclusive(store);
        BorrowMut::<Self>::borrow_mut(&mut *store).finish_put(content_hash, artifact, begun, linked)
    }

    pub fn exclusive<S: BorrowMut<Self>>(store: &Mutex<S>) -> MutexGuard<'_, S> {
        store.lock().unwrap_or_else(PoisonError::into_inner)
    }

    fn file(&self, content_hash: &str) -> Option<ArtifactFile> {
        Some(ArtifactFile {
            artifact: self.artifact_path(content_hash)?,
            poison: self.poison_path(content_hash)?,
            max_bytes: self.max_persistent_bytes,
        })
    }

    /// The answer that needs no file read, or `None` when the file decides.
    fn get_resident(&mut self, content_hash: &str) -> Option<Option<CachedArtifact>> {
        if !is_canonical_cache_hash(content_hash) || self.activate_managed(false).is_err() {
            self.telemetry.misses = self.telemetry.misses.saturating_add(1);
            return Some(None);
        }
        // Published resident hits allocate nothing.
        match self.probe_resident(content_hash) {
            ResidentLookup::Hit(bytes) => {
                self.telemetry.memory_hits = self.telemetry.memory_hits.saturating_add(1);
                Some(Some(bytes))
            }
            ResidentLookup::Fenced => {
                self.telemetry.misses = self.telemetry.misses.saturating_add(1);
                Some(None)
            }
            ResidentLookup::Vacant => None,
        }
    }

    fn read_artifact(&self, content_hash: &str) -> DiskLookup<CachedArtifact> {
        self.probe_disk(content_hash, |payload| CachedArtifact(Arc::new(payload)))
    }

    fn admit_read(
        &mut self,
        content_hash: &str,
        lookup: DiskLookup<CachedArtifact>,
    ) -> Option<CachedArtifact> {
        match lookup {
            DiskLookup::Hit(bytes) => {
                self.store_memory_data(content_hash, bytes.clone(), ResidentBacking::Published);
                self.telemetry.disk_hits = self.telemetry.disk_hits.saturating_add(1);
                Some(bytes)
            }
            DiskLookup::Corrupt { path, error } => {
                self.retire_corrupt_artifact(&path, content_hash, &error);
                None
            }
            DiskLookup::Miss => {
                self.telemetry.misses = self.telemetry.misses.saturating_add(1);
                None
            }
        }
    }

    /// Verify and project one ordered batch using the caller's compiler pool.
    /// Disk payloads are released after projection, so only the requested
    /// values survive until the batch finishes. Any already resident payload
    /// follows the ordinary quarantine fence.
    pub fn read_many<T: Send>(
        &mut self,
        content_hashes: &[impl AsRef<str> + Sync],
        project: impl Fn(&[u8]) -> T + Sync,
        map: impl FnOnce(
            Range<usize>,
            &(dyn Fn(usize) -> CompilationCacheRead<T> + Sync),
        ) -> Vec<CompilationCacheRead<T>>,
    ) -> Vec<Option<T>> {
        if self.activate_managed(false).is_err() {
            self.telemetry.misses = self
                .telemetry
                .misses
                .saturating_add(content_hashes.len() as u64);
            return (0..content_hashes.len()).map(|_| None).collect();
        }
        let cached: Vec<_> = content_hashes
            .iter()
            .map(|key| self.probe_resident(key.as_ref()))
            .collect();
        let read = |index: usize| {
            let (resident, lookup) = match &cached[index] {
                ResidentLookup::Hit(bytes) => (true, DiskLookup::Hit(project(bytes))),
                ResidentLookup::Fenced => (false, DiskLookup::Miss),
                ResidentLookup::Vacant => (
                    false,
                    self.probe_disk(content_hashes[index].as_ref(), |payload| {
                        project(payload.payload())
                    }),
                ),
            };
            CompilationCacheRead {
                index,
                resident,
                lookup,
            }
        };
        let rows = map(0..content_hashes.len(), &read);
        assert_eq!(rows.len(), content_hashes.len());
        rows.into_iter()
            .enumerate()
            .map(
                |(
                    position,
                    CompilationCacheRead {
                        index,
                        resident,
                        lookup,
                    },
                )| {
                    assert_eq!(position, index);
                    match lookup {
                        DiskLookup::Hit(value) => {
                            let hits = if resident {
                                &mut self.telemetry.memory_hits
                            } else {
                                &mut self.telemetry.disk_hits
                            };
                            *hits = hits.saturating_add(1);
                            Some(value)
                        }
                        DiskLookup::Corrupt { path, error } => {
                            self.retire_corrupt_artifact(
                                &path,
                                content_hashes[index].as_ref(),
                                &error,
                            );
                            None
                        }
                        DiskLookup::Miss => {
                            self.telemetry.misses = self.telemetry.misses.saturating_add(1);
                            None
                        }
                    }
                },
            )
            .collect()
    }

    fn probe_disk<T>(
        &self,
        content_hash: &str,
        project: impl FnOnce(CachePayload) -> T,
    ) -> DiskLookup<T> {
        self.file(content_hash)
            .map_or(DiskLookup::Miss, |file| file.probe(content_hash, project))
    }

    /// Store a compilation artifact in memory and on disk.
    ///
    /// The first writer of a key publishes it; a later writer with an equal
    /// payload reuses it. A different payload for the same key proves the
    /// compiler nondeterministic: the key is quarantined and the write fails
    /// with [`CompilationCacheWriteError::Integrity`].
    pub fn put(
        &mut self,
        content_hash: &str,
        artifact: &[u8],
    ) -> Result<(), CompilationCacheWriteError> {
        let begun = self.begin_put(content_hash, artifact)?;
        let artifact = CachedArtifact::from_published_payload(artifact.to_vec());
        let linked = begun.link(content_hash, &artifact);
        self.finish_put(content_hash, artifact, begun, linked)
            .map(drop)
    }

    /// Transfer a finished buffer to the cache. Return the shared publication
    /// even if the resident tier cannot hold it. An explicit directory can
    /// accept an oversized entry in memory alone, which yields no publication.
    pub fn put_owned(
        &mut self,
        content_hash: &str,
        artifact: Vec<u8>,
    ) -> Result<Option<CachedArtifact>, CompilationCacheWriteError> {
        let begun = self.begin_put(content_hash, &artifact)?;
        let artifact = CachedArtifact::from_published_payload(artifact);
        let linked = begun.link(content_hash, &artifact);
        self.finish_put(content_hash, artifact, begun, linked)
    }

    /// Decide a write from what this cache knows, and take the space for it.
    fn begin_put(
        &mut self,
        content_hash: &str,
        artifact: &[u8],
    ) -> Result<BegunWrite, CompilationCacheWriteError> {
        assert!(
            is_canonical_cache_hash(content_hash),
            "persistent compilation cache requires a canonical lowercase SHA-256 key"
        );
        assert!(
            !artifact.is_empty(),
            "persistent compilation cache refuses zero-length artifacts"
        );
        if self.max_entries == 0 {
            return Err(CompilationCacheWriteError::Unavailable(
                "persistent compilation cache is disabled by a zero entry limit".to_string(),
            ));
        }
        self.activate_managed(true)
            .map_err(|error| CompilationCacheWriteError::Unavailable(error.to_string()))?;
        let artifact_path = self
            .artifact_path(content_hash)
            .expect("validated cache hash has a canonical artifact path");
        let poison_path = self
            .poison_path(content_hash)
            .expect("validated cache hash has a canonical poison path");
        let resident = match self.resident.get_mut(content_hash) {
            Some(entry) if *entry.data != *artifact => ResidentWrite::Conflict(entry.data.clone()),
            Some(entry) => {
                if entry.matches_disk(content_hash, &mut self.artifact_header) {
                    let published = entry
                        .disk_check
                        .as_ref()
                        .is_none_or(|check| check.custody == ResidentDiskCustody::Published);
                    ResidentWrite::Reuse(published.then(|| entry.data.clone()))
                } else if entry.has_disk_conflict() {
                    ResidentWrite::Fenced
                } else {
                    ResidentWrite::CheckDisk
                }
            }
            None => ResidentWrite::CheckDisk,
        };
        // A quarantined key rejects every write, an equal one included: the
        // compiler has already produced two payloads for it.
        match quarantine_probe(&poison_path) {
            Ok(false) => {}
            Ok(true) => {
                self.forget_resident(content_hash);
                return Err(self.quarantined(content_hash, &poison_path));
            }
            Err(error) => {
                return Err(CompilationCacheWriteError::Unavailable(format!(
                    "cannot probe cache quarantine {}: {error}",
                    poison_path.display()
                )));
            }
        }
        let disk_conflict = match resident {
            ResidentWrite::Conflict(existing) => {
                return Err(self.quarantine(content_hash, &existing, artifact));
            }
            ResidentWrite::Reuse(published) => {
                self.telemetry.reuses = self.telemetry.reuses.saturating_add(1);
                return Ok(BegunWrite::Reuse(published));
            }
            ResidentWrite::Fenced => true,
            ResidentWrite::CheckDisk => false,
        };
        let envelope_bytes = (cache_artifact_header_bytes() + artifact.len()) as u64;
        if disk_conflict || envelope_bytes > self.max_persistent_bytes {
            // A larger-budget publisher may already own this key. Inspect
            // only an incumbent within the disk budget or the incoming size.
            let incumbent_bound = envelope_bytes.max(self.max_persistent_bytes);
            match read_file_bounded(&artifact_path, incumbent_bound) {
                Ok(Some(incumbent)) => {
                    if let Ok(existing) = decode_artifact_envelope(content_hash, &incumbent.bytes)
                        && existing != artifact
                    {
                        return Err(self.quarantine(content_hash, existing, artifact));
                    }
                }
                Ok(None) => {}
                Err(error) if error.kind() == io::ErrorKind::FileTooLarge => {
                    if read_artifact_digest(&artifact_path, content_hash, &mut self.artifact_header)
                        .map_err(|error| {
                            CompilationCacheWriteError::Unavailable(format!(
                                "cannot check cache header {}: {error}",
                                artifact_path.display()
                            ))
                        })?
                        .is_some()
                    {
                        return Err(CompilationCacheWriteError::Unavailable(error.to_string()));
                    }
                }
                Err(error) => {
                    return Err(CompilationCacheWriteError::Unavailable(error.to_string()));
                }
            }
            if disk_conflict {
                return Err(CompilationCacheWriteError::Unavailable(format!(
                    "cache {content_hash} has a conflicting disk identity without a verified payload"
                )));
            }
            if matches!(self.disposition, NamespaceDisposition::Managed { .. }) {
                return Err(CompilationCacheWriteError::Unavailable(format!(
                    "backend-tir artifact requires {envelope_bytes} bytes, exceeding the {}-byte root budget",
                    self.max_persistent_bytes
                )));
            }
            return Ok(BegunWrite::Memory(artifact_path));
        }
        let quota = self.reserve_managed(envelope_bytes)?;
        Ok(BegunWrite::File(PendingWrite {
            file: ArtifactFile {
                artifact: artifact_path,
                poison: poison_path,
                max_bytes: self.max_persistent_bytes,
            },
            functions_dir: self.functions_dir.clone(),
            staging: Arc::clone(&self.staging),
            quota,
        }))
    }

    /// Record what the write left on disk.
    fn finish_put(
        &mut self,
        content_hash: &str,
        artifact: CachedArtifact,
        begun: BegunWrite,
        linked: LinkedWrite,
    ) -> Result<Option<CachedArtifact>, CompilationCacheWriteError> {
        let write = match begun {
            BegunWrite::Reuse(published) => return Ok(published),
            BegunWrite::Memory(path) => {
                self.store_memory_data(content_hash, artifact, ResidentBacking::MemoryOnly(path));
                return Ok(None);
            }
            BegunWrite::File(write) => write,
        };
        self.tag_once();
        let LinkedWrite {
            corruptions,
            outcome,
        } = linked;
        self.telemetry.corruptions = self.telemetry.corruptions.saturating_add(corruptions);
        // The space of a file that is not there serves a later write.
        if !matches!(outcome, Ok(Linked::Published)) {
            self.reserved = self.reserved.plus(write.quota);
        }
        match outcome.map_err(CompilationCacheWriteError::Unavailable)? {
            Linked::Published => {
                self.telemetry.writes = self.telemetry.writes.saturating_add(1);
            }
            Linked::Equal => {
                self.telemetry.reuses = self.telemetry.reuses.saturating_add(1);
            }
            Linked::Poisoned => return Err(self.quarantined(content_hash, &write.file.poison)),
            Linked::Differs(existing) => {
                return Err(self.quarantine(content_hash, &existing, &artifact));
            }
        }
        self.store_memory_data(content_hash, artifact.clone(), ResidentBacking::Published);
        Ok(Some(artifact))
    }

    /// Tag this cache's own directory as a cache directory on its first
    /// write, as Cargo tags `target/`: it holds only entries the compiler
    /// regenerates. The Molt cache root above a namespace is never tagged: it
    /// also holds durable state (`home/`: installed tools and `MOLT_BIN`). A
    /// failed tag costs only backup and retirement hints, so the write goes on.
    fn tag_once(&mut self) {
        if !matches!(self.disposition, NamespaceDisposition::Explicit)
            || !std::mem::take(&mut self.tag_pending)
        {
            return;
        }
        if let Err(error) = tag_cache_directory(&self.staging, &self.cache_dir, &self.functions_dir)
        {
            eprintln!(
                "MOLT_CACHE: cannot tag cache directory {}: {error}",
                self.cache_dir.display()
            );
        }
    }

    /// Quarantine a key whose writers produced different payloads.
    ///
    /// The poison sidecar is named before the artifact is retired, so no
    /// reader can serve either payload once the quarantine starts. A sidecar
    /// that cannot be stored still retires the artifact; the error stays an
    /// integrity failure either way.
    fn quarantine(
        &mut self,
        content_hash: &str,
        existing: &[u8],
        artifact: &[u8],
    ) -> CompilationCacheWriteError {
        self.telemetry.nondeterminism_quarantines =
            self.telemetry.nondeterminism_quarantines.saturating_add(1);
        self.forget_resident(content_hash);
        let detail = format!("same cache key {content_hash} produced different payloads");
        let artifact_path = self
            .artifact_path(content_hash)
            .expect("validated cache hash has a canonical artifact path");
        let poison_path = self
            .poison_path(content_hash)
            .expect("validated cache hash has a canonical poison path");
        let envelope =
            poison_envelope_for_limit(content_hash, existing, artifact, self.max_persistent_bytes);
        let poison = install_poison_sidecar(
            &self.staging,
            &self.functions_dir,
            &poison_path,
            content_hash,
            &envelope,
        );
        let retired = retire_cache_file(&artifact_path);
        match (poison, retired) {
            (Ok(()), Ok(())) => CompilationCacheWriteError::Integrity(detail),
            (poison, retired) => CompilationCacheWriteError::Integrity(format!(
                "{detail}; quarantine incomplete (poison: {}; artifact retirement: {})",
                poison
                    .err()
                    .map(|error| error.to_string())
                    .unwrap_or_else(|| "stored".to_string()),
                retired.err().unwrap_or_else(|| "done".to_string()),
            )),
        }
    }

    fn quarantined(&self, content_hash: &str, poison_path: &Path) -> CompilationCacheWriteError {
        let detail = match read_poison_sidecar(content_hash, poison_path, self.max_persistent_bytes)
        {
            Ok(Some(poison)) => String::from_utf8_lossy(&poison).into_owned(),
            Ok(None) => "its poison sidecar disappeared during the write".to_string(),
            Err(error) => format!("invalid poison sidecar: {error}"),
        };
        CompilationCacheWriteError::Integrity(format!(
            "cache key {content_hash} is quarantined: {detail}"
        ))
    }

    fn retire_corrupt_artifact(&mut self, artifact_path: &Path, content_hash: &str, error: &str) {
        self.telemetry.corruptions = self.telemetry.corruptions.saturating_add(1);
        self.telemetry.misses = self.telemetry.misses.saturating_add(1);
        eprintln!("MOLT_CACHE: retiring corrupt artifact {content_hash}: {error}");
        if let Err(error) = retire_cache_file(artifact_path) {
            eprintln!("MOLT_CACHE: {error}");
        }
    }

    /// Trim an explicitly placed cache on its caller's maintenance path.
    pub fn trim(&mut self) -> Result<(), String> {
        if !matches!(self.disposition, NamespaceDisposition::Explicit) {
            return Err("managed capacity belongs to the root ledger".into());
        }
        let now = SystemTime::now();
        std::fs::create_dir_all(&self.cache_dir).map_err(|error| {
            format!(
                "cannot create cache namespace {}: {error}",
                self.cache_dir.display()
            )
        })?;
        // A trim can create the namespace before any write does.
        self.tag_once();
        let lock_path = self.cache_dir.join(CACHE_TRIM_LOCK_FILE);
        let (lock, _) = open_regular_member(&lock_path, MemberAccess::Create)
            .map_err(|error| format!("cannot open {}: {error}", lock_path.display()))?;
        // One trimmer at a time; a busy lock means another process trims now.
        // Concurrent trims would only repeat work, so a platform without file
        // locks trims unlocked.
        match lock.try_lock() {
            Ok(()) => {}
            Err(std::fs::TryLockError::WouldBlock) => return Ok(()),
            Err(std::fs::TryLockError::Error(error))
                if error.kind() == std::io::ErrorKind::Unsupported => {}
            Err(std::fs::TryLockError::Error(error)) => {
                return Err(format!("cannot lock {}: {error}", lock_path.display()));
            }
        }
        let stamp_path = self.cache_dir.join(CACHE_TRIM_STAMP_FILE);
        self.telemetry.trims = self.telemetry.trims.saturating_add(1);
        self.trim_functions(now)?;
        open_regular_member(&stamp_path, MemberAccess::Create)
            .and_then(|(stamp, metadata)| {
                if metadata.len() != 0 {
                    return Err(std::io::Error::other("unexpected trim stamp contents"));
                }
                stamp.set_modified(now)
            })
            .map_err(|error| format!("cannot stamp {}: {error}", stamp_path.display()))
    }

    fn trim_functions(&mut self, now: SystemTime) -> Result<(), String> {
        let entries = match std::fs::read_dir(&self.functions_dir) {
            Ok(entries) => entries,
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(()),
            Err(error) => {
                return Err(format!(
                    "cannot enumerate {}: {error}",
                    self.functions_dir.display()
                ));
            }
        };
        let mut tracked = Vec::new();
        let mut tracked_bytes = 0_u64;
        for entry in entries {
            let entry = entry.map_err(|error| {
                format!("cannot enumerate {}: {error}", self.functions_dir.display())
            })?;
            let Ok(metadata) = std::fs::symlink_metadata(entry.path()) else {
                // Retired concurrently.
                continue;
            };
            if !metadata.is_file() || is_reparse_point(&metadata) {
                continue;
            }
            let name = entry.file_name();
            let modified = metadata.modified().unwrap_or(UNIX_EPOCH);
            match classify_namespace_file(&name) {
                NamespaceFile::Tracked => {
                    tracked_bytes = tracked_bytes.saturating_add(metadata.len());
                    tracked.push((modified, name, metadata.len()));
                }
                NamespaceFile::Temporary => {
                    // A live writer links its temporary within milliseconds.
                    if age(now, modified) >= CACHE_RECENCY_INTERVAL {
                        retire_cache_file(&entry.path())?;
                        self.telemetry.temp_files_retired =
                            self.telemetry.temp_files_retired.saturating_add(1);
                    }
                }
                NamespaceFile::Protected => {}
            }
        }
        if tracked.len() <= self.max_entries && tracked_bytes <= self.max_persistent_bytes {
            return Ok(());
        }
        // A plausible filename is not authority to reclaim an operator's
        // bytes. Read headers only under actual pressure, never for every hit.
        let mut header = vec![0; cache_artifact_header_bytes()];
        tracked.retain(|(used, name, size)| {
            let Some(key) = name.to_str().and_then(|name| name.strip_suffix(".bin")) else {
                return false;
            };
            let Ok((mut file, metadata)) =
                open_regular_member(&self.functions_dir.join(name), MemberAccess::Read)
            else {
                return false;
            };
            metadata.len() == *size
                && metadata.modified().ok() == Some(*used)
                && file.read_exact(&mut header).is_ok()
                && matches!(
                    decode_cache_header(key, &header, *size),
                    Ok((CacheEnvelopeKind::Artifact, _))
                )
        });
        tracked_bytes = tracked.iter().map(|(_, _, size)| size).sum();
        // Oldest first; the name breaks ties, so eviction never depends on
        // directory iteration order.
        tracked.sort_unstable();
        let mut remaining = tracked.len();
        for (_, name, bytes) in tracked {
            if remaining <= self.max_entries && tracked_bytes <= self.max_persistent_bytes {
                break;
            }
            retire_cache_file(&self.functions_dir.join(&name))?;
            remaining -= 1;
            tracked_bytes = tracked_bytes.saturating_sub(bytes);
            self.telemetry.evicted_entries = self.telemetry.evicted_entries.saturating_add(1);
            self.telemetry.evicted_persistent_bytes = self
                .telemetry
                .evicted_persistent_bytes
                .saturating_add(bytes);
        }
        Ok(())
    }

    fn artifact_path(&self, content_hash: &str) -> Option<PathBuf> {
        is_canonical_cache_hash(content_hash)
            .then(|| self.functions_dir.join(format!("{content_hash}.bin")))
    }

    fn poison_path(&self, content_hash: &str) -> Option<PathBuf> {
        is_canonical_cache_hash(content_hash)
            .then(|| self.functions_dir.join(format!("{content_hash}.poison")))
    }

    pub fn stats(&self) -> CompilationCacheStats {
        CompilationCacheStats {
            resident_entries: self.resident.len(),
            resident_bytes: self.resident.bytes(),
            max_entries: self.max_entries,
            max_resident_bytes: self.resident.max_bytes().expect("bounded TIR cache"),
            max_persistent_bytes: self.max_persistent_bytes,
            telemetry: self.telemetry,
        }
    }

    /// Fence resident hits against quarantine and later disk publication.
    fn probe_resident(&mut self, content_hash: &str) -> ResidentLookup {
        let Some(entry) = self.resident.get_mut(content_hash) else {
            return ResidentLookup::Vacant;
        };
        let matches_disk = entry.matches_disk(content_hash, &mut self.artifact_header);
        match quarantine_probe(&entry.poison_path) {
            Ok(false) if matches_disk => ResidentLookup::Hit(entry.data.clone()),
            Ok(true) => {
                self.forget_resident(content_hash);
                ResidentLookup::Fenced
            }
            // Retain the verified body so put can detect a conflicting result.
            Ok(false) | Err(_) => ResidentLookup::Fenced,
        }
    }

    fn forget_resident(&mut self, content_hash: &str) {
        self.resident.remove(content_hash);
    }

    fn store_memory_data(
        &mut self,
        content_hash: &str,
        bytes: CachedArtifact,
        backing: ResidentBacking,
    ) {
        let payload_allocation = bytes.allocation_bytes();
        if self
            .resident
            .max_bytes()
            .is_some_and(|max| max == 0 || payload_allocation > max)
        {
            self.forget_resident(content_hash);
            return;
        }
        let Some(poison_path) = self.poison_path(content_hash) else {
            return;
        };
        let mut allocation_bytes = content_hash
            .len()
            .saturating_add(2 * std::mem::size_of::<usize>()) // key Arc header
            .saturating_add(payload_allocation)
            .saturating_add(poison_path.capacity());
        // A managed publisher holds the namespace trim lock throughout
        // residency. Explicit caches can be trimmed while a process uses them.
        let disk_check = match backing {
            ResidentBacking::Published
                if matches!(self.disposition, NamespaceDisposition::Managed { .. }) =>
            {
                None
            }
            ResidentBacking::Published => self
                .artifact_path(content_hash)
                .map(|path| (path, ResidentDiskCustody::Published)),
            ResidentBacking::MemoryOnly(path) => Some((path, ResidentDiskCustody::Provisional)),
        };
        let disk_check = disk_check.map(|(path, custody)| {
            allocation_bytes = allocation_bytes
                .saturating_add(path.capacity())
                .saturating_add(std::mem::size_of::<ResidentDiskCheck>());
            Box::new(ResidentDiskCheck {
                path,
                digest: Sha256::digest(&*bytes).into(),
                custody,
            })
        });
        self.resident.insert(
            Arc::<str>::from(content_hash),
            ResidentEntry {
                data: bytes,
                poison_path,
                disk_check,
            },
            allocation_bytes,
        );
    }
}

// ---------------------------------------------------------------------------
// Helpers
// ---------------------------------------------------------------------------

enum NamespaceFile {
    Tracked,
    Temporary,
    Protected,
}

fn classify_namespace_file(name: &OsStr) -> NamespaceFile {
    let Some(name) = name.to_str() else {
        return NamespaceFile::Protected;
    };
    if name
        .strip_suffix(".bin")
        .is_some_and(is_canonical_cache_hash)
    {
        return NamespaceFile::Tracked;
    }
    // A poison marker must outlive resident copies in every process. Only
    // retire staging files whose names the no-clobber publisher could write.
    if let Some((stem, serial)) = name.strip_prefix('.').and_then(|n| n.split_once(".tmp."))
        && let Some((pid, n)) = serial.split_once('.')
        && pid.parse::<u32>().is_ok_and(|v| v.to_string() == pid)
        && n.parse::<u64>().is_ok_and(|v| v.to_string() == n)
        && (stem == CACHEDIR_TAG_FILE
            || stem
                .strip_suffix(".bin")
                .or_else(|| stem.strip_suffix(".poison"))
                .is_some_and(is_canonical_cache_hash))
    {
        return NamespaceFile::Temporary;
    }
    NamespaceFile::Protected
}

/// Elapsed time since `then`; a future timestamp (clock skew) counts as zero.
fn age(now: SystemTime, then: SystemTime) -> Duration {
    now.duration_since(then).unwrap_or_default()
}

/// Trimming evicts by modification time. Reuse the opened file's metadata on
/// a fresh hit. Only an old member needs to open the leaf for a recency write.
fn refresh_recency(path: &Path, modified: Option<SystemTime>, now: SystemTime) {
    if modified.is_some_and(|then| age(now, then) < CACHE_RECENCY_INTERVAL) {
        return;
    }
    if let Ok((file, _)) = open_regular_member(path, MemberAccess::Update) {
        let _ = file.set_modified(now);
    }
}

fn quarantine_probe(poison_path: &Path) -> std::io::Result<bool> {
    match std::fs::symlink_metadata(poison_path) {
        Ok(_) => Ok(true),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(false),
        Err(error) => Err(error),
    }
}

fn install_poison_sidecar(
    staging: &CacheStaging,
    functions_dir: &Path,
    poison_path: &Path,
    content_hash: &str,
    envelope: &[u8],
) -> std::io::Result<()> {
    let temp = write_unique_temp_file(
        staging,
        functions_dir,
        &format!("{content_hash}.poison"),
        envelope,
    )
    .map_err(|error| {
        std::io::Error::new(
            error.kind(),
            format!("cannot stage cache poison sidecar: {error}"),
        )
    })?;
    let linked = std::fs::hard_link(&temp, poison_path);
    let _ = std::fs::remove_file(&temp);
    match linked {
        Ok(()) => Ok(()),
        // Another writer quarantined the key first; one sidecar suffices.
        Err(error) if error.kind() == std::io::ErrorKind::AlreadyExists => Ok(()),
        Err(error) => Err(std::io::Error::new(
            error.kind(),
            format!(
                "cannot install cache poison sidecar {}: {error}",
                poison_path.display()
            ),
        )),
    }
}

/// Expose the functions directory, lock and disposition together. A crash
/// before publication leaves only a private stage. A competitor observes the
/// complete winning namespace and must validate its tag like any other reader.
fn publish_managed_namespace(
    staging: &CacheStaging,
    layout: &Path,
    destination: &Path,
) -> std::io::Result<()> {
    let stage = loop {
        let serial = staging.sequence();
        let stage = layout.join(format!(".namespace.tmp.{}.{}", std::process::id(), serial));
        match std::fs::create_dir(&stage) {
            Ok(()) => break stage,
            Err(error) if error.kind() == std::io::ErrorKind::AlreadyExists => continue,
            Err(error) => return Err(error),
        }
    };
    let functions = stage.join(CACHE_FUNCTIONS_DIR);
    let lock = stage.join(CACHE_TRIM_LOCK_FILE);
    let tag = stage.join(CACHEDIR_TAG_FILE);
    let published = (|| {
        std::fs::create_dir(&functions)?;
        File::create_new(&lock)?;
        File::create_new(&tag)?.write_all(MANAGED_LAYOUT.tag.as_bytes())?;
        molt_artifact_publish::publish_directory_exclusive(&stage, destination)
    })();
    if published.is_err() {
        let _ = std::fs::remove_file(&tag);
        let _ = std::fs::remove_file(&lock);
        let _ = std::fs::remove_dir(&functions);
        let _ = std::fs::remove_dir(&stage);
    }
    match published {
        Err(error) if error.kind() == std::io::ErrorKind::AlreadyExists => {
            require_direct_directory(destination)
        }
        result => result,
    }
}

fn namespace_name(directory: &Path) -> &str {
    directory
        .file_name()
        .and_then(OsStr::to_str)
        .expect("managed namespace has a hex name")
}

fn require_managed_tag(directory: &Path) -> std::io::Result<()> {
    let (mut tag, metadata) =
        open_regular_member(&directory.join(CACHEDIR_TAG_FILE), MemberAccess::Read)?;
    let expected = MANAGED_LAYOUT.tag.as_bytes();
    let mut bytes = vec![0; expected.len()];
    if metadata.len() != expected.len() as u64
        || tag.read_exact(&mut bytes).is_err()
        || bytes != expected
    {
        return Err(std::io::Error::other("unowned backend cache namespace"));
    }
    Ok(())
}

fn require_direct_directory(path: &Path) -> std::io::Result<()> {
    let metadata = std::fs::symlink_metadata(path)?;
    if metadata.is_dir() && !is_reparse_point(&metadata) {
        Ok(())
    } else {
        Err(std::io::Error::other(format!(
            "not a direct cache directory: {}",
            path.display()
        )))
    }
}

fn is_reparse_point(metadata: &std::fs::Metadata) -> bool {
    #[cfg(windows)]
    {
        use std::os::windows::fs::MetadataExt;
        metadata.file_attributes() & 0x400 != 0 // FILE_ATTRIBUTE_REPARSE_POINT
    }
    #[cfg(not(windows))]
    {
        metadata.file_type().is_symlink()
    }
}

enum MemberAccess {
    Read,
    Update,
    Create,
}

fn open_regular_member(path: &Path, access: MemberAccess) -> std::io::Result<(File, Metadata)> {
    let mut options = std::fs::OpenOptions::new();
    options
        .read(true)
        .write(!matches!(access, MemberAccess::Read))
        .create(matches!(access, MemberAccess::Create))
        .truncate(false);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK);
    }
    #[cfg(windows)]
    {
        use std::os::windows::fs::OpenOptionsExt;
        options.custom_flags(0x0020_0000); // FILE_FLAG_OPEN_REPARSE_POINT
    }
    let file = options.open(path)?;
    let metadata = file.metadata()?;
    if !metadata.is_file() || is_reparse_point(&metadata) {
        return Err(std::io::Error::other("replaced cache member"));
    }
    Ok((file, metadata))
}

/// Write `directory`'s `CACHEDIR.TAG` unless it has one.
fn tag_cache_directory(
    staging: &CacheStaging,
    directory: &Path,
    staging_dir: &Path,
) -> std::io::Result<()> {
    let tag = directory.join(CACHEDIR_TAG_FILE);
    if tag.is_file() {
        return Ok(());
    }
    install_tag(staging, staging_dir, &tag)
}

/// Install the tag without replacing one: a no-clobber hard link from a stage
/// in `functions/` (whose trim retires a stage a crash leaves), as `publish`
/// installs artifacts. A tag another writer installed first stays.
fn install_tag(staging: &CacheStaging, staging_dir: &Path, tag: &Path) -> std::io::Result<()> {
    let staged = write_unique_temp_file(staging, staging_dir, CACHEDIR_TAG_FILE, CACHEDIR_TAG)?;
    let linked = match std::fs::hard_link(&staged, tag) {
        Err(error) if error.kind() == std::io::ErrorKind::AlreadyExists => Ok(()),
        linked => linked,
    };
    let _ = std::fs::remove_file(&staged);
    linked
}

fn write_unique_temp_file(
    staging: &CacheStaging,
    directory: &Path,
    stem: &str,
    bytes: &[u8],
) -> std::io::Result<PathBuf> {
    std::fs::create_dir_all(directory)?;
    loop {
        let serial = staging.sequence();
        let path = directory.join(format!(".{stem}.tmp.{}.{}", std::process::id(), serial));
        let mut file = match std::fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(&path)
        {
            Ok(file) => file,
            Err(error) if error.kind() == std::io::ErrorKind::AlreadyExists => continue,
            Err(error) => return Err(error),
        };
        if let Err(error) = file.write_all(bytes) {
            drop(file);
            let _ = std::fs::remove_file(&path);
            return Err(error);
        }
        return Ok(path);
    }
}

fn is_canonical_cache_hash(value: &str) -> bool {
    value.len() == 64
        && value
            .bytes()
            .all(|byte| byte.is_ascii_digit() || (b'a'..=b'f').contains(&byte))
}

fn encode_cache_envelope(content_hash: &str, kind: CacheEnvelopeKind, payload: &[u8]) -> Vec<u8> {
    debug_assert!(is_canonical_cache_hash(content_hash));
    let digest = Sha256::digest(payload);
    let mut envelope = Vec::with_capacity(cache_artifact_header_bytes() + payload.len());
    envelope.extend_from_slice(MANAGED_LAYOUT.artifact_magic.as_bytes());
    envelope.push(kind as u8);
    envelope.extend_from_slice(content_hash.as_bytes());
    envelope.extend_from_slice(&(payload.len() as u64).to_be_bytes());
    envelope.extend_from_slice(&digest);
    envelope.extend_from_slice(payload);
    envelope
}

fn decode_cache_header<'a>(
    expected_hash: &str,
    envelope: &'a [u8],
    file_size: u64,
) -> Result<(CacheEnvelopeKind, &'a [u8]), String> {
    if envelope.len() < cache_artifact_header_bytes() {
        return Err("cache envelope is truncated".to_string());
    }
    let mut cursor = 0;
    let magic_end = MANAGED_LAYOUT.artifact_magic.len();
    if &envelope[..magic_end] != MANAGED_LAYOUT.artifact_magic.as_bytes() {
        return Err("cache envelope magic/version mismatch".to_string());
    }
    cursor += magic_end;
    let kind = CacheEnvelopeKind::from_byte(envelope[cursor])?;
    cursor += 1;
    let key_end = cursor + CACHE_ARTIFACT_KEY_BYTES;
    if envelope.get(cursor..key_end) != Some(expected_hash.as_bytes()) {
        return Err("cache envelope key does not match requested key".to_string());
    }
    cursor = key_end;
    let length_end = cursor + 8;
    let payload_len = u64::from_be_bytes(
        envelope[cursor..length_end]
            .try_into()
            .expect("fixed-width cache envelope length"),
    );
    cursor = length_end;
    let digest_end = cursor + CACHE_ARTIFACT_DIGEST_BYTES;
    let expected_digest = &envelope[cursor..digest_end];
    cursor = digest_end;
    if (cursor as u64).checked_add(payload_len) != Some(file_size) {
        return Err(format!(
            "cache envelope length mismatch: declared {payload_len}, total {file_size}"
        ));
    }
    Ok((kind, expected_digest))
}

fn decode_cache_envelope<'a>(
    expected_hash: &str,
    envelope: &'a [u8],
) -> Result<(CacheEnvelopeKind, &'a [u8]), String> {
    let (kind, expected_digest) =
        decode_cache_header(expected_hash, envelope, envelope.len() as u64)?;
    let payload = &envelope[cache_artifact_header_bytes()..];
    if Sha256::digest(payload).as_slice() != expected_digest {
        return Err("cache envelope payload checksum mismatch".to_string());
    }
    Ok((kind, payload))
}

fn decode_artifact_envelope<'a>(
    expected_hash: &str,
    envelope: &'a [u8],
) -> Result<&'a [u8], String> {
    let (kind, payload) = decode_cache_envelope(expected_hash, envelope)?;
    if kind != CacheEnvelopeKind::Artifact {
        return Err("ordinary artifact path contains a non-artifact envelope".to_string());
    }
    Ok(payload)
}

fn payload_digest_hex(payload: &[u8]) -> String {
    let digest = Sha256::digest(payload);
    let mut encoded = String::with_capacity(digest.len() * 2);
    for byte in digest {
        use std::fmt::Write as _;
        write!(&mut encoded, "{byte:02x}").expect("writing to String cannot fail");
    }
    encoded
}

fn nondeterminism_poison_payload(left: &[u8], right: &[u8]) -> Vec<u8> {
    let mut identities = [
        (payload_digest_hex(left), left.len()),
        (payload_digest_hex(right), right.len()),
    ];
    identities.sort_unstable();
    format!(
        "same-key-different-payload|{}:{}|{}:{}",
        identities[0].0, identities[0].1, identities[1].0, identities[1].1
    )
    .into_bytes()
}

fn poison_envelope_for_limit(
    content_hash: &str,
    left: &[u8],
    right: &[u8],
    max_persistent_bytes: u64,
) -> Vec<u8> {
    let payload = nondeterminism_poison_payload(left, right);
    let detailed = encode_cache_envelope(content_hash, CacheEnvelopeKind::Poison, &payload);
    if detailed.len() as u64 <= max_persistent_bytes {
        return detailed;
    }
    // A payload budget cannot unquarantine a divergent key in a different
    // process. Even a memory-only producer publishes the fixed-size marker.
    encode_cache_envelope(content_hash, CacheEnvelopeKind::Poison, &[])
}

struct BoundedCacheFile {
    bytes: Vec<u8>,
    modified: Option<SystemTime>,
}

fn read_artifact_digest(
    path: &Path,
    key: &str,
    header: &mut Vec<u8>,
) -> io::Result<Option<[u8; CACHE_ARTIFACT_DIGEST_BYTES]>> {
    let (mut file, metadata) = match open_regular_member(path, MemberAccess::Read) {
        Ok(opened) => opened,
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(None),
        Err(error) => return Err(error),
    };
    header.resize(cache_artifact_header_bytes(), 0);
    if metadata.len() < header.len() as u64 {
        return Ok(None);
    }
    file.read_exact(header)?;
    Ok(match decode_cache_header(key, header, metadata.len()) {
        Ok((CacheEnvelopeKind::Artifact, digest)) => Some(
            digest
                .try_into()
                .expect("decoded cache header has a fixed-width digest"),
        ),
        _ => None,
    })
}

fn read_file_bounded(path: &Path, max_bytes: u64) -> io::Result<Option<BoundedCacheFile>> {
    let (file, metadata) = match open_regular_member(path, MemberAccess::Read) {
        Ok(opened) => opened,
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(None),
        Err(error) => {
            return Err(io::Error::new(
                error.kind(),
                format!("cannot open bounded cache file {}: {error}", path.display()),
            ));
        }
    };
    let initial_len = metadata.len();
    if initial_len > max_bytes {
        return Err(io::Error::new(
            io::ErrorKind::FileTooLarge,
            format!(
                "cache file {} is {initial_len} bytes, exceeding configured read bound {max_bytes}",
                path.display()
            ),
        ));
    }
    let capacity = usize::try_from(initial_len).map_err(|_| {
        io::Error::new(
            io::ErrorKind::FileTooLarge,
            format!("cache file {} exceeds address space", path.display()),
        )
    })?;
    let mut bytes = Vec::with_capacity(capacity);
    file.take(max_bytes.saturating_add(1))
        .read_to_end(&mut bytes)
        .map_err(|error| {
            io::Error::new(
                error.kind(),
                format!("cannot read bounded cache file {}: {error}", path.display()),
            )
        })?;
    if bytes.len() as u64 > max_bytes {
        return Err(io::Error::new(
            io::ErrorKind::FileTooLarge,
            format!(
                "cache file {} grew beyond configured read bound {max_bytes}",
                path.display()
            ),
        ));
    }
    Ok(Some(BoundedCacheFile {
        bytes,
        modified: metadata.modified().ok(),
    }))
}

fn read_poison_sidecar(
    content_hash: &str,
    poison_path: &std::path::Path,
    max_persistent_bytes: u64,
) -> Result<Option<Vec<u8>>, String> {
    let envelope = match read_file_bounded(
        poison_path,
        max_persistent_bytes.max(cache_artifact_header_bytes() as u64),
    ) {
        Ok(Some(envelope)) => envelope,
        Ok(None) => return Ok(None),
        Err(error) => return Err(error.to_string()),
    };
    let (kind, payload) = decode_cache_envelope(content_hash, &envelope.bytes)?;
    if kind != CacheEnvelopeKind::Poison {
        return Err("poison sidecar contains an ordinary artifact envelope".to_string());
    }
    Ok(Some(payload.to_vec()))
}

fn retire_cache_file(path: &std::path::Path) -> Result<(), String> {
    match std::fs::remove_file(path) {
        Ok(()) => Ok(()),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(()),
        Err(error) => Err(format!(
            "cannot retire cache file {}: {error}",
            path.display()
        )),
    }
}

/// Root of every backend binary's cache namespace: `MOLT_CACHE`, which molt
/// resolves and passes, absolute, to every backend process. Without it there
/// is no persistent cache: the backend never falls back to its current
/// directory, which for a daemon is the compiler checkout (HF-443).
fn backend_cache_root(
    environment: &BackendEnvironment,
    product: &BackendProductContext,
) -> Option<PathBuf> {
    if product.cache_ownership() == ConstituentCacheOwnership::Parent {
        return None;
    }
    environment
        .var_os(BackendEnv::MOLT_CACHE)
        .filter(|root| !root.is_empty())
        .map(PathBuf::from)
}

/// Resolve the canonical cache namespace for the current backend binary.
///
/// A verified loaded product can reuse optimized IR across installations.
/// Unsupported hosts keep the existing per-installation namespace.
pub fn backend_cache_dir(
    environment: &BackendEnvironment,
    product: &BackendProductContext,
) -> Option<PathBuf> {
    backend_cache_root(environment, product)
        .and_then(|root| backend_cache_namespace(environment, product, &root).map(|(path, _)| path))
}

fn revoked_product() -> std::io::Error {
    std::io::Error::other("loaded backend product changed during compilation")
}

fn backend_cache_namespace(
    environment: &BackendEnvironment,
    product: &BackendProductContext,

    root: &Path,
) -> Option<(PathBuf, Option<Arc<LoadedBackendProduct>>)> {
    let product = match product.loaded() {
        Ok(product) => product,
        Err(revoked) => {
            eprintln!("MOLT_BACKEND: TIR cache disabled: {revoked}");
            return None;
        }
    };
    if let Some(product) = product {
        let mut key = CompilationCacheKey::new(b"molt-backend-product-cache-directory-v1");
        key.field(
            b"backend-cache-namespace",
            BACKEND_CACHE_NAMESPACE_VERSION.as_bytes(),
        );
        key.field(b"loaded-product", product.identity());
        return Some((
            root.join(&MANAGED_LAYOUT.directory).join(key.finish_hex()),
            Some(product),
        ));
    }
    let exe = std::env::current_exe().unwrap_or_default();
    let mtime = std::fs::metadata(&exe)
        .and_then(|m| m.modified())
        .ok()
        .and_then(|t| t.duration_since(UNIX_EPOCH).ok())
        .map(|d| d.as_secs())
        .unwrap_or(0);
    let build_identity = backend_build_identity(environment, &exe);
    Some((
        backend_cache_dir_for(root, &exe, mtime, &build_identity),
        None,
    ))
}

/// Resolve the backend cache namespace for an explicit root/executable/mtime.
///
/// This is testable and deterministic: identical inputs must produce the same
/// path, and changing either the executable path or mtime must invalidate the
/// namespace.
pub(crate) fn backend_cache_dir_for(
    root: &std::path::Path,
    exe: &std::path::Path,
    mtime: u64,
    build_identity: &[u8],
) -> PathBuf {
    let mut key = CompilationCacheKey::new(b"molt-backend-cache-directory-v1");
    key.field(
        b"backend-cache-namespace",
        BACKEND_CACHE_NAMESPACE_VERSION.as_bytes(),
    );
    let (path_encoding, path_bytes) = platform_os_str_identity(exe.as_os_str());
    key.field(b"executable-path-encoding", path_encoding);
    key.field(b"executable-path", &path_bytes);
    key.field(b"executable-mtime", &mtime.to_be_bytes());
    key.field(b"backend-build-identity", build_identity);
    root.join(&MANAGED_LAYOUT.directory).join(key.finish_hex())
}

fn backend_build_identity(
    environment: &BackendEnvironment,
    executable: &std::path::Path,
) -> Vec<u8> {
    if let Some(provided) = environment
        .var_os(molt_ir::backend_environment::BackendEnv::MOLT_BACKEND_COMPILER_FINGERPRINT)
        && !provided.is_empty()
    {
        let (encoding, bytes) = platform_os_str_identity(&provided);
        let mut key = CompilationCacheKey::new(b"molt-provided-backend-build-identity-v1");
        key.field(b"encoding", encoding);
        key.field(b"fingerprint", &bytes);
        return key.finish_hex().into_bytes();
    }

    let mut digest = Sha256::new();
    let Ok(mut file) = std::fs::File::open(executable) else {
        return b"missing-backend-executable".to_vec();
    };
    let mut buffer = [0u8; 64 * 1024];
    loop {
        match std::io::Read::read(&mut file, &mut buffer) {
            Ok(0) => break,
            Ok(read) => digest.update(&buffer[..read]),
            Err(_) => return b"unreadable-backend-executable".to_vec(),
        }
    }
    digest.finalize().to_vec()
}

#[cfg(unix)]
fn platform_os_str_identity(value: &OsStr) -> (&'static [u8], Vec<u8>) {
    use std::os::unix::ffi::OsStrExt as _;

    (b"unix-bytes", value.as_bytes().to_vec())
}

#[cfg(windows)]
fn platform_os_str_identity(value: &OsStr) -> (&'static [u8], Vec<u8>) {
    use std::os::windows::ffi::OsStrExt as _;

    let bytes = value
        .encode_wide()
        .flat_map(u16::to_le_bytes)
        .collect::<Vec<_>>();
    (b"windows-u16le", bytes)
}

#[cfg(target_os = "wasi")]
fn platform_os_str_identity(value: &OsStr) -> (&'static [u8], Vec<u8>) {
    // WASI has no target-specific OsStrExt. Keep std's lossless encoded bytes
    // opaque and bind them to an explicit target domain in the cache key.
    (b"wasi-encoded-bytes", value.as_encoded_bytes().to_vec())
}

#[cfg(not(any(unix, windows, target_os = "wasi")))]
fn platform_os_str_identity(value: &OsStr) -> (&'static [u8], Vec<u8>) {
    // Preserve compilation and lossless identity on future std targets without
    // pretending their platform encoding is Unix bytes or Windows UTF-16.
    (
        b"rust-platform-encoded-bytes",
        value.as_encoded_bytes().to_vec(),
    )
}

fn default_memory_cache_limit_bytes(environment: &BackendEnvironment) -> usize {
    if let Some(mib) =
        env_cache_limit::<usize>(environment, BackendEnv::MOLT_BACKEND_TIR_CACHE_MEMORY_MB)
    {
        return mib.saturating_mul(1024 * 1024);
    }
    if let Some(bytes) = crate::memory_budget::backend_memory_limit_bytes(environment)
        .map(|bytes| usize::try_from(bytes).unwrap_or(usize::MAX))
    {
        return (bytes / DEFAULT_MEMORY_CACHE_AVAILABLE_DIVISOR).clamp(
            DEFAULT_MEMORY_CACHE_AVAILABLE_BYTES_MIN,
            DEFAULT_MEMORY_CACHE_BYTES_MAX,
        );
    }
    total_memory_bytes()
        .map(|bytes| {
            (bytes / DEFAULT_MEMORY_CACHE_TOTAL_DIVISOR).clamp(
                DEFAULT_MEMORY_CACHE_BYTES_MIN,
                DEFAULT_MEMORY_CACHE_BYTES_MAX,
            )
        })
        .unwrap_or(DEFAULT_MEMORY_CACHE_BYTES_FALLBACK)
}

fn default_persistent_cache_max_entries(environment: &BackendEnvironment) -> usize {
    env_cache_limit::<usize>(environment, BackendEnv::MOLT_BACKEND_TIR_CACHE_MAX_ENTRIES)
        .unwrap_or(MANAGED_LAYOUT.max_entries)
}

fn default_persistent_cache_max_bytes(environment: &BackendEnvironment) -> u64 {
    env_cache_limit::<u64>(environment, BackendEnv::MOLT_BACKEND_TIR_CACHE_DISK_MB)
        .and_then(|mib| mib.checked_mul(1024 * 1024))
        .unwrap_or(MANAGED_LAYOUT.disk_mib * 1024 * 1024)
}

/// A cache limit from the process-scoped `cache` catalog group: fixed for
/// the process, so a daemon serves only builds that share it.
fn env_cache_limit<T: std::str::FromStr>(
    environment: &BackendEnvironment,
    key: BackendEnv,
) -> Option<T> {
    environment
        .var(key)
        .ok()
        .and_then(|raw| raw.trim().parse::<T>().ok())
}

#[cfg(any(target_os = "linux", target_os = "android", target_os = "macos"))]
fn total_memory_bytes() -> Option<usize> {
    unsafe {
        let pages = libc::sysconf(libc::_SC_PHYS_PAGES);
        let page_size = libc::sysconf(libc::_SC_PAGESIZE);
        if pages <= 0 || page_size <= 0 {
            return None;
        }
        (pages as usize).checked_mul(page_size as usize)
    }
}

#[cfg(not(any(target_os = "linux", target_os = "android", target_os = "macos")))]
fn total_memory_bytes() -> Option<usize> {
    None
}

impl Drop for CompilationCache {
    fn drop(&mut self) {
        self.return_grant();
    }
}

impl CompilationCache {
    /// Return the unspent reservation so the root ledger charges only bytes
    /// this consumer published.
    fn return_grant(&mut self) {
        if self.reserved == ledger::Quota::default() {
            return;
        }
        let unused = std::mem::take(&mut self.reserved);
        if let Some(layout) = self.cache_dir.parent()
            && let Err(error) = ledger::settle(layout, namespace_name(&self.cache_dir), unused)
        {
            eprintln!(
                "MOLT_CACHE: cannot settle {} in the backend-tir ledger: {error}",
                self.cache_dir.display()
            );
        }
    }
}

fn unix_seconds(time: SystemTime) -> u64 {
    time.duration_since(UNIX_EPOCH)
        .map(|elapsed| elapsed.as_secs())
        .unwrap_or(0)
}

mod ledger;
#[cfg(test)]
mod tests;
