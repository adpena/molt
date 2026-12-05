//! Admission and launch of an ordinary native run from the compiler's record.

use std::collections::BTreeMap;
use std::ffi::{OsStr, OsString};
use std::io::{self, Write};
use std::os::fd::AsRawFd;
use std::os::unix::ffi::{OsStrExt, OsStringExt};
use std::os::unix::net::UnixStream;
use std::os::unix::process::ExitStatusExt;
use std::path::{Path, PathBuf};
use std::process::{Child, Command};
use std::time::{Duration, Instant};

use crate::native_guard::{
    self, GuardArtifactScope, NativeGuestOutcome, NativeGuestRequest, NativeStop, RepoCommandScope,
    RepoMemoryScope, SignalCapture,
};
use molt_build_record::native_run::{
    NativePolicyProjection, NativePresentation, NativeRunHit, NativeRunPlan,
};
use serde::Deserialize;

use crate::launch::{HANDOFF_VARIABLE, control_socket};
use crate::native_custody::{CheckoutUse, spawn_published_products};
use crate::record::Hit;

const COLD_CHANNEL: &str = "MOLT_NATIVE_RUN_CHANNEL";
const MAX_COLD_REQUEST: u32 = 1024 * 1024;

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct ColdRequest {
    consumer: PathBuf,
    selected: NativeRunHit,
    environment: BTreeMap<String, String>,
    build_elapsed_ns: u64,
}

pub(crate) fn cold(
    mut compiler: Command,
    handoff: Option<&str>,
    argv: &[OsString],
    environment: &[(OsString, OsString)],
) -> io::Result<i32> {
    let signals = SignalCapture::install()?;
    let (mut reader, writer) = UnixStream::pair()?;
    compiler.env(COLD_CHANNEL, writer.as_raw_fd().to_string());
    compiler.env_remove(HANDOFF_VARIABLE);
    if let Some(handoff) = handoff {
        compiler.env(HANDOFF_VARIABLE, handoff);
    }
    control_socket::inherit_endpoint(&mut compiler, &writer);
    let mut child = compiler.spawn()?;
    drop(writer);
    let mut forwarded = None;
    let received = control_socket::read_frame(
        &mut reader,
        &mut child,
        MAX_COLD_REQUEST,
        "native run resolver did not request a native launch",
        "invalid native run resolver request",
        |child| relay_operator_signal(child, &signals, &mut forwarded),
    );
    let reply = match received {
        Ok(bytes) => serde_json::from_slice::<ColdRequest>(&bytes)
            .map_err(io::Error::other)
            .and_then(|request| launch_cold(request, argv, environment, &signals)),
        Err(error) if error.kind() == io::ErrorKind::UnexpectedEof => {
            drop(reader);
            return wait_resolver(child, &signals, &mut forwarded);
        }
        Err(error) => Err(error),
    };
    let response = match reply {
        Ok(reply) => reply,
        Err(error) => serde_json::json!({"error": error.to_string()}),
    };
    let sent = reader
        .set_nonblocking(false)
        .and_then(|()| writeln!(reader, "{response}"));
    drop(reader);
    let status = wait_resolver(child, &signals, &mut forwarded);
    if signals.observed().is_some() {
        status
    } else {
        sent.and(status)
    }
}

fn relay_operator_signal(
    child: &mut Child,
    signals: &SignalCapture,
    forwarded: &mut Option<i32>,
) -> io::Result<()> {
    if let Some(signal) = signals.observed()
        && forwarded.is_none()
        && child.try_wait()?.is_none()
    {
        *forwarded = Some(signal);
        // SAFETY: the parent owns this child and has not reaped it, so the
        // kernel cannot reuse the PID before this call.
        if unsafe { libc::kill(child.id() as libc::pid_t, signal) } != 0 {
            let error = io::Error::last_os_error();
            if error.raw_os_error() != Some(libc::ESRCH) {
                return Err(error);
            }
        }
    }
    Ok(())
}

