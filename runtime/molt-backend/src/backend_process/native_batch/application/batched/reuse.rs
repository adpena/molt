use molt_ir::backend_environment::BackendEnvironment;
use std::io;
use std::path::Path;

use molt_backend::tir::cache::{CompilationCache, CompilationCacheWriteError};
use molt_backend::tir::pipeline_cache::LateTirFacts;
use molt_backend::{ModuleRegistryIR, NativeBackendModuleContext, SimpleIR};
use molt_ir::backend_environment::NativeCodegenEnvironment;
use molt_ir::code_slots::CodeSlotBindings;
use molt_ir::ir::FunctionIrContractDigest;
use serde::Serialize;

use super::super::super::{NativeApplicationArtifactOptions, NativeApplicationArtifactResult};
use crate::backend_process::shared_stdlib_cache::NativeObjectCache;

/// All inputs consumed before constituent keys exist. Keep the unspecialized
/// body and the complete provider context here: module analysis can discover
/// dependencies which are absent from source-level direct calls.
#[derive(Serialize)]
struct ApplicationPlanInput<'a> {
    source_rows: &'a [[u8; 32]],
    profile: Option<&'a molt_ir::PgoProfileIR>,
    target: Option<&'a str>,
    module_context: Option<&'a NativeBackendModuleContext>,
    app_callable_manifest: Option<&'a molt_backend::passes::AppCallableManifest>,
    module_registry: Option<&'a ModuleRegistryIR>,
    code_slots: &'a CodeSlotBindings,
    environment: &'a NativeCodegenEnvironment,
    batch_size: usize,
    batch_ops_budget: usize,
}

/// A plan owns the late-TIR facts of its program, then an ordered list of
/// existing object commitments. A missing constituent falls through to the
/// normal compiler, where every surviving object is still reusable. Old
/// records and objects retire independently.
pub(super) struct ApplicationPlanRecord {
    key: String,
    store: CompilationCache,
}

impl ApplicationPlanRecord {
    pub(super) fn new(
        cache: &NativeObjectCache,
        ir: &SimpleIR,
        options: &NativeApplicationArtifactOptions<'_>,
        environment: &NativeCodegenEnvironment,
        batch_size: usize,
        batch_ops_budget: usize,
    ) -> io::Result<Self> {
        // Every option requires an explicit decision here. Artifact kind and
        // stdlib selection already acted on the admitted IR and routed this
        // request to the batch archive producer. The store and log sink cannot
        // affect that producer's objects.
        let NativeApplicationArtifactOptions {
            environment: _,
            resources: _,
            #[cfg(molt_backend_daemon)]
                terminal_batch_cache: _,
            object_cache: _,
            code_slots,
            native_output_kind: _,
            target_triple,
            stdlib_split_enabled: _,
            app_callable_manifest,
            log_prefix: _,
            module_registry,
            module_context,
            source_facts,
        } = options;
        let table = molt_ir::FunctionTable::of(&ir.functions);
        let source_rows = ir
            .functions
            .iter()
            .enumerate()
            .map(|(index, function)| {
                source_facts
                    .as_ref()
                    .and_then(|rows| rows[index].contract)
                    .map_or_else(
                        || FunctionIrContractDigest::of(function, &table),
                        |contract| Ok(contract.portable()),
                    )
                    .map(|digest| *digest.as_bytes())
            })
            .collect::<Result<Vec<_>, _>>()
            .map_err(io::Error::other)?;
        let key = cache.application_plan_key(&ApplicationPlanInput {
            source_rows: &source_rows,
            profile: ir.profile.as_ref(),
            target: *target_triple,
            module_context: module_context.as_ref(),
            app_callable_manifest: app_callable_manifest.as_ref(),
            module_registry: module_registry.as_ref(),
            code_slots,
            environment,
            batch_size,
            batch_ops_budget,
        })?;
        Ok(Self {
            key,
            store: cache.application_plan_store(options.environment, &options.resources.product),
        })
    }

    pub(super) fn reuse(
        &mut self,
        environment: &BackendEnvironment,
        pools: &molt_backend::tir::pipeline_cache::CompileThreadPools,
        cache: &NativeObjectCache,
        output_path: &Path,
        function_count: usize,
        log_prefix: &str,
    ) -> io::Result<Option<NativeApplicationArtifactResult>> {
        let Some(bytes) = self.store.get(&self.key) else {
            return Ok(None);
        };
        let invalid = || io::Error::other("invalid native application archive plan");
        let (late_tir, keys) = bytes
            .split_first_chunk::<{ LateTirFacts::ENCODED_LEN }>()
            .ok_or_else(invalid)?;
        let late_tir = LateTirFacts::from_bytes(late_tir).ok_or_else(invalid)?;
        let (keys, remainder) = keys.as_chunks::<32>();
        if keys.is_empty() || !remainder.is_empty() {
            return Err(invalid());
        }
        let objects = pools
            .map(environment, keys, |key| cache.admit(key))
            .into_iter()
            .collect::<io::Result<Option<Vec<_>>>>()?;
        let Some(objects) = objects else {
            return Ok(None);
        };
        let (objects, origins): (Vec<_>, Vec<_>) = objects.into_iter().unzip();
        let output = super::super::super::write_native_archive_objects(output_path, &objects)?;
        eprintln!(
            "{log_prefix}: application archive plan reuse ({} objects, no terminal TIR preparation)",
            keys.len()
        );
        Ok(Some(NativeApplicationArtifactResult {
            function_count,
            batch_count: keys.len(),
            codegen: crate::backend_process::origin::CodegenOrigin::NativeWorkers {
                workers: origins,
            },
            output,
            late_tir,
        }))
    }

    pub(super) fn publish(&mut self, keys: &[[u8; 32]], late_tir: LateTirFacts) -> io::Result<()> {
        assert!(!keys.is_empty(), "a native archive has at least one object");
        let record = [&late_tir.to_bytes()[..], keys.as_flattened()].concat();
        match self.store.put(&self.key, &record) {
            Ok(()) => Ok(()),
            Err(CompilationCacheWriteError::Integrity(error)) => Err(io::Error::other(error)),
            Err(CompilationCacheWriteError::Unavailable(error)) => {
                eprintln!("MOLT_CACHE: native application archive plan unavailable: {error}");
                Ok(())
            }
        }
    }
}
