mod framing;
mod request;
mod response;
pub(crate) mod schema_generated;

pub(crate) use framing::{daemon_response_payload, read_daemon_request_bytes};
pub(crate) use request::{
    DaemonArtifactCacheKeys, DaemonCacheKey, DaemonIrSource, DaemonJobRequest, DaemonJobTarget,
    DaemonRequest,
};
#[cfg(molt_backend_daemon)]
pub(crate) use response::FunctionBodyRequest;
pub(crate) use response::{DaemonHealthResponse, DaemonJobResponse, DaemonResponse};
