//! Terminal evidence for the existing guarded-command profile and incident readers.

use std::collections::{BTreeMap, BTreeSet};
use std::ffi::{OsStr, OsString};
use std::fs::{self, OpenOptions};
use std::io::{self, Write};
use std::os::unix::fs::OpenOptionsExt;
use std::os::unix::process::ExitStatusExt;
use std::path::{Path, PathBuf};
use std::time::{Duration, UNIX_EPOCH};

use molt_artifact_publish::write_bytes_atomically;
use molt_host_process::process_table::{self, ProcessIdentity, ProcessRow};
use molt_host_process::sampled_memory::{RssLimits, SampledMemory};
use serde_json::{Value, json};

use super::custody::{random_token, utc_timestamp, utc_timestamp_at};
use super::process_policy::{observed_host_control_plane, repro_environment};
use super::{NativeGuestOutcome, NativeGuestRequest, NativeStop};
use crate::selection_generated::GIB_BYTES;

const PREFIX: &str = "MOLT_CLI";
const EVENT: &str = "guarded_command_profile";
const PROFILE_FILE: &str = "commands.jsonl";
const DEFAULT_PROFILE_MB: f64 = 16.0;

type Environment = BTreeMap<OsString, OsString>;
type ReproEnvironment = BTreeMap<String, String>;

fn text(environment: &Environment, name: &str) -> String {
    environment
        .get(OsStr::new(name))
        .map_or_else(String::new, |value| value.to_string_lossy().into_owned())
}

#[derive(Clone, Copy)]
enum Status {
    Failed,
    SignalExit { signal: i32, shell_status: bool },
    OrphanCleanup,
    RssLimit,
    Timeout,
    OperatorSignal(i32),
    Infrastructure,
}

impl Status {
    fn from_outcome(outcome: &NativeGuestOutcome) -> Option<Self> {
        match &outcome.stop {
            NativeStop::GuestExited
                if let Some(signal) = outcome.child_status.and_then(|exit| exit.signal()) =>
            {
                Some(Self::SignalExit {
                    signal,
                    shell_status: false,
                })
            }
            NativeStop::GuestExited if (129..=192).contains(&outcome.return_code()) => {
                Some(Self::SignalExit {
                    signal: outcome.return_code() - 128,
                    shell_status: true,
                })
            }
            NativeStop::GuestExited if outcome.return_code() != 0 => Some(Self::Failed),
            NativeStop::GuestExited if !outcome.orphans.is_empty() => Some(Self::OrphanCleanup),
            NativeStop::GuestExited => None,
            NativeStop::ProcessRss { .. }
            | NativeStop::TreeRss { .. }
            | NativeStop::RepoRss { .. } => Some(Self::RssLimit),
            NativeStop::Timeout => Some(Self::Timeout),
            NativeStop::OperatorSignal(signal) => Some(Self::OperatorSignal(*signal)),
            NativeStop::Infrastructure(_) => Some(Self::Infrastructure),
        }
    }

    fn name(self) -> &'static str {
        match self {
            Self::Failed => "failed",
            Self::SignalExit { .. } => "signal_exit",
            Self::OrphanCleanup => "pass_with_orphan_cleanup",
            Self::RssLimit => "rss_limit_exceeded",
            Self::Timeout => "timeout",
            Self::OperatorSignal(_) => "guard_interrupted",
            Self::Infrastructure => "infrastructure_error",
        }
    }
}

pub(super) fn record(
    request: &NativeGuestRequest,
    environment: &Environment,
    memory: &SampledMemory,
    child_cap: Option<u64>,
    outcome: &mut NativeGuestOutcome,
) {
    let Some(status) = Status::from_outcome(outcome) else {
        return;
    };
    let context = Context {
        request,
        environment,
        memory,
        child_cap,
        outcome,
    };
    match context.publish(status) {
        Ok(Some(incident)) => outcome.retention_diagnostics.push(format!(
            "memory_guard: repro context: record={} command={}",
            incident.display(),
            request.executable.display(),
        )),
        Ok(None) => {}
        Err(error) => outcome.retention_diagnostics.push(format!(
            "memory_guard: command profile write failed: {error}"
        )),
    }
}

