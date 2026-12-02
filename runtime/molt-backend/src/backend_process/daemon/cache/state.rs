use std::sync::Arc;

use molt_ir::addressed_program::{AdmittedWireBody, FunctionDigest};
use molt_ir::deterministic_hash::HashMap;
use molt_passes::resident_cache::ResidentCache;

use crate::backend_process::origin::DaemonCacheEntry;
use crate::backend_process::protocol::DaemonCacheKey;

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
}

enum ResidentValue {
    Artifact(Box<ResidentArtifact>),
    Function(AdmittedWireBody),
}

pub(crate) struct DaemonLru {
    resident: ResidentCache<ResidentKey, ResidentValue>,
    artifacts: ArtifactIndex,
    next_generation: ArtifactGeneration,
}

impl DaemonLru {
    pub(crate) fn new(max_bytes: Option<usize>) -> Self {
        Self {
            resident: ResidentCache::new(max_bytes),
            artifacts: ArtifactIndex::default(),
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
        self.resident.insert_retiring(key, value, bytes, |retired| {
            if let ResidentValue::Artifact(artifact) = retired {
                for key in artifact.keys.iter().flatten() {
                    let alias = aliases.remove(key.as_ref()).expect("live artifact alias");
                    assert_eq!(alias, artifact.generation);
                }
            }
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
            ResidentValue::Artifact(_) => unreachable!("function keys hold functions"),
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

    /// Health counts lookup keys, preserving their original reporting unit.
    pub(crate) fn health_usage(&self) -> (usize, usize, usize) {
        let functions = self
            .resident
            .values()
            .filter(|value| matches!(value, ResidentValue::Function(_)))
            .count();
        (
            functions + self.artifacts.len(),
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
