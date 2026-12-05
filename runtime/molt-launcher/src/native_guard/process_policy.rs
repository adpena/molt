use std::ffi::OsStr;
use std::io;
use std::sync::OnceLock;

use serde::Deserialize;

use molt_host_process::process_table::ProcessRow;

#[derive(Deserialize)]
struct Policy {
    control_plane: ControlPlane,
    repo_sentinel: RepoSentinel,
    repro_environment: ReproEnvironment,
}

#[derive(Deserialize)]
pub(super) struct ReproEnvironment {
    pub(super) keys: Vec<String>,
    pub(super) prefixes: Vec<String>,
    pub(super) secret_tokens: Vec<String>,
}

pub(super) fn repro_environment() -> &'static ReproEnvironment {
    &load().repro_environment
}

#[derive(Deserialize)]
pub(super) struct RepoSentinel {
    pub(super) artifact_roots: Vec<String>,
    pub(super) artifact_identities: Vec<String>,
    pub(super) inspection_tokens: Vec<String>,
    pub(super) process_before_products: Vec<String>,
    pub(super) process_after_products: Vec<String>,
    pub(super) entrypoints: Vec<String>,
}

pub(super) fn repo_sentinel() -> &'static RepoSentinel {
    &load().repo_sentinel
}

#[derive(Deserialize)]
struct ControlPlane {
    tokens: Vec<String>,
    executables: Vec<String>,
    argument_executables: Vec<String>,
    launchers: Vec<String>,
    lineage_executables: Vec<String>,
}

fn load() -> &'static Policy {
    static VALUE: OnceLock<Policy> = OnceLock::new();
    VALUE.get_or_init(|| {
        serde_json::from_str(include_str!(
            "../../../../src/molt/host_process_policy.json"
        ))
        .expect("invalid embedded host process policy")
    })
}

fn executable_name(value: &OsStr) -> String {
    value
        .to_string_lossy()
        .trim_end_matches(['/', '\\'])
        .rsplit(['/', '\\'])
        .next()
        .unwrap_or_default()
        .to_lowercase()
}

pub(super) fn is_protected(row: &ProcessRow) -> io::Result<bool> {
    // Unavailable arguments are protected from actuation without being
    // identified as a known host control-plane command in a report.
    Ok(observed_host_control_plane(row)?.unwrap_or(true))
}

pub(super) fn observed_host_control_plane(row: &ProcessRow) -> io::Result<Option<bool>> {
    let policy = &load().control_plane;
    let Some(argv) = row.arguments()? else {
        return Ok(None);
    };
    let Some(program) = argv.first() else {
        return Ok(None);
    };
    let executable = executable_name(program);
    if policy.executables.contains(&executable) {
        return Ok(Some(true));
    }
    let command: Vec<_> = argv
        .iter()
        .map(|argument| argument.to_string_lossy())
        .collect();
    let command = command.join(" ").to_lowercase();
    let normalized = command.replace('\\', "/");
    if policy.tokens.iter().any(|token| {
        let token = token.to_lowercase();
        command.contains(&token) || normalized.contains(&token.replace('\\', "/"))
    }) {
        return Ok(Some(true));
    }
    Ok(Some(
        policy.launchers.contains(&executable)
            && argv[1..].iter().any(|argument| {
                let executable = executable_name(argument);
                policy.executables.contains(&executable)
                    || policy.argument_executables.contains(&executable)
            }),
    ))
}

pub(super) fn has_protected_lineage_executable(row: &ProcessRow) -> io::Result<bool> {
    let Some(argv) = row.arguments()? else {
        return Ok(true);
    };
    let Some(program) = argv.first() else {
        return Ok(true);
    };
    let policy = &load().control_plane;
    let executable = executable_name(program);
    Ok(policy.launchers.contains(&executable) || policy.lineage_executables.contains(&executable))
}
