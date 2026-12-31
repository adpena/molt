use molt_backend::SimpleIR;

use super::super::NativeApplicationArtifactOptions;

pub(crate) fn prepare_native_application_ir(
    ir: &mut SimpleIR,
    options: &NativeApplicationArtifactOptions<'_>,
) -> std::io::Result<()> {
    // One admission and application sequence for direct backend runs, daemon
    // requests and the development JIT runner.
    molt_backend::prepare_native_application_ir(
        options.environment,
        ir,
        options.module_registry.as_ref(),
        options.app_callable_manifest.as_ref(),
        &options.code_slots,
        options.stdlib_split_enabled,
    )
    .map_err(|error| std::io::Error::new(std::io::ErrorKind::InvalidInput, error))
}

pub(crate) fn native_application_function_count(ir: &SimpleIR) -> usize {
    ir.functions.iter().filter(|func| !func.is_extern).count()
}
