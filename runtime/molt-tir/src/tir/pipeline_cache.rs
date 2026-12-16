//! Shared cached SimpleIR -> TIR optimization runner.
//!
//! Every backend uses this authority for cache keys, batching, hit restoration,
//! miss optimization, artifact encoding, and index persistence. Every caller
//! borrows source declarations and receives optimized TIR.
//! Backend-specific code may prepare a function before lowering or consume the
//! optimized [`TirFunction`] afterward, but it must not open `CompilationCache`
//! directly for this pipeline.

use molt_ir::backend_environment::{BackendEnv, BackendEnvironment};
use molt_ir::deterministic_hash::HashSet;
use rayon::prelude::*;
use std::borrow::{Borrow, Cow};
use std::collections::BTreeMap;
use std::sync::{Arc, Condvar, Mutex, PoisonError};

use crate::FunctionIR;

use molt_ir::FunctionId;
use molt_ir::content_digest::CompilationCacheKey;
use molt_ir::ir::ResolvedFunctionIrContract;
use molt_ir::runtime_callable_abi_generated::CompiledExecutionEntry;
use molt_ir::tir::serialize::TIR_FUNCTION_CACHE_MAGIC;

use super::PassSet;
use super::cache::{CompilationCache, CompilationCacheWriteError};
use super::drop_phase::{ArchiveTerminalBody, LocalTirAnswer};
use super::function::{TirFunction, TirModule};
use super::passes::PassRun;
use super::passes::ip_summary::LocalFunctionSummary;
use super::target_info::TargetInfo;

pub const TIR_OPTIMIZATION_BATCH_FUNCTION_LIMIT: usize = 128;
pub const TIR_OPTIMIZATION_BATCH_OP_BUDGET: usize = 8_000;
pub const TIR_OPTIMIZATION_BASELINE_MEMORY_BYTES: u64 = 4 * 1024 * 1024 * 1024;
pub const TIR_OPTIMIZATION_WORKER_MEMORY_BYTES: u64 = 8 * 1024 * 1024 * 1024;
pub const TIR_OPTIMIZATION_WAVE_FUNCTIONS_PER_THREAD: usize = 1;
pub const TIR_OPTIMIZATION_WAVE_OPS_PER_THREAD: usize = 1_000;

const TIR_PIPELINE_SEMANTIC_EPOCH: &[u8] = b"molt-tir-pipeline-semantics-v8";

#[derive(Debug, Clone, Copy, Eq, PartialEq)]
pub enum TirPipelineCacheFlavor {
    Native,
    Llvm,
    FactGraph,
}

impl TirPipelineCacheFlavor {
    fn cache_discriminant(self) -> &'static [u8] {
        match self {
            Self::Native => b"native",
            Self::Llvm => b"llvm",
            Self::FactGraph => b"fact-graph",
        }
    }
}

#[derive(Debug, Eq, PartialEq)]
pub struct TirOptimizationWorkItem {
    pub index: usize,
    pub content_hash: String,
    pub op_count: usize,
}

#[derive(Debug, Clone, Copy, Eq, PartialEq)]
pub struct TirOptimizationResourcePlan {
    pub threads: usize,
    pub wave_function_limit: usize,
    pub wave_op_budget: usize,
}

pub struct CachedTirCustody {
    // All bodies in this result were optimized under these conditions.
    // Partitioning and module passes use the same authority.
    target_info: TargetInfo,
    pub environment: Arc<BackendEnvironment>,
    target_contract: String,
    optimized_tir: BTreeMap<FunctionId, TirFunction>,
    /// The passes that changed any body here, on a miss or in the run that
    /// wrote a hit's cache entry. Module-phase and drop-phase pipelines do
    /// not report here yet: a named loss, not an absence of firing.
    passes_fired: PassSet,
    archive_local_inputs: Option<BTreeMap<FunctionId, LocalTirAnswer>>,
    finalization_cache: Option<CompilationCache>,
}

impl std::fmt::Debug for CachedTirCustody {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter
            .debug_struct("CachedTirCustody")
            .field("target_contract", &self.target_contract)
            .field("optimized_tir", &self.optimized_tir)
            .field("finalization_cache", &self.finalization_cache.is_some())
            .finish()
    }
}

impl CachedTirCustody {
    fn new(target_info: TargetInfo, environment: Arc<BackendEnvironment>) -> Self {
        let target_contract = tir_pipeline_target_fingerprint(&target_info);
        Self {
            target_info,
            environment,
            target_contract,
            optimized_tir: BTreeMap::new(),
            passes_fired: PassSet::default(),
            archive_local_inputs: None,
            finalization_cache: None,
        }
    }

    fn insert(
        &mut self,
        id: FunctionId,
        tir_func: TirFunction,
        fired: PassSet,
        local_answer: Option<LocalTirAnswer>,
    ) {
        self.passes_fired = self.passes_fired.union(fired);
        if let Some(inputs) = self.archive_local_inputs.as_mut() {
            if let Some(answer) = local_answer {
                inputs.insert(id, answer);
            } else {
                inputs.remove(&id);
            }
        }
        self.optimized_tir.insert(id, tir_func);
    }

    fn remove_required(
        &mut self,
        id: FunctionId,
        name: &str,
        missing_tir_context: &str,
    ) -> TirFunction {
        self.optimized_tir.remove(&id).unwrap_or_else(|| {
            panic!("{missing_tir_context} did not return optimized TIR for '{name}'")
        })
    }

    pub fn contains_function(&self, id: FunctionId) -> bool {
        self.optimized_tir.contains_key(&id)
    }

    /// Only rows with frozen native linkage may keep terminal wire through
    /// archive planning. Other rows must expose their materialized carriers.
    pub fn retain_archive_local_inputs(&mut self, mut frozen: impl FnMut(FunctionId) -> bool) {
        if let Some(inputs) = self.archive_local_inputs.as_mut() {
            inputs.retain(|id, _| frozen(*id));
        }
    }
}

#[derive(Debug)]
pub struct TirPipelineRun {
    pub cached_tir: CachedTirCustody,
    pub uncached_count: usize,
    /// Ordered batches submitted to the verified local cache.
    pub cache_read_batches: usize,
    /// Resource-sized waves that actually lower and optimize a body.
    pub optimization_waves: usize,
    /// Authored-source hits that did not run the native phi writer.
    pub skipped_native_preparations: usize,
    /// Addressed source bodies opened only because local TIR was unavailable.
    pub opened_addressed_bodies: usize,
}

/// Where the persistent TIR cache lives.
#[derive(Clone, Debug, Eq, PartialEq)]
pub enum TirCacheLocation {
    /// The running backend binary's namespace under the process's cache root,
    /// `MOLT_CACHE`, which molt passes to every backend process. Without it
    /// there is no persistent cache, never one in the current directory.
    ProcessRoot,
    /// The running backend binary's namespace under this root. The JIT
    /// runner's root comes from its image: the runner's environment and
    /// current directory are the program's.
    Root(std::path::PathBuf),
    /// Exactly this directory, with no namespace.
    Directory(std::path::PathBuf),
}

pub struct TirPipelineRunOptions<'a> {
    pub environment: Arc<BackendEnvironment>,
    pub thread_pools: Arc<CompileThreadPools>,
    pub product: Arc<molt_ir::backend_product::BackendProductContext>,
    /// Known contracts in the input document's row order. A prepared key
    /// recomputes the contract if its preparation rewrites the input.
    pub source_contracts: Option<&'a [Option<ResolvedFunctionIrContract>]>,
    pub target_info: TargetInfo,
    pub cache_flavor: TirPipelineCacheFlavor,
    pub cache: TirCacheLocation,
    /// Retain the local summary and canonical wire digest for an application
    /// archive's module analysis and preterminal body equality checks.
    pub retain_archive_local_inputs: bool,
    pub process_externs: bool,
    pub tir_dump: bool,
    pub tir_stats: bool,
    pub progress_prefix: Option<&'a str>,
    pub resource_plan: TirOptimizationResourcePlan,
}

#[derive(Debug, Clone, Copy, Eq, PartialEq)]
pub enum TirOwnedModulePipelineMode {
    ModulePhase,
    /// An independently emitted object binds published callees against
    /// its declarations, then finalizes lifetimes in its own bodies.
    ObjectConstituent,
}

pub struct TirOwnedModulePipelineOptions<'a> {
    /// Present only when this job owns and can resize the emitted program storage.
    pub cell_registry: Option<&'a mut molt_ir::ModuleRegistryIR>,
    pub module_name: &'a str,
    pub non_inlinable: &'a HashSet<String>,
    pub missing_tir_context: &'a str,
    pub mode: TirOwnedModulePipelineMode,
    /// The program's linkage rows, for backends that consume final TIR; the
    /// late lowering stage admits guarded direct calls against them.
    pub linkage: Option<&'a molt_ir::linkage_abi::FunctionSignatures>,
}

struct PreparedTirFunction<'a> {
    function: Cow<'a, FunctionIR>,
    content_hash: String,
}

impl<'a> PreparedTirFunction<'a> {
    fn new<F>(
        environment: &BackendEnvironment,
        source: &'a FunctionIR,
        table: &molt_ir::FunctionTable,
        cache_prefix: &CompilationCacheKey,
        source_contract: Option<ResolvedFunctionIrContract>,
        preprocess_before_lowering: &F,
    ) -> Self
    where
        F: Fn(&mut Cow<'_, FunctionIR>) + ?Sized,
    {
        // Most preparations only inspect the source. Retain its admitted body
        // on cache hits (and misses), copying only if preparation writes it.
        let mut function = Cow::Borrowed(source);
        trace_tir_function_stage(environment, &function.name, "start", function.ops.len());
        preprocess_before_lowering(&mut function);
        let content_hash = if let (Cow::Borrowed(borrowed), Some(contract)) =
            (&function, source_contract)
            && std::ptr::eq(*borrowed, source)
        {
            let mut key = cache_prefix.clone();
            contract.add_to_key(&mut key);
            key.finish_hex()
        } else {
            function_content_hash(&function, table, cache_prefix)
        };
        Self {
            function,
            content_hash,
        }
    }
}

struct TirPreparationWorkItem {
    id: FunctionId,
    op_count: usize,
}

struct TirOptimizationInput<'a> {
    id: FunctionId,
    authored_ops: usize,
    prepared_function: PreparedTirFunction<'a>,
}

struct TirOptimizationOutput {
    id: FunctionId,
    content_hash: String,
    tir_func: TirFunction,
    fired: PassSet,
}

pub fn content_hash_for_function(
    func_ir: &FunctionIR,
    table: &molt_ir::FunctionTable,
    cache_flavor: TirPipelineCacheFlavor,
    target_info: &TargetInfo,
) -> String {
    function_content_hash(
        func_ir,
        table,
        &preparation_key_prefix(cache_flavor, &tir_pipeline_target_fingerprint(target_info)),
    )
}

fn preparation_key_prefix(
    cache_flavor: TirPipelineCacheFlavor,
    target_contract: &str,
) -> CompilationCacheKey {
    let mut key = CompilationCacheKey::new(b"molt-cached-tir-prepared-function-key-v2");
    key.field(b"pipeline-semantic-epoch", TIR_PIPELINE_SEMANTIC_EPOCH);
    key.field(b"tir-function-wire-format", TIR_FUNCTION_CACHE_MAGIC);
    key.field(b"cache-flavor", cache_flavor.cache_discriminant());
    key.field(b"target-contract", target_contract.as_bytes());
    key
}

fn function_content_hash(
    func_ir: &FunctionIR,
    table: &molt_ir::FunctionTable,
    prefix: &CompilationCacheKey,
) -> String {
    let mut key = prefix.clone();
    ResolvedFunctionIrContract::of(func_ir, table)
        .expect("digest-backed FunctionIR contract serialization cannot fail")
        .add_to_key(&mut key);
    key.finish_hex()
}

pub fn tir_pipeline_target_fingerprint(target_info: &TargetInfo) -> String {
    let TargetInfo {
        target,
        profile,
        supported_runtime_semantics,
        int_binop_cost,
        branch_mispredict_cost,
        call_overhead,
        inline_op_limit,
        inline_hot_op_limit,
        pgo_hot_call_threshold,
        unroll_max_trip,
        unroll_max_body,
        optimize_for_size,
        profile_data,
    } = target_info;
    let hot_functions = profile_data.as_ref().map_or_else(
        || "none".to_string(),
        |super::target_info::ProfileData { hot_functions }| {
            hot_functions
                .iter()
                .map(|name| format!("{}:{name}", name.len()))
                .collect::<Vec<_>>()
                .join(",")
        },
    );
    let platform = target_platform_fingerprint(*target);
    format!(
        concat!(
            "target={};profile={:?};",
            "runtime_requirements={};runtime_abi={};",
            "pgo_hot_functions={};",
            "int_binop={};branch_mispredict={};call_overhead={};",
            "inline={};inline_hot={};pgo_hot={};",
            "unroll_trip={};unroll_body={};",
            "size={};",
            "platform={};"
        ),
        target.as_str(),
        profile,
        supported_runtime_semantics.bits(),
        molt_ir::runtime_fn_generated::RUNTIME_FN_ABI_SHA256,
        hot_functions,
        int_binop_cost,
        branch_mispredict_cost,
        call_overhead,
        inline_op_limit,
        inline_hot_op_limit,
        pgo_hot_call_threshold,
        unroll_max_trip,
        unroll_max_body,
        optimize_for_size,
        platform,
    )
}

fn target_platform_fingerprint(target: super::target_info::TargetKind) -> String {
    use super::target_info::TargetKind;

    match target {
        TargetKind::NativeCranelift | TargetKind::Llvm => format!(
            "host-os={};host-family={};host-arch={};host-ptr={};host-endian={}",
            std::env::consts::OS,
            std::env::consts::FAMILY,
            std::env::consts::ARCH,
            usize::BITS,
            if cfg!(target_endian = "little") {
                "little"
            } else {
                "big"
            },
        ),
    }
}

