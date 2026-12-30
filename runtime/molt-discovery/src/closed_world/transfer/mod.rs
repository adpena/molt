//! The unit transfer (`rsolve.core.design.md` 5.7): evaluate one unit's SSA
//! values and expressions under a premise.
//!
//! This slice evaluates a module body's global name reads: the value each
//! read can see (its identities), whether it may be unbound, and whether a
//! callback may have replaced it since it was written (`_resolve_name` in
//! `python_binding_flow.py`).
//!
//! An effect point of the graph is where code *may* run. Whether it does is
//! decided here: an import whose modules are all canonical, or an import from
//! the compiler's intrinsic namespace, runs no user code, so it neither
//! clobbers memory variables nor invalidates canonical members. Activity
//! depends on which members are invalid before the point, which depends on
//! earlier active points, so it is solved to a fixpoint; it only grows.
//!
//! This module holds the evaluator's state, its construction and solve
//! loop, and the module-level queries ([`ModuleEvaluation`]). The
//! evaluator's transfer functions live in submodules: `activity` (effect
//! activity and taint), `values` (SSA values, loops, name reads),
//! `expressions`, `calls` (operands and call sites), `call_shapes` (a
//! call's result), `operations` (subscripts, stores, truth tests,
//! reflective builtins) and `classes` (class and function results).

mod activity;
mod call_shapes;
mod calls;
mod classes;
pub(crate) mod creation;
mod expressions;
mod operations;
mod values;

use crate::SourceKind;
use crate::string_set::{SetPremises, StringSet};
use std::collections::{HashMap, HashSet};

use crate::catalog_generated::{
    ALL_INTRINSIC_CALLABLE_IDENTITIES, ElementProtocol, IMPORT_MACHINERY_CALL_IDENTITIES,
    INERT_ALIAS_OWNER_IDENTITIES, INTRINSIC_ACQUISITION_IDENTITIES, LOCALS_READER_CALL_IDENTITIES,
    NAMESPACE_READER_CALL_IDENTITIES, NATIVE_SELECTOR_CONSTRUCTORS,
    OPTIONAL_INTRINSIC_ACQUISITION_IDENTITIES, OTHER_IDENTITY, SOURCE_CALLABLE_IDENTITIES,
    TargetProperty, UNBOUND_IDENTITY, USER_CALLABLE_IDENTITIES, builtin_shape,
    canonical_import_identity, canonical_member_identities, compiler_intrinsic_callable,
    intrinsic_attribute_read, intrinsic_callable_identity, intrinsic_namespace_entry_read,
    intrinsic_target_property,
};
use crate::closed_world::cfg::{
    BlockId, EffectKind, Event, ImportSlot, Terminator, Var, WriteSource, globals_keyed_call,
};
use crate::closed_world::premise::{CallbackWritable, PolicyReadLog, PolicyReader};
use crate::closed_world::scan::{CompilerImport, is_compiler_intrinsics_module};
use crate::closed_world::scope::{ScopeId, ScopeKind, Storage};
use crate::closed_world::ssa::{EventRef, ValueDef, ValueId};
use crate::closed_world::table::ModuleTable;
use crate::effects_generated::PythonEffectMask;
use crate::facts::builtin_shapes::{
    Argument, ArgumentSet, builtin_call_shape, builtin_method_call_shape,
};
use crate::facts::effects;
use crate::facts::result::{Deferred, DemandPhase, ResultId, Results};
use crate::symbol::LocalSymbol;
pub use creation::{ImportedValue, SourceCreation, is_creation_hook};
use molt_python_identity::{IdentityMask, MemberMask, PythonIdentity, PythonMember};

/// No effects (`NO_EFFECTS`).
const NO_EFFECTS: PythonEffectMask = 0;

/// The boundary of an `await`, `yield` or `yield from`.
const SUSPENSION_EFFECTS: PythonEffectMask =
    crate::effects_generated::PYTHON_EFFECT_EXECUTES_ARBITRARY_PYTHON
        | crate::effects_generated::PYTHON_EFFECT_SUSPENDS
        | crate::effects_generated::PYTHON_EFFECT_RAISES;

/// A member read's own boundary (`READS_OBJECT_STATE | RAISES`).
const MEMBER_READ_EFFECTS: PythonEffectMask =
    crate::effects_generated::PYTHON_EFFECT_READS_OBJECT_STATE
        | crate::effects_generated::PYTHON_EFFECT_RAISES;
use crate::facts::truth::FactLookup;
use crate::tree::{Constant, Ctx, Node, NodeId, SourceKey, Tree};

/// What a unit's transfer assumes besides its source.
pub struct UnitPolicy<'p> {
    /// Which module globals a callback may rebind.
    pub callback: &'p CallbackWritable,
    /// Standard imports yield their canonical modules (`standard_imports_are_canonical`).
    pub canonical_imports: bool,
    /// Module prefixes whose provider a redirect may replace.
    pub noncanonical_imports: &'p [String],
    /// Canonical members code anywhere in the graph writes: what a callback
    /// may change (`callback_member_writes`).
    pub callback_member_writes: MemberMask,
    /// Canonical members a graph writer may have changed before the module
    /// starts (`entry_invalid_members`).
    pub entry_invalid_members: MemberMask,
    /// Exact intrinsic identities whose normal return is None in the selected runtime.
    pub normal_none_intrinsics: IdentityMask,
    /// Whether another module writes this module's `__builtins__`.
    pub foreign_writes_builtins: bool,
    /// The target Python minor (major 3).
    pub target_minor: u8,
    /// The target `sys.platform`, when the build fixes it.
    pub target_sys_platform: Option<&'p str>,
    /// What the globals hold before the first statement.
    pub entry: UnitEntry<'p>,
    /// Molt prepares a class with no bases or keywords natively
    /// (`PythonClassPreparation.MOLT_NATIVE`).
    pub native_class_preparation: bool,
    /// The proven string each named parameter (an `Arg` node) of the scanned
    /// activation receives (`activation_argument_values`, a source-owned
    /// scan's `source_arguments`).
    pub activation_arguments: &'p [(NodeId, Box<str>)],
    /// Whether code elsewhere may run a function with another globals
    /// mapping (`code_rebinding`).
    pub code_rebinding: CodeRebinding<'p>,
}

/// Who wrote the source of a module. The build evaluates a function of the
/// pinned library to predict a text, and never a function of a program
/// (`docs/design/rust_compiler_pipeline.md`, "Text that a call evaluates").
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SourceOrigin {
    /// A listed file of the pinned CPython library, admitted by its digest.
    PinnedLibrary,
    /// Every other source.
    Program,
}

/// The globals a unit's first statement finds.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum UnitEntry<'p> {
    /// A new module namespace, with the `__name__` of a known import.
    Module {
        imported_as: Option<&'p str>,
        origin: SourceOrigin,
    },
    /// A mapping the caller passes to `eval` or `exec`. Each name may be bound
    /// or not, to any value, `__builtins__` included.
    PassedGlobals,
}

impl UnitEntry<'_> {
    /// A program's module entered under a name the build does not know.
    pub const MODULE: Self = Self::Module {
        imported_as: None,
        origin: SourceOrigin::Program,
    };

    pub fn origin(self) -> SourceOrigin {
        match self {
            Self::Module { origin, .. } => origin,
            Self::PassedGlobals => SourceOrigin::Program,
        }
    }
}

#[derive(PartialEq, Eq)]
enum UnitEntryInputs {
    Module(Option<Box<str>>, SourceOrigin),
    PassedGlobals,
}

impl UnitEntryInputs {
    fn holds_under(&self, entry: UnitEntry<'_>) -> bool {
        match (self, entry) {
            (
                Self::Module(name, written),
                UnitEntry::Module {
                    imported_as,
                    origin,
                },
            ) => name.as_deref() == imported_as && *written == origin,
            (Self::PassedGlobals, UnitEntry::PassedGlobals) => true,
            _ => false,
        }
    }
}

impl From<UnitEntry<'_>> for UnitEntryInputs {
    fn from(entry: UnitEntry<'_>) -> Self {
        match entry {
            UnitEntry::Module {
                imported_as,
                origin,
            } => Self::Module(imported_as.map(Into::into), origin),
            UnitEntry::PassedGlobals => Self::PassedGlobals,
        }
    }
}

/// Non-callback premises of a local solve. Preserve all exact inputs. The
/// callback premise, the feature-dependent results and the graph's member
/// writes can change under a validated read certificate.
#[derive(PartialEq, Eq)]
pub(super) struct UnitPolicyInputs {
    canonical_imports: bool,
    noncanonical_imports: Vec<String>,
    callback_member_writes: MemberMask,
    entry_invalid_members: MemberMask,
    normal_none_intrinsics: IdentityMask,
    foreign_writes_builtins: bool,
    target_minor: u8,
    target_sys_platform: Option<String>,
    entry: UnitEntryInputs,
    native_class_preparation: bool,
    activation_arguments: Vec<(NodeId, Box<str>)>,
    code_rebinding: CodeRebindingInputs,
}

#[derive(PartialEq, Eq)]
enum CodeRebindingInputs {
    Closed,
    Possible(Option<Vec<SourceKey>>),
}

impl UnitPolicyInputs {
    pub(super) fn observed(
        policy: &UnitPolicy<'_>,
        reads: &crate::closed_world::premise::PolicyReads,
    ) -> Self {
        let mut inputs = Self::from(policy);
        inputs.normal_none_intrinsics &= reads.normal_results();
        inputs.callback_member_writes &= reads.member_reads();
        inputs.entry_invalid_members &= reads.member_reads();
        inputs
    }

    pub(super) fn holds_under(
        &self,
        policy: &UnitPolicy<'_>,
        reads: &crate::closed_world::premise::PolicyReads,
    ) -> bool {
        let code_rebinding_holds = match (&self.code_rebinding, policy.code_rebinding) {
            (CodeRebindingInputs::Closed, CodeRebinding::Closed) => true,
            (
                CodeRebindingInputs::Possible(prior),
                CodeRebinding::Possible {
                    opaque_activation_sources,
                },
            ) => prior.as_deref() == opaque_activation_sources,
            _ => false,
        };
        // Compare only the bits the reads consulted. Either side may hold
        // the full premise: an observation masks its own copy already.
        let members = reads.member_reads();
        let results = reads.normal_results();
        self.canonical_imports == policy.canonical_imports
            && self.noncanonical_imports == policy.noncanonical_imports
            && self.callback_member_writes & members == policy.callback_member_writes & members
            && self.entry_invalid_members & members == policy.entry_invalid_members & members
            && self.normal_none_intrinsics & results == policy.normal_none_intrinsics & results
            && self.foreign_writes_builtins == policy.foreign_writes_builtins
            && self.target_minor == policy.target_minor
            && self.target_sys_platform.as_deref() == policy.target_sys_platform
            && self.entry.holds_under(policy.entry)
            && self.native_class_preparation == policy.native_class_preparation
            && self.activation_arguments == policy.activation_arguments
            && code_rebinding_holds
    }
}

impl From<&UnitPolicy<'_>> for UnitPolicyInputs {
    fn from(policy: &UnitPolicy<'_>) -> Self {
        let UnitPolicy {
            callback: _,
            canonical_imports,
            noncanonical_imports,
            callback_member_writes,
            entry_invalid_members,
            normal_none_intrinsics,
            foreign_writes_builtins,
            target_minor,
            target_sys_platform,
            entry,
            native_class_preparation,
            activation_arguments,
            code_rebinding,
        } = *policy;
        let code_rebinding = match code_rebinding {
            CodeRebinding::Closed => CodeRebindingInputs::Closed,
            CodeRebinding::Possible {
                opaque_activation_sources,
            } => {
                CodeRebindingInputs::Possible(opaque_activation_sources.map(<[SourceKey]>::to_vec))
            }
        };
        Self {
            canonical_imports,
            noncanonical_imports: noncanonical_imports.to_vec(),
            callback_member_writes,
            entry_invalid_members,
            normal_none_intrinsics,
            foreign_writes_builtins,
            target_minor,
            target_sys_platform: target_sys_platform.map(str::to_owned),
            entry: entry.into(),
            native_class_preparation,
            activation_arguments: activation_arguments.to_vec(),
            code_rebinding,
        }
    }
}

/// The `code_rebinding` premise: when code may rebind a function's globals,
/// an activation whose lexical group is opaque looks its globals up in an
/// unknown mapping (`_name_uses_activation_namespace`).
#[derive(Clone, Copy, Debug)]
pub enum CodeRebinding<'p> {
    /// No code rebinds a function's globals.
    Closed,
    /// Code may; `opaque_activation_sources` says which activations are
    /// opaque (`None`: every activation).
    Possible {
        opaque_activation_sources: Option<&'p [SourceKey]>,
    },
}

/// What a module body knows about one global name read.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct NameFact {
    pub node: NodeId,
    pub identities: IdentityMask,
    /// A callback may have rebound the name since it was last written.
    pub invalidated: bool,
    /// Some binding (not only the builtins fallback) may answer the read.
    pub bound: bool,
}

/// A value's identities, its static result, and whether no callback ran
/// since it was written.
#[derive(Clone, Copy, PartialEq, Eq)]
struct Resolution {
    identities: IdentityMask,
    result: ResultId,
    /// No callback that may rebind the name ran since it was written.
    clean: bool,
    /// No star import ran since it was written (an import-system write of
    /// any module global, whatever callbacks may do).
    star_clean: bool,
}

/// A callback boundary absent from the reaching-bindings graph.
#[derive(Clone, Default)]
struct InitializerBlock {
    entry: bool,
    first_event: Option<u32>,
    continuation: bool,
}

impl InitializerBlock {
    fn has_boundary(&self) -> bool {
        self.first_event.is_some() || self.continuation
    }
}

struct InitializerBoundaries {
    blocks: Vec<InitializerBlock>,
    nested: Vec<ScopeId>,
}

impl InitializerBoundaries {
    fn admits_call(&self, at: EventRef) -> bool {
        let block = &self.blocks[at.block.index()];
        !block.entry && block.first_event.is_none_or(|index| at.index <= index)
    }
}

/// `_CallSemantics`: what invoking a call does beside its normal result.
struct CallSemantics {
    fact: Fact,
    invocation_effects: PythonEffectMask,
    /// The invocation's effects as its operands see them (a method that
    /// stores no argument does not publish them by writing its receiver).
    argument_effects: PythonEffectMask,
    specialization_valid: bool,
    /// Releasing the evaluated callee temporary cannot run Python.
    callee_release_safe: bool,
    /// The operands the result or receiver retains: their release runs no
    /// Python.
    retained: ArgumentSet,
    /// `None` keeps generic-call exposure of every operand; a set projects
    /// only the operand protocols a proven callee runs.
    protocol: Option<ArgumentSet>,
    /// The operands a proven callee stores where an opaque consumer may
    /// reach them.
    escape: ArgumentSet,
    deferred: Vec<Deferred>,
    /// The value is a projection of its own, not a source call
    /// (`source_result_projected`).
    projected: bool,
}

impl CallSemantics {
    /// A call whose invocation and operands see `effects`, with generic
    /// operand exposure.
    fn of(fact: Fact, effects: PythonEffectMask) -> Self {
        Self {
            fact,
            invocation_effects: effects,
            argument_effects: effects,
            specialization_valid: false,
            callee_release_safe: false,
            retained: ArgumentSet::EMPTY,
            protocol: None,
            escape: ArgumentSet::EMPTY,
            deferred: Vec::new(),
            projected: false,
        }
    }
}

