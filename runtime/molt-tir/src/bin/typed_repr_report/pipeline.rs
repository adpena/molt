use molt_ir::backend_environment::BackendEnvironment;
use molt_tir::SimpleIR;
use molt_tir::ir_rewrites::rewrite_phi_to_store_load;
use serde_json::{Value, json};

use super::json_report::{aggregate_functions, function_stats_json};
use super::stats::collect_function_stats;

pub(crate) fn analyze(mut ir: SimpleIR, environment: &BackendEnvironment) -> (Value, bool) {
    let target = molt_tir::tir::target_info::TargetInfo::native_release_fast();
    let mut function_reports = Vec::with_capacity(ir.functions.len());
    let mut verified = true;
    for func in &mut ir.functions {
        if func.ops.iter().any(|op| op.kind == molt_ir::OpKind::Phi) {
            rewrite_phi_to_store_load(&mut func.ops);
        }

        // The production sequence (pipeline_cache::optimize_tir_input), so the
        // counts are the carriers a native build's backend receives.
        let mut tir_func =
            molt_tir::tir::lower_from_simple::lower_to_tir_for_target(environment, func, &target);
        molt_tir::tir::type_refine::refine_types(&mut tir_func);
        let pass_stats = molt_tir::tir::passes::run_pipeline(environment, &mut tir_func, &target);
        molt_tir::tir::type_refine::refine_types(&mut tir_func);
        let repr = molt_tir::representation_plan::analyze_representations(&tir_func);
        let tir_errors = molt_tir::tir::verify::verify_function(&tir_func)
            .err()
            .unwrap_or_default();
        if !tir_errors.is_empty() {
            verified = false;
        }

        function_reports.push(json!({
            "name": tir_func.name,
            "blocks": tir_func.block_count(),
            "passes": pass_stats.iter().map(|run| {
                json!({
                    "name": run.pass.as_str(),
                    "values_changed": run.stats.values_changed,
                    "ops_removed": run.stats.ops_removed,
                    "ops_added": run.stats.ops_added,
                })
            }).collect::<Vec<_>>(),
            "stats": function_stats_json(&collect_function_stats(&tir_func, &repr)),
            "verification": {
                "tir_errors": tir_errors.iter().map(|err| format!("{err:?}")).collect::<Vec<_>>(),
            },
        }));
    }

    let aggregate = aggregate_functions(&function_reports);
    (
        json!({
            "schema": "molt.typed_repr_report.v2",
            "verified": verified,
            "functions": function_reports,
            "aggregate": aggregate,
        }),
        verified,
    )
}