struct Context<'a> {
    request: &'a NativeGuestRequest,
    environment: &'a Environment,
    memory: &'a SampledMemory,
    child_cap: Option<u64>,
    outcome: &'a NativeGuestOutcome,
}

impl Context<'_> {
    fn publish(&self, status: Status) -> io::Result<Option<PathBuf>> {
        let dir = self
            .request
            .guard_state_root
            .parent()
            .ok_or_else(|| io::Error::other("guard state has no artifact parent"))?
            .join("harness_memory_guard");
        let command = std::iter::once(self.request.executable.to_string_lossy().into_owned())
            .chain(
                self.request
                    .arguments
                    .iter()
                    .map(|part| part.to_string_lossy().into_owned()),
            )
            .collect::<Vec<_>>();
        let timestamp = utc_timestamp()?.replace("+00:00", "Z");
        let incident = !matches!(status, Status::Failed);
        let mut event = self.event(status, &command, &timestamp);
        event["repro"] = self.repro(&command).unwrap_or_else(|error| {
            json!({
                "schema": "molt.guard-repro-error.v1", "prefix": PREFIX,
                "error_type": "OSError", "error": bound(&error.to_string(), 1000),
            })
        });
        if incident {
            event["stdout_tail"] = json!(tail(&self.outcome.stdout));
            event["stderr_tail"] = json!(tail(&self.outcome.stderr));
        }
        let mut line = serde_json::to_vec(&event)?;
        line.push(b'\n');
        fs::create_dir_all(&dir)?;
        append_profile(&dir.join(PROFILE_FILE), &line, self.environment)?;
        if !incident {
            return Ok(None);
        }
        let stamp: String = timestamp
            .chars()
            .filter(char::is_ascii_alphanumeric)
            .collect();
        let token = random_token()?;
        let path = dir.join("incidents").join(format!(
            "{stamp}-{}-{}.json",
            std::process::id(),
            &token[..12]
        ));
        fs::create_dir_all(path.parent().expect("incident directory"))?;
        write_bytes_atomically(&path, &line)?;
        Ok(Some(path))
    }

    fn event(&self, status: Status, command: &[String], timestamp: &str) -> Value {
        let outcome = self.outcome;
        let bounds = self.memory.admitted_budget();
        let pid = outcome.child_identity.map(|child| child.pid);
        let violation = match outcome.stop {
            NativeStop::ProcessRss { pid, observed, .. } => {
                rss(Some(pid), observed, &command[0], "process")
            }
            NativeStop::TreeRss { observed, .. } => {
                rss(pid, observed, "process tree aggregate", "process_tree")
            }
            NativeStop::RepoRss { observed, .. } => rss(
                pid,
                observed,
                "repo process groups",
                "diff_global_process_groups",
            ),
            _ => Value::Null,
        };
        let child_status = outcome
            .child_status
            .and_then(|exit| exit.code().or_else(|| exit.signal().map(|signal| -signal)));
        let infrastructure = match &outcome.stop {
            NativeStop::Infrastructure(error) => Some(error),
            _ => outcome.cleanup_failure.as_ref(),
        };
        let github = [
            "GITHUB_WORKFLOW",
            "GITHUB_JOB",
            "GITHUB_RUN_ID",
            "GITHUB_RUN_ATTEMPT",
            "GITHUB_SHA",
            "GITHUB_REF",
        ]
        .into_iter()
        .filter_map(|key| {
            let value = text(self.environment, key);
            (!value.is_empty()).then_some((key, value))
        })
        .collect::<BTreeMap<_, _>>();
        let mut event = json!({
            "schema_version": "1.0", "event": EVENT, "recorded_at": timestamp, "prefix": PREFIX,
            "session_id": text(self.environment, "MOLT_SESSION_ID"), "cwd": self.request.cwd,
            "command": command, "returncode": outcome.return_code(), "child_returncode": child_status,
            "infrastructure_failure": infrastructure.map(|error| json!({"phase":"temporary_artifact_custody", "details":[error.to_string()]})),
            "status": status.name(), "elapsed_s": outcome.elapsed.as_secs_f64(),
            "child_elapsed_s": Value::Null, "cleanup_elapsed_s": Value::Null, "sampling_telemetry": Value::Null,
            "memory_guard": {
                "enabled": true, "max_process_rss_gb": gib(bounds.limits.process), "max_total_rss_gb": gib(bounds.limits.tree),
                "max_global_rss_gb": gib(bounds.limits.global), "child_rlimit_gb": self.child_cap.map(gib),
                "poll_interval": self.memory.poll_interval.as_secs_f64(), "dynamic_process_rss": bounds.dynamic_process,
                "dynamic_total_rss": bounds.dynamic_tree, "dynamic_global_rss": bounds.dynamic_global,
                "dynamic_child_rlimit": bounds.dynamic_child, "interactive_budget": bounds.interactive,
            },
            "memory_guard_enabled": true, "timed_out": matches!(status, Status::Timeout),
            "cancelled": false, "descendants_closed": outcome.descendants_closed, "violation": violation,
            "peak": rss(outcome.peak_pid, outcome.peak_process_rss, &command[0], "process"),
            "peak_total": rss(pid, outcome.peak_tree_rss, "process tree aggregate", "process_tree"),
            "peak_job_commit_bytes": Value::Null, "worker_peaks": Value::Null, "windows_job_cleanup": Value::Null,
            "temporary_artifacts": outcome.scratch.as_ref().map(|scratch| {
                let mut retained = json!(scratch);
                retained["closure"] = json!({
                    "schema": "molt.guard-scratch-closure.v1",
                    "authority": "posix-sampled-process-group",
                    "closed": outcome.descendants_closed,
                    "cleanup_orphans_enabled": true,
                    "direct_child_reaped": outcome.child_status.is_some(),
                    "guard_interrupted": matches!(status, Status::OperatorSignal(_)),
                    "root_pgid": pid,
                    "root_process_group_closed": outcome.descendants_closed,
                    "final_observation_scope": if outcome.descendants_closed { Some("root-group") } else { None },
                    "final_sample_process_count": outcome.descendants_closed.then_some(0),
                });
                retained
            }),
            "orphaned_process_groups": outcome.orphans,
            "child_process": outcome.child_identity.map(|child| child_process(child, command)),
            "owned_process_identities": outcome.child_identity.iter().map(|child| json!({"pid": child.pid, "started_at_ns": child.started_at_ns})).collect::<Vec<_>>(),
            "termination_reports": [], "cargo_incremental_quarantine": Value::Null,
            "limit_at_violation": outcome.trip_limits.map(|limits| json!({
                "max_process_rss_gb": gib(limits.process), "max_total_rss_gb": gib(limits.tree), "max_global_rss_gb": gib(limits.global),
                "dynamic_process_rss": bounds.dynamic_process, "dynamic_total_rss": bounds.dynamic_tree,
                "dynamic_global_rss": bounds.dynamic_global, "adaptive_budget": Value::Null,
            })),
            "exit_signal": if let Status::SignalExit { signal, shell_status } = status { signal_value(signal, shell_status) } else { Value::Null },
            "guard_signal": if let Status::OperatorSignal(signal) = status { signal_value(signal, true) } else { Value::Null },
            "child_cpu_seconds": outcome.child_status.map(|_| outcome.child_cpu.as_secs_f64()),
        });
        if !github.is_empty() {
            event["github"] = json!(github);
        }
        event
    }

    fn repro(&self, command: &[String]) -> io::Result<Value> {
        let rows = process_table::process_census()?;
        let pid = std::process::id();
        // SAFETY: all three calls return scalar identities for this process.
        let (ppid, pgid, sid) =
            unsafe { (libc::getppid() as u32, libc::getpgrp(), libc::getsid(0)) };
        let parent_lineage = lineage(&rows, pid);
        let mut scope = parent_lineage
            .iter()
            .map(|row| row.group)
            .collect::<BTreeSet<_>>();
        if let Some(child) = self.outcome.child_identity {
            scope.extend(lineage(&rows, child.pid).iter().map(|row| row.group));
        }
        let host = host_control_plane(&rows, &scope, pgid as u32)?;
        let mut parent = rows.get(&ppid).map_or_else(
            || json!({"pid": ppid, "sample_missing": true}),
            |row| {
                process_sample(row).unwrap_or_else(|_| json!({"pid": ppid, "sample_missing": true}))
            },
        );
        if parent.get("pgid").is_none() {
            // SAFETY: read-only query for a process whose identity was not visible.
            parent["pgid"] = json!(unsafe { libc::getpgid(ppid as libc::pid_t) });
        }
        let environment = safe_environment(self.environment.iter());
        let baseline = safe_environment(&std::env::vars_os().collect::<Environment>());
        let limits = self
            .outcome
            .trip_limits
            .unwrap_or_else(|| self.memory.admitted_budget().limits);
        let mut result = json!({
            "command": command, "cwd": self.request.cwd, "prefix": PREFIX,
            "env": environment, "env_delta": environment_delta(&baseline, &environment),
            "guard_process": {"pid": pid, "ppid": ppid, "pgid": pgid, "sid": sid,
                "argv": std::env::args_os().map(|arg| bound(&arg.to_string_lossy(), 512)).collect::<Vec<_>>()},
            "host": {"platform": "darwin", "machine": if cfg!(target_arch = "aarch64") {"arm64"} else {"x86_64"},
                "platform_detail": std::env::consts::OS, "python_executable": Value::Null, "python_version": Value::Null},
            "limits": repro_limits(limits, self.child_cap, self.request.timeout, self.memory.poll_interval),
            "parent_lineage": parent_lineage.into_iter().map(process_sample).collect::<io::Result<Vec<_>>>()?,
            "parent_process": parent,
            "pytest": {"current_test": text(self.environment, "PYTEST_CURRENT_TEST"), "xdist_worker": text(self.environment, "PYTEST_XDIST_WORKER")},
        });
        if let Some(host) = host {
            result["host_control_plane"] = host;
        }
        Ok(result)
    }
}

