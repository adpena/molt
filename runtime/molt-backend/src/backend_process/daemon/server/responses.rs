use super::super::{DaemonHealthResponse, DaemonJobResponse, DaemonResponse};

pub(crate) fn daemon_error_response(
    error: impl Into<String>,
    health: Option<DaemonHealthResponse>,
) -> DaemonResponse {
    DaemonResponse {
        ok: false,
        pong: false,
        held_link: false,
        jobs: Vec::new(),
        error: Some(error.into()),
        health,
        syntax_facts: None,
        owner_scans: None,
        program_revision: None,
        source_body_records: Vec::new(),
        source_body_write_errors: 0,
        link_prepare: None,
    }
}

pub(crate) fn daemon_ping_response(health: DaemonHealthResponse) -> DaemonResponse {
    DaemonResponse {
        ok: true,
        pong: true,
        held_link: true,
        jobs: Vec::new(),
        error: None,
        health: Some(health),
        syntax_facts: None,
        owner_scans: None,
        program_revision: None,
        source_body_records: Vec::new(),
        source_body_write_errors: 0,
        link_prepare: None,
    }
}

/// Acknowledges a retirement request; the health reports `retiring`.
pub(crate) fn daemon_retire_response(health: DaemonHealthResponse) -> DaemonResponse {
    DaemonResponse {
        ok: true,
        pong: false,
        held_link: false,
        jobs: Vec::new(),
        error: None,
        health: Some(health),
        syntax_facts: None,
        owner_scans: None,
        program_revision: None,
        source_body_records: Vec::new(),
        source_body_write_errors: 0,
        link_prepare: None,
    }
}

pub(crate) fn daemon_jobs_response(
    jobs: Vec<DaemonJobResponse>,
    health: Option<DaemonHealthResponse>,
) -> DaemonResponse {
    let all_ok = jobs.iter().all(|job| job.ok);
    DaemonResponse {
        ok: all_ok,
        pong: false,
        held_link: false,
        jobs,
        error: None,
        health,
        syntax_facts: None,
        owner_scans: None,
        program_revision: None,
        source_body_records: Vec::new(),
        source_body_write_errors: 0,
        link_prepare: None,
    }
}
