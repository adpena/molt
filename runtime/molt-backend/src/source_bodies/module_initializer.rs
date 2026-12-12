//! Ordered source effects of a module activation, including its code and
//! namespace publication. Program-level registry bindings are resolved later.

use super::publication::FrameLocations;
use super::{
    BodyRefusal, Emitter, Lowered, NO_FRAME_FAILURE, Operand, SOURCE_FAILURE, SourceOp,
    StatementExit,
};
use molt_discovery::closed_world::program::ProgramSource;
use molt_discovery::{Constant, Node, NodeId, Position, SourceKey, Tree};
use molt_ir::addressed_program::AddressedProgram;
use molt_ir::call_binding::PythonSignature;
use molt_ir::compiled_declaration::{CodeExecutionKind, CompiledDeclaration};
use molt_ir::ir::{BackendIrDocument, CodeTemperature, GlobalSlotRef, SimpleIR};
use molt_ir::runtime_fn_generated::RuntimeFn;
use molt_ir::tir::op_kinds_generated::{
    ExceptionEdgeKind, simpleir_runtime_attribute_requirements,
};
use molt_ir::{ExecutionContextPolicy, FunctionIR, FunctionReturnAbi, OpIR, OpKind};
use serde::Serialize;
use std::collections::{BTreeMap, BTreeSet};
use std::sync::Arc;

mod annotations;
mod class;
mod constants;
mod declaration;
pub(super) use class::NamespaceDeclarations;
pub(super) use constants::ConstantTuples;
use declaration::CallableExecutable;
pub use declaration::{CallableFrameContract, RequestedCallableBody};
mod imports;
mod suspension;
pub(super) use suspension::StatefulFrame;
mod task;
pub(super) use imports::ImportDependency;
pub use imports::{FixedImportRow, ImportHook, ModuleImportPolicy};
use task::TaskLayout;
pub use task::TaskLocal;

#[derive(Clone, Copy)]
pub enum ModuleInvocation<'a> {
    Script,
    Named {
        spec_name: &'a str,
        package_directory: Option<&'a str>,
        entry: NamedEntry,
    },
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub enum NamedEntry {
    Imported,
    Main,
    MainUnlessSpawning,
}

/// Body implementations produced against one already admitted source revision.
pub struct SourceCallableExecutables<'a> {
    pub source: &'a ProgramSource,
    pub fragment: AddressedProgram,
    pub line_tables: BTreeMap<SourceKey, Vec<u8>>,
    pub task_locals: BTreeMap<SourceKey, Vec<TaskLocal>>,
}

/// Declaration state belongs to the activation. Entering a suite, including
/// a handler or loop body, never changes which declarations it can publish.
pub(super) struct NamespaceEmission<'a> {
    pub(super) source: &'a ProgramSource,
    pub(super) input: &'a ModuleInitializerInput<'a>,
    pub(super) frame_locals_exposed: bool,
    pub(super) declarations: &'a mut class::NamespaceDeclarations,
}

/// The direct frame and the code declared by that frame form a single
/// publication. A caller that refuses the frame must not export its children.
pub struct NestedBody {
    positions: Vec<[i64; 4]>,
    ops: Vec<OpIR>,
    functions: Vec<FunctionIR>,
    declarations: ModuleCallableDeclarations,
}

impl NestedBody {
    pub(super) fn finish(
        body: &mut super::CallableBody,
        declarations: class::NamespaceDeclarations,
    ) {
        if declarations.functions.is_empty() && declarations.regions.is_empty() {
            return;
        }
        // Classes have their own location tables. Freeze the actual ownership
        // transfers before computing offsets, just as for an initializer.
        body.captures.clear();
        let (ops, positions) = class::publish_locations(
            std::mem::take(&mut body.ops),
            declarations.regions,
            |_, locations| locations.positions(),
        );
        body.nested = Some(Box::new(Self {
            positions,
            ops,
            functions: declarations.functions,
            declarations: declarations.published,
        }));
    }
}

impl Serialize for NestedBody {
    fn serialize<S: serde::Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        let (entry, tail) = self
            .ops
            .split_first()
            .ok_or_else(|| serde::ser::Error::custom("missing parent entry"))?;
        let mut facts = super::SourceOperationFacts::default();
        for (index, op) in self.ops.iter().enumerate() {
            facts.observe(index, op);
        }
        let slots: Vec<_> = self
            .ops
            .iter()
            .chain(self.functions.iter().flat_map(|function| &function.ops))
            .filter(|op| op.kind == OpKind::CodeSlotSet)
            .filter_map(|op| op.s_value.as_deref())
            .collect();
        let frame = (
            entry.value,
            &self.positions,
            facts.kinds,
            facts.string_operands,
            tail.len(),
            tail,
            &[] as &[OpIR],
            &[] as &[(usize, Option<u32>)],
        );
        // The enclosing record uses array fields. FunctionIR and embedded
        // signatures always use their named wire fields.
        let bytes = rmp_serde::to_vec_named(&(frame, &self.functions, &self.declarations, slots))
            .map_err(serde::ser::Error::custom)?;
        serializer.serialize_bytes(&bytes)
    }
}

pub struct ModuleInitializerInput<'a> {
    pub module: &'a str,
    pub symbol: &'a str,
    pub filename: &'a str,
    pub invocation: ModuleInvocation<'a>,
    /// Exact function and class body symbols reserved for this source revision.
    pub code_symbols: &'a BTreeMap<SourceKey, &'a str>,
    pub imports: ModuleImportPolicy<'a>,
    /// Canonical sorted layout of this module's registry namespace.
    pub global_layout: &'a [String],
    /// The whole program admits a writer of PEP 667 frame locals, or the
    /// namespace premise could not establish its absence.
    pub frame_locals_may_be_written: bool,
}

#[derive(Clone)]
pub struct ModuleInitializer {
    function: FunctionIR,
    declared_functions: Vec<FunctionIR>,
    used_imports: ImportDependencies,
    used_global_slots: BTreeMap<String, Option<u32>>,
    used_frame_locals_writer: Option<bool>,
    requested: BTreeMap<SourceKey, RequestedCallableBody>,
    /// Native providers publish after the initializer has installed its live
    /// frame locals. Retain the exact location and failure continuation.
    pub namespace: String,
    pub publication_index: usize,
    pub failure_label: i64,
    /// Callable shapes issued by class and callable frames of this source.
    pub callable_declarations: ModuleCallableDeclarations,
}

/// Separates one complete initializer from its unfilled physical code slots.
/// The source revision stays pinned until the exact response is consumed.
pub struct ModuleInitializerPlan {
    source: Arc<ProgramSource>,
    initializer: ModuleInitializer,
}

impl ModuleInitializerPlan {
    pub fn module_import_names(&self) -> &BTreeSet<Box<str>> {
        self.source.module_import_names()
    }

    pub fn import_dependencies(&self) -> &ImportDependencies {
        &self.initializer.used_imports
    }

    pub fn requested_bodies(&self) -> impl Iterator<Item = &RequestedCallableBody> {
        self.initializer.requested.values()
    }

    pub fn finish(
        mut self,
        supplied: Option<SourceCallableExecutables<'_>>,
    ) -> Result<ModuleInitializer, ModulePublicationRefusal> {
        let bodies = self.admit_callable_bodies(supplied)?;
        self.initializer.attach_requested(bodies)?;
        Ok(self.initializer)
    }

    /// Complete a pending plan while its batch is still being admitted. The
    /// published plan stays available until all members of the batch validate.
    /// Decode the leased callables before copying the initializer; the bodies
    /// themselves move into the result.
    pub fn finish_retained(
        &self,
        supplied: SourceCallableExecutables<'_>,
    ) -> Result<ModuleInitializer, ModulePublicationRefusal> {
        let bodies = self.admit_callable_bodies(Some(supplied))?;
        let mut initializer = self.initializer.clone();
        initializer.attach_requested(bodies)?;
        Ok(initializer)
    }

    fn admit_callable_bodies(
        &self,
        supplied: Option<SourceCallableExecutables<'_>>,
    ) -> Result<BTreeMap<SourceKey, CallableExecutable>, ModulePublicationRefusal> {
        let mut bodies = BTreeMap::new();
        if let Some(supplied) = supplied {
            let SourceCallableExecutables {
                source,
                fragment,
                mut line_tables,
                mut task_locals,
            } = supplied;
            if !std::ptr::eq(source, self.source.as_ref()) {
                return Err(ModulePublicationRefusal::CallableSourceChanged);
            }
            let requested = self
                .requested_bodies()
                .map(|row| (row.contract.symbol.as_str(), row.source))
                .collect::<BTreeMap<_, _>>();
            for body in fragment
                .into_symbolic_bodies()
                .map_err(ModulePublicationRefusal::FunctionContract)?
            {
                let owner = requested.get(body.name.as_str()).copied().ok_or_else(|| {
                    ModulePublicationRefusal::FunctionContract(format!(
                        "executable body has no requested code slot: {}",
                        body.name,
                    ))
                })?;
                let line_table = line_tables
                    .remove(&owner)
                    .ok_or(ModulePublicationRefusal::CallableBodyChanged(owner))?;
                bodies.insert(
                    owner,
                    CallableExecutable {
                        body,
                        line_table,
                        task_locals: task_locals.remove(&owner),
                    },
                );
            }
            if let Some(&owner) = line_tables
                .keys()
                .next()
                .or_else(|| task_locals.keys().next())
            {
                return Err(ModulePublicationRefusal::CallableBodyChanged(owner));
            }
        }
        Ok(bodies)
    }
}

/// Identity within a source revision. The annotation body and the callable
/// body can share a syntax owner but occupy distinct execution entries.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
enum ModuleCallableEntry {
    Body(NodeId),
    Annotation(NodeId),
}

#[derive(Clone, Default)]
pub struct ModuleCallableDeclarations(BTreeMap<ModuleCallableEntry, ModuleCallableDeclaration>);

impl ModuleCallableDeclarations {
    fn ordered_bindings(&self) -> Vec<(&str, ModuleCallableEntry)> {
        let mut rows: Vec<_> = self
            .0
            .iter()
            .map(|(&entry, row)| (row.symbol.as_str(), entry))
            .collect();
        rows.sort_unstable();
        rows
    }
}

impl Serialize for ModuleCallableDeclarations {
    fn serialize<S: serde::Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        serializer.collect_map(
            self.ordered_bindings()
                .into_iter()
                .map(|(symbol, entry)| (symbol, &self.0[&entry])),
        )
    }
}

#[derive(Clone, Serialize)]
struct ModuleCallableDeclaration {
    #[serde(skip_serializing_if = "Option::is_none")]
    owner: Option<(u32, u32, u32, u32, &'static str)>,
    #[serde(skip)]
    symbol: String,
    signature: PythonSignature,
    #[serde(skip_serializing_if = "Option::is_none")]
    vararg: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    varkw: Option<String>,
    class_cell: bool,
    #[serde(
        serialize_with = "serialize_execution_kind",
        skip_serializing_if = "is_synchronous"
    )]
    execution_kind: CodeExecutionKind,
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    python_body: bool,
}

fn is_synchronous(kind: &CodeExecutionKind) -> bool {
    *kind == CodeExecutionKind::Direct
}

fn serialize_execution_kind<S: serde::Serializer>(
    kind: &CodeExecutionKind,
    serializer: S,
) -> Result<S::Ok, S::Error> {
    serializer.serialize_str(match kind {
        CodeExecutionKind::Direct => "sync",
        CodeExecutionKind::Generator => "gen",
        CodeExecutionKind::Coroutine => "async",
        CodeExecutionKind::AsyncGenerator => "asyncgen",
    })
}

#[derive(Debug, PartialEq, Eq)]
pub enum ModulePublicationRefusal {
    ImportDependencyChanged(SourceKey),
    InvalidGlobalLayout,
    GlobalSlotChanged(String),
    FrameLocalsWriterChanged,
    CallableSourceChanged,
    CallableBodyChanged(SourceKey),
    UnfilledCallableBody(SourceKey),
    FunctionContract(String),
}

