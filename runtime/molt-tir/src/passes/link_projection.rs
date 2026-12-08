use std::collections::BTreeSet;

use molt_ir::addressed_program::{FunctionLinkFacts, ResolvedProgram};
use molt_ir::deterministic_hash::HashMap;
use molt_ir::runtime_fn_generated::RuntimeFn;
use molt_ir::stdlib_modules::{StdlibModules, bind_stdlib_functions};
use molt_ir::{
    BackendIrDocument, FunctionId, FunctionReferenceRole, FunctionSet, ModuleRegistryIR,
};

use super::dead_functions::reachable_from_symbols;

pub struct StdlibProjectionRoots<'a> {
    pub entry_module: &'a str,
    pub modules: &'a StdlibModules,
    pub symbols: &'a [String],
}

pub struct LinkProjection {
    pub runtime_entries: BTreeSet<RuntimeFn>,
    pub compiled_call_issue: Option<String>,
    pub stdlib_body_positions: Vec<usize>,
}

struct LinkDeclaration<'a> {
    symbol: &'a str,
    module: Option<&'a str>,
    is_extern: bool,
}

pub fn project_link_requirements(
    document: &BackendIrDocument,
    compiled_symbol_prefixes: &[String],
    stdlib: Option<StdlibProjectionRoots<'_>>,
) -> LinkProjection {
    let functions = &document.ir.functions;
    let facts: Vec<_> = functions
        .iter()
        .map(|function| {
            FunctionLinkFacts::of(function, |id| functions[id.index()].name.as_str().into())
        })
        .collect();
    project_links(
        functions
            .iter()
            .map(|function| LinkDeclaration {
                symbol: &function.name,
                module: function.module.as_deref(),
                is_extern: function.is_extern,
            })
            .collect(),
        &document.module_registry,
        facts.iter(),
        compiled_symbol_prefixes,
        stdlib,
    )
}

pub fn project_addressed_link_requirements(
    program: &ResolvedProgram,
    compiled_symbol_prefixes: &[String],
    stdlib: Option<StdlibProjectionRoots<'_>>,
) -> LinkProjection {
    let functions = program.declarations();
    project_links(
        functions
            .iter()
            .map(|function| LinkDeclaration {
                symbol: function.symbol(),
                module: function.module(),
                is_extern: function.is_extern(),
            })
            .collect(),
        &program.module_registry,
        (0..functions.len()).map(|index| program.link_facts(FunctionId::from_index(index))),
        compiled_symbol_prefixes,
        stdlib,
    )
}

/// Link policy is a caller decision. Source addresses and preparsed bodies
/// supply the same symbolic input to this graph projection.
fn project_links<'a>(
    functions: Vec<LinkDeclaration<'_>>,
    registry: &Option<ModuleRegistryIR>,
    rows: impl Iterator<Item = &'a FunctionLinkFacts>,
    compiled_symbol_prefixes: &[String],
    stdlib: Option<StdlibProjectionRoots<'_>>,
) -> LinkProjection {
    let defined: HashMap<_, _> = functions
        .iter()
        .enumerate()
        .map(|(index, row)| (row.symbol, FunctionId::from_index(index)))
        .collect();
    let mut references = Vec::with_capacity(functions.len());
    let mut missing = Vec::new();
    let mut missing_names = BTreeSet::new();
    for (function, row) in functions.iter().zip(rows) {
        let mut edges = Vec::new();
        let mut intrinsic_symbols = row.runtime_entries.clone();
        for site in &row.sites {
            let name = site.symbol.as_ref();
            let definition = site.callee.or_else(|| defined.get(name).copied());
            if matches!(
                site.role,
                FunctionReferenceRole::Optional | FunctionReferenceRole::Required
            ) && let Some(target) = definition
            {
                edges.push(target);
            }
            if site.direct_call
                && definition.is_none()
                && compiled_symbol_prefixes
                    .iter()
                    .any(|prefix| name.starts_with(prefix))
                && missing_names.insert(name)
            {
                missing.push(format!("{name} at {}[{}]", function.symbol, site.position));
            }
            if let Some(symbol) = site.shadowable_intrinsic
                && definition.is_none_or(|id| functions[id.index()].is_extern)
            {
                intrinsic_symbols.insert(symbol);
            }
        }
        edges.extend(
            row.gpu_body_symbols(|name| defined.contains_key(name))
                .filter_map(|name| defined.get(name).copied()),
        );
        references.push((edges, intrinsic_symbols));
    }

    let registry_roots = registry
        .as_ref()
        .map(|registry| registry.initializer_roots(|symbol| defined.get(symbol).copied()))
        .unwrap_or_default();
    let closure = |roots: &FunctionSet| {
        reachable_from_symbols(
            functions.iter().map(|row| row.symbol),
            roots,
            |id, visit| {
                for &target in &references[id.index()].0 {
                    visit(target);
                }
            },
        )
    };
    let runtime_entries = closure(&registry_roots)
        .iter()
        .flat_map(|id| references[id.index()].1.iter().copied())
        .collect();
    let mut stdlib_body_positions = Vec::new();
    if let Some(stdlib) = stdlib {
        let roots = stdlib
            .symbols
            .iter()
            .filter_map(|symbol| defined.get(symbol.as_str()).copied())
            .collect();
        let reached = closure(&roots);
        let owners = bind_stdlib_functions(
            functions.iter().map(|row| row.module),
            stdlib.entry_module,
            Some(stdlib.modules),
        );
        stdlib_body_positions.extend(
            owners
                .iter()
                .filter(|&id| reached.is_empty() || reached.contains(id))
                .map(FunctionId::index),
        );
        stdlib_body_positions.sort_by_key(|&position| functions[position].symbol);
    }
    let compiled_call_issue = (!missing.is_empty()).then(|| {
        let suffix = if missing.len() > 8 { ", ..." } else { "" };
        format!(
            "backend IR contains direct calls to compiled functions with no body in the program: {}{suffix}",
            missing[..missing.len().min(8)].join(", ")
        )
    });
    LinkProjection {
        runtime_entries,
        compiled_call_issue,
        stdlib_body_positions,
    }
}
