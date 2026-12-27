//! Reuse a complete application object after admission and before IR passes.
//! Split programs and workers have their own constituent and linkage owners.

use super::backend_selection::NativeCodegenBackend;
use super::{CompileOutput, NativeProgramScope, SimpleBackend, SimpleIR};
use molt_ir::backend_environment::BackendEnv;
use molt_ir::content_digest::CompilationCacheKey;
use molt_ir::ir::ResolvedFunctionIrContract;
use molt_ir::runtime_callable_symbols::RuntimeCallableSymbols;
use molt_tir::tir::cache::{CompilationCache, CompilationCacheWriteError};
use molt_tir::tir::pipeline_cache::{LateTirFacts, TirCacheLocation};
use std::io;

struct ApplicationObject {
    store: CompilationCache,
    key: String,
}

impl SimpleBackend {
    /// The standalone application owner supplies the complete program. The
    /// caller still validates sources and publishes to its own destination.
    pub fn compile_standalone(self, mut ir: SimpleIR) -> io::Result<CompileOutput> {
        let backend = self.selected_object_backend();
        self.resolve_and_admit(&mut ir).map_err(io::Error::other)?;
        let symbols = RuntimeCallableSymbols::try_capture(&self.environment)
            .map_err(|error| io::Error::new(io::ErrorKind::InvalidInput, error.to_string()))?;
        let mut action = if symbols
            .admitted()
            .is_some_and(|entries| !entries.is_empty())
        {
            self.application_object(&ir, backend)?
        } else {
            None
        };
        if let Some(entry) = &mut action
            && let Some(hit) = entry.restore()?
        {
            return Ok(hit);
        }
        let mut output = self
            .compile_selected(ir, backend)
            .map_err(io::Error::other)?;
        if let Some(entry) = action {
            entry.publish(&mut output)?;
        }
        Ok(output)
    }

    fn application_object(
        &self,
        ir: &SimpleIR,
        backend: NativeCodegenBackend,
    ) -> io::Result<Option<ApplicationObject>> {
        if backend != NativeCodegenBackend::Cranelift
            || self.program_scope != NativeProgramScope::WholeProgram
            || self.require_fresh_emission
            || self.skip_shared_stdlib_partition
            || !self.emit_app_callable_resolver
            || self.external_program_storage
            || self.app_callable_manifest.is_some()
            || self.module_context.is_some()
            || !self.external_function_names.is_empty()
            || !matches!(self.tir_cache, TirCacheLocation::ProcessRoot)
            || super::compile_driver::backend_timing_enabled(&self.environment)
            || self.environment.compilation_diagnostics_requested()
            || self.environment.is_set(BackendEnv::MOLT_STDLIB_OBJ)
            || !self.environment.is_set(BackendEnv::MOLT_CACHE)
        {
            return Ok(None);
        }
        let (Some(slots), Some(registry)) = (&self.code_slots, &self.module_registry) else {
            return Ok(None);
        };
        let Some(product) = self
            .product
            .loaded()
            .map_err(|e| io::Error::other(e.to_string()))?
        else {
            return Ok(None);
        };
        let Some(store) =
            CompilationCache::open_backend_namespace(&self.environment, &self.product)
        else {
            return Ok(None);
        };
        let mut key = CompilationCacheKey::new(b"molt-whole-cranelift-object-v1");
        key.precomputed_digest_field(b"producer", product.identity());
        // Request identity binds the admitted callable SHA and semantic settings.
        key.precomputed_digest_field(b"request", self.environment.semantic_identity().as_bytes());
        key.digest_field(b"application", |mut out| {
            rmp_serde::encode::write_named(
                &mut out,
                &(self.codegen_identity(), &ir.profile, registry, slots),
            )
            .map_err(|err| err.to_string())
        })
        .map_err(io::Error::other)?;
        let table = molt_ir::FunctionTable::of(&ir.functions);
        for function in &ir.functions {
            ResolvedFunctionIrContract::of(function, &table)
                .map_err(io::Error::other)?
                .add_to_key(&mut key);
        }
        Ok(Some(ApplicationObject {
            store,
            key: key.finish_hex(),
        }))
    }
}

impl ApplicationObject {
    fn restore(&mut self) -> io::Result<Option<CompileOutput>> {
        let Some(bytes) = self.store.get(&self.key) else {
            return Ok(None);
        };
        let Some((object, footer)) = bytes.split_last_chunk::<{ LateTirFacts::ENCODED_LEN }>()
        else {
            return Err(io::Error::other("short standalone object cache entry"));
        };
        let Some(facts) = LateTirFacts::from_bytes(footer).filter(|_| !object.is_empty()) else {
            return Err(io::Error::other("invalid standalone object cache entry"));
        };
        Ok(Some(CompileOutput {
            bytes: object.to_vec(),
            reused_object_key: Some(self.key.clone()),
            late_tir: Some(facts),
        }))
    }

    fn publish(mut self, output: &mut CompileOutput) -> io::Result<()> {
        let facts = output.late_tir.expect("standalone objects carry late TIR");
        let size = output.bytes.len();
        output.bytes.extend_from_slice(&facts.to_bytes());
        let result = self.store.put(&self.key, &output.bytes);
        output.bytes.truncate(size);
        match result {
            Ok(()) => Ok(()),
            Err(CompilationCacheWriteError::Integrity(problem)) => Err(io::Error::other(problem)),
            Err(CompilationCacheWriteError::Unavailable(problem)) => {
                eprintln!("MOLT_CACHE: standalone object cache unavailable: {problem}");
                Ok(())
            }
        }
    }
}
