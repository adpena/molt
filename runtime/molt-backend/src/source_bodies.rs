//! Lower complete synchronous source bodies from their admitted, canonical tree.
//! Declaration publication binds the first operation's code-owner symbol. The
//! ordinary module location publisher consumes the end-line facts after assembly.
mod calls;
mod comprehensions;
mod loops;
mod module_initializer;
mod patterns;
mod protected;
mod publication;
use module_initializer::ImportDependency;
pub use module_initializer::{
    FixedImportRow, ImportDependencies, ImportHook, ModuleCallableDeclarations, ModuleImportPolicy,
    ModuleInitializer, ModuleInitializerInput, ModuleInitializerRefusal, ModuleInvocation,
    ModulePublicationRefusal, NamedEntry, NestedBody, emit_tuple_constants,
    lower_module_initializer, valid_global_layout,
};
use molt_ir::tir::lowering_model::Exit;
use protected::Region;
pub use publication::{AllocationRows, FieldRows, SourceFrameBody, SourceOperationFacts};

use std::collections::{BTreeMap, BTreeSet};

use molt_codegen_abi::exception_layout::BuiltinExc;
use molt_discovery::Operator;
use molt_discovery::call_arguments::STACK_USE_GUIDELINE;
use molt_discovery::catalog_generated::{ContainerMethod, DictLookup, SyntaxMember};
use molt_discovery::closed_world::program::ProgramSource;
use molt_discovery::closed_world::scope::{ScopeId, ScopeTree, Storage};
use molt_discovery::{
    BoolOp, CmpOp, Constant, ConversionFlag, Ctx, Node, NodeId, Position, SourceKey, TargetMinor,
    Tree, UnaryOp,
};
use molt_ir::call_binding::KeywordNames;
use molt_ir::deterministic_hash::HashMap;
use molt_ir::frame_entry::FrameShape;
use molt_ir::runtime_fn_generated::RuntimeFn;
use molt_ir::tir::numeric_facts::IntRange;
use molt_ir::tir::op_kinds_generated::{
    ExceptionEdgeKind, kind_defers_source_exception_check, simpleir_runtime_attribute_requirements,
};
use molt_ir::{CallArgumentForm, OpIR, OpKind, ParameterCustody};
use serde::{Serialize, Serializer, ser::SerializeMap};

/// Only source nodes that introduced callable activations appear in the census.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub enum BodyRefusal {
    ExecutionKind,
    DeclarationLayout,
    Statement,
    Expression,
    NonParameterRead,
    CallBinding,
    ImportDecision,
    Closure,
    AmbiguousOwner,
    ReservedNameWrite,
}

/// One callable body lowering refused: its owner, the first refusal and the
/// innermost statement or expression that met it (none for an owner-level refusal).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct RefusedBody {
    pub owner: SourceKey,
    pub cause: BodyRefusal,
    pub node: Option<NodeId>,
}

pub struct CallableBodies {
    pub live_frame: bool,
    pub admitted: Vec<CallableBody>,
    pub refused: Vec<RefusedBody>,
}

pub struct CallableBody {
    pub owner: SourceKey,
    pub parameters: Vec<String>,
    pub locals: Vec<String>,
    /// Lexical reads whose live frame view depends on the absence of writers.
    /// Only the uses in `captures` require a graph choice about ownership.
    pub reads: Vec<SourceKey>,
    pub captures: Vec<CaptureSite>,
    pub calls: Vec<DeclarationCall>,
    pub fields: Vec<ReceiverField>,
    pub ops: Vec<SourceOp>,
    pub nested: Option<Box<NestedBody>>,
    used_global_slots: BTreeMap<String, Option<u32>>,
    used_module_imports: Vec<ImportDependency>,
}

/// Declaration facts settle after source emission. These are relocation
/// slots, never guesses about the value returned by a global lookup.
pub struct DeclarationCall {
    pub row: usize,
    pub call: SourceKey,
    pub read: SourceKey,
    pub binding: String,
    pub positional: Option<usize>,
    pub scratch: String,
}

pub struct ReceiverField {
    pub row: usize,
    /// None denotes the first entry operand. A call denotes the unique
    /// reaching constructor expression, before any class proof is applied.
    pub constructor: Option<SourceKey>,
    pub attribute: String,
    pub scratch: String,
}

/// A lexical operand may need an owned value across callbacks. The module's
/// binding authority selects that read's capture once the graph is settled.
pub struct CaptureSite {
    pub read: SourceKey,
    pub alias: usize,
    pub uses: Vec<(usize, usize)>,
}

#[derive(Clone)]
pub struct SourceOp {
    pub op: OpIR,
    pub end_line: Option<u32>,
}

// The outer source record uses positional MessagePack structs. Embedded
// executable operations require named fields in canonical key order.
struct RegistrySlot<'a>(&'a molt_ir::ir::GlobalSlotRef);

impl Serialize for RegistrySlot<'_> {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        let slot = self.0;
        if slot.cell || slot.init_once {
            return Err(serde::ser::Error::custom(
                "static cell before program assembly",
            ));
        }
        let mut map = serializer.serialize_map(Some(2))?;
        map.serialize_entry("index", &slot.index)?;
        map.serialize_entry("module", &slot.module)?;
        map.end()
    }
}

// Source bodies use the existing sparse frontend operation contract. OpIR's
// backend serde includes defaulted fields that would change source-body hashes.
impl Serialize for SourceOp {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        let op = &self.op;
        let mut map = serializer.serialize_map(None)?;
        macro_rules! optional {
            ($name:literal, $value:expr) => {
                if let Some(value) = $value {
                    map.serialize_entry($name, value)?;
                }
            };
        }
        // Executable function records use lexically sorted MessagePack map keys.
        optional!("args", &op.args);
        optional!("argument_custody", &op.cold().argument_custody);
        optional!("builtin_name", &op.cold().builtin_name);
        optional!("bytes", &op.bytes);
        optional!("col_offset", &op.col_offset);
        optional!("container_type", &op.cold().container_type);
        optional!("end_col_offset", &op.end_col_offset);
        optional!("exception_edge", &op.exception_edge);
        optional!("exception_source", &op.cold().exception_source);
        optional!("f_value", &op.cold().f_value);
        optional!(
            "global_slot",
            &op.cold().global_slot.as_ref().map(RegistrySlot)
        );
        optional!("keyword_names", &op.cold().keyword_names);
        map.serialize_entry("kind", &op.kind)?;
        optional!("lazy_handler_level", &op.cold().lazy_handler_level);
        optional!("out", &op.out);
        if op.runtime_requirement_bits != 0 {
            map.serialize_entry("runtime_requirement_bits", &op.runtime_requirement_bits)?;
        }
        optional!("runtime_symbol", &op.cold().runtime_symbol);
        optional!("s_value", &op.s_value);
        optional!("source_end_line", &self.end_line);
        optional!("source_line", &op.source_line);
        optional!("type_hint", &op.type_hint);
        if op.unwind {
            map.serialize_entry("unwind", &true)?;
        }
        optional!("value", &op.value);
        optional!("var", &op.var);
        map.end()
    }
}

pub fn lower_callable_bodies(
    source: &ProgramSource,
    input: &ModuleInitializerInput<'_>,
) -> CallableBodies {
    let reserved_symbols: BTreeSet<_> = input
        .code_symbols
        .values()
        .copied()
        .chain([input.symbol])
        .collect();
    let live_frame = source.target().minor() >= 13 && input.frame_locals_may_be_written;
    let mut result = CallableBodies {
        live_frame,
        admitted: Vec::new(),
        refused: Vec::new(),
    };
    for (owner, node) in source.callable_owners() {
        debug_assert!(owner.line > 0);
        let body = node
            .ok_or((BodyRefusal::AmbiguousOwner, None))
            .and_then(|node| {
                let mut declarations = module_initializer::NamespaceDeclarations::default();
                let context = module_initializer::NamespaceEmission {
                    source,
                    input,
                    frame_locals_exposed: live_frame,
                    declarations: &mut declarations,
                };
                let mut body = Emitter::lower(
                    source,
                    node,
                    live_frame,
                    BodyContext::Ordinary(context, &reserved_symbols),
                )?;
                NestedBody::finish(&mut body, declarations);
                Ok(body)
            });
        match body {
            Ok(body) => result.admitted.push(body),
            Err((cause, node)) => result.refused.push(RefusedBody { owner, cause, node }),
        }
    }
    result
}

enum BodyContext<'a> {
    Ordinary(
        module_initializer::NamespaceEmission<'a>,
        &'a BTreeSet<&'a str>,
    ),
    Declared(
        ModuleCallableContext<'a>,
        module_initializer::NamespaceEmission<'a>,
    ),
}

struct ModuleCallableContext<'a> {
    variables: &'a [&'a str],
    scopes: &'a ScopeTree,
    scope: ScopeId,
    module: &'a str,
    global_layout: &'a [String],
    cellvars: &'a [&'a str],
    freevars: &'a [&'a str],
    imports: ModuleImportPolicy<'a>,
    reserved_code_symbols: &'a BTreeSet<&'a str>,
}

struct ClassNamespace<'a> {
    scope: ScopeId,
    mapping: String,
    cell: Option<String>,
    globals: &'a BTreeSet<Box<str>>,
    // An enclosing cell may be relayed to a method even if the class
    // itself stores an attribute of the same name in its mapping.
    inherited: Vec<(&'a str, String)>,
    annotations: Vec<(&'a str, NodeId)>,
}

impl ClassNamespace<'_> {
    fn inherited_cell(&self, name: &str) -> Option<String> {
        self.inherited
            .iter()
            .find(|(key, _)| *key == name)
            .map(|(_, cell)| cell.clone())
    }
}

/// A condition needs only a boolean. A nested short circuit may also
/// need the selected object, without running its truth protocol again.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Demand {
    Value,
    Condition,
    Tested,
}

struct Selection {
    result: Operand,
    observed: Option<Operand>,
}

#[derive(Clone, Copy)]
enum FieldReceiver {
    FirstParameter,
    Constructed(SourceKey),
}

/// A target after its receiver and key have been evaluated. Augmented
/// assignments reuse those exact objects after the operation calls user code.
enum Place<'a> {
    Name(&'a str),
    Attribute {
        object: String,
        attr: &'a str,
        receiver: Option<FieldReceiver>,
    },
    Subscript {
        object: String,
        key: String,
    },
}

enum BuilderTarget {
    Expanded(String),
    Method(PreparedCall),
}

#[derive(Clone)]
struct CallBuilder {
    name: String,
    form: CallArgumentForm,
}

#[derive(Clone)]
struct PreparedCall {
    callable: String,
    builder: CallBuilder,
}

struct Operand {
    name: String,
    /// The frame home this operand reads in place: a binding view.
    home: Option<usize>,
    /// The operand becomes a binding view if the frontend removes optional
    /// captures: a removable capture of a home read, or a phi that joins one.
    /// This is the frontend's `borrows_binding`. A return must capture it,
    /// because `trace_exit` releases the homes before `ret` reads the value.
    borrows: bool,
}

impl Operand {
    /// A value the body owns: neither a frame view nor a capture of one.
    fn owned(name: String) -> Self {
        Self {
            name,
            home: None,
            borrows: false,
        }
    }
}

/// A joined returning branch has no normal successor, but its final wire
/// instruction is EndIf. The enclosing frame still needs its implicit exit.
#[derive(Clone, Copy, PartialEq, Eq)]
enum StatementExit {
    Normal,
    Return,
    ReturningBranches,
}

/// A home can be allocated without a value. Entry views survive only
/// while no incoming path has overwritten the parameter.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Home {
    Entry,
    Bound,
    // A unique reaching RHS on the current straight-line path. A frame
    // writer invalidates exactness, never a speculative kernel's guard.
    Stored(NodeId),
    // Every predecessor has a binding, but a handled exception can
    // bypass the SSA transport. Read the current value from the frame.
    Resident,
    MaybeUnbound,
}

impl Home {
    fn join(self, other: Self) -> Self {
        match (self, other) {
            (Self::MaybeUnbound, _) | (_, Self::MaybeUnbound) => Self::MaybeUnbound,
            (Self::Resident, _) | (_, Self::Resident) => Self::Resident,
            (Self::Entry, Self::Entry) => Self::Entry,
            // A branch can leave one path without a transport definition.
            (Self::Entry, _) | (_, Self::Entry) => Self::Resident,
            (Self::Stored(a), Self::Stored(b)) if a == b => self,
            _ => Self::Bound,
        }
    }
}

/// A protected suite may resume on any exceptional edge. A home first
/// allocated after an earlier edge cannot be bound on that edge.
#[derive(Default)]
struct HomeJoin(Option<Vec<Home>>);

impl HomeJoin {
    fn include(&mut self, homes: &[Home]) {
        if let Some(prior) = self.0.as_mut() {
            prior.truncate(homes.len());
            for (slot, incoming) in prior.iter_mut().zip(homes) {
                *slot = slot.join(*incoming);
            }
        } else {
            self.0 = Some(homes.to_vec());
        }
    }

    fn resume(self, homes: &mut [Home]) {
        let prior = self.0.as_deref().unwrap_or_default();
        for (index, home) in homes.iter_mut().enumerate() {
            *home = match prior.get(index) {
                None | Some(Home::MaybeUnbound) => Home::MaybeUnbound,
                Some(_) => Home::Resident,
            };
        }
    }
}

const SOURCE_FAILURE: i64 = 1;
const NO_FRAME_FAILURE: i64 = 2;

// PEP 709 targets shadow the containing scope only for the loop. A class
// body has a namespace rather than an optimized frame for its body locals.
enum InlineTarget {
    Home,
    Local(String),
    Cell(String),
}

// A captured inline target can share its spelling with a free variable.
// CPython saves the fast slot but MAKE_CELL then replaces the free slot.
// This is a per-activation change, never a write to the closure tuple.
#[derive(Clone, Copy)]
enum ReboundCell {
    Frame(usize),
    Task(i64),
}