fn wait_resolver(
    mut child: Child,
    signals: &SignalCapture,
    forwarded: &mut Option<i32>,
) -> io::Result<i32> {
    loop {
        relay_operator_signal(&mut child, signals, forwarded)?;
        if let Some(status) = child.try_wait()? {
            return Ok(exit_code(status));
        }
        std::thread::sleep(Duration::from_millis(10));
    }
}

fn launch_cold(
    request: ColdRequest,
    argv: &[OsString],
    caller: &[(OsString, OsString)],
    signals: &SignalCapture,
) -> io::Result<serde_json::Value> {
    let guest: BTreeMap<OsString, OsString> = request
        .environment
        .into_iter()
        .map(|(key, value)| (key.into(), value.into()))
        .collect();
    if !supports_native_guard(&guest)
        || verify_scratch_admission(&request.selected.plan, &guest).is_err()
    {
        return Ok(serde_json::json!({"unsupported": true}));
    }
    let ready = reusable_plan(&request.selected.plan, caller, &guest);
    let code = selected_with_signals(
        request.selected,
        &request.consumer,
        argv,
        guest,
        Duration::from_nanos(request.build_elapsed_ns),
        signals,
        false,
    )?;
    Ok(serde_json::json!({"code": code, "plan": ready}))
}

fn supports_native_guard(environment: &BTreeMap<OsString, OsString>) -> bool {
    if environment
        .get(OsStr::new("MOLT_PROCESS_SENTINEL_REPORT_ONLY"))
        .and_then(|value| value.to_str())
        .is_some_and(|value| {
            matches!(
                value.trim().to_ascii_lowercase().as_str(),
                "1" | "true" | "yes" | "on"
            )
        })
    {
        return false;
    }
    [
        "MOLT_BACKEND_DAEMON_SUITE_LEASE",
        "MOLT_CLI_PROFILE",
        "MOLT_GUARD_PROFILE_LOG",
        "MOLT_GUARD_PROFILE",
        "MOLT_PYTEST_CURRENT_TEST_FILE",
    ]
    .into_iter()
    .all(|name| {
        environment
            .get(OsStr::new(name))
            .is_none_or(|value| value.is_empty())
    })
}

fn reusable_plan(
    plan: &NativeRunPlan,
    caller: &[(OsString, OsString)],
    guest: &BTreeMap<OsString, OsString>,
) -> Option<NativeRunPlan> {
    if enclosing_guard(guest) {
        return None;
    }
    let mut plan = plan.clone();
    let caller_path = caller
        .iter()
        .find(|(name, _)| name == "PYTHONPATH")
        .map(|(_, value)| value.as_bytes())
        .filter(|path| !path.is_empty());
    let path = guest.get(OsStr::new("PYTHONPATH"))?.as_bytes();
    let paths = match caller_path {
        Some(prefix) => path.strip_prefix(prefix)?.strip_prefix(b":")?,
        None => path,
    };
    plan.python_paths = std::env::split_paths(&OsString::from_vec(paths.to_vec())).collect();
    if plan.python_paths.iter().any(|path| !path.is_absolute()) {
        return None;
    }
    let field = |name| guest.get(OsStr::new(name))?.to_str().map(str::to_owned);
    plan.runtime_policy = NativePolicyProjection {
        grants: field("MOLT_CAPABILITIES")?,
        tier: field("MOLT_CAPABILITY_TIER")?,
        digest: field("MOLT_CAPABILITY_POLICY_DIGEST")?,
    };
    if apply_environment(&plan, caller).ok().as_ref() == Some(guest) {
        Some(plan)
    } else {
        None
    }
}

fn enclosing_guard(environment: &BTreeMap<OsString, OsString>) -> bool {
    ["MOLT_MEMORY_GUARD_ACTIVE", "MOLT_GUARD_SCRATCH_ROOT"]
        .into_iter()
        .any(|name| {
            environment
                .get(OsStr::new(name))
                .is_some_and(|value| !value.is_empty())
        })
}

