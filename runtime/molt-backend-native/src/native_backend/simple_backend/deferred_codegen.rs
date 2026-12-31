use super::body_module::{
    BodyModule, CompiledBody, JoinError, SharedDefinitions, program_declarations,
};
use super::codegen_window::CodegenWindow;
use super::machine_code_cache::MachineCodeCache;
use super::*;
use molt_ir::backend_environment::{BackendEnv, BackendEnvironment};
use molt_ir::linkage_abi::NativeFunctionLinkageAbi;

pub(super) fn debug_file_stem(name: &str) -> String {
    name.chars()
        .map(|c| {
            if c.is_alphanumeric() || c == '_' {
                c
            } else {
                '_'
            }
        })
        .collect()
}

pub(in crate::native_backend) fn inspect_native_cfg(
    environment: &BackendEnvironment,
    name: &str,
    function: &Function,
) {
    // Zero-predecessor blocks are harmless dead code that Cranelift
    // skips during compilation.  Only log them when debugging.
    if environment
        .var_os(BackendEnv::MOLT_DUMP_CLIF_ON_CFG_ERROR)
        .is_some()
    {
        let zero_pred_blocks = find_zero_pred_blocks(function);
        if !zero_pred_blocks.is_empty() {
            eprintln!(
                "Backend CFG issue in {}: zero-predecessor blocks {:?}",
                name, zero_pred_blocks
            );
            eprintln!("CLIF {}:\n{}", name, function.display());
        }
    }
    if let Ok(filter) = environment.var(BackendEnv::MOLT_DUMP_CLIF_FUNC)
        && (name == filter || name.contains(&filter))
    {
        eprintln!("CLIF {}:\n{}", name, function.display());
    }
    if let Ok(path) = environment.var(BackendEnv::MOLT_DUMP_CLIF_FILE)
        && let Ok(clif_filter) = environment.var(BackendEnv::MOLT_DUMP_CLIF_FILE_FILTER)
        && name.contains(&clif_filter)
    {
        let clif_text = format!("CLIF {}:\n{}", name, function.display());
        let _ = std::fs::write(&path, &clif_text);
    }
}

pub(super) fn record_compiled_function(
    environment: &BackendEnvironment,
    name: &str,
    function: &Function,
) {
    if environment.enabled(BackendEnv::MOLT_DEBUG_COMPILED_FUNCS) {
        let _ = environment
            .debug_artifacts()
            .append("native/compiled_funcs.txt", format!("compiled: {}\n", name));
    }
    if let Ok(filter) = environment.var(BackendEnv::MOLT_DUMP_CLIF)
        && (filter == "1" || filter == name || name.contains(&filter))
    {
        let clif = format!("{}", function.display());
        eprintln!("CLIF {}:\n{}", name, clif);
        let sanitized = debug_file_stem(name);
        let _ = environment
            .debug_artifacts()
            .write(format!("clif/{sanitized}.txt"), clif);
    }
}

#[cfg(feature = "native-backend")]
pub(crate) struct DeferredDefine {
    pub(crate) func_id: cranelift_module::FuncId,
    pub(crate) func: cranelift_codegen::ir::Function,
    pub(crate) name: String,
}

pub(super) struct CompiledDefinition {
    pub(super) func_id: cranelift_module::FuncId,
    pub(super) name: String,
    pub(super) alignment: u64,
    pub(super) code: Vec<u8>,
    pub(super) relocs: Vec<cranelift_module::ModuleReloc>,
}

impl CompiledDefinition {
    /// The bytes and relocations of the function that `context` compiled.
    pub(super) fn of_context(
        func_id: cranelift_module::FuncId,
        name: String,
        context: &Context,
    ) -> Self {
        let buffer = &context
            .compiled_code()
            .expect("successful Cranelift compilation")
            .buffer;
        Self {
            func_id,
            name,
            alignment: buffer.min_alignment as u64,
            code: buffer.data().to_vec(),
            relocs: buffer
                .relocs()
                .iter()
                .map(|reloc| {
                    cranelift_module::ModuleReloc::from_mach_reloc(reloc, &context.func, func_id)
                })
                .collect(),
        }
    }
}

/// Cranelift rejected a compiled body.
#[derive(Debug)]
pub struct AssemblyError {
    name: String,
    cause: cranelift_codegen::CodegenError,
}

impl std::fmt::Display for AssemblyError {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(
            formatter,
            "Cranelift compilation failed for `{}`: {:?}",
            self.name, self.cause
        )
    }
}

