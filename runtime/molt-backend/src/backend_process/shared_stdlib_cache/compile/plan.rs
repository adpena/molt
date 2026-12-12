use super::super::super::config::{DEFAULT_BACKEND_BATCH_OP_BUDGET, DEFAULT_STDLIB_BATCH_SIZE};
use super::super::super::native_batch::{
    external_function_declarations, resolved_batch_op_budget_limit, resolved_batch_size_limit,
};
use molt_backend::FunctionIR;
use molt_ir::FunctionId;
use molt_ir::backend_environment::BackendEnvironment;

pub(super) struct StdlibBatchPlan {
    pub(super) external_function_declarations: Vec<FunctionIR>,
    pub(super) module_context: molt_backend::NativeBackendModuleContext,
    pub(super) batches: Vec<Vec<(FunctionId, FunctionIR)>>,
}

impl StdlibBatchPlan {
    pub(super) fn from_functions(
        environment: &BackendEnvironment,
        stdlib_funcs: Vec<FunctionIR>,
        module_context: molt_backend::NativeBackendModuleContext,
    ) -> Self {
        let external_function_declarations = external_function_declarations(&stdlib_funcs);
        let body_functions = stdlib_funcs
            .into_iter()
            .enumerate()
            .filter(|(_, func)| !func.is_extern)
            .map(|(index, func)| (FunctionId::from_index(index), func))
            .collect();
        let batches = crate::backend_process::native_batch::stable_native_batches(
            body_functions,
            stdlib_batch_size(environment),
            stdlib_batch_ops_budget(environment),
        );
        Self {
            external_function_declarations,
            module_context,
            batches,
        }
    }
}

pub(super) fn stdlib_batch_ops_budget(environment: &BackendEnvironment) -> usize {
    resolved_batch_op_budget_limit(environment, DEFAULT_BACKEND_BATCH_OP_BUDGET)
}

fn stdlib_batch_size(environment: &BackendEnvironment) -> usize {
    resolved_batch_size_limit(environment, DEFAULT_STDLIB_BATCH_SIZE)
}

pub(super) fn log_stdlib_batch(
    log_prefix: &str,
    batch_idx: usize,
    total_batches: usize,
    batch_functions: usize,
    batch_ops: usize,
    batch_ops_budget: usize,
) {
    eprintln!(
        "{log_prefix}: stdlib batch {}/{} ({} functions, {} ops / budget {})",
        batch_idx + 1,
        total_batches,
        batch_functions,
        batch_ops,
        batch_ops_budget
    );
}
