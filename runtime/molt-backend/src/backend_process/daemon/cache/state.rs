use std::collections::BTreeMap;
use std::sync::{Arc, Weak};

use molt_ir::addressed_program::{AdmittedWireBody, FunctionDigest};
use molt_ir::deterministic_hash::HashMap;
use molt_passes::resident_cache::ResidentCache;

use crate::backend_process::origin::DaemonCacheEntry;
use crate::backend_process::protocol::DaemonCacheKey;
use crate::backend_process::shared_stdlib_cache::{
    ApplicationSourceKey, RetainedApplicationSource, RetainedStdlibPartition,
};

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
struct ArtifactGeneration(u64);

type ArtifactIndex = HashMap<Arc<DaemonCacheKey>, ArtifactGeneration>;

struct ResidentArtifact {
    generation: ArtifactGeneration,
    keys: [Option<Arc<DaemonCacheKey>>; 2],
    entry: Arc<DaemonCacheEntry>,
}

impl ResidentArtifact {
    fn alias_bytes(key: &DaemonCacheKey) -> usize {
        key.retained_bytes().saturating_add(
            std::mem::size_of::<(Arc<DaemonCacheKey>, ArtifactGeneration)>()
                + std::mem::size_of::<usize>(),
        )
    }
}

/// The LRU owns immutable artifact generations and admitted function bodies.
/// Both lookup keys for one artifact hit and promote the same resident node.
#[derive(PartialEq, Eq, Hash)]
enum ResidentKey {
    Artifact(ArtifactGeneration),
    Function(FunctionDigest),
    Stdlib([u8; 32]),
    NativeTerminalBatch([u8; 32]),
    ApplicationSource(ApplicationSourceKey),
}

enum ResidentValue {
    Artifact(Box<ResidentArtifact>),
    Function(AdmittedWireBody),
    Stdlib(Arc<RetainedStdlibPartition>),
    NativeTerminalBatch([u8; 32]),
    ApplicationSource(Arc<RetainedApplicationSource>),
}

pub(crate) struct DaemonLru {
    resident: ResidentCache<ResidentKey, ResidentValue>,
    artifacts: ArtifactIndex,
    stdlib_archives: BTreeMap<[u8; 32], Weak<RetainedStdlibPartition>>,
    next_generation: ArtifactGeneration,
}

impl DaemonLru {
    pub(crate) fn new(max_bytes: Option<usize>) -> Self {
        Self {
            resident: ResidentCache::new(max_bytes),
            artifacts: ArtifactIndex::default(),
            stdlib_archives: BTreeMap::new(),
            next_generation: ArtifactGeneration(0),
        }
    }

    pub(crate) fn get_entry(&mut self, key: &DaemonCacheKey) -> Option<Arc<DaemonCacheEntry>> {
        let generation = *self.artifacts.get(key)?;
        let Some(ResidentValue::Artifact(artifact)) =
            self.resident.get(&ResidentKey::Artifact(generation))
        else {
            unreachable!("every live artifact alias has a resident generation");
        };
        Some(Arc::clone(&artifact.entry))
    }