fn exit_code(status: std::process::ExitStatus) -> i32 {
    status
        .code()
        .or_else(|| status.signal().map(|signal| 128 + signal))
        .unwrap_or(1)
}

pub(crate) fn ready(
    hit: Hit,
    argv: &[OsString],
    environment: &[(OsString, OsString)],
    started: Instant,
) -> io::Result<i32> {
    let selected = hit
        .native_run
        .ok_or_else(|| io::Error::other("the build record has no native-run launch facts"))?;
    if selected.plan.build_certificate.is_none() {
        return Err(io::Error::other(
            "the native-run record has no admitted compiler input certificate",
        ));
    }
    let environment = apply_environment(&selected.plan, environment)?;
    if !supports_native_guard(&environment) || enclosing_guard(&environment) {
        return Err(io::Error::other(
            "the current invocation has an enclosing guard or specialized guard policy",
        ));
    }
    verify_scratch_admission(&selected.plan, &environment)?;
    let signals = SignalCapture::install()?;
    let code = selected_with_signals(
        *selected,
        &hit.consumer,
        argv,
        environment,
        started.elapsed(),
        &signals,
        true,
    )?;
    if let Some(stamp) = hit.use_stamp {
        crate::launch::touch_use_stamp(&stamp);
    }
    Ok(code)
}

fn selected_with_signals(
    selected: NativeRunHit,
    consumer: &Path,
    argv: &[OsString],
    environment: BTreeMap<OsString, OsString>,
    admission: Duration,
    signals: &SignalCapture,
    record_hit: bool,
) -> io::Result<i32> {
    if let Some(signal) = signals.observed() {
        return Ok(128 + signal);
    }
    let result = run_selected(
        selected,
        consumer,
        argv,
        environment,
        admission,
        signals,
        record_hit,
    );
    match (result, signals.observed()) {
        (Err(_), Some(signal)) => Ok(128 + signal),
        (result, _) => result,
    }
}

fn run_selected(
    selected: NativeRunHit,
    consumer: &Path,
    argv: &[OsString],
    environment: BTreeMap<OsString, OsString>,
    admission: Duration,
    signals: &SignalCapture,
    record_hit: bool,
) -> io::Result<i32> {
    let NativeRunHit { plan, products } = selected;
    if !products
        .iter()
        .any(|(product, token)| product == consumer && token.mode & 0o111 != 0)
    {
        return Err(io::Error::other(
            "the recorded native guest is not executable",
        ));
    }
    let arguments = argv.get(plan.guest_arguments_from..).ok_or_else(|| {
        io::Error::other("the native-run argument boundary is outside the invocation")
    })?;
    let use_plan = CheckoutUse::hold(&plan.checkout_use, signals)?;
    let show_command = plan.presentation.verbose && !plan.presentation.json;
    let label = show_command.then(|| {
        std::iter::once(consumer.as_os_str())
            .chain(arguments.iter().map(OsString::as_os_str))
            .map(shell_label)
            .collect::<Vec<_>>()
            .join(" ")
    });
    let outcome = native_guard::supervise_with_signals(
        NativeGuestRequest {
            executable: consumer.to_path_buf(),
            arguments: arguments.to_vec(),
            cwd: plan.cwd,
            repo_memory: repo_scope(plan.repo_scope, &environment),
            environment,
            capture: plan.presentation.json,
            timeout: None,
            guard_state_root: plan.guard_state_root,
            admitted_scratch_root: plan.scratch_root,
            artifact_scope: GuardArtifactScope {
                checkout: plan.compiler_root,
                paths: plan.artifact_paths,
            },
        },
        |command| {
            spawn_published_products(command, &products, signals, || {
                if let Some(label) = label {
                    if record_hit {
                        eprintln!("Build record: hit");
                    }
                    eprintln!("Running: {label}");
                }
            })
        },
        signals,
    )?;
    // Once the guest started, every result is terminal. A late use-stamp
    // failure is visible here, and cannot trigger a second launch.
    if let Err(error) = use_plan.verify_and_stamp() {
        eprintln!("molt: native run checkout-state completion: {error}");
    }
    Ok(render(outcome, &plan.presentation, admission))
}

