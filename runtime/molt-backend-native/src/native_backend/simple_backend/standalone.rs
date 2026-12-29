//! Reuse a complete application object after admission and before IR passes.
//! Split programs and workers have their own constituent and linkage owners.

use super::backend_selection::NativeCodegenBackend;
use super::{CompileOutput, NativeProgramScope, SimpleBackend, SimpleIR};
use molt_ir::backend_environment::{BackendEnv, BackendEnvironment};
use molt_ir::backend_product::BackendProductContext;
use molt_ir::content_digest::{CompilationCacheKey, bytes_to_lower_hex};
use molt_ir::ir::ResolvedFunctionIrContract;
use molt_ir::runtime_callable_symbols::RuntimeCallableSymbols;
use molt_tir::tir::cache::{CompilationCache, CompilationCacheWriteError};
use molt_tir::tir::pipeline_cache::{LateTirFacts, TirCacheLocation};
use std::io;

struct ApplicationObject {
    store: CompilationCache,
    key: [u8; 32],
}

impl SimpleBackend {
    /// The standalone application owner supplies the complete program. The
    /// caller still validates sources and publishes to its own destination.
    pub fn compile_standalone(
        self,
        mut ir: SimpleIR,
    ) -> io::Result<(CompileOutput, Option<[u8; 32]>)> {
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
            && let Some(hit) = Self::restore_standalone(&mut entry.store, &entry.key)?
        {
            return Ok((hit, Some(entry.key)));
        }
        let mut output = self
            .compile_selected(ir, backend)
            .map_err(io::Error::other)?;
        let persisted = match action {
            Some(entry) => entry.publish(&mut output)?,
            None => None,
        };
        Ok((output, persisted))
    }

    fn application_object(
        &self,
        ir: &SimpleIR,
        backend: NativeCodegenBackend,
    ) -> io::Result<Option<ApplicationObject>> {
        let (Some(slots), Some(registry)) = (&self.code_slots, &self.module_registry) else {
            return Ok(None);
        };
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
        {
            return Ok(None);
        }
        let Some((store, mut key)) = Self::standalone_action(
            &self.environment,
            &self.product,
            b"molt-whole-cranelift-object-v1",
        )?
        else {
            return Ok(None);
        };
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
            key: key.finish_bytes(),
        }))
    }

    fn standalone_action(
        environment: &BackendEnvironment,
        context: &BackendProductContext,
        domain: &[u8],
    ) -> io::Result<Option<(CompilationCache, CompilationCacheKey)>> {
        if super::compile_driver::backend_timing_enabled(environment)
            || environment.compilation_diagnostics_requested()
            || environment.is_set(BackendEnv::MOLT_STDLIB_OBJ)
            || !environment.is_set(BackendEnv::MOLT_CACHE)
        {
            return Ok(None);
        }
        let Some(product) = context
            .loaded()
            .map_err(|e| io::Error::other(e.to_string()))?
        else {
            return Ok(None);
        };
        let Some(store) = CompilationCache::open_backend_namespace(environment, context) else {
            return Ok(None);
        };
        let mut key = CompilationCacheKey::new(domain);
        key.precomputed_digest_field(b"producer", product.identity());
        // Request identity binds the admitted callable SHA and semantic settings.
        key.precomputed_digest_field(b"request", environment.semantic_identity().as_bytes());

        Ok(Some((store, key)))
    }

    /// Probe before lowering without instantiating a compiler. The request
    /// binds all raw native settings, even invalid ones. Only successful
    /// whole-program Cranelift emission supplies a record. For a host object
    /// the loaded product fixes the triple and defaults. Native tuning adds
    /// Cranelift's detected CPU features, the only machine-dependent input.
    pub fn image_action(
        environment: &BackendEnvironment,
        context: &BackendProductContext,
    ) -> io::Result<Option<(CompilationCache, CompilationCacheKey)>> {
        let Ok(portable) = crate::try_native_codegen_portable(environment) else {
            return Ok(None);
        };
        let Some((store, mut key)) =
            Self::standalone_action(environment, context, b"molt-sealed-image-object-v1")?
        else {
            return Ok(None);
        };
        if !portable {
            use cranelift_codegen::settings;
            let Ok(builder) = cranelift_native::builder() else {
                return Ok(None);
            };
            let Ok(host) = builder.finish(settings::Flags::new(settings::builder())) else {
                return Ok(None);
            };
            for flag in host.isa_flags() {
                key.field(flag.name.as_bytes(), flag.value_string().as_bytes());
            }
        }
        Ok(Some((store, key)))
    }

    /// The caller supplies a complete application key obtained after admission.
    /// An evicted object leaves no authority to emit from the image record.
    pub fn restore_standalone(
        store: &mut CompilationCache,
        address: &[u8; 32],
    ) -> io::Result<Option<CompileOutput>> {
        let key = bytes_to_lower_hex(address);
        let Some(bytes) = store.get(&key) else {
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
            reused_object_key: Some(key),
            late_tir: Some(facts),
        }))
    }
}

impl ApplicationObject {
    fn publish(mut self, output: &mut CompileOutput) -> io::Result<Option<[u8; 32]>> {
        let facts = output.late_tir.expect("standalone objects carry late TIR");
        let size = output.bytes.len();
        output.bytes.extend_from_slice(&facts.to_bytes());
        let result = self
            .store
            .put(&bytes_to_lower_hex(&self.key), &output.bytes);
        output.bytes.truncate(size);
        match result {
            Ok(()) => Ok(Some(self.key)),
            Err(CompilationCacheWriteError::Integrity(problem)) => Err(io::Error::other(problem)),
            Err(CompilationCacheWriteError::Unavailable(problem)) => {
                eprintln!("MOLT_CACHE: standalone object cache unavailable: {problem}");
                Ok(None)
            }
        }
    }
}
