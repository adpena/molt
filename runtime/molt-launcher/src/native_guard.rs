//! Ordinary sampled supervision for a preselected native launch.

use std::collections::{BTreeMap, BTreeSet};
use std::ffi::{OsStr, OsString};
use std::fs::{self, File, OpenOptions};
use std::io::{self, Read, Seek};
use std::os::unix::fs::OpenOptionsExt;
use std::os::unix::process::ExitStatusExt;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, ExitStatus, Stdio};
use std::sync::atomic::{AtomicI32, Ordering};
use std::sync::mpsc::{Receiver, RecvTimeoutError};
use std::sync::{Mutex, MutexGuard};
use std::time::{Duration, Instant};

use molt_host_process::process_table::{self, GuestProcessTree, GuestTreeSample, ProcessIdentity};
use molt_host_process::sampled_memory::{RssLimits, SampledMemory};

mod custody;
mod durable_directory;
mod guest;
mod process_policy;
mod profile;
mod scratch;

use custody::{GuardCustody, GuardStatus};
use guest::{GuestClosure, GuestExit, RssObservation, RssTrip};
use scratch::{Closure, ScratchLease, ScratchOutcome, reclaim_pending};

pub(super) use custody::GuardArtifactScope;

pub struct NativeGuestRequest {
    pub executable: PathBuf,
    pub arguments: Vec<OsString>,
    pub cwd: PathBuf,
    pub environment: BTreeMap<OsString, OsString>,
    pub capture: bool,
    pub timeout: Option<Duration>,
    pub guard_state_root: PathBuf,
    pub admitted_scratch_root: PathBuf,
    pub artifact_scope: GuardArtifactScope,
    pub repo_memory: RepoMemoryScope,
}

/// The caller preserves the ordinary automatic sentinel's exact scope. An
/// enclosing supervisor may own the repo scope while the guest tree remains
/// the responsibility of this invocation.
pub enum RepoMemoryScope {
    Local(RepoCommandScope),
    Delegated,
}

pub struct RepoCommandScope {
    pub roots: Vec<String>,
    pub entrypoints: Vec<String>,
    pub tool_products: Vec<String>,
}

impl RepoCommandScope {
    fn includes(&self, arguments: &[OsString]) -> bool {
        let text: Vec<_> = arguments
            .iter()
            .map(|part| part.to_string_lossy())
            .collect();
        let normalized = text.join(" ").replace('\\', "/");
        let policy = process_policy::repo_sentinel();
        if policy
            .inspection_tokens
            .iter()
            .any(|token| normalized.contains(token))
        {
            return false;
        }
        for root in self
            .roots
            .iter()
            .filter(|root| normalized.contains(root.as_str()))
        {
            if policy
                .process_before_products
                .iter()
                .chain(&self.tool_products)
                .chain(&policy.process_after_products)
                .chain(&self.entrypoints)
                .any(|token| normalized.contains(token))
                || policy
                    .entrypoints
                    .iter()
                    .chain(&self.entrypoints)
                    .any(|token| normalized.contains(&format!("{root}{token}")))
                || policy.artifact_roots.iter().any(|prefix| {
                    normalized
                        .split_once(&format!("{root}{prefix}"))
                        .is_some_and(|(_, suffix)| {
                            policy
                                .artifact_identities
                                .iter()
                                .any(|identity| suffix.contains(&identity.replace('\\', "/")))
                        })
                })
            {
                return true;
            }
        }
        false
    }
}

#[derive(Default)]
struct RepoGroups {
    observed: BTreeMap<u32, ProcessIdentity>,
}

