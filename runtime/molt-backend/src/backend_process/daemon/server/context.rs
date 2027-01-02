use std::io::{self, Write};
use std::os::unix::fs::MetadataExt;
use std::os::unix::net::UnixStream;
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Condvar, Mutex, MutexGuard, PoisonError};
use std::time::{Duration, Instant};

use molt_source_capture::host::{self, Host};

use super::super::super::config::BACKEND_DAEMON_PROTOCOL_VERSION;
use super::super::cache::{DaemonCache, DaemonStats};
use crate::backend_process::protocol::DaemonHealthResponse;

/// Everything concurrent connections share in one daemon process.
pub(crate) struct DaemonState {
    pub(crate) resources: crate::backend_process::BackendResources,
    pub(crate) cache: DaemonCache,
    pub(super) images: crate::backend_process::image::Observations,
    #[cfg(feature = "filesystem-discovery")]
    pub(super) filesystem: Mutex<crate::backend_process::owner_scans::FilesystemState>,
    pub(crate) stats: Mutex<DaemonStats>,
    pub(crate) spawn_config_digest: Option<String>,
    /// The most recent request's configuration digest, for health reports.
    pub(crate) last_config_digest: Mutex<Option<String>>,
    pub(crate) started_at: Instant,
    pub(crate) request_limit_bytes: usize,
    pub(crate) max_jobs: usize,
    compile_slots: CompileSlots,
    /// Jobs admitted and not yet answered.
    active_jobs: AtomicUsize,
    connections: Counter,
    retirement: Retirement,
}

/// At most one compile per core runs at once; the rest wait for a slot.
struct CompileSlots {
    free: Mutex<usize>,
    released: Condvar,
}

pub(crate) struct CompileSlot<'a>(&'a CompileSlots);

impl Drop for CompileSlot<'_> {
    fn drop(&mut self) {
        *lock(&self.0.free) += 1;
        self.0.released.notify_one();
    }
}

/// Live connection threads; the daemon exits only after the last one.
struct Counter {
    live: Mutex<Live>,
    drained: Condvar,
}

struct Live {
    count: usize,
    /// When the last connection that did work ended, or the daemon started.
    idle_since: Instant,
}

/// What one request asked of the daemon. Only work keeps a daemon alive: a
/// health probe or a retirement request from any client must not reset the
/// idle clock, or every census of the host's daemons would hold them all.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub(crate) enum RequestActivity {
    /// A ping, a retirement request, or a request this daemon refuses:
    /// unparsable, of another protocol version, or without admissible jobs.
    Probe,
    /// Compile jobs or syntax facts.
    Work,
}

/// Holds one live connection until dropped.
pub(crate) struct Connection {
    state: std::sync::Arc<DaemonState>,
    worked: bool,
}

impl Connection {
    pub(crate) fn record(&mut self, activity: RequestActivity) {
        self.worked |= activity == RequestActivity::Work;
    }
}

impl Drop for Connection {
    fn drop(&mut self) {
        let mut live = lock(&self.state.connections.live);
        live.count -= 1;
        if self.worked {
            live.idle_since = Instant::now();
        }
        if live.count == 0 {
            self.state.connections.drained.notify_all();
        }
    }
}

/// Counts admitted jobs until dropped.
pub(crate) struct ActiveJobs<'a> {
    state: &'a DaemonState,
    count: usize,
}

impl Drop for ActiveJobs<'_> {
    fn drop(&mut self) {
        self.state
            .active_jobs
            .fetch_sub(self.count, Ordering::AcqRel);
    }
}

/// The (device, inode) of the socket a daemon bound. A successor may bind the
/// same path once this daemon stops owning it.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub(crate) struct BoundSocket {
    dev: u64,
    ino: u64,
}

impl BoundSocket {
    fn of(meta: &std::fs::Metadata) -> Self {
        Self {
            dev: meta.dev(),
            ino: meta.ino(),
        }
    }
}

/// Why a daemon retires.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub(crate) enum RetireCause {
    /// A client asked.
    Requested,
    /// No connection did work for the idle timeout.
    Idle,
    /// Its socket path no longer names the socket it bound, so no client can
    /// reach it (as Bazel's server exits when its pid file changes).
    SocketLost,
}

/// Retires the daemon on request: the socket disappears first, so a new
/// build starts a fresh daemon, and work already accepted finishes.
pub(crate) struct Retirement {
    socket_path: PathBuf,
    bound: BoundSocket,
    wake: Mutex<UnixStream>,
    started: AtomicBool,
}

impl Retirement {
    /// Call right after binding ``socket_path``.
    pub(crate) fn new(socket_path: PathBuf, wake: UnixStream) -> io::Result<Self> {
        let bound = host::link_metadata(&socket_path).required(&socket_path)?;
        Ok(Self {
            socket_path,
            bound: BoundSocket::of(&bound),
            wake: Mutex::new(wake),
            started: AtomicBool::new(false),
        })
    }

    /// Whether the socket path no longer names the socket this daemon bound.
    /// An error other than absence proves nothing, so it keeps the daemon.
    fn socket_lost(&self) -> bool {
        match host::link_metadata(&self.socket_path) {
            Host::Present(meta) => BoundSocket::of(&meta) != self.bound,
            Host::Absent => true,
            Host::Fault(_) => false,
        }
    }

