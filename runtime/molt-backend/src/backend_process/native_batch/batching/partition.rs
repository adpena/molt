use std::collections::BTreeSet;

use molt_backend::FunctionIR;
use molt_ir::FunctionId;

/// One extern declaration per row of the source document, in ID order.
pub(crate) fn external_function_declarations(functions: &[FunctionIR]) -> Vec<FunctionIR> {
    functions
        .iter()
        .map(|func| {
            func.extern_declaration()
                .unwrap_or_else(|error| panic!("invalid batch declaration source: {error}"))
        })
        .collect()
}

/// Project each body and its referenced externs into the batch's row order.
pub(crate) fn project_batch_functions(
    bodies: Vec<(FunctionId, FunctionIR)>,
    declarations: &[FunctionIR],
) -> Vec<FunctionIR> {
    molt_ir::function_table::project_document(bodies, |old| declarations[old.index()].clone())
}

pub(crate) fn batch_external_function_names(batch_funcs: &[FunctionIR]) -> BTreeSet<String> {
    batch_funcs
        .iter()
        .filter(|function| function.is_extern)
        .map(|function| function.name.clone())
        .collect()
}
