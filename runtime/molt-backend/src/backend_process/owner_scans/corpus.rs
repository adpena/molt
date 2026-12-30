//! One compiler invocation, one independent program per selector. The same
//! source session admits files for normal builds and for a corpus. Only
//! immutable module answers with identical lowering inputs can cross programs.
use super::program::{Admission, EntryRevision, FragmentInput};
use super::{OwnerSession, initializers, source_bodies::lowering_sites, wire};
use crate::backend_process::{read_bounded_request_bytes, stdin_request_limit_bytes};
use molt_backend::source_bodies::{
    ImportHook, ModuleImportPolicy, lower_entry_initializer, lower_module_initializer,
};
use molt_discovery::TargetMinor;
use molt_ir::backend_environment::{BackendEnv, BackendEnvironment};
use molt_ir::function_table::{FunctionId, OutsideSymbols, resolve_function_references_in};
use molt_ir::tir::{
    decline::Declines,
    footprint::OpFootprint,
    function::{TirFunction, TirModule},
    ops::TirOp,
    target_info::TargetInfo,
};
use molt_passes::tir::pass_delta::{CompilerEvent, CompilerStage, Unit, WorkResult};
use molt_passes::tir::{
    lower_from_simple::lower_to_tir_for_target, module_phase::run_module_pipeline,
    passes::run_pipeline, type_refine::refine_types,
};
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, BTreeSet};
use std::io::{self, Write};
use std::path::Path;
use std::rc::Rc;
use std::time::Duration;
use std::time::Instant;

#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
struct Request {
    target_minor: u8,
    target_sys_platform: Option<String>,
    filesystem: wire::ProgramFilesystemInputs,
    through: Stage,
}

#[derive(Clone, Copy, PartialEq, Eq, Deserialize, Serialize)]
#[serde(rename_all = "snake_case")]
enum Stage {
    Frontend,
    Optimization,
}

#[derive(Serialize)]
#[serde(rename_all = "snake_case", tag = "kind", content = "detail")]
enum Diagnostic {
    Admission(String),
    CompilerPanic(String),
    Rejected(Box<wire::ProgramRefusedSource>),
    NeedsAssessment(Vec<wire::ProgramUndiagnosedSource>),
    Provider {
        module: String,
        source: String,
        diagnostic: Option<Box<wire::ProgramSyntaxDiagnostic>>,
        refusal: Option<Box<wire::SyntaxRefusal>>,
    },
    Lowering {
        module: String,
        source: String,
        #[serde(serialize_with = "<[wire::LoweringSite]>::serialize")]
        sites: Rc<[wire::LoweringSite]>,
    },
    InvalidBody {
        module: String,
        message: String,
    },
}

#[derive(Serialize)]
#[serde(rename_all = "snake_case")]
enum Outcome {
    Failed,
    Complete,
    Partial,
    Refused,
}

#[derive(Default, Serialize)]
struct Timings {
    discovery_us: u64,
    discovery_work: super::program::DiscoveryWork,
    initializer_solves: u64,
    contextual_solves: u64,
    lowering_calls: usize,
    reused_refusals: usize,
    lowering_us: u64,
    verified_functions: usize,
    verify_us: u64,
    footprint_us: u64,
    tir_us: u64,
    optimization_us: u64,
    total_us: u64,
}

fn micros(start: Instant) -> u64 {
    start.elapsed().as_micros().try_into().unwrap_or(u64::MAX)
}

/// One entry per module occurrence, including refused source leaves
/// and modules not visited after an unwind. Multiple functions in a fragment
/// enter each stage once.
/// A fragment cannot witness any whole-image transition.
#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
enum FragmentProgress {
    RefusedSource,
    Settled,
    Lowering,
    Lifting,
    Verifying,
}

impl FragmentProgress {
    fn entered(self, stage: CompilerStage) -> bool {
        use CompilerStage::*;
        match stage {
            Settle => self >= Self::Settled,
            Lower => self >= Self::Lowering,
            Lift => self >= Self::Lifting,
            Verify => self >= Self::Verifying,
            ImageBind | Seal | Judge => false,
            Read | Parse | Bind | Provider | Demand | Initializer | Pass | Serialize => false,
        }
    }
}

#[derive(Default)]
struct Program {
    plan: Option<Vec<FragmentProgress>>,
    modules: Vec<Rc<Module>>,
    diagnostics: Vec<Diagnostic>,
    timings: Timings,
    reused: usize,
}

struct Module {
    name: String,
    entry_bindings: Option<initializers::EntryBindings>,
    functions: Vec<TirFunction>,
    footprint: OpFootprint,
    declined: Vec<FunctionId>,
}

enum LowerError {
    Invalid(String),
    Refused(Vec<wire::LoweringSite>),
}

/// An invalid body or failed admission is never a reusable fragment.
enum Fragment {
    Verified(Rc<Module>),
    Refused(Rc<[wire::LoweringSite]>),
}

#[derive(PartialEq)]
struct FragmentKey {
    source: wire::SyntaxFactsSource,
    context: wire::ProgramInitializerContext,
    entry_revision: Option<EntryRevision>,
}

struct Shared {
    key: FragmentKey,
    fragment: Fragment,
    progress: FragmentProgress,
}

struct Compiler<'a> {
    environment: &'a BackendEnvironment,
    through: Stage,
    target: TargetMinor,
    target_sys_platform: Option<String>,
    session: OwnerSession,
    shared: BTreeMap<String, Shared>,
}

#[derive(Serialize)]
struct FunctionDeclines<'a> {
    module: &'a str,
    function: &'a str,
    declines: &'a Declines,
}

#[derive(Serialize)]
struct Row<'a> {
    index: usize,
    selector: &'a wire::ProgramEntrySelector,
    through: Stage,
    outcome: Outcome,
    not_examined: Option<BTreeMap<CompilerStage, usize>>,
    reached: usize,
    lowered: usize,
    reused: usize,
    functions: usize,
    tir_op_bytes: usize,
    footprint: OpFootprint,
    declines: Vec<FunctionDeclines<'a>>,
    entry_bindings: Option<&'a initializers::EntryBindings>,
    diagnostics: &'a [Diagnostic],
    timings: &'a Timings,
}

impl Fragment {
    fn record(
        &self,
        row: &FragmentInput<'_>,
        modules: &mut Vec<Rc<Module>>,
        diagnostics: &mut Vec<Diagnostic>,
    ) {
        match self {
            Self::Verified(module) => modules.push(Rc::clone(module)),
            Self::Refused(sites) => diagnostics.push(Diagnostic::Lowering {
                module: row.name.to_owned(),
                source: row.key().to_owned(),
                sites: Rc::clone(sites),
            }),
        }
    }
}