impl RepoGroups {
    fn sample(
        &mut self,
        view: &GuestTreeSample,
        scope: &RepoCommandScope,
    ) -> io::Result<GuestTreeSample> {
        let mut seeds = BTreeSet::new();
        for row in view.members.values() {
            if row
                .identity
                .is_some_and(|identity| self.observed.get(&row.pid) == Some(&identity))
                || row.arguments()?.is_some_and(|argv| scope.includes(&argv))
            {
                seeds.insert(row.pid);
            }
        }
        // A prior identity or current command admits a root. Its descendants
        // qualify without repeating the root's command line, but a mixed
        // group with any unqualified member is outside the repo scope.
        let mut owned = seeds;
        loop {
            let count = owned.len();
            for row in view.members.values() {
                if row.parent.is_some_and(|parent| owned.contains(&parent)) {
                    owned.insert(row.pid);
                }
            }
            if owned.len() == count {
                break;
            }
        }
        let mut groups = BTreeMap::new();
        for row in view.members.values() {
            let qualified = owned.contains(&row.pid);
            groups
                .entry(row.group)
                .and_modify(|whole| *whole &= qualified)
                .or_insert(qualified);
        }
        let groups = guest::eligible_repo_groups(
            view,
            groups
                .into_iter()
                .filter_map(|(group, whole)| whole.then_some(group))
                .collect(),
        )?;
        let members: BTreeMap<_, _> = view
            .members
            .iter()
            .filter(|(_, row)| groups.contains(&row.group))
            .map(|(&pid, row)| (pid, row.clone()))
            .collect();
        self.observed = members
            .iter()
            .filter_map(|(&pid, row)| row.identity.map(|identity| (pid, identity)))
            .collect();
        Ok(GuestTreeSample {
            members,
            unresolved: BTreeSet::new(),
        })
    }
}

#[derive(Debug)]
pub enum NativeStop {
    GuestExited,
    ProcessRss { pid: u32, observed: u64, limit: u64 },
    TreeRss { observed: u64, limit: u64 },
    RepoRss { observed: u64, limit: u64 },
    Timeout,
    OperatorSignal(i32),
    Infrastructure(io::Error),
}

pub struct NativeGuestOutcome {
    pub stop: NativeStop,
    pub child_status: Option<ExitStatus>,
    pub descendants_closed: bool,
    pub stdout: Vec<u8>,
    pub stderr: Vec<u8>,
    pub elapsed: Duration,
    pub child_cpu: Duration,
    pub peak_process_rss: u64,
    pub peak_tree_rss: u64,
    pub cleanup_failure: Option<io::Error>,
    pub retention_diagnostics: Vec<String>,
    child_identity: Option<ProcessIdentity>,
    peak_pid: Option<u32>,
    trip_limits: Option<RssLimits>,
    orphans: BTreeSet<u32>,
    scratch: Option<ScratchOutcome>,
}

impl NativeGuestOutcome {
    fn new(started: Instant) -> Self {
        Self {
            stop: NativeStop::GuestExited,
            child_status: None,
            descendants_closed: false,
            stdout: Vec::new(),
            stderr: Vec::new(),
            elapsed: started.elapsed(),
            child_cpu: Duration::ZERO,
            peak_process_rss: 0,
            peak_tree_rss: 0,
            cleanup_failure: None,
            retention_diagnostics: Vec::new(),
            child_identity: None,
            peak_pid: None,
            trip_limits: None,
            orphans: BTreeSet::new(),
            scratch: None,
        }
    }

    fn observe_exit(&mut self, exited: GuestExit) {
        self.child_status = Some(exited.status);
        self.child_cpu = exited.user + exited.system;
        if exited.peak_rss_bytes > self.peak_process_rss {
            self.peak_process_rss = exited.peak_rss_bytes;
            self.peak_pid = self.child_identity.map(|child| child.pid);
        }
    }

    fn error(&mut self, error: io::Error) {
        if matches!(self.stop, NativeStop::GuestExited) {
            self.stop = NativeStop::Infrastructure(error);
        } else if self.cleanup_failure.is_none() {
            self.cleanup_failure = Some(error);
        }
    }