fn append_profile(path: &Path, line: &[u8], environment: &Environment) -> io::Result<()> {
    let mb = text(environment, "MOLT_GUARD_PROFILE_MAX_MB")
        .trim()
        .parse::<f64>()
        .ok()
        .filter(|size| size.is_finite())
        .unwrap_or(DEFAULT_PROFILE_MB);
    let max = (mb > 0.0).then(|| ((mb * 1024.0 * 1024.0) as u64).max(1024));
    if let Ok(current) = fs::symlink_metadata(path) {
        if !current.is_file() {
            return Err(io::Error::other(
                "guard profile destination is not a regular file",
            ));
        }
        if max.is_some_and(|max| current.len().saturating_add(line.len() as u64) > max) {
            // A concurrent profile writer may have rotated this stream.
            // As in the existing writer, append to its current generation.
            let _ = fs::rename(path, path.with_file_name("commands.jsonl.1"));
        }
    }
    let mut stream = OpenOptions::new()
        .create(true)
        .append(true)
        .mode(0o600)
        .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK)
        .open(path)?;
    if !stream.metadata()?.is_file() {
        return Err(io::Error::other(
            "guard profile descriptor is not a regular file",
        ));
    }
    stream.write_all(line)
}

fn safe_environment<'a>(
    entries: impl IntoIterator<Item = (&'a OsString, &'a OsString)>,
) -> ReproEnvironment {
    let policy = repro_environment();
    entries
        .into_iter()
        .filter_map(|(name, value)| {
            let name = name.to_str()?;
            let upper = name.to_ascii_uppercase();
            let allowed = !policy
                .secret_tokens
                .iter()
                .any(|token| upper.contains(token))
                && (policy.keys.iter().any(|key| key == name)
                    || policy
                        .prefixes
                        .iter()
                        .any(|prefix| name.starts_with(prefix)));
            allowed.then(|| (name.into(), bound(&value.to_string_lossy(), 512)))
        })
        .collect()
}