impl ModuleInitializer {
    fn attach_requested(
        &mut self,
        mut supplied: BTreeMap<SourceKey, CallableExecutable>,
    ) -> Result<(), ModulePublicationRefusal> {
        let mut ready = BTreeMap::new();
        let module = self.function.module.as_deref().unwrap_or_default();
        let filename = self.function.source_file.as_deref().unwrap_or_default();
        for (owner, request) in std::mem::take(&mut self.requested) {
            let mut executable = supplied
                .remove(&owner)
                .ok_or(ModulePublicationRefusal::UnfilledCallableBody(owner))?;
            request
                .contract
                .bind(&executable, module, filename)
                .map_err(|_| ModulePublicationRefusal::CallableBodyChanged(owner))?;
            let task = executable
                .task_locals
                .take()
                .map(|slots| {
                    let signature = &self.callable_declarations.0[&request.entry].signature;
                    TaskLayout::admit(
                        request.contract.execution,
                        &request.contract.parameters,
                        signature,
                        &request.variables,
                        &request.free,
                        slots,
                        &executable.body.ops,
                    )
                })
                .transpose()
                .map_err(|_| ModulePublicationRefusal::CallableBodyChanged(owner))?;
            ready.insert(request.entry, (owner, executable, task));
        }
        if let Some((&owner, _)) = supplied.first_key_value() {
            return Err(ModulePublicationRefusal::CallableBodyChanged(owner));
        }
        if ready.is_empty() {
            return Ok(());
        }

        // SimpleIR operations still carry their transport symbols. Resolve
        // those operands at attachment, and join the supplied bodies by entry.
        let bindings = self.callable_declarations.ordered_bindings();
        let bind = |symbol: &str| {
            bindings
                .binary_search_by_key(&symbol, |&(name, _)| name)
                .ok()
                .map(|index| bindings[index].1)
        };
        let mut bodies = Vec::with_capacity(ready.len());
        for owner in std::iter::once(&mut self.function).chain(&mut self.declared_functions) {
            let mut locations = BTreeMap::new();
            let mut tasks = BTreeMap::new();
            for op in &owner.ops {
                if op.kind != OpKind::FunctionInitCompiled {
                    continue;
                }
                let Some(entry) = op.s_value.as_deref().and_then(bind) else {
                    continue;
                };
                let Some((source, executable, task)) = ready.remove(&entry) else {
                    continue;
                };
                let Some([_, _, _, _, _, location]) = op.args.as_deref() else {
                    return Err(ModulePublicationRefusal::CallableBodyChanged(source));
                };
                if locations
                    .insert(location.clone(), (source, executable.line_table))
                    .is_some()
                {
                    return Err(ModulePublicationRefusal::CallableBodyChanged(source));
                }
                if let Some(task) = task {
                    tasks.insert(entry, (source, task));
                }
                bodies.push(executable.body);
            }
            if locations.is_empty() {
                continue;
            }
            for op in &mut owner.ops {
                if let Some((source, table)) = op
                    .out
                    .as_deref()
                    .and_then(|operand| locations.remove(operand))
                {
                    if op.kind != OpKind::ConstBytes
                        || op.bytes.as_ref().is_none_or(|bytes| !bytes.is_empty())
                    {
                        return Err(ModulePublicationRefusal::CallableBodyChanged(source));
                    }
                    op.bytes = Some(table);
                }
            }
            if let Some((_, &(source, _))) = locations.first_key_value() {
                return Err(ModulePublicationRefusal::CallableBodyChanged(source));
            }
            if !tasks.is_empty() {
                Self::attach_task_layouts(&mut owner.ops, tasks, bind)?;
            }
        }
        if let Some((_, &(source, _, _))) = ready.first_key_value() {
            return Err(ModulePublicationRefusal::UnfilledCallableBody(source));
        }
        self.declared_functions.extend(bodies);
        Ok(())
    }

    fn attach_task_layouts(
        ops: &mut Vec<OpIR>,
        mut tasks: BTreeMap<ModuleCallableEntry, (SourceKey, TaskLayout)>,
        bind: impl Fn(&str) -> Option<ModuleCallableEntry>,
    ) -> Result<(), ModulePublicationRefusal> {
        let prior = std::mem::take(ops);
        let mut unstamped: BTreeSet<_> = tasks.keys().copied().collect();
        let mut placeholders = BTreeSet::new();
        let mut prior = prior.into_iter().peekable();
        while let Some(mut op) = prior.next() {
            if matches!(op.kind, OpKind::FuncNew | OpKind::FuncNewClosure)
                && let Some(entry) = op.s_value.as_deref().and_then(&bind)
                && let Some((source, task)) = tasks.get(&entry)
            {
                if !unstamped.remove(&entry) {
                    return Err(ModulePublicationRefusal::CallableBodyChanged(*source));
                }
                task.stamp_constructor(&mut op);
            }
            if op.kind == OpKind::StatefulLocalsRegister
                && let Some(entry) = op.s_value.as_deref().and_then(&bind)
                && let Some((source, task)) = tasks.remove(&entry)
            {
                if unstamped.contains(&entry) {
                    return Err(ModulePublicationRefusal::CallableBodyChanged(source));
                }
                let failure = prior
                    .peek()
                    .filter(|check| check.kind == OpKind::CheckException)
                    .and_then(|check| check.value)
                    .ok_or(ModulePublicationRefusal::CallableBodyChanged(source))?;
                placeholders.extend(op.args.iter().flatten().cloned());
                task.emit_registration(op, failure, ops)
                    .map_err(|_| ModulePublicationRefusal::CallableBodyChanged(source))?;
            } else {
                ops.push(op);
            }
        }
        if let Some((_, &(source, _))) = tasks.first_key_value() {
            return Err(ModulePublicationRefusal::CallableBodyChanged(source));
        }
        ops.retain(|op| {
            op.kind != OpKind::ConstNone
                || op
                    .out
                    .as_ref()
                    .is_none_or(|out| !placeholders.contains(out))
        });
        Ok(())
    }

    /// A retained source body may enter the current ordered program only
    /// when the registry decisions and global slots it used still agree.
    pub fn into_fragment(
        self,
        current_imports: ModuleImportPolicy<'_>,
        current_global_layout: &[String],
        current_frame_locals_writer: bool,
    ) -> Result<AddressedProgram, ModulePublicationRefusal> {
        let (document, _) = self.into_document(
            current_imports,
            current_global_layout,
            current_frame_locals_writer,
        )?;
        AddressedProgram::from_compiler_document(document)
            .map_err(ModulePublicationRefusal::FunctionContract)
    }

    /// Transfer owned functions to the consumer after checking the exact
    /// assumptions under which they were emitted.
    pub fn into_document(
        self,
        current_imports: ModuleImportPolicy<'_>,
        current_global_layout: &[String],
        current_frame_locals_writer: bool,
    ) -> Result<(BackendIrDocument, ImportDependencies), ModulePublicationRefusal> {
        if let Some((&source, _)) = self.requested.first_key_value() {
            return Err(ModulePublicationRefusal::UnfilledCallableBody(source));
        }
        self.used_imports.check(current_imports)?;
        if !valid_global_layout(current_global_layout) {
            return Err(ModulePublicationRefusal::InvalidGlobalLayout);
        }
        self.check_global_slots(current_global_layout)?;
        if self
            .used_frame_locals_writer
            .is_some_and(|writer| writer != current_frame_locals_writer)
        {
            return Err(ModulePublicationRefusal::FrameLocalsWriterChanged);
        }
        let mut functions = Vec::with_capacity(self.declared_functions.len() + 1);
        functions.push(self.function);
        functions.extend(self.declared_functions);
        Ok((
            BackendIrDocument {
                ir: SimpleIR {
                    functions,
                    profile: None,
                },
                module_registry: None,
                code_slots: Default::default(),
            },
            self.used_imports,
        ))
    }

    fn check_global_slots(
        &self,
        current_global_layout: &[String],
    ) -> Result<(), ModulePublicationRefusal> {
        for (name, used) in &self.used_global_slots {
            if global_slot_index(current_global_layout, name) != *used {
                return Err(ModulePublicationRefusal::GlobalSlotChanged(name.clone()));
            }
        }
        Ok(())
    }
}

/// Retain exactly the site decisions used to emit this fragment. A row
/// outside the read set can change without invalidating a pending plan.
#[derive(Clone)]
pub struct ImportDependencies(Vec<ImportDependency>);