    pub(super) fn return_code(&self) -> i32 {
        if self.cleanup_failure.is_some() && !matches!(self.stop, NativeStop::OperatorSignal(_)) {
            return 125;
        }
        match &self.stop {
            NativeStop::GuestExited => self.child_status.map_or(1, |status| {
                status
                    .code()
                    .or_else(|| status.signal().map(|signal| -signal))
                    .unwrap_or(1)
            }),
            NativeStop::ProcessRss { .. }
            | NativeStop::TreeRss { .. }
            | NativeStop::RepoRss { .. } => 137,
            NativeStop::Timeout => 124,
            NativeStop::OperatorSignal(signal) => 128 + signal,
            NativeStop::Infrastructure(_) => 125,
        }
    }
}

/// Run exactly one native guest using the ordinary sampled guard. The launch
/// callback holds any admitted publication fence through `Command::spawn`.
/// Errors before spawn return separately from every outcome of a started guest.
#[cfg(test)]
fn supervise(
    request: NativeGuestRequest,
    spawn: impl FnOnce(&mut Command) -> io::Result<Child>,
) -> io::Result<NativeGuestOutcome> {
    supervise_with_signals(request, spawn, &SignalCapture::install()?)
}

pub fn supervise_with_signals(
    mut request: NativeGuestRequest,
    spawn: impl FnOnce(&mut Command) -> io::Result<Child>,
    signals: &SignalCapture,
) -> io::Result<NativeGuestOutcome> {
    let started = Instant::now();
    let memory = SampledMemory::for_cli(&request.environment)?;
    let child_cap = memory.child_backstop()?;
    let mut environment = std::mem::take(&mut request.environment);
    let mut marker = GuardCustody::begin(
        &request.guard_state_root,
        &request.artifact_scope,
        &request.cwd,
        &request.executable,
        &request.arguments,
    )?;
    let (marker_path, token) = marker.allocation();
    let lease = ScratchLease::acquire(&request.admitted_scratch_root, marker_path, token)?;
    marker.prepared(lease.outcome())?;
    marker.child_environment(&mut environment);
    lease.child_environment(&mut environment);
    memory.child_environment(&mut environment, child_cap);
    prepare_temporary_roots(&request.cwd, &environment)?;

    let mut command = Command::new(&request.executable);
    command
        .args(&request.arguments)
        .current_dir(&request.cwd)
        .env_clear()
        .envs(&environment);
    guest::isolate_child(&mut command, child_cap);
    let mut capture = if request.capture {
        let output = Capture::open(&environment)?;
        command
            .stdout(Stdio::from(output.stdout.try_clone()?))
            .stderr(Stdio::from(output.stderr.try_clone()?));
        Some(output)
    } else {
        None
    };
    marker.pending()?;
    let mut child = match spawn(&mut command) {
        Ok(child) => child,
        Err(error) => {
            let scratch = lease.finish(false, closed("spawn_refused"))?;
            marker.failed(scratch)?;
            return Err(error);
        }
    };
    drop(command);
    let mut outcome = NativeGuestOutcome::new(started);
    let child_identity = process_table::process(child.id()).and_then(|row| {
        row.and_then(|row| row.identity.filter(|_| row.group == child.id()))
            .ok_or_else(|| io::Error::other("native guest launch identity unavailable"))
    });
    let mut tree = match child_identity {
        Ok(identity) => {
            outcome.child_identity = Some(identity);
            GuestProcessTree::new(identity)
        }
        Err(error) => {
            outcome.error(error);
            let child_pid = child.id();
            // Without a verified birth and group, only the unreaped Child
            // itself is ours to stop. Retain custody for unknown descendants.
            if let Err(error) = child.kill() {
                outcome.error(error);
            }
            retain_unclosed(
                &mut outcome,
                marker,
                lease,
                vec![child_pid],
                "launch_identity_unavailable",
            );
            let reaped = guest::child_exit_observer(&child).and_then(|exit| {
                exit.recv_timeout(Duration::from_secs(2))
                    .map_err(io::Error::other)??;
                guest::reap_guest(child)
            });
            match reaped {
                Ok(exited) => outcome.observe_exit(exited),
                Err(error) => outcome.error(error),
            }
            outcome.elapsed = started.elapsed();
            profile::record(&request, &environment, &memory, child_cap, &mut outcome);
            return Ok(outcome);
        }
    };
    if let Err(error) = marker.running(tree.root_identity(), child.id()) {
        outcome.error(error);
    }
    let exit = guest::child_exit_observer(&child);
    match exit {
        Ok(exit) => Watch::new(
            &memory,
            &request.repo_memory,
            signals,
            &exit,
            request.timeout,
            request.capture,
            started,
        )
        .run(&mut outcome, &mut tree, &mut marker),
        Err(error) => outcome.error(error),
    }
    let closure = if matches!(outcome.stop, NativeStop::Infrastructure(_)) {
        finish_unexpected_stop(&mut tree)
    } else {
        guest::close_before_reap(&mut tree, memory.termination_wait)
    };
    match closure {
        Ok(GuestClosure::Closed { orphans }) => {
            outcome.descendants_closed = true;
            outcome.orphans = orphans;
            match guest::reap_guest(child) {
                Ok(exited) => outcome.observe_exit(exited),
                Err(error) => outcome.error(error),
            }
            if let Some(capture) = capture.as_mut()
                && let Err(error) = capture.read(&mut outcome)
            {
                outcome.error(error);
            }
            let success = matches!(outcome.stop, NativeStop::GuestExited)
                && outcome.child_status.is_some_and(|status| status.success());
            let settled = lease
                .finish(success, closed("sampled_guest_tree_closed"))
                .and_then(|scratch| {
                    if !success || !scratch.resolved() || !outcome.orphans.is_empty() {
                        outcome.scratch = Some(scratch.clone());
                    }
                    marker.complete(scratch)
                });
            if let Err(error) = settled {
                outcome.error(error);
            }
        }
        Ok(GuestClosure::Unproven { groups }) => {
            outcome.error(io::Error::other(
                "native guest process-tree closure unproven",
            ));
            retain_unclosed(
                &mut outcome,
                marker,
                lease,
                groups.into_iter().collect(),
                "sampled_guest_tree_unproven",
            );
        }
        Err(error) => {
            outcome.error(error);
            retain_unclosed(
                &mut outcome,
                marker,
                lease,
                vec![child.id()],
                "sampled_guest_tree_observation_failed",
            );
        }
    }
    if outcome.descendants_closed {
        outcome.retention_diagnostics = reclaim_pending(&request.admitted_scratch_root)
            .unwrap_or_else(|error| vec![error.to_string()]);
    }
    outcome.elapsed = started.elapsed();
    profile::record(&request, &environment, &memory, child_cap, &mut outcome);
    Ok(outcome)
}