fn environment_delta(previous: &ReproEnvironment, current: &ReproEnvironment) -> Value {
    let mut added = BTreeMap::new();
    let mut changed = BTreeMap::new();
    for (key, value) in current {
        match previous.get(key) {
            None => {
                added.insert(key, value);
            }
            Some(prior) if prior != value => {
                changed.insert(key, json!({"from": prior, "to": value}));
            }
            Some(_) => {}
        }
    }
    let removed = previous
        .keys()
        .filter(|key| !current.contains_key(*key))
        .collect::<Vec<_>>();
    json!({"baseline": "guard_parent_environment", "added": added, "changed": changed, "removed": removed})
}

fn lineage(rows: &BTreeMap<u32, ProcessRow>, pid: u32) -> Vec<&ProcessRow> {
    let mut result = Vec::new();
    let mut cursor = pid;
    while result.len() < 8 {
        let Some(row) = rows.get(&cursor) else {
            break;
        };
        if result
            .iter()
            .any(|ancestor: &&ProcessRow| ancestor.pid == cursor)
        {
            break;
        }
        result.push(row);
        let Some(parent) = row.parent else {
            break;
        };
        cursor = parent;
    }
    result
}

fn host_control_plane(
    rows: &BTreeMap<u32, ProcessRow>,
    scope: &BTreeSet<u32>,
    guard_group: u32,
) -> io::Result<Option<Value>> {
    let mut host = BTreeSet::new();
    let mut protected = BTreeSet::from([guard_group]);
    for row in rows
        .values()
        .filter(|row| scope.contains(&row.group) && row.identity.is_some() && !row.exited)
    {
        match observed_host_control_plane(row)? {
            Some(true) => {
                host.insert(row.group);
                protected.insert(row.group);
            }
            None => {
                protected.insert(row.group);
            }
            Some(false) => {}
        }
    }
    let mut samples = rows
        .values()
        .filter(|row| host.contains(&row.group) && row.identity.is_some() && !row.exited);
    let included = samples
        .by_ref()
        .take(32)
        .map(process_sample)
        .collect::<io::Result<Vec<_>>>()?;
    let mut payload = json!({"scope_pgids": scope, "protected_pgids": protected, "host_pgids": host, "samples": included});
    let truncated = samples.count();
    if truncated != 0 {
        payload["truncated_samples"] = json!(truncated);
    }
    Ok((!protected.is_empty() || !host.is_empty()).then_some(payload))
}

