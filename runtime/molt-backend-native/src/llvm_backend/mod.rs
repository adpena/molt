//! LLVM backend for release-mode maximum optimization.
//!
//! Requires: `--features llvm` and LLVM 21 installed.
//!
//! This backend targets maximum runtime performance at the cost of
//! slower compilation. Use Cranelift backend for development iteration.

mod app_resolver;
#[cfg(feature = "llvm")]
use molt_ir::backend_environment::BackendEnvironment;

#[cfg(feature = "llvm")]
mod execution_abi;
pub mod lowering;
mod module_registry;
mod program_slots;
pub mod runtime_imports;
pub mod types;
mod wasm_entry;

use crate::CodegenTarget;
#[cfg(feature = "llvm")]
use inkwell::OptimizationLevel;
#[cfg(feature = "llvm")]
use inkwell::builder::Builder;
#[cfg(feature = "llvm")]
use inkwell::context::Context;
#[cfg(feature = "llvm")]
use inkwell::module::Module;
#[cfg(feature = "llvm")]
use inkwell::support::LLVMString;
#[cfg(feature = "llvm")]
use inkwell::targets::TargetMachine;
#[cfg(feature = "llvm")]
use std::collections::BTreeMap;

#[cfg(feature = "llvm")]
#[cfg(test)]
use crate::representation_plan::ProducerCarrierPlan;
#[cfg(feature = "llvm")]
use molt_ir::linkage_abi::NativeFunctionLinkageAbi;
#[cfg(feature = "llvm")]
use molt_tir::tir::{
    cache::{CompilationCache, CompilationCacheWriteError},
    pipeline_cache::TirCacheLocation,
};

/// LLVM's diagnostic paired with the pipeline whose execution failed.
#[cfg(feature = "llvm")]
#[derive(Debug)]
pub struct LlvmOptimizationError<'pipeline> {
    pipeline: &'pipeline str,
    cause: LLVMString,
}

#[cfg(feature = "llvm")]
impl std::fmt::Display for LlvmOptimizationError<'_> {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(
            formatter,
            "LLVM optimization pipeline `{}` failed: {}",
            self.pipeline, self.cause
        )
    }
}

#[cfg(feature = "llvm")]
impl std::error::Error for LlvmOptimizationError<'_> {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        Some(&self.cause)
    }
}

/// A relocatable object admitted against the exact inputs to LLVM optimization
/// and emission, using the same bounded store as cached TIR.
#[cfg(feature = "llvm")]
pub(crate) struct LlvmObjectArtifact {
    store: CompilationCache,
    pub(crate) key: String,
}

#[cfg(feature = "llvm")]
impl LlvmObjectArtifact {
    pub(crate) fn restore(&mut self) -> Option<Vec<u8>> {
        self.store.get(&self.key).map(|bytes| bytes.to_vec())
    }

    pub(crate) fn publish(&mut self, bytes: &[u8]) {
        match self.store.put(&self.key, bytes) {
            Ok(()) => {}
            Err(CompilationCacheWriteError::Integrity(error)) => {
                panic!("LLVM object cache integrity failure: {error}");
            }
            Err(CompilationCacheWriteError::Unavailable(error)) => {
                eprintln!("MOLT_CACHE: LLVM object cache unavailable: {error}");
            }
        }
    }
}
#[cfg(feature = "llvm")]
pub struct LlvmBackend<'ctx> {
    pub(super) environment: std::sync::Arc<BackendEnvironment>,
    #[cfg(feature = "polly")]
    pub(crate) polly: Option<PollyPipeline>,
    pub context: &'ctx Context,
    pub module: Module<'ctx>,
    pub builder: Builder<'ctx>,
    /// One exact signature authority for calls, declarations, and provider
    /// definitions. Batch workers receive these rows from the whole-program
    /// module context before bodies are partitioned.
    pub function_linkage_abis: BTreeMap<String, NativeFunctionLinkageAbi>,
    /// The function table of the document being lowered (HF-847 slice 1): a
    /// typed callee names its linker symbol here.
    pub function_table: molt_ir::FunctionTable,
    /// Overrides for standalone instruction-selection fixtures.
    #[cfg(test)]
    pub(crate) function_repr_facts: BTreeMap<String, ProducerCarrierPlan>,
    /// The runtime entries the linked runtime staticlib defines (the active
    /// stdlib profile's callable surface, from `MOLT_RUNTIME_CALLABLE_SYMBOLS`),
    /// decoded once into a typed set. Runtime calls confirm their entry exists
    /// before emitting an external call to it, so an unavailable entry fails the
    /// build loud instead of silently degrading to an operand-0 pass-through.
    /// Empty when the env var is unset (e.g. in-crate codegen unit tests that
    /// never link a final binary); the generic fallback then declines, matching
    /// the resolver machinery's same `cfg(test)` carve-out.
    pub(crate) runtime_callable_symbols: molt_ir::runtime_callable_symbols::RuntimeFnSet,
    /// This module's runtime declarations, by typed identity (HF-821).
    pub(crate) runtime_imports: runtime_imports::LlvmRuntimeImports<'ctx>,
    /// The machine this module is generated for. The triple, data layout,
    /// relocation model and CPU policy all derive from it.
    pub target: CodegenTarget,
    optimization: MoltOptLevel,
    machine: TargetMachine,
    machine_cpu: String,
    machine_features: String,
    /// Whether a site body made now applies reference counts inline
    /// (`LlvmBackend::in_form`).
    inline_site_bodies: std::cell::Cell<bool>,
}