/// Deferred executions a call records for its operands that depend on the
/// unit's premise: generic exposure when the activation of a function in
/// `group` (the proven source callee's origins) is opaque, the call/formal
/// graph's ownership otherwise (`_activation_group_is_opaque`).
#[derive(Clone)]
struct GuardedRows {
    group: Vec<SourceKey>,
    opaque: Vec<Deferred>,
    owned: Vec<Deferred>,
}

impl GuardedRows {
    /// An ordinary call and an implicit decorator application hand their
    /// operands to the same formal slots. Only a complete group of source
    /// functions can replace the opaque exposure at this boundary.
    fn activation_group(results: &Results, callee: Fact) -> Option<Vec<SourceKey>> {
        if callee.identities != PythonIdentity::USER_FUNCTION.mask() {
            return None;
        }
        let origins = results.keys(results.get(callee.result).source_origins);
        (!origins.is_empty()
            && origins.iter().all(|origin| {
                matches!(
                    origin.kind,
                    SourceKind::FunctionDef | SourceKind::AsyncFunctionDef | SourceKind::Lambda
                )
            }))
        .then(|| origins.to_vec())
    }
}

/// One class statement's creation and the inputs it was made from.
#[derive(Clone)]
struct ClassCreation {
    captures: Vec<Resolution>,
    operands: Vec<(IdentityMask, ResultId)>,
    tainted: bool,
    result: ResultId,
    records: Vec<Deferred>,
    /// The creation runs no Python (`plain_creation`: its effects are
    /// `ALLOCATES | RAISES`, otherwise they add `EXECUTES_ARBITRARY_PYTHON`).
    plain: bool,
}

/// A call's evaluated operands (`_eval_call_arguments`).
struct CallArguments {
    effects: PythonEffectMask,
    /// Each operand's result, widened where a later step may publish it.
    results: Vec<ResultId>,
    /// Whether each operand crossed such a boundary.
    crossed: Vec<bool>,
}

/// The module namespace escapes (`DeferredExecution(module, "escape")`).
fn module_escape(tree: &Tree) -> Deferred {
    Deferred {
        source: tree.source_key(Tree::ROOT),
        phase: DemandPhase::Escape,
        argument_call: None,
    }
}

/// Whether `identities` is exactly one shape builtin
/// (`BUILTIN_SHAPE_IDENTITIES`).
fn exact_builtin_shape(identities: IdentityMask) -> bool {
    PythonIdentity::ALL
        .into_iter()
        .find(|identity| identity.mask() == identities)
        .and_then(builtin_shape)
        .is_some()
}

/// Whether a call copies its one operand into a new builtin container.
fn copies_operand(identities: IdentityMask) -> bool {
    use crate::catalog_generated::BuiltinShape;
    PythonIdentity::ALL
        .into_iter()
        .find(|identity| identity.mask() == identities)
        .and_then(builtin_shape)
        .is_some_and(|shape| {
            matches!(
                shape,
                BuiltinShape::Tuple
                    | BuiltinShape::List
                    | BuiltinShape::Set
                    | BuiltinShape::Frozenset
                    | BuiltinShape::Dict
            )
        })
}

/// The node an event names.
fn event_node(event: &Event) -> NodeId {
    match event {
        Event::Read { node, .. }
        | Event::Write { node, .. }
        | Event::Delete { node, .. }
        | Event::Effect { node, .. }
        | Event::Define { node } => *node,
    }
}

/// `PythonIterationFact.from_result(...).deferred_execution`: iterating
/// `iterable` runs the iteration protocol of its origins and resumes the
/// values it may resume; an escaped module stays escaped.
fn iteration_rows(results: &Results, iterable: ResultId, asynchronous: bool) -> Vec<Deferred> {
    let data = results.get(iterable);
    let phase = if asynchronous {
        DemandPhase::AsyncIterate
    } else {
        DemandPhase::Iterate
    };
    let mut rows: Vec<Deferred> = results
        .keys(data.source_origins)
        .iter()
        .map(|&source| Deferred {
            source,
            phase,
            argument_call: None,
        })
        .collect();
    rows.extend(
        results
            .deferred_set(data.deferred)
            .iter()
            .filter(|reference| {
                matches!(reference.phase, DemandPhase::Resume | DemandPhase::Escape)
            })
            .map(|reference| Deferred {
                source: reference.source,
                phase: if reference.source.kind == SourceKind::Module {
                    DemandPhase::Escape
                } else {
                    phase
                },
                argument_call: None,
            }),
    );
    rows
}

/// `_attribute_dispatch`: a member lookup on `owner` runs the descriptor
/// hooks of its source origins; its escaped deferred values keep their
/// conservative dispatch at `effects`.
fn attribute_dispatch(
    results: &mut Results,
    owner: ResultId,
    effects: PythonEffectMask,
) -> Vec<Deferred> {
    let mut fields = results.fields_of(owner);
    fields.source_origins = results.empty_keys;
    fields.exposed_source_origins = results.empty_keys;
    let legacy = results.make(fields);
    let mut refs = crate::closed_world::deferred::operand_dispatch(
        results,
        effects,
        &[legacy],
        true,
        DemandPhase::Protocol,
    );
    refs.extend(
        results
            .keys(results.get(owner).source_origins)
            .iter()
            .map(|&source| Deferred {
                source,
                phase: DemandPhase::Descriptor,
                argument_call: None,
            }),
    );
    refs
}

/// The loads `binding_held` admits as held by their binding.
#[derive(Clone, Copy, PartialEq, Eq)]
enum BindingRead {
    /// `_plain_load`: a name or constant, which runs no Python.
    PlainLoad,
    /// `_binding_read`: also an attribute of such a read, or a tuple
    /// display of them (the caller proves no Python ran).
    Owned,
}

impl BindingRead {
    fn admits(self, tree: &Tree, node: NodeId) -> bool {
        match (self, tree.node(node)) {
            (_, Node::Name { .. } | Node::Constant { .. }) => true,
            (Self::Owned, Node::Attribute { value, .. }) => self.admits(tree, *value),
            (Self::Owned, Node::Tuple { elts, .. }) => {
                elts.iter().all(|&element| self.admits(tree, element))
            }
            _ => false,
        }
    }
}

/// What an expression evaluates to: identities and static result.
#[derive(Clone, Copy)]
struct Fact {
    identities: IdentityMask,
    result: ResultId,
    /// What evaluating the expression may do (`_ExpressionResult.effects`),
    /// its operands' evaluation included.
    effects: PythonEffectMask,
}

/// The child facts `Results::expression` reads (`fact_result`).
struct Children<'e, 'a> {
    evaluator: &'e mut Evaluator<'a>,
}

impl FactLookup for Children<'_, '_> {
    fn fact(&mut self, results: &mut Results, node: NodeId) -> Option<ResultId> {
        // The expression being evaluated is not yet a fact of its own.
        if self.evaluator.tree.node(node).is_expr() && !self.evaluator.evaluating.contains(&node) {
            Some(self.evaluator.expression(results, node).result)
        } else {
            None
        }
    }
}

/// A generator expression body's element, which its static result reads.
struct Yielded<'e, 'a> {
    body: &'e mut Evaluator<'a>,
    elt: NodeId,
}

impl FactLookup for Yielded<'_, '_> {
    fn fact(&mut self, results: &mut Results, node: NodeId) -> Option<ResultId> {
        (node == self.elt).then(|| self.body.expression(results, node).result)
    }
}

/// Which canonical members may have changed at a program point.
#[derive(Clone, Copy)]
struct InvalidMembers {
    maybe: MemberMask,
    definitely: MemberMask,
}

struct Evaluator<'a> {
    tree: &'a Tree,
    table: &'a ModuleTable,
    policy: &'a UnitPolicy<'a>,
    callback: PolicyReader<'a>,
    solved: SolvedScope,
}

/// The part of a scope evaluation that remains valid after its caller's
/// borrowed policy and input views leave scope.
#[derive(Clone)]
struct SolvedScope {
    scope: ScopeId,
    // ValueId is dense, and solve_values visits every value in the scope.
    memo: Vec<Option<Resolution>>,
    expressions: HashMap<NodeId, Fact>,
    /// Expressions whose evaluation is under way.
    evaluating: std::collections::HashSet<NodeId>,
    reads: HashMap<NodeId, (EventRef, Var, ValueId)>,
    /// Per block: whether a callback may have run before the block starts.
    tainted: Vec<bool>,
    /// Effect points proven to run user code (grows to a fixpoint).
    active: HashMap<EventRef, bool>,
    /// The module or another module may bind `__builtins__`.
    builtins_rebindable: bool,
    /// Reads a class definition makes of the enclosing scope's bindings for
    /// its body (`cfg::ModuleGraphs::build`), by (class statement, storage identity).
    captures: HashMap<(NodeId, Var), ValueId>,
    /// Per own cell: the events where a nested definition captures it
    /// (`cell_exposed`), built on first use.
    capture_points: HashMap<Var, Vec<EventRef>>,
    /// Per block: the blocks a path from its end reaches, built on first use.
    reach: HashMap<BlockId, Vec<bool>>,
    /// For a class body: the enclosing bindings it starts from.
    entries: HashMap<Var, Resolution>,
    /// This body executes immediately with the initializer's globals mapping.
    initializer_globals: bool,
    /// For a class body: whether a callback may have run before it starts.
    entry_tainted: bool,
    /// Per block: whether a callback may have run in this body before the
    /// block starts (a class namespace is fresh at the body's entry).
    tainted_local: Vec<bool>,
    /// For a class body: its namespace comes from an unproven `__prepare__`
    /// (`dynamic_class_namespace`), so every lookup it owns may call.
    dynamic_namespace: bool,
    /// The class body names a reader of its own namespace.
    reflects_class_namespace: bool,
    /// Decorated definitions and calls that wrap their operand and run no code.
    inert_wrappers: std::collections::BTreeSet<NodeId>,
    /// Conversion sites whose solved operand rules out Python dispatch
    /// and a finalizer when the temporary reference is released.
    inert_truth_conversions: HashSet<EventRef>,
    /// For a function body: each parameter's default, evaluated where the
    /// function is defined.
    parameter_defaults: HashMap<NodeId, Fact>,
    /// For a generator expression body: the first iterable, which its
    /// definer evaluates and passes as the implicit argument `.0`.
    enclosing_facts: HashMap<NodeId, Fact>,
    /// `inherited_source_classes` once this body has settled.
    inherited_classes: Option<HashMap<NodeId, Option<SourceCreation>>>,
    /// Whether this body's values have settled enough to create its
    /// classes (`class_result`).
    classes_final: bool,
    /// The class object each class statement of this scope created, with
    /// the inputs it was created from and what its creation records
    /// (`class_result`): a round whose inputs agree reuses it.
    class_results: HashMap<NodeId, ClassCreation>,
    /// The creation facts of each class an enclosing scope defines
    /// (`PythonSourceClass.plain_metaclass`), decided by its definer.
    source_classes: HashMap<NodeId, Option<SourceCreation>>,
    /// The creation facts of each class this scope defines, once settled.
    creations: HashMap<NodeId, Option<SourceCreation>>,
    /// The bindings of this scope's reached statements, once settled.
    writes: Option<std::sync::Arc<creation::ScopeWrites>>,
    /// What this scope is now deciding: a branch test or a bound value may
    /// ask for the same fact again, and that proves nothing.
    solving: creation::Solving,
    /// For a class body: each captured global's later module bindings, which
    /// a function defined in the body may also see on activation.
    outer_futures: HashMap<LocalSymbol, Resolution>,
    /// The source elements this scope's reads project (`source_elements`).
    elements: HashMap<SourceKey, SourceElement>,
    /// The member selections this scope's evaluation publishes
    /// (`_publish_source_attribute`): per site, each member name with the
    /// receivers' source origins.
    attributes: HashMap<SourceKey, std::collections::BTreeMap<Box<str>, Vec<SourceKey>>>,
    runtime_values: HashSet<(SourceKey, RuntimeValue)>,
    /// The member facts of each class statement this scope (or a class body
    /// it created) executed.
    classes: HashMap<SourceKey, SourceClass>,
    /// The calls of source callables this scope's evaluation makes
    /// (`source_calls`), joined per site.
    calls: HashMap<SourceKey, SourceCall>,
    /// The member name and the selecting attribute of each call this scope
    /// dispatches by name, and its call row (`publish_member_call`).
    member_calls: HashMap<SourceKey, (Box<str>, SourceKey, Vec<SourceKey>)>,
    /// Each exact `super` call's classes (`super_classes`).
    supers: HashMap<SourceKey, Vec<SourceKey>>,
    member_call_rows: HashMap<SourceKey, SourceCall>,
    /// Each `await` or `yield from` of a source value, with that value's
    /// origins (`source_completions`).
    completions: HashMap<SourceKey, Vec<SourceKey>>,
    /// The deferred executions each statement and expression of this
    /// scope records (`PythonStatementFact`/`PythonExpressionFact`
    /// `.deferred_execution`): an expression's own, and the operation
    /// executions a statement's evaluation records.
    deferred_rows: HashMap<NodeId, Vec<crate::facts::result::Deferred>>,
    /// The deferred values every class-namespace store of this class body
    /// published (`_Scope.escaped_deferred`).
    class_escapes: Vec<Deferred>,
    /// The premise-dependent rows each call records (`GuardedRows`).
    guarded_rows: HashMap<NodeId, Vec<GuardedRows>>,
    /// The iteration fact rows of each loop this scope runs, by its `for`
    /// statement or comprehension clause (`PythonIterationFact`).
    iteration_rows: HashMap<NodeId, Vec<Deferred>>,
}

impl std::ops::Deref for Evaluator<'_> {
    type Target = SolvedScope;
    fn deref(&self) -> &Self::Target {
        &self.solved
    }
}

impl std::ops::DerefMut for Evaluator<'_> {
    fn deref_mut(&mut self) -> &mut Self::Target {
        &mut self.solved
    }
}

/// The module body's global name reads, in source order.
///
/// Requires: `table` was built from `tree`. Ensures: one fact per read event
/// of a module-scope global.
pub fn module_name_facts(
    tree: &Tree,
    table: &ModuleTable,
    policy: &UnitPolicy<'_>,
) -> Vec<NameFact> {
    let (mut evaluator, mut results) = Evaluator::solved_module(tree, table, policy);
    let graph = &table.graphs[ScopeId::MODULE.index()];
    let mut facts = Vec::new();
    for (at, value) in &graph.ssa().reads {
        let Event::Read { var, .. } = event(table, ScopeId::MODULE, *at) else {
            continue;
        };
        if var.storage != Storage::Global {
            continue;
        }
        facts.push(evaluator.name_read(&mut results, *at, *var, *value).0);
    }
    facts.sort_by_key(|fact| {
        let key = tree.source_key(fact.node);
        (key.line, key.col)
    });
    facts
}

/// The identities of every expression the module body evaluates itself
/// (not a nested scope's body), in source order.
pub fn module_expression_identities(
    tree: &Tree,
    table: &ModuleTable,
    policy: &UnitPolicy<'_>,
) -> Vec<(NodeId, IdentityMask)> {
    let mut evaluation = ModuleEvaluation::new(tree, table, policy);
    let mut admitted = vec![false; table.scopes.scopes.len()];
    admitted[ScopeId::MODULE.index()] = true;
    for (index, scope) in table.scopes.scopes.iter().enumerate().skip(1) {
        admitted[index] = matches!(scope.kind, ScopeKind::Class | ScopeKind::Annotation)
            && scope.parent.is_some_and(|parent| admitted[parent.index()]);
    }
    let mut facts = Vec::new();
    for node in tree.walk(Tree::ROOT) {
        if admitted[table.owner(node).index()]
            && tree.node(node).is_expr()
            && let Some(fact) = evaluation.fact(node)
        {
            facts.push((node, fact.identities));
        }
    }
    facts.sort_by_key(|(node, _)| {
        let key = tree.source_key(*node);
        (key.line, key.col, key.end_line, key.end_col)
    });
    facts
}

