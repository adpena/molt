use molt_ir::backend_environment::BackendEnvironment;
use std::io;
use std::time::Instant;

use molt_backend::tir::pipeline_cache::CompileThreadPools;
use molt_backend::{NativeBackendModuleContext, SimpleIR};

use super::super::super::native_batch::{
    MappedObject, NativeBatchObjectJob, NativeWorkerOrigin,
    append_referenced_external_declarations, batch_external_function_names,
    create_native_batch_temp_dir, finish_native_batch_temp_dir,
    release_native_backend_batch_memory_to_os, run_native_batch_worker_with_failure_artifacts,
};
use super::super::publish::{NativeObjectCache, StdlibArchiveProvenance};
use super::plan::{StdlibBatchPlan, log_stdlib_batch, stdlib_batch_ops_budget};
use molt_ir::content_digest::bytes_to_lower_hex;

/// One closed constituent job, its input key when reuse is active, and the
/// batch's function and operation counts for the progress log.
struct PlannedBatch {
    job: NativeBatchObjectJob,
    key: Option<[u8; 32]>,
    functions: usize,
    ops: usize,
}

/// The closed, hashed constituent jobs of one stdlib archive, in member order.
/// Planning compiles nothing; it fixes the archive's content identity.
pub(crate) struct PlannedStdlibArchive {
    batches: Vec<PlannedBatch>,
}

pub(super) fn plan_batched_stdlib_cache_archive(
    environment: &BackendEnvironment,
    pools: &CompileThreadPools,
    plan: StdlibBatchPlan,
    profile: Option<molt_backend::PgoProfileIR>,
    target_triple: Option<&str>,
    cache: Option<&NativeObjectCache>,
) -> io::Result<PlannedStdlibArchive> {
    // Batches are independent. Each one closes its job and hashes it on the
    // request's pool; results keep batch order.
    let codegen_environment =
        molt_ir::backend_environment::NativeCodegenEnvironment::capture(environment)?;
    let batches = pools
        .map(environment, plan.batches, |batch_funcs| {
            let functions = batch_funcs.len();
            let ops = batch_funcs.iter().map(|f| f.ops.len()).sum::<usize>();
            let mut ir = SimpleIR {
                functions: batch_funcs,
                profile: profile.clone(),
            };
            append_referenced_external_declarations(
                &mut ir.functions,
                &plan.external_function_declarations,
            );
            let external_function_names = batch_external_function_names(&ir.functions);
            let job = NativeBatchObjectJob {
                ir: ir.into(),
                code_slots: None,
                module_context: NativeBackendModuleContext::default(),
                codegen_environment: codegen_environment.clone(),
                target_triple: target_triple.map(str::to_owned),
                emit_app_callable_resolver: false,
                app_callable_manifest: None,
                external_function_names,
                module_registry: None,
            }
            .close_dependencies(&plan.module_context);
            let key = cache.map(|cache| cache.input_key(&job)).transpose()?;
            Ok::<_, io::Error>(PlannedBatch {
                job,
                key,
                functions,
                ops,
            })
        })
        .into_iter()
        .collect::<io::Result<Vec<_>>>()?;
    drop(plan.module_context);
    drop(plan.external_function_declarations);
    Ok(PlannedStdlibArchive { batches })
}

impl PlannedStdlibArchive {
    /// The content key of the archive these constituents assemble, when every
    /// constituent has an input key (reuse is active).
    pub(crate) fn archive_key(&self) -> Option<[u8; 32]> {
        let keys = self
            .batches
            .iter()
            .map(|batch| batch.key)
            .collect::<Option<Vec<_>>>()?;
        Some(NativeObjectCache::archive_key(&keys))
    }

    /// Restore or compile every constituent and hand the ordered objects to
    /// `publish`, which assembles the archive.
    pub(crate) fn assemble(
        self,
        environment: &std::sync::Arc<BackendEnvironment>,
        resources: &crate::backend_process::BackendResources,
        log_prefix: &str,
        cache: Option<&NativeObjectCache>,
        publish: impl FnOnce(&[MappedObject], &StdlibArchiveProvenance) -> io::Result<()>,
    ) -> io::Result<()> {
        self.assemble_with_worker(
            environment,
            resources,
            log_prefix,
            cache,
            publish,
            |job, name, output| {
                run_native_batch_worker_with_failure_artifacts(
                    environment,
                    resources,
                    "native stdlib batch worker",
                    job,
                    name,
                    output,
                    cache.and_then(NativeObjectCache::worker_observation),
                )
            },
        )
    }

