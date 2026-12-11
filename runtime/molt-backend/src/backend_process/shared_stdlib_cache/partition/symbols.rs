use molt_backend::passes::AppCallableManifest;
use molt_backend::tir::cache::CompilationCache;
use molt_backend::{FunctionIR, NativeBackendModuleContext, SimpleIR};
use molt_ir::backend_environment::BackendEnvironment;

use molt_backend::stdlib_modules::{StdlibModules, bind_stdlib_functions};
use molt_ir::ir::{FunctionIrContractDigest, ResolvedFunctionIrContract};

pub(crate) struct ReachableStdlibPartition {
    pub(crate) user_remaining: Vec<FunctionIR>,
    /// `user_remaining`'s extern rows that declare a `stdlib_funcs` body.
    pub(crate) covered: molt_ir::FunctionSet,
    pub(crate) stdlib_funcs: Vec<FunctionIR>,
    pub(crate) user_facts: Option<Vec<molt_backend::NativeSourceFunction>>,
    pub(crate) stdlib_contracts: Option<Vec<Option<FunctionIrContractDigest>>>,
    pub(crate) module_context: NativeBackendModuleContext,
    pub(crate) app_callable_manifest: AppCallableManifest,
}

#[cfg(test)]
pub(crate) fn prune_and_partition_native_stdlib(
    ir: &mut SimpleIR,
    entry_module: &str,
    stdlib_modules: Option<&StdlibModules>,
    module_registry_roots: &molt_ir::FunctionSet,
    carrier_cache: Option<&mut CompilationCache>,
) -> ReachableStdlibPartition {
    prune_and_partition_recording(
        ir,
        PartitionSourcePreparation {
            environment: &Default::default(),
            pools: &Default::default(),
            carrier_cache,
        },
        entry_module,
        stdlib_modules,
        module_registry_roots,
        None,
    )
    .expect("the fixture's function references resolve")
}

pub(crate) struct PartitionSourcePreparation<'a> {
    pub(crate) environment: &'a BackendEnvironment,
    pub(crate) pools: &'a molt_backend::tir::pipeline_cache::CompileThreadPools,
    pub(crate) carrier_cache: Option<&'a mut CompilationCache>,
}

pub(crate) fn prune_and_partition_recording(
    ir: &mut SimpleIR,
    preparation: PartitionSourcePreparation<'_>,
    entry_module: &str,
    stdlib_modules: Option<&StdlibModules>,
    module_registry_roots: &molt_ir::FunctionSet,
    split_names: Option<
        &mut std::collections::BTreeMap<String, molt_backend::passes::SourceSplitNames>,
    >,
) -> Result<ReachableStdlibPartition, molt_ir::function_table::FunctionReferenceError> {
    let PartitionSourcePreparation {
        environment,
        pools,
        carrier_cache,
    } = preparation;
    // The admitted input already published dominated cell reads in the full
    // program. Reachability and row projection preserve that decision.
    molt_ir::function_table::resolve_function_references_in(
        &mut ir.functions,
        molt_ir::function_table::OutsideSymbols::Reject,
    )?;
    // Import bedrock: init bodies are reachable only through the registry
    // blob's MODULE_INIT_TABLE relocations, so the registry's init symbols
    // are dead-function-elimination roots here (invariant I5).
    molt_backend::eliminate_dead_functions_with_roots(environment, ir, module_registry_roots);
    // Compute the app resolver on the reached program while all app and
    // stdlib definitions are still visible in the same function table.
    let app_callable_manifest =
        molt_backend::compute_app_callable_manifest_checked(&ir.functions, environment);
    let (module_context, source_facts) = if let Some(names) = split_names {
        molt_backend::SimpleBackend::prepare_module_context_observing_splits(
            environment,
            pools,
            &mut ir.functions,
            carrier_cache,
            names,
        )
    } else {
        molt_backend::SimpleBackend::prepare_module_context_with_source_facts(
            environment,
            pools,
            &mut ir.functions,
            carrier_cache,
        )
    };
    let owners = bind_stdlib_functions(
        ir.functions
            .iter()
            .map(|function| function.module.as_deref()),
        entry_module,
        stdlib_modules,
    );
    let mut user_facts = Vec::new();
    let mut stdlib_contracts = Vec::new();
    let (user_remaining, stdlib_funcs, covered) =
        molt_backend::stdlib_modules::partition_user_owned_functions_with(
            ir,
            &owners,
            |source, user_owned| {
                if let Some(rows) = &source_facts {
                    let facts = &rows[source.index()];
                    if user_owned {
                        user_facts.push(facts.clone());
                    } else {
                        stdlib_contracts
                            .push(facts.contract.map(ResolvedFunctionIrContract::portable));
                    }
                }
            },
        );
    let user_facts = source_facts.as_ref().map(|_| {
        user_facts.resize(
            user_remaining.len(),
            molt_backend::NativeSourceFunction::default(),
        );
        user_facts
    });
    let stdlib_contracts = stdlib_contracts
        .iter()
        .any(Option::is_some)
        .then_some(stdlib_contracts);
    Ok(ReachableStdlibPartition {
        user_remaining,
        covered,
        stdlib_funcs,
        user_facts,
        stdlib_contracts,
        module_context,
        app_callable_manifest,
    })
}
