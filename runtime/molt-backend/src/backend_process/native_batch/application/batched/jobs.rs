use std::io;
use std::path::Path;

use molt_backend::NativeBackendModuleContext;
use molt_ir::backend_environment::NativeCodegenEnvironment;

use super::super::super::{
    NativeApplicationArtifactOptions, NativeBatchInput, NativeBatchJobSpec, NativeBatchObjectJob,
    batch_external_function_names,
};
use super::plan::NativeApplicationBatchPlan;
use super::run::ApplicationBatchJob;

pub(super) struct PreparedApplicationJobs {
    pub(super) batches: Vec<ApplicationBatchJob>,
    #[cfg(molt_backend_daemon)]
    pub(super) terminal_publications: Vec<([u8; 32], [u8; 32])>,
}

pub(super) fn materialize_native_application_batch_jobs(
    tmp_dir: &Path,
    mut plan: NativeApplicationBatchPlan,
    options: &mut NativeApplicationArtifactOptions<'_>,
    codegen_environment: &NativeCodegenEnvironment,
    batch_ops_budget: usize,
) -> io::Result<PreparedApplicationJobs> {
    let total_batches = plan.batches.len();
    let mut batches = Vec::with_capacity(total_batches);
    #[cfg(molt_backend_daemon)]
    let mut terminal_publications = Vec::new();
    #[cfg(molt_backend_daemon)]
    let mut retained = 0;
    for (batch_idx, batch) in plan.batches.into_iter().enumerate() {
        let batch_funcs = batch.rows;
        let owns_metadata = batch.role.owns_metadata();
        #[cfg(molt_backend_daemon)]
        let terminal_key = if batch.role.can_reuse_terminal_object()
            && let (Some(resident), Some(cache)) =
                (options.terminal_batch_cache, options.object_cache.as_ref())
        {
            let key = ordinary_terminal_batch_input(
                &plan.archive,
                &batch_funcs,
                options.target_triple,
                codegen_environment,
            )
            .ok()
            .map(|input| cache.terminal_application_batch_key(&input))
            .transpose()?;
            if let Some(key) = key
                && let Some(input_key) = resident.native_terminal_batch(key)
                && let Some((object, origin)) = cache.admit(&input_key)?
            {
                plan.archive.discard_retained_batch(&batch_funcs);
                batches.push(ApplicationBatchJob::Retained {
                    key: input_key,
                    object,
                    origin,
                });
                retained += 1;
                continue;
            }
            key
        } else {
            None
        };
        log_native_application_batch(
            options.log_prefix,
            batch_idx,
            total_batches,
            &batch_funcs,
            batch_ops_budget,
        );
        let terminal = plan
            .archive
            .project(batch_funcs)
            .map_err(io::Error::other)?;
        batch
            .role
            .validate_definitions(|entry| terminal.defines_entry(entry))?;
        let external_function_names = batch_external_function_names(&terminal.declarations);
        let batch_path = tmp_dir.join(format!("batch_{batch_idx}.o"));
        let job = NativeBatchObjectJob {
            ir: NativeBatchInput::Terminal { terminal },
            code_slots: owns_metadata.then(|| std::mem::take(&mut options.code_slots)),
            module_context: NativeBackendModuleContext::default(),
            codegen_environment: codegen_environment.clone(),
            target_triple: options.target_triple.map(str::to_owned),
            emit_app_callable_resolver: owns_metadata,
            app_callable_manifest: if owns_metadata {
                options.app_callable_manifest.take()
            } else {
                None
            },
            external_function_names,
            // The resolver-emitting batch owns the module registry blob.
            module_registry: if owns_metadata {
                options.module_registry.take()
            } else {
                None
            },
        }
        .close_dependencies(&plan.archive.linkage);
        let input_key = options
            .object_cache
            .as_ref()
            .map(|cache| cache.input_key(&job))
            .transpose()?;
        #[cfg(molt_backend_daemon)]
        if let (Some(key), Some(input_key)) = (terminal_key, input_key) {
            terminal_publications.push((key, input_key));
        }
        batches.push(ApplicationBatchJob::Build(Box::new(NativeBatchJobSpec {
            input_key,
            job_name: format!("batch_{batch_idx}.msgpack"),
            job,
            object_path: batch_path,
        })));
    }
    #[cfg(molt_backend_daemon)]
    if retained > 0 {
        eprintln!(
            "{}: retained {retained} native application objects before worker job projection",
            options.log_prefix
        );
    }
    Ok(PreparedApplicationJobs {
        batches,
        #[cfg(molt_backend_daemon)]
        terminal_publications,
    })
}

#[cfg(any(test, molt_backend_daemon))]
pub(super) fn ordinary_terminal_batch_input<'a>(
    archive: &'a molt_backend::NativeTerminalArchive,
    rows: &'a [molt_backend::TerminalObjectRow],
    target_triple: Option<&'a str>,
    environment: &'a NativeCodegenEnvironment,
) -> Result<impl serde::Serialize + 'a, String> {
    Ok((
        archive.ordinary_batch_input(rows)?,
        target_triple,
        environment,
    ))
}

fn log_native_application_batch(
    log_prefix: &str,
    batch_idx: usize,
    total_batches: usize,
    batch_funcs: &[molt_backend::TerminalObjectRow],
    batch_ops_budget: usize,
) {
    let batch_ops = batch_funcs
        .iter()
        .fold(0usize, |ops, func| ops.saturating_add(func.operations));
    eprintln!(
        "{log_prefix}: batch {}/{} ({} functions, {} ops / budget {})",
        batch_idx + 1,
        total_batches,
        batch_funcs.len(),
        batch_ops,
        batch_ops_budget
    );
}