struct Emitter<'t> {
    target: TargetMinor,
    tree: &'t Tree,
    slots: HashMap<String, usize>,
    operands: Vec<String>,
    locals: Vec<String>,
    homes: Vec<Home>,
    protected_homes: Vec<HomeJoin>,
    inline_slots: Vec<(&'t str, InlineTarget)>,
    writable_frame: bool,
    next_temp: usize,
    current_line: Option<u32>,
    ops: Vec<SourceOp>,
    reads: Vec<SourceKey>,
    captures: Vec<CaptureSite>,
    calls: Vec<DeclarationCall>,
    fields: Vec<ReceiverField>,
    exception_label: i64,
    exception_baseline: Option<[String; 2]>,
    next_label: i64,
    regions: Vec<Region<'t>>,
    /// Structured loops open in the operation stream. A cleanup suite that
    /// a transfer inlines can sit inside loops its own regions no longer list.
    loop_depth: usize,
    module: Option<String>,
    namespace: Option<module_initializer::NamespaceEmission<'t>>,
    class_namespace: Option<ClassNamespace<'t>>,
    // In code-object order, before the inherited closure cells. The
    // frame owns each handle. A rebound free cell has its own address.
    cells: Vec<(&'t str, String)>,
    rebound_cells: Vec<(&'t str, ReboundCell)>,
    evaluating_type: bool,
    type_names: Vec<(String, String)>,
    stateful: Option<module_initializer::StatefulFrame<'t>>,
    callable_scope: Option<(&'t ScopeTree, ScopeId)>,
    // Only the ordinary declaration owner can bind constructor and field sites.
    record_relocations: bool,
    reserved_code_symbols: Option<&'t BTreeSet<&'t str>>,
    used_global_slots: BTreeMap<String, Option<u32>>,
    module_imports: ModuleImportPolicy<'t>,
    source: &'t ProgramSource,
    module_name: &'t str,
    global_layout: &'t [String],
    used_module_imports: Vec<ImportDependency>,
    /// The innermost statement or expression whose lowering refused first.
    refusal_node: Option<NodeId>,
}

fn capture_uses(mut captures: Vec<CaptureSite>, ops: &[SourceOp]) -> Vec<CaptureSite> {
    if !captures.is_empty() {
        let outputs: HashMap<_, _> = captures
            .iter()
            .enumerate()
            .map(|(index, site)| {
                let name = ops[site.alias]
                    .op
                    .out
                    .as_deref()
                    .expect("a binding capture has a result");
                (name, index)
            })
            .collect();
        for (operation, row) in ops.iter().enumerate() {
            for (argument, value) in row.op.args.iter().flatten().enumerate() {
                if let Some(&index) = outputs.get(value.as_str()) {
                    captures[index].uses.push((operation, argument));
                }
            }
        }
    }
    captures
}

type Lowered<T> = Result<T, BodyRefusal>;

impl<'t> Emitter<'t> {
    fn new(
        source: &'t ProgramSource,
        module_name: &'t str,
        global_layout: &'t [String],
        slots: HashMap<String, usize>,
        module_imports: ModuleImportPolicy<'t>,
    ) -> Self {
        Self {
            tree: source.tree(),
            target: source.target(),
            homes: vec![Home::MaybeUnbound; slots.len()],
            protected_homes: Vec::new(),
            inline_slots: Vec::new(),
            slots,
            operands: Vec::new(),
            locals: Vec::new(),
            writable_frame: false,
            next_temp: 0,
            current_line: None,
            ops: Vec::new(),
            reads: Vec::new(),
            captures: Vec::new(),
            calls: Vec::new(),
            fields: Vec::new(),
            exception_label: SOURCE_FAILURE,
            exception_baseline: None,
            next_label: NO_FRAME_FAILURE + 1,
            regions: Vec::new(),
            loop_depth: 0,
            module: None,
            namespace: None,
            class_namespace: None,
            cells: Vec::new(),
            rebound_cells: Vec::new(),
            evaluating_type: false,
            type_names: Vec::new(),
            stateful: None,
            callable_scope: None,
            record_relocations: false,
            reserved_code_symbols: None,
            used_global_slots: BTreeMap::new(),
            module_imports,
            source,
            module_name,
            global_layout,
            used_module_imports: Vec::new(),
            refusal_node: None,
        }
    }

    /// Lower one callable, or name the refusal and the node that met it.
    fn lower(
        source: &'t ProgramSource,
        owner: NodeId,
        load_live_parameters: bool,
        context: BodyContext<'t>,
    ) -> Result<CallableBody, (BodyRefusal, Option<NodeId>)> {
        let tree = source.tree();
        let scopes = source.lexical_scopes();
        let scope = scopes
            .scope_of(owner)
            .ok_or((BodyRefusal::DeclarationLayout, None))?;
        // The declaration owns type parameters. They affect execution here
        // only when the body actually captures a cell from that scope.
        if source.callable_kind(owner)
            != Some(molt_discovery::closed_world::scan::FunctionKind::Sync)
        {
            return Err((BodyRefusal::ExecutionKind, None));
        }
        let arguments = match tree.node(owner) {
            Node::FunctionDef { args, .. } => *args,
            Node::Lambda { args, .. } => *args,
            _ => return Err((BodyRefusal::ExecutionKind, None)),
        };
        let parameters: Vec<String> = molt_discovery::lexical::parameter_names(tree, arguments)
            .into_iter()
            .map(String::from)
            .collect();
        if parameters
            .iter()
            .any(|name| name == molt_ir::MOLT_CLOSURE_PARAM_NAME)
        {
            return Err((BodyRefusal::DeclarationLayout, None));
        }
        let slots = parameters
            .iter()
            .enumerate()
            .map(|(i, p)| (p.clone(), i))
            .collect();
        let (context, namespace, reserved) = match context {
            BodyContext::Ordinary(namespace, reserved) => (None, namespace, reserved),
            BodyContext::Declared(declaration, namespace) => {
                let reserved = declaration.reserved_code_symbols;
                (Some(declaration), namespace, reserved)
            }
        };
        let mut emitter = Self::new(
            source,
            namespace.input.module,
            namespace.input.global_layout,
            slots,
            namespace.input.imports,
        );
        emitter.namespace = Some(namespace);
        emitter.reserved_code_symbols = Some(reserved);
        emitter.callable_scope = Some((scopes, scope));

        // Slots belong to the code object, including assignments after a
        // terminator and stores in cleanup suites entered on multiple edges.
        let layout;
        let (variables, cellvars, freevars) = if let Some(context) = &context {
            (context.variables, context.cellvars, context.freevars)
        } else {
            layout = source
                .code_name_layout(owner)
                .ok_or((BodyRefusal::DeclarationLayout, None))?;
            if !layout.cellvars.is_empty() || !layout.freevars.is_empty() {
                return Err((BodyRefusal::Closure, None));
            }
            (layout.variables.as_slice(), &[][..], &[][..])
        };
        if !variables
            .iter()
            .take(parameters.len())
            .copied()
            .eq(parameters.iter().map(String::as_str))
        {
            return Err((BodyRefusal::DeclarationLayout, None));
        }
        for name in &variables[parameters.len()..] {
            emitter.local_slot(name);
        }
        emitter.record_relocations = context.is_none();
        emitter.writable_frame = load_live_parameters;
        emitter.push(OpIR::new(OpKind::TraceEnterSlot), None);
        emitter.check(NO_FRAME_FAILURE);
        if scopes.scope(scope).declarations.has_handlers {
            emitter.enter_exception_stack();
        }
        for (slot, name) in parameters.iter().enumerate() {
            if cellvars.contains(&name.as_str()) {
                let cell = emitter.runtime_call(RuntimeFn::CellNew, [name.clone()], None);
                let mut home = OpIR::new(OpKind::FrameHomeCell);
                home.args = Some(vec![cell]);
                home.value = Some(slot as i64);
                let view = emitter.value(home, None).name;
                emitter.cells.push((variables[slot], view.clone()));
                emitter.operands.push(view);
                continue;
            }
            let mut home = OpIR::new(OpKind::FrameHomeStore);
            home.args = Some(vec![name.clone()]);
            home.value = Some(slot as i64);
            let view = emitter.value(home, None);
            emitter.bind_parameter(slot, view.name);
        }
        // Captured parameters already occupy their lexical slots. Other
        // cells and the free-variable suffix follow all fast locals,
        // including any inline-comprehension slots allocated below.
        let mut suffix = Vec::new();
        for &name in cellvars {
            let slot = emitter.slots.get(name).copied();
            if slot.is_some_and(|slot| slot < parameters.len())
                || freevars.contains(&name)
                || (slot.is_some() && scopes.storage(scope, name) == Storage::Global)
            {
                continue;
            }
            let missing = emitter.value(OpIR::new(OpKind::Missing), None).name;
            let cell = emitter.runtime_call(RuntimeFn::CellNew, [missing], None);
            let home = slot.unwrap_or_else(|| {
                suffix.push(emitter.ops.len());
                variables.len() + suffix.len() - 1
            });
            emitter.bind_cell_home(name, cell, home, false);
        }
        for (index, &name) in freevars.iter().enumerate() {
            let index = emitter.int(index as i64);
            let cell = emitter.runtime_call(
                RuntimeFn::ClosureCell,
                [molt_ir::MOLT_CLOSURE_PARAM_NAME.to_owned(), index],
                None,
            );
            let slot = variables.len() + suffix.len();
            suffix.push(emitter.ops.len());
            emitter.bind_cell_home(name, cell, slot, cellvars.contains(&name));
        }
        let walked = (|| -> Lowered<()> {
            match tree.node(owner) {
                Node::Lambda { body, .. } => {
                    let result = emitter.expression(*body)?;
                    emitter.exit(result, tree.position(*body))?;
                }
                Node::FunctionDef { body, .. } => {
                    let exit = emitter.callable_suite(body)?;
                    if exit != StatementExit::Return {
                        let value = emitter.literal(&Constant::None, None);
                        emitter.exit(value, body.last().and_then(|id| tree.position(*id)))?;
                    }
                }
                _ => unreachable!(),
            }
            Ok(())
        })();
        walked.map_err(|cause| (cause, emitter.refusal_node))?;
        emitter.append_callable_unwind();
        let locals = u32::try_from(emitter.slots.len())
            .map_err(|_| (BodyRefusal::DeclarationLayout, None))?;
        if !emitter.rebound_cells.is_empty() && emitter.slots.len() != variables.len() {
            return Err((BodyRefusal::DeclarationLayout, None));
        }
        let mut homes = locals;
        for op in suffix {
            emitter.ops[op].op.value = Some(i64::from(homes));
            homes = homes
                .checked_add(1)
                .ok_or((BodyRefusal::DeclarationLayout, None))?;
        }
        let shape = FrameShape {
            homes,
            descending: source.target().minor() >= 14,
        };
        emitter.ops[0].op.value = Some(shape.entry_value());
        Ok(CallableBody {
            owner: tree.source_key(owner),
            parameters,
            locals: emitter.locals,
            reads: emitter.reads,
            captures: capture_uses(emitter.captures, &emitter.ops),
            calls: emitter.calls,
            fields: emitter.fields,
            ops: emitter.ops,
            nested: None,
            used_global_slots: emitter.used_global_slots,
            used_module_imports: emitter.used_module_imports,
        })
    }

    fn append_callable_unwind(&mut self) {
        for label in [SOURCE_FAILURE, NO_FRAME_FAILURE] {
            let mut landing = OpIR::new(OpKind::Label);
            landing.value = Some(label);
            landing.cold_mut().exception_source = Some(ExceptionEdgeKind::Unwind);
            self.push(landing, None);
            if label == SOURCE_FAILURE {
                self.restore_exception_stack(true);
            }
            let mut exit = OpIR::new(OpKind::TraceExit);
            let mut ret = OpIR::new(OpKind::RetVoid);
            ret.unwind = true;
            if label == NO_FRAME_FAILURE {
                exit.cold_mut().exception_source = Some(ExceptionEdgeKind::Unwind);
                ret.cold_mut().exception_source = Some(ExceptionEdgeKind::Unwind);
            }
            self.push(exit, None);
            self.push(ret, None);
        }
    }

    fn temp(&mut self) -> String {
        loop {
            let name = format!("v{}", self.next_temp);
            self.next_temp += 1;
            if !self.slots.contains_key(&name) {
                return name;
            }
        }
    }

    fn push(&mut self, mut op: OpIR, pos: Option<Position>) {
        if op.kind == OpKind::CheckException {
            // A nested cleanup can propagate its pending exception to any
            // enclosing suite. Include the original edge before cleanup.
            for join in &mut self.protected_homes {
                join.include(if self.writable_frame {
                    &[]
                } else {
                    &self.homes
                });
            }
        }
        op.source_line = pos.map(|p| p.line).or(self.current_line).map(i64::from);
        op.col_offset = pos.map(|p| i64::from(p.col));
        op.end_col_offset = pos.map(|p| i64::from(p.end_col));
        self.ops.push(SourceOp {
            op,
            end_line: pos.map(|p| p.end_line),
        });
    }

    fn check(&mut self, label: i64) {
        let mut op = OpIR::new(OpKind::CheckException);
        op.value = Some(label);
        op.exception_edge = Some(ExceptionEdgeKind::Origin);
        self.push(op, None);
    }

    fn effect(&mut self, op: OpIR, pos: Option<Position>) {
        let checked = !kind_defers_source_exception_check(op.kind);
        self.push(op, pos);
        if checked {
            self.check(self.exception_label);
        }
    }

    fn value(&mut self, mut op: OpIR, pos: Option<Position>) -> Operand {
        let name = self.temp();
        op.out = Some(name.clone());
        self.effect(op, pos);
        Operand::owned(name)
    }

    fn string(&mut self, text: &str) -> String {
        let mut op = OpIR::new(OpKind::ConstStr);
        op.s_value = Some(text.to_owned());
        self.value(op, None).name
    }

    fn int(&mut self, number: i64) -> String {
        let mut op = OpIR::new(OpKind::Const);
        op.value = Some(number);
        self.value(op, None).name
    }

    fn bytes(&mut self, bytes: Vec<u8>) -> String {
        let mut op = OpIR::new(OpKind::ConstBytes);
        op.bytes = Some(bytes);
        self.value(op, None).name
    }

    fn emit_value(
        &mut self,
        kind: OpKind,
        args: impl IntoIterator<Item = String>,
        pos: Option<Position>,
    ) -> String {
        let mut op = OpIR::new(kind);
        op.args = Some(args.into_iter().collect());
        self.value(op, pos).name
    }

    fn emit_effect(
        &mut self,
        kind: OpKind,
        args: impl IntoIterator<Item = String>,
        pos: Option<Position>,
    ) {
        let mut op = OpIR::new(kind);
        op.args = Some(args.into_iter().collect());
        self.effect(op, pos);
    }

    fn runtime_call(
        &mut self,
        runtime: RuntimeFn,
        args: impl IntoIterator<Item = String>,
        pos: Option<Position>,
    ) -> String {
        let mut op = OpIR::new(OpKind::Call);
        op.s_value = Some(runtime.symbol().to_owned());
        op.args = Some(args.into_iter().collect());
        self.value(op, pos).name
    }

    fn exit(&mut self, operand: Operand, pos: Option<Position>) -> Lowered<()> {
        let value = if operand.home.is_some() || operand.borrows {
            let mut capture = OpIR::new(OpKind::BindingAlias);
            capture.args = Some(vec![operand.name]);
            self.value(capture, pos)
        } else {
            operand
        };
        if !self.leave_regions(Exit::Return, Some(&value.name), pos)? {
            return Ok(());
        }
        self.restore_exception_stack(false);
        self.prepare_stateful_return();
        self.push(OpIR::new(OpKind::TraceExit), pos);
        let mut ret = OpIR::new(OpKind::Ret);
        ret.args = Some(vec![value.name]);
        self.push(ret, pos);
        Ok(())
    }

    fn statement_line(&mut self, id: NodeId) -> Lowered<Position> {
        let pos = self.tree.position(id).ok_or(BodyRefusal::Statement)?;
        if self.current_line != Some(pos.line) {
            self.current_line = Some(pos.line);
            let mut line = OpIR::new(OpKind::Line);
            line.value = Some(i64::from(pos.line));
            self.push(
                line,
                Some(Position {
                    end_line: pos.line,
                    ..pos
                }),
            );
        }
        Ok(pos)
    }

    // The lexical plan already includes unreachable declarations and
    // suspension sites. Only reachable statements produce executable edges.
    fn callable_suite(&mut self, statements: &[NodeId]) -> Lowered<StatementExit> {
        for &statement in statements {
            let exit = self.statement(statement)?;
            if exit != StatementExit::Normal {
                return Ok(exit);
            }
        }
        Ok(StatementExit::Normal)
    }

    fn statement(&mut self, id: NodeId) -> Lowered<StatementExit> {
        let lowered = if self.namespace.is_some()
            && matches!(
                self.tree.node(id),
                Node::ClassDef { .. } | Node::FunctionDef { .. } | Node::TypeAlias { .. }
            ) {
            self.emit_declaration(id)
        } else {
            self.statement_node(id)
        };
        self.note_refusal(id, &lowered);
        lowered
    }

    /// Remember the first node whose own lowering refused. Recursion returns
    /// innermost first, so this is the deepest refused statement or expression.
    fn note_refusal<T>(&mut self, id: NodeId, lowered: &Lowered<T>) {
        if lowered.is_err() && self.refusal_node.is_none() {
            self.refusal_node = Some(id);
        }
    }

    fn statement_node(&mut self, id: NodeId) -> Lowered<StatementExit> {
        let pos = self.statement_line(id)?;
        let suite = self.callable_scope.is_some() || self.class_namespace.is_some();
        match self.tree.node(id) {
            Node::Expr { value } => {
                let tree = self.tree;
                if self.class_namespace.is_none()
                    && self.inline_slots.is_empty()
                    && let Some(module) = self.module.clone()
                    && let Some(name) = molt_discovery::namespace_summary::module_literal_delete(
                        tree,
                        id,
                        self.source.target(),
                    )
                {
                    // The namespace summary admits this statement as the
                    // tolerant delete it equals; a real `dict.pop` would miss
                    // a global that lives in a static module cell.
                    let key = self.string(name);
                    self.emit_effect(OpKind::ModuleDelGlobalIfPresent, [module, key], Some(pos));
                } else if let Some((receiver, pairs)) = self.dictionary_update(*value) {
                    let dict = self.captured_expression(receiver)?;
                    let pairs = self.captured_expression(pairs)?;
                    self.emit_effect(OpKind::DictUpdate, [dict.name, pairs.name], Some(pos));
                } else {
                    self.expression(*value)?;
                }
                Ok(StatementExit::Normal)
            }
            Node::Match { subject, cases } => self.match_statement(*subject, cases, pos),
            Node::Pass => Ok(StatementExit::Normal),
            Node::Global { .. } | Node::Nonlocal { .. } if self.module.is_some() || suite => {
                Ok(StatementExit::Normal)
            }
            Node::Delete { targets }
                if (self.callable_scope.is_some() || self.class_namespace.is_some())
                    && self.stateful.is_none() =>
            {
                for &target in targets {
                    self.delete_target(target, pos)?;
                }
                Ok(StatementExit::Normal)
            }
            Node::Assign { targets, value, .. } => {
                // The initializer's entire statement either belongs to this
                // emitter or is refused. Evaluate the value exactly once.
                if self.class_namespace.is_none()
                    && let Some(module) = self.module.clone()
                {
                    let operand = self.expression(*value)?;
                    for &target in targets {
                        let name = self.assignment_name(target)?;
                        self.store_source_name(&module, name, operand.name.clone(), Some(pos));
                    }
                    return Ok(StatementExit::Normal);
                }
                self.assign(targets, *value, pos)?;
                Ok(StatementExit::Normal)
            }
            Node::AnnAssign {
                target,
                value,
                simple,
                ..
            } if self.callable_scope.is_some() || (!simple && self.class_namespace.is_some()) => {
                // Function-local and non-simple annotations are never evaluated. An empty
                // annotation still evaluates the target's address operands.
                if let Some(value) = value {
                    self.assign(std::slice::from_ref(target), *value, pos)?;
                } else {
                    self.place(*target)?;
                }
                Ok(StatementExit::Normal)
            }
            Node::AugAssign { target, op, value }
                if self.callable_scope.is_some() || self.class_namespace.is_some() =>
            {
                let place = self.place(*target)?;
                let old = self.read_place(*target, &place)?;
                let old = self.capture(old, *target)?;
                let rhs = self.captured_expression(*value)?;
                let (_, kind) = molt_ir::binary_operator_kinds!(Operator, op);
                let result = self.emit_value(kind, [old.name, rhs.name], Some(pos));
                self.write_place(place, result, pos)?;
                Ok(StatementExit::Normal)
            }
            Node::AnnAssign {
                target,
                annotation,
                value,
                simple: true,
            } if self.module.is_some()
                && (self.tree.future_annotations() || self.class_namespace.is_some()) =>
            {
                let name = self.assignment_name(*target)?;
                self.namespace_annotation(name, *annotation, *value, pos)?;
                Ok(StatementExit::Normal)
            }
            Node::If { test, body, orelse } => self.if_statement(*test, body, orelse, pos),
            Node::For {
                is_async,
                target,
                iter,
                body,
                orelse,
            } if suite => self.for_loop(*is_async, *target, *iter, body, orelse, pos),
            Node::While { test, body, orelse } if suite => {
                self.while_loop(*test, body, orelse, pos)
            }
            Node::Break | Node::Continue if suite => {
                if !self
                    .regions
                    .iter()
                    .any(|r| matches!(r, Region::Loop { .. }))
                {
                    return Err(BodyRefusal::Statement);
                }
                let exit = if matches!(self.tree.node(id), Node::Break) {
                    Exit::Break
                } else {
                    Exit::Continue
                };
                self.leave_regions(exit, None, Some(pos))?;
                Ok(StatementExit::Return)
            }
            Node::With {
                is_async,
                items,
                body,
            } if suite => self.with_items(items, body, *is_async, pos),
            Node::Try {
                is_star,
                body,
                handlers,
                orelse,
                finalbody,
            } if suite => self.try_statement(body, handlers, orelse, finalbody, *is_star, pos),
            Node::Return { value } => {
                if self.module.is_some() {
                    return Err(BodyRefusal::Statement);
                }
                let result = match value {
                    Some(value) => self.expression(*value)?,
                    None => self.literal(&Constant::None, Some(pos)),
                };
                self.exit(result, Some(pos))?;
                Ok(StatementExit::Return)
            }
            Node::Raise { exc, cause } if suite => {
                self.raise_statement(*exc, *cause, Some(pos))?;
                Ok(StatementExit::Return)
            }
            Node::Assert { test, msg } if suite => {
                let truth = self.condition(*test)?;
                let failed = self.emit_value(OpKind::Not, [truth.name], Some(pos));
                self.begin_if(failed, Some(pos));
                let message = msg.map(|expr| self.captured_expression(expr)).transpose()?;
                self.raise_builtin(
                    BuiltinExc::AssertionError,
                    message.map(|v| v.name),
                    Some(pos),
                );
                self.push(OpIR::new(OpKind::EndIf), Some(pos));
                Ok(StatementExit::Normal)
            }
            Node::Import { .. } | Node::ImportFrom { .. } => {
                self.import_statement(id, pos)?;
                Ok(StatementExit::Normal)
            }
            _ => Err(BodyRefusal::Statement),
        }
    }

    fn begin_if(&mut self, truth: String, pos: Option<Position>) {
        let mut op = OpIR::new(OpKind::If);
        op.args = Some(vec![truth]);
        op.type_hint = Some("bool".into());
        self.push(op, pos);
    }

    fn emit_label(&mut self, kind: OpKind, target: i64, pos: Option<Position>) {
        let mut op = OpIR::new(kind);
        op.value = Some(target);
        self.push(op, pos);
    }

    fn forward_exception(&mut self, label: i64, pos: Option<Position>) {
        let mut check = OpIR::new(OpKind::CheckException);
        check.value = Some(label);
        check.exception_edge = Some(ExceptionEdgeKind::Unwind);
        self.push(check, pos);
    }

    fn raise_statement(
        &mut self,
        exception: Option<NodeId>,
        cause: Option<NodeId>,
        pos: Option<Position>,
    ) -> Lowered<()> {
        if let Some(expr) = exception {
            // Evaluate both expressions before normalizing either class.
            // An absent cause is distinct from an explicit suppression.
            let value = self.captured_expression(expr)?;
            let cause = match cause {
                Some(expr) => self.captured_expression(expr)?,
                None => self.value(OpIR::new(OpKind::Missing), pos),
            };
            let prepared = self.runtime_call(
                RuntimeFn::ExceptionPrepareRaise,
                [value.name, cause.name],
                pos,
            );
            self.raise_origin(prepared, pos);
        } else {
            // Handled state includes a handler in a calling frame. A bare
            // raise preserves the active traceback, including its origin.
            let active = self.runtime_call(RuntimeFn::ExceptionActive, [], pos);
            let none = self.literal(&Constant::None, pos);
            let empty = self.emit_value(OpKind::Is, [active.clone(), none.name], pos);
            self.begin_if(empty, pos);
            let message = self.string("No active exception to reraise");
            self.raise_builtin(BuiltinExc::RuntimeError, Some(message), pos);
            self.push(OpIR::new(OpKind::Else), pos);
            self.raise_prepared(active, pos);
            self.push(OpIR::new(OpKind::EndIf), pos);
        }
        Ok(())
    }

    fn raise_builtin(&mut self, kind: BuiltinExc, argument: Option<String>, pos: Option<Position>) {
        let mut op = OpIR::new(if argument.is_some() {
            OpKind::ExceptionNewBuiltinOne
        } else {
            OpKind::ExceptionNewBuiltinEmpty
        });
        op.value = Some(i64::from(kind as u16));
        op.args = Some(argument.into_iter().collect());
        let error = self.value(op, pos);
        self.check(self.exception_label);
        self.raise_origin(error.name, pos);
    }

    fn raise_origin(&mut self, value: String, pos: Option<Position>) {
        self.runtime_call(RuntimeFn::ExceptionTracePrepend, [value.clone()], pos);
        self.raise_prepared(value, pos);
    }

    fn raise_prepared(&mut self, value: String, pos: Option<Position>) {
        let mut raise = OpIR::new(OpKind::Raise);
        raise.args = Some(vec![value]);
        self.push(raise, pos);
        self.forward_exception(self.exception_label, pos);
        self.emit_label(OpKind::Jump, self.exception_label, pos);
    }

    fn for_loop(
        &mut self,
        is_async: bool,
        target: NodeId,
        iter: NodeId,
        body: &[NodeId],
        orelse: &[NodeId],
        pos: Position,
    ) -> Lowered<StatementExit> {
        if !is_async
            && orelse.is_empty()
            && let Some(split) = self.split_count(target, iter, body)
        {
            return self.emit_split_count(split, target, iter, body, pos);
        }
        let iterator = self.acquire_iterator(iter, is_async, pos)?;
        if !is_async && let Some(reduction) = self.reduction(target, iter, body) {
            self.reduce_chunks(reduction, &iterator, pos);
        }
        let entry = self.begin_iteration(target, &iterator, is_async, pos)?;
        self.finish_loop(body, orelse, entry, Some(iterator), pos)
    }

    fn acquire_iterator(&mut self, iter: NodeId, is_async: bool, pos: Position) -> Lowered<String> {
        let iterable = self.captured_expression(iter)?;
        self.prepare_iterator(iterable, is_async, pos)
    }

    fn prepare_iterator(
        &mut self,
        iterable: Operand,
        is_async: bool,
        pos: Position,
    ) -> Lowered<String> {
        if is_async {
            return Ok(self.emit_value(OpKind::Aiter, [iterable.name], Some(pos)));
        }
        let iterator = self.emit_value(OpKind::Iter, [iterable.name], Some(pos));
        let none = self.literal(&Constant::None, Some(pos)).name;
        let no_iterator = self.emit_value(OpKind::Is, [iterator.clone(), none], Some(pos));
        self.begin_if(no_iterator, Some(pos));
        let message = self.string("object is not iterable");
        self.raise_builtin(BuiltinExc::TypeError, Some(message), Some(pos));
        self.push(OpIR::new(OpKind::EndIf), Some(pos));

        Ok(iterator)
    }

    fn begin_iteration(
        &mut self,
        target: NodeId,
        iterator: &str,
        is_async: bool,
        pos: Position,
    ) -> Lowered<Vec<Home>> {
        if is_async {
            let entry = self.begin_loop(pos);
            let value = self.await_iteration(iterator, pos)?;
            self.assign_target(target, value, pos)?;
            return Ok(entry);
        }
        let item = self.int(0);
        let done = self.int(1);
        let entry = self.begin_loop(pos);
        let pair = self.emit_value(OpKind::IterNext, [iterator.to_owned()], Some(pos));
        let done = self.iteration_result(&pair, done, Some(pos));
        let mut exhausted = OpIR::new(OpKind::LoopBreakIfTrue);
        exhausted.args = Some(vec![done]);
        exhausted.type_hint = Some("bool".into());
        self.push(exhausted, Some(pos));
        let value = self.iteration_result(&pair, item, Some(pos));
        self.assign_target(target, value, pos)?;
        Ok(entry)
    }

    fn iteration_result(&mut self, pair: &str, index: String, pos: Option<Position>) -> String {
        let mut op = OpIR::new(OpKind::Index);
        op.args = Some(vec![pair.to_owned(), index]);
        op.cold_mut().container_type = Some("tuple".into());
        self.value(op, pos).name
    }

    fn while_loop(
        &mut self,
        test: NodeId,
        body: &[NodeId],
        orelse: &[NodeId],
        pos: Position,
    ) -> Lowered<StatementExit> {
        if orelse.is_empty()
            && let Some(plan) = self.counted_loop(test, body)
        {
            return self.emit_counted_loop(plan, test, body, pos);
        }
        self.ordinary_while(test, body, orelse, pos)
    }

    fn ordinary_while(
        &mut self,
        test: NodeId,
        body: &[NodeId],
        orelse: &[NodeId],
        pos: Position,
    ) -> Lowered<StatementExit> {
        let entry = self.begin_loop(pos);
        let keep_going = self.condition(test)?;
        let mut done = OpIR::new(OpKind::LoopBreakIfFalse);
        done.args = Some(vec![keep_going.name]);
        done.type_hint = Some("bool".into());
        self.push(done, Some(pos));
        self.finish_loop(body, orelse, entry, None, pos)
    }

    fn finish_loop(
        &mut self,
        body: &[NodeId],
        orelse: &[NodeId],
        entry: Vec<Home>,
        iterator: Option<String>,
        pos: Position,
    ) -> Lowered<StatementExit> {
        self.loop_depth += 1;
        self.regions.push(Region::Loop {
            iterator,
            after_else: None,
            depth: self.loop_depth,
            continue_label: None,
        });
        let exit = self.branch(body, pos);
        self.loop_depth -= 1;
        if exit? == StatementExit::Normal {
            self.push(OpIR::new(OpKind::LoopContinue), Some(pos));
        }
        let Some(Region::Loop {
            iterator,
            after_else,
            continue_label,
            ..
        }) = self.regions.pop()
        else {
            unreachable!("open loop")
        };
        if let Some(label) = continue_label {
            self.emit_label(OpKind::Label, label, Some(pos));
            self.push(OpIR::new(OpKind::LoopContinue), Some(pos));
        }
        self.push(OpIR::new(OpKind::LoopEnd), Some(pos));
        if let Some(iterator) = iterator {
            // END_FOR releases the iterator before entering the else suite.
            self.emit_effect(OpKind::DecRef, [iterator], Some(pos));
        }
        // The body need never run. In particular, a loop target with
        // no previous binding still contains the missing sentinel.
        self.join_homes(&entry);
        let exhausted = self.branch(orelse, pos)?;
        if let Some(label) = after_else {
            self.emit_label(OpKind::Label, label, Some(pos));
            self.join_homes(&entry);
            self.current_line = None;
            Ok(StatementExit::Normal)
        } else {
            Ok(exhausted)
        }
    }

    fn begin_loop(&mut self, pos: Position) -> Vec<Home> {
        // The backedge may rebind a parameter even when the first read in
        // source order precedes its store. HomeBindings can forward a
        // stable home after the predecessor set is complete.
        self.join_unknown_predecessor();
        self.push(OpIR::new(OpKind::LoopStart), Some(pos));
        self.homes.clone()
    }

    fn join_unknown_predecessor(&mut self) {
        for slot in 0..self.homes.len() {
            if matches!(self.homes[slot], Home::Stored(_)) {
                self.homes[slot] = Home::Bound;
            }
            if self.homes[slot] == Home::Entry {
                // A backedge can replace a parameter. Seed its transport
                // on the preheader so even a zero-trip loop has a definition.
                if !self.writable_frame {
                    self.transport_view(slot, self.operands[slot].clone(), None);
                }
                self.homes[slot] = Home::Bound;
            }
        }
        if let Some((scopes, scope)) = self.callable_scope {
            for &site in &scopes.scope(scope).declarations.clears {
                let name = match self.tree.node(site) {
                    Node::Name { id, .. } | Node::ExceptHandler { name: Some(id), .. } => id,
                    _ => unreachable!("lexical clear site"),
                };
                if let Some(&slot) = self.slots.get(name.as_ref()) {
                    self.homes[slot] = Home::MaybeUnbound;
                }
            }
        }
    }

    fn join_homes(&mut self, incoming: &[Home]) {
        for (index, home) in self.homes.iter_mut().enumerate() {
            *home = home.join(incoming.get(index).copied().unwrap_or(Home::MaybeUnbound));
        }
    }

    fn check_binding(
        &mut self,
        value: &Operand,
        kind: BuiltinExc,
        message: &str,
        pos: Option<Position>,
    ) {
        let missing = self.value(OpIR::new(OpKind::Missing), pos).name;
        let is_missing = self.emit_value(OpKind::Is, [value.name.clone(), missing], pos);
        self.begin_if(is_missing, pos);
        let message = self.string(message);
        self.raise_builtin(kind, Some(message), pos);
        self.push(OpIR::new(OpKind::EndIf), pos);
    }

    fn check_local(&mut self, value: &Operand, name: &str, pos: Option<Position>) {
        self.check_binding(
            value,
            BuiltinExc::UnboundLocalError,
            &format!(
                "cannot access local variable '{name}' where it is not associated with a value"
            ),
            pos,
        );
    }

    fn store_global(&mut self, name: &str, value: String, pos: Option<Position>) {
        let globals = self.runtime_call(RuntimeFn::GlobalsBuiltin, [], pos);
        let key = self.string(name);
        let mut op = OpIR::new(OpKind::DictSet);
        op.args = Some(vec![globals, key, value]);
        if let Some(slot) = self.global_slot(name) {
            op.cold_mut().global_slot = Some(slot);
        }
        self.effect(op, pos);
    }

    fn delete_global(&mut self, name: &str, pos: Option<Position>) {
        let active = self.value(OpIR::new(OpKind::ConstNone), None).name;
        let key = self.string(name);
        self.emit_effect(OpKind::ModuleDelGlobal, [active, key], pos);
    }

    // A PEP 709 target occupies a host slot even if the same name
    // outside this comprehension has global storage.
    fn inline_target(&self, name: &str) -> Option<&InlineTarget> {
        self.inline_slots
            .iter()
            .rev()
            .find_map(|(key, target)| (*key == name).then_some(target))
    }

    fn callable_storage(&self, name: &str) -> Option<Storage> {
        if self.inline_target(name).is_some() {
            return Some(Storage::Fast);
        }
        self.callable_scope
            .map(|(scopes, scope)| scopes.storage(scope, name))
    }

    fn bind_cell_home(&mut self, name: &'t str, cell: String, slot: usize, rebound: bool) {
        let mut home = OpIR::new(OpKind::FrameHomeCell);
        home.args = Some(vec![cell]);
        home.value = Some(slot as i64);
        let view = self.value(home, None);
        if rebound {
            self.rebound_cells.push((name, ReboundCell::Frame(slot)));
            self.transport_view(slot, view.name, None);
        } else {
            self.cells.push((name, view.name));
        }
    }

    fn rebound_cell(&self, name: &str) -> Option<ReboundCell> {
        self.rebound_cells
            .iter()
            .find_map(|&(key, slot)| (key == name).then_some(slot))
    }

    fn load_rebound_cell(&mut self, slot: ReboundCell, pos: Option<Position>) -> String {
        match slot {
            ReboundCell::Frame(slot) => {
                let mut load = OpIR::new(OpKind::LoadVar);
                load.var = Some(Self::transport_name(slot));
                self.value(load, pos).name
            }
            ReboundCell::Task(offset) => self.task_value(offset, pos).name,
        }
    }

    fn binding_cell(&mut self, name: &str, pos: Option<Position>) -> Option<String> {
        if let Some(InlineTarget::Cell(cell)) = self.inline_target(name) {
            return Some(cell.clone());
        }
        if let Some(class) = &self.class_namespace {
            return class.inherited_cell(name);
        }
        if let Some(slot) = self.rebound_cell(name) {
            return Some(self.load_rebound_cell(slot, pos));
        }
        if self.stateful.is_some() {
            return self.task_cell(name, pos);
        }
        self.cells
            .iter()
            .find(|(key, _)| *key == name)
            .map(|(_, cell)| cell.clone())
    }

    fn cell_value(
        &mut self,
        name: &str,
        owner: ScopeId,
        cell: String,
        pos: Option<Position>,
    ) -> Operand {
        if self.callable_scope.is_some_and(|(_, scope)| scope == owner) {
            let value = Operand::owned(self.runtime_call(RuntimeFn::CellGet, [cell], pos));
            self.check_local(&value, name, pos);
            value
        } else {
            self.load_free_cell(name, cell, pos)
        }
    }
    fn store_callable_name(&mut self, name: &str, value: String, pos: Position) -> Lowered<()> {
        match self.callable_storage(name) {
            Some(Storage::Global) => {
                self.store_global(name, value, Some(pos));
                return Ok(());
            }
            Some(Storage::Cell(_)) => {
                let cell = self
                    .binding_cell(name, Some(pos))
                    .ok_or(BodyRefusal::DeclarationLayout)?;
                self.runtime_call(RuntimeFn::CellSet, [cell, value], Some(pos));
                return Ok(());
            }
            Some(Storage::ClassNamespace) => {
                return Err(BodyRefusal::DeclarationLayout);
            }
            Some(Storage::Fast) | None => {}
        }
        if let Some(frame) = &self.stateful {
            let offset = self
                .slots
                .get(name)
                .and_then(|&slot| frame.lexical_offsets.get(slot))
                .copied()
                .ok_or(BodyRefusal::DeclarationLayout)?;
            self.store_task_word(offset, value, Some(pos));
        } else {
            self.store_fast_name(name, value, Some(pos));
        }
        Ok(())
    }

    fn local_slot(&mut self, name: &str) -> usize {
        if let Some(&slot) = self.slots.get(name) {
            return slot;
        }
        let slot = self.slots.len();
        self.slots.insert(name.to_owned(), slot);
        self.locals.push(name.to_owned());
        self.homes.push(Home::MaybeUnbound);
        slot
    }

    // Physical slots are dense and cannot collide with source parameters
    // or reserved SimpleIR operands such as the null singleton.
    fn transport_name(slot: usize) -> String {
        format!(".home{slot}")
    }

    // A poll frame has lexical slots but no entry SSA parameters. Only
    // an actual parameter store introduces an entry view.
    fn bind_parameter(&mut self, slot: usize, view: String) {
        debug_assert_eq!(self.operands.len(), slot);
        self.operands.push(view);
        self.homes[slot] = Home::Entry;
    }

    fn store_fast_name(&mut self, name: &str, value: String, pos: Option<Position>) {
        let slot = self.local_slot(name);
        self.homes[slot] = Home::Bound;
        let mut store = OpIR::new(OpKind::FrameHomeStore);
        store.value = Some(slot as i64);
        store.args = Some(vec![value]);
        let view = self.value(store, pos);
        self.transport_view(slot, view.name, pos);
    }

    // The frame owns the binding and SSA carries its view across branches.
    fn transport_view(&mut self, slot: usize, view: String, pos: Option<Position>) {
        let mut transport = OpIR::new(OpKind::StoreVar);
        transport.var = Some(Self::transport_name(slot));
        transport.args = Some(vec![view]);
        self.push(transport, pos);
    }

    fn clear_local(&mut self, slot: usize, pos: Option<Position>) {
        let mut clear = OpIR::new(OpKind::FrameHomeClear);
        clear.value = Some(slot as i64);
        self.push(clear, pos);
        self.homes[slot] = Home::MaybeUnbound;
    }

    fn delete_target(&mut self, target: NodeId, position: Position) -> Lowered<()> {
        let pos = self.tree.position(target).or(Some(position));
        match self.tree.node(target) {
            Node::Tuple { elts, .. } | Node::List { elts, .. } => {
                for &elt in elts {
                    self.delete_target(elt, position)?;
                }
            }
            Node::Name {
                id: name,
                ctx: Ctx::Del,
            } => {
                if molt_discovery::lexical::reserved_name_write(name, Ctx::Del).is_some() {
                    return Err(BodyRefusal::ReservedNameWrite);
                }
                if let Some(namespace) = &self.class_namespace {
                    if namespace.globals.contains(name.as_ref()) {
                        self.delete_global(name, pos);
                    } else if matches!(
                        self.source.lexical_scopes().storage(namespace.scope, name),
                        Storage::Cell(_)
                    ) {
                        let cell = namespace
                            .inherited_cell(name)
                            .ok_or(BodyRefusal::DeclarationLayout)?;
                        self.load_free_cell(name, cell.clone(), pos);
                        let missing = self.value(OpIR::new(OpKind::Missing), pos).name;
                        self.runtime_call(RuntimeFn::CellSet, [cell, missing], pos);
                    } else {
                        let mapping = namespace.mapping.clone();
                        let key = self.string(name);
                        self.runtime_call(RuntimeFn::NamespaceDel, [mapping, key], pos);
                    }
                    return Ok(());
                }
                let (scopes, scope) = self.callable_scope.ok_or(BodyRefusal::DeclarationLayout)?;
                match scopes.storage(scope, name) {
                    Storage::Global => {
                        self.delete_global(name, pos);
                        return Ok(());
                    }
                    Storage::Fast => {}
                    Storage::Cell(owner) => {
                        let cell = self
                            .binding_cell(name, pos)
                            .ok_or(BodyRefusal::DeclarationLayout)?;
                        self.cell_value(name, owner, cell.clone(), pos);
                        let missing = self.value(OpIR::new(OpKind::Missing), pos).name;
                        self.runtime_call(RuntimeFn::CellSet, [cell, missing], pos);
                        return Ok(());
                    }
                    Storage::ClassNamespace => {
                        return Err(BodyRefusal::DeclarationLayout);
                    }
                }
                let slot = self.local_slot(name);
                if self.writable_frame || self.homes[slot] == Home::MaybeUnbound {
                    self.load_local(slot, name, pos);
                }
                self.clear_local(slot, pos);
            }
            _ => match self.place(target)? {
                Place::Subscript { object, key } => {
                    self.emit_value(OpKind::DelIndex, [object, key], pos);
                }
                Place::Attribute { object, attr, .. } => {
                    let mut op = OpIR::new(OpKind::DelAttrGenericObj);
                    op.s_value = Some(attr.to_owned());
                    op.args = Some(vec![object]);
                    self.value(op, pos);
                }
                Place::Name(_) => return Err(BodyRefusal::Statement),
            },
        }
        Ok(())
    }

    /// A guard may inspect a fast local ahead of the source operation only
    /// if the read cannot raise or observe a callback. Check both dictionary
    /// and key by slot, not by the spelling of the target expression.
    fn stable_slot(&self, id: NodeId) -> Option<usize> {
        let slot = self.fast_slot(id)?;
        (self.homes[slot] != Home::MaybeUnbound).then_some(slot)
    }

    fn fast_slot(&self, id: NodeId) -> Option<usize> {
        if self.class_namespace.is_some() || self.stateful.is_some() {
            return None;
        }
        let Node::Name { id: name, .. } = self.tree.node(id) else {
            return None;
        };
        if self.callable_storage(name) != Some(Storage::Fast) {
            return None;
        }
        self.slots.get(name.as_ref()).copied()
    }

    fn reaching_value(&self, id: NodeId) -> NodeId {
        match self.fast_slot(id).map(|slot| self.homes[slot]) {
            Some(Home::Stored(value)) => value,
            _ => id,
        }
    }

    fn dictionary_update(&self, id: NodeId) -> Option<(NodeId, NodeId)> {
        let Node::Call {
            func,
            args,
            keywords,
        } = self.tree.node(id)
        else {
            return None;
        };
        let Node::Attribute { value, attr, .. } = self.tree.node(*func) else {
            return None;
        };
        let [pairs] = args.as_slice() else {
            return None;
        };
        (!self.writable_frame
            && keywords.is_empty()
            && !matches!(self.tree.node(*pairs), Node::Starred { .. })
            && ContainerMethod::from_source(attr) == Some(ContainerMethod::Update)
            && matches!(
                self.tree.node(self.reaching_value(*value)),
                Node::Dict { .. }
            ))
        .then_some((*value, *pairs))
    }

    fn increment_operands(
        &self,
        targets: &[NodeId],
        value: NodeId,
        loop_key: Option<usize>,
    ) -> Option<[NodeId; 3]> {
        let [target] = targets else { return None };
        let Node::Subscript {
            value: dest,
            slice: index,
            ..
        } = self.tree.node(*target)
        else {
            return None;
        };
        let Node::BinOp {
            left,
            op: Operator::Add,
            right,
        } = self.tree.node(value)
        else {
            return None;
        };
        let Node::Call {
            func,
            args,
            keywords,
        } = self.tree.node(*left)
        else {
            return None;
        };
        let Node::Attribute {
            value: receiver,
            attr,
            ..
        } = self.tree.node(*func)
        else {
            return None;
        };
        let [key, default] = args.as_slice() else {
            return None;
        };
        if !keywords.is_empty()
            || DictLookup::from_source(attr) != Some(DictLookup::Get)
            || !matches!(self.tree.node(*default), Node::Constant { value: Constant::Int(n) } if n.as_i64() == Some(0))
            || self.stable_slot(*dest)? != self.stable_slot(*receiver)?
            || self.fast_slot(*index)? != self.fast_slot(*key)?
        {
            return None;
        }
        if let Some(slot) = loop_key {
            if self.fast_slot(*key)? != slot
                || self.fast_slot(*receiver)? == slot
                || self.fast_slot(*right) == Some(slot)
            {
                return None;
            }
        } else {
            self.stable_slot(*key)?;
        }
        match self.tree.node(*right) {
            Node::Constant {
                value: Constant::True | Constant::False,
            } => {}
            Node::Constant {
                value: Constant::Int(n),
            } if n
                .as_i64()
                .is_some_and(|n| (IntRange::INLINE.lo..=IntRange::INLINE.hi).contains(&n)) => {}
            _ => {
                self.stable_slot(*right)?;
            }
        }
        Some([*receiver, *key, *right])
    }

    fn assign(&mut self, targets: &[NodeId], value: NodeId, pos: Position) -> Lowered<()> {
        // Successful admission proves exact dict, string key and integer
        // arithmetic without callbacks. On decline no effect committed.
        let increment = self.increment_operands(targets, value, None);
        if let Some([receiver, key, delta]) = increment {
            let dict = self.expression(receiver)?;
            let key = self.expression(key)?;
            let step = self.expression(delta)?;
            let done = self.emit_value(
                OpKind::DictStrIntInc,
                [dict.name, key.name, step.name],
                Some(pos),
            );
            let declined = self.emit_value(OpKind::Not, [done], Some(pos));
            self.begin_if(declined, Some(pos));
        }
        let result = self.captured_expression(value)?;
        for &target in targets {
            self.assign_target(target, result.name.clone(), pos)?;
        }
        if let [target] = targets
            && let Some(slot) = self.fast_slot(*target)
        {
            self.homes[slot] = Home::Stored(value);
        }
        if increment.is_some() {
            self.push(OpIR::new(OpKind::EndIf), Some(pos));
        }
        Ok(())
    }

    fn assign_target(&mut self, target: NodeId, value: String, pos: Position) -> Lowered<()> {
        let pos = self.tree.position(target).unwrap_or(pos);
        let (Node::Tuple { elts, .. } | Node::List { elts, .. }) = self.tree.node(target) else {
            let place = self.place(target)?;
            return self.write_place(place, value, pos);
        };
        // Each unpack must succeed before any of its targets are written.
        // A nested failure retains stores completed by the enclosing unpack.
        let star = elts
            .iter()
            .position(|&elt| matches!(self.tree.node(elt), Node::Starred { .. }));
        let items = self.unpack_items(value, elts.len(), star, Some(pos));
        for (&elt, item) in elts.iter().zip(items) {
            let inner = match self.tree.node(elt) {
                Node::Starred { value, .. } => *value,
                _ => elt,
            };
            self.assign_target(inner, item, pos)?;
        }
        Ok(())
    }

    fn unpack_items(
        &mut self,
        value: String,
        count: usize,
        star: Option<usize>,
        pos: Option<Position>,
    ) -> impl Iterator<Item = String> + use<> {
        let mut unpack = OpIR::new(if star.is_some() {
            OpKind::UnpackStar
        } else {
            OpKind::UnpackSequence
        });
        unpack.value = Some(star.unwrap_or(count) as i64);
        let mut operands = Vec::with_capacity(1 + count);
        operands.push(value);
        operands.extend((0..count).map(|_| self.temp()));
        unpack.args = Some(operands.clone());
        self.effect(unpack, pos);
        operands.into_iter().skip(1)
    }

    fn place(&mut self, id: NodeId) -> Lowered<Place<'t>> {
        match self.tree.node(id) {
            Node::Name { .. } => Ok(Place::Name(self.assignment_name(id)?)),
            Node::Attribute { value, attr, .. } => Ok(Place::Attribute {
                object: self.captured_expression(*value)?.name,
                attr,
                receiver: self.field_receiver(*value),
            }),
            Node::Subscript { value, slice, .. } => Ok(Place::Subscript {
                object: self.captured_expression(*value)?.name,
                key: self.captured_expression(*slice)?.name,
            }),
            _ => Err(BodyRefusal::Statement),
        }
    }

    // Capture provenance with the receiver, before an augmented RHS can
    // rebind its home. The store still targets the originally loaded object.
    fn field_receiver(&self, receiver: NodeId) -> Option<FieldReceiver> {
        if !self.record_relocations || !self.inline_slots.is_empty() {
            return None;
        }
        let slot = self.fast_slot(receiver)?;
        match self.homes[slot] {
            Home::Entry if slot == 0 => Some(FieldReceiver::FirstParameter),
            Home::Stored(value)
                if !self.writable_frame && matches!(self.tree.node(value), Node::Call { .. }) =>
            {
                Some(FieldReceiver::Constructed(self.tree.source_key(value)))
            }
            _ => None,
        }
    }

    fn receiver_field(&mut self, receiver: Option<FieldReceiver>, attr: &str) {
        let constructor = match receiver {
            Some(FieldReceiver::FirstParameter) => None,
            Some(FieldReceiver::Constructed(site)) => Some(site),
            None => return,
        };
        let scratch = self.temp();
        self.fields.push(ReceiverField {
            row: self.ops.len(),
            constructor,
            attribute: attr.to_owned(),
            scratch,
        });
    }

    fn read_place(&mut self, id: NodeId, place: &Place<'_>) -> Lowered<Operand> {
        let pos = self.tree.position(id);
        match place {
            Place::Name(name) => self.read_name(id, name),
            Place::Attribute {
                object,
                attr,
                receiver,
            } => {
                self.receiver_field(*receiver, attr);
                let mut op = OpIR::new(OpKind::GetAttrGenericObj);
                op.runtime_requirement_bits = simpleir_runtime_attribute_requirements(attr).bits();
                op.args = Some(vec![object.clone()]);
                op.s_value = Some(attr.to_string());
                Ok(self.value(op, pos))
            }
            Place::Subscript { object, key } => Ok(Operand::owned(self.emit_value(
                OpKind::Index,
                [object.clone(), key.clone()],
                pos,
            ))),
        }
    }

    fn write_place(&mut self, place: Place<'_>, value: String, pos: Position) -> Lowered<()> {
        match place {
            Place::Name(name) => {
                match self.inline_target(name) {
                    Some(InlineTarget::Local(slot)) => {
                        let mut store = OpIR::new(OpKind::StoreVar);
                        store.var = Some(slot.clone());
                        store.args = Some(vec![value]);
                        self.push(store, Some(pos));
                        return Ok(());
                    }
                    Some(InlineTarget::Cell(cell)) => {
                        self.runtime_call(RuntimeFn::CellSet, [cell.clone(), value], Some(pos));
                        return Ok(());
                    }
                    Some(InlineTarget::Home) => return self.store_callable_name(name, value, pos),
                    None => {}
                }
                if let Some(module) = self.module.clone() {
                    self.store_source_name(&module, name, value, Some(pos));
                } else {
                    return self.store_callable_name(name, value, pos);
                }
            }
            Place::Attribute {
                object,
                attr,
                receiver,
            } => {
                self.receiver_field(receiver, attr);
                let mut store = OpIR::new(OpKind::SetAttrGenericObj);
                store.s_value = Some(attr.to_owned());
                store.args = Some(vec![object, value]);
                self.effect(store, Some(pos));
            }
            Place::Subscript { object, key } => {
                self.emit_effect(OpKind::StoreIndex, [object, key, value], Some(pos));
            }
        }
        Ok(())
    }

    fn assignment_name(&self, target: NodeId) -> Lowered<&'t str> {
        let Node::Name {
            id: name,
            ctx: Ctx::Store,
        } = self.tree.node(target)
        else {
            return Err(BodyRefusal::Statement);
        };
        if molt_discovery::lexical::reserved_name_write(name, Ctx::Store).is_some() {
            return Err(BodyRefusal::ReservedNameWrite);
        }
        Ok(name)
    }

    fn if_statement(
        &mut self,
        test: NodeId,
        body: &[NodeId],
        orelse: &[NodeId],
        pos: Position,
    ) -> Lowered<StatementExit> {
        let truth = self.condition(test)?;
        self.begin_if(truth.name, Some(pos));
        let entry = self.homes.clone();
        let then_exit = self.branch(body, pos)?;
        let mut taken = std::mem::replace(&mut self.homes, entry);
        self.homes.resize(self.slots.len(), Home::MaybeUnbound);
        let mut else_exit = StatementExit::Normal;
        if !orelse.is_empty() {
            self.push(OpIR::new(OpKind::Else), Some(pos));
            else_exit = self.branch(orelse, pos)?;
        }
        self.push(OpIR::new(OpKind::EndIf), Some(pos));
        if then_exit == StatementExit::Normal {
            if else_exit == StatementExit::Normal {
                self.join_homes(&taken);
            } else {
                taken.resize(self.slots.len(), Home::MaybeUnbound);
                self.homes = taken;
            }
        }
        Ok(
            if then_exit != StatementExit::Normal && else_exit != StatementExit::Normal {
                StatementExit::ReturningBranches
            } else {
                StatementExit::Normal
            },
        )
    }

    fn branch(&mut self, statements: &[NodeId], pos: Position) -> Lowered<StatementExit> {
        let mut exit = StatementExit::Normal;
        for &stmt in statements {
            if exit != StatementExit::Normal {
                break;
            }
            exit = self.statement(stmt)?;
            if exit == StatementExit::Return {
                continue;
            }
            self.forward_exception(self.exception_label, Some(pos));
        }
        Ok(exit)
    }

    fn condition(&mut self, id: NodeId) -> Lowered<Operand> {
        Ok(self.select(id, Demand::Condition)?.result)
    }

    fn select(&mut self, id: NodeId, demand: Demand) -> Lowered<Selection> {
        let pos = self.tree.position(id);
        match self.tree.node(id) {
            Node::Compare {
                left,
                ops,
                comparators,
            } if demand == Demand::Condition => {
                return Ok(Selection {
                    result: self.comparison(*left, ops, comparators, demand, pos)?,
                    observed: None,
                });
            }
            Node::BoolOp { op, values }
                if demand != Demand::Tested || self.target >= TargetMinor::Py314 =>
            {
                return self.boolean(*op, values, demand, pos);
            }
            Node::IfExp { test, body, orelse } if demand != Demand::Tested => {
                let condition = self.condition(*test)?;
                self.begin_if(condition.name, pos);
                let entry = self.homes.clone();
                let taken = self.select(*body, demand)?;
                let taken_homes = std::mem::replace(&mut self.homes, entry);
                self.homes.resize(self.slots.len(), Home::MaybeUnbound);
                self.push(OpIR::new(OpKind::Else), pos);
                let other = self.select(*orelse, demand)?;
                self.join_homes(&taken_homes);
                return Ok(self.join_selection(taken, other, pos));
            }
            Node::UnaryOp {
                op: UnaryOp::Not,
                operand,
            } if demand == Demand::Condition => {
                let truth = self.condition(*operand)?;
                let result = self.emit_value(OpKind::Not, [truth.name], pos);
                return Ok(Selection {
                    result: Operand::owned(result),
                    observed: None,
                });
            }
            _ => {}
        }
        // A comparison, conditional expression or pre-3.14 nested BoolOp
        // used as a tested value must finish before its value is retested.
        let value = self.captured_expression(id)?;
        if demand == Demand::Value {
            return Ok(Selection {
                result: value,
                observed: None,
            });
        }
        let truth = Operand::owned(self.emit_value(OpKind::Bool, [value.name.clone()], pos));
        Ok(if demand == Demand::Condition {
            Selection {
                result: truth,
                observed: None,
            }
        } else {
            Selection {
                result: value,
                observed: Some(truth),
            }
        })
    }

    fn boolean(
        &mut self,
        op: BoolOp,
        values: &[NodeId],
        demand: Demand,
        pos: Option<Position>,
    ) -> Lowered<Selection> {
        let (&last, prefix) = values.split_last().ok_or(BodyRefusal::Expression)?;
        let mut stops = Vec::with_capacity(prefix.len());
        let test = if demand == Demand::Condition {
            Demand::Condition
        } else {
            Demand::Tested
        };
        let mut first_stop = None;
        for &operand in prefix {
            let mut selected = self.select(operand, test)?;
            // Expressions can assign but cannot delete a fast local.
            // Only writes through the first operand dominate every exit.
            first_stop.get_or_insert_with(|| self.homes.clone());
            let truth = selected
                .observed
                .as_ref()
                .unwrap_or(&selected.result)
                .name
                .clone();
            let stop = match op {
                BoolOp::And => self.emit_value(OpKind::Not, [truth], pos),
                BoolOp::Or => truth,
            };
            self.begin_if(stop, pos);
            if demand == Demand::Value {
                selected.observed = None;
            }
            stops.push(selected);
            self.push(OpIR::new(OpKind::Else), pos);
        }
        let mut result = self.select(last, demand)?;
        if let Some(stopped) = first_stop {
            self.join_homes(&stopped);
        }
        for stopped in stops.into_iter().rev() {
            result = self.join_selection(stopped, result, pos);
        }
        Ok(result)
    }

    fn join_selection(
        &mut self,
        yes: Selection,
        no: Selection,
        pos: Option<Position>,
    ) -> Selection {
        self.push(OpIR::new(OpKind::EndIf), pos);
        let mut join = |a: Operand, b: Operand| Operand {
            borrows: a.borrows || b.borrows,
            ..Operand::owned(self.emit_value(OpKind::Phi, [a.name, b.name], None))
        };
        Selection {
            result: join(yes.result, no.result),
            observed: match (yes.observed, no.observed) {
                (Some(a), Some(b)) => Some(join(a, b)),
                (None, None) => None,
                _ => unreachable!("both arms have the same demand"),
            },
        }
    }

    // A comparison chain leaves the first false object on the stack, or
    // the final comparison. Conditional jumps consume the truth test once.
    fn comparison(
        &mut self,
        left: NodeId,
        operators: &[CmpOp],
        comparators: &[NodeId],
        demand: Demand,
        pos: Option<Position>,
    ) -> Lowered<Operand> {
        let mut lhs = self.captured_expression(left)?.name;
        let mut stops = Vec::with_capacity(operators.len().saturating_sub(1));
        let mut first_stop: Option<Vec<Home>> = None;
        for (i, (operator, &right)) in operators.iter().zip(comparators).enumerate() {
            let rhs = self.captured_expression(right)?.name;
            let last = i + 1 == operators.len();
            if last {
                let compared = self.compare_pair(*operator, lhs, rhs, pos);
                let mut result = if demand == Demand::Condition {
                    Operand::owned(self.emit_value(OpKind::Bool, [compared.name], pos))
                } else {
                    compared
                };
                if let Some(homes) = first_stop {
                    self.join_homes(&homes);
                }
                for stop in stops.into_iter().rev() {
                    self.push(OpIR::new(OpKind::EndIf), pos);
                    result =
                        Operand::owned(self.emit_value(OpKind::Phi, [stop, result.name], None));
                }
                return Ok(result);
            }
            let compared = self.compare_pair(*operator, lhs, rhs.clone(), pos);
            first_stop.get_or_insert_with(|| self.homes.clone());
            let truth = self.emit_value(OpKind::Bool, [compared.name.clone()], pos);
            let stop = self.emit_value(OpKind::Not, [truth.clone()], pos);
            self.begin_if(stop, pos);
            stops.push(if demand == Demand::Condition {
                truth
            } else {
                compared.name
            });
            self.push(OpIR::new(OpKind::Else), pos);
            lhs = rhs;
        }
        Err(BodyRefusal::Expression)
    }

    fn compare_pair(
        &mut self,
        operator: CmpOp,
        lhs: String,
        rhs: String,
        pos: Option<Position>,
    ) -> Operand {
        let (kind, reversed, inverted) = match operator {
            CmpOp::Eq => (OpKind::Eq, false, false),
            CmpOp::NotEq => (OpKind::Ne, false, false),
            CmpOp::Lt => (OpKind::Lt, false, false),
            CmpOp::LtE => (OpKind::Le, false, false),
            CmpOp::Gt => (OpKind::Gt, false, false),
            CmpOp::GtE => (OpKind::Ge, false, false),
            CmpOp::Is => (OpKind::Is, false, false),
            CmpOp::IsNot => (OpKind::Is, false, true),
            CmpOp::In => (OpKind::Contains, true, false),
            CmpOp::NotIn => (OpKind::Contains, true, true),
        };
        let mut op = OpIR::new(kind);
        op.args = Some(if reversed {
            vec![rhs, lhs]
        } else {
            vec![lhs, rhs]
        });
        let compared = self.value(op, pos);
        if inverted {
            let mut negate = OpIR::new(OpKind::Not);
            negate.args = Some(vec![compared.name]);
            self.value(negate, pos)
        } else {
            compared
        }
    }

    // All operands that can outlive a callback use a capture site. A
    // discarded expression has no consumer. A direct return acquires
    // its own reference in exit before unwinding the lexical regions.
    fn captured_expression(&mut self, id: NodeId) -> Lowered<Operand> {
        let value = self.expression(id)?;
        self.capture(value, id)
    }

    fn capture(&mut self, value: Operand, id: NodeId) -> Lowered<Operand> {
        if value.home.is_none() {
            return Ok(value);
        }
        self.captures.push(CaptureSite {
            read: self.tree.source_key(id),
            alias: self.ops.len(),
            uses: Vec::new(),
        });
        let mut alias = OpIR::new(OpKind::BindingAlias);
        alias.args = Some(vec![value.name]);
        Ok(Operand {
            borrows: true,
            ..self.value(alias, self.tree.position(id))
        })
    }

    fn expression(&mut self, id: NodeId) -> Lowered<Operand> {
        let lowered = self.expression_node(id);
        self.note_refusal(id, &lowered);
        lowered
    }

    fn load_free_cell(&mut self, name: &str, cell: String, pos: Option<Position>) -> Operand {
        let value = Operand::owned(self.runtime_call(RuntimeFn::CellGet, [cell], pos));
        self.check_binding(
            &value,
            BuiltinExc::NameError,
            &format!(
                "cannot access free variable '{name}' where it is not associated with a value in enclosing scope"
            ),
            pos,
        );
        value
    }

    fn read_name(&mut self, id: NodeId, name: &str) -> Lowered<Operand> {
        let pos = self.tree.position(id);
        match self.inline_target(name) {
            Some(InlineTarget::Local(slot)) => {
                let mut load = OpIR::new(OpKind::LoadVar);
                load.var = Some(slot.clone());
                return Ok(self.value(load, pos));
            }
            Some(InlineTarget::Cell(cell)) => {
                let value =
                    Operand::owned(self.runtime_call(RuntimeFn::CellGet, [cell.clone()], pos));
                self.check_local(&value, name, pos);
                return Ok(value);
            }
            None if !self.inline_slots.is_empty() && self.class_namespace.is_some() => {
                // Class locals are visible in the outer iterable only.
                if let Some(cell) = self.binding_cell(name, pos) {
                    return Ok(self.load_free_cell(name, cell, pos));
                }
                let module = self.module.clone().expect("class activation");
                return self.load_module_global(module, name, pos);
            }
            _ => {}
        }
        if self.inline_target(name).is_none()
            && let Some((_, value)) = self.type_names.iter().rev().find(|(key, _)| key == name)
        {
            return Ok(Operand::owned(value.clone()));
        }
        if let Some(module) = self.module.clone() {
            return self.load_source_name(module, name, pos);
        }
        if self.evaluating_type && self.inline_target(name).is_none() {
            let active = self.value(OpIR::new(OpKind::ConstNone), None).name;
            let free = self.binding_cell(name, pos);
            if let Some(cell) = self.binding_cell(molt_discovery::symtable::CLASS_MAPPING_CELL, pos)
            {
                let mapping = self.runtime_call(RuntimeFn::CellGet, [cell], pos);
                return self.lookup_class_mapping(mapping, active, name, free, pos);
            }
            if let Some(cell) = free {
                return Ok(self.load_free_cell(name, cell, pos));
            }
            return self.load_module_global(active, name, pos);
        }
        // A generic definition captures its parameters from the implicit
        // parameter scope. The code object's free-variable layout records
        // that scope even when it has no standalone source statement.
        if matches!(self.callable_storage(name), Some(Storage::Global))
            && let Some(cell) = self.binding_cell(name, pos)
        {
            return Ok(self.load_free_cell(name, cell, pos));
        }
        let slot = match self.callable_storage(name) {
            Some(Storage::Fast) | None if self.slots.contains_key(name) => self.slots[name],
            Some(Storage::Global) => {
                // The active compiled frame supplies globals and captured builtins.
                let active = self.value(OpIR::new(OpKind::ConstNone), None).name;
                return self.load_module_global(active, name, pos);
            }
            Some(Storage::Cell(owner)) => {
                let cell = self
                    .binding_cell(name, pos)
                    .ok_or(BodyRefusal::NonParameterRead)?;
                return Ok(self.cell_value(name, owner, cell, pos));
            }
            Some(Storage::Fast) if self.stateful.is_none() => self.local_slot(name),
            _ => return Err(BodyRefusal::NonParameterRead),
        };
        if let Some(frame) = &self.stateful {
            return Ok(self.load_task_local(name, frame.lexical_offsets[slot], pos));
        }
        self.reads.push(self.tree.source_key(id));
        Ok(self.load_local(slot, name, pos))
    }

    fn load_local(&mut self, slot: usize, name: &str, pos: Option<Position>) -> Operand {
        let value = match self.homes[slot] {
            Home::Entry if !self.writable_frame => self.operands[slot].clone(),
            // Every reaching store published a view. Let SSA place the
            // loop and branch joins. A writer or an exceptional predecessor
            // instead requires the live home, including its missing sentinel.
            Home::Bound | Home::Stored(_) if !self.writable_frame => {
                let mut load = OpIR::new(OpKind::LoadVar);
                load.var = Some(Self::transport_name(slot));
                self.value(load, pos).name
            }
            _ => {
                let mut load = OpIR::new(OpKind::FrameHomeLoad);
                load.value = Some(slot as i64);
                self.value(load, pos).name
            }
        };
        let view = Operand {
            name: value,
            home: Some(slot),
            borrows: false,
        };
        // Lexical resolution alone cannot prove that a store ran.
        if self.writable_frame || self.homes[slot] == Home::MaybeUnbound {
            self.check_local(&view, name, pos);
        }
        view
    }

    fn expression_node(&mut self, id: NodeId) -> Lowered<Operand> {
        let pos = self.tree.position(id);
        match self.tree.node(id) {
            Node::Name {
                id: name,
                ctx: Ctx::Load,
            } => self.read_name(id, name),
            Node::Await { value } if self.stateful.is_some() => self.await_task(*value, pos),
            Node::Yield { value } if self.stateful.is_some() => self.yield_task(*value, pos),
            Node::YieldFrom { value } if self.stateful.is_some() => {
                self.delegate_task(*value, pos.ok_or(BodyRefusal::Expression)?)
            }
            Node::Constant { value } => Ok(self.literal(value, pos)),
            Node::BinOp { left, op, right } => {
                let (kind, _) = molt_ir::binary_operator_kinds!(Operator, op);
                let lhs = self.captured_expression(*left)?;
                let rhs = self.captured_expression(*right)?;
                Ok(Operand::owned(self.emit_value(
                    kind,
                    [lhs.name, rhs.name],
                    pos,
                )))
            }
            Node::IfExp { .. } | Node::BoolOp { .. } => Ok(self.select(id, Demand::Value)?.result),
            Node::Compare {
                left,
                ops,
                comparators,
            } => self.comparison(*left, ops, comparators, Demand::Value, pos),
            Node::UnaryOp { op, operand } => {
                let value = self.captured_expression(*operand)?;
                let kind = match op {
                    UnaryOp::Not => OpKind::Not,
                    UnaryOp::UAdd => OpKind::Pos,
                    UnaryOp::USub => OpKind::Neg,
                    UnaryOp::Invert => OpKind::Invert,
                };
                Ok(Operand::owned(self.emit_value(kind, [value.name], pos)))
            }
            Node::Slice { lower, upper, step } => {
                let mut component = |expr| match expr {
                    Some(id) => self.captured_expression(id),
                    None => Ok(self.literal(&Constant::None, pos)),
                };
                let parts = [
                    component(*lower)?.name,
                    component(*upper)?.name,
                    component(*step)?.name,
                ];
                Ok(Operand::owned(self.emit_value(
                    OpKind::SliceNew,
                    parts,
                    pos,
                )))
            }
            Node::Subscript {
                value,
                slice,
                ctx: Ctx::Load,
            } if matches!(self.tree.node(*slice), Node::Slice { step: None, .. }) => {
                let Node::Slice { lower, upper, .. } = self.tree.node(*slice) else {
                    unreachable!()
                };
                let receiver = self.captured_expression(*value)?;
                let mut bound = |expr| match expr {
                    Some(site) => self.captured_expression(site),
                    None => Ok(self.literal(&Constant::None, pos)),
                };
                let start = bound(*lower)?;
                let stop = bound(*upper)?;
                Ok(Operand::owned(self.emit_value(
                    OpKind::Slice,
                    [receiver.name, start.name, stop.name],
                    pos,
                )))
            }
            Node::Attribute { ctx: Ctx::Load, .. } | Node::Subscript { ctx: Ctx::Load, .. } => {
                let place = self.place(id)?;
                self.read_place(id, &place)
            }
            Node::NamedExpr { target, value } if self.callable_scope.is_some() => {
                let name = self.assignment_name(*target)?;
                let result = self.captured_expression(*value)?;
                self.store_callable_name(
                    name,
                    result.name.clone(),
                    pos.ok_or(BodyRefusal::Expression)?,
                )?;
                Ok(result)
            }
            Node::GeneratorExp { .. } | Node::Lambda { .. } => self
                .emit_callable(id)?
                .map(Operand::owned)
                .ok_or(BodyRefusal::DeclarationLayout),
            Node::ListComp { .. } | Node::SetComp { .. } | Node::DictComp { .. }
                if self.callable_scope.is_some()
                    || self.class_namespace.is_some()
                    || self.evaluating_type =>
            {
                self.comprehension(id)
            }
            Node::JoinedStr { values } => self.joined_string(values, pos),
            Node::TemplateStr { values } => {
                let mut operands = Vec::with_capacity(values.len() + 1);
                operands.push(self.syntax_member(SyntaxMember::Template, pos));
                for &item in values {
                    operands.push(self.expression(item)?.name);
                }
                Ok(self.source_call(operands, None, pos))
            }
            Node::Interpolation {
                value,
                text,
                conversion,
                format_spec,
            } => {
                let value = self.captured_expression(*value)?.name;
                let expression = self.string(text);
                let convert = match conversion {
                    ConversionFlag::None => self.value(OpIR::new(OpKind::ConstNone), pos).name,
                    ConversionFlag::Str => self.string("s"),
                    ConversionFlag::Repr => self.string("r"),
                    ConversionFlag::Ascii => self.string("a"),
                };
                let spec = self.format_spec(*format_spec, pos)?.name;
                let constructor = self.syntax_member(SyntaxMember::Interpolation, pos);
                Ok(self.source_call(
                    vec![constructor, value, expression, convert, spec],
                    None,
                    pos,
                ))
            }
            Node::Tuple { ctx: Ctx::Load, .. }
                if self.source.tuple_constants().at(id).is_some() =>
            {
                self.load_tuple(id, pos).map(Operand::owned)
            }
            Node::Tuple {
                elts,
                ctx: Ctx::Load,
            }
            | Node::List {
                elts,
                ctx: Ctx::Load,
            }
            | Node::Set { elts } => {
                let (kind, hint) = match self.tree.node(id) {
                    Node::Tuple { .. } => (OpKind::TupleNew, "tuple"),
                    Node::List { .. } => (OpKind::ListNew, "list"),
                    _ => (OpKind::SetNew, "set"),
                };
                self.sequence_display(kind, hint, elts, None, pos)
            }
            Node::Dict { keys, values } => self.dict_display(keys, values, pos),
            Node::Call {
                func,
                args,
                keywords,
            } => self.call(id, *func, args, keywords, pos),
            _ => Err(BodyRefusal::Expression),
        }
    }

    // Build a flat prefix before the first expansion. A large display
    // starts empty so that user hashing and iteration run at the same point
    // as CPython's starunpack_helper_impl.
    fn sequence_display(
        &mut self,
        kind: OpKind,
        hint: &str,
        elts: &[NodeId],
        trailing: Option<String>,
        pos: Option<Position>,
    ) -> Lowered<Operand> {
        let prefix = if elts.len() > STACK_USE_GUIDELINE {
            0
        } else {
            elts.iter()
                .position(|&elt| matches!(self.tree.node(elt), Node::Starred { .. }))
                .unwrap_or(elts.len())
        };
        let mut operands = Vec::with_capacity(prefix);
        for &elt in &elts[..prefix] {
            operands.push(self.captured_expression(elt)?.name);
        }
        if prefix == elts.len() {
            operands.extend(trailing);
            return Ok(self.collection(kind, hint, operands, pos));
        }
        let (collection, add, extend) = if kind == OpKind::SetNew {
            (
                self.collection(kind, hint, operands, pos),
                OpKind::SetAdd,
                OpKind::SetUpdate,
            )
        } else {
            (
                self.collection(OpKind::ListNew, "list", operands, pos),
                OpKind::ListAppend,
                OpKind::ListExtend,
            )
        };
        for &elt in &elts[prefix..] {
            let (kind, value) = match self.tree.node(elt) {
                Node::Starred { value, .. } => (extend, *value),
                _ => (add, elt),
            };
            let item = self.captured_expression(value)?;
            self.emit_effect(kind, [collection.name.clone(), item.name], pos);
        }
        if let Some(item) = trailing {
            self.emit_effect(add, [collection.name.clone(), item], pos);
        }
        if kind == OpKind::TupleNew {
            Ok(Operand::owned(self.emit_value(
                OpKind::TupleFromList,
                [collection.name],
                pos,
            )))
        } else {
            Ok(collection)
        }
    }

    fn dict_display(
        &mut self,
        keys: &[Option<NodeId>],
        values: &[NodeId],
        pos: Option<Position>,
    ) -> Lowered<Operand> {
        let mut result: Option<Operand> = None;
        let mut start = 0;
        while start < keys.len() {
            if keys[start].is_none() {
                let target = result.get_or_insert_with(|| {
                    self.collection(OpKind::DictNew, "dict", Vec::new(), pos)
                });
                let source = self.captured_expression(values[start])?;
                self.emit_effect(OpKind::DictUnpack, [target.name.clone(), source.name], pos);
                start += 1;
                continue;
            }
            // codegen_dict flushes the run including the entry following
            // an over-limit prefix. Evaluate a short run before hashing.
            let mut end = start + 1;
            while end < keys.len()
                && keys[end].is_some()
                && 2 * (end - start - 1) <= STACK_USE_GUIDELINE
            {
                end += 1;
            }
            let large = 2 * (end - start) > STACK_USE_GUIDELINE;
            let mut pairs = Vec::new();
            let incremental =
                large.then(|| self.collection(OpKind::DictNew, "dict", Vec::new(), pos));
            for i in start..end {
                let key = self.captured_expression(keys[i].expect("explicit dictionary key"))?;
                let value = self.captured_expression(values[i])?;
                if let Some(dict) = &incremental {
                    self.emit_effect(
                        OpKind::DictSet,
                        [dict.name.clone(), key.name, value.name],
                        pos,
                    );
                } else {
                    pairs.extend([key.name, value.name]);
                }
            }
            let part =
                incremental.unwrap_or_else(|| self.collection(OpKind::DictNew, "dict", pairs, pos));
            if let Some(dict) = &result {
                self.emit_effect(OpKind::DictUnpack, [dict.name.clone(), part.name], pos);
            } else {
                result = Some(part);
            }
            start = end;
        }
        Ok(result.unwrap_or_else(|| self.collection(OpKind::DictNew, "dict", Vec::new(), pos)))
    }

    fn collection(
        &mut self,
        kind: OpKind,
        hint: &str,
        operands: Vec<String>,
        pos: Option<Position>,
    ) -> Operand {
        let mut op = OpIR::new(kind);
        op.args = Some(operands);
        op.type_hint = Some(hint.into());
        self.value(op, pos)
    }

    fn format_spec(&mut self, spec: Option<NodeId>, pos: Option<Position>) -> Lowered<Operand> {
        match spec {
            None => Ok(self.literal(&Constant::Str("".into()), pos)),
            Some(spec) => match self.tree.node(spec) {
                Node::JoinedStr { values } => self.joined_string(values, pos),
                _ => Err(BodyRefusal::Expression),
            },
        }
    }

    fn syntax_member(&mut self, role: SyntaxMember, pos: Option<Position>) -> String {
        let (module, name) = role.binding();
        let slot = self.boxed_module_slot(module);
        let provider = self.runtime_call(RuntimeFn::ModuleEnsure, [slot], pos);
        let member = self.string(name);
        self.emit_value(OpKind::ModuleGetAttr, [provider, member], pos)
    }

    fn joined_string(&mut self, segments: &[NodeId], pos: Option<Position>) -> Lowered<Operand> {
        let mut parts = Vec::with_capacity(segments.len());
        for segment in segments {
            let part = match self.tree.node(*segment) {
                Node::Constant {
                    value: lit @ Constant::Str(_),
                } => self.literal(lit, pos),
                Node::FormattedValue {
                    value,
                    conversion,
                    format_spec,
                } => {
                    let kind = match conversion {
                        ConversionFlag::None => None,
                        ConversionFlag::Str => Some(OpKind::StrFromObj),
                        ConversionFlag::Repr => Some(OpKind::ReprFromObj),
                        ConversionFlag::Ascii => Some(OpKind::AsciiFromObj),
                    };
                    let mut obj = self.captured_expression(*value)?.name;
                    // 3.12 FORMAT_VALUE converts after the spec. 3.13 split
                    // CONVERT_VALUE out before the nested spec expressions.
                    if let Some(kind) = kind
                        && self.target >= TargetMinor::Py313
                    {
                        obj = self.emit_value(kind, [obj], pos);
                    }
                    let spec = self.format_spec(*format_spec, pos)?;
                    if let Some(kind) = kind
                        && self.target == TargetMinor::Py312
                    {
                        obj = self.emit_value(kind, [obj], pos);
                    }
                    let mut op = OpIR::new(OpKind::StringFormat);
                    op.args = Some(vec![obj, spec.name]);
                    self.value(op, pos)
                }
                _ => return Err(BodyRefusal::Expression),
            };
            parts.push(part);
        }
        if parts.len() == 1 {
            return Ok(parts.pop().expect("one format segment"));
        }
        let sep = self.literal(&Constant::Str("".into()), pos);
        if parts.is_empty() {
            return Ok(sep);
        }
        let items = self.collection(
            OpKind::TupleNew,
            "tuple",
            parts.into_iter().map(|part| part.name).collect(),
            pos,
        );
        let mut join = OpIR::new(OpKind::StringJoin);
        join.args = Some(vec![sep.name, items.name]);
        Ok(self.value(join, pos))
    }

    fn call_builder(&mut self, form: CallArgumentForm, pos: Option<Position>) -> CallBuilder {
        let mut op = OpIR::new(OpKind::CallargsNew);
        op.s_value = form.wire_token().map(str::to_owned);
        CallBuilder {
            name: self.value(op, pos).name,
            form,
        }
    }

    fn prepare_method(
        &mut self,
        [callable, receiver]: [String; 2],
        pos: Option<Position>,
    ) -> PreparedCall {
        // The load's second result may be the null sentinel, which is
        // never an object slot. Consume it before any operand can suspend.
        let builder = self.call_builder(CallArgumentForm::Stack, pos);
        self.emit_effect(
            OpKind::CallargsPushMethodReceiver,
            [builder.name.clone(), receiver],
            pos,
        );
        PreparedCall { callable, builder }
    }

    fn builder_call(
        &mut self,
        target: BuilderTarget,
        args: &[NodeId],
        keywords: &[NodeId],
        pos: Option<Position>,
    ) -> Lowered<Operand> {
        use molt_codegen_abi::object_lifecycle::TYPE_TAG_TUPLE;
        use molt_discovery::call_arguments::{Step, steps};
        let (callable, mut builder) = match target {
            BuilderTarget::Expanded(callable) => (callable, None),
            BuilderTarget::Method(prepared) => (prepared.callable, Some(prepared.builder)),
        };
        let mut values = Vec::with_capacity(args.len() + keywords.len());
        for step in steps(self.tree, args, keywords) {
            let (kind, index, key) = match step {
                Step::Evaluate(id) => {
                    values.push(self.captured_expression(id)?.name);
                    continue;
                }
                Step::Positional(index) => (OpKind::CallargsPushPos, index, None),
                Step::Named(index, name) => (OpKind::CallargsPushKw, index, Some(name)),
                Step::KeywordStar(index) => (OpKind::CallargsExpandKwstar, index, None),
                Step::Star {
                    index,
                    materialize_tuple,
                } => {
                    if materialize_tuple {
                        let tag = self.int(TYPE_TAG_TUPLE);
                        let constructor = self.emit_value(OpKind::BuiltinType, [tag], pos);
                        let iterable = std::mem::take(&mut values[index]);
                        values[index] =
                            self.emit_value(OpKind::CallFunc, [constructor, iterable], pos);
                    }
                    (OpKind::CallargsExpandStar, index, None)
                }
            };
            // Allocate at the first push. On a failed merge the mapping
            // retires before the older operands still awaiting expansion.
            let handle = builder
                .get_or_insert_with(|| self.call_builder(CallArgumentForm::Expanded, pos))
                .name
                .clone();
            let value = std::mem::take(&mut values[index]);
            if let Some(name) = key {
                let name = self.string(name);
                self.emit_value(kind, [handle, name, value], pos);
            } else {
                self.emit_value(kind, [handle, value], pos);
            }
        }
        Ok(self.finish_call(
            PreparedCall {
                callable,
                builder: builder.expect("expanded calls have operands"),
            },
            pos,
        ))
    }

    fn finish_call(&mut self, prepared: PreparedCall, pos: Option<Position>) -> Operand {
        let mut call = OpIR::new(OpKind::CallBind);
        call.args = Some(vec![prepared.callable, prepared.builder.name]);
        call.cold_mut().argument_custody = Some(vec![
            prepared.builder.form.callable_custody(),
            ParameterCustody::Transferred,
        ]);
        self.value(call, pos)
    }

    fn call(
        &mut self,
        id: NodeId,
        func: NodeId,
        args: &[NodeId],
        keywords: &[NodeId],
        pos: Option<Position>,
    ) -> Lowered<Operand> {
        if molt_discovery::call_arguments::expanded(
            self.tree,
            func,
            args,
            keywords,
            self.source.module_imports(),
        ) {
            let callable = self.captured_expression(func)?.name;
            return self.builder_call(BuilderTarget::Expanded(callable), args, keywords, pos);
        }
        let tree = self.tree;
        if keywords.is_empty()
            && let Some(result) = self.specialized_call(func, args, pos)?
        {
            return Ok(result);
        }
        let Node::Attribute {
            value,
            attr,
            ctx: Ctx::Load,
        } = tree.node(func)
        else {
            return self.dynamic_source_call(Some(id), func, args, keywords, pos);
        };
        // LoadMethod cannot carry acquisition requirements. Keep the
        // bound object and its capabilities on the ordinary attribute load.
        if !simpleir_runtime_attribute_requirements(attr).is_empty() {
            return self.dynamic_source_call(None, func, args, keywords, pos);
        }
        let receiver = self.captured_expression(*value)?;
        let pair = self.load_method(OpKind::LoadMethod, receiver.name, attr, tree.position(func));
        if self.stateful.is_some() && self.source.method_arguments_suspend(func) {
            let prepared = self.prepare_method(pair, pos);
            return self.builder_call(BuilderTarget::Method(prepared), args, keywords, pos);
        }
        let mut operands = Vec::from(pair);
        for arg in args {
            operands.push(self.captured_expression(*arg)?.name);
        }
        let names = self.keyword_operands(keywords, &mut operands)?;
        Ok(self.call_loaded(operands, names, pos))
    }

    fn load_method(
        &mut self,
        kind: OpKind,
        receiver: String,
        attr: &str,
        pos: Option<Position>,
    ) -> [String; 2] {
        let mut load = OpIR::new(kind);
        load.args = Some(vec![receiver]);
        load.s_value = Some(attr.to_owned());
        let pair = [self.temp(), self.temp()];
        load.var = Some(pair[0].clone());
        load.out = Some(pair[1].clone());
        self.effect(load, pos);
        pair
    }

    fn call_loaded(
        &mut self,
        operands: Vec<String>,
        names: Option<KeywordNames>,
        pos: Option<Position>,
    ) -> Operand {
        let mut call = OpIR::new(OpKind::CallLoadedMethod);
        call.cold_mut().keyword_names = names;
        call.cold_mut().argument_custody =
            Some(vec![ParameterCustody::Transferred; operands.len()]);
        call.args = Some(operands);
        self.value(call, pos)
    }

    fn keyword_operands(
        &mut self,
        keywords: &[NodeId],
        operands: &mut Vec<String>,
    ) -> Lowered<Option<KeywordNames>> {
        if keywords.is_empty() {
            return Ok(None);
        }
        let mut names = Vec::with_capacity(keywords.len());
        for &keyword in keywords {
            let Node::Keyword {
                arg: Some(name),
                value,
            } = self.tree.node(keyword)
            else {
                return Err(BodyRefusal::CallBinding);
            };
            names.push(name.to_string());
            operands.push(self.captured_expression(*value)?.name);
        }
        let names = KeywordNames(names);
        if !names.is_well_formed() {
            return Err(BodyRefusal::CallBinding);
        }
        Ok(Some(names))
    }

    fn literal(&mut self, value: &Constant, pos: Option<Position>) -> Operand {
        let op = match value {
            Constant::None => OpIR::new(OpKind::ConstNone),
            Constant::Ellipsis => OpIR::new(OpKind::ConstEllipsis),
            Constant::False | Constant::True => {
                let mut op = OpIR::new(OpKind::ConstBool);
                op.value = Some(i64::from(matches!(value, Constant::True)));
                op
            }
            Constant::Int(n) => {
                if let Some(small) = n
                    .as_i64()
                    .filter(|n| (IntRange::INLINE.lo..=IntRange::INLINE.hi).contains(n))
                {
                    let mut op = OpIR::new(OpKind::Const);
                    op.value = Some(small);
                    op
                } else {
                    let mut op = OpIR::new(OpKind::ConstBigint);
                    op.bytes = Some(match n {
                        molt_discovery::value::PyInt::Small(value) => {
                            molt_ir::literal_payload::integer_literal_bytes(i128::from(*value))
                        }
                        molt_discovery::value::PyInt::Big(value) => value.to_signed_bytes_be(),
                    });
                    op
                }
            }
            Constant::Float(value) => {
                let mut op = OpIR::new(OpKind::ConstFloat);
                op.cold_mut().f_value = Some(*value);
                op
            }
            Constant::Complex(real, imag) => {
                let real = self.literal(&Constant::Float(*real), pos);
                let imag = self.literal(&Constant::Float(*imag), pos);
                let has_imag = self.literal(&Constant::True, pos);
                let mut op = OpIR::new(OpKind::ComplexFromObj);
                op.args = Some(vec![real.name, imag.name, has_imag.name]);
                op
            }
            Constant::Str(text) => {
                let mut op = OpIR::new(OpKind::ConstStr);
                if let Some(text) = text.as_utf8() {
                    op.s_value = Some(text.to_owned());
                } else {
                    op.bytes = Some(text.as_surrogatepass_bytes().to_vec());
                }
                op
            }
            Constant::Bytes(bytes) => {
                let mut op = OpIR::new(OpKind::ConstBytes);
                op.bytes = Some(bytes.to_vec());
                op
            }
        };
        self.value(op, pos)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn bodies(text: &str, minor: u8) -> CallableBodies {
        let target = TargetMinor::from_minor(minor).unwrap();
        let program = ProgramSource::parse(text, target).unwrap();
        lower_callable_bodies(
            &program,
            &ModuleInitializerInput {
                module: "test",
                symbol: "pyinit.test",
                filename: "test.py",
                invocation: ModuleInvocation::Script,
                code_symbols: &BTreeMap::new(),
                imports: ModuleImportPolicy {
                    fixed_rows: &BTreeMap::new(),
                    hook: ImportHook::ObserveFrame,
                },
                global_layout: &[],
                frame_locals_may_be_written: false,
            },
        )
    }

    fn refused(lowered: &CallableBodies, cause: BodyRefusal) -> usize {
        lowered
            .refused
            .iter()
            .filter(|row| row.cause == cause)
            .count()
    }

    #[test]
    fn dead_literal_after_returning_branches_is_not_emitted() {
        let lowered = bodies(
            "def dead(x):\n if x: return 1\n else: return 2\n dead_local = 3\ndef complete(x):\n if x: return 1\n else: return 2\n",
            15,
        );
        assert_eq!(lowered.admitted.len(), 2);
        let dead = lowered
            .admitted
            .iter()
            .find(|row| row.owner.line == 1)
            .unwrap();
        assert_eq!(dead.locals, ["dead_local"]);
        assert!(
            !dead
                .ops
                .iter()
                .any(|row| row.op.kind == OpKind::Const && row.op.value == Some(3))
        );
    }

    #[test]
    fn protected_acquisition_and_method_calls_keep_their_target_admission_contract() {
        let lowered = bodies(
            "def read(x): return x.__dict__\ndef invoke(x): return x.getattr('value')\ndef safe(x): return x.render()\n",
            15,
        );
        assert_eq!(lowered.admitted.len(), 3);
        for body in &lowered.admitted {
            let protected = body.owner.line != 3;
            assert_eq!(
                body.ops
                    .iter()
                    .any(|row| row.op.runtime_requirement_bits != 0),
                protected
            );
            let encoded = serde_json::to_value(&body.ops).unwrap();
            assert_eq!(
                encoded
                    .as_array()
                    .unwrap()
                    .iter()
                    .any(|row| row.get("runtime_requirement_bits").is_some()),
                protected
            );
        }
    }

    #[test]
    fn descriptor_lookup_precedes_argument_callbacks_and_transfers_both_pair_words() {
        let body = bodies(
            "f = lambda obj, arg: obj.m(\n    arg.value(), flag=arg.x\n)\n",
            15,
        )
        .admitted
        .pop()
        .unwrap();
        let ops = body.ops.iter().map(|site| &site.op).collect::<Vec<_>>();
        let loads = ops
            .iter()
            .filter(|op| op.kind == OpKind::LoadMethod)
            .collect::<Vec<_>>();
        assert_eq!(loads.len(), 2);
        let outer = loads[0];
        assert_eq!(outer.s_value.as_deref(), Some("m"));
        assert_eq!(outer.source_line, Some(1));
        assert_eq!(
            body.ops
                .iter()
                .find(|s| std::ptr::eq(&s.op, *outer))
                .unwrap()
                .end_line,
            Some(1)
        );
        let calls = ops
            .iter()
            .filter(|op| op.kind == OpKind::CallLoadedMethod)
            .collect::<Vec<_>>();
        let names = |op: &OpIR| op.args.clone().unwrap();
        assert_eq!(
            names(calls[0]),
            [loads[1].var.clone().unwrap(), loads[1].out.clone().unwrap()]
        );
        let outer_args = names(calls[1]);
        assert_eq!(
            &outer_args[..3],
            &[
                outer.var.clone().unwrap(),
                outer.out.clone().unwrap(),
                calls[0].out.clone().unwrap()
            ]
        );
        assert_eq!(calls[1].cold().keyword_names.as_ref().unwrap().0, ["flag"]);
        assert_eq!(
            calls[1].cold().argument_custody,
            Some(vec![ParameterCustody::Transferred; 4])
        );
        assert_eq!(calls[1].source_line, Some(1));
        let call_index = ops
            .iter()
            .position(|op| std::ptr::eq(*op, *calls[1]))
            .unwrap();
        assert_eq!(body.ops[call_index].end_line, Some(3));
        assert_eq!(
            ops[call_index + 1].exception_edge,
            Some(ExceptionEdgeKind::Origin)
        );
        assert_eq!(ops[call_index + 1].value, Some(1));
        assert_eq!(ops[1].value, Some(2));
        assert_eq!(
            ops.iter()
                .filter(|op| op.kind == OpKind::RetVoid && op.unwind)
                .count(),
            2
        );
    }

    #[test]
    fn edits_at_identical_owner_coordinates_replace_or_withdraw_entire_body() {
        let first = bodies("def pick(x):\n    return x.one()\n", 13)
            .admitted
            .pop()
            .unwrap();
        let next = bodies("def pick(x):\n    return x.two()\n", 15)
            .admitted
            .pop()
            .unwrap();
        assert_eq!(first.owner, next.owner);
        assert_eq!(first.ops[0].op.value, Some(1));
        assert_eq!(next.ops[0].op.value, Some((1i64 << 32) + 1));
        assert_eq!(
            first
                .ops
                .iter()
                .find(|x| x.op.kind == OpKind::LoadMethod)
                .unwrap()
                .op
                .s_value
                .as_deref(),
            Some("one")
        );
        assert_eq!(
            next.ops
                .iter()
                .find(|x| x.op.kind == OpKind::LoadMethod)
                .unwrap()
                .op
                .s_value
                .as_deref(),
            Some("two")
        );
        let global = bodies("def pick(x):\n    return a.two()\n", 15);
        assert_eq!(global.admitted[0].owner, next.owner);
        // A free variable cannot be lowered as a lookup on the module.
        let captured = bodies(
            "def outer(a):\n    def pick(x):\n        return a.two()\n    return pick\n",
            15,
        );
        assert_eq!(refused(&captured, BodyRefusal::Closure), 2);
    }

    #[test]
    fn source_literal_code_points_reach_the_validated_string_wire() {
        let lowered = bodies(
            r#"def f(): return ("\ud800", "�", "\ud83d\ude00", "\U0001f600", r"\ud800", f"\udfff{1}\ufffd")"#,
            15,
        );
        let [body] = lowered.admitted.as_slice() else {
            panic!("literal body was refused: {:?}", lowered.refused);
        };
        let bytes: Vec<&[u8]> = body
            .ops
            .iter()
            .filter(|site| site.op.kind == OpKind::ConstStr)
            .map(|site| {
                molt_ir::literal_payload::LiteralPayload::from_simple(&site.op)
                    .unwrap()
                    .as_bytes()
            })
            .collect();
        assert_eq!(
            bytes,
            [
                b"\xed\xa0\x80".as_slice(),
                "�".as_bytes(),
                b"\xed\xa0\xbd\xed\xb8\x80",
                "😀".as_bytes(),
                br"\ud800",
                b"\xed\xbf\xbf",
                b"",
                "�".as_bytes(),
                b"",
            ]
        );
    }

    #[test]
    fn conditional_local_reads_keep_the_admitted_frame_layout_and_callback_order() {
        let body = bodies(
            "def choose(left, right, fallback):\n    chosen = left\n    if chosen == right:\n        return chosen\n    return fallback\n",
            15,
        ).admitted.pop().unwrap();
        assert_eq!(body.locals, ["chosen"]);
        let kinds: Vec<_> = body.ops.iter().map(|row| row.op.kind).collect();
        let store = kinds
            .iter()
            .position(|kind| *kind == OpKind::StoreVar)
            .unwrap();
        assert_eq!(body.ops[store - 1].op.kind, OpKind::FrameHomeStore);
        let variable = body.ops[store].op.var.as_ref().unwrap();
        assert_eq!(
            body.ops[store].op.args.as_ref().unwrap().first(),
            body.ops[store - 1].op.out.as_ref()
        );
        let equal = kinds.iter().position(|kind| *kind == OpKind::Eq).unwrap();
        let truth = kinds.iter().position(|kind| *kind == OpKind::Bool).unwrap();
        assert_eq!(
            body.ops[equal + 1].op.exception_edge,
            Some(ExceptionEdgeKind::Origin)
        );
        assert_eq!(
            body.ops[truth + 1].op.exception_edge,
            Some(ExceptionEdgeKind::Origin)
        );
        assert!(equal < truth);
        for index in [equal, truth] {
            let row = &body.ops[index];
            assert_eq!(
                (
                    row.op.source_line,
                    row.end_line,
                    row.op.col_offset,
                    row.op.end_col_offset
                ),
                (Some(3), Some(3), Some(7), Some(22))
            );
        }
        // The RHS is captured before publishing the home. StoreVar only
        // forwards its view. The comparison can call Python with both reads.
        let uses = [(store - 1, 0), (equal, 0), (equal, 1)];
        assert_eq!(body.captures.len(), uses.len());
        for (site, (operation, argument)) in body.captures.iter().zip(uses) {
            let alias = &body.ops[site.alias].op;
            assert_eq!(alias.kind, OpKind::BindingAlias);
            assert_eq!(site.uses, [(operation, argument)]);
            assert_eq!(
                alias.out.as_ref(),
                body.ops[operation].op.args.as_ref().unwrap().get(argument)
            );
        }
        assert_eq!(
            body.ops
                .iter()
                .filter(
                    |row| row.op.kind == OpKind::LoadVar && row.op.var.as_ref() == Some(variable)
                )
                .count(),
            2
        );
        assert_eq!(
            body.ops[0].op.value,
            Some(
                FrameShape {
                    homes: 4,
                    descending: true
                }
                .entry_value()
            )
        );
    }

    #[test]
    fn conditional_returns_preserve_truth_exceptions_and_name_result_custody() {
        let body = bodies(
            "def choose(v0, other):\n    if v0:\n        return other\n    return v0\n",
            15,
        )
        .admitted
        .pop()
        .unwrap();
        let ops = &body.ops;
        assert_eq!(ops[2].op.out.as_deref(), Some("v1"));
        let truth = ops.iter().position(|s| s.op.kind == OpKind::Bool).unwrap();
        assert_eq!(
            ops[truth + 1].op.exception_edge,
            Some(ExceptionEdgeKind::Origin)
        );
        assert_eq!(ops[truth + 2].op.kind, OpKind::If);
        let returns: Vec<_> = ops
            .iter()
            .enumerate()
            .filter(|(_, s)| s.op.kind == OpKind::Ret)
            .collect();
        assert_eq!(returns.len(), 2);
        for (index, item) in returns {
            assert_eq!(ops[index - 1].op.kind, OpKind::TraceExit);
            assert_eq!(ops[index - 2].op.kind, OpKind::BindingAlias);
            assert_eq!(
                item.op.args.as_ref().unwrap().first(),
                ops[index - 2].op.out.as_ref()
            );
        }
    }

    /// A conditional expression of two parameter reads joins two captures the
    /// frontend may remove, which leaves a phi of frame views. The return
    /// captures the phi with an alias that is not removable, so `ret` never
    /// reads a view after `trace_exit` (the defect: drop insertion refused
    /// `return left if flag else right`).
    #[test]
    fn a_returned_join_of_parameter_reads_is_captured_before_trace_exit() {
        for source in [
            "def choose(flag, left, right):\n    return left if flag else right\n",
            "choose = lambda flag, left, right: left if flag else right\n",
        ] {
            let body = bodies(source, 15).admitted.pop().unwrap();
            let ops = &body.ops;
            let ret = ops.iter().rposition(|s| s.op.kind == OpKind::Ret).unwrap();
            assert_eq!(ops[ret - 1].op.kind, OpKind::TraceExit, "{source}");
            let alias = &ops[ret - 2].op;
            assert_eq!(alias.kind, OpKind::BindingAlias, "{source}");
            let phi = ops.iter().position(|s| s.op.kind == OpKind::Phi).unwrap();
            assert_eq!(
                alias.args.as_ref().unwrap().first(),
                ops[phi].op.out.as_ref(),
                "{source}"
            );
            assert_eq!(
                ops[ret].op.args.as_ref().unwrap().first(),
                alias.out.as_ref()
            );
            assert!(
                body.captures.iter().all(|site| site.alias != ret - 2),
                "the return's capture must not be removable: {source}"
            );
        }
    }
}
