//! Resources with one owner for a backend command or daemon service.

use std::sync::atomic::{AtomicU64, Ordering};

use super::native_batch::WorkerAdmission;
use super::origin::EmissionScope;
use super::shared_stdlib_cache::ExecutableIdentityCache;

#[derive(Default)]
pub(crate) struct BackendResources {
    pub(crate) thread_pools: std::sync::Arc<molt_backend::tir::pipeline_cache::CompileThreadPools>,
    pub(crate) emission_scope: EmissionScope,
    pub(crate) workers: WorkerAdmission,
    pub(crate) executable_identity: ExecutableIdentityCache,
    scratch_sequence: AtomicU64,
}

impl BackendResources {
    pub(crate) fn new(emission_scope: EmissionScope) -> Self {
        Self {
            emission_scope,
            ..Self::default()
        }
    }

    pub(crate) fn next_scratch_sequence(&self) -> u64 {
        self.scratch_sequence.fetch_add(1, Ordering::Relaxed)
    }
}
