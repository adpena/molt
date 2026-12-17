use molt_ir::backend_environment::BackendEnvironment;

use super::super::schema_generated::{
    CompileJobRequest, CompileJobSource, LeaseJobSource, PreparedJobSource, ProbeJobSource,
};

use super::model::{
    DaemonArtifactCacheKeys, DaemonCacheContext, DaemonCacheKey, DaemonIrSource, DaemonJobRequest,
    DaemonJobTarget,
};
use std::sync::Arc;

impl DaemonJobRequest {
    /// Move caller strings into one pair of backend-enforced target identities.
    /// Empty keys disable their tier; equal keys share one allocation. This runs
    /// once before cache admission and does not open an IR lease.
    pub(crate) fn take_artifact_cache_keys(
        &mut self,
        environment: &BackendEnvironment,
    ) -> DaemonArtifactCacheKeys {
        let module = nonempty_key(std::mem::take(&mut self.cache_key));
        let function = self.function_cache_key.take().and_then(nonempty_key);
        if module.is_none() && function.is_none() {
            return DaemonArtifactCacheKeys::default();
        }
        let environment = environment.semantic_identity();
        let context = Arc::new(DaemonCacheContext {
            config_namespace: self.config_namespace.take(),
            target: self.target.clone(),
            environment,
        });
        let same = module == function;
        let module = module.map(|source| {
            Arc::new(DaemonCacheKey {
                context: Arc::clone(&context),
                source,
            })
        });
        let function = if same {
            module.as_ref().map(Arc::clone)
        } else {
            function.map(|source| Arc::new(DaemonCacheKey { context, source }))
        };
        DaemonArtifactCacheKeys { module, function }
    }

    /// Admit one schema job: parse its digests and its target once. The wire
    /// type already holds exactly one IR source and refuses unknown fields.
    pub(crate) fn admit(job: CompileJobRequest, ctx: &str) -> Result<Self, String> {
        let target = native_job_target(job.target_triple, job.native_output_kind.as_deref(), ctx)?;
        let ir_source = match job.source {
            CompileJobSource::Lease(LeaseJobSource { ir_path }) if !ir_path.is_empty() => {
                DaemonIrSource::Lease(ir_path)
            }
            CompileJobSource::Lease(_) => {
                return Err(format!("{ctx} compile requires a nonempty ir_path"));
            }
            CompileJobSource::Probe(ProbeJobSource { function_digests }) => DaemonIrSource::Probe(
                molt_ir::addressed_program::FunctionDigest::parse_concatenated_hex(
                    &function_digests,
                )
                .map_err(|error| format!("{ctx}.function_digests: {error}"))?,
            ),
            CompileJobSource::Prepared(PreparedJobSource { generation }) => {
                DaemonIrSource::Prepared(generation)
            }
        };
        Ok(Self {
            id: job.id,
            target,
            output: job.output,
            cache_key: job.cache_key,
            function_cache_key: job.function_cache_key,
            skip_module_output_if_synced: job.skip_module_output_if_synced,
            skip_function_output_if_synced: job.skip_function_output_if_synced,
            ir_source,
            config_namespace: None,
        })
    }
}

#[cfg(test)]
impl DaemonJobRequest {
    /// Decode a test job through the schema type, as the daemon does.
    pub(crate) fn admit_json(value: &serde_json::Value) -> Result<Self, String> {
        use serde::Deserialize;
        let job = CompileJobRequest::deserialize(value).map_err(|error| error.to_string())?;
        Self::admit(job, "job")
    }
}

fn nonempty_key(mut key: String) -> Option<String> {
    let end = key.trim_end().len();
    key.truncate(end);
    let start = key.len() - key.trim_start().len();
    key.drain(..start);
    (!key.is_empty()).then_some(key)
}

#[cfg(feature = "native-backend")]
fn native_job_target(
    target_triple: Option<String>,
    native_output_kind: Option<&str>,
    _: &str,
) -> Result<DaemonJobTarget, String> {
    Ok(DaemonJobTarget::Native(
        crate::backend_process::NativeTargetOptions {
            target_triple,
            output_kind: native_output_kind
                .map(crate::backend_process::NativeArtifactKind::parse)
                .transpose()?
                .unwrap_or_default(),
        },
    ))
}

#[cfg(not(feature = "native-backend"))]
fn native_job_target(
    _: Option<String>,
    _: Option<&str>,
    ctx: &str,
) -> Result<DaemonJobTarget, String> {
    Err(format!(
        "{ctx} requests a native artifact, but this backend was built without native-backend"
    ))
}

#[cfg(test)]
#[path = "job_tests.rs"]
mod tests;