impl Program {
    fn row<'a>(
        &'a self,
        index: usize,
        selector: &'a wire::ProgramEntrySelector,
        through: Stage,
    ) -> Row<'a> {
        let mut footprint = OpFootprint::default();
        let mut declines = Vec::new();
        let mut functions = 0;
        for module in &self.modules {
            footprint += module.footprint;
            functions += module.functions.len();
            declines.extend(module.declined.iter().map(|id| {
                let function = &module.functions[id.index()];
                FunctionDeclines {
                    module: &module.name,
                    function: &function.name,
                    declines: &function.declines,
                }
            }));
        }
        let reached = self.plan.as_ref().map_or(0, Vec::len);
        let not_examined = self.plan.as_ref().map(|plan| {
            CompilerStage::ALL
                .iter()
                .copied()
                .filter(|stage| stage.required())
                .filter_map(|stage| {
                    let missing = plan.iter().filter(|unit| !unit.entered(stage)).count();
                    (missing != 0).then_some((stage, missing))
                })
                .collect::<BTreeMap<_, _>>()
        });
        Row {
            index,
            selector,
            through,
            outcome: if self.diagnostics.iter().any(|d| {
                matches!(
                    d,
                    Diagnostic::CompilerPanic(_) | Diagnostic::InvalidBody { .. }
                )
            }) {
                Outcome::Failed
            } else if self.modules.is_empty() {
                Outcome::Refused
            } else if self.diagnostics.is_empty()
                && not_examined.as_ref().is_some_and(BTreeMap::is_empty)
                && self.modules.len() == reached
            {
                Outcome::Complete
            } else {
                Outcome::Partial
            },
            reached,
            not_examined,
            lowered: self.modules.len(),
            reused: self.reused,
            functions,
            tir_op_bytes: size_of::<TirOp>(),
            footprint,
            declines,
            entry_bindings: self
                .modules
                .iter()
                .find_map(|module| module.entry_bindings.as_ref()),
            diagnostics: &self.diagnostics,
            timings: &self.timings,
        }
    }
}

impl Compiler<'_> {
    fn compile(
        &mut self,
        request: &wire::ProgramRevisionRequest,
        program: &mut Program,
    ) -> Result<(), String> {
        let started = Instant::now();
        self.session.revisions.profile = self.environment.profile().cloned();
        let answer = self.session.fragments(request, self.target);
        if let Some(stream) = self.environment.profile() {
            let entry = &request
                .filesystem
                .as_ref()
                .expect("filesystem input")
                .selectors[0]
                .value;
            let result = if answer.is_ok() {
                WorkResult::Computed
            } else {
                WorkResult::Refused
            };
            CompilerEvent::new(
                CompilerStage::Settle,
                Unit::Program { entry },
                started.elapsed(),
                result,
            )
            .emit(stream);
        }
        let answer = answer?;
        program.timings.discovery_us = micros(started);
        program.timings.discovery_work = self.session.program.work;
        program.timings.initializer_solves = self.session.evaluation.initializer_solves();
        program.timings.contextual_solves = self.session.evaluation.contextual_solves();
        let plan = match answer {
            Admission::Held(plan) => plan,
            Admission::Providers(_) => return Err("expected a file or module entry".into()),
            Admission::Rejected(entry) => {
                self.shared.clear();
                program.diagnostics.push(Diagnostic::Rejected(entry));
                return Ok(());
            }
            Admission::NeedsAssessment(rows) => {
                self.shared.clear();
                program.diagnostics.push(Diagnostic::NeedsAssessment(rows));
                return Ok(());
            }
        };
        self.shared.retain(|name, _| plan.contains(name));
        let refused_sources = plan.refused().len();
        for refused in plan.refused() {
            let row = refused?;
            program.diagnostics.push(Diagnostic::Provider {
                source: row.raw_digest,
                module: row.module,
                diagnostic: row.diagnostic.map(Box::new),
                refusal: row.codegen_refusal.map(Box::new),
            });
        }
        let entry = plan.entry();
        let spawn = plan.spawn();
        let policy = request.filesystem.as_ref().expect("held filesystem");
        let script = policy.selectors[0].kind == wire::ProgramEntrySelectorKind::File;
        let entry_mode = match (script, spawn) {
            (true, true) => wire::ProgramInitializerMode::ScriptUnlessSpawning,
            (true, false) => wire::ProgramInitializerMode::Script,
            (false, true) => wire::ProgramInitializerMode::MainUnlessSpawning,
            (false, false) => wire::ProgramInitializerMode::Main,
        };
        let units = program
            .plan
            .insert(vec![FragmentProgress::Settled; plan.len()]);
        // Source refusals are graph leaves omitted from the lowering plan.
        // Include them in the denominator even if the first lowering unwinds.
        units.extend(std::iter::repeat_n(
            FragmentProgress::RefusedSource,
            refused_sources,
        ));
        for (row, progress) in plan.modules().zip(units) {
            let mode = if row.name != entry {
                wire::ProgramInitializerMode::Imported
            } else {
                entry_mode
            };
            let input = FragmentKey {
                source: row.identity(),
                context: context(&row, mode)?,
                entry_revision: (row.name == entry).then(|| plan.entry_revision()),
            };
            let profile = self.environment.profile().map(|stream| {
                let mut key = molt_ir::content_digest::CompilationCacheKey::new(b"module-profile");
                key.field(
                    b"source",
                    &serde_json::to_vec(&input.source).expect("source"),
                );
                key.field(
                    b"context",
                    &serde_json::to_vec(&input.context).expect("initializer"),
                );
                (stream, key.finish_hex())
            });
            if let Some(prior) = self.shared.get(row.name)
                && prior.key == input
            {
                if let Some((stream, context)) = &profile {
                    CompilerEvent::new(
                        CompilerStage::Lower,
                        Unit::Module {
                            module: row.name,
                            context,
                        },
                        Duration::ZERO,
                        WorkResult::Reused,
                    )
                    .emit(stream);
                }
                *progress = prior.progress;
                match prior.fragment {
                    Fragment::Verified(_) => program.reused += 1,
                    Fragment::Refused(_) => program.timings.reused_refusals += 1,
                }
                prior
                    .fragment
                    .record(&row, &mut program.modules, &mut program.diagnostics);
                continue;
            }
            let fragment = match self.lower(
                &row,
                &input.context,
                &mut program.timings,
                progress,
                profile
                    .as_ref()
                    .map(|(stream, key)| (*stream, key.as_str())),
            ) {
                Ok(module) => Fragment::Verified(Rc::new(module)),
                Err(LowerError::Refused(sites)) => Fragment::Refused(sites.into()),
                Err(LowerError::Invalid(message)) => {
                    self.shared.remove(row.name);
                    program.diagnostics.push(Diagnostic::InvalidBody {
                        module: row.name.to_owned(),
                        message,
                    });
                    continue;
                }
            };
            fragment.record(&row, &mut program.modules, &mut program.diagnostics);
            self.shared.insert(
                row.name.to_owned(),
                Shared {
                    key: input,
                    fragment,
                    progress: *progress,
                },
            );
        }
        Ok(())
    }

    fn lower(
        &self,
        row: &FragmentInput<'_>,
        context: &wire::ProgramInitializerContext,
        timing: &mut Timings,
        progress: &mut FragmentProgress,
        profile: Option<(&molt_ir::backend_environment::ProfileStream, &str)>,
    ) -> Result<Module, LowerError> {
        let start = Instant::now();
        let invalid = LowerError::Invalid;
        *progress = FragmentProgress::Lowering;
        let lowering = || {
            let source = row.source;
            let symbols =
                molt_backend::source_bodies::reserve_code_symbols(source, &context.function_prefix)
                    .ok_or_else(|| {
                        LowerError::Refused(
                            super::source_bodies::module_refusal(
                                source,
                                wire::BodyRefusalKind::SymbolReservation,
                            )
                            .sites,
                        )
                    })?;
            let code_symbols = symbols
                .iter()
                .map(|(site, symbol)| (*site, symbol.as_str()))
                .collect();
            // Registry publication has not run. Keep the real import transaction
            // and hook lookup rather than inventing a closed dispatch slot.
            let imports = ModuleImportPolicy {
                fixed_rows: &BTreeMap::new(),
                hook: ImportHook::ObserveFrame,
            };
            let input = initializers::lowering_input(
                context,
                &code_symbols,
                imports,
                self.target_sys_platform.as_deref(),
                &row.deletes,
            );
            let frame_writer = input.frame_locals_may_be_written;
            let is_entry = context.mode != wire::ProgramInitializerMode::Imported;
            let lower = if is_entry {
                lower_entry_initializer
            } else {
                lower_module_initializer
            };
            let initializer = lower(source, input)
                .map_err(|refusal| LowerError::Refused(lowering_sites(source, &refusal)))?;
            let bindings = if is_entry {
                Some(
                    initializers::entry_bindings(&initializer, source.tree(), row)
                        .map_err(invalid)?,
                )
            } else {
                None
            };
            initializer
                .into_document(imports, &context.global_layout, frame_writer)
                .map(|(document, _)| (document.ir.functions, bindings))
                .map_err(|error| invalid(format!("initializer dependencies: {error:?}")))
        };
        timing.lowering_calls += 1;
        let bodies = lowering();
        timing.lowering_us += micros(start);
        if let Some((stream, context)) = profile {
            CompilerEvent::new(
                CompilerStage::Lower,
                Unit::Module {
                    module: row.name,
                    context,
                },
                start.elapsed(),
                if bodies.is_ok() {
                    WorkResult::Computed
                } else {
                    WorkResult::Refused
                },
            )
            .emit(stream);
        }
        let (mut bodies, entry_bindings) = bodies?;
        let start = Instant::now();
        // The source issuer returns symbolic references. Bind them in the
        // fragment's own row order before lifting. Only the full image may
        // publish global cell reads, since another module may still write.
        resolve_function_references_in(&mut bodies, OutsideSymbols::Reject)
            .map_err(|err| invalid(err.to_string()))?;
        timing.tir_us += micros(start);
        let target = TargetInfo::native_release_fast();
        let mut functions = Vec::with_capacity(bodies.len());
        for body in bodies {
            let start = Instant::now();
            molt_ir::ir_schema::validate_function_op_shapes(&body)
                .map_err(|err| invalid(format!("{err:?}")))?;
            *progress = FragmentProgress::Lifting;
            let mut function = lower_to_tir_for_target(self.environment, &body, &target);
            timing.tir_us += micros(start);
            if let Some((stream, context)) = profile {
                CompilerEvent::new(
                    CompilerStage::Lift,
                    Unit::Function {
                        function: &function.name,
                        context,
                    },
                    start.elapsed(),
                    WorkResult::Computed,
                )
                .emit(stream);
            }
            if self.through == Stage::Optimization {
                let start = Instant::now();
                refine_types(&mut function);
                run_pipeline(self.environment, &mut function, &target);
                refine_types(&mut function);
                timing.optimization_us += micros(start);
            }
            functions.push(function);
        }
        if self.through == Stage::Optimization {
            let start = Instant::now();
            let mut fragment = TirModule::with_own_table(row.name, functions);
            run_module_pipeline(
                self.environment,
                &mut fragment,
                &target,
                &Default::default(),
                None,
                None,
                None,
            );
            functions = fragment.functions;
            timing.optimization_us += micros(start);
        }
        let mut verification = Duration::ZERO;
        let mut measurement = Duration::ZERO;
        let mut footprint = OpFootprint::default();
        let mut declined = Vec::new();
        for (index, function) in functions.iter().enumerate() {
            *progress = FragmentProgress::Verifying;
            timing.verified_functions += 1;
            let began = Instant::now();
            let verified = molt_ir::tir::verify::verify_function(function);
            let measured_at = Instant::now();
            let elapsed = measured_at.duration_since(began);
            verification += elapsed;
            let mut measured = OpFootprint::default();
            for op in function.blocks().flat_map(|block| &block.ops) {
                measured.observe(op);
            }
            footprint += measured;
            if !function.declines.is_empty() {
                declined.push(FunctionId::from_index(index));
            }
            measurement += measured_at.elapsed();
            if let Some((stream, context)) = profile {
                CompilerEvent::new(
                    CompilerStage::Verify,
                    Unit::Function {
                        function: &function.name,
                        context,
                    },
                    elapsed,
                    if verified.is_ok() {
                        WorkResult::Computed
                    } else {
                        WorkResult::Refused
                    },
                )
                .with_footprint(measured)
                .emit(stream);
            }
            if let Err(errors) = verified {
                timing.verify_us += verification.as_micros() as u64;
                timing.footprint_us += measurement.as_micros() as u64;
                return Err(invalid(format!("{}: {errors:?}", function.name)));
            }
        }
        timing.verify_us += verification.as_micros() as u64;
        timing.footprint_us += measurement.as_micros() as u64;
        Ok(Module {
            entry_bindings,
            name: row.name.to_owned(),
            functions,
            footprint,
            declined,
        })
    }
}

