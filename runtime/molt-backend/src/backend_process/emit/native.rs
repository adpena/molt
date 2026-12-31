use molt_backend::SimpleIR;
use molt_ir::backend_environment::BackendEnv;
use std::io;
use std::path::Path;

use super::super::native_batch::compile_native_application_artifact_to_path;
use super::super::shared_stdlib_cache::{
    NativeStdlibCachePrepare, prepare_native_application_artifact,
};

pub(super) fn emit_native_target(
    mut ir: SimpleIR,
    callables: Option<molt_backend::passes::AppCallableManifest>,
    module_registry: Option<molt_backend::ModuleRegistryIR>,
    code_slots: molt_ir::code_slots::CodeSlotBindings,
    output_file: &str,
    target_triple: Option<&str>,
    native_output_kind: super::super::NativeArtifactKind,
    final_program: molt_ir::tir::final_program::FinalDestination,
    resources: &super::super::BackendResources,
) -> io::Result<crate::backend_process::origin::EmittedArtifact> {
    let environment = &resources.environment;
    let stdlib_archive_path = super::super::shared_stdlib_archive_path_from_env(environment)?;
    let expected_stdlib_cache_key = environment.var(BackendEnv::MOLT_STDLIB_CACHE_KEY).ok();
    let expected_stdlib_cache_manifest =
        environment.var(BackendEnv::MOLT_STDLIB_CACHE_MANIFEST).ok();
    let have_entry_module = environment.get(BackendEnv::MOLT_ENTRY_MODULE).is_some();
    let entry_module = environment
        .var(BackendEnv::MOLT_ENTRY_MODULE)
        .unwrap_or_else(|_| "__main__".to_string());
    let explicit_stdlib_modules = molt_backend::stdlib_modules_from_env(environment)
        .map_err(|err| io::Error::new(io::ErrorKind::InvalidInput, err))?;
    let mut compile_options = prepare_native_application_artifact(
        &mut ir,
        NativeStdlibCachePrepare {
            environment,
            resources,
            native_output_kind,
            target_triple,
            stdlib_archive_path: stdlib_archive_path.as_deref(),
            expected_cache_key: expected_stdlib_cache_key.as_deref(),
            expected_cache_manifest: expected_stdlib_cache_manifest.as_deref(),
            have_entry_module,
            entry_module: &entry_module,
            explicit_stdlib_modules: explicit_stdlib_modules.as_ref(),
            log_prefix: "MOLT_BACKEND",
            module_registry,
            code_slots,
        },
    )?;
    compile_options.final_program = final_program;
    if callables.is_some() {
        compile_options.app_callable_manifest = callables;
    }

    compile_native_application_artifact_to_path(ir, Path::new(output_file), compile_options)
}
