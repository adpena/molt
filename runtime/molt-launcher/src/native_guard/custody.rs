//! Publishes ordinary guard instances to the checkout's active/retired custody.

use std::collections::BTreeMap;
use std::ffi::{CStr, OsString};
use std::fmt::Write as _;
use std::fs::{self, File, OpenOptions};
use std::io;
use std::os::fd::AsRawFd;
use std::os::unix::fs::{MetadataExt, OpenOptionsExt};
use std::path::{Path, PathBuf};
use std::time::{SystemTime, UNIX_EPOCH};

use serde::Serialize;

use super::scratch::ScratchOutcome;
use molt_host_process::process_table::{ProcessIdentity, process};

#[derive(Debug, Serialize)]
pub struct GuardArtifactScope {
    pub checkout: PathBuf,
    pub paths: Vec<PathBuf>,
}

#[derive(Serialize)]
struct MarkerProcess {
    pid: u32,
    started_at_ns: u64,
    #[serde(skip_serializing_if = "Option::is_none")]
    pgid: Option<u32>,
}

#[derive(Clone, Copy, Serialize)]
#[serde(rename_all = "snake_case")]
pub(super) enum GuardStatus {
    GuardStarting,
    LaunchPrepared,
    SpawnPending,
    SpawnFailed,
    ChildRunning,
    RssLimitTerminating,
    TimeoutTerminating,
    GuardSignalTerminating,
    GuardException,
    Completed,
}

#[derive(Serialize)]
#[serde(rename_all = "snake_case")]
enum ChildLaunch {
    NotStarted,
    Pending,
    Failed,
    Recorded,
}

#[derive(Serialize)]
struct GuardRecord<'a> {
    schema_version: u8,
    pid: u32,
    token: String,
    guard_process: MarkerProcess,
    child_process: Option<MarkerProcess>,
    child_launch_state: ChildLaunch,
    path: PathBuf,
    command: Vec<String>,
    cwd: &'a Path,
    artifact_scope: &'a GuardArtifactScope,
    status: GuardStatus,
    created_at: String,
    updated_at: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    descendants_closed: Option<bool>,
    orphaned_process_groups: Vec<u32>,
    #[serde(skip_serializing_if = "Option::is_none")]
    temporary_artifacts: Option<ScratchOutcome>,
}

pub(super) struct GuardCustody<'a> {
    state: &'a Path,
    path: PathBuf,
    lock_path: PathBuf,
    record: GuardRecord<'a>,
}

impl<'a> GuardCustody<'a> {
    pub(super) fn begin(
        state: &'a Path,
        artifact_scope: &'a GuardArtifactScope,
        cwd: &'a Path,
        program: &Path,
        arguments: &[OsString],
    ) -> io::Result<Self> {
        let pid = std::process::id();
        let guard = process(pid)?
            .and_then(|row| row.identity)
            .ok_or_else(|| io::Error::other("cannot identify the native guest supervisor"))?;
        let token = random_token()?;
        let active = state.join("active");
        fs::create_dir_all(&active)?;
        let path = active.join(format!("guard-{pid}-{token}.json"));
        let lock_path = path.with_extension("lock");
        let timestamp = utc_timestamp()?;
        let record = GuardRecord {
            schema_version: 2,
            pid,
            token,
            guard_process: MarkerProcess {
                pid,
                started_at_ns: guard.started_at_ns,
                pgid: None,
            },
            child_process: None,
            child_launch_state: ChildLaunch::NotStarted,
            path: std::env::current_exe()?,
            command: std::iter::once(program.as_os_str())
                .chain(arguments.iter().map(OsString::as_os_str))
                .map(|argument| argument.to_string_lossy().into_owned())
                .collect(),
            cwd,
            artifact_scope,
            status: GuardStatus::GuardStarting,
            created_at: timestamp.clone(),
            updated_at: timestamp,
            descendants_closed: None,
            orphaned_process_groups: Vec::new(),
            temporary_artifacts: None,
        };
        let custody = Self {
            state,
            path,
            lock_path,
            record,
        };
        custody.publish()?;
        Ok(custody)
    }

    pub(super) fn child_environment(&self, environment: &mut BTreeMap<OsString, OsString>) {
        for (name, value) in [
            ("MOLT_MEMORY_GUARD_ACTIVE", OsString::from("1")),
            ("MOLT_MEMORY_GUARD_PID", self.record.pid.to_string().into()),
            ("MOLT_MEMORY_GUARD_TOKEN", self.record.token.clone().into()),
            (
                "MOLT_MEMORY_GUARD_MARKER",
                self.path.clone().into_os_string(),
            ),
        ] {
            environment.insert(name.into(), value);
        }
    }

    pub(super) fn pending(&mut self) -> io::Result<()> {
        self.record.child_launch_state = ChildLaunch::Pending;
        self.update(GuardStatus::SpawnPending)
    }

    pub(super) fn allocation(&self) -> (&Path, &str) {
        (&self.path, &self.record.token)
    }

    pub(super) fn prepared(&mut self, scratch: ScratchOutcome) -> io::Result<()> {
        self.record.temporary_artifacts = Some(scratch);
        self.update(GuardStatus::LaunchPrepared)
    }

    pub(super) fn failed(&mut self, scratch: ScratchOutcome) -> io::Result<()> {
        self.record.child_launch_state = ChildLaunch::Failed;
        self.record.temporary_artifacts = Some(scratch);
        self.update(GuardStatus::SpawnFailed)
    }