impl CodegenTarget {
    /// Create the module's target machine for layout, optimization, and emission.
    fn create_target_machine(
        self,
        optimization: MoltOptLevel,
        cpu: &str,
        features: &str,
    ) -> TargetMachine {
        use inkwell::targets::{CodeModel, Target};

        let triple = self.triple();
        let target = Target::from_triple(&triple).expect("Failed to get target from triple");
        target
            .create_target_machine(
                &triple,
                cpu,
                features,
                optimization.machine_level(),
                self.reloc_mode(),
                CodeModel::Default,
            )
            .expect("Failed to create target machine")
    }

    /// The target triple LLVM generates for, as cache identity names it.
    pub(crate) fn triple_name(self) -> String {
        self.triple().as_str().to_string_lossy().into_owned()
    }

    fn triple(self) -> inkwell::targets::TargetTriple {
        match self {
            Self::Host => TargetMachine::get_default_triple(),
            Self::Native(native) => inkwell::targets::TargetTriple::create(native.as_str()),
            Self::Wasm32Wasip1 => inkwell::targets::TargetTriple::create("wasm32-wasip1"),
            Self::Wasm32Unknown => inkwell::targets::TargetTriple::create("wasm32-unknown-unknown"),
        }
    }

    /// CPU name and feature string. WASM matches the runtime module's Rust
    /// codegen policy: the generic CPU without reference types
    /// (`.cargo/config.toml`, `runtime_wasm_build_support.py`).
    pub(crate) fn cpu_features(self, environment: &BackendEnvironment) -> (String, String) {
        match self {
            Self::Host => native_cpu_features(environment),
            // A cross target runs on machines this compiler cannot inspect:
            // the architecture's baseline CPU, no extra features.
            Self::Native(native) => match native.arch() {
                crate::NativeArch::Aarch64 => ("generic".to_string(), String::new()),
                crate::NativeArch::X86_64 => ("x86-64".to_string(), String::new()),
            },
            Self::Wasm32Wasip1 | Self::Wasm32Unknown => {
                ("generic".to_string(), "-reference-types".to_string())
            }
        }
    }

    /// Every object is position independent. A wasm32 object links either
    /// statically into one module, where wasm-ld resolves its GOT entries, or
    /// as a side module that the host places after the runtime (`-shared`).
    /// One object, and one shared stdlib archive, serves both links.
    fn reloc_mode(self) -> inkwell::targets::RelocMode {
        inkwell::targets::RelocMode::PIC
    }

    fn initialize(self) {
        use inkwell::targets::{InitializationConfig, Target};
        match self {
            Self::Host => Target::initialize_native(&InitializationConfig::default())
                .expect("Failed to initialize native target"),
            Self::Native(native) => match native.arch() {
                crate::NativeArch::Aarch64 => {
                    Target::initialize_aarch64(&InitializationConfig::default())
                }
                crate::NativeArch::X86_64 => {
                    Target::initialize_x86(&InitializationConfig::default())
                }
            },
            Self::Wasm32Wasip1 | Self::Wasm32Unknown => {
                Target::initialize_webassembly(&InitializationConfig::default())
            }
        }
    }
}

/// Exact LLVM CPU inputs shared by target-machine construction and cache identity.
#[cfg(feature = "llvm")]
pub(crate) fn native_cpu_features(environment: &BackendEnvironment) -> (String, String) {
    if crate::native_codegen_portable(environment) {
        ("generic".to_string(), String::new())
    } else {
        (
            TargetMachine::get_host_cpu_name()
                .to_str()
                .unwrap()
                .to_string(),
            TargetMachine::get_host_cpu_features()
                .to_str()
                .unwrap()
                .to_string(),
        )
    }
}

