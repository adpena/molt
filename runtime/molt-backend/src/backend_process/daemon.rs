//! The compile daemon: native and WASM jobs over a Unix domain socket. The
//! parent module compiles it only where `molt_backend_daemon` holds.

mod cache;
mod compile;
mod server;

pub(crate) use super::protocol::DaemonHealthResponse;
pub(crate) use super::protocol::{
    DaemonIrSource, DaemonJobResponse, DaemonRequest, DaemonResponse, daemon_response_payload,
    read_daemon_request_bytes,
};
#[cfg(test)]
pub(crate) use super::protocol::{DaemonJobRequest, DaemonJobTarget};
pub(crate) use cache::{DaemonCache, StdlibPlanLease};
#[cfg(test)]
pub(crate) use cache::{DaemonLru, default_daemon_cache_bytes_from_physical_mem_bytes};
#[cfg(test)]
pub(crate) use compile::compile_single_job;
pub(crate) use server::run_daemon;