fn process_sample(row: &ProcessRow) -> io::Result<Value> {
    let command = row.arguments()?.map_or_else(
        || row.command.to_string_lossy().into_owned(),
        |args| {
            args.iter()
                .map(|part| part.to_string_lossy())
                .collect::<Vec<_>>()
                .join(" ")
        },
    );
    let started = row.identity.map(|identity| identity.started_at_ns);
    let elapsed = started
        .and_then(|ns| (UNIX_EPOCH + Duration::from_nanos(ns)).elapsed().ok())
        .map(|time| time.as_secs_f64());
    Ok(
        json!({"pid": row.pid, "ppid": row.parent, "pgid": row.group,
        "rss_kb": row.resident_bytes()?.map(|bytes| bytes / 1024), "elapsed_sec": elapsed,
        "started_at_ns": started, "command": bound(&command, 512)}),
    )
}

fn child_process(child: ProcessIdentity, command: &[String]) -> Value {
    let timestamp = utc_timestamp_at(UNIX_EPOCH + Duration::from_nanos(child.started_at_ns))
        .ok()
        .map(|time| time.replace("+00:00", "Z"));
    json!({"command": command, "pgid": child.pid, "pid": child.pid, "sid": child.pid, "started_at": timestamp, "started_at_ns": child.started_at_ns})
}

