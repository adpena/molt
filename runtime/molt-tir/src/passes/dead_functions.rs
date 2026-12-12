use crate::SimpleIR;
use molt_ir::backend_environment::{BackendEnv, BackendEnvironment};
use molt_ir::runtime_callable_abi_generated::CompiledExecutionEntry;
use molt_ir::{FunctionId, FunctionSet, FunctionTable};

use std::collections::VecDeque;

use super::runtime_roots::compiled_entry;

/// Exact executable symbol references carried by a function: the linker
/// symbol of each typed callee (resolved through the function's own document
/// `table`), and the body symbols a compiler-owned GPU descriptor embeds.
/// Callers decide whether a target is defined, external, or forbidden across
/// their boundary; this collector does not infer companion symbols or treat
/// arbitrary string literals as references.
pub fn visit_function_reference_targets(
    function: &crate::FunctionIR,
    table: &FunctionTable,
    mut visit: impl FnMut(&str),
) {
    super::visit_gpu_descriptor_body_symbols(function, &mut visit);
    for op in &function.ops {
        if let Some(callee) = op.callee {
            visit(table.symbol(callee));
        }
    }
}

/// Dead-function elimination: remove functions that are never referenced from
/// any reachable function. The entry function (first in the list, typically
/// `<module>`) is always retained; any function reachable from it through a
/// typed callee (HF-847 slice 1) is kept. Ids are compacted through
/// `retain_functions`, so every surviving callee still names its row.
///
/// This pass runs after inlining — if a callee was fully inlined into all
/// call sites, it becomes unreachable and will be eliminated here.
/// Applies to both native and WASM backends.
pub fn eliminate_dead_functions(environment: &BackendEnvironment, ir: &mut SimpleIR) {
    eliminate_dead_functions_with_roots(environment, ir, &FunctionSet::default());
}

/// Dead-function elimination with additional roots bound to this document.
///
/// The import-bedrock registry lane (design doc 69) reaches module init
/// bodies ONLY through `MODULE_INIT_TABLE` function-address relocations in
/// the registry blob — there are no `call` edges to them in the IR — so the
/// native application-object pipeline seeds the module registry's relocation roots
/// here after binding them to the function table. Every native DFE
/// invocation on IR that carries a module registry MUST pass those roots or
/// the registry blob relocations dangle at link.
pub fn eliminate_dead_functions_with_roots(
    environment: &BackendEnvironment,
    ir: &mut SimpleIR,
    extra_roots: &FunctionSet,
) -> Vec<Option<FunctionId>> {
    let reachable = reachable_functions(environment, &ir.functions, extra_roots);
    let original_count = ir.functions.len();
    let mut index = 0usize;
    let map = molt_ir::function_table::retain_functions(&mut ir.functions, |_| {
        index += 1;
        reachable.contains(FunctionId::from_index(index - 1))
    });
    let eliminated = original_count - ir.functions.len();

    if eliminated > 0
        && environment
            .get(BackendEnv::MOLT_DEBUG_DEAD_FUNC_ELIM)
            .is_some()
    {
        eprintln!(
            "dead-func-elim: removed {eliminated} of {original_count} functions ({} retained)",
            ir.functions.len()
        );
    }
    map
}

/// One reachability decision for both source-only collections and native
/// collections that retain final body/fact custody. Callers retain whole rows
/// by id, then compact through `retain_functions`.
pub fn reachable_functions(
    environment: &BackendEnvironment,
    functions: &[crate::FunctionIR],
    extra_roots: &FunctionSet,
) -> FunctionSet {
    let mut symbols = None;
    reachable_with_callees(environment, functions, extra_roots, |id, visit| {
        let function = &functions[id.index()];
        for target in function.ops.iter().filter_map(|op| op.callee) {
            visit(target);
        }
        super::visit_gpu_descriptor_body_symbols(function, |symbol| {
            let by_symbol = symbols
                .get_or_insert_with(|| molt_ir::function_table::function_ids_by_symbol(functions));
            if let Some(&id) = by_symbol.get(symbol) {
                visit(id);
            }
        });
    })
}

/// A native terminal module supplies its final SSA call edges. Registry and
/// descriptor roots have already been bound before source retirement.
pub fn reachable_with_callees(
    environment: &BackendEnvironment,
    functions: &[crate::FunctionIR],
    extra_roots: &FunctionSet,
    callees: impl FnMut(FunctionId, &mut dyn FnMut(FunctionId)),
) -> FunctionSet {
    reachable_with_entries(
        environment,
        functions.iter().map(compiled_entry),
        extra_roots,
        callees,
    )
}

pub fn reachable_with_entries(
    environment: &BackendEnvironment,
    entries: impl ExactSizeIterator<Item = Option<CompiledExecutionEntry>>,
    extra_roots: &FunctionSet,
    callees: impl FnMut(FunctionId, &mut dyn FnMut(FunctionId)),
) -> FunctionSet {
    if environment
        .get(BackendEnv::MOLT_DISABLE_DEAD_FUNC_ELIM)
        .is_some()
    {
        let mut reachable = FunctionSet::with_capacity(entries.len());
        for index in 0..entries.len() {
            reachable.insert(FunctionId::from_index(index));
        }
        return reachable;
    }
    reachable_from_entries(entries, extra_roots, callees)
}

pub(super) fn reachable_from_entries(
    entries: impl ExactSizeIterator<Item = Option<CompiledExecutionEntry>>,
    extra_roots: &FunctionSet,
    mut callees: impl FnMut(FunctionId, &mut dyn FnMut(FunctionId)),
) -> FunctionSet {
    let mut reachable = FunctionSet::with_capacity(entries.len());
    if entries.len() == 0 {
        return reachable;
    }
    // Roots: (1) the first function (entry), (2) protected runtime entry
    // points and registry roots bound to the current document.
    let mut queue: VecDeque<FunctionId> = VecDeque::new();
    let seed = |id: FunctionId, reachable: &mut FunctionSet, queue: &mut VecDeque<_>| {
        if reachable.insert(id) {
            queue.push_back(id);
        }
    };
    seed(FunctionId(0), &mut reachable, &mut queue);
    for id in extra_roots.iter() {
        assert!(
            id.index() < entries.len(),
            "root must belong to the current function table"
        );
        seed(id, &mut reachable, &mut queue);
    }
    // Module init bodies are NOT blanket-kept: the frontend's module loads
    // call them, so the BFS discovers them. molt_isolate_* functions are kept
    // whole: the runtime calls them as extern "C" symbols for dynamic imports
    // and isolate startup, which no IR edge shows.
    for (index, entry) in entries.enumerate() {
        if entry.is_some() {
            seed(FunctionId::from_index(index), &mut reachable, &mut queue);
        }
    }
    while let Some(current) = queue.pop_front() {
        callees(current, &mut |target| {
            seed(target, &mut reachable, &mut queue)
        });
    }
    reachable
}
