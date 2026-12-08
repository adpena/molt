use molt_backend::backend_environment::{BackendEnv, BackendEnvironment};

pub(crate) fn resolved_batch_size_limit(environment: &BackendEnvironment, default: usize) -> usize {
    resolve_zero_disables_limit(environment, BackendEnv::MOLT_BACKEND_BATCH_SIZE, default)
}

pub(crate) fn resolved_batch_op_budget_limit(
    environment: &BackendEnvironment,
    default: usize,
) -> usize {
    resolve_zero_disables_limit(
        environment,
        BackendEnv::MOLT_BACKEND_BATCH_OP_BUDGET,
        default,
    )
}

fn resolve_zero_disables_limit(
    environment: &BackendEnvironment,
    key: BackendEnv,
    default: usize,
) -> usize {
    let raw = environment
        .var(key)
        .ok()
        .and_then(|v| v.parse().ok())
        .unwrap_or(default);
    if raw == 0 { usize::MAX } else { raw }
}