pub fn partition_tir_optimization_work_items_with_limits(
    work_items: Vec<TirOptimizationWorkItem>,
    max_functions_per_batch: usize,
    max_ops_per_batch: usize,
) -> Vec<Vec<TirOptimizationWorkItem>> {
    partition_work_items_with_limits(
        work_items,
        max_functions_per_batch,
        max_ops_per_batch,
        |item| item.op_count,
    )
    .collect()
}

fn partition_work_items_with_limits<T, F>(
    work_items: impl IntoIterator<Item = T>,
    max_functions_per_batch: usize,
    max_ops_per_batch: usize,
    op_count: F,
) -> impl Iterator<Item = Vec<T>>
where
    F: Fn(&T) -> usize,
{
    let max_functions = max_functions_per_batch.max(1);
    let max_ops = max_ops_per_batch.max(1);
    let mut work_items = work_items.into_iter().peekable();
    std::iter::from_fn(move || {
        let mut batch = Vec::new();
        let mut batch_ops = 0usize;
        while batch.len() < max_functions {
            let Some(item) = work_items.peek() else {
                break;
            };
            let next_ops = batch_ops.saturating_add(op_count(item).max(1));
            if !batch.is_empty() && next_ops > max_ops {
                break;
            }
            batch.push(work_items.next().expect("peeked work item"));
            batch_ops = next_ops;
        }
        (!batch.is_empty()).then_some(batch)
    })
}

#[cfg(test)]
pub fn partition_tir_optimization_work_items(
    work_items: Vec<TirOptimizationWorkItem>,
) -> Vec<Vec<TirOptimizationWorkItem>> {
    partition_tir_optimization_work_items_with_limits(
        work_items,
        TIR_OPTIMIZATION_BATCH_FUNCTION_LIMIT,
        TIR_OPTIMIZATION_BATCH_OP_BUDGET,
    )
}

/// Stack for compiler worker and daemon request threads: deep pass recursion
/// needs more than Rust's 2 MiB thread default. Only touched pages are
/// committed.
pub const COMPILE_THREAD_STACK_BYTES: usize = 64 << 20;

/// Pools this process keeps. Each pool has one width; widths differ only when
/// concurrent requests plan different thread counts.
const MAX_COMPILE_THREAD_POOLS: usize = 4;

/// Compiler workers owned by one daemon service or backend invocation.
/// Compiles share the pool of their chosen width within that owner only.
#[derive(Default)]
pub struct CompileThreadPools {
    pools: Mutex<Vec<(usize, Arc<rayon::ThreadPool>)>>,
    live: Arc<CompileThreadLifecycle>,
}

#[derive(Default)]
struct CompileThreadLifecycle {
    count: Mutex<usize>,
    exited: Condvar,
}

struct CompileThreadLifetime(Arc<CompileThreadLifecycle>);

impl CompileThreadLifetime {
    fn reserve(live: &Arc<CompileThreadLifecycle>) -> Self {
        *live.count.lock().unwrap_or_else(PoisonError::into_inner) += 1;
        Self(Arc::clone(live))
    }
}

impl Drop for CompileThreadLifetime {
    fn drop(&mut self) {
        let mut count = self.0.count.lock().unwrap_or_else(PoisonError::into_inner);
        *count -= 1;
        self.0.exited.notify_all();
    }
}

impl CompileThreadPools {
    /// A least-recently-used pool leaves when a new width needs a slot. Its
    /// workers drain when in-flight compiles release the last pool reference.
    fn pool(&self, threads: usize) -> Arc<rayon::ThreadPool> {
        let threads = threads.max(1);
        let mut pools = self.pools.lock().unwrap_or_else(PoisonError::into_inner);
        let pool = match pools.iter().position(|(width, _)| *width == threads) {
            Some(index) => pools.remove(index).1,
            None => {
                if pools.len() == MAX_COMPILE_THREAD_POOLS {
                    pools.remove(0);
                }
                let live = Arc::clone(&self.live);
                let pool = rayon::ThreadPoolBuilder::new()
                    .num_threads(threads)
                    .spawn_handler(move |worker| {
                        let lifetime = CompileThreadLifetime::reserve(&live);
                        std::thread::Builder::new()
                            .name(format!("molt-compile-{}", worker.index()))
                            .stack_size(COMPILE_THREAD_STACK_BYTES)
                            .spawn(move || {
                                let _lifetime = lifetime;
                                worker.run();
                            })?;
                        Ok(())
                    })
                    .build()
                    .expect("Failed to build compiler thread pool");
                Arc::new(pool)
            }
        };
        pools.push((threads, Arc::clone(&pool)));
        pool
    }

    /// Drop every pool owned here and wait for every worker to exit.
    /// Call only when no more compilation can start and no pool is borrowed.
    pub fn retire(&self) {
        self.pools
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .clear();
        let mut count = self
            .live
            .count
            .lock()
            .unwrap_or_else(PoisonError::into_inner);
        while *count > 0 {
            count = self
                .live
                .exited
                .wait(count)
                .unwrap_or_else(PoisonError::into_inner);
        }
    }

    pub fn request_pool(&self, environment: &BackendEnvironment) -> Arc<rayon::ThreadPool> {
        self.pool(tir_optimization_cpu_thread_limit(environment))
    }

    /// Map independently on the owner's compiler pool, keeping input order.
    /// A blocking item holds one slot of the current request's CPU limit.
    pub fn map<I, O>(
        &self,
        environment: &BackendEnvironment,
        items: I,
        work: impl Fn(I::Item) -> O + Sync + Send,
    ) -> Vec<O>
    where
        I: rayon::iter::IntoParallelIterator + Send,
        I::Iter: rayon::iter::IndexedParallelIterator,
        O: Send,
    {
        self.request_pool(environment)
            .install(|| items.into_par_iter().map(work).collect())
    }
}

fn parse_positive_usize_env(
    environment: &BackendEnvironment,
    key: molt_ir::backend_environment::BackendEnv,
) -> Option<usize> {
    environment
        .var(key)
        .ok()
        .and_then(|raw| raw.trim().parse::<usize>().ok())
        .filter(|value| *value > 0)
}

pub fn tir_optimization_cpu_thread_limit(environment: &BackendEnvironment) -> usize {
    parse_positive_usize_env(
        environment,
        molt_ir::backend_environment::BackendEnv::RAYON_NUM_THREADS,
    )
    .or_else(|| std::thread::available_parallelism().ok().map(usize::from))
    .unwrap_or(1)
    .max(1)
}

pub fn tir_optimization_resource_plan_from_limits(
    cpu_threads: usize,
    memory_limit_bytes: Option<u64>,
) -> TirOptimizationResourcePlan {
    let cpu_threads = cpu_threads.max(1);
    let memory_threads = memory_limit_bytes
        .map(|limit| {
            if limit <= TIR_OPTIMIZATION_BASELINE_MEMORY_BYTES {
                1
            } else {
                let worker_threads = ((limit - TIR_OPTIMIZATION_BASELINE_MEMORY_BYTES)
                    / TIR_OPTIMIZATION_WORKER_MEMORY_BYTES)
                    .max(1);
                usize::try_from(worker_threads).unwrap_or(usize::MAX)
            }
        })
        .unwrap_or(cpu_threads);
    let threads = cpu_threads.min(memory_threads).max(1);
    TirOptimizationResourcePlan {
        threads,
        wave_function_limit: TIR_OPTIMIZATION_BATCH_FUNCTION_LIMIT
            .min(threads.saturating_mul(TIR_OPTIMIZATION_WAVE_FUNCTIONS_PER_THREAD))
            .max(1),
        wave_op_budget: TIR_OPTIMIZATION_BATCH_OP_BUDGET
            .min(threads.saturating_mul(TIR_OPTIMIZATION_WAVE_OPS_PER_THREAD))
            .max(1),
    }
}

pub fn tir_optimization_resource_plan(
    environment: &BackendEnvironment,
) -> TirOptimizationResourcePlan {
    tir_optimization_resource_plan_from_limits(
        tir_optimization_cpu_thread_limit(environment),
        molt_passes::memory_budget::backend_memory_limit_bytes(environment),
    )
}

pub fn trace_tir_function_enabled(environment: &BackendEnvironment, name: &str) -> bool {
    environment
        .var(BackendEnv::MOLT_TIR_TRACE_FUNC)
        .ok()
        .is_some_and(|filter| filter == "1" || name.contains(&filter))
}

pub fn trace_tir_function_stage(
    environment: &BackendEnvironment,
    name: &str,
    stage: &str,
    simple_ops: usize,
) {
    if trace_tir_function_enabled(environment, name) {
        eprintln!("[TIR-TRACE] {name} {stage}: simple_ops={simple_ops}");
    }
}

/// Native local preparation has no program reads. In particular, it cannot
/// observe whether a referenced provider is a body or an external declaration.
pub fn preprocess_native_tir_input(
    environment: &BackendEnvironment,
    function: &mut Cow<'_, FunctionIR>,
) {
    if function
        .ops
        .iter()
        .any(|op| op.kind == molt_ir::OpKind::Phi)
    {
        crate::ir_rewrites::rewrite_phi_to_store_load(&mut function.to_mut().ops);
        trace_tir_function_stage(
            environment,
            &function.name,
            "after_phi_rewrite",
            function.ops.len(),
        );
    }
}