impl<'a> Evaluator<'a> {
    /// Summarize callbacks whose effects the reaching-binding graph omits,
    /// once for a settled evaluator. Propagate the hazards through normal
    /// and exceptional edges, including any backedge to a call block.
    fn initializer_boundaries(&mut self, results: &mut Results) -> Option<InitializerBoundaries> {
        let graph = &self.table.graphs[self.scope.index()];
        let cfg = graph.cfg();
        let successors = |block: BlockId| {
            cfg.successors(block)
                .into_iter()
                .chain(cfg.blocks[block.index()].exception)
        };
        let mut reachable = vec![false; cfg.blocks.len()];
        let mut work = vec![cfg.entry];
        while let Some(block) = work.pop() {
            if !std::mem::replace(&mut reachable[block.index()], true) {
                work.extend(successors(block));
            }
        }
        let mut blocks = vec![InitializerBlock::default(); cfg.blocks.len()];
        for &(at, displaced) in &graph.ssa().overwrites {
            let boundary = &mut blocks[at.block.index()].first_event;
            if reachable[at.block.index()]
                && boundary.is_none()
                && self.initializer_binding_can_release(results, at, displaced)
            {
                *boundary = Some(at.index);
            }
        }
        let mut nested = Vec::new();
        let mut nested_definitions = Vec::new();
        let mut covered_effects = HashSet::new();
        for (index, block) in cfg.blocks.iter().enumerate() {
            if !reachable[index] {
                continue;
            }
            let block_id = BlockId(index as u32);
            blocks[index].continuation = match block.terminator {
                // Iteration can release its iterator on exhaustion.
                // Dispatch has no expression fact for implicit control.
                Terminator::Iterate { .. } | Terminator::Dispatch(_) => true,
                Terminator::Branch { .. }
                | Terminator::Goto(_)
                | Terminator::Return
                | Terminator::Raise => false,
                Terminator::Open => unreachable!("a solved CFG has no open block"),
            };
            for (position, operation) in block.events.iter().enumerate() {
                let at = EventRef {
                    block: block_id,
                    index: position as u32,
                };
                if let Event::Effect { node, kind } = *operation
                    && self.active.get(&at).copied().unwrap_or(false)
                {
                    if kind == EffectKind::TruthConversion {
                        // Retain the current initializer admission rule.
                        // This operation now also clobbers the SSA states.
                        let first = &mut blocks[index].first_event;
                        *first = Some(first.map_or(at.index, |old| old.min(at.index)));
                    } else {
                        covered_effects.insert(node);
                    }
                }
                if let Event::Define { node } = *operation
                    && let Some(scope) = self.table.scopes.scope_of(node)
                    && (self.table.scopes.scope(scope).kind == ScopeKind::Class
                        || matches!(self.tree.node(node), Node::GeneratorExp { .. }))
                {
                    nested.push(scope);
                    nested_definitions.push((at, node));
                }
            }
        }
        // Class construction covers its eager body and metaclass. Generator
        // construction covers its eager iterable; consuming the generator
        // later runs through the consumer's own effects. Require the outer
        // CFG boundary before treating either definition as covered.
        for (at, node) in nested_definitions {
            if !covered_effects.contains(&node) {
                let first = &mut blocks[at.block.index()].first_event;
                *first = Some(first.map_or(at.index, |index| index.min(at.index)));
            }
        }
        // The transfer already identifies callbacks in expressions without
        // a dedicated CFG operation (e.g. `not`, display key insertion or
        // dropping a discarded value). An unplaced callback anywhere in
        // this lexical body prevents use of the narrower prefix proof.
        let owner = self.table.scopes.scope(self.scope).node;
        for node in self.tree.walk(owner) {
            if self.table.owner(node) != self.scope || !self.tree.node(node).is_expr() {
                continue;
            }
            // Boolean and conditional wrappers only select already-staged
            // operands. Test and release checks above account for that
            // selection, and the operands account for their own effects.
            // A grouped comparison or keyword expansion can instead call
            // back between operands, before the final operation's clobber.
            let grouped_boundary = match self.tree.node(node) {
                Node::BoolOp { .. } | Node::IfExp { .. } | Node::NamedExpr { .. } => continue,
                Node::Compare { ops, .. } => ops.len() > 1,
                Node::Call { keywords, .. } => keywords.iter().any(|&keyword| {
                    matches!(self.tree.node(keyword), Node::Keyword { arg: None, .. })
                }),
                _ => false,
            };
            if (grouped_boundary || !covered_effects.contains(&node))
                && self.expression(results, node).effects
                    & effects::CALLEE_RETENTION_FORBIDDEN_EFFECTS
                    != NO_EFFECTS
            {
                return None;
            }
        }
        let mut work: Vec<_> = blocks
            .iter()
            .enumerate()
            .filter(|(_, block)| block.has_boundary())
            .map(|(index, _)| BlockId(index as u32))
            .collect();
        while let Some(block) = work.pop() {
            for successor in successors(block) {
                if !std::mem::replace(&mut blocks[successor.index()].entry, true) {
                    work.push(successor);
                }
            }
        }
        Some(InitializerBoundaries { blocks, nested })
    }

    /// An evaluator over the module body with its activity and values solved.
    fn solved_module(
        tree: &'a Tree,
        table: &'a ModuleTable,
        policy: &'a UnitPolicy<'a>,
    ) -> (Self, Results) {
        Self::solved_module_observing(tree, table, policy, None, Results::new())
    }

    fn solved_module_observing(
        tree: &'a Tree,
        table: &'a ModuleTable,
        policy: &'a UnitPolicy<'a>,
        reads: Option<&'a PolicyReadLog>,
        mut results: Results,
    ) -> (Self, Results) {
        if !policy.activation_arguments.is_empty() {
            results.enable_contextual_string_witnesses();
        }
        let mut evaluator = Self::new_scope(
            tree,
            table,
            policy,
            PolicyReader::new(policy.callback, reads),
            ScopeId::MODULE,
            HashMap::new(),
            false,
        );
        evaluator.solve(&mut results);
        (evaluator, results)
    }

    /// An unsolved evaluator over one scope's body.
    fn new_scope(
        tree: &'a Tree,
        table: &'a ModuleTable,
        policy: &'a UnitPolicy<'a>,
        callback: PolicyReader<'a>,
        scope: ScopeId,
        entries: HashMap<Var, Resolution>,
        entry_tainted: bool,
    ) -> Self {
        let module = &table.graphs[ScopeId::MODULE.index()];
        let builtins_rebindable = policy.foreign_writes_builtins
            || policy.entry == UnitEntry::PassedGlobals
            || module
                .cfg()
                .blocks
                .iter()
                .flat_map(|block| &block.events)
                .any(|event| {
                    matches!(event, Event::Write { var, source, .. }
                    if source.binds() && var.storage == Storage::Global
                        && var.name.catalog() == Some(crate::symbol::sym::DUNDER_BUILTINS))
                });
        let graph = &table.graphs[scope.index()];
        let mut evaluator = Evaluator {
            tree,
            table,
            policy,
            callback,
            solved: SolvedScope {
                scope,
                memo: vec![None; graph.ssa().values.len()],
                expressions: HashMap::new(),
                evaluating: std::collections::HashSet::new(),
                reads: HashMap::new(),
                tainted: vec![false; graph.cfg().blocks.len()],
                active: HashMap::new(),
                builtins_rebindable,
                captures: HashMap::new(),
                capture_points: HashMap::new(),
                reach: HashMap::new(),
                entries,
                initializer_globals: false,
                entry_tainted,
                tainted_local: vec![false; graph.cfg().blocks.len()],
                dynamic_namespace: false,
                reflects_class_namespace: false,
                inert_wrappers: std::collections::BTreeSet::new(),
                inert_truth_conversions: HashSet::new(),
                parameter_defaults: HashMap::new(),
                enclosing_facts: HashMap::new(),
                source_classes: HashMap::new(),
                creations: HashMap::new(),
                writes: None,
                solving: creation::Solving::default(),
                class_results: HashMap::new(),
                classes_final: false,
                inherited_classes: None,
                outer_futures: HashMap::new(),
                elements: HashMap::new(),
                attributes: HashMap::new(),
                runtime_values: HashSet::new(),
                classes: HashMap::new(),
                calls: HashMap::new(),
                member_calls: HashMap::new(),
                supers: HashMap::new(),
                member_call_rows: HashMap::new(),
                completions: HashMap::new(),
                class_escapes: Vec::new(),
                guarded_rows: HashMap::new(),
                iteration_rows: HashMap::new(),
                deferred_rows: HashMap::new(),
            },
        };
        for (at, value) in &graph.ssa().reads {
            if let Event::Read { node, var } = event(table, scope, *at) {
                if matches!(
                    tree.node(*node),
                    Node::ClassDef { .. }
                        | Node::FunctionDef { .. }
                        | Node::Lambda { .. }
                        | Node::GeneratorExp { .. }
                ) || table.scopes.defined_annotation(scope, *node).is_some()
                {
                    evaluator.captures.entry((*node, *var)).or_insert(*value);
                } else {
                    evaluator.reads.insert(*node, (*at, *var, *value));
                }
            }
        }
        evaluator
    }

    /// Drop the provisional expression facts of a solve round and the
    /// deferred executions they recorded: the next round records its own.
    fn forget_expressions(&mut self) {
        self.expressions.clear();
        self.deferred_rows.clear();
        self.guarded_rows.clear();
        self.iteration_rows.clear();
        self.class_escapes.clear();
    }

    /// Solve the body's activity and values; then create each class this
    /// body defines from its settled inputs and settle the values that read
    /// those classes.
    fn solve(&mut self, results: &mut Results) {
        // Activity and values depend on each other (a decorator's identity
        // decides whether applying it runs code); both only grow toward the
        // least fixpoint, so alternate until the inert set is stable.
        loop {
            // A restarted solve projects its elements again.
            self.elements.clear();
            self.attributes.clear();
            self.runtime_values.clear();
            self.calls.clear();
            self.member_calls.clear();
            self.supers.clear();
            self.member_call_rows.clear();
            self.completions.clear();
            self.deferred_rows.clear();
            self.guarded_rows.clear();
            self.solve_activity();
            self.solve_values(results);
            let inert = self.inert_wrappers(results);
            let truth_changed = self.refine_truth_activity(results);
            if inert == self.inert_wrappers && !truth_changed {
                break;
            }
            self.inert_wrappers = inert;
            self.active.clear();
            self.memo.fill(None);
        }
        // Creating a class solves its body: do it once the definer's other
        // values have settled, not in every round. The last round evaluated
        // every value at its fixpoint; its recorded executions stand.
        self.classes_final = true;
        self.solve_values(results);
        self.expressions.clear();
    }

    /// The decorated definitions whose decorator is a known wrapper that
    /// runs no code when applied (`_fresh_function_wrapper_result`): one
    /// exact `property`, `classmethod` or `staticmethod` on a plain `def`
    /// whose defaults are literals (and, for the method wrappers, no
    /// annotations). Also the calls of such a wrapper whose own solved
    /// effects run no code (`wrapper_call`).
    fn inert_wrappers(&mut self, results: &mut Results) -> std::collections::BTreeSet<NodeId> {
        let mut inert = std::collections::BTreeSet::new();
        let cfg = self.table.graphs[self.scope.index()].cfg();
        let mut definitions = Vec::new();
        let mut calls = Vec::new();
        for event in cfg.blocks.iter().flat_map(|block| &block.events) {
            match *event {
                Event::Define { node } => definitions.push(node),
                Event::Effect {
                    node,
                    kind: EffectKind::Operation,
                } => {
                    if let Node::Call { func, .. } = self.tree.node(node) {
                        calls.push((node, *func));
                    }
                }
                _ => {}
            }
        }
        for (call, func) in calls {
            let callee = self.expression(results, func).identities;
            let wraps = PythonIdentity::ALL
                .into_iter()
                .find(|identity| identity.mask() == callee)
                .is_some_and(|callee| {
                    crate::catalog_generated::builtin_return_capture(callee).is_some()
                });
            if wraps
                && self.expression(results, call).effects
                    & crate::effects_generated::PYTHON_EFFECT_EXECUTES_ARBITRARY_PYTHON
                    == NO_EFFECTS
            {
                inert.insert(call);
            }
        }
        for definition in definitions {
            let Node::FunctionDef {
                decorator_list,
                args,
                returns,
                ..
            } = self.tree.node(definition)
            else {
                continue;
            };
            let [decorator] = decorator_list.as_ref() else {
                continue;
            };
            let (decorator, args, returns) = (*decorator, *args, *returns);
            let constructor = self.expression(results, decorator).identities;
            let Some((_, protocol)) = PythonIdentity::ALL
                .into_iter()
                .find(|identity| identity.mask() == constructor)
                .and_then(crate::catalog_generated::builtin_return_capture)
            else {
                continue;
            };
            let property = protocol == ElementProtocol::Property;
            let literal_defaults = crate::lexical::defaults(self.tree, args)
                .into_iter()
                .all(|default| matches!(self.tree.node(default), Node::Constant { .. }));
            let annotated = returns.is_some()
                || crate::lexical::parameter_nodes(self.tree, args)
                    .into_iter()
                    .any(|parameter| {
                        matches!(
                            self.tree.node(parameter),
                            Node::Arg {
                                annotation: Some(_),
                                ..
                            }
                        )
                    });
            if literal_defaults && (property || !annotated) && !self.reads_lexical_cells(definition)
            {
                inert.insert(definition);
            }
        }
        inert
    }

    /// Whether looking `var` up may run Python (`_namespace_can_call`,
    /// `_name_uses_activation_namespace`): a class body prepared by a
    /// custom mapping, or an activation that reads a module global a
    /// callback may rebind or whose globals mapping code may replace.
    fn lookup_may_call(&self, var: Var) -> bool {
        let scope = self.table.scopes.scope(self.scope);
        (scope.kind == crate::closed_world::scope::ScopeKind::Class && self.dynamic_namespace)
            || self.activation_lookup(var)
    }

    /// `_name_uses_activation_namespace` for a global: an activation reads
    /// it from a globals mapping a callback may rebind the name in, or one
    /// code may replace.
    fn activation_lookup(&self, var: Var) -> bool {
        if self.initializer_globals || self.scope_is_stable() || var.storage != Storage::Global {
            return false;
        }
        if self.callback.admits(var.name) {
            return true;
        }
        match self.policy.code_rebinding {
            CodeRebinding::Closed => false,
            CodeRebinding::Possible {
                opaque_activation_sources: None,
            } => true,
            CodeRebinding::Possible {
                opaque_activation_sources: Some(opaque),
            } => {
                // `_lexical_activation_is_opaque`: the activation group is
                // this scope and every enclosing scope below the module.
                let mut current = Some(self.scope);
                while let Some(id) = current
                    && id != ScopeId::MODULE
                {
                    let info = self.table.scopes.scope(id);
                    if opaque.contains(&self.tree.source_key(info.node)) {
                        return true;
                    }
                    current = info.parent;
                }
                false
            }
        }
    }

