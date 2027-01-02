#[cfg(not(test))]
use super::compile::NativeWorkerReceipt;
use super::{admission::WorkerPermit, compile::NativeWorkerOrigin};
use crate::backend_process::origin::EmissionScope;
use molt_ir::backend_environment::BackendEnvironment;
use std::{io, path::Path};

#[cfg(test)]
use super::compile::compile_native_batch_object_job_bytes;

/// Run one worker process on `job`, streamed to its stdin: no job file is
/// written for a worker that succeeds.
#[cfg(not(test))]
pub(super) fn run_native_batch_worker(
    environment: &std::sync::Arc<BackendEnvironment>,
    job: &[u8],
    object_path: &Path,
    permit: WorkerPermit<'_>,
    expected_image: Option<[u8; 32]>,
    scope: &EmissionScope,
) -> io::Result<NativeWorkerOrigin> {
    use crate::backend_process::input::ContentIdentity;
    use std::io::Read as _;

    let exe = std::env::current_exe().map_err(|err| {
        io::Error::other(format!(
            "failed to resolve current backend executable for batch worker: {err}"
        ))
    })?;
    // A backend whose admitted generation exceeds MAX_PATH can launch itself
    // on Windows when the application path uses the verbatim namespace.
    #[cfg(windows)]
    let exe = molt_source_capture::host::physical(&exe).required(&exe)?;
    let mut command = std::process::Command::new(&exe);
    command
        .arg("--native-batch-job-file")
        .arg("-")
        .arg("--output")
        .arg(object_path)
        .stdin(std::process::Stdio::piped())
        .stdout(std::process::Stdio::piped());
    if let Some(expected) = expected_image {
        command
            .arg("--expected-worker-image")
            .arg(molt_ir::content_digest::bytes_to_lower_hex(&expected));
    }
    if let Some(scope) = scope.wire() {
        command.arg("--emission-scope").arg(scope);
    }
    // A daemon worker gets its request's settings, not the daemon's.
    environment.configure_child(&mut command);
    let mut child = command.spawn().map_err(|err| {
        io::Error::other(format!(
            "failed to spawn native batch worker '{}': {err}",
            exe.display()
        ))
    })?;
    // The worker reads the whole job before it compiles; its bounded receipt is
    // emitted only after consuming that complete input, so writing first cannot deadlock.
    // A stream that took the job stays open until the worker has ended: a worker
    // whose stream ends sooner has lost its parent and stops.
    let mut stdin = child.stdin.take().expect("worker stdin is piped");
    let streamed = super::compile::stream_native_batch_job(&mut stdin, job);
    let held = streamed.is_ok().then_some(stdin);
    let process_id = child.id();
    let mut receipt = Vec::new();
    let read_result = child
        .stdout
        .take()
        .expect("worker stdout is piped")
        .take(16385)
        .read_to_end(&mut receipt);
    if read_result.is_err() || receipt.len() > 16384 {
        // This is the exact child handle this invocation spawned; always reap it.
        let _ = child.kill();
        let _ = child.wait();
        return Err(io::Error::other(
            "native worker origin transport failed or exceeded its bound",
        ));
    }
    let status = child.wait().map_err(|err| {
        io::Error::other(format!("failed to wait for native batch worker: {err}"))
    })?;
    drop(held);
    let receipt: Result<NativeWorkerReceipt, _> = serde_json::from_slice(&receipt);
    // Admission reserves the largest peak a worker has reported; this line
    // shows how those peaks scale with job size.
    let peak_bytes = receipt
        .as_ref()
        .ok()
        .and_then(|receipt| receipt.resident_peak_bytes);
    if let Some(peak) = peak_bytes
        && environment.enabled(molt_ir::backend_environment::BackendEnv::MOLT_BACKEND_TIMING)
    {
        eprintln!(
            "MOLT_BACKEND_TIMING: native worker peak {peak} bytes for a {}-byte job",
            job.len()
        );
    }
    permit.finish(peak_bytes);
    if !status.success() {
        return Err(io::Error::other(format!(
            "native batch worker failed with {status}"
        )));
    }
    streamed.map_err(|err| {
        io::Error::other(format!(
            "failed to stream the job to its native batch worker: {err}"
        ))
    })?;
    let origin: NativeWorkerOrigin = receipt
        .map_err(|e| io::Error::other(format!("invalid native worker origin: {e}")))?
        .origin;
    origin.validate()?;
    if origin.scope.as_deref() != scope.wire()
        || origin.process_id != process_id
        || origin.input != ContentIdentity::of_bytes(job)
    {
        return Err(io::Error::other(
            "native worker origin differs from spawned child or consumed job",
        ));
    }
    let mut output = molt_artifact_publish::open_regular_artifact(object_path)?;
    let mut digest = sha2::Sha256::default();
    let size = io::copy(&mut output, &mut DigestSink(&mut digest))?;
    use sha2::Digest as _;
    let identity = ContentIdentity {
        size,
        sha256: molt_ir::content_digest::bytes_to_lower_hex(&digest.finalize()),
    };
    if origin.output != identity {
        return Err(io::Error::other(
            "native worker origin names different output bytes",
        ));
    }
    Ok(origin)
}

#[cfg(test)]
pub(super) fn run_native_batch_worker(
    environment: &std::sync::Arc<BackendEnvironment>,
    job: &[u8],
    object_path: &Path,
    permit: WorkerPermit<'_>,
    _expected_image: Option<[u8; 32]>,
    scope: &EmissionScope,
) -> io::Result<NativeWorkerOrigin> {
    let origin = compile_native_batch_object_job_bytes(
        job,
        object_path,
        scope,
        std::sync::Arc::clone(environment),
    );
    permit.finish(None);
    origin
}

#[cfg(not(test))]
struct DigestSink<'a>(&'a mut sha2::Sha256);
#[cfg(not(test))]
impl io::Write for DigestSink<'_> {
    fn write(&mut self, bytes: &[u8]) -> io::Result<usize> {
        use sha2::Digest as _;
        self.0.update(bytes);
        Ok(bytes.len())
    }
    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}