fn retain_unclosed(
    outcome: &mut NativeGuestOutcome,
    mut marker: GuardCustody<'_>,
    lease: ScratchLease,
    groups: Vec<u32>,
    reason: &str,
) {
    outcome.orphans.extend(&groups);
    let retained = lease.finish(false, unproven(reason)).and_then(|scratch| {
        outcome.scratch = Some(scratch.clone());
        marker.orphaned(groups, scratch)
    });
    if let Err(error) = retained {
        outcome.error(error);
    }
}

fn prepare_temporary_roots(
    cwd: &Path,
    environment: &BTreeMap<OsString, OsString>,
) -> io::Result<()> {
    for name in ["TMPDIR", "TMP", "TEMP"] {
        if let Some(root) = environment
            .get(OsStr::new(name))
            .filter(|root| !root.is_empty())
        {
            fs::create_dir_all(cwd.join(root))?;
        }
    }
    Ok(())
}

fn closed(reason: &str) -> Closure {
    Closure {
        authority: "molt.native-guest".into(),
        closed: true,
        reason: reason.into(),
    }
}

fn unproven(reason: &str) -> Closure {
    Closure {
        authority: "molt.native-guest".into(),
        closed: false,
        reason: reason.into(),
    }
}

struct Capture {
    stdout: File,
    stderr: File,
}