fn context(
    row: &FragmentInput<'_>,
    mode: wire::ProgramInitializerMode,
) -> Result<wire::ProgramInitializerContext, String> {
    let filename = row.filename();
    let premise = row.premise;
    let package_directory = if row.package() {
        Some(
            Path::new(filename)
                .parent()
                .and_then(Path::to_str)
                .ok_or("invalid package directory")?
                .to_owned(),
        )
    } else {
        None
    };
    let spelling: String = row
        .name
        .chars()
        .map(|ch| {
            if ch.is_alphanumeric() || matches!(ch, '_' | '.') {
                ch
            } else {
                '_'
            }
        })
        .collect();
    let globals: BTreeSet<_> = row
        .initializer_bindings
        .iter()
        .map(String::as_str)
        .chain(row.binding_writers.iter().flatten().copied())
        .filter(|name| !(name.len() > 4 && name.starts_with("__") && name.ends_with("__")))
        .collect();
    Ok(wire::ProgramInitializerContext {
        module: row.name.to_owned(),
        filename: filename.to_owned(),
        mode,
        requires_app_bindings: false,
        package_directory,
        symbol: format!("pyinit.{spelling}"),
        function_prefix: format!("py.{spelling}."),
        global_layout: globals.into_iter().map(str::to_owned).collect(),
        import_hook: wire::ProgramImportHook::ObserveFrame,
        frame_locals: if premise.frame_locals_writer.is_some() {
            wire::ProgramFrameLocals::MayWrite
        } else {
            wire::ProgramFrameLocals::Stable
        },
        own_namespace_deletes: row
            .deletes
            .iter()
            .copied()
            .map(crate::backend_process::syntax_facts::source_key)
            .collect(),
    })
}

