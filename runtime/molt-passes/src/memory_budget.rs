//! The backend process's memory budget: one authority for every consumer that
//! sizes work or caches by available memory (TIR optimization batching, the
//! pass cache, the backend process guard).
//!
//! The memory guard writes these values as fractional GB with six decimals,
//! so every reader parses them as non-negative `f64` GB.

use molt_ir::backend_environment::{BackendEnv, BackendEnvironment};

use molt_host_process::{
    current_process_rss_bytes, default_process_max_rss_gb, parse_nonnegative_gb,
    process_max_rss_bytes_from,
};

/// Raw memory availability, most specific first. The admitted process cap is
/// separate: its host reserve has already been deducted.
const AVAILABLE_GB_ENV: [BackendEnv; 3] = [
    BackendEnv::MOLT_BACKEND_MEMORY_AVAILABLE_GB,
    BackendEnv::MOLT_CLI_MEMORY_AVAILABLE_GB,
    BackendEnv::MOLT_MEMORY_AVAILABLE_GB,
];

/// Memory to leave untouched, most specific first.
const RESERVE_GB_ENV: [BackendEnv; 3] = [
    BackendEnv::MOLT_BACKEND_MEMORY_RESERVE_GB,
    BackendEnv::MOLT_CLI_MEMORY_RESERVE_GB,
    BackendEnv::MOLT_MEMORY_RESERVE_GB,
];

fn first_gb_env(environment: &BackendEnvironment, keys: &[BackendEnv]) -> Option<u64> {
    keys.iter().find_map(|key| {
        environment
            .var(*key)
            .ok()
            .and_then(|raw| parse_nonnegative_gb(&raw))
    })
}

/// Intersect raw availability after its reserve with the admitted process cap.
pub fn env_memory_budget_bytes(environment: &BackendEnvironment) -> Option<u64> {
    let available = first_gb_env(environment, &AVAILABLE_GB_ENV);
    let reserve = first_gb_env(environment, &RESERVE_GB_ENV).unwrap_or(0);
    let process_cap = first_gb_env(environment, &[BackendEnv::MOLT_BACKEND_MAX_PROCESS_RSS_GB]);
    memory_budget_bytes(available, reserve, process_cap)
}

/// Intersect raw host availability with the live remainder of the caller's
/// guarded tree allocation. The per-process cap cannot bound several workers.
pub fn worker_tree_budget_bytes(environment: &BackendEnvironment) -> Option<u64> {
    let available = first_gb_env(environment, &AVAILABLE_GB_ENV);
    let reserve = first_gb_env(environment, &RESERVE_GB_ENV).unwrap_or(0);
    let slice = environment
        .var(BackendEnv::MOLT_BACKEND_TREE_SLICE_BYTES)
        .ok()
        .and_then(|value| value.parse::<u64>().ok());
    let remaining =
        slice.map(|slice| current_process_rss_bytes().map_or(0, |rss| slice.saturating_sub(rss)));
    memory_budget_bytes(available, reserve, remaining)
}

fn memory_budget_bytes(
    available: Option<u64>,
    reserve: u64,
    process_cap: Option<u64>,
) -> Option<u64> {
    match (
        available.map(|value| value.saturating_sub(reserve)),
        process_cap,
    ) {
        (Some(host_budget), Some(cap)) => Some(host_budget.min(cap)),
        (host_budget, cap) => host_budget.or(cap),
    }
}

/// The committed-memory rlimit the backend process guard installs
/// (`RLIMIT_DATA` on Linux; other kernels have none).
#[cfg(target_os = "linux")]
pub fn rlimit_committed_memory_bytes() -> Option<u64> {
    let mut limit = libc::rlimit {
        rlim_cur: 0,
        rlim_max: 0,
    };
    // SAFETY: `getrlimit` writes only into the `rlimit` it is handed.
    if unsafe { libc::getrlimit(libc::RLIMIT_DATA, &mut limit) } != 0 {
        return None;
    }
    let raw = limit.rlim_cur;
    if raw == libc::RLIM_INFINITY || raw == 0 {
        return None;
    }
    Some(u128::from(raw).min(u128::from(u64::MAX)) as u64)
}

#[cfg(not(target_os = "linux"))]
pub fn rlimit_committed_memory_bytes() -> Option<u64> {
    None
}

/// The tighter of the environment budget and the committed-memory rlimit.
pub fn backend_memory_limit_bytes(environment: &BackendEnvironment) -> Option<u64> {
    match (
        env_memory_budget_bytes(environment),
        rlimit_committed_memory_bytes(),
    ) {
        (Some(env_limit), Some(rlimit)) => Some(env_limit.min(rlimit)),
        (env_limit, rlimit) => env_limit.or(rlimit),
    }
}

/// What the limit leaves above the memory that the process has now. Without an
/// admitted limit it is the cap that each compiler process takes from the memory
/// of its host, also on a kernel that does not enforce one.
pub fn backend_memory_headroom_bytes(environment: &BackendEnvironment) -> u64 {
    backend_memory_limit_bytes(environment)
        .unwrap_or_else(|| process_max_rss_bytes_from(None, default_process_max_rss_gb()))
        .saturating_sub(current_process_rss_bytes().unwrap_or(0))
}

#[cfg(test)]
mod tests {
    use super::{BackendEnvironment, memory_budget_bytes, worker_tree_budget_bytes};

    #[test]
    fn a_spent_tree_allocation_prevents_concurrent_workers_even_with_free_host_memory() {
        let vars = serde_json::json!({
            "MOLT_BACKEND_MEMORY_AVAILABLE_GB": "16",
            "MOLT_BACKEND_MEMORY_RESERVE_GB": "4",
            "MOLT_BACKEND_TREE_SLICE_BYTES": "1",
        });
        let environment = BackendEnvironment::capture()
            .unwrap()
            .from_request(vars.as_object().unwrap())
            .expect("valid worker resource request");
        assert_eq!(worker_tree_budget_bytes(&environment), Some(0));
    }

    #[test]
    fn admitted_cap_and_raw_availability_have_distinct_reserve_semantics() {
        for (available, reserve, cap, expected) in [
            (Some(100), 30, Some(50), Some(50)),
            (Some(100), 30, Some(90), Some(70)),
            (Some(100), 30, None, Some(70)),
            (None, 30, Some(50), Some(50)),
            (Some(10), 30, Some(50), Some(0)),
            (None, 30, None, None),
        ] {
            assert_eq!(memory_budget_bytes(available, reserve, cap), expected);
        }
    }
}