impl Capture {
    fn open(environment: &BTreeMap<OsString, OsString>) -> io::Result<Self> {
        let scratch = environment
            .get(OsStr::new("MOLT_GUARD_SCRATCH_ROOT"))
            .ok_or_else(|| {
                io::Error::other("native capture requires the existing scratch lease")
            })?;
        let scratch = Path::new(scratch);
        let open = |name: &str| {
            OpenOptions::new()
                .read(true)
                .write(true)
                .create_new(true)
                .mode(0o600)
                .open(scratch.join(name))
        };
        Ok(Self {
            stdout: open("stdout")?,
            stderr: open("stderr")?,
        })
    }

    fn read(&mut self, outcome: &mut NativeGuestOutcome) -> io::Result<()> {
        self.stdout.rewind()?;
        self.stderr.rewind()?;
        self.stdout.read_to_end(&mut outcome.stdout)?;
        self.stderr.read_to_end(&mut outcome.stderr)?;
        Ok(())
    }
}

static SIGNAL_USE: Mutex<()> = Mutex::new(());
static INTERRUPTED: AtomicI32 = AtomicI32::new(0);
const SIGNALS: [libc::c_int; 3] = [libc::SIGINT, libc::SIGTERM, libc::SIGHUP];

extern "C" fn handle_signal(signal: libc::c_int) {
    let _ = INTERRUPTED.compare_exchange(0, signal, Ordering::Relaxed, Ordering::Relaxed);
}

pub struct SignalCapture {
    previous: Vec<(libc::c_int, libc::sigaction)>,
    _slot: MutexGuard<'static, ()>,
}

impl SignalCapture {
    pub fn install() -> io::Result<Self> {
        let slot = SIGNAL_USE.try_lock().map_err(|_| {
            io::Error::other("ordinary native guest supervision already owns the process signals")
        })?;
        INTERRUPTED.store(0, Ordering::Relaxed);
        let mut capture = Self {
            previous: Vec::new(),
            _slot: slot,
        };
        for signal in SIGNALS {
            // SAFETY: sigaction fills a compatible previous action and its
            // handler does nothing except store to a lock-free signal register.
            unsafe {
                let mut action: libc::sigaction = std::mem::zeroed();
                let mut previous: libc::sigaction = std::mem::zeroed();
                action.sa_sigaction = handle_signal as *const () as libc::sighandler_t;
                libc::sigemptyset(&mut action.sa_mask);
                if libc::sigaction(signal, &action, &mut previous) != 0 {
                    return Err(io::Error::last_os_error());
                }
                capture.previous.push((signal, previous));
            }
        }
        Ok(capture)
    }

    pub fn observed(&self) -> Option<i32> {
        let signal = INTERRUPTED.load(Ordering::Relaxed);
        (signal != 0).then_some(signal)
    }
}

impl Drop for SignalCapture {
    fn drop(&mut self) {
        for (signal, previous) in self.previous.iter().rev() {
            // SAFETY: the action was returned by sigaction for this signal.
            unsafe {
                libc::sigaction(*signal, previous, std::ptr::null_mut());
            }
        }
    }
}

struct Watch<'a> {
    memory: &'a SampledMemory,
    repo: &'a RepoMemoryScope,
    signals: &'a SignalCapture,
    exit: &'a Receiver<io::Result<()>>,
    deadline: Option<Instant>,
    keepalive: Option<Duration>,
    started: Instant,
}

impl<'a> Watch<'a> {
    fn new(
        memory: &'a SampledMemory,
        repo: &'a RepoMemoryScope,
        signals: &'a SignalCapture,
        exit: &'a Receiver<io::Result<()>>,
        timeout: Option<Duration>,
        captured: bool,
        started: Instant,
    ) -> Self {
        Self {
            memory,
            repo,
            signals,
            exit,
            deadline: timeout.and_then(|timeout| started.checked_add(timeout)),
            keepalive: if captured {
                None
            } else {
                memory.keepalive_interval
            },
            started,
        }
    }