fn apply_environment(
    plan: &NativeRunPlan,
    environment: &[(OsString, OsString)],
) -> io::Result<BTreeMap<OsString, OsString>> {
    let mut output: BTreeMap<_, _> = environment.iter().cloned().collect();
    let old = output
        .get(OsStr::new("PYTHONPATH"))
        .filter(|path| !path.is_empty());
    let paths = old
        .into_iter()
        .map(OsString::as_os_str)
        .chain(plan.python_paths.iter().map(|path| path.as_os_str()));
    let paths =
        std::env::join_paths(paths.flat_map(std::env::split_paths)).map_err(io::Error::other)?;
    output.insert("PYTHONPATH".into(), paths);
    output
        .entry("PYTHONHASHSEED".into())
        .or_insert_with(|| "0".into());
    output
        .entry("MOLT_SOURCE_ROOT".into())
        .or_insert_with(|| plan.compiler_root.as_os_str().into());
    let policy = &plan.runtime_policy;
    if !policy.digest.strip_prefix("sha256:").is_some_and(|digest| {
        digest.len() == 64 && digest.bytes().all(|byte| byte.is_ascii_hexdigit())
    }) {
        return Err(io::Error::other(
            "invalid recorded runtime capability policy digest",
        ));
    }
    output.insert("MOLT_CAPABILITIES".into(), policy.grants.as_str().into());
    output.insert("MOLT_CAPABILITY_TIER".into(), policy.tier.as_str().into());
    output.insert(
        "MOLT_CAPABILITY_POLICY_DIGEST".into(),
        policy.digest.as_str().into(),
    );
    output.remove(OsStr::new(crate::launch::HANDOFF_VARIABLE));
    output.remove(OsStr::new(COLD_CHANNEL));
    output.remove(OsStr::new(crate::launch::PUBLICATION_VARIABLE));
    Ok(output)
}

fn verify_scratch_admission(
    plan: &NativeRunPlan,
    environment: &BTreeMap<OsString, OsString>,
) -> io::Result<()> {
    if ![
        &plan.cwd,
        &plan.compiler_root,
        &plan.guard_state_root,
        &plan.scratch_root,
    ]
    .into_iter()
    .all(|path| path.is_absolute())
    {
        return Err(io::Error::other(
            "native run has an unanchored custody path",
        ));
    }
    let raw = environment
        .get(OsStr::new("MOLT_SCRATCH_BUDGET_GB"))
        .and_then(|value| value.to_str())
        .map(str::trim)
        .filter(|value| !value.is_empty());
    let floor = match raw {
        Some(value) => {
            let gib: f64 = value.parse().map_err(io::Error::other)?;
            let bytes = (gib * 1024.0 * 1024.0 * 1024.0).ceil();
            if !bytes.is_finite() || !(0.0..(1u64 << 63) as f64).contains(&bytes) {
                return Err(io::Error::other("native run scratch budget is invalid"));
            }
            bytes as u64
        }
        None => 4 * 1024 * 1024 * 1024,
    };
    let ancestor = plan
        .scratch_root
        .ancestors()
        .find(|path| path.is_dir())
        .ok_or_else(|| io::Error::other("native run scratch volume is unavailable"))?;
    crate::root::admit_capacity(ancestor, floor.max(plan.scratch_reserve_bytes))
}

