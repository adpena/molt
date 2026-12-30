#[cfg(feature = "native-backend")]
use crate::backend_process::NativeTargetOptions;

#[derive(Debug)]
pub(crate) struct DaemonJobRequest {
    pub(crate) id: String,
    pub(crate) target: DaemonJobTarget,
    pub(crate) output: String,
    pub(crate) cache_key: String,
    pub(crate) function_cache_key: Option<String>,
    pub(crate) skip_module_output_if_synced: bool,
    pub(crate) skip_function_output_if_synced: bool,
    pub(crate) ir_source: DaemonIrSource,
    /// The request's backend configuration digest, which scopes its cache keys.
    pub(crate) config_namespace: Option<String>,
}

/// A cache probe opens no IR; it names the program's functions so a miss can
/// answer which bodies the resident store lacks. An admitted compile owns
/// exactly one content-addressed lease, which names its own functions.
#[derive(Debug, PartialEq, Eq)]
pub(crate) enum DaemonIrSource {
    Probe(Vec<molt_ir::addressed_program::FunctionDigest>),
    Lease(String),
    Prepared(u64),
}

/// The artifact a daemon job builds. The daemon serves native and WASM jobs
/// for the backends this binary contains; the request parser refuses others.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub(crate) enum DaemonJobTarget {
    #[cfg(feature = "native-backend")]
    Native(NativeTargetOptions),
}

#[derive(Debug)]
pub(crate) struct DaemonRequest {
    pub(crate) version: Option<u32>,
    pub(crate) ping: Option<bool>,
    /// Asks the daemon to stop taking connections and exit once drained.
    pub(crate) retire: Option<bool>,
    pub(crate) include_health: Option<bool>,
    pub(crate) config_digest: Option<String>,
    pub(crate) jobs: Option<Vec<DaemonJobRequest>>,
    /// One discovery wave's module-local syntax facts (HF-938).
    pub(crate) program_revision: Option<super::super::schema_generated::ProgramRevisionRequest>,
    pub(crate) import_inventory: Option<super::super::schema_generated::ImportInventoryRequest>,
    pub(crate) image: Option<super::super::schema_generated::ImageRequest>,
    pub(crate) link_prepare: Option<super::super::schema_generated::LinkPrepareRequest>,
    pub(crate) link_release: Option<super::super::schema_generated::LinkReleaseRequest>,
    pub(crate) syntax_facts: Option<super::super::schema_generated::SyntaxFactsRequest>,
    /// The request's backend settings, installed per compiling thread.
    pub(crate) environment: std::sync::Arc<molt_backend::backend_environment::BackendEnvironment>,
}

/// The backend-owned request dimensions shared by both caller cache tiers.
/// Deriving structural identity includes every field of the closed target options.
#[derive(Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub(super) struct DaemonCacheContext {
    pub(super) config_namespace: Option<String>,
    pub(super) target: DaemonJobTarget,
    pub(super) environment: molt_backend::backend_environment::SemanticBackendIdentity,
}

/// A cache/flight identity, not a serialized wire key or consumed-IR receipt.
#[derive(Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub(crate) struct DaemonCacheKey {
    pub(super) context: std::sync::Arc<DaemonCacheContext>,
    pub(super) source: String,
}

impl DaemonCacheKey {
    /// All transitive allocations retained by this Arc key. Sharing with other
    /// tiers/requests is deliberately charged per entry, never deduplicated by
    /// a second ownership registry. Accounting is excluded from typed identity.
    pub(crate) fn retained_bytes(&self) -> usize {
        let Self { context, source } = self;
        let DaemonCacheContext {
            config_namespace,
            target,
            environment: _, // fixed digest is included in the inline context
        } = context.as_ref();
        let target_bytes = match target {
            #[cfg(feature = "native-backend")]
            DaemonJobTarget::Native(NativeTargetOptions {
                target_triple,
                output_kind: _,
            }) => target_triple.as_ref().map_or(0, String::capacity),
        };
        std::mem::size_of::<Self>()
            .saturating_add(4 * std::mem::size_of::<usize>()) // key/context Arc headers
            .saturating_add(source.capacity())
            .saturating_add(std::mem::size_of::<DaemonCacheContext>())
            .saturating_add(config_namespace.as_ref().map_or(0, String::capacity))
            .saturating_add(target_bytes)
    }
}

/// The admitted cache tiers share their context and may share the same key.
/// No tier key means that tier has no cache or single-flight authority.
#[derive(Debug, Default, PartialEq, Eq)]
pub(crate) struct DaemonArtifactCacheKeys {
    pub(crate) module: Option<std::sync::Arc<DaemonCacheKey>>,
    pub(crate) function: Option<std::sync::Arc<DaemonCacheKey>>,
}