    /// Whether a function's code reads a cell of an enclosing scope
    /// (`summary(node).body.lexical` outside the module slots): a free
    /// variable, or the implicit `__class__` cell a zero-argument `super()`
    /// or a `__class__` load reads. A fresh wrapper of such a function is
    /// not an inert acquisition.
    fn reads_lexical_cells(&self, definition: NodeId) -> bool {
        let Some(scope) = self.table.scopes.scope_of(definition) else {
            return true;
        };
        let graph = &self.table.graphs[scope.index()];
        let free = graph.cfg().blocks.iter().flat_map(|block| &block.events).any(|event| {
            matches!(event, Event::Read { var, .. } if matches!(var.storage, Storage::Cell(owner) if owner != scope))
        });
        free || self.tree.walk(definition).into_iter().any(|node| {
            self.table.owner(node) == scope
                && match self.tree.node(node) {
                    Node::Name { id, .. } => &**id == "__class__",
                    Node::Call { func, args, keywords } => {
                        args.is_empty()
                            && keywords.is_empty()
                            && matches!(self.tree.node(*func), Node::Name { id, .. } if &**id == "super")
                    }
                    _ => false,
                }
        })
    }

    /// The evaluator of a class body defined at `definition` in this scope:
    /// it starts from the captured bindings and taint of the definition.
    /// The `Define` event of a nested definition in this scope.
    fn define_event(&self, definition: NodeId) -> Option<EventRef> {
        let graph = &self.table.graphs[self.scope.index()];
        graph
            .cfg()
            .blocks
            .iter()
            .enumerate()
            .find_map(|(block, data)| {
                data.events
                    .iter()
                    .position(
                        |event| matches!(event, Event::Define { node } if *node == definition),
                    )
                    .map(|index| EventRef {
                        block: BlockId(block as u32),
                        index: index as u32,
                    })
            })
    }

    /// Whether the definition statement itself binds `var` (its `def` or
    /// `class` name).
    fn definition_binds(&self, definition: NodeId, var: Var) -> bool {
        let ssa = self.table.graphs[self.scope.index()].ssa();
        ssa.captured_bindings(var).iter().any(|&value| {
            let ValueDef::Write(at) = *ssa.value(value) else {
                return false;
            };
            matches!(event(self.table, self.scope, at),
                Event::Write { source: WriteSource::Definition(node), .. } if *node == definition)
        })
    }

    /// The capture reads a nested definition makes in this scope.
    fn definition_captures(&self, definition: NodeId) -> Vec<(LocalSymbol, ValueId, Var)> {
        self.table.graphs[self.scope.index()]
            .ssa()
            .reads
            .iter()
            .filter_map(|&(at, value)| match event(self.table, self.scope, at) {
                Event::Read { node, var } if *node == definition => Some((var.name, value, *var)),
                _ => None,
            })
            .collect()
    }

    /// Every binding of `var` this scope may make after event `at`.
    ///
    /// "After" is the definer's history as Python's analysis records it:
    /// every event control may reach from `at`, and every event that the
    /// analysis visits later in source order (a later branch of the same
    /// `if`), since the deferred job joins every state recorded after it
    /// was queued.
    fn later_bindings(
        &self,
        results: &Results,
        following: &FollowingEvents,
        var: Var,
    ) -> Vec<Resolution> {
        let ssa = self.table.graphs[self.scope.index()].ssa();
        let writes = ssa.captured_bindings(var).iter().copied().filter(|&value| {
            let (ValueDef::Write(at) | ValueDef::Delete(at)) = *ssa.value(value) else {
                unreachable!("the capture index only contains bindings");
            };
            following.includes(at) || {
                let key = self
                    .tree
                    .source_key(event_node(event(self.table, self.scope, at)));
                (key.line, key.col) > following.source_start
            }
        });
        // A reachable loop head can enter a later iteration with the
        // definer's original binding joined with the body's.
        let loop_values = ssa
            .loop_entries
            .iter()
            .filter_map(|&(block, captured, value)| {
                (following.blocks[block.index()] && *ssa.var(captured) == var).then_some(value)
            });
        writes
            .chain(loop_values)
            .map(|value| self.resolve(results, value))
            .collect()
    }

    fn following_events(&self, at: EventRef) -> FollowingEvents {
        let cfg = self.table.graphs[self.scope.index()].cfg();
        let key = self
            .tree
            .source_key(event_node(event(self.table, self.scope, at)));
        FollowingEvents {
            at,
            source_start: (key.line, key.col),
            blocks: blocks_after(cfg, at.block),
        }
    }

    /// The evaluator of a function, lambda or generator expression body
    /// defined in this scope, for one activation.
    ///
    /// A function or lambda runs at an unknown time (`_analyze_function_job`):
    /// each global or free name starts from its binding at the definition
    /// joined with every later binding the defining scope makes
    /// (`_overlay_future_states`), without value facts, and a callback may
    /// have run before the activation (`activation_namespace_stable=False`).
    ///
    /// A generator expression's body is evaluated where the expression is
    /// (`_eval_comprehension`): a global starts from its binding there, a
    /// free cell from its binding or anything a later write may store
    /// (`_activation_input_updates`), and the first iterable is the value
    /// its definer computed.
    fn activation_body(
        &mut self,
        results: &mut Results,
        definition: NodeId,
    ) -> Option<Evaluator<'a>> {
        let scope = self
            .table
            .scopes
            .defined_annotation(self.scope, definition)
            .or_else(|| self.table.scopes.scope_of(definition))?;
        let defined = self.define_event(definition)?;
        let captures = self.definition_captures(definition);
        let generator = match self.tree.node(definition) {
            Node::GeneratorExp { generators, .. }
                if self.table.scopes.scope(scope).kind != ScopeKind::Annotation =>
            {
                Some(generators.first().copied())
            }
            _ => None,
        };
        let mut following = None;
        let mut entries = HashMap::new();
        for (name, value, var) in captures {
            let at_definition = self.resolve(results, value);
            if generator.is_some() {
                let entry = match var.storage {
                    Storage::Cell(_) => Resolution {
                        identities: at_definition.identities | OTHER_IDENTITY | UNBOUND_IDENTITY,
                        result: results.without_value_facts(at_definition.result),
                        ..at_definition
                    },
                    _ => at_definition,
                };
                entries.insert(var, entry);
                continue;
            }
            // The activation runs after the definition statement binds its
            // name (the deferred job's states start after it is queued), so
            // the definition's own name starts from that binding.
            let binds_own_name = self.definition_binds(definition, var);
            let mut parts = Vec::new();
            if !binds_own_name {
                parts.push(Resolution {
                    result: results.without_value_facts(at_definition.result),
                    ..at_definition
                });
            }
            let following = following.get_or_insert_with(|| self.following_events(defined));
            let later = self.later_bindings(results, following, var);
            if binds_own_name && !later.is_empty() {
                // The job is queued once the definition binds its name; that
                // state's binding enters without value facts
                // (`_overlay_future_states`), beside the later ones.
                let own = join_resolutions(results, &later);
                parts.push(Resolution {
                    result: results.without_value_facts(own.result),
                    ..own
                });
            }
            parts.extend(later);
            if let Some(&outer) = self.outer_futures.get(&name)
                && var.storage == Storage::Global
            {
                parts.push(outer);
            }
            let mut entry = join_resolutions(results, &parts);
            if matches!(var.storage, Storage::Cell(_)) {
                // A free cell is an activation input, not a source-owned
                // local (`_activation_input_updates`): the activation may
                // find it holding anything, or empty.
                entry.identities |= OTHER_IDENTITY | UNBOUND_IDENTITY;
                entry.result = results.without_value_facts(entry.result);
            }
            entries.insert(var, entry);
        }
        if let Some(first) = generator {
            let mut enclosing_facts = HashMap::new();
            if let Some(Node::Comprehension { iter, .. }) = first.map(|node| self.tree.node(node)) {
                let iter = *iter;
                enclosing_facts.insert(iter, self.expression(results, iter));
            }
            let entry_tainted = self.tainted_before(defined);
            let mut body = Evaluator::new_scope(
                self.tree,
                self.table,
                self.policy,
                self.callback,
                scope,
                entries,
                entry_tainted,
            );
            body.enclosing_facts = enclosing_facts;
            body.source_classes = self.inherited_source_classes(results);
            body.solve(results);
            return Some(body);
        }
        let body = Evaluator::new_scope(
            self.tree,
            self.table,
            self.policy,
            self.callback,
            scope,
            entries,
            true,
        );
        if self.table.scopes.scope(scope).kind == ScopeKind::Annotation {
            let mut body = body;
            body.solve(results);
            Some(body)
        } else {
            Some(self.function_body(results, definition, body))
        }
    }

    /// Whether a star import or a store through the module's own mapping may
    /// bind global `var` before the read `at`. Neither is a binding event of
    /// the name. The module scope orders its star imports by `star_clean` and
    /// its mapping stores by their place in the flow. Code in another scope
    /// may run after any of them.
    fn silently_bound(&mut self, var: Var, at: EventRef) -> bool {
        if var.storage != Storage::Global {
            return false;
        }
        if self.scope != ScopeId::MODULE {
            return self.callback.initializer_writes(var.name)
                || self
                    .table
                    .star_import_origins
                    .iter()
                    .any(|&star| self.callback.star_writes(star, var.name, &self.table.names));
        }
        self.callback.initializer_writes(var.name) && self.initializer_store_precedes(var.name, at)
    }

    /// Whether a store of `name` through the module's own mapping can run
    /// before `at` in the module scope. The store follows the expression that
    /// yields the mapping, so that point bounds it. A store without a point
    /// in this scope, as in a class body, counts as earlier.
    fn initializer_store_precedes(&mut self, name: LocalSymbol, at: EventRef) -> bool {
        let Some(mappings) = self.callback.initializer_mappings(name) else {
            return true;
        };
        mappings.into_iter().any(|mapping| {
            let tree = self.tree;
            let Some(point) = self.point_where(|node| tree.source_key(node) == mapping) else {
                return true;
            };
            (point.block == at.block && point.index < at.index)
                || self.block_reaches(point.block, at.block)
        })
    }

    /// Settle a function body's facts owned by its lexical definer.
    fn function_body(
        &mut self,
        results: &mut Results,
        definition: NodeId,
        mut body: Evaluator<'a>,
    ) -> Evaluator<'a> {
        if let Node::FunctionDef { args, .. } | Node::Lambda { args, .. } =
            self.tree.node(definition)
            && let Node::Arguments {
                posonlyargs,
                args: positional,
                kwonlyargs,
                kw_defaults,
                defaults,
                ..
            } = self.tree.node(*args)
        {
            let positional: Vec<NodeId> = posonlyargs.iter().chain(positional).copied().collect();
            let pairs: Vec<(NodeId, NodeId)> =
                positional[positional.len().saturating_sub(defaults.len())..]
                    .iter()
                    .copied()
                    .zip(defaults.iter().copied())
                    .chain(kwonlyargs.iter().zip(kw_defaults).filter_map(
                        |(&parameter, default)| default.map(|default| (parameter, default)),
                    ))
                    .collect();
            for (parameter, default) in pairs {
                let fact = self.expression(results, default);
                body.parameter_defaults.insert(parameter, fact);
            }
        }
        body.source_classes = self.inherited_source_classes(results);
        body.solve(results);
        body
    }

    fn class_body(&mut self, results: &mut Results, definition: NodeId) -> Option<Evaluator<'a>> {
        let scope = self.table.scopes.scope_of(definition)?;
        let mut entries = HashMap::new();
        let mut tainted_at = None;
        let captures: Vec<((NodeId, Var), ValueId)> = self
            .captures
            .iter()
            .filter(|((node, _), _)| *node == definition)
            .map(|(key, value)| (*key, *value))
            .collect();
        for ((_, name), value) in captures {
            entries.insert(name, self.resolve(results, value));
        }
        let cfg = self.table.graphs[self.scope.index()].cfg();
        'search: for (block_index, block) in cfg.blocks.iter().enumerate() {
            for (index, candidate) in block.events.iter().enumerate() {
                if matches!(candidate, Event::Define { node } if *node == definition) {
                    tainted_at = Some(EventRef {
                        block: BlockId(block_index as u32),
                        index: index as u32,
                    });
                    break 'search;
                }
            }
        }
        let entry_tainted = tainted_at.is_some_and(|at| self.tainted_before(at));
        let mut outer_futures = HashMap::new();
        if let Some(at) = tainted_at {
            let mut following = None;
            for (name, _, var) in self.definition_captures(definition) {
                if var.storage != Storage::Global {
                    continue;
                }
                let following = following.get_or_insert_with(|| self.following_events(at));
                let mut parts = self.later_bindings(results, following, var);
                if let Some(&outer) = self.outer_futures.get(&name) {
                    parts.push(outer);
                }
                if !parts.is_empty() {
                    outer_futures.insert(name, join_resolutions(results, &parts));
                }
            }
        }
        let plain = self.class_preparation(results, definition).is_some();
        // The namespace's preparation decides its lookups from the start,
        // the decorators' identities and so the inert wrappers included.
        let mut body = Evaluator::new_scope(
            self.tree,
            self.table,
            self.policy,
            self.callback,
            scope,
            entries,
            entry_tainted,
        );
        body.dynamic_namespace = !plain;
        body.reflects_class_namespace = body.scope_reflects_namespace(scope);
        body.initializer_globals = self.initializer_globals;
        body.outer_futures = outer_futures;
        body.source_classes = self.inherited_source_classes(results);
        body.solve(results);
        Some(body)
    }
}

/// `_guarded_member_identity`.
fn guarded_member_identity(
    members: InvalidMembers,
    base: IdentityMask,
    owner: PythonIdentity,
    identity: PythonIdentity,
    guard: PythonMember,
) -> IdentityMask {
    if members.definitely.intersects(guard.mask()) {
        OTHER_IDENTITY
    } else if base == owner.mask() && !members.maybe.intersects(guard.mask()) {
        identity.mask()
    } else {
        identity.mask() | OTHER_IDENTITY
    }
}

/// What a site takes from the runtime's own objects.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum RuntimeValue {
    /// A function whose body stays in a pinned module.
    Entry(molt_codegen_abi::RuntimeCallable),
    /// A read of this name can give a native import object.
    Importers(molt_codegen_abi::NameId),
    /// The namespace of an object that can hold such functions
    /// (`x.__dict__`, `vars(x)`).
    Namespace,
    /// `x.__getattribute__`: a call selects the member its last argument
    /// names.
    Getter,
    /// The builtin `getattr` as a value: a call selects some member.
    Reflector,
    /// A builtin operation copies the contents of this operand into a new
    /// container. The flow does not follow an element of the copy.
    Copied(SourceKey),
}

/// An element of an unknown source value read at `source`
/// (`PythonSourceElement`): its protocol, the owner's source origins, in key
/// order, and the string key a subscript selects when every read agrees.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SourceElement {
    pub source: SourceKey,
    pub protocol: ElementProtocol,
    pub origins: Vec<SourceKey>,
    /// The key's finite string set (`crate::string_set`); a literal is a
    /// one-element set with no premises.
    pub key: Option<StringSet>,
}

/// The parts of an expression's value a source demand reads.
#[derive(Clone, Debug, Default)]
pub struct DemandView {
    pub origins: Vec<SourceKey>,
    pub exposed: Vec<SourceKey>,
    pub deferred: Vec<crate::facts::result::Deferred>,
    pub exposed_deferred: Vec<crate::facts::result::Deferred>,
    pub exposes_module_globals: bool,
}

/// A member selection of a source value (`PythonSourceAttribute`): the
/// site, the member name and the receivers' source origins, in key order.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SourceAttribute {
    pub source: SourceKey,
    pub name: Box<str>,
    pub receivers: Vec<SourceKey>,
}