/// The sink sees verified, fenced programs while their TIR is still live.
/// Reporting, judging and execution can consume the same program boundary.
fn visit(
    request: Request,
    environment: &BackendEnvironment,
    #[cfg(test)] before_publish: impl Fn(usize),
    mut consume: impl FnMut(usize, &wire::ProgramEntrySelector, &Program) -> io::Result<()>,
) -> io::Result<()> {
    let target = TargetMinor::from_minor(request.target_minor)
        .ok_or_else(|| io::Error::new(io::ErrorKind::InvalidInput, "unsupported corpus target"))?;
    let mut compiler = Compiler {
        environment,
        target,
        target_sys_platform: request.target_sys_platform.clone(),
        through: request.through,
        session: OwnerSession::default(),
        shared: BTreeMap::new(),
    };
    let mut input = request.filesystem;
    let selectors = std::mem::take(&mut input.selectors);
    if selectors.is_empty()
        || selectors
            .iter()
            .any(|entry| entry.kind == wire::ProgramEntrySelectorKind::Provider)
    {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "a corpus needs file or module entries",
        ));
    }
    let mut revision = wire::ProgramRevisionRequest {
        operation: 0,
        revision: 1,
        previous: None,
        target_minor: request.target_minor,
        target_sys_platform: request.target_sys_platform,
        filesystem: Some(input),
        initializers: None,
        callables: None,
        application_entries: None,
    };
    for (index, selector) in selectors.iter().enumerate() {
        let started = Instant::now();
        revision.operation += 1;
        let entries = &mut revision
            .filesystem
            .as_mut()
            .expect("filesystem request")
            .selectors;
        entries.clear();
        entries.push(selector.clone());
        // As in the hosted compiler, a failed job cannot publish. Drop the
        // entire owner on unwind before touching another program.
        let mut program = Program::default();
        let answer = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            compiler
                .compile(&revision, &mut program)
                .and_then(|()| {
                    #[cfg(test)]
                    before_publish(index);
                    compiler.session.publish_program_output(|| Ok(()))
                })
                .map_err(Diagnostic::Admission)
        }))
        .unwrap_or_else(|panic| {
            compiler.session = OwnerSession::default();
            let detail = panic
                .downcast_ref::<&str>()
                .copied()
                .or_else(|| panic.downcast_ref::<String>().map(String::as_str))
                .unwrap_or("non-string panic payload");
            Err(Diagnostic::CompilerPanic(detail.into()))
        });
        if let Err(diagnostic) = answer {
            compiler.shared.clear();
            // A failed owner publishes no fragments. Preserve which work
            // actually ran even when a later stage unwound.
            program.modules.clear();
            program.reused = 0;
            // A failed publication cannot vouch for earlier source facts.
            program.diagnostics.clear();
            program.diagnostics.push(diagnostic);
        }
        program.timings.total_us = micros(started);
        consume(index, selector, &program)?;
    }
    Ok(())
}

/// Record the actual admission inputs of a local compiler session. The replay
/// reads the sources again, so consumers compare their own input witnesses.
pub(in crate::backend_process) fn capture_request(
    destination: &mut Option<std::ffi::OsString>,
    revision: &wire::ProgramRevisionRequest,
) -> io::Result<()> {
    let Some(filesystem) = &revision.filesystem else {
        return Ok(());
    };
    let Some(path) = destination.take() else {
        return Ok(());
    };
    let request = Request {
        target_minor: revision.target_minor,
        target_sys_platform: revision.target_sys_platform.clone(),
        filesystem: filesystem.clone(),
        through: Stage::Frontend,
    };
    let mut writer = io::BufWriter::new(std::fs::File::create_new(path)?);
    serde_json::to_writer(&mut writer, &request)?;
    writer.flush()
}

/// A source revision under two different import names is two modules.
/// Coordinates alone do not distinguish an enclosing statement from a
/// same-span expression. Keep the source class in the site identity.
#[derive(Default)]
struct Census {
    programs: usize,
    unpublished: usize,
    stages: BTreeMap<CompilerStage, StageCounts>,
    modules: BTreeMap<(String, String), usize>,
    groups: Vec<RefusalGroup>,
}

#[derive(Default, Serialize)]
struct StageCounts {
    programs_examined: usize,
    programs_total: usize,
    programs_unknown: usize,
    module_occurrences_examined: usize,
    module_occurrences_total: usize,
    module_occurrences_not_examined: usize,
}

struct RefusalGroup {
    reason: wire::BodyRefusalKind,
    provenance: wire::RefusalOrigin,
    sites: BTreeSet<(usize, u32, u32, u32, u32, String)>,
    modules: BTreeSet<usize>,
    programs: BTreeSet<usize>,
}

#[derive(Serialize)]
struct Count {
    reason: wire::BodyRefusalKind,
    provenance: wire::RefusalOrigin,
    sites: usize,
    modules: usize,
    programs: usize,
}

#[derive(Serialize)]
struct Coverage {
    reason: wire::BodyRefusalKind,
    additional_programs: usize,
}

impl Census {
    fn record(&mut self, row: &Row<'_>) {
        self.programs += 1;
        let unpublished = row
            .diagnostics
            .iter()
            .any(|d| matches!(d, Diagnostic::Admission(_) | Diagnostic::CompilerPanic(_)));
        self.unpublished += usize::from(unpublished);
        for &stage in CompilerStage::ALL.iter().filter(|stage| stage.required()) {
            let counts = self.stages.entry(stage).or_default();
            counts.programs_total += 1;
            if unpublished {
                continue;
            }
            let Some(missing) = &row.not_examined else {
                counts.programs_unknown += 1;
                continue;
            };
            let missing = missing.get(&stage).copied().unwrap_or(0);
            counts.programs_examined += usize::from(row.reached > 0 && missing == 0);
            counts.module_occurrences_total += row.reached;
            counts.module_occurrences_examined += row.reached - missing;
            counts.module_occurrences_not_examined += missing;
        }
        for diagnostic in row.diagnostics {
            let (module, source, sites) = match diagnostic {
                Diagnostic::Lowering {
                    module,
                    source,
                    sites,
                } => (module, source, sites.as_ref()),
                Diagnostic::Provider { module, source, .. } => (module, source, &[][..]),
                _ => continue,
            };
            let next = self.modules.len();
            let id = *self
                .modules
                .entry((module.clone(), source.clone()))
                .or_insert(next);
            for site in sites {
                let provenance = site.provenance;
                let reason = site.reason;
                let group = match self
                    .groups
                    .iter_mut()
                    .find(|g| g.reason == reason && g.provenance == provenance)
                {
                    Some(group) => group,
                    None => {
                        self.groups.push(RefusalGroup {
                            reason,
                            provenance,
                            sites: BTreeSet::new(),
                            modules: BTreeSet::new(),
                            programs: BTreeSet::new(),
                        });
                        self.groups.last_mut().expect("inserted group")
                    }
                };
                group.programs.insert(row.index);
                group.modules.insert(id);
                let key = &site.site;
                group.sites.insert((
                    id,
                    key.line,
                    key.col,
                    key.end_line,
                    key.end_col,
                    key.kind.clone(),
                ));
            }
        }
    }