    fn run(
        &self,
        outcome: &mut NativeGuestOutcome,
        tree: &mut GuestProcessTree,
        marker: &mut GuardCustody<'_>,
    ) {
        let mut delay = self.memory.poll_interval.min(Duration::from_millis(20));
        let mut repo_groups = RepoGroups::default();
        let mut next_keepalive = self
            .keepalive
            .and_then(|interval| self.started.checked_add(interval));
        loop {
            let wait = self.deadline.map_or(delay, |deadline| {
                delay.min(deadline.saturating_duration_since(Instant::now()))
            });
            match self.exit.recv_timeout(wait) {
                Ok(Ok(())) => {
                    if let Some(signal) = self.signals.observed() {
                        outcome.stop = NativeStop::OperatorSignal(signal);
                    }
                    return;
                }
                Ok(Err(error)) => {
                    outcome.error(error);
                    return;
                }
                Err(RecvTimeoutError::Disconnected) => {
                    outcome.error(io::Error::other("native guest exit observer disconnected"));
                    return;
                }
                Err(RecvTimeoutError::Timeout) => {}
            }
            let sample_started = Instant::now();
            if let Some(signal) = self.signals.observed() {
                outcome.stop = NativeStop::OperatorSignal(signal);
                stop_guest(
                    outcome,
                    tree,
                    marker,
                    GuardStatus::GuardSignalTerminating,
                    self.exit,
                    Duration::from_secs(10),
                );
                return;
            }
            if !matches!(outcome.stop, NativeStop::GuestExited) {
                return;
            }
            if self
                .deadline
                .is_some_and(|deadline| Instant::now() >= deadline)
            {
                outcome.stop = NativeStop::Timeout;
                stop_guest(
                    outcome,
                    tree,
                    marker,
                    GuardStatus::TimeoutTerminating,
                    self.exit,
                    Duration::ZERO,
                );
                return;
            }
            let observation = tree.sample().and_then(|sample| {
                let own = observe_memory(outcome, &sample, self.memory)?;
                if own.is_some() {
                    return Ok(own);
                }
                let RepoMemoryScope::Local(scope) = self.repo else {
                    return Ok(None);
                };
                let selected = repo_groups.sample(&sample, scope)?;
                if selected.members.is_empty() {
                    return Ok(None);
                }
                let observed = RssObservation::sample(&selected)?.tree;
                let limits = self.memory.current_limits(observed)?;
                let limit = limits.global;
                if observed <= limit {
                    return Ok(None);
                }
                // A qualifying helper group cannot grant authority over the
                // calling guest group. Signal only admitted members.
                guest::terminate_owned(&selected, libc::SIGTERM)?;
                std::thread::sleep(Duration::from_millis(250));
                guest::terminate_owned(&selected, libc::SIGKILL)?;
                if selected.members.contains_key(&tree.root_identity().pid) {
                    outcome.stop = NativeStop::RepoRss { observed, limit };
                    outcome.trip_limits = Some(limits);
                    marker.update(GuardStatus::RssLimitTerminating)?;
                }
                Ok(None)
            });
            match observation {
                Ok(Some(stop)) => {
                    outcome.stop = stop;
                    stop_guest(
                        outcome,
                        tree,
                        marker,
                        GuardStatus::RssLimitTerminating,
                        self.exit,
                        Duration::ZERO,
                    );
                    return;
                }
                Ok(None) => {}
                Err(error) => {
                    outcome.error(error);
                    return;
                }
            }
            if next_keepalive.is_some_and(|next| next <= Instant::now()) {
                eprintln!(
                    "memory_guard: MOLT_CLI guarded command still running ({:.1}s)",
                    self.started.elapsed().as_secs_f64()
                );
                next_keepalive = self
                    .keepalive
                    .and_then(|interval| Instant::now().checked_add(interval));
            }
            delay = self
                .memory
                .poll_interval
                .max(sample_started.elapsed().saturating_mul(2));
        }
    }
}