/// A class statement's member facts for program-level selection: the
/// source origins of each base, each name the body binds at its exit with
/// that value's source origins (`None`: a value with no source origin that
/// may still run code), and every function or lambda the body defines
/// outside a nested function (the members an instance may run). An open
/// class may hold or inherit members these facts do not name.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SourceClass {
    pub source: SourceKey,
    pub bases: Vec<SourceKey>,
    /// The source origins of an explicit `metaclass=` argument.
    pub metaclass: Vec<SourceKey>,
    pub members: Vec<(Box<str>, Option<Vec<SourceKey>>)>,
    pub definitions: Vec<SourceKey>,
    /// The `def` and `class` statements of the body itself, with the names
    /// they bind, in key order: a member's may-origins when the namespace
    /// facts cannot name its value.
    pub defined: Vec<(Box<str>, SourceKey)>,
    pub open: bool,
    /// The facts name every `__new__` that the class has or takes from a base
    /// with no source.
    pub known_constructor: bool,
}

/// How a source call's argument reaches the callee: by position, by
/// keyword, or after an unpacked operand (`PythonSourceArgument` name).
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub enum Selector {
    Position(usize),
    Keyword(Box<str>),
}

/// A bounded call proof (`PythonSourceCallDispatch`).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum CallDispatch {
    Open,
    SourceFunction,
    ItemgetterIntegerKeys,
    TupleLiteralReceiver,
}

impl CallDispatch {
    pub fn as_str(self) -> &'static str {
        match self {
            CallDispatch::Open => "open",
            CallDispatch::SourceFunction => "source_function",
            CallDispatch::ItemgetterIntegerKeys => "itemgetter_integer_keys",
            CallDispatch::TupleLiteralReceiver => "tuple_literal_receiver",
        }
    }
}

/// A call of a source callable (`PythonSourceCall`), with its argument
/// facts bound by the analysis; each key set in key order.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub struct SourceCall {
    pub owner: SourceKey,
    pub callees: Vec<SourceKey>,
    pub intrinsic_result: IdentityMask,
    pub arguments: Vec<(Option<Selector>, Vec<SourceKey>, Vec<SourceKey>)>,
    pub argument_strings: Vec<Option<Box<str>>>,
    /// Positions supplied exclusively by imports on every incoming SSA edge.
    pub(super) imported_arguments: Vec<usize>,
    pub bound_update_keys: Option<Vec<Box<str>>>,
    pub unbound_update_keys: Option<Vec<Box<str>>>,
    pub dispatch: CallDispatch,
    /// The `def` or `lambda` whose frame makes the call.
    pub frame: Option<SourceKey>,
}

/// A call `receiver.member(...)` whose receiver may be an instance: the
/// member name the program dispatches on, and the call's argument row.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub struct MemberCall {
    pub member: Box<str>,
    /// The `receiver.member` expression: its value holds the callees the
    /// receiver's origins select.
    pub selection: SourceKey,
    /// When the receiver is exactly `super(...)`: the classes after which
    /// the MRO is searched for the member.
    pub supers: Vec<SourceKey>,
    pub call: SourceCall,
}

/// Publish a source call, joining an earlier one at the same site
/// (`PythonSourceCall.join`).
fn publish_call(calls: &mut HashMap<SourceKey, SourceCall>, call: SourceCall) {
    let Some(prior) = calls.get_mut(&call.owner) else {
        calls.insert(call.owner, call);
        return;
    };
    let union = |left: &mut Vec<SourceKey>, right: &[SourceKey]| {
        left.extend_from_slice(right);
        left.sort();
        left.dedup();
    };
    union(&mut prior.callees, &call.callees);
    prior.intrinsic_result |= call.intrinsic_result;
    prior
        .imported_arguments
        .retain(|i| call.imported_arguments.contains(i));
    if prior.dispatch != call.dispatch {
        prior.dispatch = CallDispatch::Open;
    }
    for (earlier, later) in prior.arguments.iter_mut().zip(&call.arguments) {
        union(&mut earlier.1, &later.1);
        union(&mut earlier.2, &later.2);
    }
    for (earlier, later) in prior
        .argument_strings
        .iter_mut()
        .zip(&call.argument_strings)
    {
        if earlier != later {
            *earlier = None;
        }
    }
    if prior.bound_update_keys != call.bound_update_keys {
        prior.bound_update_keys = None;
    }
    if prior.unbound_update_keys != call.unbound_update_keys {
        prior.unbound_update_keys = None;
    }
}

/// The keys an exact `dict.update` can write from literal mappings and
/// keywords (`literal_mapping_update_keys`); `unbound` reads the receiver
/// as the first operand.
fn literal_mapping_update_keys(tree: &Tree, call: NodeId, unbound: bool) -> Option<Vec<Box<str>>> {
    let Node::Call { args, keywords, .. } = tree.node(call) else {
        return None;
    };
    let receivers = usize::from(unbound);
    if !(receivers..=receivers + 1).contains(&args.len()) {
        return None;
    }
    if unbound && matches!(tree.node(args[0]), Node::Starred { .. }) {
        return None;
    }
    if args.len() == receivers && keywords.is_empty() {
        return Some(Vec::new());
    }
    let mut mappings: Vec<NodeId> = args[receivers..].to_vec();
    if mappings
        .first()
        .is_some_and(|&mapping| !matches!(tree.node(mapping), Node::Dict { .. }))
    {
        return None;
    }
    let mut names = std::collections::BTreeSet::new();
    for &keyword in keywords {
        match tree.node(keyword) {
            Node::Keyword { arg: None, value } => mappings.push(*value),
            Node::Keyword {
                arg: Some(name), ..
            } => {
                names.insert(name.clone());
            }
            _ => return None,
        }
    }
    for mapping in mappings {
        let Node::Dict { keys, .. } = tree.node(mapping) else {
            return None;
        };
        for key in keys {
            match key.map(|key| tree.node(key)) {
                Some(Node::Constant {
                    value: crate::tree::Constant::Str(text),
                }) => {
                    names.insert(text.as_utf8()?.into());
                }
                _ => return None,
            }
        }
    }
    Some(names.into_iter().collect())
}

/// The names a computed name may be, when the value facts close them.
///
/// Several names reach one use through a binding, and code that holds the
/// frame may rebind it (`frame.f_locals`, PEP 667). Such a set holds only
/// while the program has no frame-locals writer.
fn closed_names(results: &Results, premise: PolicyReader<'_>, name: ResultId) -> Option<StringSet> {
    let names: std::collections::BTreeSet<Box<str>> = results
        .closed_strings(name)?
        .iter()
        .map(|text| text.as_utf8().map(Box::from))
        .collect::<Option<_>>()?;
    let local = names.len() > 1;
    if local && premise.writes_frame_locals() {
        return None;
    }
    let premises = SetPremises {
        local,
        ..SetPremises::default()
    };
    Some(StringSet { names, premises })
}

/// One element read the transfer projects: where, how and by which key.
struct ElementRead {
    source: SourceKey,
    protocol: ElementProtocol,
    key: Option<StringSet>,
}

/// Whether `outer`'s span holds `inner`'s (`python_source_contains`).
pub fn contains(outer: SourceKey, inner: SourceKey) -> bool {
    (outer.line, outer.col) <= (inner.line, inner.col)
        && (inner.end_line, inner.end_col) <= (outer.end_line, outer.end_col)
}

/// Synthetic call identity shared by execution, transfer and class demand.
pub(super) fn decorator_application(tree: &Tree, expression: NodeId) -> SourceKey {
    SourceKey {
        kind: SourceKind::DecoratorApply,
        ..tree.source_key(expression)
    }
}

/// `result` with `key` added to its source origins.
fn with_origin(results: &mut Results, result: ResultId, key: SourceKey) -> ResultId {
    let mut fields = results.fields_of(result);
    let key = results.intern_keys(vec![key]);
    fields.source_origins = results.union_keys(fields.source_origins, key);
    results.make(fields)
}

/// `result` with exactly `key` as its source origin.
fn with_only_origin(results: &mut Results, result: ResultId, key: SourceKey) -> ResultId {
    let mut fields = results.fields_of(result);
    fields.source_origins = results.intern_keys(vec![key]);
    results.make(fields)
}

/// `_source_element_result`: an element `selected` of `owner` read at
/// `source`. An unknown source value's element is a typed projection with
/// its own origin; an exact display already carries its selected element.
fn source_element(
    results: &mut Results,
    elements: &mut HashMap<SourceKey, SourceElement>,
    read: ElementRead,
    owner: ResultId,
    selected: ResultId,
) -> ResultId {
    let owner_data = results.get(owner);
    let owner_origins = results.keys(owner_data.source_origins).to_vec();
    let selected_origins = results.keys(results.get(selected).source_origins).to_vec();
    if owner_data.kind != crate::facts::result::Kind::Unknown
        || owner_origins.is_empty()
        || !selected_origins.is_empty()
            && !selected_origins
                .iter()
                .any(|key| owner_origins.contains(key))
    {
        return selected;
    }
    let source = read.source;
    record_element(elements, read, owner_origins);
    with_only_origin(results, selected, source)
}

/// Record one element read with its owner's origins. A later read of the
/// same element joins its origins and its key's names; one unknown key makes
/// the key unknown.
fn record_element(
    elements: &mut HashMap<SourceKey, SourceElement>,
    read: ElementRead,
    origins: Vec<SourceKey>,
) {
    let row = elements
        .entry(read.source)
        .or_insert_with(|| SourceElement {
            source: read.source,
            protocol: read.protocol,
            origins: Vec::new(),
            key: read.key.clone(),
        });
    row.origins.extend(origins);
    row.origins.sort();
    row.origins.dedup();
    match (&mut row.key, &read.key) {
        (Some(known), Some(key)) => known.join(key),
        _ => row.key = None,
    }
}

/// Publish one member selection at `site` (`_publish_source_attribute`):
/// a later selection of the same member joins its receivers.
fn publish_attribute(
    attributes: &mut HashMap<SourceKey, std::collections::BTreeMap<Box<str>, Vec<SourceKey>>>,
    site: SourceKey,
    name: &str,
    receivers: &[SourceKey],
) {
    let row = attributes
        .entry(site)
        .or_default()
        .entry(name.into())
        .or_default();
    row.extend_from_slice(receivers);
    row.sort();
    row.dedup();
}

/// Whether the unit evaluates `node` as a value: every expression but a
/// store or delete target, except that an augmented assignment loads its
/// target first.
pub(crate) fn is_loaded(tree: &Tree, node: NodeId) -> bool {
    let ctx = match tree.node(node) {
        Node::Name { ctx, .. }
        | Node::Attribute { ctx, .. }
        | Node::Subscript { ctx, .. }
        | Node::Starred { ctx, .. }
        | Node::List { ctx, .. }
        | Node::Tuple { ctx, .. } => *ctx,
        _ => return true,
    };
    ctx == Ctx::Load
        || tree.parent(node).is_some_and(
            |parent| matches!(tree.node(parent), Node::AugAssign { target, .. } if *target == node),
        )
}

/// The join of several bindings: identities by union, results by join,
/// cleanness by conjunction.
fn join_resolutions(results: &mut Results, parts: &[Resolution]) -> Resolution {
    let mut identities = IdentityMask::EMPTY;
    let (mut clean, mut star_clean) = (true, true);
    let mut joined = Vec::with_capacity(parts.len());
    for part in parts {
        identities |= part.identities;
        clean &= part.clean;
        star_clean &= part.star_clean;
        joined.push(part.result);
    }
    Resolution {
        identities,
        result: results.join(&joined),
        clean,
        star_clean,
    }
}

/// The current block's remaining events and all blocks reachable through at
/// least one edge, computed once for a definition. A back edge can make
/// earlier events of the current block reachable in a later iteration.
struct FollowingEvents {
    at: EventRef,
    source_start: (u32, u32),
    blocks: Vec<bool>,
}

impl FollowingEvents {
    fn includes(&self, event: EventRef) -> bool {
        (event.block == self.at.block && event.index > self.at.index)
            || self.blocks[event.block.index()]
    }
}

fn blocks_after(cfg: &crate::closed_world::cfg::Cfg, from: BlockId) -> Vec<bool> {
    let mut seen = vec![false; cfg.blocks.len()];
    let mut work = cfg.successors(from);
    work.extend(cfg.blocks[from.index()].exception);
    while let Some(block) = work.pop() {
        if std::mem::replace(&mut seen[block.index()], true) {
            continue;
        }
        work.extend(cfg.successors(block));
        work.extend(cfg.blocks[block.index()].exception);
    }
    seen
}

pub(super) fn event(table: &ModuleTable, scope: ScopeId, at: EventRef) -> &Event {
    &table.graphs[scope.index()].cfg().blocks[at.block.index()].events[at.index as usize]
}

impl<'a> Evaluator<'a> {
    /// Whether the module owns a namespace slot for `var`: a name it binds,
    /// a name a callback may rebind under a bounded premise
    /// (`_configure_callback_namespace`), or, when a star import exists,
    /// any global it reads (`_ensure_module_read_slots`).
    fn has_slot(&self, var: Var) -> bool {
        if self.callback.writes_slot(var.name) {
            return true;
        }
        let events = || {
            self.table.graphs[ScopeId::MODULE.index()]
                .cfg()
                .blocks
                .iter()
                .flat_map(|block| &block.events)
        };
        let star = events().any(|event| {
            matches!(event, Event::Effect { node, .. }
                if matches!(self.tree.node(*node), Node::Alias { name, .. } if &**name == "*"))
        });
        star || self.module_binds(var)
    }

    /// Whether the module writes `var` somewhere in its own scope.
    fn module_binds(&self, var: Var) -> bool {
        self.table.graphs[ScopeId::MODULE.index()]
            .cfg()
            .blocks
            .iter()
            .flat_map(|block| &block.events)
            .any(|event| match event {
                Event::Write {
                    var: written,
                    source,
                    ..
                } => source.binds() && written.name == var.name,
                Event::Delete { var: written, .. } => written.name == var.name,
                _ => false,
            })
    }

    /// The program point of an expression: the event its evaluation ends at
    /// (its own effect point, or the first event after its operands).
    fn point_of(&self, node: NodeId) -> Option<EventRef> {
        self.point_where(|effect| effect == node)
    }

    /// The first effect point of an expression that `is` selects.
    fn point_where(&self, is: impl Fn(NodeId) -> bool) -> Option<EventRef> {
        let cfg = self.table.graphs[self.scope.index()].cfg();
        for (block_index, block) in cfg.blocks.iter().enumerate() {
            for (index, candidate) in block.events.iter().enumerate() {
                let found = match candidate {
                    Event::Effect { node: effect, kind } => {
                        *kind != EffectKind::TruthConversion && is(*effect)
                    }
                    _ => false,
                };
                if found {
                    return Some(EventRef {
                        block: BlockId(block_index as u32),
                        index: index as u32,
                    });
                }
            }
        }
        None
    }
}

/// A solved module body and the class bodies it runs, queried by expression
/// (the scan projection's view of the transfer:
/// `PythonBindingIndex.expression_result`).
pub struct ModuleEvaluation<'a> {
    tree: &'a Tree,
    table: &'a ModuleTable,
    /// The module body's evaluator and each class body's, made on demand
    /// from the bindings its definition captures.
    evaluators: HashMap<ScopeId, Evaluator<'a>>,
    results: Results,
    initializer_activation: bool,
    all_exports: Option<crate::closed_world::exports::SourceAllExports>,
}

pub(super) struct InitializerExitValue<'a> {
    pub identities: IdentityMask,
    pub origins: &'a [SourceKey],
}

/// A resident local fixpoint, detached from the borrowed source and policy
/// between requests. Its owner checks the source revision and policy on reuse.
#[derive(Clone)]
pub(super) struct SolvedModule {
    scopes: HashMap<ScopeId, SolvedScope>,
    results: Results,
    initializer_activation: bool,
    all_exports: Option<crate::closed_world::exports::SourceAllExports>,
}

