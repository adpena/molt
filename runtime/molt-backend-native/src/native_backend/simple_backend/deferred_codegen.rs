use super::body_module::{BodyModule, CompiledBody};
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
) -> Result<CompiledBody, Vec<String>> {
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
    )?;
    let name = definition.tir.name.clone();
    record_compiled_function(environment, &name, &func);
    let define = DeferredDefine {
        func_id,
        func,
        name,
    };
    let compiled = assemble_definition(define, isa, cache).unwrap_or_else(|error| {
        let _ = environment
            .debug_artifacts()
            .append("native/cranelift_errors.txt", format!("{error}\n"));
        panic!("{error}");
    });
    Ok(module.finish(compiled))
}

#[cfg(feature = "native-backend")]
impl SimpleBackend {
    /// Compile every body on the request's pool, then join them to the object
    /// in row order. Any failure stops the build: no object has a placeholder.
    pub(in crate::native_backend::simple_backend) fn define_bodies(
        &mut self,
        bodies: Vec<(cranelift_module::FuncId, NativeFinalFunction)>,
        table: &molt_ir::FunctionTable,
        linkage: &BTreeMap<String, NativeFunctionLinkageAbi>,
        runtime: &molt_ir::runtime_callable_symbols::RuntimeFnSet,
        cache: Option<&MachineCodeCache>,
        timing: bool,
    ) -> Result<(), Vec<String>> {
        use rayon::prelude::*;

        // Every body sees the same declarations, the frame sizes included.
        for (_, definition) in &bodies {
            Self::emit_walker_metadata(&mut self.module, &definition.tir);
        }
        let start = std::time::Instant::now();
        let compiled: Vec<_> = {
            let environment = self.environment.as_ref();
            let isa = self.module.isa();
            let program = self.module.declarations();
            self.compile_threads.request_pool(environment).install(|| {
                bodies
                    .into_par_iter()
                    .map(|(id, definition)| {
                        let start = std::time::Instant::now();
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
                        .map(|body| (body, start.elapsed()))
                    })
                    .collect()
            })
        };
        let compile_time = start.elapsed();
        let start = std::time::Instant::now();
        let mut slowest: Option<(String, std::time::Duration)> = None;
        for body in compiled {
            let (body, elapsed) = body?;
            let name = body.name().to_owned();
            body.publish(&mut self.module)
                .unwrap_or_else(|error| panic!("define `{name}`: {error}"));
            self.defined_func_names
                .insert(compiled_execution_symbol(&name));
            if slowest.as_ref().is_none_or(|(_, most)| elapsed > *most) {
                slowest = Some((name, elapsed));
            }
        }
        if timing {
            eprintln!(
                "MOLT_BACKEND_TIMING: Cranelift bodies took {compile_time:.2?}, their join {:.2?}",
                start.elapsed()
            );
            if let Some((name, elapsed)) = slowest {
                eprintln!("MOLT_BACKEND_TIMING: slowest function: `{name}` ({elapsed:.2?})");
            }
        }
        Ok(())
    }
}
