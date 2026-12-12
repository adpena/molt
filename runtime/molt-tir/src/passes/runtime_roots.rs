use molt_ir::{FunctionIR, runtime_callable_abi_generated::CompiledExecutionEntry};

/// Admit the published entry role on a plain SimpleIR declaration.
/// Addressed callers already carry the admitted role with their function row.
pub(super) fn compiled_entry(function: &FunctionIR) -> Option<CompiledExecutionEntry> {
    CompiledExecutionEntry::from_logical(&function.name)
}
