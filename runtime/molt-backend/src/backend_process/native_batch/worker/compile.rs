#[cfg(test)]
use molt_ir::backend_environment::BackendEnvironment;
use std::{io, path::Path};

use super::super::super::io_limits::write_output_path;
use super::super::batching::NativeBatchObjectJob;
use crate::backend_process::input::content::{ContentIdentity, ContentReader};

/// Worker-owned observation emitted only after complete input decoding and output publication.
#[derive(Clone, Debug, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct NativeWorkerOrigin {
    pub(crate) schema: String,
    pub(crate) process_id: u32,
    pub(crate) scope: Option<String>,
    pub(crate) input: ContentIdentity,
    pub(crate) output: ContentIdentity,
}
/// What a worker hands its parent: the origin provenance keeps, and the
/// worker's own resident peak, which only the parent's admission reads.
#[derive(Debug, serde::Serialize, serde::Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct NativeWorkerReceipt {
    pub(crate) origin: NativeWorkerOrigin,
    pub(crate) resident_peak_bytes: Option<u64>,
}

impl NativeWorkerReceipt {
    /// Measure the peak last, after the job's compile and output publication.
    pub(crate) fn of(origin: NativeWorkerOrigin) -> Self {
        Self {
            origin,
            resident_peak_bytes: molt_host_process::current_process_peak_rss_bytes(),
        }
    }
}

impl NativeWorkerOrigin {
    pub(crate) fn validate(&self) -> io::Result<()> {
        let digest = |value: &str| {
            value.len() == 64
                && value
                    .bytes()
                    .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
        };
        if self.schema != "molt.native-worker-origin.v2"
            || self.process_id == 0
            || self.scope.as_deref().is_some_and(|scope| !digest(scope))
            || self.input.size == 0
            || self.output.size == 0
            || !digest(&self.input.sha256)
            || !digest(&self.output.sha256)
        {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                "native worker origin is invalid",
            ));
        }
        Ok(())
    }

    #[cfg(molt_backend_daemon)]
    pub(crate) fn retained_bytes(&self) -> usize {
        std::mem::size_of::<Self>()
            + self.schema.capacity()
            + self.scope.as_ref().map_or(0, String::capacity)
            + self.input.sha256.capacity()
            + self.output.sha256.capacity()
    }
}

fn compile_native_batch_object_job(
    job: NativeBatchObjectJob,
    output_path: &Path,
    resources: &crate::backend_process::BackendResources,
) -> io::Result<ContentIdentity> {
    if job.emit_app_callable_resolver != job.code_slots.is_some()
        || (!job.emit_app_callable_resolver && job.module_registry.is_some())
    {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "native batch program-slot bindings must belong exactly to the app metadata owner",
        ));
    }
    job.codegen_environment
        .validate_current(&resources.environment)?;
    let mut backend =
        resources.object_compiler(&resources.environment, job.target_triple.as_deref());
    backend.program_scope = molt_backend::NativeProgramScope::ObjectConstituent;
    backend.skip_shared_stdlib_partition = true;
    backend.emit_app_callable_resolver = job.emit_app_callable_resolver;
    backend.app_callable_manifest = job.app_callable_manifest;
    backend.external_function_names = job.external_function_names;
    backend.module_registry = job.module_registry;
    backend.code_slots = job.code_slots;
    backend.set_module_context(job.module_context);
    let output = match job.ir {
        super::super::batching::NativeBatchInput::Source(ir) => backend.compile(ir),
        super::super::batching::NativeBatchInput::Terminal { terminal } => backend
            .compile_terminal_object(terminal)
            .map_err(io::Error::other)?,
    };
    write_output_path(output_path, &output.bytes)?;
    Ok(ContentIdentity::of_bytes(&output.bytes))
}

/// Stream `job` to a worker: its length, then its bytes. The stream stays open
/// after them, because its end tells the worker that its parent is gone.
#[cfg_attr(test, allow(dead_code))]
pub(super) fn stream_native_batch_job(mut stream: impl io::Write, job: &[u8]) -> io::Result<()> {
    stream.write_all(&(job.len() as u64).to_le_bytes())?;
    stream.write_all(job)?;
    stream.flush()
}

/// `--native-batch-job-file JOB`: JOB names a preserved replay file, or `-` for
/// the job its parent streams on stdin.
pub(crate) fn compile_native_batch_object_job_file(
    job_path: &Path,
    output_path: &Path,
    resources: &crate::backend_process::BackendResources,
) -> io::Result<NativeWorkerOrigin> {
    let (job, input) = if job_path == Path::new("-") {
        let decoded = {
            use io::Read as _;
            let mut stream = io::stdin().lock();
            let mut length = [0; 8];
            stream.read_exact(&mut length)?;
            decode_native_worker_job(stream.take(u64::from_le_bytes(length)))?
        };
        crate::backend_process::client::end_with_parent()?;
        decoded
    } else {
        decode_native_worker_job(molt_artifact_publish::open_regular_artifact(job_path)?)?
    };
    compile_native_worker_job(
        job,
        input,
        output_path,
        resources,
        &resources.emission_scope,
    )
}

fn decode_native_worker_job(
    reader: impl io::Read,
) -> io::Result<(NativeBatchObjectJob, ContentIdentity)> {
    let mut reader = ContentReader::new(reader);
    // Decode owns the EOF check. Rejected suffixes never produce an origin.
    let job = NativeBatchObjectJob::decode(&mut reader).map_err(|err| {
        io::Error::new(
            io::ErrorKind::InvalidData,
            format!("invalid native batch object job: {err}"),
        )
    })?;
    Ok((job, reader.identity()))
}

fn compile_native_worker_job(
    job: NativeBatchObjectJob,
    input: ContentIdentity,
    output_path: &Path,
    resources: &crate::backend_process::BackendResources,
    scope: &crate::backend_process::origin::EmissionScope,
) -> io::Result<NativeWorkerOrigin> {
    let output = compile_native_batch_object_job(job, output_path, resources)?;
    Ok(NativeWorkerOrigin {
        schema: "molt.native-worker-origin.v2".into(),
        scope: scope.wire().map(str::to_owned),
        process_id: std::process::id(),
        input,
        output,
    })
}

#[cfg(test)]
pub(crate) fn compile_native_batch_object_job_bytes(
    job: &[u8],
    output_path: &Path,
    scope: &crate::backend_process::origin::EmissionScope,
    environment: std::sync::Arc<BackendEnvironment>,
) -> io::Result<NativeWorkerOrigin> {
    let mut resources = crate::backend_process::BackendResources::default();
    resources.environment = environment;
    let (job, input) = decode_native_worker_job(job)?;
    compile_native_worker_job(job, input, output_path, &resources, scope)
}