fn observe_memory(
    outcome: &mut NativeGuestOutcome,
    sample: &GuestTreeSample,
    memory: &SampledMemory,
) -> io::Result<Option<NativeStop>> {
    let owned = RssObservation::sample(sample)?;
    if owned.peak_process_rss() > outcome.peak_process_rss {
        outcome.peak_process_rss = owned.peak_process_rss();
        outcome.peak_pid = owned.peak_pid();
    }
    outcome.peak_tree_rss = outcome.peak_tree_rss.max(owned.tree);
    let limits = memory.current_limits(owned.tree)?;
    if let Some(trip) = owned.trip(limits) {
        outcome.trip_limits = Some(limits);
        return Ok(Some(match trip {
            RssTrip::Process {
                pid,
                resident_bytes,
                limit,
            } => NativeStop::ProcessRss {
                pid,
                observed: resident_bytes,
                limit,
            },
            RssTrip::Tree {
                resident_bytes,
                limit,
            } => NativeStop::TreeRss {
                observed: resident_bytes,
                limit,
            },
        }));
    }
    Ok(None)
}

fn stop_guest(
    outcome: &mut NativeGuestOutcome,
    tree: &mut GuestProcessTree,
    marker: &mut GuardCustody<'_>,
    status: GuardStatus,
    exit: &Receiver<io::Result<()>>,
    grace: Duration,
) {
    let stopped = (|| -> io::Result<()> {
        marker.update(status)?;
        if !grace.is_zero() {
            guest::terminate_owned(&tree.sample()?, libc::SIGTERM)?;
            if let Ok(exited) = exit.recv_timeout(grace) {
                return exited;
            }
        }
        guest::terminate_owned(&tree.sample()?, libc::SIGKILL)?;
        exit.recv_timeout(Duration::from_secs(2))
            .map_err(io::Error::other)?
    })();
    if let Err(error) = stopped {
        outcome.error(error);
    }
}

fn finish_unexpected_stop(tree: &mut GuestProcessTree) -> io::Result<GuestClosure> {
    guest::terminate_owned(&tree.sample()?, libc::SIGKILL)?;
    guest::close_before_reap(tree, Duration::from_secs(2))
}

#[cfg(all(test, target_os = "macos"))]
mod tests {
    use super::*;
    use std::os::unix::process::ExitStatusExt;

    fn request(root: &Path, executable: &str, arguments: &[&str]) -> NativeGuestRequest {
        NativeGuestRequest {
            executable: executable.into(),
            arguments: arguments.iter().map(OsString::from).collect(),
            cwd: root.into(),
            environment: BTreeMap::from([
                ("MOLT_MEMORY_TOTAL_GB".into(), "32".into()),
                ("MOLT_MEMORY_AVAILABLE_GB".into(), "12".into()),
                ("TERM".into(), "live".into()),
            ]),
            capture: true,
            timeout: None,
            guard_state_root: root.join("guard"),
            admitted_scratch_root: root.join("gs/v2"),
            artifact_scope: GuardArtifactScope {
                checkout: root.into(),
                paths: vec![root.into()],
            },
            repo_memory: RepoMemoryScope::Local(RepoCommandScope {
                roots: vec!["/bin".into()],
                entrypoints: vec!["/sleep".into()],
                tool_products: Vec::new(),
            }),
        }
    }