    fn assemble_with_worker(
        self,
        environment: &std::sync::Arc<BackendEnvironment>,
        resources: &crate::backend_process::BackendResources,
        log_prefix: &str,
        cache: Option<&NativeObjectCache>,
        publish: impl FnOnce(&[MappedObject], &StdlibArchiveProvenance) -> io::Result<()>,
        worker: impl Fn(NativeBatchObjectJob, &str, &std::path::Path) -> io::Result<NativeWorkerOrigin>
        + Sync
        + Send,
    ) -> io::Result<()> {
        if cache.is_none() {
            eprintln!(
                "{log_prefix}: stdlib object reuse inactive (no compiler manifest or explicit compilation diagnostics)"
            );
        }
        let content_key = cache
            .and_then(|_| self.archive_key())
            .map(|key| bytes_to_lower_hex(&key));
        release_native_backend_batch_memory_to_os();
        let stdlib_tmp_dir = create_native_batch_temp_dir(resources)?;
        let compile_result = (|| -> io::Result<()> {
            let total = self.batches.len();
            let started = Instant::now();
            // Each batch maps its admitted cached object or streams its job to
            // a worker, on the request's pool. Results keep batch order; the
            // lowest-index failure is reported.
            let batches: Vec<(usize, PlannedBatch)> =
                self.batches.into_iter().enumerate().collect();
            let specs = resources
                .thread_pools
                .map(environment, batches, |(index, batch)| {
                    log_stdlib_batch(
                        log_prefix,
                        index,
                        total,
                        batch.functions,
                        batch.ops,
                        stdlib_batch_ops_budget(environment),
                    );
                    if let (Some(cache), Some(input)) = (cache, &batch.key)
                        && let Some((object, origin)) = cache.admit(input)?
                    {
                        return Ok(Constituent::Reused(object, origin));
                    }
                    // The job is self-contained and hashed above; the worker reads
                    // it from stdin, and only a failure writes it to disk for replay.
                    let object_path = stdlib_tmp_dir.join(format!("batch_{index}.o"));
                    eprintln!(
                        "{log_prefix}: compiling stdlib object miss {}/{}",
                        index + 1,
                        total
                    );
                    let origin =
                        worker(batch.job, &format!("batch_{index}.msgpack"), &object_path)?;
                    // A constituent is independently closed and verified. Publish
                    // it before waiting for sibling jobs, so a failed or cancelled
                    // archive build retains completed work for the next request.
                    // Only the complete ordered collection can publish an archive.
                    let origin = match (cache, batch.key) {
                        (Some(cache), Some(key)) => cache.publish(&key, &object_path, &origin)?,
                        _ => origin,
                    };
                    Ok::<_, io::Error>(Constituent::Emitted {
                        path: object_path,
                        origin,
                    })
                })
                .into_iter()
                .collect::<io::Result<Vec<_>>>()?;
            release_native_backend_batch_memory_to_os();
            let hits = specs
                .iter()
                .filter(|spec| matches!(spec, Constituent::Reused(..)))
                .count();
            let reused_bytes = specs
                .iter()
                .map(|spec| match spec {
                    Constituent::Reused(object, _) => object.len(),
                    Constituent::Emitted { .. } => 0,
                })
                .sum::<u64>();
            let compile_elapsed = started.elapsed();
            let cache_started = Instant::now();
            // Constituent publication already completed under each key's
            // existing lock. Map outputs in archive member order.
            let emitted_bytes = specs
                .iter()
                .map(|spec| match spec {
                    Constituent::Reused(..) => Ok(0),
                    Constituent::Emitted { path, .. } => Ok(std::fs::metadata(path)?.len()),
                })
                .sum::<io::Result<u64>>()?;
            let constituents = resources
                .thread_pools
                .map(environment, specs, |spec| match spec {
                    Constituent::Reused(object, origin) => Ok((object, origin)),
                    Constituent::Emitted { path, origin } => {
                        Ok((MappedObject::file(&path)?, origin))
                    }
                })
                .into_iter()
                .collect::<io::Result<Vec<_>>>()?;
            let (objects, origins): (Vec<_>, Vec<_>) = constituents.into_iter().unzip();
            let cache_elapsed = cache_started.elapsed();
            let publication_started = Instant::now();
            // Completed objects stay mapped until assembly and its short cache
            // lock finish. No archive-sized intermediate copy.
            let provenance = StdlibArchiveProvenance {
                content_key,
                workers: origins,
            };
            publish(&objects, &provenance)?;
            drop(objects);
            eprintln!(
                "{log_prefix}: stdlib object reuse: {} hits, {} misses, {} reused bytes, {} emitted bytes; restore/compile/constituent publication {:?}, map {:?}, archive publication {:?}",
                hits,
                total - hits,
                reused_bytes,
                emitted_bytes,
                compile_elapsed,
                cache_elapsed,
                publication_started.elapsed(),
            );
            Ok(())
        })();
        finish_native_batch_temp_dir(
            &stdlib_tmp_dir,
            "native stdlib batch temp dir",
            compile_result,
        )
    }
}

enum Constituent {
    /// An admitted cache generation, mapped in place.
    Reused(MappedObject, NativeWorkerOrigin),
    /// A worker's private output, published under its input key when present.
    Emitted {
        path: std::path::PathBuf,
        origin: NativeWorkerOrigin,
    },
}

#[cfg(test)]
#[path = "batched_tests.rs"]
mod tests;
