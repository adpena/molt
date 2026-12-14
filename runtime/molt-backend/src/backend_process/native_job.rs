#[cfg(feature = "native-backend")]
use molt_ir::backend_environment::{BackendEnv, BackendEnvironment};
#[cfg(feature = "native-backend")]
use std::path::Path;

#[cfg(feature = "native-backend")]
use crate::backend_process::{NativeTargetOptions, shared_stdlib_archive_path_from_env};

#[cfg(feature = "native-backend")]
use super::native_batch::compile_native_application_artifact_to_path;
#[cfg(feature = "native-backend")]
use super::prepared_link::PreparedProgram;
use super::protocol::{DaemonJobRequest, DaemonJobTarget};
#[cfg(molt_backend_daemon)]
use super::shared_stdlib_cache::RetainedStdlibSource;
#[cfg(feature = "native-backend")]
use super::shared_stdlib_cache::{NativeStdlibCachePrepare, prepare_native_application_artifact};

pub(crate) enum CompiledJobOutput {
    #[cfg(feature = "native-backend")]
    WrittenToPath(crate::backend_process::origin::EmittedArtifact),
}

/// A job's target with the environment it compiles under resolved. A native
/// job may link a shared stdlib archive, which its output kind must admit,
/// and writes its artifact itself; the daemon writes WASM bytes for its job.
pub(crate) enum ResolvedJobTarget {
    #[cfg(feature = "native-backend")]
    Native {
        options: NativeTargetOptions,
        stdlib_archive_path: Option<String>,
        output_path: String,
    },
}

impl ResolvedJobTarget {
    pub(crate) fn resolve(
        environment: &BackendEnvironment,
        job: &DaemonJobRequest,
    ) -> Result<Self, String> {
        match &job.target {
            #[cfg(feature = "native-backend")]
            DaemonJobTarget::Native(options) => {
                let stdlib_archive_path = shared_stdlib_archive_path_from_env(environment)
                    .map_err(|error| error.to_string())?;
                options.output_kind.validate_shared_stdlib(
                    stdlib_archive_path.is_some(),
                    options.target_triple.as_deref(),
                )?;
                Ok(Self::Native {
                    options: options.clone(),
                    stdlib_archive_path,
                    output_path: job.output.clone(),
                })
            }
        }
    }

    /// Whether the in-memory artifact cache may serve and keep this job's
    /// output. Requested compilation diagnostics must run the compiler, and a
    /// shared stdlib archive must still match the cache key it was built for.
    #[cfg(molt_backend_daemon)]
    pub(crate) fn memory_cache_allowed(&self, environment: &BackendEnvironment) -> bool {
        if environment.compilation_diagnostics_requested() {
            return false;
        }
        match self {
            #[cfg(feature = "native-backend")]
            Self::Native {
                stdlib_archive_path: Some(stdlib_archive_path),
                ..
            } => super::shared_stdlib_cache::shared_stdlib_cache_matches(
                Path::new(stdlib_archive_path),
                environment
                    .var(BackendEnv::MOLT_STDLIB_CACHE_KEY)
                    .ok()
                    .as_deref(),
                environment
                    .var(BackendEnv::MOLT_STDLIB_CACHE_MANIFEST)
                    .ok()
                    .as_deref(),
                None,
            ),
            #[cfg(feature = "native-backend")]
            Self::Native {
                stdlib_archive_path: None,
                ..
            } => true,
        }
    }

    #[cfg(feature = "native-backend")]
    pub(crate) fn compile(
        self,
        environment: &std::sync::Arc<BackendEnvironment>,
        document: molt_backend::BackendIrDocument,
        log_prefix: &str,
        resources: &super::BackendResources,
    ) -> Result<CompiledJobOutput, String> {
        self.compile_program(
            environment,
            PreparedProgram::Materialized(Box::new(document)),
            log_prefix,
            resources,
            #[cfg(molt_backend_daemon)]
            None,
        )
    }