#[cfg(feature = "llvm")]
impl<'ctx> LlvmBackend<'ctx> {
    pub fn new(
        environment: std::sync::Arc<BackendEnvironment>,
        context: &'ctx Context,
        module_name: &str,
    ) -> Self {
        let optimization = MoltOptLevel::from_request(&environment);
        Self::new_for_target(
            environment,
            context,
            module_name,
            CodegenTarget::Host,
            optimization,
        )
    }

    pub fn new_for_target(
        environment: std::sync::Arc<BackendEnvironment>,
        context: &'ctx Context,
        module_name: &str,
        target: CodegenTarget,
        optimization: MoltOptLevel,
    ) -> Self {
        let module = context.create_module(module_name);
        let builder = context.create_builder();
        let symbols =
            crate::runtime_callable_symbols::RuntimeCallableSymbols::capture(&environment);
        target.initialize();
        let (machine_cpu, machine_features) = target.cpu_features(&environment);
        let machine = target.create_target_machine(optimization, &machine_cpu, &machine_features);
        module.set_triple(&machine.get_triple());
        module.set_data_layout(&machine.get_target_data().get_data_layout());
        let backend = Self {
            environment,
            #[cfg(feature = "polly")]
            polly: None,
            context,
            module,
            builder,
            function_linkage_abis: BTreeMap::new(),
            function_table: molt_ir::FunctionTable::default(),
            #[cfg(test)]
            function_repr_facts: BTreeMap::new(),
            runtime_callable_symbols: symbols.runtime_fn_set(),
            runtime_imports: runtime_imports::LlvmRuntimeImports::default(),
            target,
            optimization,
            machine,
            machine_cpu,
            machine_features,
            inline_site_bodies: std::cell::Cell::new(true),
        };
        backend.ensure_generated_object_abi_anchor();
        backend
    }

    /// The integer type as wide as a target pointer (`usize`).
    pub(crate) fn pointer_sized_int_type(&self) -> inkwell::types::IntType<'ctx> {
        self.context
            .ptr_sized_int_type(&self.machine.get_target_data(), None)
    }

    pub(crate) fn target_pointer_width(&self) -> molt_codegen_abi::PointerWidth {
        use molt_codegen_abi::PointerWidth;
        match self.pointer_sized_int_type().get_bit_width() {
            u32::BITS => PointerWidth::Bits32,
            u64::BITS => PointerWidth::Bits64,
            _ => PointerWidth::Unknown,
        }
    }

    /// Attach the mandatory, retained relocation to the runtime's exact
    /// generated-object ABI. This belongs to module construction/emission so
    /// every direct LLVM consumer receives the witness; compile drivers cannot
    /// opt out accidentally. The operation is idempotent for all emit paths.
    fn ensure_generated_object_abi_anchor(&self) {
        if self
            .module
            .get_global(crate::GENERATED_OBJECT_ABI_ANCHOR_SYMBOL)
            .is_some()
        {
            return;
        }
        let witness = self.module.add_global(
            self.context.i8_type(),
            None,
            molt_codegen_abi::GENERATED_OBJECT_ABI_SYMBOL,
        );
        witness.set_linkage(inkwell::module::Linkage::External);
        let pointer_type = self.context.ptr_type(inkwell::AddressSpace::default());
        let anchor = self.module.add_global(
            pointer_type,
            None,
            crate::GENERATED_OBJECT_ABI_ANCHOR_SYMBOL,
        );
        anchor.set_linkage(inkwell::module::Linkage::Internal);
        anchor.set_initializer(&witness.as_pointer_value());
        let used = self
            .module
            .add_global(pointer_type.array_type(1), None, "llvm.used");
        used.set_linkage(inkwell::module::Linkage::Appending);
        used.set_section(Some("llvm.metadata"));
        used.set_initializer(&pointer_type.const_array(&[anchor.as_pointer_value()]));
    }

    /// Get the compiled LLVM IR as a string (for debugging).
    pub fn dump_ir(&self) -> String {
        self.module.print_to_string().to_string()
    }
}

/// Optimization level for the LLVM compilation pipeline.
#[cfg(feature = "llvm")]
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, serde::Deserialize, serde::Serialize)]
pub enum MoltOptLevel {
    O0,
    O1,
    O2,
    #[default]
    O3,
}