impl std::error::Error for AssemblyError {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        Some(&self.cause)
    }
}

/// Why one body is not in the object.
#[derive(Debug)]
pub enum BodyFault {
    /// The lowering gives each cause that it has.
    Lowering {
        function: String,
        causes: Vec<String>,
    },
    Assembly(AssemblyError),
    Join {
        function: String,
        cause: JoinError,
    },
    /// The code generator panicked in this body.
    Unwound {
        function: String,
        message: String,
    },
}

impl BodyFault {
    /// Run the work of one body. A panic is the fault of that body, so each
    /// other body still gives its own.
    pub(super) fn isolate<T>(
        function: &str,
        work: impl FnOnce() -> Result<T, Self>,
    ) -> Result<T, Self> {
        std::panic::catch_unwind(std::panic::AssertUnwindSafe(work)).unwrap_or_else(|panic| {
            let text = panic.downcast_ref::<String>().map(String::as_str);
            let text = text.or_else(|| panic.downcast_ref::<&str>().copied());
            Err(Self::Unwound {
                function: function.to_owned(),
                message: text.unwrap_or("a panic with no text").to_owned(),
            })
        })
    }
}

impl BodyFault {
    pub fn function(&self) -> &str {
        match self {
            Self::Lowering { function, .. }
            | Self::Join { function, .. }
            | Self::Unwound { function, .. } => function,
            Self::Assembly(error) => &error.name,
        }
    }
}

impl std::fmt::Display for BodyFault {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Lowering { causes, .. } => formatter.write_str(&causes.join("\n")),
            Self::Assembly(error) => write!(formatter, "{error}"),
            Self::Join { function, cause } => write!(formatter, "define `{function}`: {cause}"),
            Self::Unwound { function, message } => write!(formatter, "{function}: {message}"),
        }
    }
}

pub(super) fn assemble_definition(
    definition: DeferredDefine,
    isa: &dyn isa::TargetIsa,
    cache: Option<&MachineCodeCache>,
) -> Result<CompiledDefinition, AssemblyError> {
    let DeferredDefine {
        func_id,
        func,
        name,
    } = definition;
    let mut context = Context::for_function(func);
    complete_native_control_flow(&mut context, isa, &name);
    let mut control = cranelift_codegen::control::ControlPlane::default();
    let compile = match cache {
        Some(cache) => cache.compile(&mut context, isa, &mut control),
        None => context.compile(isa, &mut control),
    };
    if let Err(error) = compile {
        return Err(AssemblyError {
            name,
            cause: error.inner,
        });
    }
    Ok(CompiledDefinition::of_context(func_id, name, &context))
}

/// Complete actual CFG ownership after FunctionBuilder has released SSA custody.
/// Emission-time reachability cannot authorize keeping a dead block or inventing
/// a terminator. Cranelift retires the whole unreachable component and its tables.
#[cfg(feature = "native-backend")]
pub(super) fn complete_native_control_flow(
    context: &mut Context,
    isa: &dyn isa::TargetIsa,
    name: &str,
) {
    context.flowgraph();
    for block in context.func.layout.blocks() {
        assert!(
            !context.domtree.is_reachable(block) || context.func.layout.last_inst(block).is_some(),
            "native codegen left REACHABLE block {block:?} empty (no terminator) in '{name}'; \
             fix its producer instead of inventing a trap or fallthrough"
        );
    }
    context
        .eliminate_unreachable_code(isa)
        .unwrap_or_else(|error| panic!("native CFG completion failed for '{name}': {error:?}"));
}

