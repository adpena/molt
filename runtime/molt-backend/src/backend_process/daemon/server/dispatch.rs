use super::super::super::config::BACKEND_DAEMON_PROTOCOL_VERSION;
use super::super::compile::{compile_contained_job, prepare_daemon_link};
use super::super::{DaemonRequest, DaemonResponse};
use super::context::{DaemonState, RequestActivity, RetireCause};
use super::responses::{
    daemon_error_response, daemon_jobs_response, daemon_ping_response, daemon_retire_response,
};
use crate::backend_process::prepared_link::PreparedLinkSession;

/// Answers one request and says whether it was work, which alone keeps the
/// daemon from retiring idle.
pub(crate) fn handle_daemon_request_bytes(
    raw_bytes: &[u8],
    state: &DaemonState,
    owners: &mut crate::backend_process::owner_scans::OwnerSession,
    prepared: &mut PreparedLinkSession,
) -> (DaemonResponse, RequestActivity) {
    if raw_bytes.iter().all(|byte| byte.is_ascii_whitespace()) {
        return (
            daemon_error_response("empty request", None),
            RequestActivity::Probe,
        );
    }

    let req = match DaemonRequest::from_json_bytes(&state.resources.environment, raw_bytes) {
        Ok(req) => req,
        Err(err) => {
            return (
                daemon_error_response(format!("invalid request JSON: {err}"), None),
                RequestActivity::Probe,
            );
        }
    };

    // Health and retirement answer every protocol version (I6): a client of
    // another compiler generation must be able to see and retire this daemon.
    // The health it reads carries this daemon's protocol version.
    if req.ping.unwrap_or(false) {
        return (daemon_ping_response(state.health()), RequestActivity::Probe);
    }

    if req.retire.unwrap_or(false) {
        state.retire(RetireCause::Requested);
        return (
            daemon_retire_response(state.health()),
            RequestActivity::Probe,
        );
    }

    let include_health = req.include_health.unwrap_or(false);
    let version = req.version.unwrap_or(0);
    if version != BACKEND_DAEMON_PROTOCOL_VERSION {
        return (
            daemon_error_response(
                format!(
                    "unsupported protocol version {version}; expected {BACKEND_DAEMON_PROTOCOL_VERSION}"
                ),
                include_health.then(|| state.health()),
            ),
            RequestActivity::Probe,
        );
    }
    handle_versioned_request(req, state, owners, prepared)
}

/// Serves syntax facts or compile jobs. Only a request the daemon admits is
/// work; a malformed one keeps nobody's daemon alive.
fn handle_versioned_request(
    req: DaemonRequest,
    state: &DaemonState,
    owners: &mut crate::backend_process::owner_scans::OwnerSession,
    prepared: &mut PreparedLinkSession,
) -> (DaemonResponse, RequestActivity) {
    let include_health = req.include_health.unwrap_or(false);
    let refuse = |message: String| {
        (
            daemon_error_response(message, include_health.then(|| state.health())),
            RequestActivity::Probe,
        )
    };

    if req.image.is_some() {
        let _slot = state.compile_slot();
        return match state.images.observe(owners, &req) {
            Ok(report) => {
                let mut response =
                    daemon_jobs_response(Vec::new(), include_health.then(|| state.health()));
                response.image = Some(report);
                (response, RequestActivity::Work)
            }
            Err(error) => refuse(error),
        };
    }
    if let Some(request) = &req.link_release {
        if req.jobs.is_some()
            || req.link_prepare.is_some()
            || req.program_revision.is_some()
            || req.import_inventory.is_some()
            || req.syntax_facts.is_some()
        {
            return refuse("link release requires a separate request".into());
        }
        return match prepared.release(request.generation) {
            Ok(()) => (
                daemon_jobs_response(Vec::new(), include_health.then(|| state.health())),
                RequestActivity::Work,
            ),
            Err(error) => refuse(error),
        };
    }

    if let Some(request) = &req.link_prepare {
        if req.jobs.is_some()
            || req.program_revision.is_some()
            || req.import_inventory.is_some()
            || req.syntax_facts.is_some()
        {
            prepared.discard_stdlib_attempt();
            return refuse("link preparation requires a separate request".into());
        }
        let _slot = state.compile_slot();
        let report = prepare_daemon_link(&req.environment, prepared, request, &state.cache, owners);
        return match report {
            Ok(report) => {
                let mut response =
                    daemon_jobs_response(Vec::new(), include_health.then(|| state.health()));
                response.link_prepare = Some(report);
                (response, RequestActivity::Work)
            }
            Err(error) => refuse(error),
        };
    }
    if let Some(batch) = &req.program_revision {
        #[cfg(feature = "filesystem-discovery")]
        if batch.filesystem.is_some() {
            owners.observe_graph(&state.filesystem);
        }
        return match owners.settle_program(batch) {
            Ok(answer) => {
                let mut response =
                    daemon_jobs_response(Vec::new(), include_health.then(|| state.health()));
                response.program_revision = Some(answer);
                (response, RequestActivity::Work)
            }
            Err(error) => refuse(error),
        };
    }
    if let Some(batch) = &req.import_inventory {
        return match owners.import_inventory(batch) {
            Ok(answer) => {
                let mut response =
                    daemon_jobs_response(Vec::new(), include_health.then(|| state.health()));
                response.import_inventory = Some(answer);
                (response, RequestActivity::Work)
            }
            Err(error) => refuse(error),
        };
    }
    if let Some(request) = &req.syntax_facts {
        let (response, records) = crate::backend_process::serve_protocol_syntax_facts(
            request,
            include_health.then(|| state.health()),
            owners,
        );
        if let Some(records) = records {
            // Publish off the connection: the caller already has its answer.
            std::thread::spawn(move || records.persist());
        }
        return (response, RequestActivity::Work);
    }

    let config_digest = request_config_digest(&req);
    state.record_config_digest(config_digest.as_deref());
    let Some(jobs) = req.jobs else {
        return refuse("missing jobs in request".to_string());
    };
    if jobs.is_empty() {
        return refuse("empty jobs in request".to_string());
    }
    if jobs.len() > state.max_jobs {
        return refuse(format!(
            "too many jobs in request: {} exceeds daemon max_jobs {}",
            jobs.len(),
            state.max_jobs
        ));
    }

    state.stats().jobs_total += jobs.len() as u64;
    let _active = state.admit_jobs(jobs.len());
    let environment = req.environment;
    let mut results = Vec::with_capacity(jobs.len());
    for mut job in jobs {
        job.config_namespace = config_digest.clone();
        let result = {
            compile_contained_job(
                &environment,
                job,
                &state.cache,
                &state.resources,
                || state.compile_slot(),
                prepared,
            )
        };
        let mut stats = state.stats();
        if result.ok && result.cached {
            stats.cache_hits += 1;
        } else {
            stats.cache_misses += 1;
        }
        drop(stats);
        results.push(result);
    }

    (
        daemon_jobs_response(results, include_health.then(|| state.health())),
        RequestActivity::Work,
    )
}

fn request_config_digest(req: &DaemonRequest) -> Option<String> {
    req.config_digest
        .as_deref()
        .map(str::trim)
        .filter(|digest| !digest.is_empty())
        .map(str::to_string)
}
