use crate::backend_process::origin::EmittedArtifact;
use std::io;
use std::path::Path;

use molt_backend::SimpleIR;
use molt_ir::runtime_callable_symbols::RuntimeCallableSymbols;

use super::super::NativeApplicationArtifactOptions;

/// One relocatable object: the route of an explicit object output.
pub(crate) fn compile_native_application_object_to_path(
    ir: SimpleIR,
    output_path: &Path,
    mut options: NativeApplicationArtifactOptions<'_>,
    function_count: usize,
) -> io::Result<EmittedArtifact> {
    let mut backend = options
        .resources
        .object_compiler(options.environment, options.target_triple);
    backend.require_fresh_emission = options.resources.emission_scope.wire().is_some();
    if options.stdlib_split_enabled {
        backend.skip_shared_stdlib_partition = true;
    }
    backend.app_callable_manifest = options.app_callable_manifest.take();
    backend.module_registry = options.module_registry.take();
    backend.code_slots = Some(options.code_slots);
    backend.final_program = std::mem::take(&mut options.final_program);
    if let Some(module_context) = options.module_context.take() {
        backend.set_module_context(module_context);
    }
    // Emission has no refusal for a runtime that the request does not admit.
    RuntimeCallableSymbols::try_capture(&backend.environment)
        .map_err(|error| io::Error::new(io::ErrorKind::InvalidInput, error.to_string()))?;
    let object = backend.compile_checked(ir).map_err(io::Error::other)?;
    let artifact = EmittedArtifact::write_object(output_path, object)?;
    eprintln!(
        "Successfully compiled to {} ({} functions)",
        output_path.display(),
        function_count
    );
    Ok(artifact)
}