    /// Attach the two unique typed keys to one archive allocation. If the
    /// second key's metadata alone prevents joint admission, keep the last
    /// individually admissible tier as the original insertion order would.
    pub(crate) fn insert_artifact(
        &mut self,
        module: Option<&Arc<DaemonCacheKey>>,
        function: Option<&Arc<DaemonCacheKey>>,
        entry: Arc<DaemonCacheEntry>,
    ) {
        let function = function.filter(|key| Some(*key) != module);
        if module.is_none() && function.is_none() {
            return;
        }
        for key in [module, function].into_iter().flatten() {
            self.detach_alias(key);
        }
        let archive_bytes = entry
            .retained_bytes()
            .saturating_add(std::mem::size_of::<ResidentArtifact>());
        let [module_bytes, function_bytes] =
            [module, function].map(|key| key.map_or(0, |key| ResidentArtifact::alias_bytes(key)));
        let both = archive_bytes
            .saturating_add(module_bytes)
            .saturating_add(function_bytes);
        let (keys, bytes) = if self.resident.can_retain(both) {
            ([module, function], both)
        } else if function.is_some()
            && self
                .resident
                .can_retain(archive_bytes.saturating_add(function_bytes))
        {
            (
                [None, function],
                archive_bytes.saturating_add(function_bytes),
            )
        } else if module.is_some()
            && self
                .resident
                .can_retain(archive_bytes.saturating_add(module_bytes))
        {
            ([module, None], archive_bytes.saturating_add(module_bytes))
        } else {
            self.reclaim_sparse_artifact_index();
            return;
        };
        let generation = self.next_generation;
        self.next_generation.0 = self
            .next_generation
            .0
            .checked_add(1)
            .expect("artifact generation overflow");
        let artifact = ResidentArtifact {
            generation,
            keys: keys.map(|key| key.cloned()),
            entry,
        };
        self.insert_resident(
            ResidentKey::Artifact(generation),
            ResidentValue::Artifact(Box::new(artifact)),
            bytes,
        );
        for key in keys.into_iter().flatten() {
            assert!(self.artifacts.insert(Arc::clone(key), generation).is_none());
        }
    }

    fn detach_alias(&mut self, key: &DaemonCacheKey) {
        let Some(generation) = self.artifacts.remove(key) else {
            return;
        };
        let index = ResidentKey::Artifact(generation);
        let mut empty = false;
        self.resident
            .shrink_entry(&index, |value| {
                let ResidentValue::Artifact(artifact) = value else {
                    unreachable!("artifact alias owning entry");
                };
                let retired = artifact
                    .keys
                    .iter_mut()
                    .find(|stored| stored.as_deref() == Some(key))
                    .and_then(Option::take)
                    .expect("live artifact alias");
                empty = artifact.keys.iter().all(Option::is_none);
                ResidentArtifact::alias_bytes(&retired)
            })
            .expect("live artifact generation");
        if empty {
            self.resident
                .remove(&index)
                .expect("live artifact generation");
        }
    }

    fn insert_resident(&mut self, key: ResidentKey, value: ResidentValue, bytes: usize) {
        let aliases = &mut self.artifacts;
        let archives = &mut self.stdlib_archives;
        self.resident
            .insert_retiring(key, value, bytes, |retired| match retired {
                ResidentValue::Artifact(artifact) => {
                    for key in artifact.keys.iter().flatten() {
                        let alias = aliases.remove(key.as_ref()).expect("live artifact alias");
                        assert_eq!(alias, artifact.generation);
                    }
                }
                ResidentValue::Stdlib(plan) => {
                    let index = archives
                        .remove(plan.authority())
                        .expect("live stdlib archive");
                    debug_assert_eq!(index.as_ptr(), Arc::as_ptr(&plan));
                }
                ResidentValue::Function(_)
                | ResidentValue::NativeTerminalBatch(_)
                | ResidentValue::ApplicationSource(_) => {}
            });
        self.reclaim_sparse_artifact_index();
    }

    fn reclaim_sparse_artifact_index(&mut self) {
        if self.artifacts.capacity() > self.artifacts.len().saturating_mul(4) {
            self.artifacts.shrink_to_fit();
        }
    }

    /// A lookup promotes admitted body bytes as a FindMissingBlobs probe.
    pub(crate) fn get_function(&mut self, digest: FunctionDigest) -> Option<AdmittedWireBody> {
        match self.resident.get(&ResidentKey::Function(digest))? {
            ResidentValue::Function(wire) => Some(wire.clone()),
            _ => unreachable!("function keys hold functions"),
        }
    }

    pub(crate) fn insert_function(&mut self, digest: FunctionDigest, wire: AdmittedWireBody) {
        let allocation_bytes = wire.retained_bytes();
        self.insert_resident(
            ResidentKey::Function(digest),
            ResidentValue::Function(wire),
            allocation_bytes,
        );
    }

    pub(crate) fn native_terminal_batch(&mut self, key: [u8; 32]) -> Option<[u8; 32]> {
        let ResidentValue::NativeTerminalBatch(object) =
            self.resident.get(&ResidentKey::NativeTerminalBatch(key))?
        else {
            unreachable!("native terminal batch keys hold object commitments");
        };
        Some(*object)
    }

