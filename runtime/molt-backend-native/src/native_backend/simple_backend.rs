//! Cranelift object and JIT emission, linkage and runtime sites.

use super::*;
// The shared Cranelift / std collection imports (and the `std::fmt::Write`
// trait used by the `writeln!` in `dump_ops_to_string`) live in
// `native_backend/mod.rs` and at the crate root, and reach this module
// unqualified via `use super::*`, matching how they reached this code when it
// lived at the crate root in `lib.rs`.

mod imports;
pub(crate) use imports::*;
mod linkage_carriers;
mod module_metadata;
pub use module_metadata::{NativePreparedSource, NativeSourceFunction};
mod terminal_partition;
pub use module_metadata::*;
pub use terminal_partition::{NativeTerminalArchive, NativeTerminalObject, TerminalObjectRow};
mod block_builder;
pub(crate) use block_builder::*;
mod frame_record;
pub(crate) use frame_record::*;
mod field_slot;
pub(crate) use field_slot::*;
mod object_lifecycle;
pub(crate) use object_lifecycle::*;
mod task_site;
pub(crate) use task_site::*;
mod list_item;
pub(crate) use list_item::*;
mod method_site;
pub(crate) use method_site::*;
mod refcount;
pub(crate) use refcount::*;
mod backend_selection;
mod config;
mod deferred_codegen;
#[cfg(feature = "jit")]
pub use deferred_codegen::AssemblyError;
mod machine_code_cache;
mod thread_record;
pub(in crate::native_backend) use deferred_codegen::inspect_native_cfg;
#[cfg(test)]
pub(crate) use deferred_codegen::{
    DEFERRED_CODEGEN_FLUSH_FUNCTION_LIMIT, DEFERRED_CODEGEN_FLUSH_OP_BUDGET,
};
pub(crate) use deferred_codegen::{DeferredDefine, should_flush_deferred_codegen};
mod app_resolver;
mod code_owner;
mod module_registry;
mod program_pipeline;
mod program_slots;
pub(crate) use code_owner::{CodeOwner, CodePlacement};
mod compile_driver;
#[cfg(feature = "jit")]
mod jit;
#[cfg(feature = "jit")]
pub use jit::{
    JIT_FAILURE_STATUS, JitCompileError, JitEntryPoints, JitProgram, JitSymbolLookup,
    probe_jit_execution,
};

/// The archive parent receives source rows whose reachability is already closed.
/// It owns module specialization, while reusable stdlib constituents own only drops.
#[derive(Clone, Copy, PartialEq, Eq)]
pub enum NativeProgramScope {
    WholeProgram,
    ApplicationArchive,
    ObjectConstituent,
}

/// Output of a native compilation pass.
///
/// Separating bytes from diagnostics lets callers handle warnings
/// structurally instead of parsing stderr.  The design follows
/// Lattner's principle: compilation is a pure function from IR to
/// (artifact, diagnostics) - side effects are the caller's concern.
#[cfg(feature = "native-backend")]
pub struct CompileOutput {
    /// The compiled object file bytes.
    pub bytes: Vec<u8>,
    /// The admitted input key if these bytes came from an object store.
    pub reused_object_key: Option<String>,
    /// The terminal TIR these bytes were emitted from, also on a store hit;
    /// `None` for a worker's terminal object.
    pub late_tir: Option<crate::tir::pipeline_cache::LateTirFacts>,
    /// `None` for a worker's terminal object.
    pub phases: Option<EmitPhases>,
}

/// Where the time from an admitted program to its object goes.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct EmitPhases {
    /// The local functions that enter the passes.
    pub functions: usize,
    pub function_passes: std::time::Duration,
    pub module_passes: std::time::Duration,
    /// The digest of the final program, and its file if one was asked for.
    pub final_tir: std::time::Duration,
    pub machine_code: std::time::Duration,
}

