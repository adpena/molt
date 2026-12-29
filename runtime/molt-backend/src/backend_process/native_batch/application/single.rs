use crate::backend_process::origin::EmittedArtifact;
use std::io;
use std::path::Path;

use molt_backend::SimpleIR;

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
    if let Some(module_context) = options.module_context.take() {
        backend.set_module_context(module_context);
    }
    let (obj_output, standalone_key) = backend.compile_standalone(ir)?;
    let artifact = EmittedArtifact::write_object(output_path, obj_output, standalone_key)?;
    eprintln!(
        "Successfully compiled to {} ({} functions)",
        output_path.display(),
        function_count
    );
    Ok(artifact)
}
