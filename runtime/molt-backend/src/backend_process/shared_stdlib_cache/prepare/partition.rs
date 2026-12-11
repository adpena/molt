use std::io;
use std::path::Path;

use molt_backend::SimpleIR;

use super::super::super::io_limits::ensure_output_parent_dir;
use super::super::partition::{PartitionSourcePreparation, prune_and_partition_recording};
use super::super::{
    shared_stdlib_partition_manifest, shared_stdlib_split_function_names,
    validate_shared_stdlib_partition,
};
use super::request::NativeStdlibCachePrepare;

pub(crate) struct PreparedStdlibPartition {
    pub(crate) user_remaining: Vec<molt_backend::FunctionIR>,
    pub(crate) user_facts: Option<Vec<molt_backend::NativeSourceFunction>>,
    pub(crate) stdlib_funcs: Vec<molt_backend::FunctionIR>,
    pub(crate) current_partition_manifest: String,
    pub(crate) module_context: molt_backend::NativeBackendModuleContext,
    pub(crate) app_callable_manifest: molt_backend::passes::AppCallableManifest,
    pub(crate) release_observers: molt_ir::PartitionReleaseObservers,
    pub(crate) release_scan: molt_ir::PartitionReleaseScan,
}

pub(crate) fn prepare_stdlib_partition(
    ir: &mut SimpleIR,
    request: &NativeStdlibCachePrepare<'_>,
    stdlib_path: &Path,
    split_names: Option<
        &mut std::collections::BTreeMap<String, molt_backend::passes::SourceSplitNames>,
    >,
) -> io::Result<PreparedStdlibPartition> {
    let module_registry_roots = request
        .module_registry
        .as_ref()
        .map(|registry| {
            let ids = molt_ir::function_table::function_ids_by_symbol(&ir.functions);
            registry.initializer_roots(|symbol| ids.get(symbol).copied())
        })
        .unwrap_or_default();
    let mut cache = molt_backend::tir::cache::CompilationCache::open_backend_namespace(
        request.environment,
        &request.resources.product,
    );
    let partition = prune_and_partition_recording(
        ir,
        PartitionSourcePreparation {
            environment: request.environment,
            pools: &request.resources.thread_pools,
            carrier_cache: cache.as_mut(),
        },
        request.entry_module,
        request.explicit_stdlib_modules,
        &module_registry_roots,
        split_names,
    )
    .map_err(|error| io::Error::new(io::ErrorKind::InvalidInput, error))?;
    ensure_output_parent_dir(stdlib_path.to_str().unwrap_or(""))?;

    let current_partition_manifest = shared_stdlib_partition_manifest(
        &partition.stdlib_funcs,
        partition.stdlib_contracts.as_deref(),
        &partition.module_context,
        ir.profile.as_ref(),
    )
    .map_err(|err| {
        io::Error::new(
            err.kind(),
            format!("failed to compute shared stdlib partition manifest: {err}"),
        )
    })?;
    let split_function_names =
        shared_stdlib_split_function_names(&partition.user_remaining, &partition.stdlib_funcs);
    if let Err(err) =
        validate_shared_stdlib_partition(&partition.stdlib_funcs, &split_function_names)
    {
        return Err(io::Error::new(
            err.kind(),
            format!("invalid shared stdlib partition: {err}"),
        ));
    }

    let release_observers = molt_backend::tir::passes::release_observability::partition_observers(
        &partition.stdlib_funcs,
    );
    let release_scan = molt_ir::PartitionReleaseScan::new(
        release_observers.clone(),
        partition.covered,
        &partition.user_remaining,
    );
    Ok(PreparedStdlibPartition {
        user_remaining: partition.user_remaining,
        user_facts: partition.user_facts,
        stdlib_funcs: partition.stdlib_funcs,
        current_partition_manifest,
        module_context: partition.module_context,
        app_callable_manifest: partition.app_callable_manifest,
        release_observers,
        release_scan,
    })
}