pub fn run_cached_tir_pipeline<F>(
    functions: &[FunctionIR],
    options: TirPipelineRunOptions<'_>,
    preprocess_before_lowering: F,
) -> TirPipelineRun
where
    F: Fn(&mut Cow<'_, FunctionIR>) + Sync,
{
    run_cached_tir_pipeline_with_preparation(
        functions,
        options,
        preprocess_before_lowering,
        PreparationKey::Prepared,
        &BTreeMap::new(),
    )
}

/// Admit a local answer under the original source contract before executing
/// native preparation. The domain is specific to the canonical phi rewrite.
/// A client-supplied preparation cannot publish or read these answers.
pub fn run_cached_native_archive_tir_pipeline(
    functions: &[FunctionIR],
    options: TirPipelineRunOptions<'_>,
) -> TirPipelineRun {
    run_cached_addressed_native_archive_tir_pipeline(functions, options, &BTreeMap::new())
}

pub fn run_cached_addressed_native_archive_tir_pipeline(
    functions: &[FunctionIR],
    options: TirPipelineRunOptions<'_>,
    bodies: &BTreeMap<FunctionId, Arc<molt_ir::addressed_program::ResolvedBody>>,
) -> TirPipelineRun {
    let environment = Arc::clone(&options.environment);
    run_cached_tir_pipeline_with_preparation(
        functions,
        options,
        |function| preprocess_native_tir_input(&environment, function),
        PreparationKey::NativeAuthored,
        bodies,
    )
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum PreparationKey {
    Prepared,
    NativeAuthored,
}

fn run_cached_tir_pipeline_with_preparation<F>(
    functions: &[FunctionIR],
    options: TirPipelineRunOptions<'_>,
    preprocess_before_lowering: F,
    preparation_key: PreparationKey,
    addressed_bodies: &BTreeMap<FunctionId, Arc<molt_ir::addressed_program::ResolvedBody>>,
) -> TirPipelineRun
where
    F: Fn(&mut Cow<'_, FunctionIR>) + Sync,
{
    let environment = options.environment.as_ref();
    // Reusing optimized TIR would suppress pass dumps, audits and instruments.
    let cache_reuse_allowed =
        !options.tir_dump && !options.tir_stats && !environment.compilation_diagnostics_requested();
    let mut cached_tir_custody =
        CachedTirCustody::new(options.target_info, Arc::clone(&options.environment));
    let mut tir_cache = match &options.cache {
        TirCacheLocation::ProcessRoot => {
            CompilationCache::open_backend_namespace(environment, &options.product)
        }
        TirCacheLocation::Root(root) => Some(CompilationCache::open_backend_namespace_under(
            environment,
            &options.product,
            root.clone(),
        )),
        TirCacheLocation::Directory(directory) => {
            Some(CompilationCache::open(environment, directory.clone()))
        }
    };
    let retain_local_inputs =
        options.retain_archive_local_inputs && cache_reuse_allowed && tir_cache.is_some();
    let defer_native_preparation = preparation_key == PreparationKey::NativeAuthored
        && cache_reuse_allowed
        && tir_cache.is_some();
    cached_tir_custody.archive_local_inputs = retain_local_inputs.then(BTreeMap::new);
    // The document table: digests and cached bodies name callees by symbol,
    // and restore relocates them to this document's ids (I5).
    let table = molt_ir::FunctionTable::of(functions);
    let symbol_ids = molt_ir::function_table::function_ids_by_symbol(functions);
    let mut work_items = functions
        .iter()
        .enumerate()
        .filter(|(_, function)| options.process_externs || !function.is_extern)
        .map(|(index, function)| {
            let id = FunctionId::from_index(index);
            TirPreparationWorkItem {
                id,
                op_count: addressed_bodies
                    .get(&id)
                    .map_or(function.ops.len(), |body| body.operation_count()),
            }
        })
        .peekable();
    let mut uncached_count = 0usize;
    let mut cache_read_batches = 0usize;
    let mut optimization_waves = 0usize;
    let mut skipped_native_preparations = 0usize;
    let mut opened_addressed_bodies = 0usize;
    if work_items.peek().is_some() {
        let plan = options.resource_plan;
        let batch_native_admission =
            defer_native_preparation && retain_local_inputs && !addressed_bodies.is_empty();
        // The worker plan bounds lowering scratch. Archive admission only
        // prepares keys and restores bodies already needed by the module.
        // Deferred source handles witness that this request can reuse an app
        // generation. Cold and non-archive requests keep their existing waves.
        let (admission_rows, admission_ops) = if batch_native_admission {
            (
                TIR_OPTIMIZATION_BATCH_FUNCTION_LIMIT,
                TIR_OPTIMIZATION_BATCH_OP_BUDGET,
            )
        } else {
            (plan.wave_function_limit, plan.wave_op_budget)
        };
        let mut work_batches =
            partition_work_items_with_limits(work_items, admission_rows, admission_ops, |item| {
                item.op_count
            });
        let ordinary_batches: Vec<_> = if batch_native_admission {
            Vec::new()
        } else {
            work_batches.by_ref().collect()
        };
        let ordinary_batch_count = ordinary_batches.len();
        let tir_start = std::time::Instant::now();
        let report_admission =
            batch_native_admission && environment.enabled(BackendEnv::MOLT_BACKEND_TIMING);
        let mut admission_time = std::time::Duration::ZERO;
        let mut optimization_time = std::time::Duration::ZERO;
        let mut largest_read_rows = 0usize;
        let mut largest_read_ops = 0usize;
        let mut largest_wave_rows = 0usize;
        let mut largest_wave_ops = 0usize;
        let mut cache_prefix =
            preparation_key_prefix(options.cache_flavor, &cached_tir_custody.target_contract);
        if retain_local_inputs {
            cache_prefix.field(b"archive-local-answer", b"summary-v1");
        }
        if defer_native_preparation {
            cache_prefix.field(
                b"authored-source-preparation",
                b"native-phi-to-store-load-v1",
            );
        }
        let prepare_at_lookup: &(dyn Fn(&mut Cow<'_, FunctionIR>) + Sync) =
            if defer_native_preparation {
                &|_| {}
            } else {
                &preprocess_before_lowering
            };
        let tir_pool = options.thread_pools.pool(plan.threads);
        for (batch_index, batch_items) in
            ordinary_batches.into_iter().chain(work_batches).enumerate()
        {
            let admission_start = report_admission.then(std::time::Instant::now);
            let prepare = |work_item: &TirPreparationWorkItem| TirOptimizationInput {
                id: work_item.id,
                authored_ops: work_item.op_count,
                prepared_function: PreparedTirFunction::new(
                    environment,
                    &functions[work_item.id.index()],
                    &table,
                    &cache_prefix,
                    options
                        .source_contracts
                        .and_then(|rows| rows[work_item.id.index()]),
                    prepare_at_lookup,
                ),
            };
            let inputs: Vec<_> = tir_pool.install(|| {
                if batch_native_admission && plan.threads == 1 {
                    return batch_items.iter().map(prepare).collect();
                }
                batch_items.par_iter().map(prepare).collect()
            });
            let ordinary_prepared = (!batch_native_admission).then(|| {
                let ops = inputs
                    .iter()
                    .map(|input| input.prepared_function.function.ops.len())
                    .sum::<usize>();
                (inputs.len(), ops)
            });
            // The cache admits each envelope before restoring and verifying
            // the body against this program's symbol table.
            let mut cached_bodies = tir_cache
                .as_mut()
                .filter(|_| cache_reuse_allowed)
                .map(|cache| {
                    cache_read_batches += 1;
                    if report_admission {
                        largest_read_rows = largest_read_rows.max(inputs.len());
                        largest_read_ops = largest_read_ops
                            .max(inputs.iter().map(|input| input.authored_ops).sum());
                    }
                    let keys: Vec<_> = inputs
                        .iter()
                        .map(|input| input.prepared_function.content_hash.as_str())
                        .collect();
                    cache.read_many(
                        &keys,
                        |payload| {
                            // A fixed-width fired set ends every entry.
                            let (payload, fired) = payload.split_last_chunk::<8>()?;
                            let fired = PassSet::from_bits(u64::from_le_bytes(*fired))?;
                            let (wire, summary) = if retain_local_inputs {
                                // A fixed-width offset ends the local cache record.
                                // Only the prefix is canonical TIR wire.
                                let (record, offset) = payload.split_last_chunk::<8>()?;
                                let offset = usize::try_from(u64::from_le_bytes(*offset)).ok()?;
                                let (wire, summary) = record.split_at_checked(offset)?;
                                (wire, Some(rmp_serde::from_slice(summary).ok()?))
                            } else {
                                (payload, None)
                            };
                            let body =
                                super::serialize::deserialize_tir_function(wire, &|symbol| {
                                    symbol_ids.get(symbol).copied()
                                })?;
                            Some((
                                body,
                                fired,
                                summary
                                    .map(|facts| LocalTirAnswer::of_wire(wire).with_summary(facts)),
                            ))
                        },
                        |indices, read| {
                            if indices.len() <= 1 {
                                return indices.map(read).collect();
                            }
                            tir_pool.install(|| {
                                if batch_native_admission && plan.threads == 1 {
                                    return indices.map(read).collect();
                                }
                                indices.into_par_iter().map(read).collect()
                            })
                        },
                    )
                })
                .into_iter()
                .flatten()
                .map(Option::flatten);
            let mut misses = Vec::new();
            for prepared in inputs {
                let id = prepared.id;
                if let Some((cached_tir_func, fired, local_answer)) = cached_bodies.next().flatten()
                {
                    skipped_native_preparations += usize::from(defer_native_preparation);
                    let func_ir = &functions[id.index()];
                    assert_eq!(
                        func_ir.return_abi, cached_tir_func.return_abi,
                        "cached TIR must preserve the authored function return ABI"
                    );
                    cached_tir_custody.insert(id, cached_tir_func, fired, local_answer);
                } else {
                    misses.push(prepared);
                }
            }
            if let Some(start) = admission_start {
                admission_time += start.elapsed();
            }

            let (ordinary_wave, archive_waves) = if batch_native_admission {
                (
                    None,
                    Some(partition_work_items_with_limits(
                        misses,
                        plan.wave_function_limit,
                        plan.wave_op_budget,
                        |input| input.authored_ops,
                    )),
                )
            } else {
                // Filtering out hits cannot grow an already bounded wave.
                (Some(misses), None)
            };
            for misses in ordinary_wave
                .into_iter()
                .chain(archive_waves.into_iter().flatten())
            {
                optimization_waves += usize::from(!misses.is_empty());
                uncached_count += misses.len();
                let authored_ops = if batch_native_admission {
                    misses.iter().map(|input| input.authored_ops).sum::<usize>()
                } else {
                    0
                };
                if report_admission {
                    largest_wave_rows = largest_wave_rows.max(misses.len());
                    largest_wave_ops = largest_wave_ops.max(authored_ops);
                }
                opened_addressed_bodies += misses
                    .iter()
                    .filter(|input| addressed_bodies.contains_key(&input.id))
                    .count();
                if let Some(prefix) = options.progress_prefix
                    && !misses.is_empty()
                {
                    if ordinary_batch_count == 1 {
                        eprintln!(
                            "{prefix}: TIR optimizing {} uncached functions with {} worker(s)",
                            misses.len(),
                            plan.threads,
                        );
                    } else if let Some((prepared_rows, prepared_ops)) = ordinary_prepared {
                        let input_stage = if defer_native_preparation {
                            "source"
                        } else {
                            "prepared"
                        };
                        eprintln!(
                            "{prefix}: TIR wave {}/{} ({} uncached / {} {input_stage} functions, {} {input_stage} ops / budget {})",
                            batch_index + 1,
                            ordinary_batch_count,
                            misses.len(),
                            prepared_rows,
                            prepared_ops,
                            plan.wave_op_budget,
                        );
                    } else {
                        eprintln!(
                            "{prefix}: TIR optimization wave {optimization_waves} ({} uncached functions, {} authored ops / budget {})",
                            misses.len(),
                            authored_ops,
                            plan.wave_op_budget,
                        );
                    }
                }
                let optimization_start = report_admission.then(std::time::Instant::now);
                let results: Vec<_> = tir_pool.install(|| {
                    misses
                        .into_par_iter()
                        .map(|mut input| {
                            let prepared = &mut input.prepared_function.function;
                            let addressed = addressed_bodies.get(&input.id);
                            if let Some(body) = addressed {
                                let (source, _) = body
                                    .as_ref()
                                    .clone()
                                    .materialize()
                                    .expect("resolved addressed source remains materializable");
                                *prepared = Cow::Owned(source);
                            }
                            if defer_native_preparation || addressed.is_some() {
                                preprocess_native_tir_input(
                                    environment,
                                    &mut input.prepared_function.function,
                                );
                            }
                            let output = optimize_tir_input(
                                environment,
                                input,
                                &cached_tir_custody.target_info,
                                options.tir_dump,
                                options.tir_stats,
                            );
                            let summary = retain_local_inputs
                                .then(|| LocalFunctionSummary::of_body(&output.tir_func, &table));
                            (output, summary)
                        })
                        .collect()
                });

                for (output, summary) in results {
                    let func_ir = &functions[output.id.index()];
                    assert_eq!(
                        func_ir.return_abi, output.tir_func.return_abi,
                        "optimized TIR must preserve the authored function return ABI"
                    );
                    let name = &func_ir.name;
                    let mut bytes =
                        super::serialize::serialize_tir_function(&output.tir_func, &table)
                            .unwrap_or_else(|error| {
                                panic!(
                                    "cached TIR serialization failed for '{}': {error}",
                                    output.tir_func.name
                                )
                            });
                    let local_answer = summary.map(|summary| {
                        let answer = LocalTirAnswer::of_wire(&bytes);
                        let offset = bytes.len() as u64;
                        rmp_serde::encode::write_named(&mut bytes, &summary)
                            .expect("local TIR summary serialization");
                        bytes.extend_from_slice(&offset.to_le_bytes());
                        answer.with_summary(summary)
                    });
                    bytes.extend_from_slice(&output.fired.bits().to_le_bytes());
                    if let Some(Err(error)) = tir_cache
                        .as_mut()
                        .map(|cache| cache.put(&output.content_hash, &bytes))
                    {
                        match error {
                            CompilationCacheWriteError::Integrity(error) => {
                                panic!(
                                    "persistent TIR cache rejected artifact for '{}': {error}",
                                    name
                                )
                            }
                            CompilationCacheWriteError::Unavailable(error) => {
                                eprintln!(
                                    "MOLT_CACHE: TIR cache unavailable for '{}': {error}",
                                    name
                                );
                            }
                        }
                    }
                    cached_tir_custody.insert(
                        output.id,
                        output.tir_func,
                        output.fired,
                        local_answer,
                    );
                }
                if let Some(start) = optimization_start {
                    optimization_time += start.elapsed();
                }
            }
        }

        if report_admission {
            eprintln!(
                "MOLT_BACKEND_TIMING: archive local TIR admission batches={cache_read_batches} hits={skipped_native_preparations} misses={uncached_count} largest_batch_rows={largest_read_rows} largest_batch_source_ops={largest_read_ops} batch_row_limit={admission_rows} batch_op_limit={admission_ops} workers={} optimization_waves={optimization_waves} largest_wave_rows={largest_wave_rows} largest_wave_source_ops={largest_wave_ops} optimization_wave_row_limit={} optimization_wave_op_limit={} admission_us={} optimization_us={}",
                plan.threads,
                plan.wave_function_limit,
                plan.wave_op_budget,
                admission_time.as_micros(),
                optimization_time.as_micros(),
            );
        }
        if let Some(prefix) = options.progress_prefix
            && uncached_count > 0
        {
            let elapsed = if report_admission {
                optimization_time
            } else {
                tir_start.elapsed()
            };
            eprintln!(
                "{prefix}: TIR parallel optimization took {elapsed:.2?} for {uncached_count} functions"
            );
        }
    }
    if cache_reuse_allowed {
        cached_tir_custody.finalization_cache = tir_cache;
    }

    TirPipelineRun {
        cached_tir: cached_tir_custody,
        uncached_count,
        cache_read_batches,
        optimization_waves,
        skipped_native_preparations,
        opened_addressed_bodies,
    }
}

/// Whether `body` holds an operation SimpleIR cannot express: one the late
/// lowering stage, or a final-TIR target's mid pipeline, introduced.
fn has_final_tir_operations(body: &TirFunction) -> bool {
    use molt_ir::tir::op_kinds_generated::opcode_canonical_kind_table;
    body.blocks()
        .flat_map(|block| &block.ops)
        .any(|op| opcode_canonical_kind_table(op.opcode).is_none())
}

/// Partition optimized bodies before the terminal ownership phase.
///
/// Only newly generated stubs/chunks lose their old function analysis. Every
/// unchanged function keeps its optimized TIR; its cache is neither rehashed
/// nor rebuilt. Transport allocations and reads must enter DropInsertion along
/// with the body they serve, never inherit another function's completed drops.
pub fn partition_cached_functions_before_drops(
    ir: &mut crate::SimpleIR,
    cached_tir: &mut CachedTirCustody,
    max_ops: usize,
    entries: Option<&[Option<CompiledExecutionEntry>]>,
) -> BTreeMap<FunctionId, FunctionId> {
    let environment = Arc::clone(&cached_tir.environment);
    let environment = environment.as_ref();
    // Final-TIR consumers never project ordinary functions. Only the structural
    // splitter still consumes SimpleIR, before terminal drops and late expansions.
    let mut needs_split = false;
    for (index, function) in ir
        .functions
        .iter_mut()
        .enumerate()
        .filter(|(_, function)| !function.is_extern)
    {
        // The cached body owns the executable program. A refused split must
        // retain that body, without keeping the source or its stale callees.
        function.ops = Vec::new();
        let body = &cached_tir.optimized_tir[&FunctionId::from_index(index)];
        if body.operation_count() > max_ops {
            // A final-TIR target's mid pipeline may already emit operations
            // with no SimpleIR form (checked_int_loops' inline-int entry
            // guard). The splitter cannot see such a body; it stays whole,
            // as a refused split does, and the build records why.
            if has_final_tir_operations(body) {
                trace_tir_function_stage(
                    environment,
                    &function.name,
                    "split_refused_final_tir_operations",
                    body.operation_count(),
                );
                continue;
            }
            let projection = super::lower_to_simple::lower_to_simple_ir(environment, body);
            if projection.len() > max_ops {
                function.ops = projection;
                needs_split = true;
            }
        }
    }
    if !needs_split {
        return BTreeMap::new();
    }
    let sources =
        crate::passes::split_megafunctions_at_limit(ir, max_ops, entries, |f| !f.ops.is_empty());
    let changed: molt_ir::FunctionSet = sources.keys().chain(sources.values()).copied().collect();
    for (index, function) in ir.functions.iter_mut().enumerate() {
        let id = FunctionId::from_index(index);
        if changed.contains(id) {
            // Only stubs and chunks acquired new SSA boundaries. Use their
            // new parameter and dominance facts before terminal drop insertion.
            let target_info = &cached_tir.target_info;
            let mut tir = super::lower_from_simple::lower_to_tir_for_target(
                environment,
                function,
                target_info,
            );
            super::type_refine::refine_types(&mut tir);
            let runs = super::passes::run_pipeline(environment, &mut tir, target_info);
            super::type_refine::refine_types(&mut tir);
            cached_tir.insert(id, tir, PassRun::fired(&runs), None);
        }
        function.ops = Vec::new();
    }
    sources
}

/// What the TIR pipeline produced for one emitted object: a digest of its
/// terminal TIR and the passes that fired (design 25, "Program digest and
/// early cutoff"). The build record carries both to the keyed-result reader.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct LateTirFacts {
    pub digest: [u8; 32],
    pub passes_fired: PassSet,
}

impl LateTirFacts {
    pub const ENCODED_LEN: usize = 40;

    /// The digest, then the fired set's bits little-endian.
    pub fn to_bytes(self) -> [u8; Self::ENCODED_LEN] {
        let mut bytes = [0; Self::ENCODED_LEN];
        bytes[..32].copy_from_slice(&self.digest);
        bytes[32..].copy_from_slice(&self.passes_fired.bits().to_le_bytes());
        bytes
    }

    /// The facts [`Self::to_bytes`] wrote, or `None` if a bit names no pass.
    pub fn from_bytes(bytes: &[u8; Self::ENCODED_LEN]) -> Option<Self> {
        let (digest, bits) = bytes.split_first_chunk::<32>()?;
        Some(Self {
            digest: *digest,
            passes_fired: PassSet::from_bits(u64::from_le_bytes(bits.try_into().ok()?))?,
        })
    }
}

/// The final bodies of a document, one per row in row order (`is_extern`,
/// body), and the specialized clones the module phase appended after the
/// source rows (design 78, slice 3).
pub struct TirOwnedModule {
    pub functions: Vec<(bool, TirFunction)>,
    pub clones: Vec<super::passes::type_flow::SpecializedClone>,
    /// A row here owns its terminal body. Its parallel `functions` entry
    /// supplies the admitted header only and must not be lowered.
    pub archive_bodies: BTreeMap<molt_ir::FunctionId, ArchiveTerminalBody>,
    /// [`CachedTirCustody`]'s fired set for the bodies this module took.
    pub passes_fired: PassSet,
}

impl TirOwnedModule {
    /// Give each clone the source row of its origin under the clone's
    /// symbol, so `functions` (the document's SimpleIR rows) stays aligned
    /// with [`Self::functions`]. A clone is another compiled entry of its
    /// origin: the same parameters, custody and linkage signature.
    pub fn append_clone_rows(&self, functions: &mut Vec<FunctionIR>) {
        for clone in &self.clones {
            assert_eq!(
                functions.len(),
                clone.id.index(),
                "clone rows follow the document's rows in order"
            );
            let origin = &mut functions[clone.origin.index()];
            let ops = std::mem::take(&mut origin.ops);
            let mut row = origin.clone();
            origin.ops = ops;
            row.name = self.functions[clone.id.index()].1.name.clone();
            functions.push(row);
        }
    }
}

/// Consume source bodies during assembly when the caller owns them; borrowed
/// sources (for diagnostics) stay untouched. No local SimpleIR ops are read.
pub fn run_owned_module_pipeline_from_cached_tir<F: Borrow<FunctionIR>>(
    functions: impl IntoIterator<Item = F>,
    cached_tir: &mut CachedTirCustody,
    options: TirOwnedModulePipelineOptions<'_>,
) -> TirOwnedModule {
    let environment = Arc::clone(&cached_tir.environment);
    let environment = environment.as_ref();
    let mut clones = Vec::new();
    let mut tir_functions = take_ordered_tir_functions_from_cached_tir(
        functions,
        cached_tir,
        options.missing_tir_context,
    );
    let captured_writes =
        super::passes::call_binding::bind_captured_calls(environment, &mut tir_functions);
    let archive_inputs = cached_tir.archive_local_inputs.take();
    assert!(archive_inputs.is_none() || options.mode == TirOwnedModulePipelineMode::ModulePhase);
    let target_info = &cached_tir.target_info;
    // Finalization consumes this custody. Retire the resident cache before
    // LLVM/Cranelift codegen starts retaining its own module-sized products.
    let mut finalization_store = cached_tir.finalization_cache.take();
    let mut finalization_cache = finalization_store.as_mut().map(|store| {
        let mut cache = super::drop_phase::FinalizationCache::with_inputs(
            environment,
            store,
            &cached_tir.target_contract,
            archive_inputs,
        );
        cache.set_archive_source_rows(tir_functions.len());
        cache.record_preterminal_writes(captured_writes.iter());
        cache
    });
    let table = molt_ir::FunctionTable::from_rows(tir_functions.iter().map(|(is_extern, func)| {
        let kind = if *is_extern {
            molt_ir::function_table::FunctionRowKind::Extern
        } else {
            molt_ir::function_table::FunctionRowKind::Body
        };
        (func.name.as_str(), kind)
    }));
    let mut rows = Vec::with_capacity(tir_functions.len());
    let mut bodies = Vec::new();
    for (index, (external, function)) in tir_functions.into_iter().enumerate() {
        if external {
            rows.push(Some((true, function)));
        } else {
            rows.push(None);
            bodies.push((molt_ir::FunctionId::from_index(index), function));
        }
    }
    let mut module = TirModule::from_document(options.module_name, table, bodies);
    match options.mode {
        TirOwnedModulePipelineMode::ModulePhase => {
            let outcome = super::module_phase::run_module_pipeline(
                environment,
                &mut module,
                target_info,
                options.non_inlinable,
                options.linkage,
                options.cell_registry,
                finalization_cache.as_mut(),
            );
            // Specialized clones are rows after the source rows.
            rows.resize_with(module.table.len(), || None);
            clones = outcome.clones;
        }
        TirOwnedModulePipelineMode::ObjectConstituent => {
            // Publication supplies the signature and the declaration supplies
            // the physical entry. Neither requires the callee's body here.
            super::module_phase::bind_module_calls(environment, &mut module, options.linkage);
            super::drop_phase::finalize_module_drops(
                environment,
                &mut module,
                target_info,
                options.linkage,
                finalization_cache.as_mut(),
            );
        }
    }
    for (id, function) in module.ids.into_iter().zip(module.functions) {
        rows[id.index()] = Some((false, function));
    }
    tir_functions = rows
        .into_iter()
        .map(|row| row.expect("every row returns from call binding and finalization"))
        .collect();
    TirOwnedModule {
        functions: tir_functions,
        passes_fired: cached_tir.passes_fired,
        clones,
        archive_bodies: finalization_cache
            .as_mut()
            .map_or_else(BTreeMap::new, |cache| cache.take_archive_bodies()),
    }
}

fn take_ordered_tir_functions_from_cached_tir<F: Borrow<FunctionIR>>(
    functions: impl IntoIterator<Item = F>,
    cached_tir: &mut CachedTirCustody,
    missing_tir_context: &str,
) -> Vec<(bool, TirFunction)> {
    let environment = Arc::clone(&cached_tir.environment);
    let environment = environment.as_ref();
    functions
        .into_iter()
        .enumerate()
        .map(|(index, source)| {
            let func_ir = source.borrow();
            let tir_func = if func_ir.is_extern {
                super::lower_from_simple::lower_to_tir(environment, func_ir)
            } else {
                cached_tir.remove_required(
                    FunctionId::from_index(index),
                    &func_ir.name,
                    missing_tir_context,
                )
            };
            (func_ir.is_extern, tir_func)
        })
        .collect()
}

fn optimize_tir_input(
    environment: &BackendEnvironment,
    input: TirOptimizationInput,
    target_info: &TargetInfo,
    tir_dump: bool,
    tir_stats: bool,
) -> TirOptimizationOutput {
    let PreparedTirFunction {
        function: tmp_func,
        content_hash,
    } = input.prepared_function;

    let func_name = tmp_func.name.clone();
    let mut tir_func =
        super::lower_from_simple::lower_to_tir_for_target(environment, &tmp_func, target_info);
    drop(tmp_func);
    if trace_tir_function_enabled(environment, &func_name) {
        trace_tir_blocks(&func_name, "after_lower_to_tir", &tir_func);
    }
    super::type_refine::refine_types(&mut tir_func);
    if trace_tir_function_enabled(environment, &func_name) {
        trace_tir_blocks(&func_name, "after_refine_1", &tir_func);
    }
    let stats = super::passes::run_pipeline(environment, &mut tir_func, target_info);
    if trace_tir_function_enabled(environment, &func_name) {
        trace_tir_blocks(&func_name, "after_pipeline", &tir_func);
    }
    super::type_refine::refine_types(&mut tir_func);
    if trace_tir_function_enabled(environment, &func_name) {
        trace_tir_blocks(&func_name, "after_refine_2", &tir_func);
    }
    if tir_dump {
        eprintln!("{}", super::printer::print_function(&tir_func));
    }
    if tir_stats {
        for PassRun { pass, stats: s } in &stats {
            eprintln!(
                "[TIR] {}: {} values changed, {} attrs changed, {} removed, {} added",
                pass, s.values_changed, s.attrs_changed, s.ops_removed, s.ops_added
            );
        }
    }
    TirOptimizationOutput {
        id: input.id,
        content_hash,
        tir_func,
        fired: PassRun::fired(&stats),
    }
}

fn trace_tir_blocks(name: &str, stage: &str, tir_func: &TirFunction) {
    eprintln!(
        "[TIR-TRACE] {name} {stage}: blocks={} ops={}",
        tir_func.block_count(),
        tir_func
            .blocks()
            .map(|block| block.ops.len())
            .sum::<usize>()
    );
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::OpIR;

    fn projection_fixture() -> Vec<FunctionIR> {
        let constant = |name: &str, value| FunctionIR {
            name: name.into(),
            return_abi: molt_ir::FunctionReturnAbi::Value,
            source_file: Some("projection.py".into()),
            execution_context: crate::ExecutionContextPolicy::Inherited,
            ops: vec![
                OpIR {
                    kind: molt_ir::OpKind::Const,
                    value: Some(value),
                    out: Some("authored".into()),
                    ..OpIR::new(molt_ir::OpKind::Const)
                },
                OpIR {
                    kind: molt_ir::OpKind::Ret,
                    args: Some(vec!["authored".into()]),
                    ..OpIR::new(molt_ir::OpKind::Ret)
                },
            ],
            ..FunctionIR::default()
        };
        vec![
            constant("first", 41),
            FunctionIR {
                name: "external".into(),
                is_extern: true,
                return_abi: molt_ir::FunctionReturnAbi::Value,
                ..FunctionIR::default()
            },
            constant("last", 23),
        ]
    }

    fn projection_test_options<'a>(cache_dir: &std::path::Path) -> TirPipelineRunOptions<'a> {
        TirPipelineRunOptions {
            environment: Default::default(),
            thread_pools: Arc::default(),
            product: Default::default(),
            source_contracts: None,
            target_info: TargetInfo::native_release_fast(),
            cache_flavor: TirPipelineCacheFlavor::FactGraph,
            cache: TirCacheLocation::Directory(cache_dir.to_path_buf()),
            retain_archive_local_inputs: false,
            process_externs: false,
            tir_dump: false,
            tir_stats: false,
            progress_prefix: None,
            resource_plan: TirOptimizationResourcePlan {
                threads: 2,
                wave_function_limit: 2,
                wave_op_budget: 16,
            },
        }
    }

    fn cached_body_bytes(run: &TirPipelineRun) -> Vec<(String, Vec<u8>)> {
        run.cached_tir
            .optimized_tir
            .values()
            .map(|tir| {
                (
                    tir.name.clone(),
                    super::super::serialize::serialize_tir_function(tir, &Default::default())
                        .unwrap(),
                )
            })
            .collect()
    }

    #[test]
    fn addressed_native_local_hit_keeps_source_closed_and_miss_opens_it() {
        use molt_ir::addressed_program::{AddressedProgram, encode_complete_lease, encode_lease};
        use molt_ir::{BackendIrDocument, FunctionId, SimpleIR};

        let root =
            std::env::temp_dir().join(format!("molt-addressed-local-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        let functions = projection_fixture();
        let table = molt_ir::FunctionTable::of(&functions);
        let contracts = functions
            .iter()
            .map(|row| Some(ResolvedFunctionIrContract::of(row, &table).unwrap()))
            .collect::<Vec<_>>();
        let options = |path: &std::path::Path| {
            let mut result = projection_test_options(path);
            result.source_contracts = Some(&contracts);
            result.retain_archive_local_inputs = true;
            result.cache_flavor = TirPipelineCacheFlavor::Native;
            result.resource_plan.threads = 1;
            result.resource_plan.wave_function_limit = 1;
            result
        };
        let cold = run_cached_native_archive_tir_pipeline(&functions, options(&root));
        assert_eq!(cold.cache_read_batches, 2);
        assert_eq!(cold.optimization_waves, 2);
        let ordinary_root = root.join("ordinary");
        let ordinary_options = || {
            let mut result = options(&ordinary_root);
            result.retain_archive_local_inputs = false;
            result
        };
        let ordinary_cold = run_cached_tir_pipeline(&functions, ordinary_options(), |_| {});
        let ordinary_warm = run_cached_tir_pipeline(&functions, ordinary_options(), |_| {});
        assert_eq!(ordinary_cold.cache_read_batches, 2);
        assert_eq!(ordinary_cold.optimization_waves, 2);
        assert_eq!(ordinary_warm.cache_read_batches, 2);
        assert_eq!(ordinary_warm.optimization_waves, 0);
        assert_eq!(cached_body_bytes(&ordinary_cold), cached_body_bytes(&cold));
        assert_eq!(cached_body_bytes(&ordinary_warm), cached_body_bytes(&cold));
        let document = BackendIrDocument {
            ir: SimpleIR {
                functions,
                profile: None,
            },
            module_registry: None,
            code_slots: Default::default(),
        };
        let full = encode_complete_lease(&document).unwrap();
        let admitted =
            AddressedProgram::from_msgpack_reader_keeping_wire(&mut full.as_slice()).unwrap();
        let stored = admitted
            .shipped_wire()
            .map(|(key, body)| (key, body.clone()))
            .collect::<BTreeMap<_, _>>();
        let partial = encode_lease(&document, |_| false).unwrap();
        let mut program =
            AddressedProgram::from_msgpack_reader_keeping_wire(&mut partial.as_slice())
                .unwrap()
                .resolve(|_, key| stored.get(key).cloned())
                .unwrap();
        let headers = program
            .declarations()
            .iter()
            .map(|row| row.header())
            .collect::<Vec<_>>();
        let bodies = headers
            .iter()
            .enumerate()
            .filter(|(_, row)| !row.is_extern)
            .map(|(index, _)| {
                let id = FunctionId::from_index(index);
                let body = program.take_body(id).unwrap();
                (id, Arc::new(body))
            })
            .collect();
        let warm =
            run_cached_addressed_native_archive_tir_pipeline(&headers, options(&root), &bodies);
        assert_eq!(warm.opened_addressed_bodies, 0);
        assert_eq!(warm.skipped_native_preparations, 2);
        assert_eq!(warm.cache_read_batches, 1);
        assert_eq!(warm.optimization_waves, 0);
        let mut parallel_options = options(&root);
        parallel_options.resource_plan.threads = 2;
        let parallel =
            run_cached_addressed_native_archive_tir_pipeline(&headers, parallel_options, &bodies);
        assert_eq!(parallel.cache_read_batches, 1);
        assert_eq!(parallel.optimization_waves, 0);
        let miss = run_cached_addressed_native_archive_tir_pipeline(
            &headers,
            options(&root.join("missing")),
            &bodies,
        );
        assert_eq!(miss.opened_addressed_bodies, 2);
        assert_eq!(miss.cache_read_batches, 1);
        assert_eq!(miss.optimization_waves, 2);
        let mixed_root = root.join("mixed");
        let mut seed_options = options(&mixed_root);
        seed_options.source_contracts = Some(&contracts[..1]);
        run_cached_native_archive_tir_pipeline(&document.ir.functions[..1], seed_options);
        let seed_artifacts: Vec<_> = std::fs::read_dir(mixed_root.join("functions"))
            .unwrap()
            .map(|entry| entry.unwrap().path())
            .filter(|path| path.extension().is_some_and(|extension| extension == "bin"))
            .collect();
        let [seed_artifact] = seed_artifacts.as_slice() else {
            panic!("expected exactly one seeded local answer");
        };
        let mixed = run_cached_addressed_native_archive_tir_pipeline(
            &headers,
            options(&mixed_root),
            &bodies,
        );
        assert_eq!(mixed.opened_addressed_bodies, 1);
        assert_eq!(mixed.skipped_native_preparations, 1);
        assert_eq!(mixed.cache_read_batches, 1);
        assert_eq!(mixed.optimization_waves, 1);
        std::fs::write(seed_artifact, b"truncated local TIR envelope").unwrap();
        let repaired = run_cached_addressed_native_archive_tir_pipeline(
            &headers,
            options(&mixed_root),
            &bodies,
        );
        assert_eq!(repaired.opened_addressed_bodies, 1);
        assert_eq!(repaired.skipped_native_preparations, 1);
        assert_eq!(repaired.optimization_waves, 1);
        assert_eq!(
            repaired
                .cached_tir
                .finalization_cache
                .as_ref()
                .unwrap()
                .stats()
                .telemetry
                .corruptions,
            1
        );
        assert_eq!(cached_body_bytes(&warm), cached_body_bytes(&cold));
        assert_eq!(cached_body_bytes(&parallel), cached_body_bytes(&cold));
        assert_eq!(cached_body_bytes(&miss), cached_body_bytes(&cold));
        assert_eq!(cached_body_bytes(&mixed), cached_body_bytes(&cold));
        assert_eq!(cached_body_bytes(&repaired), cached_body_bytes(&cold));
        let _ = std::fs::remove_dir_all(root);
    }

    #[test]
    fn constituent_binds_only_proven_keyword_calls_to_an_external_entry() {
        use molt_ir::call_binding::{KeywordNames, PythonSignature};
        use molt_ir::ir::ParameterCustody::Transferred;
        use molt_ir::{FunctionId, OpKind};

        let signature = PythonSignature {
            positional: vec!["x".into()],
            positional_only: 0,
            keyword_only: vec!["key".into()],
            positional_defaults: 0,
            keyword_only_defaults: vec!["key".into()],
            var_positional: false,
            var_keyword: false,
        };
        let external = FunctionIR {
            name: "provider.lookup".into(),
            params: vec!["x".into(), "key".into()],
            parameter_custody: vec![Transferred; 2],
            return_abi: molt_ir::FunctionReturnAbi::Value,
            is_extern: true,
            ..Default::default()
        };
        for target in [
            TargetInfo::native_release_fast(),
            TargetInfo::llvm_release_fast(),
        ] {
            for (proven, keyword, direct) in [
                (true, "key", true),
                (false, "key", false),
                (true, "x", false),
            ] {
                let mut call = OpIR::new(OpKind::CallKeywords);
                call.callee = Some(FunctionId(0));
                call.proven_target = proven;
                call.args = Some(vec!["callable".into(), "x".into(), "arg".into()]);
                call.out = Some("result".into());
                call.cold_mut().keyword_names = Some(KeywordNames(vec![keyword.into()]));
                call.cold_mut().python_signature = proven.then(|| signature.clone());
                call.cold_mut().argument_custody = Some(vec![Transferred; 3]);
                let mut ret = OpIR::new(OpKind::Ret);
                ret.args = Some(vec!["result".into()]);
                let caller = FunctionIR {
                    name: "consumer.run".into(),
                    params: call.args.clone().unwrap(),
                    execution_context: crate::ExecutionContextPolicy::Inherited,
                    return_abi: molt_ir::FunctionReturnAbi::Value,
                    ops: vec![call, ret],
                    ..Default::default()
                };
                let mut cache = CachedTirCustody::new(target.clone(), Default::default());
                cache.insert(
                    FunctionId(1),
                    super::super::lower_from_simple::lower_to_tir(&Default::default(), &caller),
                    PassSet::default(),
                    None,
                );
                let functions = vec![external.clone(), caller];
                let linkage = molt_ir::linkage_abi::document_signatures(&functions);
                let final_module = run_owned_module_pipeline_from_cached_tir(
                    &functions,
                    &mut cache,
                    TirOwnedModulePipelineOptions {
                        cell_registry: None,
                        module_name: "consumer",
                        non_inlinable: &Default::default(),
                        missing_tir_context: "cross-object keyword binding",
                        mode: TirOwnedModulePipelineMode::ObjectConstituent,
                        linkage: Some(&linkage),
                    },
                );
                let body = &final_module.functions[1].1;
                let calls_entry = body.blocks().flat_map(|block| &block.ops).any(|op| {
                    op.opcode == super::super::OpCode::DirectCall
                        && op.callee == Some(FunctionId(0))
                });
                assert_eq!(
                    calls_entry, direct,
                    "{target:?}, proven={proven}, keyword={keyword}"
                );
            }
        }
    }

    #[test]
    fn body_edit_reuses_unchanged_tir_without_copying_prepared_sources() {
        let cache_dir =
            std::env::temp_dir().join(format!("molt-tir-borrowed-edit-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&cache_dir);
        let mut source = projection_fixture();
        let run = |source: &[FunctionIR], directory: &std::path::Path| {
            run_cached_tir_pipeline(source, projection_test_options(directory), |prepared| {
                // Source identity is an allocation oracle: even a cache hit
                // must reach preparation without materializing another body.
                let authored = source.iter().find(|row| row.name == prepared.name).unwrap();
                assert!(std::ptr::eq(prepared.as_ref(), authored));
            })
        };
        let cold = run(&source, &cache_dir);
        assert_eq!(cold.uncached_count, 2);
        let cold_bytes = cached_body_bytes(&cold);
        assert_eq!(run(&source, &cache_dir).uncached_count, 0);

        source[0].ops[0].value = Some(42);
        let edited = run(&source, &cache_dir);
        assert_eq!(edited.uncached_count, 1);
        let edited_bytes = cached_body_bytes(&edited);
        assert_ne!(edited_bytes[0], cold_bytes[0]);
        assert_eq!(edited_bytes[1], cold_bytes[1]);
        // Fresh optimization is the semantic oracle for the changed program.
        let fresh = run(&source, &cache_dir.join("fresh"));
        assert_eq!(fresh.uncached_count, 2);
        assert_eq!(edited_bytes, cached_body_bytes(&fresh));
        let _ = std::fs::remove_dir_all(cache_dir);
    }

    #[test]
    fn native_archive_admits_source_before_phi_rewrite_and_rebinds_optional_provider() {
        let cache_dir = std::env::temp_dir().join(format!(
            "molt-tir-native-authored-preparation-{}",
            std::process::id(),
        ));
        let _ = std::fs::remove_dir_all(&cache_dir);
        let provider_name = molt_ir::runtime_fn_generated::RuntimeFn::Len.symbol();
        let caller: FunctionIR = serde_json::from_value(serde_json::json!({
            "name": "caller", "params": ["flag", "left", "right"], "return_abi": "value",
            "ops": [
                {"kind": "if", "args": ["flag"]}, {"kind": "else"}, {"kind": "end_if"},
                {"kind": "phi", "args": ["left", "right"], "out": "merged"},
                {"kind": "call", "s_value": provider_name, "args": ["merged"], "out": "result"},
                {"kind": "ret", "args": ["result"]}
            ]
        }))
        .unwrap();
        let provider: FunctionIR = serde_json::from_value(serde_json::json!({
            "name": provider_name, "params": ["value"], "return_abi": "value",
            "ops": [
                {"kind": "const", "value": 7, "out": "number"},
                {"kind": "ret", "args": ["number"]}
            ]
        }))
        .unwrap();

        let run_case = |mut functions: Vec<FunctionIR>, misses, skipped, bound| {
            molt_ir::function_table::resolve_function_references(&mut functions).unwrap();
            let table = molt_ir::FunctionTable::of(&functions);
            let contracts: Vec<_> = functions
                .iter()
                .map(|row| Some(ResolvedFunctionIrContract::of(row, &table).unwrap()))
                .collect();
            let mut options = projection_test_options(&cache_dir);
            options.cache_flavor = TirPipelineCacheFlavor::Native;
            options.source_contracts = Some(&contracts);
            let warm = run_cached_native_archive_tir_pipeline(&functions, options);
            assert_eq!(warm.uncached_count, misses);
            assert_eq!(warm.skipped_native_preparations, skipped);
            let caller = table
                .ids()
                .find(|&id| table.symbol(id) == "caller")
                .unwrap();
            let warm_caller = &warm.cached_tir.optimized_tir[&caller];
            assert_eq!(
                warm_caller.blocks().flat_map(|block| &block.ops).any(|op| {
                    op.callee
                        .is_some_and(|callee| table.symbol(callee) == provider_name)
                }),
                bound
            );
            // Run the original eager phi writer in an empty directory for
            // every transition, so the comparison cannot hit either variant.
            let fresh_dir = cache_dir.join("fresh");
            let _ = std::fs::remove_dir_all(&fresh_dir);
            let mut options = projection_test_options(&fresh_dir);
            options.cache_flavor = TirPipelineCacheFlavor::Native;
            let fresh = run_cached_tir_pipeline(&functions, options, |function| {
                preprocess_native_tir_input(&Default::default(), function)
            });
            assert_eq!(fresh.uncached_count, functions.len());
            for (id, warm_body) in &warm.cached_tir.optimized_tir {
                let fresh_body = &fresh.cached_tir.optimized_tir[id];
                let wire =
                    |body| super::super::serialize::serialize_tir_function(body, &table).unwrap();
                assert_eq!(wire(warm_body), wire(fresh_body), "{}", table.symbol(*id));
            }
            contracts[caller.index()].unwrap()
        };

        let absent = run_case(vec![caller.clone()], 1, 0, false);
        let present = run_case(vec![caller.clone(), provider.clone()], 2, 0, true);
        assert_eq!(absent.portable(), present.portable());
        assert_ne!(absent, present);
        assert_eq!(
            run_case(vec![provider.clone(), caller.clone()], 0, 2, true),
            present
        );

        let mut changed_provider = provider;
        changed_provider.ops[0].value = Some(9);
        assert_eq!(
            run_case(vec![caller.clone(), changed_provider], 1, 1, true),
            present
        );
        assert_eq!(run_case(vec![caller], 0, 1, false), absent);
        let _ = std::fs::remove_dir_all(cache_dir);
    }

    #[test]
    fn archive_local_answers_match_fresh_terminal_bodies_after_a_leaf_edit() {
        let root = std::env::temp_dir().join(format!("molt-archive-local-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        let mut source = projection_fixture();
        let finish = |source: &[FunctionIR], archive| {
            let mut options = projection_test_options(&root);
            options.retain_archive_local_inputs = archive;
            options.cache_flavor = TirPipelineCacheFlavor::Native;
            // A diagnostic request executes the passes instead of restoring
            // local or terminal entries, providing a fresh-body comparison.
            options.tir_stats = !archive;
            let mut run = run_cached_tir_pipeline(source, options, |_| {});
            let retained = run
                .cached_tir
                .archive_local_inputs
                .as_ref()
                .map_or(0, BTreeMap::len);
            assert_eq!(retained, if archive { 2 } else { 0 });
            let mut typed = run_owned_module_pipeline_from_cached_tir(
                source,
                &mut run.cached_tir,
                TirOwnedModulePipelineOptions {
                    cell_registry: None,
                    module_name: "archive-local-answer",
                    non_inlinable: &HashSet::default(),
                    missing_tir_context: "archive local answer test",
                    mode: TirOwnedModulePipelineMode::ModulePhase,
                    linkage: None,
                },
            );
            assert!(run.cached_tir.archive_local_inputs.is_none());
            let table = molt_ir::FunctionTable::of(source);
            let reused = typed.archive_bodies.len();
            let bodies = typed
                .functions
                .into_iter()
                .enumerate()
                .filter(|(_, (external, _))| !external)
                .map(|(index, (_, body))| {
                    let id = molt_ir::FunctionId::from_index(index);
                    if let Some(leaf) = typed.archive_bodies.remove(&id) {
                        leaf.wire().to_vec()
                    } else {
                        super::super::serialize::serialize_tir_function(&body, &table).unwrap()
                    }
                })
                .collect::<Vec<_>>();
            assert!(typed.archive_bodies.is_empty());
            (run.uncached_count, reused, bodies)
        };
        let (cold_misses, cold_reused, cold) = finish(&source, true);
        assert_eq!(cold_misses, 2);
        assert_eq!(cold_reused, 0);
        assert_eq!(finish(&source, true), (0, 2, cold.clone()));
        source[0].ops[0].value = Some(43);
        let (edit_misses, edit_reused, edit) = finish(&source, true);
        assert_eq!(edit_misses, 1);
        assert_eq!(edit_reused, 1);
        assert_ne!(edit[0], cold[0]);
        assert_eq!(edit[1], cold[1]);
        assert_eq!(finish(&source, false), (2, 0, edit));
        let _ = std::fs::remove_dir_all(root);
    }

    #[test]
    fn cold_and_warm_cache_return_identical_tir_and_preserve_source() {
        let cache_dir =
            std::env::temp_dir().join(format!("molt-tir-projection-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&cache_dir);
        let source = projection_fixture();
        let source_bytes = serde_json::to_vec(&source).unwrap();
        // Recreate the historical address, which used the target and semantics
        // but omitted the function wire format. The target is host-specific.
        let options = projection_test_options(&cache_dir);
        let mut legacy_prefix =
            CompilationCacheKey::new(b"molt-cached-tir-prepared-function-key-v2");
        legacy_prefix.field(b"pipeline-semantic-epoch", TIR_PIPELINE_SEMANTIC_EPOCH);
        legacy_prefix.field(b"cache-flavor", options.cache_flavor.cache_discriminant());
        legacy_prefix.field(
            b"target-contract",
            tir_pipeline_target_fingerprint(&options.target_info).as_bytes(),
        );
        let legacy_key = function_content_hash(&source[0], &Default::default(), &legacy_prefix);
        let legacy_wire = b"MOLT:TIRFUNC:v30\0";
        // Seed a valid body at the address used before edge-sensitive
        // MemorySSA, holding the current wire format and target constant.
        let control_dir = cache_dir.join("epoch-control");
        let control =
            run_cached_tir_pipeline(&source, projection_test_options(&control_dir), |_| {});
        let current_key = content_hash_for_function(
            &source[0],
            &molt_ir::FunctionTable::of(&source),
            options.cache_flavor,
            &options.target_info,
        );
        let old_epoch_wire = CompilationCache::open(&options.environment, control_dir)
            .get(&current_key)
            .expect("the control build stores a valid prepared body");
        let mut old_epoch_prefix =
            CompilationCacheKey::new(b"molt-cached-tir-prepared-function-key-v2");
        old_epoch_prefix.field(
            b"pipeline-semantic-epoch",
            b"molt-tir-pipeline-semantics-v4",
        );
        old_epoch_prefix.field(b"tir-function-wire-format", TIR_FUNCTION_CACHE_MAGIC);
        old_epoch_prefix.field(b"cache-flavor", options.cache_flavor.cache_discriminant());
        old_epoch_prefix.field(
            b"target-contract",
            tir_pipeline_target_fingerprint(&options.target_info).as_bytes(),
        );
        let old_epoch_key = function_content_hash(
            &source[0],
            &molt_ir::FunctionTable::of(&source),
            &old_epoch_prefix,
        );
        {
            let mut cache = CompilationCache::open(&options.environment, cache_dir.clone());
            cache.put(&legacy_key, legacy_wire).unwrap();
            cache.put(&old_epoch_key, &old_epoch_wire).unwrap();
        }
        let direct = run_cached_tir_pipeline(&source, projection_test_options(&cache_dir), |_| {});
        assert_eq!(
            direct.uncached_count, 2,
            "an old semantic epoch must miss even when its wire is valid"
        );
        assert_eq!(
            direct
                .cached_tir
                .optimized_tir
                .keys()
                .copied()
                .collect::<Vec<_>>(),
            [FunctionId(0), FunctionId(2)]
        );
        let expected_tir = cached_body_bytes(&direct);
        assert_eq!(expected_tir, cached_body_bytes(&control));
        let direct_hit =
            run_cached_tir_pipeline(&source, projection_test_options(&cache_dir), |_| {});
        assert_eq!(direct_hit.uncached_count, 0);
        assert_eq!(cached_body_bytes(&direct_hit), expected_tir);
        {
            let mut cache = CompilationCache::open(&Default::default(), cache_dir.clone());
            assert_eq!(
                cache.get(&legacy_key).as_deref(),
                Some(legacy_wire.as_slice())
            );
        }
        // A diagnostic request executes the passes even after a cache hit.
        let mut diagnostics = projection_test_options(&cache_dir);
        diagnostics.tir_stats = true;
        let diagnostic = run_cached_tir_pipeline(&source, diagnostics, |_| {});
        assert_eq!(diagnostic.uncached_count, 2);
        assert_eq!(cached_body_bytes(&diagnostic), expected_tir);
        for mode in [
            TirOwnedModulePipelineMode::ModulePhase,
            TirOwnedModulePipelineMode::ObjectConstituent,
        ] {
            let directory = cache_dir.join(format!("{mode:?}"));
            let non_inlinable = HashSet::default();
            let finish = |mut run: TirPipelineRun, diagnostics: bool| {
                assert_eq!(run.cached_tir.finalization_cache.is_some(), !diagnostics);
                let owned = run_owned_module_pipeline_from_cached_tir(
                    &source,
                    &mut run.cached_tir,
                    TirOwnedModulePipelineOptions {
                        cell_registry: None,
                        module_name: "projection_fixture",
                        non_inlinable: &non_inlinable,
                        missing_tir_context: "cold/warm final body verification",
                        mode,
                        linkage: None,
                    },
                );
                assert!(run.cached_tir.finalization_cache.is_none());
                owned
                    .functions
                    .iter()
                    .filter(|(external, _)| !*external)
                    .map(|(_, body)| {
                        super::super::serialize::serialize_tir_function(
                            body,
                            &molt_ir::FunctionTable::of(&source),
                        )
                        .unwrap()
                    })
                    .collect::<Vec<_>>()
            };
            let run = |diagnostics| {
                let mut options = projection_test_options(&directory);
                options.tir_stats = diagnostics;
                finish(
                    run_cached_tir_pipeline(&source, options, |_| {}),
                    diagnostics,
                )
            };
            let cold = run(false);
            assert_eq!(run(false), cold);
            assert_eq!(run(true), cold);
        }
        assert_eq!(serde_json::to_vec(&source).unwrap(), source_bytes);
        let _ = std::fs::remove_dir_all(cache_dir);
    }

    #[test]
    fn cached_and_optimized_bodies_must_preserve_the_authored_return_abi() {
        use std::panic::{AssertUnwindSafe, catch_unwind};
        for cached in [false, true] {
            let cache_dir = std::env::temp_dir().join(format!(
                "molt-tir-return-abi-{}-{cached}",
                std::process::id()
            ));
            let _ = std::fs::remove_dir_all(&cache_dir);
            let source = vec![FunctionIR {
                name: "authored_void".into(),
                return_abi: molt_ir::FunctionReturnAbi::Void,
                ops: vec![OpIR {
                    kind: molt_ir::OpKind::RetVoid,
                    ..OpIR::new(molt_ir::OpKind::RetVoid)
                }],
                ..FunctionIR::default()
            }];
            let before = serde_json::to_vec(&source).unwrap();
            if cached {
                let options = projection_test_options(&cache_dir);
                let key = content_hash_for_function(
                    &source[0],
                    &molt_ir::FunctionTable::of(&source),
                    options.cache_flavor,
                    &options.target_info,
                );
                let mut other_source = projection_fixture().remove(0);
                other_source.name = source[0].name.clone();
                let wrong = super::super::lower_from_simple::lower_to_tir(
                    &Default::default(),
                    &other_source,
                );
                let mut entry =
                    super::super::serialize::serialize_tir_function(&wrong, &Default::default())
                        .unwrap();
                entry.extend_from_slice(&PassSet::default().bits().to_le_bytes());
                let mut cache = CompilationCache::open(&Default::default(), cache_dir.clone());
                cache.put(&key, &entry).unwrap();
            }
            let error = catch_unwind(AssertUnwindSafe(|| {
                run_cached_tir_pipeline(&source, projection_test_options(&cache_dir), |function| {
                    if !cached {
                        function.to_mut().return_abi = molt_ir::FunctionReturnAbi::Value;
                        function.to_mut().ops = projection_fixture().remove(0).ops;
                    }
                })
            }))
            .expect_err("an optimized or cached body must not replace the authored ABI");
            let message = error
                .downcast_ref::<String>()
                .map(String::as_str)
                .or_else(|| error.downcast_ref::<&str>().copied())
                .unwrap();
            let expected = if cached {
                "cached TIR must preserve the authored function return ABI"
            } else {
                "optimized TIR must preserve the authored function return ABI"
            };
            assert!(message.contains(expected), "{message}");
            assert_eq!(
                serde_json::to_vec(&source).unwrap(),
                before,
                "refusal must precede replacement"
            );
            let _ = std::fs::remove_dir_all(cache_dir);
        }
    }

    #[test]
    fn owned_module_assembly_retires_each_source_and_matches_borrowed_order_and_metadata() {
        use std::cell::Cell;
        use std::rc::Rc;
        struct Source {
            function: FunctionIR,
            drops: Rc<Cell<usize>>,
        }
        impl Borrow<FunctionIR> for Source {
            fn borrow(&self) -> &FunctionIR {
                &self.function
            }
        }
        impl Drop for Source {
            fn drop(&mut self) {
                self.drops.set(self.drops.get() + 1);
            }
        }
        let functions = projection_fixture();
        let original = serde_json::to_vec(&functions).unwrap();
        let target_info = TargetInfo::native_release_fast();
        let non_inlinable = HashSet::default();
        let cache = || {
            let mut cache = CachedTirCustody::new(target_info.clone(), Default::default());
            for (index, f) in functions.iter().enumerate().filter(|(_, f)| !f.is_extern) {
                cache.insert(
                    FunctionId::from_index(index),
                    super::super::lower_from_simple::lower_to_tir(&Default::default(), f),
                    PassSet::default(),
                    None,
                );
            }
            cache
        };
        let bytes = |functions: &[(bool, TirFunction)]| {
            functions
                .iter()
                .map(|(external, f)| {
                    (
                        *external,
                        super::super::serialize::serialize_tir_function(f, &Default::default())
                            .unwrap(),
                    )
                })
                .collect::<Vec<_>>()
        };
        for mode in [
            TirOwnedModulePipelineMode::ObjectConstituent,
            TirOwnedModulePipelineMode::ModulePhase,
        ] {
            let options = || TirOwnedModulePipelineOptions {
                cell_registry: None,
                module_name: "owned_source",
                non_inlinable: &non_inlinable,
                missing_tir_context: "owned source test",
                mode,
                linkage: None,
            };
            let borrowed =
                run_owned_module_pipeline_from_cached_tir(&functions, &mut cache(), options())
                    .functions;
            let drops = Rc::new(Cell::new(0));
            let sources = functions
                .clone()
                .into_iter()
                .enumerate()
                .map(|(index, function)| {
                    assert_eq!(
                        drops.get(),
                        index,
                        "previous source must retire before the next is requested"
                    );
                    Source {
                        function,
                        drops: Rc::clone(&drops),
                    }
                });
            let owned = run_owned_module_pipeline_from_cached_tir(sources, &mut cache(), options())
                .functions;
            assert_eq!(drops.get(), 3);
            assert_eq!(bytes(&owned), bytes(&borrowed));
            // Both modes return document order: a position is a FunctionId.
            let _ = mode;
            let expected = vec!["first", "external", "last"];
            assert_eq!(
                owned
                    .iter()
                    .map(|(_, f)| f.name.as_str())
                    .collect::<Vec<_>>(),
                expected
            );
            assert_eq!(owned.iter().filter(|(external, _)| *external).count(), 1);
            for (_, function) in &owned {
                assert_eq!(function.return_abi, molt_ir::FunctionReturnAbi::Value);
            }
        }
        assert_eq!(serde_json::to_vec(&functions).unwrap(), original);
    }

    #[test]
    fn cached_partition_preserves_unmodified_tir_and_plans_every_new_transport() {
        for target in [
            TargetInfo::native_release_fast(),
            TargetInfo::llvm_release_fast(),
        ] {
            let large = FunctionIR {
                name: "split_transport_owner".into(),
                execution_context: crate::ExecutionContextPolicy::Inherited,
                return_abi: molt_ir::FunctionReturnAbi::Value,
                params: vec!["input".into()],
                ops: vec![
                    OpIR {
                        kind: molt_ir::OpKind::Line,
                        value: Some(1),
                        ..OpIR::new(molt_ir::OpKind::Line)
                    },
                    OpIR {
                        kind: molt_ir::OpKind::ListNew,
                        args: Some(vec!["input".into()]),
                        out: Some("kept".into()),
                        ..OpIR::new(molt_ir::OpKind::ListNew)
                    },
                    OpIR {
                        kind: molt_ir::OpKind::Line,
                        value: Some(2),
                        ..OpIR::new(molt_ir::OpKind::Line)
                    },
                    OpIR {
                        kind: molt_ir::OpKind::ListNew,
                        args: Some(vec!["kept".into()]),
                        out: Some("outer".into()),
                        ..OpIR::new(molt_ir::OpKind::ListNew)
                    },
                    OpIR {
                        kind: molt_ir::OpKind::Ret,
                        args: Some(vec!["outer".into()]),
                        ..OpIR::new(molt_ir::OpKind::Ret)
                    },
                ],
                ..FunctionIR::default()
            };
            let unchanged = FunctionIR {
                name: "unchanged".into(),
                return_abi: molt_ir::FunctionReturnAbi::Value,
                params: vec!["arg".into()],
                ops: vec![OpIR {
                    kind: molt_ir::OpKind::Ret,
                    args: Some(vec!["arg".into()]),
                    ..OpIR::new(molt_ir::OpKind::Ret)
                }],
                ..FunctionIR::default()
            };
            let mut ir = crate::SimpleIR {
                functions: vec![large, unchanged],
                profile: None,
            };
            crate::validate_simple_ir(&ir).expect("valid source before outlining");
            let mut cache = CachedTirCustody::new(target.clone(), Default::default());
            for (index, function) in ir.functions.iter().enumerate() {
                cache.insert(
                    FunctionId::from_index(index),
                    super::super::lower_from_simple::lower_to_tir_for_target(
                        &Default::default(),
                        function,
                        &target,
                    ),
                    PassSet::default(),
                    None,
                );
            }
            let unchanged_params = cache.optimized_tir[&FunctionId(1)].param_names.as_ptr();
            // The source row is metadata only. It cannot supply the optimized
            // definition's size, ops or ids to the splitter.
            ir.functions[0].ops.clear();
            let sources = partition_cached_functions_before_drops(&mut ir, &mut cache, 3, None);
            assert!(ir.functions.iter().all(|f| f.ops.is_empty()));
            assert!(sources.keys().any(|chunk| {
                cache.optimized_tir[chunk]
                    .blocks()
                    .flat_map(|block| &block.ops)
                    .any(|op| op.opcode == super::super::ops::OpCode::Index)
            }));
            assert!(!sources.is_empty());
            assert_eq!(
                unchanged_params,
                cache.optimized_tir[&FunctionId(1)].param_names.as_ptr()
            );
            for index in 0..ir.functions.len() {
                let id = FunctionId::from_index(index);
                assert!(cache.contains_function(id));
                assert!(!cache.optimized_tir[&id].drop_placement.complete);
            }
            let signatures = molt_ir::linkage_abi::document_signatures(&ir.functions);
            let final_module = run_owned_module_pipeline_from_cached_tir(
                ir.functions,
                &mut cache,
                TirOwnedModulePipelineOptions {
                    cell_registry: None,
                    module_name: "split_test",
                    non_inlinable: &HashSet::default(),
                    missing_tir_context: "partition test",
                    mode: TirOwnedModulePipelineMode::ObjectConstituent,
                    linkage: Some(&signatures),
                },
            );
            for (_, body) in final_module.functions {
                assert!(
                    body.drop_placement.complete,
                    "{} must receive its own terminal drop plan",
                    body.name
                );
            }
        }
    }

    #[test]
    fn over_limit_body_with_final_tir_operations_stays_whole() {
        // checked_int_loops on a final-TIR target guards a loop with
        // IsInlineInt, which has no SimpleIR form; projecting it for the
        // splitter panicked (the W3 switch made native a final-TIR target).
        let target = TargetInfo::native_release_fast();
        let function = FunctionIR {
            name: "guarded_megafunction".into(),
            return_abi: molt_ir::FunctionReturnAbi::Value,
            params: vec!["input".into()],
            ops: vec![
                OpIR {
                    kind: molt_ir::OpKind::ListNew,
                    args: Some(vec!["input".into()]),
                    out: Some("kept".into()),
                    ..OpIR::new(molt_ir::OpKind::ListNew)
                },
                OpIR {
                    kind: molt_ir::OpKind::ListNew,
                    args: Some(vec!["kept".into()]),
                    out: Some("outer".into()),
                    ..OpIR::new(molt_ir::OpKind::ListNew)
                },
                OpIR {
                    kind: molt_ir::OpKind::Ret,
                    args: Some(vec!["outer".into()]),
                    ..OpIR::new(molt_ir::OpKind::Ret)
                },
            ],
            ..FunctionIR::default()
        };
        let mut ir = crate::SimpleIR {
            functions: vec![function],
            profile: None,
        };
        let mut body = super::super::lower_from_simple::lower_to_tir_for_target(
            &Default::default(),
            &ir.functions[0],
            &target,
        );
        let entry = body.entry_block;
        let input = body.block(entry).args[0].id;
        let guard = body.fresh_value();
        body.block_mut(entry).ops.insert(
            0,
            super::super::ops::TirOp::new(
                super::super::ops::OpCode::IsInlineInt,
                vec![input],
                vec![guard],
            ),
        );
        assert!(has_final_tir_operations(&body));
        let before = body.operation_count();
        let mut cache = CachedTirCustody::new(target, Default::default());
        cache.insert(FunctionId(0), body, PassSet::default(), None);
        let sources = partition_cached_functions_before_drops(&mut ir, &mut cache, 1, None);
        assert!(
            sources.is_empty(),
            "a body SimpleIR cannot express is not split"
        );
        assert!(ir.functions[0].ops.is_empty());
        assert_eq!(
            cache.optimized_tir[&FunctionId(0)].operation_count(),
            before
        );
    }

    #[test]
    fn work_partition_respects_count_and_op_budgets() {
        let by_count: Vec<TirOptimizationWorkItem> = (0..(TIR_OPTIMIZATION_BATCH_FUNCTION_LIMIT
            + 1))
            .map(|index| TirOptimizationWorkItem {
                index,
                content_hash: format!("hash-{index}"),
                op_count: 1,
            })
            .collect();
        let count_batches = partition_tir_optimization_work_items(by_count);
        assert_eq!(count_batches.len(), 2);
        assert_eq!(
            count_batches[0].len(),
            TIR_OPTIMIZATION_BATCH_FUNCTION_LIMIT
        );
        assert_eq!(count_batches[1].len(), 1);

        let by_ops = vec![
            TirOptimizationWorkItem {
                index: 0,
                content_hash: "a".to_string(),
                op_count: TIR_OPTIMIZATION_BATCH_OP_BUDGET / 2,
            },
            TirOptimizationWorkItem {
                index: 1,
                content_hash: "b".to_string(),
                op_count: TIR_OPTIMIZATION_BATCH_OP_BUDGET / 2,
            },
            TirOptimizationWorkItem {
                index: 2,
                content_hash: "c".to_string(),
                op_count: 1,
            },
        ];
        let op_batches = partition_tir_optimization_work_items(by_ops);
        assert_eq!(op_batches.len(), 2);
        assert_eq!(
            op_batches[0]
                .iter()
                .map(|item| item.op_count)
                .sum::<usize>(),
            TIR_OPTIMIZATION_BATCH_OP_BUDGET
        );
        assert_eq!(op_batches[1][0].index, 2);
    }

    #[test]
    fn work_partition_accepts_inflight_limits() {
        let work: Vec<TirOptimizationWorkItem> = (0..5)
            .map(|index| TirOptimizationWorkItem {
                index,
                content_hash: format!("hash-{index}"),
                op_count: 3,
            })
            .collect();

        let waves = partition_tir_optimization_work_items_with_limits(work, 2, 6);

        assert_eq!(waves.len(), 3);
        assert_eq!(waves[0].len(), 2);
        assert_eq!(waves[1].len(), 2);
        assert_eq!(waves[2].len(), 1);
        assert!(
            waves
                .iter()
                .all(|wave| wave.iter().map(|item| item.op_count).sum::<usize>() <= 6)
        );
    }

    #[test]
    fn resource_plan_caps_inflight_work_by_memory_limit() {
        let memory_limit =
            TIR_OPTIMIZATION_BASELINE_MEMORY_BYTES + (2 * TIR_OPTIMIZATION_WORKER_MEMORY_BYTES);

        let plan = tir_optimization_resource_plan_from_limits(8, Some(memory_limit));

        assert_eq!(plan.threads, 2);
        assert_eq!(
            plan.wave_function_limit,
            2 * TIR_OPTIMIZATION_WAVE_FUNCTIONS_PER_THREAD
        );
        assert_eq!(
            plan.wave_op_budget,
            2 * TIR_OPTIMIZATION_WAVE_OPS_PER_THREAD
        );
    }

    #[test]
    fn resource_plan_serializes_under_twelve_gb_guard() {
        let memory_limit = 12 * 1024 * 1024 * 1024;

        let plan = tir_optimization_resource_plan_from_limits(8, Some(memory_limit));

        assert_eq!(plan.threads, 1);
        assert_eq!(plan.wave_function_limit, 1);
        assert_eq!(plan.wave_op_budget, TIR_OPTIMIZATION_WAVE_OPS_PER_THREAD);
    }

    #[test]
    fn resource_plan_keeps_cpu_parallelism_without_memory_limit() {
        let plan = tir_optimization_resource_plan_from_limits(3, None);

        assert_eq!(plan.threads, 3);
        assert_eq!(
            plan.wave_function_limit,
            3 * TIR_OPTIMIZATION_WAVE_FUNCTIONS_PER_THREAD
        );
        assert_eq!(
            plan.wave_op_budget,
            3 * TIR_OPTIMIZATION_WAVE_OPS_PER_THREAD
        );
    }

    #[test]
    fn cache_hash_includes_target_and_platform_fingerprint() {
        let mut func = FunctionIR {
            module: None,
            return_abi: molt_ir::FunctionReturnAbi::Void,
            name: "f".to_string(),
            params: vec!["x".to_string()],
            ops: vec![OpIR {
                kind: molt_ir::OpKind::ConstInt,
                out: Some("x".to_string()),
                value: Some(1),
                ..OpIR::new(molt_ir::OpKind::ConstInt)
            }],
            param_types: Some(vec!["int".to_string()]),
            source_file: None,
            is_extern: false,
            codegen_partition: false,
            frame_locals_exposed: false,
            entries_resolved: false,
            code_temperature: Default::default(),
            execution_kind: Default::default(),
            parameter_custody: Vec::new(),
            execution_context: crate::ExecutionContextPolicy::None,
        };

        let native = TargetInfo::native_release_fast();
        let llvm = TargetInfo::llvm_release_fast();

        assert_ne!(
            tir_pipeline_target_fingerprint(&native),
            tir_pipeline_target_fingerprint(&llvm)
        );
        let native_fingerprint = tir_pipeline_target_fingerprint(&native);
        let other_abi = native_fingerprint.replace(
            molt_ir::runtime_fn_generated::RUNTIME_FN_ABI_SHA256,
            "another-runtime-abi",
        );
        let key = |contract: &str| {
            preparation_key_prefix(TirPipelineCacheFlavor::Native, contract).finish_hex()
        };
        assert_ne!(key(&native_fingerprint), key(&other_abi));
        let mut semantic_mutations = Vec::new();
        let mut changed = native.clone();
        changed = changed.with_profile_data(super::super::target_info::ProfileData {
            hot_functions: std::collections::BTreeSet::from(["hot".to_string()]),
        });
        semantic_mutations.push(changed);
        let mut changed = native.clone();
        changed.supported_runtime_semantics = changed.supported_runtime_semantics.difference(
            crate::tir::op_kinds_generated::SimpleIrRuntimeRequirements::PENDING_CALL_EVAL_BREAKER,
        );
        semantic_mutations.push(changed);
        for changed in semantic_mutations {
            assert_ne!(
                native_fingerprint,
                tir_pipeline_target_fingerprint(&changed),
                "every semantic target field must participate in persistent TIR cache identity"
            );
        }
        assert!(tir_pipeline_target_fingerprint(&native).contains(std::env::consts::OS));
        assert!(tir_pipeline_target_fingerprint(&native).contains(std::env::consts::ARCH));
        assert_ne!(
            content_hash_for_function(
                &func,
                &molt_ir::FunctionTable::default(),
                TirPipelineCacheFlavor::Native,
                &native
            ),
            content_hash_for_function(
                &func,
                &molt_ir::FunctionTable::default(),
                TirPipelineCacheFlavor::Llvm,
                &llvm
            )
        );
        assert_ne!(
            content_hash_for_function(
                &func,
                &molt_ir::FunctionTable::default(),
                TirPipelineCacheFlavor::Native,
                &native
            ),
            content_hash_for_function(
                &func,
                &molt_ir::FunctionTable::default(),
                TirPipelineCacheFlavor::FactGraph,
                &native
            )
        );

        let without_source = content_hash_for_function(
            &func,
            &molt_ir::FunctionTable::default(),
            TirPipelineCacheFlavor::FactGraph,
            &native,
        );
        func.source_file = Some("app.py".to_string());
        let with_source = content_hash_for_function(
            &func,
            &molt_ir::FunctionTable::default(),
            TirPipelineCacheFlavor::FactGraph,
            &native,
        );
        func.source_file = Some("other.py".to_string());
        let with_other_source = content_hash_for_function(
            &func,
            &molt_ir::FunctionTable::default(),
            TirPipelineCacheFlavor::FactGraph,
            &native,
        );

        assert_ne!(without_source, with_source);
        assert_ne!(with_source, with_other_source);

        let baseline = func.clone();
        let baseline_hash = content_hash_for_function(
            &baseline,
            &molt_ir::FunctionTable::default(),
            TirPipelineCacheFlavor::Native,
            &native,
        );
        let mut contract_mutations = Vec::new();
        let mut native_glue = baseline.clone();
        native_glue.execution_kind = molt_ir::ir::ExecutionKind::Native;
        contract_mutations.push(native_glue);
        let mut changed = baseline.clone();
        changed.return_abi = molt_ir::FunctionReturnAbi::Value;
        contract_mutations.push(changed);
        let mut changed = baseline.clone();
        changed.params.push("y".to_string());
        contract_mutations.push(changed);
        let mut changed = baseline.clone();
        changed.ops.push(OpIR {
            kind: molt_ir::OpKind::RetVoid,
            ..OpIR::new(molt_ir::OpKind::RetVoid)
        });
        contract_mutations.push(changed);
        let mut changed = baseline.clone();
        changed.param_types = Some(vec!["float".to_string(), "int".to_string()]);
        contract_mutations.push(changed);
        let mut changed = baseline.clone();
        changed.source_file = Some("third.py".to_string());
        contract_mutations.push(changed);
        let mut changed = baseline.clone();
        changed.is_extern = true;
        contract_mutations.push(changed);
        for policy in [
            crate::ExecutionContextPolicy::Local,
            crate::ExecutionContextPolicy::Inherited,
        ] {
            let mut changed = baseline.clone();
            changed.execution_context = policy;
            contract_mutations.push(changed);
        }
        for changed in contract_mutations {
            assert_ne!(
                baseline_hash,
                content_hash_for_function(
                    &changed,
                    &molt_ir::FunctionTable::default(),
                    TirPipelineCacheFlavor::Native,
                    &native
                ),
                "every non-name FunctionIR semantic/ABI field must participate in cache identity"
            );
        }
    }

    #[test]
    fn one_semantic_epoch_and_exhaustive_flavor_discriminants_own_cache_invalidation() {
        assert_eq!(
            TIR_PIPELINE_SEMANTIC_EPOCH,
            b"molt-tir-pipeline-semantics-v8"
        );
        let discriminants = [
            TirPipelineCacheFlavor::Native.cache_discriminant(),
            TirPipelineCacheFlavor::Llvm.cache_discriminant(),
            TirPipelineCacheFlavor::FactGraph.cache_discriminant(),
        ];
        assert_eq!(
            discriminants.into_iter().collect::<HashSet<_>>().len(),
            discriminants.len(),
            "each cache flavor needs one stable discriminator under the shared semantic epoch"
        );
    }

    #[test]
    fn preprocessing_is_part_of_cache_identity_on_misses_and_hits() {
        use std::sync::atomic::{AtomicUsize, Ordering};

        let target_info = TargetInfo::native_release_fast();
        let cache_dir = std::env::temp_dir().join(format!(
            "molt-tir-prepared-function-cache-{}",
            std::process::id()
        ));
        let _ = std::fs::remove_dir_all(&cache_dir);
        let base = FunctionIR {
            module: None,
            return_abi: molt_ir::FunctionReturnAbi::Void,
            name: "prepared_cache_identity".to_string(),
            params: Vec::new(),
            ops: vec![OpIR {
                kind: molt_ir::OpKind::RetVoid,
                ..OpIR::new(molt_ir::OpKind::RetVoid)
            }],
            param_types: None,
            source_file: None,
            is_extern: false,
            codegen_partition: false,
            frame_locals_exposed: false,
            entries_resolved: false,
            code_temperature: Default::default(),
            execution_kind: Default::default(),
            parameter_custody: Vec::new(),
            execution_context: crate::ExecutionContextPolicy::None,
        };
        let options = |cache_dir: &std::path::Path| TirPipelineRunOptions {
            environment: Default::default(),
            thread_pools: Arc::default(),
            product: Default::default(),
            source_contracts: None,
            target_info: target_info.clone(),
            cache_flavor: TirPipelineCacheFlavor::FactGraph,
            cache: TirCacheLocation::Directory(cache_dir.to_path_buf()),
            retain_archive_local_inputs: false,
            process_externs: false,
            tir_dump: false,
            tir_stats: false,
            progress_prefix: None,
            resource_plan: TirOptimizationResourcePlan {
                threads: 1,
                wave_function_limit: 1,
                wave_op_budget: 16,
            },
        };
        let preprocessing_calls = AtomicUsize::new(0);
        let run_with_source = |source_file: &'static str| {
            let functions = vec![base.clone()];
            run_cached_tir_pipeline(&functions, options(&cache_dir), |function| {
                preprocessing_calls.fetch_add(1, Ordering::Relaxed);
                function.to_mut().source_file = Some(source_file.to_string());
            })
        };
        let cached_source = |run: &TirPipelineRun| {
            run.cached_tir
                .optimized_tir
                .get(&FunctionId(0))
                .and_then(|function| function.source_file.clone())
        };

        let first_miss = run_with_source("first.py");
        assert_eq!(first_miss.uncached_count, 1);
        assert_eq!(cached_source(&first_miss), Some("first.py".to_string()));

        let changed_preprocessing_miss = run_with_source("second.py");
        assert_eq!(
            changed_preprocessing_miss.uncached_count, 1,
            "identical source IR with different prepared IR must not reuse a stale artifact"
        );
        assert_eq!(
            cached_source(&changed_preprocessing_miss),
            Some("second.py".to_string())
        );

        let matching_preprocessing_hit = run_with_source("second.py");
        assert_eq!(matching_preprocessing_hit.uncached_count, 0);
        assert_eq!(
            cached_source(&matching_preprocessing_hit),
            Some("second.py".to_string())
        );
        assert_eq!(
            preprocessing_calls.load(Ordering::Relaxed),
            3,
            "custom preparation must precede every lookup"
        );
        for (tir_dump, tir_stats) in [(true, false), (false, true)] {
            let mut diagnostic_options = options(&cache_dir);
            diagnostic_options.tir_dump = tir_dump;
            diagnostic_options.tir_stats = tir_stats;
            let functions = vec![base.clone()];
            let diagnostic_run =
                run_cached_tir_pipeline(&functions, diagnostic_options, |function| {
                    function.to_mut().source_file = Some("second.py".to_string())
                });
            assert_eq!(
                diagnostic_run.uncached_count, 1,
                "requested pass diagnostics must execute even with matching cached TIR"
            );
            assert_eq!(
                cached_source(&diagnostic_run),
                cached_source(&matching_preprocessing_hit)
            );
        }
        assert_eq!(
            run_with_source("second.py").uncached_count,
            0,
            "diagnostic execution must preserve ordinary TIR cache reuse"
        );
        let _ = std::fs::remove_dir_all(cache_dir);
    }

    #[test]
    fn cache_policy_separates_none_local_inherited_and_wrong_policy_preseed_cannot_hit() {
        let target_info = TargetInfo::native_release_fast();
        let cache_dir = std::env::temp_dir().join(format!(
            "molt-tir-execution-policy-cache-{}",
            std::process::id()
        ));
        let _ = std::fs::remove_dir_all(&cache_dir);
        let base = FunctionIR {
            module: None,
            return_abi: molt_ir::FunctionReturnAbi::Void,
            name: "policy_separation".to_string(),
            params: Vec::new(),
            ops: vec![OpIR {
                kind: molt_ir::OpKind::RetVoid,
                ..OpIR::new(molt_ir::OpKind::RetVoid)
            }],
            param_types: None,
            source_file: Some("policy.py".to_string()),
            is_extern: false,
            codegen_partition: false,
            frame_locals_exposed: false,
            entries_resolved: false,
            code_temperature: Default::default(),
            execution_kind: Default::default(),
            parameter_custody: Vec::new(),
            execution_context: crate::ExecutionContextPolicy::None,
        };
        let hash = |policy| {
            let mut function = base.clone();
            function.execution_context = policy;
            content_hash_for_function(
                &function,
                &molt_ir::FunctionTable::default(),
                TirPipelineCacheFlavor::FactGraph,
                &target_info,
            )
        };
        assert_ne!(
            hash(crate::ExecutionContextPolicy::None),
            hash(crate::ExecutionContextPolicy::Local)
        );
        assert_ne!(
            hash(crate::ExecutionContextPolicy::None),
            hash(crate::ExecutionContextPolicy::Inherited)
        );
        assert_ne!(
            hash(crate::ExecutionContextPolicy::Local),
            hash(crate::ExecutionContextPolicy::Inherited)
        );

        let options = |cache_dir: &std::path::Path| TirPipelineRunOptions {
            environment: Default::default(),
            thread_pools: Arc::default(),
            product: Default::default(),
            source_contracts: None,
            target_info: target_info.clone(),
            cache_flavor: TirPipelineCacheFlavor::FactGraph,
            cache: TirCacheLocation::Directory(cache_dir.to_path_buf()),
            retain_archive_local_inputs: false,
            process_externs: false,
            tir_dump: false,
            tir_stats: false,
            progress_prefix: None,
            resource_plan: TirOptimizationResourcePlan {
                threads: 1,
                wave_function_limit: 1,
                wave_op_budget: 16,
            },
        };
        let wrong_policy = vec![base.clone()];
        let seeded = run_cached_tir_pipeline(&wrong_policy, options(&cache_dir), |_| {});
        assert_eq!(seeded.uncached_count, 1);

        let requested = vec![FunctionIR {
            execution_context: crate::ExecutionContextPolicy::Inherited,
            ..base.clone()
        }];
        let miss = run_cached_tir_pipeline(&requested, options(&cache_dir), |_| {});
        assert_eq!(
            miss.uncached_count, 1,
            "a cache artifact preseeded under the wrong execution policy must not hit"
        );
        let hit = run_cached_tir_pipeline(&requested, options(&cache_dir), |_| {});
        assert_eq!(hit.uncached_count, 0);
        let _ = std::fs::remove_dir_all(cache_dir);
    }

    #[test]
    fn prepared_body_contract_survives_relocation_and_is_replaced_on_rewrite() {
        use molt_ir::{FunctionId, FunctionTable, OpKind};

        let source = FunctionIR {
            name: "app".into(),
            ops: vec![OpIR {
                callee: Some(FunctionId::from_index(1)),
                ..OpIR::new(OpKind::CallInternal)
            }],
            ..FunctionIR::default()
        };
        let callee = FunctionIR {
            name: "provider".into(),
            ..FunctionIR::default()
        };
        let contracts_table = FunctionTable::of(&[source.clone(), callee.clone()]);
        let contract = ResolvedFunctionIrContract::of(&source, &contracts_table).unwrap();
        let mut relocated = source;
        relocated.ops[0].callee = Some(FunctionId::from_index(0));
        let table = FunctionTable::of(&[callee, relocated.clone()]);
        let prefix = preparation_key_prefix(TirPipelineCacheFlavor::Llvm, "test-target");
        let original_key = function_content_hash(&relocated, &table, &prefix);
        let borrowed = PreparedTirFunction::new(
            &Default::default(),
            &relocated,
            &table,
            &prefix,
            Some(contract),
            &|_| {},
        );
        assert_eq!(borrowed.content_hash, original_key);

        let rewritten = PreparedTirFunction::new(
            &Default::default(),
            &relocated,
            &table,
            &prefix,
            Some(contract),
            &|row| {
                row.to_mut().frame_locals_exposed = true;
            },
        );
        assert_ne!(rewritten.content_hash, original_key);
        assert_eq!(
            rewritten.content_hash,
            function_content_hash(&rewritten.function, &table, &prefix)
        );
    }

    #[test]
    fn cached_tir_custody_preserves_function_source_file() {
        let functions = vec![FunctionIR {
            module: None,
            return_abi: molt_ir::FunctionReturnAbi::Void,
            name: "molt_main".to_string(),
            params: Vec::new(),
            ops: vec![OpIR {
                kind: molt_ir::OpKind::RetVoid,
                ..OpIR::new(molt_ir::OpKind::RetVoid)
            }],
            param_types: None,
            source_file: Some("app.py".to_string()),
            is_extern: false,
            codegen_partition: false,
            frame_locals_exposed: false,
            entries_resolved: false,
            code_temperature: Default::default(),
            execution_kind: Default::default(),
            parameter_custody: Vec::new(),
            execution_context: crate::ExecutionContextPolicy::Inherited,
        }];
        let target_info = TargetInfo::native_release_fast();
        let cache_dir =
            std::env::temp_dir().join(format!("molt-tir-source-file-cache-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&cache_dir);
        let mut run = run_cached_tir_pipeline(
            &functions,
            TirPipelineRunOptions {
                environment: Default::default(),
                thread_pools: Arc::default(),
                product: Default::default(),
                source_contracts: None,
                target_info: target_info.clone(),
                cache_flavor: TirPipelineCacheFlavor::FactGraph,
                cache: TirCacheLocation::Directory(cache_dir.clone()),
                retain_archive_local_inputs: false,
                process_externs: false,
                tir_dump: false,
                tir_stats: false,
                progress_prefix: None,
                resource_plan: TirOptimizationResourcePlan {
                    threads: 1,
                    wave_function_limit: 1,
                    wave_op_budget: 16,
                },
            },
            |_| {},
        );
        let non_inlinable = HashSet::default();
        let owned_run = run_owned_module_pipeline_from_cached_tir(
            &functions,
            &mut run.cached_tir,
            TirOwnedModulePipelineOptions {
                cell_registry: None,
                module_name: "fact_graph_module",
                non_inlinable: &non_inlinable,
                missing_tir_context: "source-file test",
                mode: TirOwnedModulePipelineMode::ObjectConstituent,
                linkage: None,
            },
        )
        .functions;

        let (_, tir_func) = owned_run
            .iter()
            .find(|(_, func)| func.name == "molt_main")
            .expect("molt_main TIR");
        assert_eq!(tir_func.source_file.as_deref(), Some("app.py"));
        assert_eq!(
            tir_func.execution_context,
            crate::ExecutionContextPolicy::Inherited,
            "SimpleIR -> cached TIR custody must preserve the module execution-context ABI"
        );
        let _ = std::fs::remove_dir_all(cache_dir);
    }
}