fn signal_value(signal: i32, shell_status: bool) -> Value {
    let name = match signal {
        libc::SIGHUP => "SIGHUP",
        libc::SIGINT => "SIGINT",
        libc::SIGQUIT => "SIGQUIT",
        libc::SIGILL => "SIGILL",
        libc::SIGTRAP => "SIGTRAP",
        libc::SIGABRT => "SIGABRT",
        libc::SIGBUS => "SIGBUS",
        libc::SIGFPE => "SIGFPE",
        libc::SIGKILL => "SIGKILL",
        libc::SIGSEGV => "SIGSEGV",
        libc::SIGPIPE => "SIGPIPE",
        libc::SIGTERM => "SIGTERM",
        libc::SIGSYS => "SIGSYS",
        libc::SIGALRM => "SIGALRM",
        libc::SIGURG => "SIGURG",
        libc::SIGSTOP => "SIGSTOP",
        libc::SIGTSTP => "SIGTSTP",
        libc::SIGCONT => "SIGCONT",
        libc::SIGCHLD => "SIGCHLD",
        libc::SIGTTIN => "SIGTTIN",
        libc::SIGTTOU => "SIGTTOU",
        libc::SIGIO => "SIGIO",
        libc::SIGXCPU => "SIGXCPU",
        libc::SIGXFSZ => "SIGXFSZ",
        libc::SIGVTALRM => "SIGVTALRM",
        libc::SIGPROF => "SIGPROF",
        libc::SIGWINCH => "SIGWINCH",
        libc::SIGINFO => "SIGINFO",
        libc::SIGUSR1 => "SIGUSR1",
        libc::SIGUSR2 => "SIGUSR2",
        _ => {
            return json!({"signal": signal, "name": Value::Null, "conventional_shell_status": shell_status});
        }
    };
    json!({"signal": signal, "name": name, "conventional_shell_status": shell_status})
}

fn repro_limits(
    limits: RssLimits,
    child: Option<u64>,
    timeout: Option<Duration>,
    poll: Duration,
) -> Value {
    json!({
        "max_process_rss_kb": limits.process / 1024, "max_process_rss_gb": gib(limits.process),
        "max_total_rss_kb": limits.tree / 1024, "max_total_rss_gb": gib(limits.tree),
        "max_global_rss_kb": limits.global / 1024, "max_global_rss_gb": gib(limits.global),
        "child_rlimit_kb": child.map(|bytes| bytes / 1024), "child_rlimit_gb": child.map(gib),
        "timeout_s": timeout.map(|duration| duration.as_secs_f64()), "poll_interval_s": poll.as_secs_f64(),
    })
}

fn rss(pid: Option<u32>, bytes: u64, command: &str, scope: &str) -> Value {
    if bytes == 0 {
        return Value::Null;
    }
    json!({"pid": pid, "rss_kb": bytes / 1024, "rss_gb": gib(bytes), "command": command, "scope": scope})
}

fn gib(bytes: u64) -> f64 {
    bytes as f64 / GIB_BYTES as f64
}

fn tail(bytes: &[u8]) -> String {
    String::from_utf8_lossy(&bytes[bytes.len().saturating_sub(8192)..]).into_owned()
}

fn bound(value: &str, max: usize) -> String {
    value.char_indices().nth(max).map_or_else(
        || value.to_owned(),
        |(end, _)| format!("{}...<truncated>", &value[..end]),
    )
}
