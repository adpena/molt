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

/// The response to a batch of jobs. A refused batch names every failed job
/// and its reason in `error`, so a reader that reports the envelope reports
/// the cause: an envelope never says `ok: false` without one.
pub(crate) fn daemon_jobs_response(
    jobs: Vec<DaemonJobResponse>,
    health: Option<DaemonHealthResponse>,
) -> DaemonResponse {
    let error = refused_jobs_reason(&jobs);
    DaemonResponse {
        ok: error.is_none(),
        pong: false,
        held_link: false,
        jobs,
        error,
        health,
        syntax_facts: None,
        owner_scans: None,
        program_revision: None,
        source_body_records: Vec::new(),
        source_body_write_errors: 0,
        link_prepare: None,
    }
}

/// `"<id>: <reason>"` for each failed job, joined by `"; "`, or `None` when
/// every job succeeded. A failed job always carries its reason: the two
/// constructors of a failed job (`daemon_job_error_response` and the cache
/// writer's refusal) set `message`.
fn refused_jobs_reason(jobs: &[DaemonJobResponse]) -> Option<String> {
    let reasons: Vec<String> = jobs
        .iter()
        .filter(|job| !job.ok)
        .map(|job| {
            let reason = job.message.as_deref().unwrap_or_else(|| {
                unreachable!(
                    "job {} failed without a reason; every failed job sets message",
                    job.id
                )
            });
            format!("{}: {reason}", job.id)
        })
        .collect();
    (!reasons.is_empty()).then(|| reasons.join("; "))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::backend_process::job_response::daemon_job_error_response;

    fn succeeded(id: &str) -> DaemonJobResponse {
        DaemonJobResponse {
            message: None,
            ok: true,
            output_written: true,
            ..daemon_job_error_response(id.to_owned(), "unused")
        }
    }

    /// A refused batch names each failed job and its reason in the envelope,
    /// which is all a reader of the envelope sees (the defect: a failed
    /// backend compile reached the user as "refused the wave: None").
    #[test]
    fn a_refused_batch_carries_every_failed_jobs_reason() {
        let response = daemon_jobs_response(
            vec![
                succeeded("job0"),
                daemon_job_error_response("job1".to_owned(), "backend compile panicked: x"),
                daemon_job_error_response("job2".to_owned(), "failed to write cached output: y"),
            ],
            None,
        );
        assert!(!response.ok);
        assert_eq!(
            response.error.as_deref(),
            Some("job1: backend compile panicked: x; job2: failed to write cached output: y")
        );
    }

    #[test]
    fn an_accepted_batch_has_no_error() {
        let response = daemon_jobs_response(vec![succeeded("job0")], None);
        assert!(response.ok);
        assert_eq!(response.error, None);
        let empty = daemon_jobs_response(Vec::new(), None);
        assert!(empty.ok && empty.error.is_none());
    }
}
