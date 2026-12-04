use std::collections::BTreeSet;

use molt_ir::function_table::function_ids_by_symbol;
use molt_ir::intrinsic_names_generated::{INTRINSIC_SYMBOLS, canonical_intrinsic_name};
use molt_ir::tir::op_kinds_generated::{SimpleIrCallTargetRole, simpleir_call_target_role};
use molt_ir::{BackendIrDocument, FunctionId, FunctionReferenceRole, OpKind};

use super::app_callable_manifest::visit_gpu_descriptor_body_symbols;
use super::dead_functions::reachable_from_roots;

pub struct StdlibProjectionRoots<'a> {
    pub entry_module: &'a str,
    pub modules: &'a BTreeSet<String>,
    pub symbols: &'a BTreeSet<String>,
}

pub struct LinkProjection {
    pub runtime_symbols: BTreeSet<String>,
    pub compiled_call_issue: Option<String>,
    pub stdlib_body_positions: Vec<usize>,
}

/// Project the finalized program before backend optimization and runtime
/// feature admission. Link policy remains a caller decision.
pub fn project_link_requirements(
    document: &BackendIrDocument,
    compiled_symbol_prefixes: &[String],
    stdlib: Option<StdlibProjectionRoots<'_>>,
) -> LinkProjection {
    let functions = &document.ir.functions;
    let defined = function_ids_by_symbol(functions);
    let mut references = Vec::with_capacity(functions.len());
    let mut missing = Vec::new();
    let mut missing_names = BTreeSet::new();
    for function in functions {
        let mut edges = Vec::new();
        let mut intrinsic_symbols = BTreeSet::new();
        for (position, op) in function.ops.iter().enumerate() {
            if let Some(name) = op.cold().runtime_symbol.as_deref()
                && INTRINSIC_SYMBOLS.binary_search(&name).is_ok()
            {
                intrinsic_symbols.insert(name);
            }
            let Some(name) = op
                .callee
                .map(|id| functions[id.index()].name.as_str())
                .or(op.s_value.as_deref())
            else {
                continue;
            };
            let definition = op.callee.or_else(|| defined.get(name).copied());
            if matches!(
                op.kind.function_reference_role(),
                FunctionReferenceRole::Optional | FunctionReferenceRole::Required
            ) && let Some(target) = definition
            {
                edges.push(target);
            }
            if op.kind == OpKind::Call
                && definition.is_none()
                && compiled_symbol_prefixes
                    .iter()
                    .any(|prefix| name.starts_with(prefix))
                && missing_names.insert(name)
            {
                missing.push(format!("{name} at {}[{position}]", function.name));
            }
            let shadowable = matches!(
                simpleir_call_target_role(op.kind),
                Some(SimpleIrCallTargetRole::ExternalOrRuntime)
            ) || op.kind.has_function_reference_s_value();
            if matches!(op.kind, OpKind::ConstStr | OpKind::BuiltinFunc)
                || (shadowable && definition.is_none_or(|id| functions[id.index()].is_extern))
            {
                let canonical = canonical_intrinsic_name(name);
                if INTRINSIC_SYMBOLS.binary_search(&canonical).is_ok() {
                    intrinsic_symbols.insert(canonical);
                }
            }
        }
        visit_gpu_descriptor_body_symbols(function, |name| {
            if let Some(&target) = defined.get(name) {
                edges.push(target);
            }
        });
        references.push((edges, intrinsic_symbols));
    }

    let registry_roots = document
        .module_registry
        .as_ref()
        .map(|registry| registry.relocation_roots().map(str::to_owned).collect())
        .unwrap_or_default();
    let closure = |roots: &BTreeSet<String>| {
        reachable_from_roots(functions, roots, |id, visit| {
            for &target in &references[id.index()].0 {
                visit(target);
            }
        })
    };
    let runtime_symbols = closure(&registry_roots)
        .iter()
        .flat_map(|id| references[id.index()].1.iter().copied())
        .map(str::to_owned)
        .collect();
    let mut stdlib_body_positions = Vec::new();
    if let Some(stdlib) = stdlib {
        let reached = closure(stdlib.symbols);
        for (position, function) in functions.iter().enumerate() {
            if function.module.as_ref().is_some_and(|module| {
                module != "__main__"
                    && module != stdlib.entry_module
                    && stdlib.modules.contains(module)
            }) && (reached.is_empty() || reached.contains(FunctionId::from_index(position)))
            {
                stdlib_body_positions.push(position);
            }
        }
        stdlib_body_positions.sort_by_key(|&position| functions[position].name.as_str());
    }
    let compiled_call_issue = (!missing.is_empty()).then(|| {
        let suffix = if missing.len() > 8 { ", ..." } else { "" };
        format!(
            "backend IR contains direct calls to compiled functions with no body in the program: {}{suffix}",
            missing[..missing.len().min(8)].join(", ")
        )
    });
    LinkProjection {
        runtime_symbols,
        compiled_call_issue,
        stdlib_body_positions,
    }
}