    #[cfg(molt_backend_daemon)]
    pub(crate) fn compile_prepared(
        self,
        environment: &std::sync::Arc<BackendEnvironment>,
        document: PreparedProgram,
        log_prefix: &str,
        resources: &super::BackendResources,
        resident: &super::daemon::DaemonCache,
        retained_stdlib: &mut RetainedStdlibSource,
    ) -> Result<CompiledJobOutput, String> {
        self.compile_program(
            environment,
            document,
            log_prefix,
            resources,
            Some((resident, retained_stdlib)),
        )
    }

    #[cfg(feature = "native-backend")]
    fn compile_program(
        self,
        environment: &std::sync::Arc<BackendEnvironment>,
        document: PreparedProgram,
        log_prefix: &str,
        resources: &super::BackendResources,
        #[cfg(molt_backend_daemon)] resident: Option<(
            &super::daemon::DaemonCache,
            &mut RetainedStdlibSource,
        )>,
    ) -> Result<CompiledJobOutput, String> {
        match self {
            #[cfg(feature = "native-backend")]
            Self::Native {
                options,
                stdlib_archive_path,
                output_path,
            } => {
                let expected_stdlib_cache_key =
                    environment.var(BackendEnv::MOLT_STDLIB_CACHE_KEY).ok();
                let expected_stdlib_cache_manifest =
                    environment.var(BackendEnv::MOLT_STDLIB_CACHE_MANIFEST).ok();
                let entry_module = environment
                    .var(BackendEnv::MOLT_ENTRY_MODULE)
                    .unwrap_or_else(|_| "__main__".to_string());
                let have_entry_module = environment.get(BackendEnv::MOLT_ENTRY_MODULE).is_some();
                let explicit_stdlib_modules = molt_backend::stdlib_modules_from_env(environment)
                    .map_err(|error| error.to_string())?;
                let mut request = NativeStdlibCachePrepare {
                    environment,
                    resources,
                    native_output_kind: options.output_kind,
                    target_triple: options.target_triple.as_deref(),
                    stdlib_archive_path: stdlib_archive_path.as_deref(),
                    expected_cache_key: expected_stdlib_cache_key.as_deref(),
                    expected_cache_manifest: expected_stdlib_cache_manifest.as_deref(),
                    have_entry_module,
                    entry_module: &entry_module,
                    explicit_stdlib_modules: explicit_stdlib_modules.as_ref(),
                    log_prefix,
                    module_registry: None,
                    code_slots: Default::default(),
                };
                let (ir, compile_options) = match document {
                    PreparedProgram::Materialized(document) => {
                        let molt_backend::BackendIrDocument {
                            mut ir,
                            module_registry,
                            code_slots,
                        } = *document;
                        request.module_registry = module_registry;
                        request.code_slots = code_slots;
                        let options = prepare_native_application_artifact(&mut ir, request)
                            .map_err(|error| error.to_string())?;
                        (ir, options)
                    }
                    #[cfg(molt_backend_daemon)]
                    PreparedProgram::Addressed(document) => {
                        let (resident, retained_stdlib) =
                            resident.expect("addressed job has resident custody");
                        let (ir, mut options) =
                            super::shared_stdlib_cache::prepare_addressed_native_application(
                                *document,
                                request,
                                resident,
                                retained_stdlib,
                            )
                            .map_err(|error| error.to_string())?;
                        options.terminal_batch_cache = Some(resident);
                        (ir, options)
                    }
                };

                let emitted = compile_native_application_artifact_to_path(
                    ir,
                    Path::new(&output_path),
                    compile_options,
                )
                .map_err(|err| format!("failed to compile native application artifact: {err}"))?;
                Ok(CompiledJobOutput::WrittenToPath(
                    crate::backend_process::origin::EmittedArtifact {
                        output: emitted.output,
                        codegen: emitted.codegen,
                        late_tir: emitted.late_tir,
                    },
                ))
            }
        }
    }
}