fn repo_scope(
    declared: molt_build_record::native_run::GuardRepoSelection,
    environment: &BTreeMap<OsString, OsString>,
) -> RepoMemoryScope {
    let is_active = ["MOLT_CLI_REPO_SENTINEL_ACTIVE", "MOLT_REPO_SENTINEL_ACTIVE"]
        .into_iter()
        .filter_map(|name| environment.get(OsStr::new(name))?.to_str())
        .find_map(|raw| match raw.trim().to_ascii_lowercase().as_str() {
            "1" | "true" | "yes" | "on" => Some(true),
            "0" | "false" | "no" | "off" => Some(false),
            _ => None,
        })
        .unwrap_or(false);
    if is_active {
        return RepoMemoryScope::Delegated;
    }
    RepoMemoryScope::Local(RepoCommandScope {
        roots: declared.roots,
        entrypoints: declared.entrypoints,
        tool_products: declared.tool_products,
    })
}

fn render(
    outcome: NativeGuestOutcome,
    presentation: &NativePresentation,
    admission: Duration,
) -> i32 {
    let code = outcome.return_code();
    let error = match &outcome.stop {
        NativeStop::GuestExited | NativeStop::OperatorSignal(_) => None,
        NativeStop::ProcessRss {
            pid,
            observed,
            limit,
        } => Some(format!(
            "memory_guard: process {pid} used {observed} bytes, limit {limit}"
        )),
        NativeStop::TreeRss { observed, limit } => Some(format!(
            "memory_guard: guest process tree used {observed} bytes, limit {limit}"
        )),
        NativeStop::RepoRss { observed, limit } => Some(format!(
            "memory_guard: repo processes used {observed} bytes, limit {limit}"
        )),
        NativeStop::Timeout => Some("memory_guard: native command timed out".into()),
        NativeStop::Infrastructure(error) => Some(error.to_string()),
    };
    let mut errors: Vec<_> = error.into_iter().collect();
    if let Some(error) = outcome.cleanup_failure {
        errors.push(error.to_string());
    }
    if presentation.json {
        let mut data = serde_json::json!({"returncode": code});
        if presentation.timing {
            data["timing"] = serde_json::json!({
                "build_s": admission.as_secs_f64(), "run_s": outcome.elapsed.as_secs_f64(),
                "total_s": (admission + outcome.elapsed).as_secs_f64(),
            });
        }
        if !outcome.stdout.is_empty() {
            data["stdout"] = String::from_utf8_lossy(&outcome.stdout).as_ref().into();
        }
        let mut stderr = String::from_utf8_lossy(&outcome.stderr).into_owned();
        for diagnostic in errors.iter().chain(&outcome.retention_diagnostics) {
            if !stderr.is_empty() && !stderr.ends_with('\n') {
                stderr.push('\n');
            }
            stderr.push_str(diagnostic);
            stderr.push('\n');
        }
        if !stderr.is_empty() {
            data["stderr"] = stderr.into();
        }
        let result = serde_json::json!({
            "schema_version": "1.0", "command": "run", "status": if code == 0 { "ok" } else { "error" },
            "warnings": [], "errors": [], "data": data,
        });
        let _ = writeln!(io::stdout().lock(), "{result}");
    } else {
        for error in errors.into_iter().chain(outcome.retention_diagnostics) {
            eprintln!("molt: {error}");
        }
        if presentation.timing {
            eprintln!(
                "Timing (compiled):\n- build: {}\n- run: {}\n- total: {}",
                duration(admission),
                duration(outcome.elapsed),
                duration(admission + outcome.elapsed)
            );
        }
    }
    code
}

fn shell_label(value: &OsStr) -> String {
    let text = value.to_string_lossy();
    if !text.is_empty()
        && text
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || b"_@%+=:,./-".contains(&byte))
    {
        text.into_owned()
    } else {
        format!("'{}'", text.replace('\'', "'\"'\"'"))
    }
}

fn duration(time: Duration) -> String {
    let seconds = time.as_secs_f64();
    if seconds < 0.001 {
        format!("{:.0} µs", time.as_secs_f64() * 1_000_000.0)
    } else if seconds < 1.0 {
        format!("{:.1} ms", seconds * 1000.0)
    } else if seconds < 60.0 {
        format!("{seconds:.3} s")
    } else {
        format!("{:.2} min", seconds / 60.0)
    }
}
