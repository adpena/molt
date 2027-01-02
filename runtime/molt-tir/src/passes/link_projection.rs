use std::collections::BTreeSet;

use molt_ir::addressed_program::{FunctionLinkFacts, ResolvedProgram};
use molt_ir::deterministic_hash::HashMap;
use molt_ir::runtime_callable_abi_generated::CompiledExecutionEntry;
use molt_ir::runtime_fn_generated::RuntimeFn;
use molt_ir::stdlib_modules::{StdlibModules, bind_stdlib_functions};
use molt_ir::{BackendIrDocument, FunctionId, FunctionSet, ModuleRegistryIR};

use super::dead_functions::reachable_from_entries;
use super::runtime_roots::compiled_entry;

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
    entry: Option<CompiledExecutionEntry>,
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
            FunctionLinkFacts::of(function, |id| {
                let target = &functions[id.index()];
                target.is_extern.then_some(target.name.as_str())
            })
        })
        .collect();
    project_links(
        functions
            .iter()
            .map(|function| LinkDeclaration {
                symbol: &function.name,
                module: function.module.as_deref(),
                is_extern: function.is_extern,
                entry: compiled_entry(function),
            })
            .collect(),
        &document.module_registry,
        facts.iter().zip(functions.iter().map(|function| {
            function
                .ops
                .iter()
                .enumerate()
                .filter_map(|(position, op)| op.callee.map(|target| (position, target)))
        })),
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
            .zip(program.compiled_entries())
            .map(|(function, entry)| LinkDeclaration {
                symbol: function.symbol(),
                module: function.module(),
                is_extern: function.is_extern(),
                entry,
            })
            .collect(),
        &program.module_registry,
        (0..functions.len()).map(|index| {
            let id = FunctionId::from_index(index);
            let bindings = program
                .bindings(id)
                .map(|(position, target, _)| (position, target));
            (program.link_facts(id), bindings)
        }),
        compiled_symbol_prefixes,
        stdlib,
    )
}

/// Read admitted bindings in operation order, while retaining unresolved
/// linker names for diagnostics and external runtime demand.
fn project_links<'a, I: Iterator<Item = (usize, FunctionId)>>(
    functions: Vec<LinkDeclaration<'_>>,
    registry: &Option<ModuleRegistryIR>,
    rows: impl Iterator<Item = (&'a FunctionLinkFacts, I)>,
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
    for (function, (row, bindings)) in functions.iter().zip(rows) {
        let mut edges = Vec::new();
        let mut bindings = bindings.peekable();
        let mut intrinsic_symbols = row.runtime_entries.clone();
        for site in &row.sites {
            let name = site.symbol.as_ref();
            edges.extend(
                std::iter::from_fn(|| bindings.next_if(|&(position, _)| position < site.position))
                    .map(|(_, target)| target),
            );
            let definition = bindings
                .next_if(|&(position, _)| position == site.position)
                .map(|(_, target)| target);
            edges.extend(definition);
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
        edges.extend(bindings.map(|(_, target)| target));
        edges.extend(
            row.gpu_body_symbols(|name| defined.contains_key(name))
                .filter_map(|name| defined.get(name).copied()),
        );
        references.push((edges, intrinsic_symbols));
    }

    // A source document has no resolver manifest, so it names no body for a host.
    let program_roots = molt_ir::ir::application_roots(registry.as_ref(), [], |symbol| {
        defined.get(symbol).copied()
    });
    let closure = |roots: &FunctionSet| {
        reachable_from_entries(functions.iter().map(|row| row.entry), roots, |id, visit| {
            for &target in &references[id.index()].0 {
                visit(target);
            }
        })
    };
    let runtime_entries = closure(&program_roots)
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
