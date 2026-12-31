use crate::backend_process::origin::EmittedArtifact;
use std::io;
use std::path::Path;

use molt_backend::SimpleIR;

use super::super::config::{DEFAULT_BACKEND_BATCH_OP_BUDGET, DEFAULT_BACKEND_BATCH_SIZE};
use super::{
    NativeApplicationArtifactOptions, resolved_batch_op_budget_limit, resolved_batch_size_limit,
};

mod batched;
mod ir;
mod single;

pub(crate) fn compile_native_application_artifact_to_path(
    mut ir: SimpleIR,
    output_path: &Path,
    mut options: NativeApplicationArtifactOptions<'_>,
) -> io::Result<EmittedArtifact> {
    options
        .native_output_kind
        .validate_shared_stdlib(options.stdlib_split_enabled, options.target_triple)
        .map_err(|error| io::Error::new(io::ErrorKind::InvalidInput, error))?;
    if options.stdlib_split_enabled && options.app_callable_manifest.is_none() {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "stdlib-split native application archive requires a full-set app callable manifest",
        ));
    }

    ir::prepare_native_application_ir(&mut ir, &options)?;
    let function_count = ir::native_application_function_count(&ir);
    // The output kind alone picks the route. This function gives an archive
    // the same partition into objects with and without an object cache. The
    // cache is absent for a request with no stdlib archive path or manifest,
    // for a requested compilation diagnostic, and for a revoked or mismatched
    // backend product (`NativeObjectCache::for_archive` and its one caller).
    if options.native_output_kind == crate::backend_process::NativeArtifactKind::Object {
        return single::compile_native_application_object_to_path(
            ir,
            output_path,
            options,
            function_count,
        );
    }

    if options.final_program.file.is_some() || options.final_program.library.is_some() {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "an archive has no library and no file of its final program",
        ));
    }
    let batch_size = resolved_batch_size_limit(options.environment, DEFAULT_BACKEND_BATCH_SIZE);
    let batch_ops_budget =
        resolved_batch_op_budget_limit(options.environment, DEFAULT_BACKEND_BATCH_OP_BUDGET);
    batched::compile_batched_native_application_archive_to_path(
        ir,
        output_path,
        &mut options,
        function_count,
        batch_size,
        batch_ops_budget,
    )
}
