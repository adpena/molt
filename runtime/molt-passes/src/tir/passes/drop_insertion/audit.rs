use crate::tir::function::TirFunction;
use molt_ir::backend_environment::{BackendEnv, BackendEnvironment};

fn drop_inner_stage_audit_enabled(environment: &BackendEnvironment, func: &TirFunction) -> bool {
    if !environment.stage_audit_enabled(molt_ir::stage_audit::AuditStage::Drop) {
        return false;
    }
    match environment.var(BackendEnv::MOLT_DROP_STAGE_AUDIT_FUNC) {
        Ok(filter) if !filter.trim().is_empty() => func.name.contains(filter.trim()),
        _ => true,
    }
}

#[allow(clippy::too_many_arguments)]
pub(super) fn emit_drop_inner_stage_audit(
    environment: &BackendEnvironment,
    func: &TirFunction,
    stage: &str,
    plans: Option<usize>,
    edge_splits: Option<usize>,
    roots: Option<usize>,
    blocks_seen: Option<usize>,
    elapsed_ms: u128,
) {
    if !drop_inner_stage_audit_enabled(environment, func) {
        return;
    }
    let blocks = func.block_count();
    let ops = func
        .blocks()
        .fold(0usize, |count, block| count.saturating_add(block.ops.len()));
    eprintln!(
        "[molt-drop-inner-audit] stage={stage} function={} blocks={} ops={} plans={} edge_splits={} roots={} blocks_seen={} elapsed_ms={} peak_rss_mib={}",
        func.name,
        blocks,
        ops,
        plans
            .map(|value| value.to_string())
            .unwrap_or_else(|| "-".to_string()),
        edge_splits
            .map(|value| value.to_string())
            .unwrap_or_else(|| "-".to_string()),
        roots
            .map(|value| value.to_string())
            .unwrap_or_else(|| "-".to_string()),
        blocks_seen
            .map(|value| value.to_string())
            .unwrap_or_else(|| "-".to_string()),
        elapsed_ms,
        crate::process_diagnostics::process_peak_rss_mib_label(),
    );
}