impl MoltOptLevel {
    pub(crate) fn from_request(environment: &BackendEnvironment) -> Self {
        use molt_ir::backend_environment::BackendEnv;
        use serde::Deserialize;
        let Some(value) = environment.get(BackendEnv::MOLT_LLVM_OPT_LEVEL) else {
            return Self::default();
        };
        Self::deserialize(serde::de::value::StrDeserializer::<serde::de::value::Error>::new(value))
            .unwrap_or_else(|error| panic!("invalid MOLT_LLVM_OPT_LEVEL={value:?}: {error}"))
    }

    fn pipeline(self) -> &'static str {
        match self {
            Self::O0 => "default<O0>",
            Self::O1 => "default<O1>",
            Self::O2 => "default<O2>",
            Self::O3 => "default<O3>",
        }
    }

    fn machine_level(self) -> OptimizationLevel {
        match self {
            Self::O0 => OptimizationLevel::None,
            Self::O1 => OptimizationLevel::Less,
            Self::O2 => OptimizationLevel::Default,
            Self::O3 => OptimizationLevel::Aggressive,
        }
    }
}

/// The compiler process owns LLVM's one Polly configuration. LLVM 22's
/// early pipeline, parallel code generation and strip-mining options are
/// library-wide. The same owner is shared by all daemon requests.
#[cfg(feature = "polly")]
pub struct PollyCompilerProcess {
    pipeline: std::sync::OnceLock<Result<PollyPipeline, PollyUnavailable>>,
}

#[cfg(feature = "polly")]
#[derive(Clone, Copy)]
pub(crate) struct PollyPipeline;

#[cfg(feature = "polly")]
#[derive(Debug)]
struct PollyUnavailable(Box<str>);

#[cfg(feature = "polly")]
impl std::fmt::Display for PollyUnavailable {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(
            f,
            "the linked LLVM SDK cannot run the requested Polly pipeline: {}",
            self.0
        )
    }
}

#[cfg(feature = "polly")]
impl PollyCompilerProcess {
    /// Claim the process-wide LLVM options for this compiler process. The
    /// first LLVM emission admits Polly before creating its target machine.
    ///
    /// # Safety
    /// The caller must create one owner at process start and share it with
    /// every LLVM compilation in the process. No other caller may configure
    /// LLVM's command-line options or run an independent LLVM pass pipeline.
    pub unsafe fn at_process_entry() -> Self {
        Self {
            pipeline: std::sync::OnceLock::new(),
        }
    }

    pub(crate) fn pipeline(&self) -> PollyPipeline {
        *self
            .pipeline
            .get_or_init(Self::initialize)
            .as_ref()
            .unwrap_or_else(|error| panic!("{error}"))
    }

    fn initialize() -> Result<PollyPipeline, PollyUnavailable> {
        let target = CodegenTarget::Host;
        target.initialize();
        let machine = target.create_target_machine(MoltOptLevel::O0, "", "");
        let context = Context::create();
        let probe = context.create_module("polly_admission");
        probe
            .run_passes(
                "polly",
                &machine,
                inkwell::passes::PassBuilderOptions::create(),
            )
            .map_err(|error| PollyUnavailable(error.to_string().into_boxed_str()))?;

        let args = [
            c"molt-backend".as_ptr(),
            c"-polly".as_ptr(),
            c"-polly-vectorizer=stripmine".as_ptr(),
            c"-polly-parallel".as_ptr(),
            c"-polly-position=early".as_ptr(),
        ];
        // SAFETY: The process has one owner and no competing pass pipeline.
        // The registered LLVM plugin has just accepted its pipeline name,
        // and the arguments are valid C strings for the pinned Polly options.
        unsafe {
            llvm_sys::support::LLVMParseCommandLineOptions(
                args.len() as libc::c_int,
                args.as_ptr(),
                c"Molt LLVM backend with Polly".as_ptr(),
            );
        }
        Ok(PollyPipeline)
    }
}

