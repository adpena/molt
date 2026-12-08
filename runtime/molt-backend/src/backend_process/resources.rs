//! Resources with one owner for a backend command or daemon service.

use molt_ir::backend_environment::BackendEnvironment;
use std::sync::atomic::{AtomicU64, Ordering};

use super::native_batch::WorkerAdmission;
use super::origin::EmissionScope;
use super::shared_stdlib_cache::ExecutableIdentityCache;

#[derive(Default)]
pub(crate) struct BackendResources {
    pub(crate) environment: std::sync::Arc<BackendEnvironment>,
    #[cfg(feature = "polly")]
    polly: Option<std::sync::Arc<molt_backend::llvm_backend::PollyCompilerProcess>>,
    pub(crate) product: std::sync::Arc<molt_ir::backend_product::BackendProductContext>,
    pub(crate) thread_pools: std::sync::Arc<molt_backend::tir::pipeline_cache::CompileThreadPools>,
    pub(crate) emission_scope: EmissionScope,
    pub(crate) workers: WorkerAdmission,
    pub(crate) executable_identity: ExecutableIdentityCache,
    scratch_sequence: AtomicU64,
}

impl BackendResources {
    /// Admit process-owned backend resources once, before the command or
    /// service can start compiling.
    ///
    /// # Safety
    /// The caller must be the executable entry point and must construct one
    /// owner in this process. LLVM pipelines in this process share this owner.
    pub(crate) unsafe fn at_process_entry(
        emission_scope: EmissionScope,
        environment: std::sync::Arc<BackendEnvironment>,
    ) -> Self {
        Self {
            emission_scope,
            environment,
            #[cfg(feature = "polly")]
            polly: Some(std::sync::Arc::new(unsafe {
                molt_backend::llvm_backend::PollyCompilerProcess::at_process_entry()
            })),
            ..Self::default()
        }
    }

    pub(crate) fn object_compiler(
        &self,
        environment: &std::sync::Arc<BackendEnvironment>,
        target: Option<&str>,
    ) -> molt_backend::SimpleBackend {
        #[allow(unused_mut)]
        let mut compiler = molt_backend::SimpleBackend::with_compiler_resources(
            target,
            std::sync::Arc::clone(environment),
            std::sync::Arc::clone(&self.thread_pools),
            std::sync::Arc::clone(&self.product),
        );
        #[cfg(feature = "polly")]
        {
            compiler.polly = self.polly.clone();
        }
        compiler
    }

    pub(crate) fn next_scratch_sequence(&self) -> u64 {
        self.scratch_sequence.fetch_add(1, Ordering::Relaxed)
    }
}