impl<'a> ModuleEvaluation<'a> {
    /// Solve the module body of `table` under `policy`.
    pub fn new(tree: &'a Tree, table: &'a ModuleTable, policy: &'a UnitPolicy<'a>) -> Self {
        Self::observing(tree, table, policy, None)
    }

    pub(super) fn observing(
        tree: &'a Tree,
        table: &'a ModuleTable,
        policy: &'a UnitPolicy<'a>,
        reads: Option<&'a PolicyReadLog>,
    ) -> Self {
        Self::solve_with(tree, table, policy, reads, Results::new())
    }

    /// Packaging and scheduling observe possible files even at open joins.
    /// Preserve the caller's policy reads for incremental scheduling. These
    /// partial witnesses never refine the execution solver's exact values.
    pub(super) fn for_file_inventory(
        tree: &'a Tree,
        table: &'a ModuleTable,
        policy: &'a UnitPolicy<'a>,
        reads: Option<&'a PolicyReadLog>,
    ) -> Self {
        let mut results = Results::new();
        results.enable_contextual_string_witnesses();
        Self::solve_with(tree, table, policy, reads, results)
    }

    fn solve_with(
        tree: &'a Tree,
        table: &'a ModuleTable,
        policy: &'a UnitPolicy<'a>,
        reads: Option<&'a PolicyReadLog>,
        results: Results,
    ) -> Self {
        let (evaluator, results) =
            Evaluator::solved_module_observing(tree, table, policy, reads, results);
        ModuleEvaluation {
            tree,
            table,
            evaluators: HashMap::from([(ScopeId::MODULE, evaluator)]),
            results,
            initializer_activation: false,
            all_exports: None,
        }
    }

    pub(super) fn retain(self) -> SolvedModule {
        SolvedModule {
            scopes: self
                .evaluators
                .into_iter()
                .map(|(id, evaluation)| (id, evaluation.solved))
                .collect(),
            results: self.results,
            initializer_activation: self.initializer_activation,
            all_exports: self.all_exports,
        }
    }

    pub(super) fn resume(
        tree: &'a Tree,
        table: &'a ModuleTable,
        policy: &'a UnitPolicy<'a>,
        retained: SolvedModule,
        reads: &'a PolicyReadLog,
    ) -> Self {
        let callback = PolicyReader::new(policy.callback, Some(reads));
        let evaluators = retained
            .scopes
            .into_iter()
            .map(|(id, solved)| {
                (
                    id,
                    Evaluator {
                        tree,
                        table,
                        policy,
                        callback,
                        solved,
                    },
                )
            })
            .collect();
        Self {
            tree,
            table,
            evaluators,
            results: retained.results,
            initializer_activation: retained.initializer_activation,
            all_exports: retained.all_exports,
        }
    }

    /// Each module global that can only hold a class whose creation facts
    /// hold, with those facts.
    pub(super) fn exported_classes(&mut self) -> Vec<(Box<str>, SourceCreation)> {
        self.evaluators
            .get_mut(&ScopeId::MODULE)
            .expect("the module body")
            .exported_classes(&mut self.results)
    }

    pub(super) fn all_exports(&mut self) -> crate::closed_world::exports::SourceAllExports {
        if let Some(exports) = &self.all_exports {
            return exports.clone();
        }
        let exports = crate::closed_world::exports::project(self.tree, self.table, self);
        self.all_exports = Some(exports.clone());
        exports
    }

    pub(super) fn foreign_namespace_write(&self, name: Option<LocalSymbol>) -> bool {
        self.evaluators[&ScopeId::MODULE]
            .callback
            .foreign_write(name)
    }

    /// Namespace reads and operations that may let executed code see the
    /// namespace where the export list is stored.
    pub(super) fn expression_observes_namespace(&mut self, node: NodeId) -> bool {
        use crate::effects_generated::*;
        const NAMESPACE_EFFECTS: PythonEffectMask = PYTHON_EFFECT_REFLECTS_NAMESPACE
            | PYTHON_EFFECT_READS_GLOBAL_NAMESPACE
            | PYTHON_EFFECT_READS_FRAME_STATE
            | PYTHON_EFFECT_WRITES_GLOBAL_NAMESPACE
            | PYTHON_EFFECT_WRITES_FRAME_STATE
            | PYTHON_EFFECT_EXECUTES_ARBITRARY_PYTHON
            | PYTHON_EFFECT_INVOKES_DESCRIPTOR
            | PYTHON_EFFECT_INVOKES_ITERATION_CALLBACK
            | PYTHON_EFFECT_INVOKES_CONTEXT_CALLBACK
            | PYTHON_EFFECT_INVOKES_COMPARISON_CALLBACK
            | PYTHON_EFFECT_RUNS_FINALIZER
            | PYTHON_EFFECT_RUNS_WEAKREF_CALLBACK;
        self.fact(node).is_none_or(|fact| {
            fact.effects & NAMESPACE_EFFECTS != NO_EFFECTS
                || fact
                    .identities
                    .intersects(crate::catalog_generated::FRAME_NAMESPACE_IDENTITIES)
        })
    }

    pub(super) fn namespace_effects(
        &mut self,
        scopes: &HashSet<ScopeId>,
        executed: &HashSet<NodeId>,
    ) -> HashSet<NodeId> {
        self.solve_scopes(scopes);
        let mut nodes = HashSet::new();
        for (&scope, evaluator) in &mut self.evaluators {
            if !scopes.contains(&scope) {
                continue;
            }
            let graph = &self.table.graphs[scope.index()];
            let operations: Vec<_> = evaluator
                .active
                .iter()
                .filter_map(|(&at, &active)| active.then_some(at))
                .collect();
            for at in operations {
                let Event::Effect { node, kind } = *event(self.table, scope, at) else {
                    continue;
                };
                if !executed.contains(&node) {
                    continue;
                }
                let observes = match self.tree.node(node) {
                    Node::ClassDef { .. } => {
                        evaluator.effect_writes_contents(&mut self.results, at)
                    }
                    expression if kind == EffectKind::Operation && expression.is_expr() => false,
                    _ => true,
                };
                if observes {
                    nodes.insert(node);
                }
            }
            for &(at, previous) in &graph.ssa().overwrites {
                let node = match *event(self.table, scope, at) {
                    Event::Write { node, .. } | Event::Delete { node, .. } => node,
                    _ => unreachable!("a binding replacement is a write or delete"),
                };
                if executed.contains(&node)
                    && evaluator.initializer_binding_can_release(&mut self.results, at, previous)
                {
                    nodes.insert(node);
                }
            }
        }
        nodes
    }

    /// Whether the scanned activation binds proven string arguments
    /// (`source_arguments`).
    pub fn binds_activation_arguments(&self) -> bool {
        !self.evaluators[&ScopeId::MODULE]
            .policy
            .activation_arguments
            .is_empty()
    }

    pub(super) fn has_initializer_activation(&self) -> bool {
        self.initializer_activation
    }

    /// The import operation still uses the import system's canonical
    /// members at this point, after evaluating its operands.
    pub(super) fn initializer_import_is_canonical(&mut self, call: NodeId) -> bool {
        self.evaluator(self.table.owner(call)).is_some_and(|owner| {
            owner
                .point_of(call)
                .is_some_and(|at| owner.canonical_imports_available(at))
        })
    }

    /// Retain the candidate sites whose callee and captures cannot be
    /// invalidated before the call by an omitted effect.
    pub(super) fn safe_initializer_call_sites(
        &mut self,
        sites: impl Iterator<Item = NodeId>,
    ) -> HashSet<NodeId> {
        let Some(boundaries) = self
            .evaluators
            .get_mut(&ScopeId::MODULE)
            .and_then(|module| module.initializer_boundaries(&mut self.results))
        else {
            return HashSet::new();
        };
        let ssa = self.table.graphs[ScopeId::MODULE.index()].ssa();
        sites
            .filter(|&site| {
                ssa.initializer_call(site)
                    .is_some_and(|row| boundaries.admits_call(row.callee))
            })
            .collect()
    }

    /// Run a scan against the immediate function entry. Only the settled
    /// module evaluator and result arena are shared with the ordinary scan;
    /// all evaluated descendants belong to this activation's scope map.
    pub(super) fn with_initializer_activation<T>(
        &mut self,
        site: NodeId,
        definition: NodeId,
        scan: impl FnOnce(&mut Self) -> Option<T>,
    ) -> Option<T> {
        if self.initializer_activation
            || self.initializer_function_definition(site) != Some(definition)
        {
            return None;
        }
        let ssa = self.table.graphs[ScopeId::MODULE.index()].ssa();
        let row = ssa.initializer_call(site)?;
        let scope = self.table.scopes.scope_of(definition)?;
        if row.definition != definition
            || self.table.owner(site) != ScopeId::MODULE
            || self.table.scopes.scope(scope).parent != Some(ScopeId::MODULE)
        {
            return None;
        }
        let module = self.evaluators.get_mut(&ScopeId::MODULE)?;
        let mut entries = HashMap::new();
        for &(var, value) in &row.captures {
            let var = ssa.var(var);
            if var.storage != Storage::Global {
                return None;
            }
            let mut resolution = module.resolve(&self.results, value);
            let data = self.results.get(resolution.result);
            if !data.recursively_stable
                || data.class_call_proofs & crate::facts::result::MUTABLE_CLASS_PROOFS != 0
            {
                // Keep possible origins while dropping mutable contents and hook contracts.
                resolution.result = self.results.without_value_facts(resolution.result);
            }
            entries.insert(*var, resolution);
        }
        let body = Evaluator::new_scope(
            self.tree,
            self.table,
            module.policy,
            module.callback,
            scope,
            entries,
            module.tainted_before(row.callee),
        );
        let mut body = body;
        body.initializer_globals = true;
        let body = module.function_body(&mut self.results, definition, body);
        let module = self.evaluators.remove(&ScopeId::MODULE)?;
        let saved = std::mem::replace(
            &mut self.evaluators,
            HashMap::from([(ScopeId::MODULE, module), (scope, body)]),
        );
        self.initializer_activation = true;
        let result = self
            .initializer_body_is_safe(scope)
            .then(|| scan(self))
            .flatten();
        self.initializer_activation = false;
        let module = self
            .evaluators
            .remove(&ScopeId::MODULE)
            .expect("the initializer scan retains the module evaluator");
        self.evaluators = saved;
        self.evaluators.insert(ScopeId::MODULE, module);
        result
    }

    fn initializer_body_is_safe(&mut self, root: ScopeId) -> bool {
        let mut seen = HashSet::new();
        let mut work = vec![root];
        while let Some(scope) = work.pop() {
            if !seen.insert(scope) {
                continue;
            }
            if self.evaluator(scope).is_none() {
                return false;
            }
            let evaluator = self.evaluators.get_mut(&scope).expect("solved above");
            if evaluator.dynamic_namespace {
                return false;
            }
            let Some(boundaries) = evaluator.initializer_boundaries(&mut self.results) else {
                return false;
            };
            if boundaries.blocks.iter().any(InitializerBlock::has_boundary) {
                return false;
            }
            work.extend(boundaries.nested);
        }
        true
    }

