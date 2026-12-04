use super::protocol::DaemonJobResponse;
#[cfg(molt_backend_daemon)]
use super::protocol::FunctionBodyRequest;

/// A cache miss, or a lease whose unshipped bodies the store no longer holds:
/// the caller ships the bodies at `missing_functions` and asks again.
#[cfg(molt_backend_daemon)]
pub(crate) fn daemon_job_needs_functions_response(
    id: String,
    missing_functions: Vec<usize>,
) -> DaemonJobResponse {
    DaemonJobResponse {
        id,
        origin: None,
        ok: true,
        cached: false,
        cache_tier: None,
        output_written: false,
        missing_functions: Some(FunctionBodyRequest(missing_functions)),
        message: None,
        warnings: Vec::new(),
    }
}

pub(crate) fn daemon_job_success_response(
    id: String,
    warnings: Vec<String>,
    origin: crate::backend_process::origin::EmissionOrigin,
) -> DaemonJobResponse {
    DaemonJobResponse {
        id,
        origin: Some(origin),
        ok: true,
        cached: false,
        cache_tier: None,
        output_written: true,
        missing_functions: None,
        message: None,
        warnings,
    }
}

pub(crate) fn daemon_job_error_response(
    id: String,
    message: impl Into<String>,
) -> DaemonJobResponse {
    DaemonJobResponse {
        id,
        origin: None,
        ok: false,
        cached: false,
        cache_tier: None,
        output_written: false,
        missing_functions: None,
        message: Some(message.into()),
        warnings: Vec::new(),
    }
}
