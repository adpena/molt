use super::super::super::config::MIB;
use molt_host_process::detect_physical_memory_bytes;
use molt_ir::backend_environment::{BackendEnv, BackendEnvironment};

#[derive(Default)]
pub(crate) struct DaemonStats {
    pub(crate) requests_total: u64,
    pub(crate) jobs_total: u64,
    pub(crate) cache_hits: u64,
    pub(crate) cache_misses: u64,
}

/// The resident store's default budget: physical memory / 512, clamped to
/// 64..256 MiB, and 128 MiB when memory is unknown. The store keeps wire
/// bytes, about 12.8x denser than decoded bodies, so 256 MiB holds about
/// 15,000 average function bodies.
pub(crate) fn default_daemon_cache_bytes_from_physical_mem_bytes(bytes: Option<u64>) -> usize {
    let default = bytes
        .and_then(|raw| usize::try_from(raw / 512).ok())
        .unwrap_or(128 * MIB);
    default.clamp(64 * MIB, 256 * MIB)
}

/// The daemon's cache budget is fixed when it starts: the setting is in the
/// process-scoped `cache` catalog group, so it names the daemon.
pub(crate) fn daemon_cache_limit_bytes(environment: &BackendEnvironment) -> usize {
    environment
        .var(BackendEnv::MOLT_BACKEND_DAEMON_CACHE_MB)
        .ok()
        .and_then(|raw| raw.trim().parse::<usize>().ok())
        .filter(|value| *value > 0)
        .map(|mb| mb.saturating_mul(MIB))
        .unwrap_or_else(|| {
            default_daemon_cache_bytes_from_physical_mem_bytes(detect_physical_memory_bytes())
        })
}