impl ImportDependencies {
    pub fn check(
        &self,
        current_imports: ModuleImportPolicy<'_>,
    ) -> Result<(), ModulePublicationRefusal> {
        for obligation in &self.0 {
            if !obligation.holds_under(current_imports) {
                return Err(ModulePublicationRefusal::ImportDependencyChanged(
                    obligation.site,
                ));
            }
        }
        Ok(())
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ModuleInitializerRefusal {
    pub source: SourceKey,
    pub reason: BodyRefusal,
}

pub fn lower_module_initializer(
    source: &ProgramSource,
    input: ModuleInitializerInput<'_>,
) -> Result<ModuleInitializer, ModuleInitializerRefusal> {
    lower_initializer(source, input, false)
}

pub fn plan_module_initializer(
    source: Arc<ProgramSource>,
    input: ModuleInitializerInput<'_>,
) -> Result<ModuleInitializerPlan, ModuleInitializerRefusal> {
    let initializer = lower_initializer(&source, input, true)?;
    Ok(ModuleInitializerPlan {
        source,
        initializer,
    })
}

fn lower_initializer(
    source: &ProgramSource,
    input: ModuleInitializerInput<'_>,
    request_callable_bodies: bool,
) -> Result<ModuleInitializer, ModuleInitializerRefusal> {
    let tree = source.tree();
    let refused = |id, reason| ModuleInitializerRefusal {
        source: tree.source_key(id),
        reason,
    };
    if input.module.is_empty() || input.symbol.is_empty() || input.filename.is_empty() {
        return Err(refused(Tree::ROOT, BodyRefusal::DeclarationLayout));
    }
    let mut reserved_symbols = BTreeSet::from([input.symbol]);
    if input
        .code_symbols
        .values()
        .any(|&symbol| symbol.is_empty() || !reserved_symbols.insert(symbol))
    {
        return Err(refused(Tree::ROOT, BodyRefusal::DeclarationLayout));
    }
    if !valid_global_layout(input.global_layout) {
        return Err(refused(Tree::ROOT, BodyRefusal::DeclarationLayout));
    }
    let Node::Module { body } = tree.node(Tree::ROOT) else {
        return Err(refused(Tree::ROOT, BodyRefusal::Statement));
    };
    let layout = source
        .code_name_layout(Tree::ROOT)
        .ok_or_else(|| refused(Tree::ROOT, BodyRefusal::DeclarationLayout))?;
    if !layout.variables.is_empty() {
        return Err(refused(Tree::ROOT, BodyRefusal::DeclarationLayout));
    }
    // A module code object starts at line one. Individual source operations
    // keep their own locations, including after leading comments or blanks.
    let first_line = 1;
    let entry = match input.invocation {
        ModuleInvocation::Script => NamedEntry::Main,
        ModuleInvocation::Named { entry, .. } => entry,
    };
    let is_main = entry != NamedEntry::Imported;
    let frame_locals_writer =
        (source.target().minor() >= 13).then_some(input.frame_locals_may_be_written);

    let mut emit = Emitter::new(source, Default::default(), input.imports);
    emit.module_layout = Some((input.module, input.global_layout));
    emit.reserved_code_symbols = Some(&reserved_symbols);
    emit.exception_label = NO_FRAME_FAILURE;
    let module_name = emit.string(input.module);
    let module = emit.emit_value(OpKind::ModuleNew, [module_name.clone()], None);
    emit.emit_effect(OpKind::ModuleCacheSet, [module_name, module.clone()], None);
    if is_main && input.module != "__main__" {
        if entry == NamedEntry::MainUnlessSpawning {
            let spawning = emit.runtime_call(RuntimeFn::StartupMpSpawnEnabled, [], None);
            let ordinary_entry = emit.emit_value(OpKind::Not, [spawning], None);
            let mut gate = OpIR::new(OpKind::If);
            gate.args = Some(vec![ordinary_entry]);
            gate.type_hint = Some("bool".into());
            emit.push(gate, None);
        }
        let main = emit.string("__main__");
        emit.emit_effect(OpKind::ModuleCacheSet, [main.clone(), module.clone()], None);
        emit.store_module_attribute(&module, "__name__", main, None);
        if entry == NamedEntry::MainUnlessSpawning {
            emit.push(OpIR::new(OpKind::EndIf), None);
        }
    }
    let dict_name = emit.string("__dict__");
    let globals = emit.emit_value(OpKind::ModuleGetAttr, [module.clone(), dict_name], None);
    let declaration = CompiledDeclaration {
        first_line: first_line as u32,
        posonly: 0,
        positional: 0,
        keyword_only: 0,
        execution: CodeExecutionKind::Direct,
        vararg: false,
        varkw: false,
        future_annotations: source.future_annotations(),
        module_scope: true,
        method: false,
        has_docstring: false,
        name: "<module>",
        qualname: "<module>",
        filename: input.filename,
        doc: None,
        varnames: &[],
        code_names: &layout.names,
        freevars: &[],
        cellvars: if layout.shared_annotation_state {
            &["__conditional_annotations__"]
        } else {
            &[]
        },
    }
    .encode()
    .map_err(|_| refused(Tree::ROOT, BodyRefusal::DeclarationLayout))?;
    let (code, location_index) = emit.namespace_code(input.symbol, declaration, None);
    let mut bind = OpIR::new(OpKind::CodeSlotSet);
    bind.args = Some(vec![code, globals.clone()]);
    bind.s_value = Some(input.symbol.to_owned());
    emit.effect(bind, None);
    emit.check(NO_FRAME_FAILURE);

    let mut enter = OpIR::new(OpKind::TraceEnterSlot);
    enter.s_value = Some(input.symbol.to_owned());
    emit.exception_label = SOURCE_FAILURE;
    emit.push(enter, None);
    emit.check(SOURCE_FAILURE);
    emit.module_metadata(&input, &module);

    let publication_index = emit.ops.len();
    emit.emit_effect(OpKind::FrameLocalsSet, [globals.clone()], None);
    if source.future_annotations() {
        if layout.shared_annotation_state {
            let state = emit.emit_value(OpKind::SetNew, [], None);
            emit.store_module_attribute(&module, "__conditional_annotations__", state, None);
        }
        if layout.setup_annotations {
            emit.setup_string_annotations(globals, None);
        }
    }
    let (doc, statements) = body
        .split_first()
        .and_then(|(&first, rest)| tree.statement_docstring(first).map(|doc| (doc, rest)))
        .unwrap_or((&Constant::None, body.as_slice()));
    let doc = emit.literal(doc, None);
    emit.store_module_attribute(&module, "__doc__", doc.name, None);
    emit.module = Some(module.clone());
    let mut declarations = class::NamespaceDeclarations {
        request_callable_bodies,
        ..Default::default()
    };
    emit.namespace = Some(NamespaceEmission {
        source,
        input: &input,
        frame_locals_exposed: frame_locals_writer.unwrap_or(false),
        declarations: &mut declarations,
    });
    for &statement in statements {
        emit.statement(statement)
            .map_err(|reason| refused(statement, reason))?;
    }

    emit.check(SOURCE_FAILURE);
    emit.current_line = None;
    let complete = emit.literal(&Constant::True, None);
    emit.store_module_attribute(&module, "__molt_module_complete__", complete.name, None);
    emit.push(OpIR::new(OpKind::TraceExit), None);
    emit.push(OpIR::new(OpKind::RetVoid), None);
    emit.module_failure(&input, SOURCE_FAILURE, true, is_main);
    emit.module_failure(&input, NO_FRAME_FAILURE, false, is_main);

    let Emitter {
        ops,
        used_module_imports,
        used_global_slots,
        ..
    } = emit;
    let class::NamespaceDeclarations {
        functions: declared_functions,
        regions: class_regions,
        requested,
        published: callable_declarations,
        ..
    } = declarations;
    if callable_declarations
        .ordered_bindings()
        .windows(2)
        .any(|pair| pair[0].0 == pair[1].0)
    {
        return Err(refused(Tree::ROOT, BodyRefusal::DeclarationLayout));
    }
    let (ops, _) = class::publish_locations(ops, class_regions, |rows, locations| {
        rows[location_index].op.bytes = Some(locations.code_table(first_line));
    });
    let used_frame_locals_writer =
        frame_locals_writer.filter(|_| !declared_functions.is_empty() || !requested.is_empty());
    Ok(ModuleInitializer {
        function: FunctionIR {
            name: input.symbol.to_owned(),
            module: Some(input.module.to_owned()),
            source_file: Some(input.filename.to_owned()),
            return_abi: FunctionReturnAbi::Void,
            execution_context: ExecutionContextPolicy::Local,
            code_temperature: CodeTemperature::Cold,
            ops,
            ..FunctionIR::default()
        },
        declared_functions,
        used_imports: ImportDependencies(used_module_imports),
        used_global_slots,
        used_frame_locals_writer,
        requested,
        namespace: module,
        publication_index,
        failure_label: SOURCE_FAILURE,
        callable_declarations,
    })
}

fn is_dunder_name(name: &str) -> bool {
    name.len() > 4 && name.starts_with("__") && name.ends_with("__")
}

fn valid_global_layout(layout: &[String]) -> bool {
    u32::try_from(layout.len()).is_ok()
        && layout.windows(2).all(|pair| pair[0] < pair[1])
        && layout
            .iter()
            .all(|name| !name.is_empty() && !is_dunder_name(name))
}

fn global_slot_index(layout: &[String], name: &str) -> Option<u32> {
    layout
        .binary_search_by(|entry| entry.as_str().cmp(name))
        .ok()
        .and_then(|index| u32::try_from(index).ok())
}

fn located_operations(source: Vec<SourceOp>, locations: &mut FrameLocations) -> Vec<OpIR> {
    let mut ops = Vec::with_capacity(source.len());
    for row in source {
        if let Some(marker) = locations.marker(&row) {
            ops.push(marker);
        }
        ops.push(row.op);
    }
    ops
}

impl<'t> Emitter<'t> {
    pub(super) fn emit_declaration(&mut self, id: NodeId) -> Lowered<StatementExit> {
        let context = self
            .namespace
            .as_ref()
            .ok_or(BodyRefusal::DeclarationLayout)?;
        if matches!(self.tree.node(id), Node::ClassDef { .. }) {
            self.emit_class_definition(context.source, context.input, id)?;
        } else {
            let context = self
                .namespace
                .take()
                .ok_or(BodyRefusal::DeclarationLayout)?;
            self.statement_line(id)?;
            let functions = self.emit_function_definition(
                context.source,
                context.input,
                id,
                context.frame_locals_exposed,
                context.declarations,
            )?;
            context
                .declarations
                .functions
                .extend(functions.into_iter().flatten());
            self.namespace = Some(context);
        }
        Ok(StatementExit::Normal)
    }

    fn namespace_code(
        &mut self,
        symbol: &str,
        declaration: Vec<u8>,
        pos: Option<Position>,
    ) -> (String, usize) {
        let declaration = self.bytes(declaration);
        let table_index = self.ops.len();
        let table = self.value(OpIR::new(OpKind::ConstBytes), None).name;
        let mut op = OpIR::new(OpKind::NamespaceCodeCompiled);
        op.args = Some(vec![declaration, table]);
        op.s_value = Some(symbol.to_owned());
        (self.value(op, pos).name, table_index)
    }

    pub(super) fn store_module_attribute(
        &mut self,
        module: &str,
        name: &str,
        value: String,
        pos: Option<Position>,
    ) {
        let key = self.string(name);
        let mut op = OpIR::new(OpKind::ModuleSetAttr);
        op.args = Some(vec![module.to_owned(), key, value]);
        if let Some(slot) = self.global_slot(name) {
            op.cold_mut().global_slot = Some(slot);
        }
        self.effect(op, pos);
    }

    pub(super) fn load_module_global(
        &mut self,
        module: String,
        name: &str,
        pos: Option<Position>,
    ) -> Lowered<Operand> {
        let key = self.string(name);
        let mut op = OpIR::new(OpKind::ModuleGetGlobal);
        op.runtime_requirement_bits = simpleir_runtime_attribute_requirements(name).bits();
        op.args = Some(vec![module, key]);
        if let Some(slot) = self.global_slot(name) {
            op.cold_mut().global_slot = Some(slot);
        }
        Ok(self.value(op, pos))
    }

    fn global_slot(&mut self, name: &str) -> Option<GlobalSlotRef> {
        let (module, layout) = self.module_layout?;
        if is_dunder_name(name) {
            return None;
        }
        let index = if let Some(&index) = self.used_global_slots.get(name) {
            index
        } else {
            let index = global_slot_index(layout, name);
            self.used_global_slots.insert(name.to_owned(), index);
            index
        }?;
        Some(GlobalSlotRef {
            module: module.to_owned(),
            index,
            cell: false,
            init_once: false,
        })
    }

    pub(super) fn dynamic_source_call(
        &mut self,
        func: NodeId,
        args: &[NodeId],
        keywords: &[NodeId],
        pos: Option<Position>,
    ) -> Lowered<Operand> {
        let mut values = Vec::with_capacity(1 + args.len() + keywords.len());
        values.push(self.captured_expression(func)?.name);
        for &arg in args {
            values.push(self.captured_expression(arg)?.name);
        }
        let names = self.keyword_operands(keywords, &mut values)?;
        let mut call = OpIR::new(if names.is_some() {
            OpKind::CallKeywords
        } else {
            OpKind::CallFunc
        });
        // The source instruction consumes the callable and each stack
        // operand on success and failure. A synthesized helper can borrow.
        let cold = call.cold_mut();
        cold.keyword_names = names;
        cold.argument_custody = Some(vec![molt_ir::ParameterCustody::Transferred; values.len()]);
        call.args = Some(values);
        Ok(self.value(call, pos))
    }

    fn module_metadata(&mut self, input: &ModuleInitializerInput<'_>, module: &str) {
        let file = self.string(input.filename);
        self.store_module_attribute(module, "__file__", file.clone(), None);
        match input.invocation {
            ModuleInvocation::Script => {
                let none = self.value(OpIR::new(OpKind::ConstNone), None).name;
                self.store_module_attribute(module, "__package__", none.clone(), None);
                self.store_module_attribute(module, "__spec__", none, None);
            }
            ModuleInvocation::Named {
                spec_name,
                package_directory,
                ..
            } => {
                let is_package = package_directory.is_some();
                let package = if is_package {
                    spec_name
                } else {
                    spec_name.rsplit_once('.').map_or("", |(parent, _)| parent)
                };
                let package = self.string(package);
                self.store_module_attribute(module, "__package__", package, None);
                let path = package_directory.map(|directory| {
                    let directory = self.string(directory);
                    let path = self.emit_value(OpKind::ListNew, [directory], None);
                    self.store_module_attribute(module, "__path__", path.clone(), None);
                    path
                });
                let name = self.string(spec_name);
                let loader = self.runtime_call(RuntimeFn::ImportlibCompiledLoader, [], None);
                let class = self.runtime_call(RuntimeFn::ImportlibModuleSpecType, [], None);
                let mut flag = OpIR::new(OpKind::ConstBool);
                flag.value = Some(i64::from(is_package));
                let flag = self.value(flag, None).name;
                let spec =
                    self.emit_value(OpKind::CallFunc, [class, name, loader, file, flag], None);
                let yes = self.literal(&Constant::True, None);
                self.set_attribute(&spec, "has_location", yes.name);
                if let Some(path) = path {
                    self.set_attribute(&spec, "submodule_search_locations", path);
                }
                self.runtime_call(
                    RuntimeFn::ModuleInitializationSpec,
                    [module.to_owned(), spec],
                    None,
                );
            }
        }
    }

    fn set_attribute(&mut self, operand: &str, name: &str, value: String) {
        let mut op = OpIR::new(OpKind::SetAttrGenericObj);
        op.s_value = Some(name.to_owned());
        op.args = Some(vec![operand.to_owned(), value]);
        self.effect(op, None);
    }

    fn module_failure(
        &mut self,
        input: &ModuleInitializerInput<'_>,
        label: i64,
        entered: bool,
        is_main: bool,
    ) {
        let mut landing = OpIR::new(OpKind::Label);
        landing.value = Some(label);
        landing.cold_mut().exception_source = Some(ExceptionEdgeKind::Unwind);
        self.push(landing, None);
        if !is_main {
            let name = self.temp();
            let mut constant = OpIR::new(OpKind::ConstStr);
            constant.s_value = Some(input.module.to_owned());
            constant.out = Some(name.clone());
            constant.cold_mut().exception_source = Some(ExceptionEdgeKind::Unwind);
            self.push(constant, None);
            let mut remove = OpIR::new(OpKind::ModuleCacheDel);
            remove.args = Some(vec![name]);
            remove.cold_mut().exception_source = Some(ExceptionEdgeKind::Unwind);
            self.push(remove, None);
        }
        if entered {
            self.push(OpIR::new(OpKind::TraceExit), None);
        }
        let mut ret = OpIR::new(OpKind::RetVoid);
        ret.unwind = true;
        self.push(ret, None);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use molt_discovery::TargetMinor;
    use molt_ir::addressed_program::AddressedProgram;
    use molt_ir::code_slots::CodeSlotBindings;
    use molt_ir::ir::{BackendIrDocument, SimpleIR};

    static NO_FIXED_ROWS: BTreeMap<&str, FixedImportRow> = BTreeMap::new();
    const OPEN_IMPORTS: ModuleImportPolicy<'static> = ModuleImportPolicy {
        fixed_rows: &NO_FIXED_ROWS,
        hook: ImportHook::Canonical,
    };

    fn script(text: &str) -> Result<ModuleInitializer, ModuleInitializerRefusal> {
        let source = ProgramSource::parse(text, TargetMinor::from_minor(15).unwrap()).unwrap();
        lower_module_initializer(
            &source,
            ModuleInitializerInput {
                module: "__main__",
                symbol: "module_init",
                filename: "application.py",
                invocation: ModuleInvocation::Script,
                code_symbols: &BTreeMap::new(),
                imports: ModuleImportPolicy {
                    hook: ImportHook::ObserveFrame,
                    ..OPEN_IMPORTS
                },
                global_layout: &[],
                frame_locals_may_be_written: true,
            },
        )
    }

    #[test]
    fn coroutine_method_issues_unsplit_resume_and_owns_its_publication() {
        let source = Arc::new(
            ProgramSource::parse(
                concat!(
                    "class Owner:\n",
                    "    weight = 7\n",
                    "    @classmethod\n",
                    "    async def read(cls, pending, /):\n",
                    "        return (await pending) + __class__.weight\n",
                ),
                TargetMinor::Py315,
            )
            .unwrap(),
        );
        let tree = source.tree();
        let Node::Module { body } = tree.node(Tree::ROOT) else {
            unreachable!()
        };
        let class = source.class_statement(body[0]).unwrap();
        let method = tree.source_key(class.statements[1]);
        let poll = "py.provider.Owner_read_poll";
        let symbols = BTreeMap::from([
            (class.source, "py.provider.Owner__class_body"),
            (method, "py.provider.Owner_read"),
        ]);
        let imports = ModuleImportPolicy {
            hook: ImportHook::ObserveFrame,
            ..OPEN_IMPORTS
        };
        let input = ModuleInitializerInput {
            module: "provider",
            symbol: "pyinit.provider",
            filename: "provider.py",
            invocation: ModuleInvocation::Script,
            code_symbols: &symbols,
            imports,
            global_layout: &[],
            frame_locals_may_be_written: true,
        };
        let plan = plan_module_initializer(source.clone(), input).unwrap();
        assert_eq!(plan.requested_bodies().count(), 0);
        let initializer = plan.finish(None).unwrap();
        assert!(
            !initializer.callable_declarations.0[&ModuleCallableEntry::Body(class.statements[1])]
                .python_body
        );
        let executable = initializer
            .declared_functions
            .iter()
            .find(|body| body.name == poll)
            .unwrap();
        let dispatch = executable
            .ops
            .iter()
            .find(|op| op.kind == OpKind::StateSwitch)
            .unwrap();
        assert_eq!(dispatch.value, Some(32));
        assert!(dispatch.cold().state_targets.is_none());
        let await_index = executable
            .ops
            .iter()
            .position(|op| op.kind == OpKind::StateTransition)
            .unwrap();
        let await_site = &executable.ops[await_index];
        assert_eq!(await_site.cold().await_slot, Some(24));
        assert_eq!(await_site.source_line, Some(5));
        let edges: Vec<_> = executable.ops[await_index + 1..]
            .iter()
            .filter(|op| op.kind != OpKind::FrameSetLocation)
            .take(3)
            .map(|op| (op.kind, op.exception_edge))
            .collect();
        assert_eq!(
            edges,
            [
                (OpKind::CheckException, Some(ExceptionEdgeKind::Origin)),
                (OpKind::DecRef, None),
                (OpKind::CheckException, Some(ExceptionEdgeKind::Origin)),
            ]
        );
        let mut wrong_layout = executable.clone();
        let transition = wrong_layout
            .ops
            .iter_mut()
            .find(|op| op.kind == OpKind::StateTransition)
            .unwrap();
        transition.cold_mut().await_slot = Some(32);
        let error = molt_ir::ir::validate_function_transport_contract(&wrong_layout).unwrap_err();
        assert!(
            error.contains("outside the frontend frame layout"),
            "{error}"
        );
        assert!(
            initializer
                .function
                .ops
                .iter()
                .any(|op| op.s_value.as_deref() == Some(poll)
                    && op.cold().task_kind.as_deref() == Some("coroutine"))
        );
        use molt_passes::tir::lower_from_simple::lower_to_tir;
        let lifted = lower_to_tir(&Default::default(), executable);
        let frame = lifted.stateful_frame_layout.unwrap();
        assert_eq!(frame.spill_base, 32);
        assert!(frame.frame_size >= 32);
        molt_ir::tir::verify::verify_function(&lifted)
            .expect("the shared frame split admits the source poll");
        assert!(initializer.into_fragment(imports, &[], true).is_ok());
    }

    #[test]
    fn stateful_callable_families_publish_owned_polls_and_keep_live_local_homes() {
        use molt_codegen_abi::{GEN_SEND_OFFSET, GEN_THROW_OFFSET};
        use molt_passes::tir::lower_from_simple::lower_to_tir;

        let source = Arc::new(
            ProgramSource::parse(
                concat!(
                    "async def read(pending, /):\n",
                    "    value = await pending\n",
                    "    return value\n",
                    "class Owner:\n",
                    "    def walk(self, values, /, *, bonus=2):\n",
                    "        for value in values:\n",
                    "            result = yield value + bonus\n",
                    "        return result\n",
                    "    async def stream(self, pending, /):\n",
                    "        try:\n",
                    "            yield await pending\n",
                    "        finally:\n",
                    "            self.done = True\n",
                ),
                TargetMinor::Py315,
            )
            .unwrap(),
        );
        assert_eq!(
            source.initializer_shape(),
            molt_discovery::module_names::InitializerShape::Ordered
        );
        let tree = source.tree();
        let Node::Module { body } = tree.node(Tree::ROOT) else {
            unreachable!()
        };
        let owner = source.class_statement(body[1]).unwrap();
        let symbols = BTreeMap::from([
            (tree.source_key(body[0]), "py.provider.read"),
            (owner.source, "py.provider.Owner__class_body"),
            (
                tree.source_key(owner.statements[0]),
                "py.provider.Owner_walk",
            ),
            (
                tree.source_key(owner.statements[1]),
                "py.provider.Owner_stream",
            ),
        ]);
        let imports = ModuleImportPolicy {
            hook: ImportHook::ObserveFrame,
            ..OPEN_IMPORTS
        };
        let input = ModuleInitializerInput {
            module: "provider",
            symbol: "pyinit.provider",
            filename: "provider.py",
            invocation: ModuleInvocation::Script,
            code_symbols: &symbols,
            imports,
            global_layout: &[],
            frame_locals_may_be_written: true,
        };
        let declarations = [body[0], owner.statements[0], owner.statements[1]];
        let direct = lower_module_initializer(&source, ModuleInitializerInput { ..input })
            .expect("Rust-owned polls do not require a callable supplier");
        let plan = plan_module_initializer(source, input).unwrap();
        assert_eq!(plan.requested_bodies().count(), 0);
        let initializer = plan.finish(None).unwrap();
        for (syntax, suffix, awaits, yields, frame_base) in [
            (declarations[0], "read_poll", true, false, 24),
            (declarations[1], "Owner_walk_poll", false, true, 88),
            (declarations[2], "Owner_stream_poll", true, true, 72),
        ] {
            let symbol = format!("py.provider.{suffix}");
            assert!(
                !initializer.callable_declarations.0[&ModuleCallableEntry::Body(syntax)]
                    .python_body
            );
            let executable = initializer
                .declared_functions
                .iter()
                .find(|body| body.name == symbol)
                .unwrap();
            let directly_lowered = direct
                .declared_functions
                .iter()
                .find(|body| body.name == symbol)
                .unwrap();
            assert_eq!(
                rmp_serde::to_vec_named(executable).unwrap(),
                rmp_serde::to_vec_named(directly_lowered).unwrap()
            );
            let ops = &executable.ops;
            let dispatch = ops
                .iter()
                .find(|op| op.kind == OpKind::StateSwitch)
                .unwrap();
            assert_eq!(dispatch.value, Some(frame_base));
            assert!(dispatch.cold().state_targets.is_none());
            assert_eq!(
                ops.iter().any(|op| op.kind == OpKind::StateTransition),
                awaits
            );
            assert_eq!(ops.iter().any(|op| op.kind == OpKind::StateYield), yields);
            if yields {
                let suspension = ops
                    .iter()
                    .position(|op| op.kind == OpKind::StateYield)
                    .unwrap();
                let resumed_loads: Vec<_> = ops[suspension + 1..]
                    .iter()
                    .filter(|op| op.kind == OpKind::ClosureLoad)
                    .take(2)
                    .filter_map(|op| op.value)
                    .collect();
                assert_eq!(
                    resumed_loads,
                    [GEN_THROW_OFFSET as i64, GEN_SEND_OFFSET as i64]
                );
                assert!(ops.iter().any(|op| op.kind == OpKind::StateSet
                    && op.value == Some(molt_codegen_abi::GENERATOR_RESUME_RETURNED)));
            }
            if suffix == "Owner_stream_poll" {
                let suspension = ops
                    .iter()
                    .position(|op| op.kind == OpKind::StateYield)
                    .unwrap();
                let resume = ops[suspension + 1..]
                    .iter()
                    .position(|op| op.kind == OpKind::StateLabel)
                    .unwrap()
                    + suspension
                    + 1;
                let handler = ops[resume + 1..]
                    .iter()
                    .find(|op| op.kind == OpKind::TryStart)
                    .unwrap();
                assert_eq!(handler.cold().lazy_handler_level, Some(true));
                assert!(
                    ops.iter()
                        .any(|op| op.kind == OpKind::CheckException && op.value == handler.value)
                );
                assert_eq!(
                    ops.iter()
                        .filter(|op| op.kind == OpKind::SetAttrGenericObj
                            && op.s_value.as_deref() == Some("done"))
                        .count(),
                    2,
                    "normal and exceptional cleanup each own one copy"
                );
            }
            let lifted = lower_to_tir(&Default::default(), executable);
            let frame = lifted.stateful_frame_layout.unwrap();
            assert_eq!(frame.spill_base, frame_base);
            assert!(frame.frame_size >= frame_base);
            molt_ir::tir::verify::verify_function(&lifted).unwrap();
        }
        assert!(initializer.into_fragment(imports, &[], true).is_ok());
    }

    #[test]
    fn unsupported_suspension_paths_keep_the_issued_callable_supplier() {
        let source = Arc::new(
            ProgramSource::parse(
                concat!(
                    "class Owner:\n",
                    "    async def suspend_cleanup(self, pending):\n",
                    "        try:\n",
                    "            yield 1\n",
                    "        finally:\n",
                    "            await pending\n",
                    "    def delegate(self, source):\n",
                    "        yield from source\n",
                    "    async def return_in_try(self, pending, cleanup):\n",
                    "        try:\n",
                    "            return await pending\n",
                    "        finally:\n",
                    "            cleanup()\n",
                ),
                TargetMinor::Py315,
            )
            .unwrap(),
        );
        let tree = source.tree();
        let Node::Module { body } = tree.node(Tree::ROOT) else {
            unreachable!()
        };
        let class = source.class_statement(body[0]).unwrap();
        let symbols = BTreeMap::from([
            (class.source, "py.provider.Owner__class_body"),
            (
                tree.source_key(class.statements[0]),
                "py.provider.Owner_suspend_cleanup",
            ),
            (
                tree.source_key(class.statements[1]),
                "py.provider.Owner_delegate",
            ),
            (
                tree.source_key(class.statements[2]),
                "py.provider.Owner_return_in_try",
            ),
        ]);
        let input = ModuleInitializerInput {
            module: "provider",
            symbol: "pyinit.provider",
            filename: "provider.py",
            invocation: ModuleInvocation::Script,
            code_symbols: &symbols,
            imports: ModuleImportPolicy {
                hook: ImportHook::ObserveFrame,
                ..OPEN_IMPORTS
            },
            global_layout: &[],
            frame_locals_may_be_written: true,
        };
        let plan = plan_module_initializer(source, input).unwrap();
        let refusals: BTreeMap<_, _> = plan
            .requested_bodies()
            .map(|row| (row.contract.symbol.as_str(), row.refusal))
            .collect();
        assert_eq!(
            refusals,
            BTreeMap::from([
                (
                    "py.provider.Owner_delegate_poll",
                    BodyRefusal::StatefulDelegation
                ),
                (
                    "py.provider.Owner_return_in_try_poll",
                    BodyRefusal::StatefulProtectedControl
                ),
                (
                    "py.provider.Owner_suspend_cleanup_poll",
                    BodyRefusal::StatefulCleanupSuspension
                ),
            ])
        );
    }

    #[test]
    fn duplicate_live_fromlists_require_a_code_constant_pool() {
        let result = script("from first import member\nfrom second import member\n");
        assert_eq!(result.err().unwrap().reason, BodyRefusal::ImportDecision);
        assert!(script("from first import member\nfrom second import another\n").is_ok());
    }

    #[test]
    fn initializer_publishes_frame_then_ordered_imports_and_live_reads() {
        let init = script(concat!(
            "\n\n",
            "import os, sys, json, re, collections\n",
            "print(len(os.sep), sys.maxsize > 0, json.dumps([1]), ",
            "re.sub('a', 'b', 'a'), collections.Counter('ab')['a'])\n",
        ))
        .unwrap();
        let ModuleInitializer {
            function,
            publication_index,
            failure_label,
            ..
        } = init;
        let rows = &function.ops;
        assert_eq!(rows[publication_index].kind, OpKind::FrameLocalsSet);
        let code = rows
            .iter()
            .find(|op| op.kind == OpKind::NamespaceCodeCompiled)
            .unwrap();
        let declaration = &code.args.as_ref().unwrap()[0];
        assert!(rows.iter().any(|op| {
            op.kind == OpKind::ConstBytes
                && op.out.as_ref() == Some(declaration)
                && op
                    .bytes
                    .as_ref()
                    .is_some_and(|data| data.starts_with(&1_u32.to_le_bytes()))
        }));
        let strings: BTreeMap<_, _> = rows
            .iter()
            .filter(|op| op.kind == OpKind::ConstStr)
            .map(|op| (op.out.as_deref().unwrap(), op.s_value.as_deref().unwrap()))
            .collect();
        let imports: Vec<_> = rows
            .iter()
            .enumerate()
            .filter(|(_, op)| {
                op.kind == OpKind::Call
                    && op.s_value.as_deref() == Some(RuntimeFn::ImportlibImportStatement.symbol())
            })
            .map(|(index, op)| (index, strings[op.args.as_ref().unwrap()[0].as_str()]))
            .collect();
        assert_eq!(
            imports.iter().map(|&(_, name)| name).collect::<Vec<_>>(),
            ["os", "sys", "json", "re", "collections"]
        );
        assert!(imports[0].0 > publication_index);
        assert_eq!(rows[imports[0].0].source_line, Some(3));
        let fromlist = &rows[imports[0].0].args.as_ref().unwrap()[3];
        assert!(
            rows.iter()
                .any(|op| op.kind == OpKind::ConstNone && op.out.as_ref() == Some(fromlist))
        );
        let read = rows
            .iter()
            .position(|op| op.kind == OpKind::ModuleGetGlobal)
            .unwrap();
        assert!(read > imports[4].0);
        assert!(
            rows[read..]
                .iter()
                .any(|op| op.kind == OpKind::FrameSetLocation)
        );
        assert_eq!(rows[imports[0].0 + 1].value, Some(failure_label));
        let method = rows
            .iter()
            .position(|op| op.kind == OpKind::LoadMethod && op.s_value.as_deref() == Some("dumps"))
            .unwrap();
        let argument = rows
            .iter()
            .position(|op| op.kind == OpKind::ListNew)
            .unwrap();
        let call = rows
            .iter()
            .position(|op| op.kind == OpKind::CallLoadedMethod)
            .unwrap();
        assert!(method < argument && argument < call);

        let document = BackendIrDocument {
            ir: SimpleIR {
                functions: vec![function],
                profile: None,
            },
            code_slots: CodeSlotBindings::try_from(BTreeMap::from([("module_init".into(), 0)]))
                .unwrap(),
            module_registry: None,
        };
        let program = AddressedProgram::from_compiler_document(document).unwrap();
        assert!(program.into_complete_document().is_ok());
    }

    #[test]
    fn module_initializer_refuses_debug_binding_on_all_supported_targets() {
        for target in TargetMinor::ALL {
            let source = ProgramSource::parse("\n__debug__ = 1\n", target);
            if target.minor() >= 14 {
                assert!(source.is_err());
                continue;
            }
            let source = source.unwrap();
            let error = lower_module_initializer(
                &source,
                ModuleInitializerInput {
                    module: "__main__",
                    symbol: "module_init",
                    filename: "application.py",
                    invocation: ModuleInvocation::Script,
                    code_symbols: &BTreeMap::new(),
                    imports: OPEN_IMPORTS,
                    global_layout: &[],
                    frame_locals_may_be_written: false,
                },
            )
            .err()
            .unwrap();
            assert_eq!(error.reason, BodyRefusal::ReservedNameWrite);
            assert_eq!(error.source.line, 2);
        }
    }

    #[test]
    fn module_docstring_precedes_spelled_names_and_deduplicates_explicit_write() {
        for minor in [12, 15] {
            let target = TargetMinor::from_minor(minor).unwrap();
            let source = ProgramSource::parse(
                concat!(
                    "'doc'\n",
                    "value = 7\n",
                    "items = {[]: 2}\n",
                    "__doc__ = 'later'\n",
                ),
                target,
            )
            .unwrap();
            let names = source.code_name_layout(Tree::ROOT).unwrap();
            assert_eq!(names.names, ["__doc__", "value", "items"]);

            let source = ProgramSource::parse("value = 7\n__doc__ = 'later'\n", target).unwrap();
            let names = source.code_name_layout(Tree::ROOT).unwrap();
            assert_eq!(names.names, ["value", "__doc__"]);
        }
    }

    #[test]
    fn imported_initializer_keeps_live_list_and_owns_only_its_entered_frame() {
        let source = ProgramSource::parse(
            concat!(
                "uses_netloc = ['', 'http']\n",
                "previous = uses_netloc\n",
                "previous.append('custom')\n",
            ),
            TargetMinor::from_minor(15).unwrap(),
        )
        .unwrap();
        let init = lower_module_initializer(
            &source,
            ModuleInitializerInput {
                module: "url_helpers",
                symbol: "module_init_url_helpers",
                filename: "url_helpers.py",
                invocation: ModuleInvocation::Named {
                    spec_name: "url_helpers",
                    package_directory: None,
                    entry: NamedEntry::Imported,
                },
                code_symbols: &BTreeMap::new(),
                imports: OPEN_IMPORTS,
                global_layout: &[],
                frame_locals_may_be_written: true,
            },
        )
        .unwrap();
        let rows = &init.function.ops;
        let list = rows
            .iter()
            .position(|op| op.kind == OpKind::ListNew)
            .unwrap();
        let read = rows
            .iter()
            .position(|op| op.kind == OpKind::ModuleGetGlobal)
            .unwrap();
        let unwinds: Vec<_> = rows
            .iter()
            .enumerate()
            .filter(|(_, op)| op.kind == OpKind::RetVoid && op.unwind)
            .map(|(index, _)| rows[index - 1].kind)
            .collect();
        assert!(init.publication_index < list && list < read);
        assert_eq!(unwinds, [OpKind::TraceExit, OpKind::ModuleCacheDel]);
    }

    #[test]
    fn module_publishes_the_declared_code_and_body_together() {
        let source = ProgramSource::parse(
            "def identity(item):\n    return item\nsaved = identity(42)\n",
            TargetMinor::from_minor(15).unwrap(),
        )
        .unwrap();
        let symbol = "py.__main__.identity";
        let declarations = BTreeMap::from([(source.callable_owners()[0].0, symbol)]);
        let init = lower_module_initializer(
            &source,
            ModuleInitializerInput {
                module: "__main__",
                symbol: "module_init",
                filename: "application.py",
                invocation: ModuleInvocation::Script,
                code_symbols: &declarations,
                imports: OPEN_IMPORTS,
                global_layout: &[],
                frame_locals_may_be_written: true,
            },
        )
        .unwrap();
        let mut functions = vec![init.function];
        assert_eq!(init.declared_functions.len(), 1);
        functions.extend(init.declared_functions);
        let init = &functions[0];
        let code = init
            .ops
            .iter()
            .position(|op| op.kind == OpKind::FunctionInitCompiled)
            .unwrap();
        let entry = init
            .ops
            .iter()
            .position(|op| op.kind == OpKind::FuncNew)
            .unwrap();
        let call = init
            .ops
            .iter()
            .position(|op| op.kind == OpKind::CallFunc)
            .unwrap();
        assert!(entry < code && code < call);
        assert_eq!(init.ops[code].s_value.as_deref(), Some(symbol));
        assert!(
            functions[1]
                .ops
                .iter()
                .any(|op| op.kind == OpKind::FrameHomeLoad)
        );
        let slots = CodeSlotBindings::try_from(BTreeMap::from([
            ("module_init".into(), 0),
            (symbol.into(), 1),
        ]))
        .unwrap();
        let program = AddressedProgram::from_compiler_document(BackendIrDocument {
            ir: SimpleIR {
                functions,
                profile: None,
            },
            code_slots: slots,
            module_registry: None,
        })
        .unwrap();
        assert!(program.into_complete_document().is_ok());
    }

    #[test]
    fn initializer_call_arguments_keep_their_evaluation_and_custody() {
        let init = script("result = invoke(first(), flag=second())\n").unwrap();
        let ops = &init.function.ops;
        let site = ops
            .iter()
            .position(|op| op.kind == OpKind::CallKeywords)
            .unwrap();
        let call = &ops[site];
        let arguments = call.args.as_ref().unwrap();
        let results: Vec<_> = ops[..site]
            .iter()
            .filter(|op| op.kind == OpKind::CallFunc)
            .map(|op| {
                assert_eq!(
                    op.cold().argument_custody.as_deref(),
                    Some([molt_ir::ParameterCustody::Transferred].as_slice()),
                );
                op.out.as_deref().unwrap()
            })
            .collect();
        assert_eq!(results, arguments[1..]);
        assert_eq!(call.cold().keyword_names.as_ref().unwrap().0, ["flag"]);
        assert_eq!(
            call.cold().argument_custody.as_deref(),
            Some([molt_ir::ParameterCustody::Transferred; 3].as_slice()),
        );
        molt_ir::ir::validate_function_transport_contract(&init.function).unwrap();
    }

    #[test]
    fn chained_module_stores_take_one_rhs_value_in_source_order() {
        let initializer = script("left = right = compute()\n").unwrap();
        let ops = &initializer.function.ops;
        let mut calls = ops.iter().filter(|op| op.kind == OpKind::CallFunc);
        let value = calls.next().unwrap().out.as_deref().unwrap();
        assert_eq!(calls.count(), 0);
        let names: BTreeMap<_, _> = ops
            .iter()
            .filter(|op| op.kind == OpKind::ConstStr)
            .filter_map(|op| Some((op.out.as_deref()?, op.s_value.as_deref()?)))
            .collect();
        let stored: Vec<_> = ops
            .iter()
            .filter(|op| op.kind == OpKind::ModuleSetAttr)
            .filter_map(|op| {
                let [_, name, result] = op.args.as_deref()? else {
                    return None;
                };
                (result == value).then(|| names[name.as_str()])
            })
            .collect();
        assert_eq!(stored, ["left", "right"]);
    }

    #[test]
    fn declarations_publish_live_defaults_before_applying_decorators() {
        let source = ProgramSource::parse(
            concat!(
                "from hooks import decorator, mark\n",
                "@decorator('outer')\n",
                "@decorator('inner')\n",
                "def declared(value=mark('positional', [7]), /, *, flag=mark('keyword', 11)):\n",
                "    return value\n",
            ),
            TargetMinor::from_minor(15).unwrap(),
        )
        .unwrap();
        let symbol = "py.main.declared";
        let owners = source.callable_owners();
        let [(owner, Some(node))] = owners.as_slice() else {
            panic!("expected one callable owner");
        };
        let declaration = source.callable_declaration(*node).unwrap();
        assert!(std::ptr::eq(
            declaration,
            source.callable_declaration(*node).unwrap()
        ));
        let symbols = BTreeMap::from([(*owner, symbol)]);
        let initializer = lower_module_initializer(
            &source,
            ModuleInitializerInput {
                module: "main",
                symbol: "pyinit.main",
                filename: "main.py",
                invocation: ModuleInvocation::Script,
                code_symbols: &symbols,
                imports: OPEN_IMPORTS,
                global_layout: &[],
                frame_locals_may_be_written: true,
            },
        )
        .unwrap();
        let ops = &initializer.function.ops;
        let code = ops
            .iter()
            .position(|op| op.kind == OpKind::FunctionInitCompiled)
            .unwrap();
        let make = ops.iter().find(|op| op.kind == OpKind::FuncNew).unwrap();
        let shape = make.cold().python_signature.as_ref().unwrap();
        assert_eq!(shape.positional, ["value"]);
        assert_eq!(shape.positional_only, 1);
        assert_eq!(shape.positional_defaults, 1);
        assert_eq!(shape.keyword_only, ["flag"]);
        assert_eq!(shape.keyword_only_defaults, ["flag"]);
        assert!(!make.direct_shape);
        let calls: Vec<_> = ops
            .iter()
            .enumerate()
            .filter(|(_, op)| op.kind == OpKind::CallFunc)
            .collect();
        assert_eq!(calls.len(), 6);
        let [
            (outer_at, outer),
            (inner_at, inner),
            (positional_at, _),
            (keyword_at, _),
            (apply_inner_at, apply_inner),
            (apply_outer_at, apply_outer),
        ] = calls.as_slice()
        else {
            unreachable!();
        };
        assert!(outer_at < inner_at && inner_at < positional_at && positional_at < keyword_at);
        assert!(*keyword_at < code && code < *apply_inner_at && apply_inner_at < apply_outer_at);
        assert_eq!(apply_inner.source_line, Some(3));
        assert_eq!(apply_outer.source_line, Some(2));
        assert_eq!(
            apply_inner.args.as_ref().unwrap().first(),
            inner.out.as_ref()
        );
        assert_eq!(
            apply_outer.args.as_ref().unwrap().first(),
            outer.out.as_ref()
        );
        assert_eq!(
            apply_outer.args.as_ref().unwrap().get(1),
            apply_inner.out.as_ref()
        );
        let arguments = ops[code].args.as_ref().unwrap();
        for (argument, kind) in [
            (&arguments[2], OpKind::TupleNew),
            (&arguments[3], OpKind::DictNew),
        ] {
            assert!(
                ops[..code]
                    .iter()
                    .any(|op| op.out.as_ref() == Some(argument) && op.kind == kind)
            );
        }
        assert_eq!(initializer.declared_functions[0].params, ["value", "flag"]);
    }

    #[test]
    fn retained_declaration_rechecks_frame_locals_writer_on_proxy_targets() {
        let compile = |minor, frame_locals_may_be_written| {
            let source = ProgramSource::parse(
                "def identity(item):\n    return item\n",
                TargetMinor::from_minor(minor).unwrap(),
            )
            .unwrap();
            let symbols = BTreeMap::from([(source.callable_owners()[0].0, "py.main.identity")]);
            lower_module_initializer(
                &source,
                ModuleInitializerInput {
                    module: "main",
                    symbol: "pyinit.main",
                    filename: "application.py",
                    invocation: ModuleInvocation::Script,
                    code_symbols: &symbols,
                    imports: OPEN_IMPORTS,
                    global_layout: &[],
                    frame_locals_may_be_written,
                },
            )
            .unwrap()
        };
        let read_home = |module: &ModuleInitializer| {
            module.declared_functions[0]
                .ops
                .iter()
                .any(|op| op.kind == OpKind::FrameHomeLoad)
        };
        let read_only = compile(15, false);
        let writable = compile(15, true);
        assert!(!read_home(&read_only));
        assert!(read_home(&writable));
        assert_eq!(
            read_only.into_fragment(OPEN_IMPORTS, &[], true).err(),
            Some(ModulePublicationRefusal::FrameLocalsWriterChanged)
        );
        assert!(writable.into_fragment(OPEN_IMPORTS, &[], true).is_ok());
        let snapshot_locals = compile(12, true);
        assert!(!read_home(&snapshot_locals));
        assert!(
            snapshot_locals
                .into_fragment(OPEN_IMPORTS, &[], false)
                .is_ok()
        );
    }

    #[test]
    fn unsupported_initializer_does_not_export_a_partial_body() {
        let error = script("a = 1\nclass Unsupported:\n    pass\n")
            .err()
            .unwrap();
        assert_eq!(error.reason, BodyRefusal::DeclarationLayout);
        assert_eq!(error.source.kind, molt_discovery::SourceKind::ClassDef);
        assert_eq!(error.source.line, 2);
    }

    #[test]
    fn callable_frame_owns_inline_class_binding_and_frame_locations() {
        let source = ProgramSource::parse(
            concat!(
                "def build(select):\n",
                "    while select:\n",
                "        class Inner:\n",
                "            def speak(self): return 7\n",
                "            import leaf as member\n",
                "        break\n",
                "    else:\n",
                "        class Inner:\n",
                "            def speak(self): return 9\n",
                "    return Inner\n",
            ),
            TargetMinor::from_minor(15).unwrap(),
        )
        .unwrap();
        let tree = source.tree();
        let Node::Module { body } = tree.node(Tree::ROOT) else {
            unreachable!();
        };
        let build = source.callable_statement(body[0]).unwrap();
        let Node::While { body, orelse, .. } = tree.node(build.statements[0]) else {
            unreachable!();
        };
        let then_class = source.class_statement(body[0]).unwrap();
        let else_class = source.class_statement(orelse[0]).unwrap();
        let symbols = BTreeMap::from([
            (tree.source_key(build.owner), "py.provider.build"),
            (then_class.source, "py.provider.Inner_then__class_body"),
            (else_class.source, "py.provider.Inner_else__class_body"),
            (
                tree.source_key(then_class.statements[0]),
                "py.provider.speak_then",
            ),
            (
                tree.source_key(else_class.statements[0]),
                "py.provider.speak_else",
            ),
        ]);
        let initializer = lower_module_initializer(
            &source,
            ModuleInitializerInput {
                module: "provider",
                symbol: "pyinit.provider",
                filename: "provider.py",
                invocation: ModuleInvocation::Script,
                code_symbols: &symbols,
                imports: ModuleImportPolicy {
                    hook: ImportHook::ObserveFrame,
                    ..OPEN_IMPORTS
                },
                global_layout: &[],
                frame_locals_may_be_written: true,
            },
        )
        .unwrap();
        assert_eq!(initializer.used_imports.0.len(), 1);
        assert_eq!(initializer.declared_functions.len(), 3);
        let frame = initializer
            .declared_functions
            .iter()
            .find(|function| function.name == "py.provider.build")
            .unwrap();
        assert_eq!(
            frame
                .ops
                .iter()
                .filter(|op| op.kind == OpKind::NamespaceCodeCompiled)
                .count(),
            2
        );
        assert_eq!(
            frame
                .ops
                .iter()
                .filter(|op| op.kind == OpKind::FrameHomeStore && op.value == Some(1))
                .count(),
            2
        );
        assert!(
            frame
                .ops
                .iter()
                .any(|op| op.kind == OpKind::FrameHomeLoad && op.value == Some(1))
        );
        assert!(
            frame
                .ops
                .iter()
                .any(|op| op.s_value.as_deref() == Some(RuntimeFn::ClassFrameSetLocation.symbol()))
        );
        assert!(
            frame
                .ops
                .iter()
                .filter(|op| op.kind == OpKind::FrameSetLocation)
                .all(|op| !op.source_line.is_some_and(|line| [4, 5, 9].contains(&line)))
        );
        assert!(frame.ops.iter().any(|op| {
            op.s_value.as_deref() == Some(RuntimeFn::ImportlibImportStatement.symbol())
        }));
        assert!(matches!(
            initializer.into_fragment(
                ModuleImportPolicy {
                    fixed_rows: &NO_FIXED_ROWS,
                    hook: ImportHook::Canonical,
                },
                &[],
                true,
            ),
            Err(ModulePublicationRefusal::ImportDependencyChanged(_))
        ));
    }

    #[test]
    fn callable_imports_bind_lexical_homes_and_retain_the_registry_premise() {
        let source = Arc::new(
            ProgramSource::parse(
                concat!(
                    "class Owner:\n",
                    "    def read(self):\n",
                    "        global saved\n",
                    "        import package.child as saved, other as local\n",
                    "        return local\n",
                    "    def suspended(self):\n",
                    "        import package.child as local\n",
                    "        yield local\n",
                    "        return local\n",
                ),
                TargetMinor::Py315,
            )
            .unwrap(),
        );
        let tree = source.tree();
        let class = source
            .class_statement(tree.children(Tree::ROOT)[0])
            .unwrap();
        let symbols = BTreeMap::from([
            (class.source, "py.provider.Owner__class_body"),
            (
                tree.source_key(class.statements[0]),
                "py.provider.Owner_read",
            ),
            (
                tree.source_key(class.statements[1]),
                "py.provider.Owner_suspended",
            ),
        ]);
        let plan = plan_module_initializer(
            source,
            ModuleInitializerInput {
                module: "provider",
                symbol: "pyinit.provider",
                filename: "provider.py",
                invocation: ModuleInvocation::Script,
                code_symbols: &symbols,
                imports: ModuleImportPolicy {
                    hook: ImportHook::ObserveFrame,
                    ..OPEN_IMPORTS
                },
                global_layout: &[],
                frame_locals_may_be_written: true,
            },
        )
        .unwrap();
        assert_eq!(plan.requested_bodies().count(), 0);
        let initializer = plan.finish(None).unwrap();
        let [direct, suspended] = initializer.declared_functions.as_slice() else {
            panic!("expected direct and suspended Rust callables");
        };
        let hook_calls = |function: &FunctionIR| {
            function
                .ops
                .iter()
                .filter(|op| {
                    op.s_value.as_deref() == Some(RuntimeFn::ImportlibImportStatement.symbol())
                })
                .count()
        };
        assert_eq!(hook_calls(direct), 2);
        assert_eq!(hook_calls(suspended), 1);
        assert!(direct.ops.iter().any(|op| op.kind == OpKind::DictSet));
        assert!(
            direct
                .ops
                .iter()
                .any(|op| op.kind == OpKind::FrameHomeStore && op.value == Some(1))
        );
        assert_eq!(initializer.used_imports.0.len(), 3);
        assert!(matches!(
            initializer.used_imports.check(OPEN_IMPORTS),
            Err(ModulePublicationRefusal::ImportDependencyChanged(_))
        ));
    }

    #[test]
    fn deferred_import_body_stays_with_the_ordinary_module_owner() {
        for local_import in [
            "",
            "                from marker import read as selected\n",
            "                from . import marker as selected\n",
            "                import marker.child as selected\n",
            "                global selected\n                import marker.child as selected\n",
        ] {
            // The match suite defers before visiting the import. The
            // method's symbol table still owns its complete import facts.
            let text = format!(
                "import module_marker\nclass Owner:\n    import class_marker\n    def read(self, value):\n        match value:\n            case _:\n{local_import}                return value\n"
            );
            let source = Arc::new(ProgramSource::parse(&text, TargetMinor::Py315).unwrap());
            let tree = source.tree();
            let Node::Module { body } = tree.node(Tree::ROOT) else {
                unreachable!();
            };
            let class = source.class_statement(body[1]).unwrap();
            let method = class.statements[1];
            assert_eq!(
                source
                    .callable_statement(method)
                    .unwrap()
                    .has_import_statement,
                !local_import.is_empty()
            );
            let symbols = BTreeMap::from([
                (class.source, "py.provider.Owner__class_body"),
                (tree.source_key(method), "py.provider.Owner_read"),
            ]);
            let input = ModuleInitializerInput {
                module: "provider",
                symbol: "pyinit.provider",
                filename: "provider.py",
                invocation: ModuleInvocation::Script,
                code_symbols: &symbols,
                imports: OPEN_IMPORTS,
                global_layout: &[],
                frame_locals_may_be_written: true,
            };
            let plan = plan_module_initializer(source, input);
            if local_import.is_empty() {
                let pending = plan.unwrap();
                let mut requests = pending.requested_bodies();
                let method = requests.next().expect("one import-free method is issued");
                assert_eq!(method.contract.symbol, "py.provider.Owner_read");
                assert!(requests.next().is_none());
            } else {
                assert_eq!(
                    plan.err().unwrap().reason,
                    BodyRefusal::CallableImportIntegration
                );
            }
        }
    }

    #[test]
    fn deferred_class_body_consumes_one_issued_revision_without_relowering() {
        let text = "class Owner:\n    def read(self, value):\n        match value:\n            case _:\n                return value\n";
        let direct = "class Owner:\n    def read(self, value):\n        while value:\n            return value\n";
        let target = TargetMinor::Py315;
        let source = Arc::new(ProgramSource::parse(text, target).unwrap());
        let direct = ProgramSource::parse(direct, target).unwrap();
        let method = "py.provider.Owner_read";
        let symbols = |program: &ProgramSource| {
            let tree = program.tree();
            let Node::Module { body } = tree.node(Tree::ROOT) else {
                unreachable!();
            };
            let class = program.class_statement(body[0]).unwrap();
            let owner = tree.source_key(class.statements[0]);
            (
                owner,
                BTreeMap::from([
                    (class.source, "py.provider.Owner__class_body"),
                    (owner, method),
                ]),
            )
        };
        let (owner, issued) = symbols(&source);
        let (_, direct_symbols) = symbols(&direct);
        let input = |code_symbols| ModuleInitializerInput {
            module: "provider",
            symbol: "pyinit.provider",
            filename: "provider.py",
            invocation: ModuleInvocation::Script,
            code_symbols,
            imports: OPEN_IMPORTS,
            global_layout: &[],
            frame_locals_may_be_written: true,
        };
        assert!(lower_module_initializer(&source, input(&issued)).is_err());
        let direct = lower_module_initializer(&direct, input(&direct_symbols)).unwrap();
        let table = |initializer: &ModuleInitializer| {
            let constructor = initializer
                .function
                .ops
                .iter()
                .find(|op| {
                    op.kind == OpKind::FunctionInitCompiled && op.s_value.as_deref() == Some(method)
                })
                .unwrap();
            let location = constructor.args.as_ref().unwrap().last().unwrap();
            initializer
                .function
                .ops
                .iter()
                .find_map(|op| {
                    (op.kind == OpKind::ConstBytes && op.out.as_ref() == Some(location))
                        .then(|| op.bytes.as_ref().unwrap().clone())
                })
                .unwrap()
        };
        let line_table = table(&direct);
        let physical = direct.declared_functions[0].clone();
        let plan = || plan_module_initializer(source.clone(), input(&issued)).unwrap();
        let pending = plan();
        let requests = pending.requested_bodies().collect::<Vec<_>>();
        let [request] = requests.as_slice() else {
            panic!("expected one requested method");
        };
        assert_eq!(request.source, owner);
        assert_eq!(request.contract.symbol, method);
        assert_eq!(request.refusal, BodyRefusal::Statement);
        assert_eq!(request.contract.parameters, ["self", "value"]);
        assert!(table(&pending.initializer).is_empty());
        assert!(matches!(
            pending.initializer.into_document(OPEN_IMPORTS, &[], true),
            Err(ModulePublicationRefusal::UnfilledCallableBody(found)) if found == owner
        ));
        assert!(matches!(
            plan().finish(None),
            Err(ModulePublicationRefusal::UnfilledCallableBody(found)) if found == owner
        ));

        let supply = |source, body, table| {
            let fragment = AddressedProgram::from_compiler_document(BackendIrDocument {
                ir: SimpleIR {
                    functions: vec![body],
                    profile: None,
                },
                module_registry: None,
                code_slots: Default::default(),
            })
            .unwrap();
            SourceCallableExecutables {
                source,
                fragment,
                line_tables: BTreeMap::from([(owner, table)]),
                task_locals: BTreeMap::new(),
            }
        };
        let other = ProgramSource::parse(text, target).unwrap();
        assert!(matches!(
            plan().finish(Some(supply(&other, physical.clone(), line_table.clone()))),
            Err(ModulePublicationRefusal::CallableSourceChanged)
        ));
        let mut wrong_frame = physical.clone();
        wrong_frame.ops[0].value = Some(wrong_frame.ops[0].value.unwrap() + 1);
        assert!(matches!(
            plan().finish(Some(supply(&source, wrong_frame, line_table.clone()))),
            Err(ModulePublicationRefusal::CallableBodyChanged(found)) if found == owner
        ));
        let mut wrong_parameter = physical.clone();
        wrong_parameter.params.swap(0, 1);
        let mut wrong_custody = physical.clone();
        wrong_custody.parameter_custody.clear();
        let mut wrong_location = physical.clone();
        wrong_location
            .ops
            .iter_mut()
            .find(|op| op.kind == OpKind::FrameSetLocation)
            .unwrap()
            .value = Some(i64::MAX);
        for (body, locations) in [
            (wrong_parameter, line_table.clone()),
            (wrong_custody, line_table.clone()),
            (wrong_location, line_table.clone()),
            (physical.clone(), vec![0xe8, 0, 0xf0]),
        ] {
            assert!(matches!(
                plan().finish(Some(supply(&source, body, locations))),
                Err(ModulePublicationRefusal::CallableBodyChanged(found)) if found == owner
            ));
        }
        let retained = plan();
        let resolved = retained
            .finish_retained(supply(&source, physical.clone(), line_table.clone()))
            .unwrap();
        assert_eq!(retained.requested_bodies().count(), 1);
        assert!(table(&retained.initializer).is_empty());
        assert_eq!(table(&resolved), line_table);
        assert_eq!(
            rmp_serde::to_vec_named(&resolved.declared_functions[0]).unwrap(),
            rmp_serde::to_vec_named(&physical).unwrap()
        );
        assert!(
            resolved.callable_declarations.0[&retained.requested_bodies().next().unwrap().entry]
                .python_body
        );
        assert!(resolved.into_document(OPEN_IMPORTS, &[], true).is_ok());
    }

    #[test]
    fn class_uses_the_live_prepared_mapping_and_publishes_its_methods_and_locations() {
        let text = concat!(
            "@decorate('outer')\n",
            "class Owner(base(), metaclass=meta()):\n",
            "    \"class doc\"\n",
            "    value = seed\n",
            "    def __method(self, item=make_default()):\n",
            "        return item\n",
            "    method = __method\n",
            "    def owner(self):\n",
            "        return __class__\n",
        );
        let source = ProgramSource::parse(text, TargetMinor::from_minor(15).unwrap()).unwrap();
        let tree = source.tree();
        let Node::Module { body } = tree.node(Tree::ROOT) else {
            unreachable!();
        };
        let Node::ClassDef { body: items, .. } = tree.node(body[0]) else {
            unreachable!();
        };
        let class_symbol = "class_body:class:provider:Owner";
        let method_symbol = "py.provider.Owner___method";
        let owner_symbol = "py.provider.Owner_owner";
        assert_eq!(tree.definition_name(items[2]), Some("__method"));
        assert!(matches!(
            tree.node(items[2]),
            Node::FunctionDef { name, .. } if name.as_ref() == "_Owner__method"
        ));
        let symbols = BTreeMap::from([
            (tree.source_key(body[0]), class_symbol),
            (tree.source_key(items[2]), method_symbol),
            (tree.source_key(items[4]), owner_symbol),
        ]);
        let init = lower_module_initializer(
            &source,
            ModuleInitializerInput {
                module: "provider",
                symbol: "pyinit.provider",
                filename: "provider.py",
                invocation: ModuleInvocation::Named {
                    spec_name: "provider",
                    package_directory: None,
                    entry: NamedEntry::Imported,
                },
                code_symbols: &symbols,
                imports: OPEN_IMPORTS,
                global_layout: &[],
                frame_locals_may_be_written: true,
            },
        )
        .unwrap();
        assert_eq!(init.declared_functions[0].name, method_symbol);
        let ops = &init.function.ops;
        let owner = ops
            .iter()
            .find(|op| {
                op.kind == OpKind::FuncNewClosure && op.s_value.as_deref() == Some(owner_symbol)
            })
            .unwrap();
        assert!(
            owner
                .cold()
                .python_signature
                .as_ref()
                .unwrap()
                .direct_shape()
        );
        assert!(!owner.direct_shape);
        let call = |runtime: RuntimeFn| {
            ops.iter()
                .position(|op| {
                    op.kind == OpKind::Call && op.s_value.as_deref() == Some(runtime.symbol())
                })
                .unwrap()
        };
        let prepare = call(RuntimeFn::ClassPrepareStatement);
        let enter = call(RuntimeFn::ClassFrameEnter);
        let locate = call(RuntimeFn::ClassFrameSetLocation);
        let probe = call(RuntimeFn::NamespaceGet);
        let cells: Vec<_> = ops
            .iter()
            .enumerate()
            .filter_map(|(index, op)| {
                (op.kind == OpKind::Call
                    && op.s_value.as_deref() == Some(RuntimeFn::CellNew.symbol()))
                .then_some(index)
            })
            .collect();
        let [class_cell, namespace_cell] = cells[..] else {
            panic!("expected the class closure cell and the namespace publication cell");
        };
        let exit = call(RuntimeFn::ClassFrameExit);
        let finish = call(RuntimeFn::ClassFinishStatement);
        assert!(call(RuntimeFn::ClassBodyBuiltins) < prepare);
        assert!(prepare < enter && enter < locate && locate < probe);
        assert!(enter < class_cell && class_cell < probe);
        assert!(probe < namespace_cell && namespace_cell < exit && exit < finish);
        let constants: BTreeMap<_, _> = ops
            .iter()
            .filter(|op| op.kind == OpKind::ConstStr)
            .filter_map(|op| Some((op.out.as_deref()?, op.s_value.as_deref()?)))
            .collect();
        let class_names: Vec<_> = ops[enter..exit]
            .iter()
            .filter(|op| op.kind == OpKind::StoreIndex)
            .map(|op| constants[op.args.as_ref().unwrap()[1].as_str()])
            .collect();
        assert_eq!(
            class_names,
            [
                "__module__",
                "__qualname__",
                "__firstlineno__",
                "__doc__",
                "value",
                "_Owner__method",
                "method",
                "owner",
                "__static_attributes__",
                "__classdictcell__",
                "__classcell__",
            ]
        );
        assert_eq!(ops[enter + 1].kind, OpKind::CheckException);
        let failure = ops[enter + 1].value;
        let failed_entry = ops
            .iter()
            .position(|op| op.kind == OpKind::Label && op.value == failure)
            .unwrap();
        assert_eq!(
            ops[failed_entry + 1].s_value.as_deref(),
            Some(RuntimeFn::ClassFrameExit.symbol())
        );
        assert_eq!(ops[failed_entry + 2].kind, OpKind::Jump);
        assert_eq!(ops[failed_entry + 2].value, Some(SOURCE_FAILURE));
        assert!(
            ops[enter + 2..exit]
                .iter()
                .all(|op| op.kind != OpKind::FrameSetLocation)
        );
        molt_ir::ir::validate_function_transport_contract(&init.function)
            .expect("class and module must share a well-formed initializer");
    }

    #[test]
    fn fixed_imports_bind_the_parent_and_prepare_fromlists_before_the_first_read() {
        let source = ProgramSource::parse(
            "import package.leaf as aliased, other\nfrom package import first, second\n",
            TargetMinor::from_minor(15).unwrap(),
        )
        .unwrap();
        let fixed_rows = BTreeMap::from([
            ("package.leaf", FixedImportRow::NoPath),
            ("package", FixedImportRow::MayExposePath),
            ("other", FixedImportRow::NoPath),
        ]);
        let init = lower_module_initializer(
            &source,
            ModuleInitializerInput {
                module: "__main__",
                symbol: "module_init",
                filename: "application.py",
                invocation: ModuleInvocation::Script,
                code_symbols: &BTreeMap::new(),
                imports: ModuleImportPolicy {
                    fixed_rows: &fixed_rows,
                    hook: ImportHook::Canonical,
                },
                global_layout: &[],
                frame_locals_may_be_written: true,
            },
        )
        .unwrap();
        let rows = &init.function.ops;
        let slots: Vec<_> = rows
            .iter()
            .filter(|op| op.kind == OpKind::ModuleSlot)
            .map(|op| op.s_value.as_deref().unwrap())
            .collect();
        assert_eq!(slots, ["package.leaf", "package", "other", "package"]);
        let prepare = rows
            .iter()
            .position(|op| {
                op.kind == OpKind::Call
                    && op.s_value.as_deref() == Some(RuntimeFn::ImportlibPrepareFromlist.symbol())
            })
            .unwrap();
        let reads: Vec<_> = rows
            .iter()
            .enumerate()
            .filter(|(_, op)| op.kind == OpKind::ModuleImportFrom)
            .map(|(index, _)| index)
            .collect();
        assert_eq!(reads.len(), 3);
        assert!(reads[0] < prepare && prepare < reads[1] && reads[1] < reads[2]);
        assert!(
            !rows
                .iter()
                .any(|op| op.s_value.as_deref()
                    == Some(RuntimeFn::ImportlibImportStatement.symbol()))
        );
        let tree = source.tree();
        let statement = tree.children(Tree::ROOT)[0];
        let other = tree.source_key(tree.children(statement)[1]);
        let mut without_other = fixed_rows;
        without_other.remove("other");
        assert_eq!(
            init.used_imports.check(ModuleImportPolicy {
                fixed_rows: &without_other,
                hook: ImportHook::Canonical,
            }),
            Err(ModulePublicationRefusal::ImportDependencyChanged(other))
        );
    }

    #[test]
    fn retained_initializer_rechecks_only_the_import_decisions_it_used() {
        let source = ProgramSource::parse(
            "from package import item\n",
            TargetMinor::from_minor(15).unwrap(),
        )
        .unwrap();
        let mut fixed = BTreeMap::from([("package", FixedImportRow::NoPath)]);
        let init = lower_module_initializer(
            &source,
            ModuleInitializerInput {
                module: "__main__",
                symbol: "module_init",
                filename: "application.py",
                invocation: ModuleInvocation::Script,
                code_symbols: &BTreeMap::new(),
                imports: ModuleImportPolicy {
                    fixed_rows: &fixed,
                    hook: ImportHook::Canonical,
                },
                global_layout: &[],
                frame_locals_may_be_written: true,
            },
        )
        .unwrap();
        let site = source
            .tree()
            .source_key(source.tree().children(Tree::ROOT)[0]);
        let stale = Err(ModulePublicationRefusal::ImportDependencyChanged(site));

        let open = ModuleImportPolicy {
            fixed_rows: &fixed,
            hook: ImportHook::ObserveFrame,
        };
        assert_eq!(init.used_imports.check(open), stale);
        fixed.insert("package", FixedImportRow::MayExposePath);
        let with_path = ModuleImportPolicy {
            fixed_rows: &fixed,
            hook: ImportHook::Canonical,
        };
        assert_eq!(init.used_imports.check(with_path), stale);
        fixed.remove("package");
        assert_eq!(init.used_imports.check(OPEN_IMPORTS), stale);

        let expected = AddressedProgram::from_compiler_document(BackendIrDocument {
            ir: SimpleIR {
                functions: vec![init.function.clone()],
                profile: None,
            },
            module_registry: None,
            code_slots: Default::default(),
        })
        .unwrap();
        fixed.insert("package", FixedImportRow::NoPath);
        fixed.insert("unrelated", FixedImportRow::MayExposePath);
        let unrelated_edit = ModuleImportPolicy {
            fixed_rows: &fixed,
            hook: ImportHook::Canonical,
        };
        let admitted = init.into_fragment(unrelated_edit, &[], true).unwrap();
        assert_eq!(admitted.digests(), expected.digests());
    }

    #[test]
    fn retained_initializer_rechecks_observed_global_slots_and_misses() {
        let source = ProgramSource::parse(
            "value = 1\noutput = value\nmissing\n",
            TargetMinor::from_minor(15).unwrap(),
        )
        .unwrap();
        let symbols = BTreeMap::new();
        let layout = ["output".to_owned(), "value".to_owned()];
        let compile = || {
            lower_module_initializer(
                &source,
                ModuleInitializerInput {
                    module: "__main__",
                    symbol: "module_init",
                    filename: "application.py",
                    invocation: ModuleInvocation::Script,
                    code_symbols: &symbols,
                    imports: OPEN_IMPORTS,
                    global_layout: &layout,
                    frame_locals_may_be_written: true,
                },
            )
            .unwrap()
        };
        let init = compile();
        let sites: Vec<_> = init
            .function
            .ops
            .iter()
            .filter_map(|op| op.cold().global_slot.as_ref().map(|slot| (op.kind, slot)))
            .collect();
        assert_eq!(
            sites
                .iter()
                .map(|(kind, slot)| {
                    assert_eq!(slot.module, "__main__");
                    assert!(!slot.cell && !slot.init_once);
                    (*kind, slot.index)
                })
                .collect::<Vec<_>>(),
            vec![
                (OpKind::ModuleSetAttr, 1),
                (OpKind::ModuleGetGlobal, 1),
                (OpKind::ModuleSetAttr, 0),
            ]
        );
        assert_eq!(
            init.check_global_slots(&["also".into(), "output".into(), "value".into()]),
            Err(ModulePublicationRefusal::GlobalSlotChanged("output".into()))
        );
        assert_eq!(
            init.check_global_slots(&["missing".into(), "output".into(), "value".into()]),
            Err(ModulePublicationRefusal::GlobalSlotChanged(
                "missing".into()
            ))
        );
        let original = compile()
            .into_fragment(OPEN_IMPORTS, &layout, true)
            .unwrap();
        let mut unrelated = layout.to_vec();
        unrelated.push("zz".into());
        let admitted = init.into_fragment(OPEN_IMPORTS, &unrelated, true).unwrap();
        assert_eq!(admitted.digests(), original.digests());
    }

    #[test]
    fn named_entry_publishes_the_main_alias_only_outside_spawn() {
        let source = ProgramSource::parse("pass\n", TargetMinor::from_minor(15).unwrap()).unwrap();
        let compile = |entry| {
            lower_module_initializer(
                &source,
                ModuleInitializerInput {
                    module: "application.cli",
                    symbol: "pyinit.application.cli",
                    filename: "application/cli.py",
                    invocation: ModuleInvocation::Named {
                        spec_name: "application.cli",
                        package_directory: None,
                        entry,
                    },
                    code_symbols: &BTreeMap::new(),
                    imports: OPEN_IMPORTS,
                    global_layout: &[],
                    frame_locals_may_be_written: true,
                },
            )
            .unwrap()
            .function
            .ops
        };
        let main = compile(NamedEntry::Main);
        let imported = compile(NamedEntry::Imported);
        let guarded = compile(NamedEntry::MainUnlessSpawning);
        let registrations = |ops: &[OpIR]| {
            ops.iter()
                .filter(|op| op.kind == OpKind::ModuleCacheSet)
                .count()
        };
        assert_eq!(registrations(&main), 2);
        assert_eq!(registrations(&imported), 1);
        let flag = guarded
            .iter()
            .position(|op| op.s_value.as_deref() == Some(RuntimeFn::StartupMpSpawnEnabled.symbol()))
            .unwrap();
        let negate = guarded
            .iter()
            .position(|op| op.kind == OpKind::Not)
            .unwrap();
        let branch = guarded.iter().position(|op| op.kind == OpKind::If).unwrap();
        let join = guarded
            .iter()
            .position(|op| op.kind == OpKind::EndIf)
            .unwrap();
        assert_eq!(
            guarded[negate].args.as_ref().unwrap().first(),
            guarded[flag].out.as_ref()
        );
        assert_eq!(
            guarded[branch].args.as_ref().unwrap().first(),
            guarded[negate].out.as_ref()
        );
        assert!(flag < negate && negate < branch && branch < join);
        assert_eq!(registrations(&guarded[..branch]), 1);
        assert_eq!(registrations(&guarded[branch..join]), 1);
        assert_eq!(registrations(&guarded[join..]), 0);
        assert!(
            guarded[join..]
                .iter()
                .any(|op| op.kind == OpKind::TraceEnterSlot)
        );
    }
}