#[cfg(feature = "native-backend")]
pub struct SimpleBackend {
    pub environment: std::sync::Arc<molt_ir::backend_environment::BackendEnvironment>,
    #[cfg(feature = "polly")]
    pub polly: Option<std::sync::Arc<crate::llvm_backend::PollyCompilerProcess>>,
    pub product: std::sync::Arc<molt_ir::backend_product::BackendProductContext>,
    pub compile_threads: std::sync::Arc<molt_tir::tir::pipeline_cache::CompileThreadPools>,
    pub(crate) module: CodeOwner,
    // DETERMINISM: BTreeMap ensures iteration order is independent of hash seed
    pub(crate) import_ids: RuntimeImportIds,
    pub program_scope: NativeProgramScope,
    /// A supervised emission must preserve its own actual codegen process.
    pub require_fresh_emission: bool,
    pub skip_shared_stdlib_partition: bool,
    /// Where the persistent TIR cache lives: the backend process's own root,
    /// unless the caller names one (the JIT runner names its image's).
    pub tir_cache: crate::tir::pipeline_cache::TirCacheLocation,
    /// Whether this object emits the per-app `molt_app_resolve_callable` resolver.
    /// Exactly one object per final binary must emit it (the one main_stub.c
    /// registers): the main application object. Stdlib-cache batch objects and all
    /// but one program batch set this `false` to avoid a duplicate symbol.
    pub emit_app_callable_resolver: bool,
    /// Pre-computed per-app callable manifest (runtime functions reached by the
    /// dynamic name-based resolver path). Set by the orchestrator when the full
    /// function set is split across objects (stdlib cache split / batching) so
    /// the resolver covers names whose defining functions live in another
    /// object. When `None`, `compile` derives it from this object's own
    /// `ir.functions` (the single-object, non-split case where `ir` already
    /// holds the full set).
    pub app_callable_manifest: Option<crate::passes::AppCallableManifest>,
    /// Function names that exist in other batches  use Linkage::Import.
    pub external_function_names: std::collections::BTreeSet<String>,
    /// Per-build module registry (import bedrock, design doc 69).  When set,
    /// this object emits the exported `molt_module_registry_blob` data symbol
    /// with one function-address relocation per MODULE_INIT_TABLE entry, and
    /// the registry's init symbols seed dead-function-elimination roots (init
    /// bodies are reachable only through the table — invariant I5).  Follows
    /// the `emit_app_callable_resolver` custody: exactly one object per final
    /// binary emits the blob.
    pub module_registry: Option<ModuleRegistryIR>,
    /// The process loader has installed this application's native data.
    pub external_program_storage: bool,
    /// Final dense slot bindings, defined only by the application metadata object.
    /// Other objects import stable slot symbols without carrying program IDs.
    pub code_slots: Option<molt_ir::code_slots::CodeSlotBindings>,
    /// Takes the final TIR of the whole program (`molt_ir::tir::final_program`)
    /// for a reader outside this process.
    pub final_program: Option<std::fs::File>,
    module_context: Option<NativeBackendModuleContext>,
    /// Track which functions have been given a body (defined), so we can fail
    /// closed if any exported declaration is left without codegen.
    pub(crate) defined_func_names: std::collections::BTreeSet<String>,
    /// Deferred Cranelift function definitions for parallel compilation.
    /// Instead of compiling each function immediately in `define_function`,
    /// we collect the finalized IR here and compile them all in parallel
    /// via `flush_deferred_defines()`.
    pub(crate) deferred_defines: Vec<DeferredDefine>,
    /// The machine the LLVM lane generates for; Cranelift ignores it.
    #[cfg(feature = "llvm")]
    pub(crate) llvm_target: crate::CodegenTarget,
    #[cfg(feature = "llvm")]
    pub(crate) llvm_optimization: crate::llvm_backend::MoltOptLevel,
}

#[cfg(all(test, feature = "native-backend"))]
pub(in crate::native_backend) mod tests;
