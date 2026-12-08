mod application;
mod archive;
mod batching;
mod temp;
mod worker;

pub(crate) use application::compile_native_application_artifact_to_path;
pub(crate) use archive::{
    MappedObject, validate_native_archive_file, validate_native_object_bytes,
    write_native_archive_bytes, write_native_archive_objects,
};
pub(crate) use batching::{
    ExternalFunctionDeclarations, NativeApplicationArtifactOptions,
    NativeApplicationArtifactResult, NativeBatchInput, NativeBatchJobSpec, NativeBatchObjectJob,
    append_referenced_external_declarations, batch_external_function_names,
    external_function_declarations, release_native_backend_batch_memory_to_os,
    resolved_batch_op_budget_limit, resolved_batch_size_limit, stable_native_batches,
};
pub(crate) use temp::{create_native_batch_temp_dir, finish_native_batch_temp_dir};
#[cfg(test)]
pub(crate) use temp::{
    preserve_native_batch_worker_failure_artifacts, remove_native_batch_temp_dir,
};
pub(crate) use worker::{
    NativeWorkerOrigin, NativeWorkerReceipt, WorkerAdmission, compile_native_batch_object_job_file,
    run_native_batch_worker_with_failure_artifacts,
};