    #[test]
    fn native_guard_preserves_capture_status_lease_and_timeout() {
        let tmp = fs::canonicalize(std::env::temp_dir()).unwrap();
        let root = tmp.join(format!(
            "molt-native-guard-{}",
            custody::random_token().unwrap()
        ));
        fs::create_dir(&root).unwrap();
        let normal = request(
            &root,
            "/bin/sh",
            &[
                "-c",
                "test -d \"$MOLT_GUARD_SCRATCH_ROOT\" || exit 39; echo \"$TERM\"; echo stderr >&2; exit 17",
            ],
        );
        let complete = supervise(normal, Command::spawn).unwrap();
        assert!(matches!(complete.stop, NativeStop::GuestExited));
        assert!(complete.descendants_closed);
        assert_eq!(complete.child_status.unwrap().code(), Some(17));
        assert_eq!(complete.stdout, b"live\n");
        assert_eq!(complete.stderr, b"stderr\n");
        assert!(complete.cleanup_failure.is_none());
        let profile_root = root.join("harness_memory_guard");
        let profile_log = profile_root.join("commands.jsonl");
        let failed_profile = fs::read_to_string(&profile_log).unwrap();
        let event: serde_json::Value = serde_json::from_str(&failed_profile).unwrap();
        assert_eq!(event["event"], "guarded_command_profile");
        assert_eq!(event["status"], "failed");
        assert_eq!(event["returncode"], 17);
        assert_eq!(event["descendants_closed"], true);
        assert_eq!(event["repro"]["command"][0], "/bin/sh");
        assert!(!profile_root.join("incidents").exists());

        let passed =
            supervise(request(&root, "/bin/sh", &["-c", "exit 0"]), Command::spawn).unwrap();
        assert_eq!(passed.return_code(), 0);
        assert_eq!(fs::read_to_string(&profile_log).unwrap(), failed_profile);

        let mut long = request(&root, "/bin/sleep", &["20"]);
        long.timeout = Some(Duration::from_millis(50));
        let interrupted = supervise(long, Command::spawn).unwrap();
        assert!(matches!(interrupted.stop, NativeStop::Timeout));
        assert!(interrupted.descendants_closed);
        assert!(interrupted.elapsed < Duration::from_secs(3));
        assert!(interrupted.cleanup_failure.is_none());
        assert_eq!(fs::read_dir(root.join("guard/active")).unwrap().count(), 0);
        let incidents: Vec<_> = fs::read_dir(profile_root.join("incidents"))
            .unwrap()
            .map(Result::unwrap)
            .collect();
        assert_eq!(incidents.len(), 1);
        let incident: serde_json::Value =
            serde_json::from_slice(&fs::read(incidents[0].path()).unwrap()).unwrap();
        assert_eq!(incident["status"], "timeout");
        assert_eq!(incident["returncode"], 124);
        assert_eq!(incident["descendants_closed"], true);
        assert_eq!(incident["repro"]["limits"]["timeout_s"], 0.05);
        assert_eq!(incident["repro"]["command"][0], "/bin/sleep");
        assert_eq!(incident["temporary_artifacts"]["closure"]["closed"], true);

        for (script, code, shell_status) in [("exit 143", 143, true), ("kill -TERM $$", -15, false)]
        {
            let guest_signal =
                supervise(request(&root, "/bin/sh", &["-c", script]), Command::spawn).unwrap();
            assert_eq!(guest_signal.return_code(), code);
            assert!(matches!(guest_signal.stop, NativeStop::GuestExited));
            let profiles = fs::read_to_string(&profile_log).unwrap();
            let event: serde_json::Value =
                serde_json::from_str(profiles.lines().last().unwrap()).unwrap();
            assert_eq!(event["status"], "signal_exit");
            assert_eq!(event["exit_signal"]["signal"], 15);
            assert_eq!(event["exit_signal"]["name"], "SIGTERM");
            assert_eq!(
                event["exit_signal"]["conventional_shell_status"],
                shell_status
            );
            assert!(event["guard_signal"].is_null());
        }

        let outside_group = request(&root, "/bin/sleep", &["20"]);
        let mut outside_pid = 0;
        let refused = supervise(outside_group, |_| {
            let child = Command::new("/bin/sleep").arg("20").spawn()?;
            outside_pid = child.id();
            Ok(child)
        })
        .unwrap();
        assert!(matches!(refused.stop, NativeStop::Infrastructure(_)));
        assert!(!refused.descendants_closed);
        assert_eq!(refused.child_status.unwrap().signal(), Some(libc::SIGKILL));
        assert!(process_table::process(outside_pid).unwrap().is_none());
        assert_eq!(
            fs::read_dir(root.join("guard/active"))
                .unwrap()
                .filter_map(Result::ok)
                .filter(|item| item.path().extension() == Some(OsStr::new("json")))
                .count(),
            1
        );
        fs::remove_dir_all(root).unwrap();
    }
}