#[cfg(feature = "llvm")]
impl<'ctx> LlvmBackend<'ctx> {
    /// Run the FULL LLVM O2/O3 optimization pipeline on the module.
    ///
    /// External definitions use `dllexport` during the pipeline so that
    /// GlobalDCE and Internalize preserve the linker entry points. After
    /// optimization, their linkage is restored to `External`.
    ///
    /// A process with admitted Polly selects its early optimization stage
    /// before this pipeline runs.
    pub fn optimize(&self) -> Result<(), LlvmOptimizationError<'static>> {
        self.run_optimization_passes(self.optimization.pipeline())
    }

    fn run_optimization_passes<'pipeline>(
        &self,
        passes: &'pipeline str,
    ) -> Result<(), LlvmOptimizationError<'pipeline>> {
        use inkwell::llvm_sys::core::LLVMGetNamedFunction;
        use inkwell::module::Linkage;
        use inkwell::passes::PassBuilderOptions;
        use inkwell::values::FunctionValue;

        // Mark all externally-visible functions as dllexport so the
        // Internalize pass treats them as API and doesn't remove them.
        let mut preserved = Vec::new();
        let mut func = self.module.get_first_function();
        while let Some(f) = func {
            if f.get_linkage() == Linkage::External && f.count_basic_blocks() > 0 {
                preserved.push(f.get_name().to_owned());
                f.set_linkage(Linkage::DLLExport);
            }
            func = f.get_next_function();
        }

        let options = PassBuilderOptions::create();
        options.set_loop_vectorization(true);
        options.set_loop_slp_vectorization(true);
        options.set_loop_unrolling(true);
        options.set_loop_interleaving(true);
        options.set_merge_functions(true);
        let result = self
            .module
            .run_passes(passes, &self.machine, options)
            .map_err(|cause| LlvmOptimizationError {
                pipeline: passes,
                cause,
            });

        // Reacquire each exported definition after LLVM may have replaced it.
        for name in preserved {
            let function = unsafe {
                FunctionValue::new(LLVMGetNamedFunction(
                    self.module.as_mut_ptr(),
                    name.as_ptr(),
                ))
            };
            if let Some(function) = function {
                function.set_linkage(Linkage::External);
            }
        }

        result
    }

    /// Lookup after lowering, where every upstream proof LLVM consumes is
    /// already expressed as instructions, declarations or module metadata.
    /// Target-machine inputs outside the bitcode enter the same key. The
    /// normal backend namespace binds the statically linked LLVM producer.
    pub(crate) fn object_artifact(
        &self,
        location: &TirCacheLocation,
        product: &molt_ir::backend_product::BackendProductContext,
    ) -> Option<LlvmObjectArtifact> {
        if self.environment.compilation_diagnostics_requested() {
            return None;
        }
        let store = match location {
            TirCacheLocation::ProcessRoot => {
                CompilationCache::open_backend_namespace(&self.environment, product)?
            }
            TirCacheLocation::Root(root) => CompilationCache::open_backend_namespace_under(
                &self.environment,
                product,
                root.clone(),
            ),
            TirCacheLocation::Directory(_) => return None,
        };
        // Emission also ensures this anchor. Include it in the cached input
        // if a future lowering path constructs or replaces the LLVM module.
        self.ensure_generated_object_abi_anchor();
        let key = self.object_input_key();
        Some(LlvmObjectArtifact { store, key })
    }

    fn object_input_key(&self) -> String {
        let mut key = molt_ir::content_digest::CompilationCacheKey::new(b"molt-llvm-object-v1");
        key.field(
            b"optimization-pipeline",
            self.optimization.pipeline().as_bytes(),
        );
        #[cfg(feature = "polly")]
        if let Some(PollyPipeline) = self.polly {
            key.field(b"polly", b"early-stripmine-parallel");
        }
        key.field(b"triple", self.machine.get_triple().as_str().to_bytes());
        key.field(b"cpu", self.machine_cpu.as_bytes());
        key.field(b"cpu-features", self.machine_features.as_bytes());
        let bitcode = self.module.write_bitcode_to_memory();
        key.field(b"lowered-llvm-module", bitcode.as_slice());
        key.finish_hex()
    }

    /// Emit the target object for publication by the caller.
    pub fn emit_object(&self) -> Result<Vec<u8>, LLVMString> {
        use inkwell::targets::FileType;

        self.ensure_generated_object_abi_anchor();
        let object = self
            .machine
            .write_to_memory_buffer(&self.module, FileType::Object)?;
        Ok(object.as_slice().to_vec())
    }

    /// Emit LLVM assembly (`.s`) for debugging or manual inspection.
    pub fn emit_llvm_asm(&self, path: &std::path::Path) -> Result<(), LLVMString> {
        use inkwell::targets::FileType;

        self.ensure_generated_object_abi_anchor();
        self.machine
            .write_to_file(&self.module, FileType::Assembly, path)
    }
}

#[cfg(test)]
#[cfg(feature = "llvm")]
mod tests;