    pub(super) fn running(&mut self, child: ProcessIdentity, group: u32) -> io::Result<()> {
        self.record.child_process = Some(MarkerProcess {
            pid: child.pid,
            started_at_ns: child.started_at_ns,
            pgid: Some(group),
        });
        self.record.child_launch_state = ChildLaunch::Recorded;
        self.update(GuardStatus::ChildRunning)
    }

    pub(super) fn update(&mut self, status: GuardStatus) -> io::Result<()> {
        self.record.status = status;
        self.record.updated_at = utc_timestamp()?;
        self.publish()
    }

    pub(super) fn orphaned(&mut self, groups: Vec<u32>, scratch: ScratchOutcome) -> io::Result<()> {
        self.record.orphaned_process_groups = groups;
        self.record.descendants_closed = Some(false);
        self.record.temporary_artifacts = Some(scratch);
        self.update(GuardStatus::GuardException)
    }

    pub(super) fn complete(mut self, scratch: ScratchOutcome) -> io::Result<()> {
        let resolved = scratch.resolved();
        self.record.temporary_artifacts = Some(scratch);
        self.record.descendants_closed = Some(true);
        if !resolved {
            self.update(GuardStatus::GuardException)?;
            return Err(io::Error::other(
                "native guest scratch custody remains unresolved",
            ));
        }
        self.record.status = GuardStatus::Completed;
        self.record.updated_at = utc_timestamp()?;
        let lock = self.lock()?;
        self.publish_locked()?;
        let retired = self.state.join("retired").join(self.record.pid.to_string());
        fs::create_dir_all(&retired)?;
        let name = self
            .path
            .file_name()
            .ok_or_else(|| io::Error::other("guard marker has no name"))?;
        let destination = retired.join(name);
        // The marker is always stored under a fresh token for this process.
        // Do not replace a preexisting history entry even in case of tampering.
        molt_artifact_publish::move_regular_file_exclusive(&self.path, &destination)?;
        drop(lock);
        fs::remove_file(self.lock_path)
    }

    fn lock(&self) -> io::Result<File> {
        exclusive_lock(&self.lock_path)
    }

    fn publish(&self) -> io::Result<()> {
        let _lock = self.lock()?;
        self.publish_locked()
    }

    fn publish_locked(&self) -> io::Result<()> {
        let payload = serde_json::to_vec(&self.record)?;
        molt_artifact_publish::write_bytes_atomically(&self.path, &payload)
    }
}

pub(super) fn random_token() -> io::Result<String> {
    let mut token = [0u8; 16];
    getrandom::fill(&mut token).map_err(|error| io::Error::other(error.to_string()))?;
    Ok(hex_bytes(&token))
}

pub(super) fn hex_bytes(bytes: &[u8]) -> String {
    let mut encoded = String::with_capacity(2 * bytes.len());
    for byte in bytes {
        write!(&mut encoded, "{byte:02x}").expect("write to string");
    }
    encoded
}

pub(super) fn exclusive_lock(path: &Path) -> io::Result<File> {
    acquire_lock(path, true)
}

pub(super) fn lock_existing(path: &Path) -> io::Result<File> {
    acquire_lock(path, false)
}

fn acquire_lock(path: &Path, create: bool) -> io::Result<File> {
    let lock = OpenOptions::new()
        .read(true)
        .write(true)
        .create(create)
        .truncate(false)
        .mode(0o600)
        .custom_flags(libc::O_NOFOLLOW)
        .open(path)?;
    // SAFETY: the descriptor belongs to the open lock file.
    if unsafe { libc::flock(lock.as_raw_fd(), libc::LOCK_EX | libc::LOCK_NB) } != 0 {
        return Err(io::Error::last_os_error());
    }
    let named = fs::symlink_metadata(path)?;
    let held = lock.metadata()?;
    if !named.is_file()
        || named.len() != 0
        || (named.dev(), named.ino()) != (held.dev(), held.ino())
    {
        return Err(io::Error::other("guard custody lock changed while opening"));
    }
    Ok(lock)
}

pub(super) fn utc_timestamp() -> io::Result<String> {
    utc_timestamp_at(SystemTime::now())
}

pub(super) fn utc_timestamp_at(time: SystemTime) -> io::Result<String> {
    let elapsed = time.duration_since(UNIX_EPOCH).map_err(io::Error::other)?;
    let seconds = libc::time_t::try_from(elapsed.as_secs()).map_err(io::Error::other)?;
    // SAFETY: this zeroed calendar structure is filled by gmtime_r.
    let mut calendar: libc::tm = unsafe { std::mem::zeroed() };
    let mut buffer = [0; 32];
    // SAFETY: the calendar and format buffers are both live and unaliased.
    unsafe {
        if libc::gmtime_r(&seconds, &mut calendar).is_null()
            || libc::strftime(
                buffer.as_mut_ptr(),
                buffer.len(),
                c"%Y-%m-%dT%H:%M:%S".as_ptr(),
                &calendar,
            ) == 0
        {
            return Err(io::Error::other("cannot format guard marker time"));
        }
        let seconds = CStr::from_ptr(buffer.as_ptr()).to_string_lossy();
        Ok(format!("{seconds}.{:06}+00:00", elapsed.subsec_micros()))
    }
}