    /// Unlinks the socket only while it is still the one this daemon bound.
    fn unlink_own_socket(&self) {
        let path = &self.socket_path;
        match host::link_metadata(path) {
            Host::Present(meta) if BoundSocket::of(&meta) == self.bound => {
                if let Err(err) = std::fs::remove_file(path)
                    && err.kind() != io::ErrorKind::NotFound
                {
                    eprintln!("backend daemon retirement could not remove its socket: {err}");
                }
            }
            // A successor's socket, or none: nothing of this daemon's remains.
            Host::Present(_) | Host::Absent => {}
            Host::Fault(fault) => {
                eprintln!("backend daemon retirement could not inspect its socket: {fault}")
            }
        }
    }
}

fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(PoisonError::into_inner)
}

impl DaemonState {
    pub(crate) fn new(
        resources: crate::backend_process::BackendResources,
        cache: DaemonCache,
        spawn_config_digest: Option<String>,
        request_limit_bytes: usize,
        max_jobs: usize,
        compile_slots: usize,
        retirement: Retirement,
    ) -> Self {
        Self {
            resources,
            cache,
            images: Default::default(),
            #[cfg(feature = "filesystem-discovery")]
            filesystem: Mutex::default(),
            stats: Mutex::new(DaemonStats::default()),
            spawn_config_digest,
            last_config_digest: Mutex::new(None),
            started_at: Instant::now(),
            request_limit_bytes,
            max_jobs,
            compile_slots: CompileSlots {
                free: Mutex::new(compile_slots.max(1)),
                released: Condvar::new(),
            },
            active_jobs: AtomicUsize::new(0),
            connections: Counter {
                live: Mutex::new(Live {
                    count: 0,
                    idle_since: Instant::now(),
                }),
                drained: Condvar::new(),
            },
            retirement,
        }
    }

    pub(crate) fn compile_slot(&self) -> CompileSlot<'_> {
        let mut free = lock(&self.compile_slots.free);
        while *free == 0 {
            free = self
                .compile_slots
                .released
                .wait(free)
                .unwrap_or_else(PoisonError::into_inner);
        }
        *free -= 1;
        CompileSlot(&self.compile_slots)
    }

    /// Registers a connection thread the daemon must outlive.
    pub(crate) fn connection(self: &std::sync::Arc<Self>) -> Connection {
        lock(&self.connections.live).count += 1;
        Connection {
            state: std::sync::Arc::clone(self),
            worked: false,
        }
    }

    /// Whether no client can reach this daemon any more (I5).
    pub(crate) fn socket_lost(&self) -> bool {
        self.retirement.socket_lost()
    }

    /// How long since the last connection that did work ended; `None` while
    /// any connection is live.
    pub(crate) fn idle_for(&self) -> Option<Duration> {
        let live = lock(&self.connections.live);
        (live.count == 0).then(|| live.idle_since.elapsed())
    }

    pub(crate) fn wait_for_connections(&self) {
        let mut live = lock(&self.connections.live);
        while live.count > 0 {
            live = self
                .connections
                .drained
                .wait(live)
                .unwrap_or_else(PoisonError::into_inner);
        }
    }

    pub(crate) fn admit_jobs(&self, count: usize) -> ActiveJobs<'_> {
        self.active_jobs.fetch_add(count, Ordering::AcqRel);
        ActiveJobs { state: self, count }
    }

    pub(crate) fn retiring(&self) -> bool {
        self.retirement.started.load(Ordering::Acquire)
    }

    /// Stops new connections and wakes the accept loop to drain and exit.
    pub(crate) fn retire(&self, cause: RetireCause) {
        if self.retirement.started.swap(true, Ordering::AcqRel) {
            return;
        }
        eprintln!("backend daemon retiring: {cause:?}");
        // Unlink before waking: a client that connects later finds no socket
        // and starts a fresh daemon instead of queueing on this one.
        self.retirement.unlink_own_socket();
        if let Err(err) = lock(&self.retirement.wake).write_all(&[1]) {
            eprintln!("backend daemon retirement could not wake its listener: {err}");
        }
    }

    pub(crate) fn stats(&self) -> MutexGuard<'_, DaemonStats> {
        lock(&self.stats)
    }

    pub(crate) fn record_config_digest(&self, digest: Option<&str>) {
        if let Some(digest) = digest {
            *lock(&self.last_config_digest) = Some(digest.to_string());
        }
    }

    pub(crate) fn health(&self) -> DaemonHealthResponse {
        let stats = self.stats();
        let (cache_entries, cache_bytes, resident_functions) = self.cache.health_usage();
        DaemonHealthResponse {
            protocol_version: BACKEND_DAEMON_PROTOCOL_VERSION,
            pid: std::process::id(),
            spawn_config_digest: self.spawn_config_digest.clone(),
            active_config_digest: lock(&self.last_config_digest).clone(),
            uptime_ms: self
                .started_at
                .elapsed()
                .as_millis()
                .min(u128::from(u64::MAX)) as u64,
            cache_entries,
            resident_functions,
            cache_bytes,
            cache_max_bytes: self.cache.max_bytes(),
            request_limit_bytes: Some(self.request_limit_bytes),
            max_jobs: Some(self.max_jobs),
            requests_total: stats.requests_total,
            jobs_total: stats.jobs_total,
            cache_hits: stats.cache_hits,
            cache_misses: stats.cache_misses,
            active_jobs: self.active_jobs.load(Ordering::Acquire),
            retiring: self.retiring(),
        }
    }
}