    pub(crate) fn insert_native_terminal_batch(&mut self, key: [u8; 32], object: [u8; 32]) {
        self.insert_resident(
            ResidentKey::NativeTerminalBatch(key),
            ResidentValue::NativeTerminalBatch(object),
            std::mem::size_of_val(&object),
        );
    }

    pub(crate) fn application_source(
        &mut self,
        key: ApplicationSourceKey,
    ) -> Option<Arc<RetainedApplicationSource>> {
        let ResidentValue::ApplicationSource(row) =
            self.resident.get(&ResidentKey::ApplicationSource(key))?
        else {
            unreachable!("application source keys hold prepared rows");
        };
        Some(Arc::clone(row))
    }

    pub(crate) fn retain_application_source(
        &mut self,
        key: ApplicationSourceKey,
        source: Arc<RetainedApplicationSource>,
    ) {
        let bytes = source.retained_bytes();
        self.insert_resident(
            ResidentKey::ApplicationSource(key),
            ResidentValue::ApplicationSource(source),
            bytes,
        );
    }

    pub(crate) fn lease_stdlib(&mut self, key: [u8; 32]) -> Option<Arc<RetainedStdlibPartition>> {
        let ResidentValue::Stdlib(plan) = self.resident.lease(&ResidentKey::Stdlib(key))? else {
            unreachable!("stdlib keys hold partitions");
        };
        Some(Arc::clone(plan))
    }

    pub(crate) fn release_stdlib(&mut self, key: [u8; 32]) {
        self.resident.release_lease(&ResidentKey::Stdlib(key));
    }

    pub(crate) fn stdlib_candidates(&self) -> Vec<Weak<RetainedStdlibPartition>> {
        self.stdlib_archives.values().cloned().collect()
    }

    pub(crate) fn has_stdlib_candidate(
        &self,
        candidate: &Weak<RetainedStdlibPartition>,
        key: &[u8; 32],
    ) -> bool {
        self.stdlib_archives
            .get(key)
            .is_some_and(|current| Weak::ptr_eq(current, candidate))
    }

    pub(crate) fn insert_retained_stdlib(&mut self, plan: Arc<RetainedStdlibPartition>) -> bool {
        let bytes = plan.retained_bytes().saturating_add(
            std::mem::size_of::<([u8; 32], Weak<RetainedStdlibPartition>)>()
                + 5 * std::mem::size_of::<usize>(),
        );
        let key = *plan.authority();
        let candidate = Arc::downgrade(&plan);
        self.insert_resident(ResidentKey::Stdlib(key), ResidentValue::Stdlib(plan), bytes);
        if let Some(ResidentValue::Stdlib(current)) = self.resident.get(&ResidentKey::Stdlib(key))
            && Arc::as_ptr(current) == candidate.as_ptr()
        {
            self.stdlib_archives.insert(key, candidate);
            return true;
        }
        false
    }

    /// Health counts lookup keys, preserving their original reporting unit.
    pub(crate) fn health_usage(&self) -> (usize, usize, usize) {
        let (functions, plans) =
            self.resident
                .values()
                .fold((0, 0), |(functions, plans), value| match value {
                    ResidentValue::Function(_) => (functions + 1, plans),
                    ResidentValue::Stdlib(_)
                    | ResidentValue::NativeTerminalBatch(_)
                    | ResidentValue::ApplicationSource(_) => (functions, plans + 1),
                    ResidentValue::Artifact(_) => (functions, plans),
                });
        (
            functions + plans + self.artifacts.len(),
            self.resident.bytes(),
            functions,
        )
    }

    #[cfg(test)]
    pub(crate) fn insert(&mut self, key: Arc<DaemonCacheKey>, value: Arc<DaemonCacheEntry>) {
        self.insert_artifact(Some(&key), None, value);
    }

    #[cfg(test)]
    pub(crate) fn usage(&self) -> (usize, usize) {
        let (entries, bytes, _) = self.health_usage();
        (entries, bytes)
    }

    #[cfg(test)]
    pub(crate) fn artifact_entries(&self) -> usize {
        self.artifacts.len()
    }
}
