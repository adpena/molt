#[cfg(feature = "native-backend")]
use std::path::Path;

use super::super::cache::DaemonCache;
#[cfg(feature = "native-backend")]
use super::super::cache::capture_native_output;
use crate::backend_process::input::content::AddressedInputIdentity;
use crate::backend_process::native_job::CompiledJobOutput;
use crate::backend_process::origin::EmissionOrigin;
use crate::backend_process::protocol::DaemonArtifactCacheKeys;
use crate::backend_process::shared_stdlib_cache::RetainedStdlibSource;

/// Publish a compiled artifact at `output` and, where the job's cache policy
/// allows it, keep it in memory. The archive plan stays charged until this
/// publication completes, so the application artifact cannot evict the
/// library facts it just used. Returns the warnings the job reports.
pub(super) fn write_daemon_compiled_output(
    cache: &DaemonCache,
    scope: &crate::backend_process::origin::EmissionScope,
    output: &str,
    keys: &DaemonArtifactCacheKeys,
    compiled_output: CompiledJobOutput,
    input: AddressedInputIdentity,
    _archive_plan: RetainedStdlibSource,
) -> Result<(Vec<String>, EmissionOrigin), String> {
    match compiled_output {
        #[cfg(feature = "native-backend")]
        CompiledJobOutput::WrittenToPath {
            codegen,
            output: emitted_output,
        } => capture_native_output(
            cache,
            scope,
            Path::new(output),
            keys,
            input,
            codegen,
            emitted_output,
        ),
    }
}

#[cfg(all(test, feature = "native-backend"))]
mod tests {
    use super::*;
    use crate::backend_process::input::ContentIdentity;
    use crate::backend_process::origin::{CodegenOrigin, DaemonCacheEntry};
    use crate::backend_process::protocol::{DaemonCacheKey, DaemonJobRequest};
    use crate::backend_process::shared_stdlib_cache::RetainedStdlibPartition;
    use std::sync::Arc;

    fn output_key(source: &str) -> Arc<DaemonCacheKey> {
        let mut request = DaemonJobRequest::from_json_value(
            &serde_json::json!({
                "id": "job0",
                "output": "unused",
                "cache_key": source,
                "probe_cache_only": true,
                "function_digests": ""
            }),
            "job",
        )
        .unwrap();
        let DaemonArtifactCacheKeys { module, .. } = request
            .take_artifact_cache_keys(&Default::default())
            .unwrap();
        module.unwrap()
    }

    #[test]
    fn publishing_application_protects_its_library_plan_from_artifact_pressure() {
        let key = [7; 32];
        let plan = Arc::new(RetainedStdlibPartition::fixture(key));
        // The fixture budgets for the measured plan and one artifact. A
        // second archive requires eviction even when each individually fits.
        let body = vec![0u8; plan.retained_bytes() + 4096];
        let prior = output_key("prior");
        let current = output_key("fresh");
        let entry = DaemonCacheEntry::fixture(&body);
        let sizing = DaemonCache::new(None);
        drop(sizing.install_stdlib(Arc::clone(&plan)).unwrap());
        sizing.insert_artifact(Some(&prior), None, Arc::clone(&entry));
        let budget = sizing.usage().1;
        let path = molt_ir::backend_environment::BackendEnvironment::default()
            .debug_artifacts()
            .reserve_file("daemon-published-archive-pressure-test")
            .unwrap();
        std::fs::write(&path, &body).unwrap();
        for (prepared, protect) in [(true, false), (true, true), (false, true)] {
            let cache = DaemonCache::new(Some(budget));
            let installed = cache.install_stdlib(Arc::clone(&plan)).unwrap();
            let lease = if prepared {
                drop(installed);
                cache.lease_stdlib(key).unwrap()
            } else {
                let replacement = Arc::new(RetainedStdlibPartition::fixture(key));
                assert!(cache.install_stdlib(replacement).is_none());
                assert!(std::ptr::eq(installed.plan(), plan.as_ref()));
                installed
            };
            cache.insert_artifact(Some(&prior), None, Arc::clone(&entry));
            let plan = if protect {
                Some(lease)
            } else {
                drop(lease);
                None
            };
            let source = if prepared {
                RetainedStdlibSource::Prepared(plan)
            } else {
                RetainedStdlibSource::Direct(plan)
            };
            write_daemon_compiled_output(
                &cache,
                &Default::default(),
                path.to_str().unwrap(),
                &DaemonArtifactCacheKeys {
                    module: Some(Arc::clone(&current)),
                    function: None,
                },
                CompiledJobOutput::WrittenToPath {
                    codegen: CodegenOrigin::in_process(),
                    output: ContentIdentity::of_bytes(&body),
                },
                AddressedInputIdentity::fixture(),
                source,
            )
            .unwrap();
            assert!(cache.get_entry(&current).is_some());
            assert_eq!(cache.lease_stdlib(key).is_some(), protect);
            if protect {
                assert!(cache.get_entry(&prior).is_none());
            }
        }
        std::fs::remove_file(path).unwrap();
    }
}