    /// The module table the evaluation solves.
    pub fn table(&self) -> &'a ModuleTable {
        self.table
    }

    /// The evaluator of a module, class or function body scope; `None` for
    /// a comprehension scope.
    fn evaluator(&mut self, scope: ScopeId) -> Option<&mut Evaluator<'a>> {
        if !self.evaluators.contains_key(&scope) {
            use crate::closed_world::scope::ScopeKind;
            let info = self.table.scopes.scope(scope);
            let (kind, mut parent, definition) = (info.kind, info.parent?, info.node);
            // A list, set or dict comprehension's code runs in its definer's
            // evaluator, which defines what the comprehension defines.
            while let parent_info = self.table.scopes.scope(parent)
                && parent_info.kind == ScopeKind::Comprehension
                && !matches!(self.tree.node(parent_info.node), Node::GeneratorExp { .. })
            {
                parent = parent_info.parent?;
            }
            self.evaluator(parent)?;
            let parent = self.evaluators.get_mut(&parent)?;
            let body = match kind {
                ScopeKind::Class => parent.class_body(&mut self.results, definition)?,
                ScopeKind::Function | ScopeKind::Annotation => {
                    parent.activation_body(&mut self.results, definition)?
                }
                // List, set and dict comprehensions run inline in their
                // definer's graph; a generator expression has its own body.
                ScopeKind::Comprehension
                    if matches!(self.tree.node(definition), Node::GeneratorExp { .. }) =>
                {
                    parent.activation_body(&mut self.results, definition)?
                }
                ScopeKind::Module | ScopeKind::Comprehension => return None,
            };
            self.evaluators.insert(scope, body);
        }
        self.evaluators.get_mut(&scope)
    }

    fn fact(&mut self, node: NodeId) -> Option<Fact> {
        let scope = self.table.owner(node);
        self.evaluator(scope)?;
        let evaluator = self.evaluators.get_mut(&scope)?;
        Some(evaluator.expression(&mut self.results, node))
    }

    pub(super) fn import_succeeded(&self, block: super::cfg::BlockId) -> bool {
        self.evaluators[&ScopeId::MODULE]
            .callback
            .import_succeeded(block)
    }

    /// The static truth of a module- or class-body expression, when known.
    pub fn truth(&mut self, node: NodeId) -> Option<bool> {
        let fact = self.fact(node)?;
        self.results.get(fact.result).truth
    }

    /// The identities of a module- or class-body expression.
    pub fn identities(&mut self, node: NodeId) -> IdentityMask {
        self.fact(node)
            .map_or(OTHER_IDENTITY, |fact| fact.identities)
    }

    /// Recover the exact initializer definition read by an operand-free
    /// call. An intervening clobber or join needs a separate proof.
    pub(super) fn initializer_function_definition(&mut self, call: NodeId) -> Option<NodeId> {
        if self.table.owner(call) != ScopeId::MODULE {
            return None;
        }
        let ssa = self.table.graphs[ScopeId::MODULE.index()].ssa();
        let input = ssa.initializer_call(call)?;
        let Event::Read { node: func, .. } = event(self.table, ScopeId::MODULE, input.callee)
        else {
            return None;
        };
        let evaluator = self.evaluators.get_mut(&ScopeId::MODULE)?;
        if !matches!(evaluator.policy.code_rebinding, CodeRebinding::Closed)
            || evaluator.reads.get(func)?.0 != input.callee
        {
            return None;
        }
        let callee = evaluator.expression(&mut self.results, *func);
        evaluator.source_function_read(&mut self.results, *func, callee)?;
        input
            .truth_conversions
            .iter()
            .all(|effect| evaluator.active.get(effect) == Some(&false))
            .then_some(input.definition)
    }

    /// Every expression identity a function body's activation evaluates
    /// (not a nested scope's body), for the function defined by `definition`.
    pub fn function_identities(&mut self, definition: NodeId) -> Vec<(NodeId, IdentityMask)> {
        let Some(scope) = self.table.scopes.scope_of(definition) else {
            return Vec::new();
        };
        let mut facts = Vec::new();
        for node in self.tree.walk(definition) {
            let owner = self.table.owner(node);
            if self.tree.node(node).is_expr()
                && (owner == scope || self.table.scopes.scope(owner).kind == ScopeKind::Annotation)
            {
                facts.push((node, self.identities(node)));
            }
        }
        facts
    }

    /// The source origins and exposed source origins of an expression's
    /// value (`StaticExpressionResult.source_origins`, `.exposed_source_origins`).
    pub fn origins(&mut self, node: NodeId) -> Option<(Vec<SourceKey>, Vec<SourceKey>)> {
        let fact = self.fact(node)?;
        let data = self.results.get(fact.result);
        Some((
            self.results.keys(data.source_origins).to_vec(),
            self.results.keys(data.exposed_source_origins).to_vec(),
        ))
    }

    /// The solved module-scope value at an SSA exit, without a builtin
    /// fallback. Return direct origins so a container holding a callable
    /// does not make that callable the value of the module binding.
    pub(super) fn initializer_exit_value(&self, value: ValueId) -> InitializerExitValue<'_> {
        let resolution = self.evaluators[&ScopeId::MODULE].memo[value.index()]
            .expect("settled initializer value");
        let data = self.results.get(resolution.result);
        InitializerExitValue {
            identities: resolution.identities,
            origins: self.results.keys(data.source_origins),
        }
    }

    /// The source origins and exposed source origins of the elements `node`'s
    /// iteration yields, read at `source` (`yield from`'s element projection).
    pub fn element_origins(
        &mut self,
        node: NodeId,
        source: SourceKey,
    ) -> Option<(Vec<SourceKey>, Vec<SourceKey>)> {
        let fact = self.fact(node)?;
        let unknown = self.results.unknown;
        let element = self
            .results
            .iterable_element(fact.result)
            .unwrap_or(unknown);
        let scope = self.table.owner(node);
        let evaluator = self.evaluators.get_mut(&scope)?;
        let read = ElementRead {
            source,
            protocol: ElementProtocol::Iterate,
            key: None,
        };
        let selected = source_element(
            &mut self.results,
            &mut evaluator.elements,
            read,
            fact.result,
            element,
        );
        let data = self.results.get(selected);
        Some((
            self.results.keys(data.source_origins).to_vec(),
            self.results.keys(data.exposed_source_origins).to_vec(),
        ))
    }

    /// The evaluators of `scopes` that exist, the unit's analysis.
    fn unit_evaluators<'s>(
        &'s self,
        scopes: &'s std::collections::HashSet<ScopeId>,
    ) -> impl Iterator<Item = &'s Evaluator<'a>> + 's {
        self.evaluators
            .iter()
            .filter(|(scope, _)| scopes.contains(scope))
            .map(|(_, evaluator)| evaluator)
    }

    /// The source elements the evaluation of `scopes` projected inside
    /// `region` (`in_region`), or everywhere, in key order.
    pub fn source_elements(
        &self,
        region: Option<SourceKey>,
        scopes: &std::collections::HashSet<ScopeId>,
    ) -> Vec<SourceElement> {
        let mut rows: Vec<SourceElement> = self
            .unit_evaluators(scopes)
            .flat_map(|evaluator| evaluator.elements.values())
            .filter(|row| region.is_none_or(|region| contains(region, row.source)))
            .cloned()
            .collect();
        rows.sort_by_key(|row| row.source);
        rows
    }

    /// The completions of source values the evaluation of `scopes` made
    /// inside `region`, or everywhere, in key order.
    pub fn source_completions(
        &self,
        region: Option<SourceKey>,
        scopes: &std::collections::HashSet<ScopeId>,
    ) -> Vec<(SourceKey, Vec<SourceKey>)> {
        let mut rows: std::collections::BTreeMap<SourceKey, Vec<SourceKey>> = Default::default();
        for evaluator in self.unit_evaluators(scopes) {
            for (&site, origins) in &evaluator.completions {
                if region.is_none_or(|region| contains(region, site)) {
                    let row = rows.entry(site).or_default();
                    row.extend_from_slice(origins);
                    row.sort();
                    row.dedup();
                }
            }
        }
        rows.into_iter().collect()
    }

    /// The deferred executions `node`'s evaluation records in the unit's
    /// scopes, in Python's sort order.
    ///
    /// `opaque` is the unit's premise (`opaque_activation_sources`): a call
    /// of source functions whose activation group meets it, or any such
    /// call when the premise is absent, exposes its operands generically.
    pub fn node_deferred(
        &self,
        node: NodeId,
        scopes: &std::collections::HashSet<ScopeId>,
        opaque: Option<&[SourceKey]>,
        read_opaque: &mut bool,
        projected: &mut Vec<Deferred>,
    ) -> Vec<crate::facts::result::Deferred> {
        let mut refs: Vec<crate::facts::result::Deferred> = Vec::new();
        for evaluator in self.unit_evaluators(scopes) {
            refs.extend(
                evaluator
                    .deferred_rows
                    .get(&node)
                    .into_iter()
                    .flatten()
                    .copied(),
            );
            for guarded in evaluator.guarded_rows.get(&node).into_iter().flatten() {
                *read_opaque = true;
                let generic = opaque.is_none_or(|opaque| {
                    guarded.group.iter().any(|origin| opaque.contains(origin))
                });
                if !generic
                    && guarded
                        .group
                        .iter()
                        .any(|key| key.kind == SourceKind::Attribute)
                {
                    // The program must still prove the selected providers.
                    projected.extend_from_slice(&guarded.opaque);
                }
                refs.extend(if generic {
                    &guarded.opaque
                } else {
                    &guarded.owned
                });
            }
        }
        crate::closed_world::deferred::sorted(refs)
    }

    /// Solve the body of every scope in `scopes` that has one, so each
    /// projection over the unit sees every scope's records, not only those
    /// a fact query happened to solve first.
    pub fn solve_scopes(&mut self, scopes: &std::collections::HashSet<ScopeId>) {
        let mut ordered: Vec<ScopeId> = scopes.iter().copied().collect();
        ordered.sort();
        for scope in ordered {
            self.evaluator(scope);
        }
    }

    /// Derive the iteration facts of the loops the evaluators of `scopes`
    /// run, after the unit's executed expressions are evaluated.
    pub fn prepare_iterations(&mut self, scopes: &std::collections::HashSet<ScopeId>) {
        for (scope, evaluator) in self.evaluators.iter_mut() {
            if scopes.contains(scope) {
                evaluator.iterations(&mut self.results);
            }
        }
    }

    /// The iteration fact rows of a loop (`iteration_fact`), joined across
    /// the evaluators of `scopes`.
    pub fn node_iteration(
        &self,
        node: NodeId,
        scopes: &std::collections::HashSet<ScopeId>,
    ) -> Vec<Deferred> {
        let refs: Vec<Deferred> = self
            .unit_evaluators(scopes)
            .filter_map(|evaluator| evaluator.iteration_rows.get(&node))
            .flatten()
            .copied()
            .collect();
        crate::closed_world::deferred::sorted(refs)
    }

    pub(super) fn has_published_call(&self, site: SourceKey) -> bool {
        self.evaluators
            .values()
            .any(|evaluator| evaluator.calls.contains_key(&site))
    }

    /// The source calls the evaluation of `scopes` published inside
    /// `region`, or everywhere, in key order, joined across scopes.
    pub fn source_calls(
        &self,
        region: Option<SourceKey>,
        scopes: &std::collections::HashSet<ScopeId>,
    ) -> Vec<SourceCall> {
        let mut calls: HashMap<SourceKey, SourceCall> = HashMap::new();
        for evaluator in self.unit_evaluators(scopes) {
            for call in evaluator.calls.values() {
                if region.is_none_or(|region| contains(region, call.owner)) {
                    publish_call(&mut calls, call.clone());
                }
            }
        }
        let mut rows: Vec<SourceCall> = calls.into_values().collect();
        rows.sort_by_key(|call| call.owner);
        rows
    }

    /// The calls the evaluation of `scopes` dispatches by member name inside
    /// `region`, or everywhere, in key order, joined across scopes.
    pub fn source_member_calls(
        &self,
        region: Option<SourceKey>,
        scopes: &std::collections::HashSet<ScopeId>,
    ) -> Vec<MemberCall> {
        let mut calls: HashMap<SourceKey, SourceCall> = HashMap::new();
        let mut names: HashMap<SourceKey, (Box<str>, SourceKey, Vec<SourceKey>)> = HashMap::new();
        for evaluator in self.unit_evaluators(scopes) {
            for call in evaluator.member_call_rows.values() {
                if region.is_none_or(|region| contains(region, call.owner)) {
                    names
                        .entry(call.owner)
                        .or_insert_with(|| evaluator.member_calls[&call.owner].clone());
                    publish_call(&mut calls, call.clone());
                }
            }
        }
        let mut rows: Vec<MemberCall> = calls
            .into_values()
            .map(|call| {
                let (member, selection, supers) = names[&call.owner].clone();
                MemberCall {
                    member,
                    selection,
                    supers,
                    call,
                }
            })
            .collect();
        rows.sort_by_key(|row| row.call.owner);
        rows
    }

    pub(super) fn runtime_values(
        &self,
        region: Option<SourceKey>,
        scopes: &HashSet<ScopeId>,
    ) -> Vec<(SourceKey, RuntimeValue)> {
        let mut rows: Vec<_> = self
            .unit_evaluators(scopes)
            .flat_map(|scope| scope.runtime_values.iter().copied())
            .filter(|(site, _)| region.is_none_or(|region| contains(region, *site)))
            .collect();
        rows.sort_unstable_by_key(|(site, value)| {
            let (kind, entry, copied) = match *value {
                RuntimeValue::Entry(entry) => (0, Some(entry.key()), None),
                RuntimeValue::Namespace => (1, None, None),
                RuntimeValue::Getter => (2, None, None),
                RuntimeValue::Reflector => (3, None, None),
                RuntimeValue::Copied(operand) => (4, None, Some(operand)),
                RuntimeValue::Importers(name) => (5 + name as u64, None, None),
            };
            (*site, kind, entry, copied)
        });
        rows.dedup();
        rows
    }

    /// The member selections the evaluation of `scopes` published inside
    /// `region`, or everywhere, in (site, member) order, each with its
    /// receivers joined across scopes.
    pub fn source_attributes(
        &self,
        region: Option<SourceKey>,
        scopes: &std::collections::HashSet<ScopeId>,
    ) -> Vec<SourceAttribute> {
        let mut rows: std::collections::BTreeMap<(SourceKey, Box<str>), Vec<SourceKey>> =
            Default::default();
        for evaluator in self.unit_evaluators(scopes) {
            for (&site, selections) in &evaluator.attributes {
                if !region.is_none_or(|region| contains(region, site)) {
                    continue;
                }
                for (name, receivers) in selections {
                    let row = rows.entry((site, name.clone())).or_default();
                    row.extend_from_slice(receivers);
                    row.sort();
                    row.dedup();
                }
            }
        }
        rows.into_iter()
            .map(|((source, name), receivers)| SourceAttribute {
                source,
                name,
                receivers,
            })
            .collect()
    }

    /// The member facts of the class statements the evaluation of `scopes`
    /// executed inside `region`, or everywhere, in key order.
    pub fn source_classes(
        &self,
        region: Option<SourceKey>,
        scopes: &std::collections::HashSet<ScopeId>,
    ) -> Vec<SourceClass> {
        let mut rows: std::collections::BTreeMap<SourceKey, SourceClass> = Default::default();
        for evaluator in self.unit_evaluators(scopes) {
            for (&source, class) in &evaluator.classes {
                if region.is_none_or(|region| contains(region, source)) {
                    rows.insert(source, class.clone());
                }
            }
        }
        rows.into_values().collect()
    }

    /// What a demand reads of an expression's value: its source origins,
    /// exposed origins, deferred executions (direct and exposed) and whether
    /// it exposes the module's globals.
    pub fn demand_view(&mut self, node: NodeId) -> Option<DemandView> {
        let fact = self.fact(node)?;
        let data = self.results.get(fact.result);
        Some(DemandView {
            origins: self.results.keys(data.source_origins).to_vec(),
            exposed: self.results.keys(data.exposed_source_origins).to_vec(),
            deferred: self.results.deferred_set(data.deferred).to_vec(),
            exposed_deferred: self.results.deferred_set(data.exposed_deferred).to_vec(),
            exposes_module_globals: data.exposes_module_globals,
        })
    }

    /// An expression's value as import metadata
    /// (`metadata_value_from_result`): a known string, `None`, another known
    /// kind (invalid), or unknown.
    pub fn metadata_value(&mut self, node: NodeId) -> crate::closed_world::scan::MetadataValue {
        use crate::closed_world::scan::MetadataValue;
        let Some(fact) = self.fact(node) else {
            return MetadataValue::Unknown;
        };
        self.metadata_result(fact.result)
    }

    fn metadata_result(&self, result: ResultId) -> crate::closed_world::scan::MetadataValue {
        use crate::closed_world::scan::MetadataValue;
        use crate::facts::result::{Kind, LiteralKey};
        let data = self.results.get(result);
        match data.kind {
            Kind::NoneType => MetadataValue::None,
            Kind::Str => match data.value.as_ref() {
                Some(LiteralKey(crate::value::Scalar::Str(text))) => {
                    text.as_utf8().map_or(MetadataValue::Unknown, |text| {
                        MetadataValue::Known(text.into())
                    })
                }
                _ => MetadataValue::Unknown,
            },
            Kind::Unknown => MetadataValue::Unknown,
            _ => MetadataValue::Invalid,
        }
    }

    /// The known value of a module- or class-body expression
    /// (`StaticExpressionResult.value` when `value_known`).
    pub fn value(&mut self, node: NodeId) -> Option<crate::value::Scalar> {
        let fact = self.fact(node)?;
        self.results
            .get(fact.result)
            .value
            .as_ref()
            .map(|key| key.0.clone())
    }

    /// Every name `node` may be, or `None` when it may be another value.
    pub(crate) fn closed_names(&mut self, node: NodeId) -> Option<StringSet> {
        let fact = self.fact(node)?;
        let premise = self.evaluators[&self.table.owner(node)].callback;
        closed_names(&self.results, premise, fact.result)
    }

    /// A callback can erase the exact value without erasing the reaching
    /// store. Observe only this read's definitions, never later writers.
    /// Only an explicit package operand can borrow the loader's value.
    pub(super) fn import_spellings(&mut self, node: NodeId, loader: Option<String>) -> Vec<String> {
        let mut names = Vec::new();
        if let Some(fact) = self.fact(node) {
            self.extend_strings(fact.result, &mut names);
        }
        let package =
            matches!(self.tree.node(node), Node::Name { id, .. } if id.as_ref() == "__package__");
        self.reaching_name(node, |eval, scope, id, def| match def {
            ValueDef::Entry(_) if package && scope == ScopeId::MODULE => {
                names.extend(loader.iter().cloned());
            }
            ValueDef::Write(at) => {
                let (_, result) = eval.write_witness(scope, id, *at);
                eval.extend_strings(result, &mut names);
            }
            _ => {}
        });
        names.sort_unstable();
        names.dedup();
        names
    }

    /// A class store may run a mapping callback. Its input is still a
    /// possible value even when the public binding has lost all precision.
    fn write_witness(
        &mut self,
        scope: ScopeId,
        id: ValueId,
        at: EventRef,
    ) -> (IdentityMask, ResultId) {
        if let Event::Write { var, source, .. } = event(self.table, scope, at)
            && var.storage == Storage::ClassNamespace
            && matches!(source, WriteSource::Value(_) | WriteSource::Import(_))
        {
            // Recover the input to the namespace store, before a custom
            // mapping can erase its identity. This also covers import aliases.
            let frame = self
                .evaluators
                .get_mut(&scope)
                .expect("evaluated reaching write");
            let value = frame.written(&mut self.results, *source, at);
            return (value.identities, value.result);
        }
        let value = self.evaluators[&scope].resolve(&self.results, id);
        (value.identities, value.result)
    }

    /// A dynamic class namespace can still return a reaching importer.
    /// This is file evidence only and must not authorize a direct call.
    pub(super) fn class_callee_may_be(&mut self, node: NodeId, target: PythonIdentity) -> bool {
        if self.table.scopes.scope(self.table.owner(node)).kind != ScopeKind::Class {
            return false;
        }
        // Follow only reaching writes and the member path requested by
        // this call. Loop-carried aliases may lead back to the same read.
        let tree = self.tree;
        let mut pending = vec![(node, target)];
        let mut seen = HashSet::new();
        while let Some((operand, wanted)) = pending.pop() {
            if !seen.insert((operand, wanted)) {
                continue;
            }
            match tree.node(operand) {
                Node::NamedExpr { value, .. } => pending.push((*value, wanted)),
                Node::IfExp { test, body, orelse } => match self.truth(*test) {
                    Some(true) => pending.push((*body, wanted)),
                    Some(false) => pending.push((*orelse, wanted)),
                    None => pending.extend([(*body, wanted), (*orelse, wanted)]),
                },
                Node::BoolOp { op, values } => {
                    let advance = *op == ruff_python_ast::BoolOp::And;
                    for (i, &item) in values.iter().enumerate() {
                        let truth = self.truth(item);
                        if i + 1 == values.len() || truth != Some(advance) {
                            pending.push((item, wanted));
                        }
                        if truth == Some(!advance) {
                            break;
                        }
                    }
                }
                Node::Name { .. } => {
                    let mut found = false;
                    self.reaching_name(operand, |eval, scope, id, def| {
                        if let ValueDef::Write(at) = *def {
                            if eval
                                .write_witness(scope, id, at)
                                .0
                                .intersects(wanted.mask())
                            {
                                found = true;
                            } else if let Event::Write {
                                source: WriteSource::Value(rhs),
                                ..
                            } = event(eval.table, scope, at)
                            {
                                pending.push((*rhs, wanted));
                            }
                        }
                    });
                    if found {
                        return true;
                    }
                }
                Node::Attribute { value, attr, .. } => {
                    if let Some(frame) = self.evaluators.get(&self.table.owner(operand))
                        && let Some(at) = frame.point_of(operand)
                    {
                        for &(owner, member, _) in canonical_member_identities(attr) {
                            if member == wanted
                                && frame
                                    .member_value(owner.mask(), attr, at)
                                    .intersects(wanted.mask())
                            {
                                pending.push((*value, owner));
                            }
                        }
                    }
                }
                _ => {}
            }
        }
        false
    }

    fn extend_strings(&self, result: ResultId, names: &mut Vec<String>) {
        names.extend(
            self.results
                .string_witnesses(result)
                .iter()
                .filter_map(|s| s.as_utf8().map(str::to_owned)),
        );
    }

    /// An eager class can publish globals even when it reads none. Follow
    /// its exit for just the requested binding. A conditional write passes
    /// its unchanged arm through to the SSA value before class construction.
    fn class_exit(&self, scope: ScopeId, effect: EventRef, var: Var) -> Option<(ScopeId, ValueId)> {
        if var.storage != Storage::Global || self.table.scopes.class_globals.is_empty() {
            return None;
        }
        let Event::Effect {
            node,
            kind: EffectKind::Operation,
        } = event(self.table, scope, effect)
        else {
            return None;
        };
        let globals = self.table.scopes.class_globals.get(node)?;
        if !globals.contains(self.table.names.get(var.name)) {
            return None;
        }
        let child = self.table.scopes.scope_of(*node)?;
        let ssa = self.table.graphs[child.index()].ssa();
        ssa.exits
            .iter()
            .find_map(|&(slot, id)| (*ssa.var(slot) == var).then_some((child, id)))
    }

    fn reaching_slot(&self, scope: ScopeId, read: ValueId, var: Var) -> Vec<(ScopeId, ValueId)> {
        let ssa = self.table.graphs[scope.index()].ssa();
        let mut published = Vec::new();
        let mut result = ssa
            .reaching_through(read, |effect| {
                let Some((child, exit)) = self.class_exit(scope, effect, var) else {
                    return true;
                };
                let mut entry = false;
                for (owner, id) in self.reaching_slot(child, exit, var) {
                    if matches!(
                        self.table.graphs[owner.index()].ssa().value(id),
                        ValueDef::Entry(_)
                    ) {
                        entry = true;
                    } else {
                        published.push((owner, id));
                    }
                }
                entry
            })
            .map(|id| (scope, id))
            .collect::<Vec<_>>();
        result.append(&mut published);
        result
    }

    /// Collect only witnesses, never static proof. Entry passes through a
    /// class to its definition site. A delete removes a global, and a
    /// reaching None can fall through to the next metadata field.
    fn import_alternatives(&mut self, node: NodeId, field: ImportSlot) -> ImportAlternatives {
        use crate::facts::result::Kind;
        let mut alternatives = ImportAlternatives::default();
        for (scope, reads) in self.import_frames(node) {
            let mut entry = false;
            for (owner, id) in self.reaching_slot(scope, reads[field as usize], field.var()) {
                let ssa = self.table.graphs[owner.index()].ssa();
                match ssa.value(id) {
                    ValueDef::Entry(_) => entry = true,
                    ValueDef::Delete(_) => alternatives.absent = true,
                    ValueDef::Write(_) => {
                        alternatives.written = true;
                        if matches!(field, ImportSlot::Path) {
                            continue;
                        }
                        if self.evaluator(owner).is_none() {
                            continue;
                        }
                        let result = self.evaluators[&owner].resolve(&self.results, id).result;
                        alternatives.none |= self
                            .results
                            .get(result)
                            .scalar_kinds
                            .contains(Kind::NoneType);
                        if matches!(field, ImportSlot::Package | ImportSlot::Name) {
                            self.extend_strings(result, &mut alternatives.names);
                        }
                    }
                    _ => {}
                }
            }
            if !entry {
                break;
            }
            alternatives.loader = scope == ScopeId::MODULE;
        }
        alternatives
    }

    pub(super) fn statement_packages(
        &mut self,
        node: NodeId,
        context: &super::scan::ModuleContext<'_>,
    ) -> Vec<String> {
        let package = self.import_alternatives(node, ImportSlot::Package);
        let mut names = package.names;
        let mut loader = package.loader;
        if package.absent || package.none {
            let spec = self.import_alternatives(node, ImportSlot::Spec);
            loader |= spec.loader;
            if spec.absent || spec.none {
                let mut name = self.import_alternatives(node, ImportSlot::Name);
                if name.loader {
                    name.names.extend(context.module_name.map(str::to_owned));
                }
                let path = self.import_alternatives(node, ImportSlot::Path);
                for spelling in name.names {
                    if (path.absent || path.loader && !context.is_package)
                        && let Some((parent, _)) = spelling.rsplit_once('.')
                    {
                        names.push(parent.to_owned());
                    }
                    if path.written || path.loader && context.is_package {
                        names.push(spelling);
                    }
                }
            }
        }
        if loader {
            names.extend(context.package().map(str::to_owned));
        }
        names
    }

    /// A statement consults globals, regardless of a class namespace.
    /// An entry definition in an eager body continues at its definition
    /// event in the enclosing graph. Never cross a deferred activation.
    fn import_frames(&self, node: NodeId) -> impl Iterator<Item = (ScopeId, [ValueId; 4])> + 'a {
        let table = self.table;
        std::iter::successors(Some(node), move |&site| {
            let scope = table.scopes.scope(table.owner(site));
            (scope.kind == ScopeKind::Class).then_some(scope.node)
        })
        .map_while(move |site| {
            let scope = table.owner(site);
            let reads = table.graphs[scope.index()].ssa().import_read(site)?;
            Some((scope, reads))
        })
    }

    /// An initializer read forces only aliases reaching the actual operand.
    pub(super) fn reaching_imports(&mut self, node: NodeId, aliases: &mut HashSet<NodeId>) {
        if self.evaluator(self.table.owner(node)).is_none() {
            return;
        }
        self.reaching_name(node, |eval, scope, _, def| {
            if let ValueDef::Write(at) = *def
                && let Event::Write {
                    source: WriteSource::Import(alias),
                    ..
                } = event(eval.table, scope, at)
            {
                aliases.insert(*alias);
            }
        });
    }

    /// Both lazy alias reads and explicit package arguments use ordinary
    /// name resolution. A class-local miss consults globals at definition
    /// time, skipping all enclosing class namespaces.
    fn reaching_name(
        &mut self,
        node: NodeId,
        mut visit: impl FnMut(&mut Self, ScopeId, ValueId, &ValueDef),
    ) {
        let table = self.table;
        let mut scope = table.owner(node);
        let Some((_, mut var, mut read)) = self
            .evaluators
            .get(&scope)
            .and_then(|frame| frame.reads.get(&node).copied())
        else {
            return;
        };
        if !matches!(var.storage, Storage::Global | Storage::ClassNamespace) {
            return;
        }
        loop {
            let mut needs_global = false;
            for (origin, id) in self.reaching_slot(scope, read, var) {
                if self.evaluator(origin).is_none() {
                    continue;
                }
                let ssa = table.graphs[origin.index()].ssa();
                match *ssa.value(id) {
                    ValueDef::Entry(_) if scope != ScopeId::MODULE => needs_global = true,
                    ValueDef::Delete(_) if var.storage == Storage::ClassNamespace => {
                        needs_global = true
                    }
                    _ => visit(self, origin, id, ssa.value(id)),
                }
            }
            let owner = table.scopes.scope(scope);
            if !needs_global || owner.kind != ScopeKind::Class {
                break;
            }
            scope = table.owner(owner.node);
            var.storage = Storage::Global;
            let Some(&capture) = self.evaluators[&scope].captures.get(&(owner.node, var)) else {
                break;
            };
            read = capture;
        }
    }

    /// Missing or unresolved items never erase a witnessed member.
    pub(super) fn fromlist(&mut self, node: NodeId) -> FromList {
        use crate::facts::result::{Kind, LiteralKey};
        let truth = self.truth(node);
        if let Some(fact) = self.fact(node) {
            let data = self.results.get(fact.result);
            if matches!(data.kind, Kind::Tuple | Kind::List)
                && let Some(items) = data.items
            {
                let items = self.results.item_list(items);
                let names: Vec<_> = items
                    .iter()
                    .filter_map(|item| match self.results.get(item.result).value.as_ref() {
                        Some(LiteralKey(crate::value::Scalar::Str(text))) if !item.expanded => {
                            text.as_utf8().map(str::to_owned)
                        }
                        _ => None,
                    })
                    .collect();
                return FromList {
                    complete: names.len() == items.len(),
                    names,
                    truth,
                };
            }
        }
        // A proven falsy value skips the fromlist protocol.
        FromList {
            names: Vec::new(),
            complete: truth == Some(false) && self.value(node).is_some(),
            truth,
        }
    }

    /// A clean write cuts off earlier definitions. Only an unchanged entry
    /// reaches the enclosing class or loader. Joins still supply witnesses
    /// through statement_packages, never a definite loader identity.
    fn import_binding(&self, node: NodeId, field: ImportSlot) -> ImportBinding {
        for (scope, reads) in self.import_frames(node) {
            let graph = &self.table.graphs[scope.index()];
            let ssa = graph.ssa();
            let frame = &self.evaluators[&scope];
            let mut id = reads[field as usize];
            let value = frame.resolve(&self.results, id);
            if !value.star_clean || (!value.clean && frame.callback.admits(field.var().name)) {
                return ImportBinding::Unknown;
            }
            while let ValueDef::Clobber { prev, effect, .. } = *ssa.value(id) {
                if self.class_exit(scope, effect, field.var()).is_some() {
                    return ImportBinding::Unknown;
                }
                id = prev;
            }
            match ssa.value(id) {
                ValueDef::Entry(_) if scope == ScopeId::MODULE => return ImportBinding::Loader,
                ValueDef::Entry(_) => continue,
                ValueDef::Delete(_) => return ImportBinding::Absent,
                ValueDef::Write(_) => {
                    return ImportBinding::Written(self.metadata_result(value.result));
                }
                _ => return ImportBinding::Unknown,
            }
        }
        ImportBinding::Unknown
    }

    pub(super) fn relative_import_anchor(
        &mut self,
        node: NodeId,
        context: &super::scan::ModuleContext<'_>,
    ) -> LoaderImportAnchor {
        use super::scan::MetadataValue;
        use ImportBinding::{Absent, Loader, Written};
        use LoaderImportAnchor::{ExplicitPackage, PackageAndSpec, PackageOnly, UnknownPackage};

        if self.initializer_activation {
            return UnknownPackage;
        }
        let scope = self.table.owner(node);
        let mut outer = scope;
        while self.table.scopes.scope(outer).kind == ScopeKind::Class {
            outer = self.table.owner(self.table.scopes.scope(outer).node);
        }
        if outer != ScopeId::MODULE {
            // A deferred body can observe writes after its definition. Only
            // borrow the loader when no module write or callback can replace it.
            let module = &self.evaluators[&ScopeId::MODULE];
            let graph = &self.table.graphs[ScopeId::MODULE.index()];
            let intact = |var: Var| {
                !module.callback.admits(var.name)
                    && !graph.ssa().overwrites.iter().any(|&(at, _)| {
                        match event(self.table, ScopeId::MODULE, at) {
                            Event::Write {
                                var: target,
                                source,
                                ..
                            } => *target == var && source.binds(),
                            Event::Delete { var: target, .. } => *target == var,
                            _ => false,
                        }
                    })
            };
            return if !intact(ImportSlot::Package.var()) {
                UnknownPackage
            } else if intact(ImportSlot::Spec.var()) {
                PackageAndSpec
            } else {
                PackageOnly
            };
        }
        if self.evaluator(scope).is_none() {
            return UnknownPackage;
        }
        match self.import_binding(node, ImportSlot::Package) {
            Loader if self.import_binding(node, ImportSlot::Spec) == Loader => PackageAndSpec,
            Loader => PackageOnly,
            Written(MetadataValue::Known(package)) => ExplicitPackage(package),
            Absent | Written(MetadataValue::None) => {
                match self.import_binding(node, ImportSlot::Spec) {
                    // The original spec's parent is independent of any __name__ write.
                    Loader => PackageOnly,
                    Absent | Written(MetadataValue::None) => {
                        let name = match self.import_binding(node, ImportSlot::Name) {
                            Loader => context.module_name.map(str::to_owned),
                            Written(MetadataValue::Known(name)) => Some(name),
                            _ => None,
                        };
                        let Some(name) = name else {
                            return UnknownPackage;
                        };
                        let has_path = match self.import_binding(node, ImportSlot::Path) {
                            Loader => context.is_package,
                            Absent => false,
                            Written(_) => true,
                            _ => return UnknownPackage,
                        };
                        ExplicitPackage(if has_path {
                            name
                        } else {
                            name.rsplit_once('.')
                                .map_or_else(String::new, |(parent, _)| parent.to_owned())
                        })
                    }
                    _ => UnknownPackage,
                }
            }
            _ => UnknownPackage,
        }
    }
}

#[derive(Default)]
struct ImportAlternatives {
    names: Vec<String>,
    loader: bool,
    absent: bool,
    none: bool,
    written: bool,
}

#[derive(PartialEq, Eq)]
enum ImportBinding {
    Loader,
    Absent,
    Written(super::scan::MetadataValue),
    Unknown,
}

/// Relative import metadata that can be borrowed from the loader. A known
/// package can determine the target even when the spec still has to be
/// checked at run time.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) enum LoaderImportAnchor {
    ExplicitPackage(String),
    UnknownPackage,
    PackageOnly,
    PackageAndSpec,
}

/// The names to retain, whether they are exhaustive, and which module
/// __import__ returns are independent observations of the same operand.
pub(super) struct FromList {
    pub(super) names: Vec<String>,
    pub(super) complete: bool,
    pub(super) truth: Option<bool>,
}