/// Take one body from final TIR to machine code. It reads only the program's
/// declarations, so any worker can run it.
#[expect(
    clippy::too_many_arguments,
    reason = "the immutable facts of the program"
)]
fn compile_body(
    environment: &BackendEnvironment,
    isa: &dyn isa::TargetIsa,
    program: &cranelift_module::ModuleDeclarations,
    id: cranelift_module::FuncId,
    definition: &NativeFinalFunction,
    table: &molt_ir::FunctionTable,
    linkage: &BTreeMap<String, NativeFunctionLinkageAbi>,
    runtime: &molt_ir::runtime_callable_symbols::RuntimeFnSet,
    cache: Option<&MachineCodeCache>,
) -> Result<CompiledBody, BodyFault> {
    let mut module = BodyModule::new(isa, program);
    let func_id = module
        .program_function(id)
        .unwrap_or_else(|error| panic!("declare `{}`: {error}", definition.tir.name));
    let func = SimpleBackend::lower_cranelift_definition(
        environment,
        &mut module,
        &mut RuntimeImportIds::default(),
        func_id,
        definition,
        table,
        linkage,
        runtime,
    )
    .map_err(|causes| BodyFault::Lowering {
        function: definition.tir.name.clone(),
        causes,
    })?;
    let name = definition.tir.name.clone();
    record_compiled_function(environment, &name, &func);
    let define = DeferredDefine {
        func_id,
        func,
        name,
    };
    let compiled = assemble_definition(define, isa, cache).map_err(|error| {
        let _ = environment
            .debug_artifacts()
            .append("native/cranelift_errors.txt", format!("{error}\n"));
        BodyFault::Assembly(error)
    })?;
    Ok(module.finish(compiled))
}

#[cfg(feature = "native-backend")]
impl SimpleBackend {
    /// Compile the bodies on the request's pool, and join them to the object in
    /// row order as they become ready. The calling thread is the writer, so it
    /// is not a thread of that pool. The result has the fault of each body that
    /// has one, and then there is no object.
    pub(in crate::native_backend::simple_backend) fn define_bodies(
        &mut self,
        bodies: Vec<(cranelift_module::FuncId, NativeFinalFunction)>,
        table: &molt_ir::FunctionTable,
        linkage: &BTreeMap<String, NativeFunctionLinkageAbi>,
        runtime: &molt_ir::runtime_callable_symbols::RuntimeFnSet,
        cache: Option<&MachineCodeCache>,
        timing: bool,
    ) -> Result<(), Vec<BodyFault>> {
        use std::time::{Duration, Instant};

        // Every body sees the same declarations, the frame sizes included.
        for (_, definition) in &bodies {
            Self::emit_walker_metadata(&mut self.module, &definition.tir);
        }
        let environment = self.environment.as_ref();
        let pool = self.compile_threads.request_pool(environment);
        let (module, isa) = self.module.object_parts();
        let program = &program_declarations(module.declarations());
        let rows = bodies.len();
        let room = molt_tir::memory_budget::backend_memory_headroom_bytes(environment);
        let window = &CodegenWindow::new(bodies, room);
        let start = Instant::now();
        let mut join_time = Duration::ZERO;
        let mut slowest: Option<(String, Duration)> = None;
        let mut faults = Vec::new();
        let mut shared = SharedDefinitions::default();
        pool.in_place_scope(|scope| {
            for _ in 0..pool.current_num_threads() {
                scope.spawn(move |_| {
                    while let Some((row, (id, definition))) = window.start() {
                        let start = Instant::now();
                        let made = BodyFault::isolate(&definition.tir.name, || {
                            compile_body(
                                environment,
                                isa,
                                program,
                                id,
                                &definition,
                                table,
                                linkage,
                                runtime,
                                cache,
                            )
                        });
                        drop(definition);
                        let bytes = match &made {
                            Ok(body) => body.bytes(),
                            Err(_) => 0,
                        };
                        window.finish(row, (made, start.elapsed()), bytes);
                    }
                });
            }
            window.join_each(rows, |(made, elapsed)| {
                let body = match made {
                    Ok(body) => body,
                    Err(fault) => {
                        faults.push(fault);
                        return false;
                    }
                };
                // There is no object, but a later body can have its own fault.
                if !faults.is_empty() {
                    return false;
                }
                let start = Instant::now();
                let name = body.name().to_owned();
                if let Err(cause) = body.publish(module, &mut shared) {
                    faults.push(BodyFault::Join {
                        function: name,
                        cause,
                    });
                    return false;
                }
                self.defined_func_names
                    .insert(compiled_execution_symbol(&name));
                join_time += start.elapsed();
                if slowest.as_ref().is_none_or(|(_, most)| elapsed > *most) {
                    slowest = Some((name, elapsed));
                }
                true
            });
        });
        if timing {
            eprintln!(
                "MOLT_BACKEND_TIMING: Cranelift bodies took {:.2?}, their join {join_time:.2?} of it",
                start.elapsed()
            );
            if let Some((name, elapsed)) = slowest {
                eprintln!("MOLT_BACKEND_TIMING: slowest function: `{name}` ({elapsed:.2?})");
            }
        }
        if faults.is_empty() {
            Ok(())
        } else {
            Err(faults)
        }
    }
}