    // Cover programs that encountered a root, not programs that would
    // become complete after a fix. Break ties by first traversal order.
    fn summary(&self) -> (Vec<Count>, Vec<Coverage>) {
        let counts = self
            .groups
            .iter()
            .map(|g| Count {
                reason: g.reason,
                provenance: g.provenance,
                sites: g.sites.len(),
                modules: g.modules.len(),
                programs: g.programs.len(),
            })
            .collect();
        let mut covered = BTreeSet::new();
        let mut order = Vec::new();
        while let Some((group, additional_programs)) = self
            .groups
            .iter()
            .rev()
            .filter(|g| g.provenance == wire::RefusalOrigin::Root)
            .map(|g| (g, g.programs.difference(&covered).count()))
            .filter(|(_, n)| *n > 0)
            .max_by_key(|(_, n)| *n)
        {
            covered.extend(group.programs.iter().copied());
            order.push(Coverage {
                reason: group.reason,
                additional_programs,
            });
        }
        (counts, order)
    }
}

pub(crate) fn run_corpus(environment: &BackendEnvironment) -> io::Result<()> {
    let raw =
        read_bounded_request_bytes(io::stdin().lock(), stdin_request_limit_bytes(), "corpus")?;
    let request: Request = serde_json::from_slice(&raw)?;
    if environment.enabled(BackendEnv::MOLT_EMIT_PASS_DELTA)
        && let Some(path) = environment.var_os(BackendEnv::MOLT_PASS_DELTA_PATH)
    {
        environment.begin_profile(Path::new(&path))?;
    }
    let through = request.through;
    let mut out = io::BufWriter::new(io::stdout().lock());
    let mut census = Census::default();
    let mut failed = 0;
    let mut complete = 0;
    let mut serialization = std::time::Duration::ZERO;
    visit(
        request,
        environment,
        #[cfg(test)]
        |_| {},
        |index, selector, program| {
            let row = program.row(index, selector, through);
            census.record(&row);
            failed += usize::from(matches!(row.outcome, Outcome::Failed));
            complete += usize::from(matches!(row.outcome, Outcome::Complete));
            let start = Instant::now();
            serde_json::to_writer(&mut out, &row)?;
            let elapsed = start.elapsed();
            serialization += elapsed;
            if let Some(stream) = environment.profile() {
                CompilerEvent::new(
                    CompilerStage::Serialize,
                    Unit::Program {
                        entry: &selector.value,
                    },
                    elapsed,
                    WorkResult::Computed,
                )
                .emit(stream);
            }
            writeln!(out)?;
            out.flush()
        },
    )?;
    if let Some(stream) = environment.profile() {
        stream.finish()?;
    }
    let (counts, order) = census.summary();
    eprintln!(
        "corpus distinct_refused_module_revisions={} refusals={} root_cover={}",
        census.modules.len(),
        serde_json::to_string(&counts)?,
        serde_json::to_string(&order)?
    );
    eprintln!(
        "corpus judged_complete={complete} programs={} unpublished={} stages={}",
        census.programs,
        census.unpublished,
        serde_json::to_string(&census.stages)?
    );
    eprintln!("corpus serialization_us={}", serialization.as_micros());
    if failed > 0 {
        return Err(io::Error::other(format!(
            "{failed} programs failed internal compiler checks"
        )));
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn zero_roots_and_verified_fragments_do_not_prove_judgment() {
        use CompilerStage::*;
        let selector = wire::ProgramEntrySelector {
            kind: wire::ProgramEntrySelectorKind::File,
            value: "entry.py".into(),
        };
        let mut program = Program {
            plan: Some(vec![FragmentProgress::Verifying]),
            ..Program::default()
        };
        program.modules.push(Rc::new(Module {
            name: "entry".into(),
            entry_bindings: None,
            functions: vec![],
            footprint: OpFootprint::default(),
            declined: vec![],
        }));
        let verified = program.row(0, &selector, Stage::Frontend);
        assert_eq!(verified.reached, verified.lowered);
        assert!(matches!(verified.outcome, Outcome::Partial));
        assert_eq!(
            verified.not_examined,
            Some(BTreeMap::from([(ImageBind, 1), (Seal, 1), (Judge, 1)]))
        );
        program
            .plan
            .as_mut()
            .unwrap()
            .push(FragmentProgress::Lowering);
        let row = program.row(0, &selector, Stage::Frontend);
        assert!(matches!(row.outcome, Outcome::Partial));
        assert_eq!(
            row.not_examined,
            Some(BTreeMap::from([
                (Lift, 1),
                (Verify, 1),
                (ImageBind, 2),
                (Seal, 2),
                (Judge, 2)
            ]))
        );
        let unknown = Program::default();
        assert!(
            unknown
                .row(1, &selector, Stage::Frontend)
                .not_examined
                .is_none()
        );
        let mut census = Census::default();
        census.record(&row);
        census.record(&unknown.row(1, &selector, Stage::Frontend));
        let lift = &census.stages[&Lift];
        assert_eq!(
            (
                lift.programs_examined,
                lift.programs_total,
                lift.programs_unknown
            ),
            (0, 2, 1)
        );
        assert_eq!(
            (
                lift.module_occurrences_examined,
                lift.module_occurrences_total,
                lift.module_occurrences_not_examined
            ),
            (1, 2, 1)
        );
        assert_eq!(census.stages[&Judge].module_occurrences_not_examined, 2);
        assert_eq!(census.stages[&Lower].programs_examined, 1);
        assert!(census.summary().0.is_empty());
    }

    #[cfg(all(feature = "filesystem-discovery", any(unix, windows)))]
    fn files(cwd: &Path, count: usize, assessments: serde_json::Value) -> Request {
        let selector = serde_json::json!({"kind": "file", "value": "app.py"});
        serde_json::from_value(serde_json::json!({
            "target_minor": 15, "through": "frontend",
            "filesystem": {
                "cwd": cwd, "selectors": vec![selector; count],
                "roots": [{"kind": "program", "path": cwd}], "search": [0],
                "aliases": [], "external_packages": [], "explicit_roots": [], "core_roots": [],
                "providers": [], "machinery_roots": [], "machinery_implementation": [],
                "native_source_packages": [], "native_support": [],
                "assessments": assessments,
                "canonical_imports": true, "diagnostic_authority": vec![0_u8; 32],
                "normal_none_intrinsics": [0, 0, 0, 0]
            }
        }))
        .unwrap()
    }

    #[cfg(all(feature = "filesystem-discovery", any(unix, windows)))]
    #[test]
    fn entry_binding_requires_a_stable_adopting_definition() {
        let root = tempfile::tempdir().unwrap();
        let cwd = root.path().canonicalize().unwrap();
        std::fs::write(cwd.join("helper.py"), "def imported(): return 1\n").unwrap();
        let inputs = [
            concat!(
                "def plain(x): return x\n",
                "alias = plain\n",
                "from helper import imported\n",
                "def _identity(fn): return fn\n",
                "@_identity\ndef decorated(): return 1\n",
                "def replaced(): return 1\nreplaced = 7\n",
                "def gone(): return 1\ndel gone\n",
                "def task(): yield 1\n",
                "def closed(x): return x\ndef closed[T](x): return T\n",
                "def final[T](x): return T\ndef final(x): return x\n",
                "def annotation[T](x: T) -> T: return x\n",
                "def mapped(): return 1\nglobals()['mapped'] = 7\n",
            ),
            "def f(): return 1\nglobals()['f'] = 7\n",
            "def f(): return 1\nglobals()[key] = 7\n",
            "def f(): return 1\ndef change(): globals()['f'] = 7\nchange()\n",
            "def f(): return 1\ndef change():\n    global f\n    f = 7\n",
            "while True:\n    def f(): return 1\n    if f(): break\n",
            "def f(): return 1\nif flag: del f\n",
            "def f(): return 1\nif flag: f = 8\n",
            "def f(): return 1\ndef change(): globals()['f'] = 7\n",
        ];
        let mut visits = 0;
        std::fs::write(cwd.join("app.py"), inputs[0]).unwrap();
        visit(
            files(&cwd, inputs.len(), serde_json::json!([])),
            &BackendEnvironment::default(),
            |_| {},
            |index, selector, program| {
                let row = program.row(index, selector, Stage::Frontend);
                let entries = row.entry_bindings.unwrap_or_else(|| {
                    panic!(
                        "{}: {}",
                        index,
                        serde_json::to_string(row.diagnostics).unwrap()
                    )
                });
                use initializers::Decision::*;
                if index == 0 {
                    let entry = program
                        .modules
                        .iter()
                        .find(|m| m.entry_bindings.is_some())
                        .unwrap();
                    let candidate = |name: &str| {
                        let Candidate(id) = entries[name].decision else {
                            panic!("{name}: {:?}", entries[name])
                        };
                        &entry.functions[id.index()].name
                    };
                    assert_eq!(candidate("plain"), "py.app.plain");
                    assert_eq!(candidate("annotation"), "py.app.annotation");
                    assert_eq!(candidate("final"), "py.app.final_1");
                    for (name, expected) in [
                        ("alias", DynamicCallableAliasRequiresModuleDispatch),
                        ("imported", ImportedBindingRequiresModuleDispatch),
                        ("_identity", PrivateName),
                        ("decorated", DecoratedBindingRequiresModuleDispatch),
                        ("replaced", DynamicReboundBinding),
                        ("gone", DeletedBinding),
                        ("task", StatefulCallableRequiresModuleDispatch),
                        ("closed", ClosureCallableRequiresModuleDispatch),
                        ("mapped", DynamicModuleBindingRequiresModuleDispatch),
                    ] {
                        assert_eq!(entries[name].decision, expected, "{name}");
                    }
                    for name in ["closed", "final"] {
                        let [prior] = entries[name].superseded.as_slice() else {
                            panic!("lost {name}")
                        };
                        assert_eq!(
                            entry.functions[prior.index()].name,
                            format!("py.app.{name}")
                        );
                    }
                    let hidden = entries["closed"].excluded_body.unwrap();
                    assert_eq!(entry.functions[hidden.index()].name, "py.app.closed_1");
                } else {
                    assert!(entries["f"].superseded.is_empty());
                    assert_eq!(
                        entries["f"].decision, DynamicModuleBindingRequiresModuleDispatch,
                        "{}",
                        inputs[index]
                    );
                }
                if let Some(next) = inputs.get(index + 1) {
                    std::fs::write(cwd.join("app.py"), next).unwrap();
                }
                visits += 1;
                Ok(())
            },
        )
        .unwrap();
        assert_eq!(visits, inputs.len());
    }

    #[cfg(all(feature = "filesystem-discovery", any(unix, windows)))]
    #[test]
    fn entry_reuse_is_fenced_by_a_writer_in_another_file() {
        use initializers::Decision::*;
        let root = tempfile::tempdir().unwrap();
        let cwd = root.path().canonicalize().unwrap();
        let helper = cwd.join("helper.py");
        std::fs::write(cwd.join("app.py"), "def f(): return 1\nimport helper\n").unwrap();
        std::fs::write(&helper, "pass\n").unwrap();
        visit(
            files(&cwd, 5, serde_json::json!([])),
            &BackendEnvironment::default(),
            |_| {},
            |index, selector, program| {
                let row = program.row(index, selector, Stage::Frontend);
                let entries = row.entry_bindings.unwrap_or_else(|| {
                    panic!("{}", serde_json::to_string(row.diagnostics).unwrap())
                });
                assert_eq!(row.reused, [0, 2, 0, 2, 0][index]);
                assert_eq!(row.timings.lowering_calls, 2 - row.reused);
                let decision = &entries["f"].decision;
                if matches!(index, 2 | 3) {
                    assert_eq!(*decision, DynamicModuleBindingRequiresModuleDispatch);
                } else {
                    assert!(matches!(decision, Candidate(_)), "{decision:?}");
                }
                if index == 1 {
                    std::fs::write(&helper, "import app\napp.f = 42\n").unwrap();
                } else if index == 3 {
                    std::fs::write(&helper, "pass\n").unwrap();
                }
                Ok(())
            },
        )
        .unwrap();
    }

    #[cfg(all(feature = "filesystem-discovery", any(unix, windows)))]
    #[test]
    fn native_support_fences_planning_inputs_across_artifacts_and_revisions() {
        use sha2::{Digest, Sha256};
        use std::fs;
        let root = tempfile::tempdir().unwrap();
        let cwd = root.path().canonicalize().unwrap();
        fs::create_dir(cwd.join("bridge")).unwrap();
        fs::write(cwd.join("app.py"), "import native_ext\n").unwrap();
        fs::write(cwd.join("other.py"), "print(42)\n").unwrap();
        let a = "from .b import dep\ndef public(): return dep()\n";
        let b = "def dep(): return 42\ndef other(): return 17\n";
        let plan_only = cwd.join("bridge/a.py");
        fs::write(cwd.join("bridge/b.py"), b).unwrap();
        let mut req = files(&cwd, 11, serde_json::json!([]));
        // No source for A yet. Only B's artifact is reached. Its only
        // required definition comes from a read in A, owned by another.
        // An unused declaration must survive both a stale and a missing file.
        for index in [0, 5, 8] {
            req.filesystem.selectors[index].value = "other.py".into();
        }
        req.filesystem.native_source_packages = vec!["bridge".into()];
        for (id, name, module, text, exports) in [
            (1, "native_ext", "b", b, vec![]),
            (2, "native_aux", "a", a, vec!["public".into()]),
        ] {
            req.filesystem.providers.push(wire::ProgramFixedProvider {
                name: name.into(),
                kind: wire::ProgramProviderKind::NativeArtifact,
                sha256: Some(vec![id; 32]),
                python_exports: vec![],
                runtime_imports: vec![],
            });
            req.filesystem
                .native_support
                .push(wire::ProgramNativeSupport {
                    module: format!("bridge.{module}"),
                    path: cwd
                        .join(format!("bridge/{module}.py"))
                        .to_str()
                        .unwrap()
                        .into(),
                    artifact: vec![id; 32],
                    digest: Sha256::digest(text).to_vec(),
                    exports,
                });
        }
        let mut edited = req.filesystem.clone();
        visit(
            req,
            &BackendEnvironment::default(),
            |index| {
                if index == 9 {
                    fs::remove_file(&plan_only).unwrap();
                }
            },
            |index, _, row| {
                let diagnostics = row.diagnostics.as_slice();
                match index {
                    0 | 5 | 8 => {
                        assert!(diagnostics.is_empty());
                        assert_eq!(row.modules.len(), 1);
                    }
                    1 | 3 | 6 | 9 => {
                        assert!(
                            matches!(diagnostics, [Diagnostic::Admission(message)]
                            if message.contains(if index == 9 { "source changed during build" }
                                else { "native support source bridge.a" })),
                            "{index}: {}",
                            serde_json::to_string(diagnostics).unwrap()
                        );
                        assert!(row.modules.is_empty());
                        fs::write(&plan_only, a).unwrap();
                    }
                    _ => {
                        assert!(
                            diagnostics.is_empty(),
                            "{}",
                            serde_json::to_string(diagnostics).unwrap()
                        );
                        assert_eq!(row.modules.len(), 2);
                        let support = row.modules.iter().find(|m| m.name == "bridge.b").unwrap();
                        let names: Vec<_> =
                            support.functions.iter().map(|f| f.name.as_str()).collect();
                        assert_eq!(names.len(), 2, "{names:?}");
                        assert!(names.iter().any(|name| name.ends_with(".dep")), "{names:?}");
                        assert!(
                            !names.iter().any(|name| name.ends_with(".other")),
                            "{names:?}"
                        );
                        if matches!(index, 2 | 4) {
                            fs::write(&plan_only, "def public(): return 0\n").unwrap();
                        }
                    }
                }
                Ok(())
            },
        )
        .unwrap();

        // All physical files stay current. Only the other artifact's
        // callable declaration changes. Its last read of B must disappear.
        edited.selectors = vec![edited.selectors.swap_remove(1)];
        let mut session = OwnerSession::default();
        let target = TargetMinor::from_minor(15).unwrap();
        for (op, (text, export, expected)) in [
            (a, Some("public"), Ok(true)),
            (a, None, Ok(false)),
            (a, Some("unknown"), Err("does not bind")),
            (a, Some("public"), Ok(true)),
            (
                "def ):",
                Some("public"),
                Err("native support source bridge.a"),
            ),
            (a, Some("public"), Ok(true)),
        ]
        .into_iter()
        .enumerate()
        {
            if fs::read(&plan_only).unwrap() != text.as_bytes() {
                fs::write(&plan_only, text).unwrap();
            }
            let pin = &mut edited.native_support[1];
            pin.digest = Sha256::digest(text).to_vec();
            pin.exports = export.into_iter().map(str::to_owned).collect();
            let revision = wire::ProgramRevisionRequest {
                operation: op as u64 + 1,
                revision: 1,
                previous: None,
                target_minor: 15,
                target_sys_platform: None,
                filesystem: Some(edited),
                initializers: None,
                callables: None,
                application_entries: None,
            };
            match (session.fragments(&revision, target), expected) {
                (Ok(Admission::Held(plan)), Ok(required)) => {
                    assert_eq!(plan.contains("bridge.b"), required);
                    session.publish_program_output(|| Ok(())).unwrap();
                }
                (Err(error), Err(reason)) => assert!(error.contains(reason), "{error}"),
                _ => panic!("unexpected admission for operation {op}"),
            }
            edited = revision.filesystem.unwrap();
        }
    }

    #[cfg(all(feature = "filesystem-discovery", any(unix, windows)))]
    #[test]
    fn imports_survive_only_consecutive_admitted_imports() {
        let root = tempfile::tempdir().unwrap();
        let cwd = root.path().canonicalize().unwrap();
        std::fs::write(cwd.join("app.py"), "import helper\n").unwrap();
        std::fs::write(cwd.join("helper.py"), "answer = 42\n").unwrap();
        std::fs::write(cwd.join("bad.py"), "def ):\n").unwrap();
        let mut request = files(&cwd, 6, serde_json::json!([]));
        request.filesystem.selectors[2].value = "bad.py".into();
        request.filesystem.selectors[4].value = "helper.py".into();
        visit(
            request,
            &BackendEnvironment::default(),
            |_| {},
            |index, _, program| {
                assert_eq!(
                    program.reused,
                    2 * usize::from(index == 1),
                    "selector {index}"
                );
                assert_eq!(program.timings.lowering_calls, [2, 0, 0, 2, 1, 2][index]);
                if index == 2 {
                    assert!(matches!(
                        program.diagnostics.as_slice(),
                        [Diagnostic::NeedsAssessment(_)]
                    ));
                } else {
                    assert!(program.diagnostics.is_empty());
                }
                Ok(())
            },
        )
        .unwrap();
    }

    #[cfg(all(feature = "filesystem-discovery", any(unix, windows)))]
    #[test]
    fn a_refused_spawn_root_cannot_enable_a_spawning_initializer() {
        use sha2::{Digest, Sha256};
        let root = tempfile::tempdir().unwrap();
        let cwd = root.path().canonicalize().unwrap();
        std::fs::write(cwd.join("app.py"), "import multiprocessing\n").unwrap();
        std::fs::write(cwd.join("multiprocessing.py"), "pass\n").unwrap();
        let bad = cwd.join("bad.py");
        let invalid = "def ):\n";
        std::fs::write(&bad, invalid).unwrap();
        let digest = molt_ir::content_digest::bytes_to_lower_hex(&Sha256::digest(invalid));
        let mut request = files(
            &cwd,
            1,
            serde_json::json!([{
                "path": bad, "raw_digest": digest,
                "diagnostic": {"kind": "syntax", "message": "unmatched ')'", "overrides": []}
            }]),
        );
        request.filesystem.spawn_root = Some("bad".into());
        // The CLI projection and in-process compiler share admission.
        let revision = wire::ProgramRevisionRequest {
            operation: 1,
            revision: 1,
            previous: None,
            target_minor: request.target_minor,
            target_sys_platform: request.target_sys_platform.clone(),
            filesystem: Some(request.filesystem.clone()),
            initializers: None,
            callables: None,
            application_entries: None,
        };
        assert_eq!(
            OwnerSession::default()
                .settle_program(&revision)
                .unwrap_err(),
            "support root without an admitted source"
        );
        visit(
            request, &BackendEnvironment::default(), |_| {},
            |_, _, program| {
                let diagnostics = program.diagnostics.as_slice();
                assert!(matches!(diagnostics, [Diagnostic::Admission(message)] if message == "support root without an admitted source"), "{}", serde_json::to_string(diagnostics).unwrap());
                assert!(program.plan.is_none());
                assert_eq!(program.timings.lowering_calls, 0);
                Ok(())
            },
        ).unwrap();
    }

    #[cfg(all(feature = "filesystem-discovery", any(unix, windows)))]
    #[test]
    fn each_import_keeps_its_own_stage_on_reuse() {
        use CompilerStage::*;
        let root = tempfile::tempdir().unwrap();
        let cwd = root.path().canonicalize().unwrap();
        use sha2::{Digest, Sha256};
        let broken = cwd.join("broken.py");
        let invalid = "def ):\n";
        std::fs::write(&broken, invalid).unwrap();
        let digest = molt_ir::content_digest::bytes_to_lower_hex(&Sha256::digest(invalid));
        // A conditional annotation needs a class-owned activation.
        std::fs::write(cwd.join("helper.py"), "value = 42\n").unwrap();
        std::fs::write(
            cwd.join("app.py"),
            "import helper\nimport broken\nclass C:\n    if helper.value:\n        x: int\n",
        )
        .unwrap();
        let request = files(
            &cwd,
            3,
            serde_json::json!([{
                "path": broken, "raw_digest": digest,
                "diagnostic": {"kind": "syntax", "message": "unmatched ')'", "overrides": []}
            }]),
        );
        let mut visits = 0;
        visit(
            request,
            &BackendEnvironment::default(),
            |index| {
                if index == 2 {
                    std::fs::write(cwd.join("helper.py"), "value = 12345\n").unwrap();
                }
            },
            |index, selector, program| {
                let row = program.row(index, selector, Stage::Frontend);
                visits += 1;
                let mut census = Census::default();
                census.record(&row);
                let diagnostics = serde_json::to_string(row.diagnostics).unwrap();
                if index == 2 {
                    assert!(
                        matches!(row.diagnostics, [Diagnostic::Admission(_)]),
                        "{diagnostics}"
                    );
                    assert_eq!(census.unpublished, 1);
                    assert_eq!(census.stages[&Lower].module_occurrences_examined, 0);
                    assert!(census.modules.is_empty() && census.groups.is_empty());
                    return Ok(());
                }
                assert_eq!(census.unpublished, 0);
                assert_eq!(row.timings.reused_refusals, index);
                assert_eq!(census.modules.len(), 2, "{diagnostics}");
                assert_eq!(
                    (row.reached, row.lowered, row.reused),
                    (3, 1, index),
                    "{diagnostics}"
                );
                assert!(matches!(row.diagnostics, [
                    Diagnostic::Provider { source, .. },
                    Diagnostic::Lowering { .. }
                ] if source == &digest));
                assert_eq!(
                    row.not_examined,
                    Some(BTreeMap::from([
                        (Settle, 1),
                        (Lower, 1),
                        (Lift, 2),
                        (Verify, 2),
                        (ImageBind, 3),
                        (Seal, 3),
                        (Judge, 3)
                    ]))
                );
                Ok(())
            },
        )
        .unwrap();
        assert_eq!(visits, 3);
    }

    #[cfg(all(feature = "filesystem-discovery", any(unix, windows)))]
    #[test]
    fn refused_import_is_shared_until_replacement_and_never_a_body() {
        let root = tempfile::tempdir().unwrap();
        let cwd = root.path().canonicalize().unwrap();
        let helper = cwd.join("helper.py");
        let refused = "class C:\n    if flag:\n        x: int\n";
        std::fs::write(&helper, refused).unwrap();
        std::fs::write(cwd.join("app.py"), "import helper\n").unwrap();
        let mut first = None;
        let mut census = Census::default();
        visit(
            files(&cwd, 5, serde_json::json!([])),
            &BackendEnvironment::default(),
            |_| {},
            |index, selector, program| {
                let row = program.row(index, selector, Stage::Frontend);
                census.record(&row);
                let mut walked = OpFootprint::default();
                for module in &program.modules {
                    for function in &module.functions {
                        for op in function.blocks().flat_map(|block| &block.ops) {
                            walked.observe(op);
                        }
                    }
                }
                assert_eq!(row.footprint, walked);
                assert!(walked.ops > 0);
                assert_eq!(row.reached, 2);
                assert_eq!(row.timings.lowering_calls, [2, 0, 2, 0, 2][index]);
                assert_eq!(row.timings.reused_refusals, usize::from(index == 1));
                assert_eq!(row.reused, [0, 1, 0, 2, 0][index]);
                if matches!(index, 2 | 3) {
                    assert_eq!(row.lowered, 2);
                    assert!(row.diagnostics.is_empty());
                    if index == 3 {
                        std::fs::write(&helper, refused).unwrap();
                    }
                } else {
                    assert_eq!(row.lowered, 1);
                    assert_eq!(row.not_examined.unwrap()[&CompilerStage::Verify], 1);
                    let [Diagnostic::Lowering { module, sites, .. }] = row.diagnostics else {
                        panic!("expected the conditional annotation refusal")
                    };
                    assert_eq!(module, "helper");
                    assert!(!sites.is_empty());
                    let original = first.get_or_insert_with(|| Rc::clone(sites));
                    assert_eq!(Rc::ptr_eq(original, sites), index < 2);
                    assert_eq!(original, sites);
                    if index == 1 {
                        std::fs::write(&helper, "value = 42\n").unwrap();
                    }
                }
                Ok(())
            },
        )
        .unwrap();
        let (_, coverage) = census.summary();
        assert_eq!(census.programs, 5);
        assert_eq!(census.modules.len(), 1);
        assert_eq!(coverage[0].additional_programs, 3);
    }

    #[test]
    fn repeated_sites_and_derived_reads_do_not_buy_root_coverage() {
        use wire::BodyRefusalKind::{Closure, ImportDecision};
        let location = |line| wire::SourceKey {
            line,
            col: 0,
            end_line: line,
            end_col: 1,
            kind: "Name".into(),
        };
        let root = |reason, line| wire::LoweringSite {
            reason,
            site: location(line),
            provenance: wire::RefusalOrigin::Root,
            unopened_nodes: None,
            origin: None,
        };
        let program = |sites: Vec<wire::LoweringSite>| Program {
            diagnostics: vec![Diagnostic::Lowering {
                module: "shared".into(),
                source: "revision".into(),
                sites: Rc::from(sites),
            }],
            ..Program::default()
        };
        let mut census = Census::default();
        let first = program(vec![
            root(Closure, 1),
            root(ImportDecision, 2),
            wire::LoweringSite {
                provenance: wire::RefusalOrigin::Derived,
                origin: Some(location(1)),
                ..root(Closure, 3)
            },
            wire::LoweringSite {
                provenance: wire::RefusalOrigin::NotExamined,
                unopened_nodes: Some(3),
                origin: Some(location(1)),
                ..root(Closure, 4)
            },
        ]);
        let selector = wire::ProgramEntrySelector {
            kind: wire::ProgramEntrySelectorKind::File,
            value: "entry.py".into(),
        };
        census.record(&first.row(0, &selector, Stage::Frontend));
        census.record(&first.row(1, &selector, Stage::Frontend));
        census.record(&program(vec![root(ImportDecision, 2)]).row(2, &selector, Stage::Frontend));
        let (counts, cover) = census.summary();
        assert_eq!(counts.len(), 4);
        let reads = counts
            .iter()
            .find(|row| row.provenance == wire::RefusalOrigin::Derived)
            .unwrap();
        assert_eq!((reads.sites, reads.modules, reads.programs), (1, 1, 2));
        assert_eq!(cover.len(), 1);
        assert_eq!(
            (cover[0].reason, cover[0].additional_programs),
            (ImportDecision, 3)
        );
    }
}
