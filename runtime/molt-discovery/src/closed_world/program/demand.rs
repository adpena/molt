//! Source-call demand at the operation boundary. Retain unresolved effects
//! alongside every may-origin: periodic re-evaluation of C3 publications
//! must never turn a normal-exit candidate into proof of an actual import.

use crate::SourceKind;
use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};
use std::sync::{Arc, Weak};

use molt_codegen_abi::{CompletionStep, RuntimeRoot};

use super::ProgramSource;
use super::demand_flow::{Callable, CallableFlow, NamespaceView, Origin, Use, Value};
use super::publication::InitializerPublication;
use super::{
    CatalogModules, CatalogReads, LocalScans, ModuleDiscovery, ModuleId, OwnerEvaluationCache,
    OwnerQuery, OwnerQueryError, ProgramInputError, ProgramModule, ProgramScanCache,
    ReachedProgram, ReachedState,
};
use crate::SourceKey;
use crate::catalog_generated::{
    DemandPhase, DictLookup, ElementProtocol, IMPORT_CALLABLE_IDENTITIES,
};
use crate::closed_world::partitions::{ParameterClass, UNMATCHED_ARGUMENT};
use crate::closed_world::premise::{CallbackWritable, PolicyReads};
use crate::closed_world::scan::{
    Declaration, FunctionKind, ImportedMember, SourceDemand, UnitBody, UnitScan,
};
use crate::closed_world::transfer::{
    MemberCall, RuntimeValue, Selector, SourceCall, SourceClass, UnitPolicyInputs,
};
use crate::facts::intern::{Id, Interner};
use crate::symbol::{Symbol, Symbols, sym};
use crate::tree::Tree;
use molt_codegen_abi::NameId;
use molt_python_identity::PythonIdentity;

/// What a test against a class selects on its metaclass.
const CLASS_TESTS: [NameId; 2] = [NameId::DunderInstancecheck, NameId::DunderSubclasscheck];

/// What one origin of a class member is, which fixes what a call through
/// an instance binds (design 78, 5.6).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum MemberKind {
    /// A source function: the instance binds the first parameter.
    Function,
    /// A `classmethod` descriptor: the class binds the first parameter.
    ClassMethod,
    /// A `staticmethod` descriptor: nothing binds.
    StaticMethod,
    /// A nested class statement: the call constructs it.
    Class,
    /// A member with no source callable.
    Data,
    /// Origins of several kinds, any other origin, or a member the facts
    /// cannot name.
    Opaque,
}

impl MemberKind {
    /// The kind of a definition origin. A descriptor origin is the source of
    /// a `classmethod` or `staticmethod` element row instead
    /// (`SourceDemands::origin_kind`).
    fn of_definition(kind: SourceKind) -> Self {
        match kind {
            SourceKind::FunctionDef | SourceKind::AsyncFunctionDef | SourceKind::Lambda => {
                MemberKind::Function
            }
            SourceKind::ClassDef => MemberKind::Class,
            _ => MemberKind::Opaque,
        }
    }

    fn of_descriptor(binding: Binding) -> Self {
        match binding {
            Binding::Class => MemberKind::ClassMethod,
            Binding::Unbound | Binding::Instance => MemberKind::StaticMethod,
        }
    }

    /// The value a call through an instance invokes when it selects an
    /// origin of this kind: a function binds the instance; a descriptor
    /// or a class is invoked as itself.
    fn instance_callee(self, dispatch: MemberDispatch) -> Value {
        match self {
            MemberKind::Function => Value::Bound(dispatch),
            _ => Value::Member(dispatch),
        }
    }
}

/// What binds a callee's first parameter at a call.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, PartialOrd, Ord)]
enum Binding {
    /// The call's arguments bind the parameters in order.
    Unbound,
    /// An instance of the member's class binds the first parameter.
    Instance,
    /// The class binds the first parameter (`classmethod`).
    Class,
}

#[derive(Debug)]
struct Member {
    name: Symbol,
    kind: MemberKind,
    origins: Option<Vec<SourceKey>>,
}

/// One class statement's member facts, with interned member names in
/// name order.
#[derive(Debug)]
struct ClassFacts {
    bases: Vec<SourceKey>,
    /// The origins of an explicit `metaclass=` argument.
    metaclass: Vec<SourceKey>,
    members: Vec<Member>,
    definitions: Vec<SourceKey>,
    implicit: HashSet<SourceKey>,
    /// The body's own `def` and `class` statements by the name they bind,
    /// in name order.
    defined: Vec<(Symbol, SourceKey)>,
    open: bool,
    known_constructor: bool,
}

/// An instance of `class` that a `super().__new__` call makes. `direct`: the
/// member search follows every base searched so far (`select_super`).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
struct Creation {
    class: Callable,
    direct: bool,
}

impl ClassFacts {
    fn member(&self, name: Symbol) -> Option<&Member> {
        self.members
            .binary_search_by_key(&name.index(), |member| member.name.index())
            .ok()
            .map(|index| &self.members[index])
    }

    /// The body's definitions that bind `name`.
    fn defined(&self, name: Symbol) -> impl Iterator<Item = SourceKey> + '_ {
        let start = self
            .defined
            .partition_point(|(defined, _)| defined.index() < name.index());
        self.defined[start..]
            .iter()
            .take_while(move |(defined, _)| *defined == name)
            .map(|&(_, key)| key)
    }

    /// Every name the class binds: its namespace members and the names of
    /// its body's definitions.
    fn names(&self) -> Vec<Symbol> {
        let mut names: Vec<Symbol> = self
            .members
            .iter()
            .map(|member| member.name)
            .chain(self.defined.iter().map(|&(name, _)| name))
            .collect();
        names.sort_by_key(|name| name.index());
        names.dedup();
        names
    }
}

/// What reaching an import callable adds to the program. The request,
/// owner plan, errors and exposure details belong to the local scanner.
#[derive(PartialEq, Eq, Hash)]
struct ImportEffect {
    source: SourceKey,
    identities: molt_python_identity::IdentityMask,
    modules: Box<[String]>,
    returned_modules: Box<[String]>,
    returned_sources: Box<[SourceKey]>,
}

/// Reusable contributions to a demand solve. Only the open solve keeps a
/// scan across provider advances, and only until it is discarded or its
/// sequence finishes. Only reached calls can select import effects.
#[derive(PartialEq, Eq)]
struct DemandInput {
    body: Arc<UnitBody>,
    calls: Vec<Arc<SourceCall>>,
    member_calls: Vec<Arc<MemberCall>>,
    demands: Arc<[SourceDemand]>,
    call_imports: Vec<Arc<ImportEffect>>,
}

impl std::ops::Deref for DemandInput {
    type Target = UnitBody;
    fn deref(&self) -> &Self::Target {
        &self.body
    }
}

impl DemandInput {
    fn project(scan: &UnitScan) -> Self {
        let call_imports = scan
            .call_imports
            .iter()
            .filter(|row| {
                scan.reached_call_sites
                    .binary_search(&row.site.source)
                    .is_ok()
            })
            .map(|row| {
                Arc::new(ImportEffect {
                    source: row.site.source,
                    identities: row.identities,
                    modules: row.site.plan.modules.clone().into_boxed_slice(),
                    returned_modules: row.returned_modules.clone().into_boxed_slice(),
                    returned_sources: row.returned_sources.clone().into_boxed_slice(),
                })
            })
            .collect();
        Self {
            body: Arc::clone(&scan.body),
            calls: scan.calls.clone(),
            member_calls: scan.member_calls.clone(),
            demands: Arc::clone(&scan.demands),
            call_imports,
        }
    }
}

/// For a fixed member and descriptor prefix, every call receives
/// exactly the same directed edges from live definitions. Class facts
/// are immutable. Both descriptor indexes grow at the same insertion,
/// so a later descriptor starts a new column for subsequent sites.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub(super) struct MemberDispatch {
    name: Symbol,
    descriptors: usize,
    /// `super()` of this class: a class that comes after it supplies the
    /// member, never the class itself.
    after: Option<Callable>,
}

/// Keep the scan's canonical argument row, including the member name
/// for descriptor dispatch. A direct call never aliases a member call.
#[derive(PartialEq, Eq, Hash)]
enum SiteCall {
    Direct(Arc<SourceCall>),
    Member(Arc<MemberCall>),
}

impl std::ops::Deref for SiteCall {
    type Target = SourceCall;
    fn deref(&self) -> &Self::Target {
        match self {
            Self::Direct(call) => call,
            Self::Member(row) => &row.call,
        }
    }
}

/// A call site: one syntactic call in one module, as a direct or a
/// member call. Every scan of the enclosing body, ordinary or contextual,
/// finds the same site.
#[derive(Clone, Copy, PartialEq, Eq, Hash)]
struct SiteKey {
    module: ModuleId,
    owner: SourceKey,
    member: bool,
}

/// What one scan of the enclosing body found at a site: its argument
/// facts and import effects. Scans under different contexts may differ.
#[derive(PartialEq, Eq, Hash)]
struct Variant {
    call: SiteCall,
    imports: Box<[Arc<ImportEffect>]>,
}

type Selectors = Box<[Option<Selector>]>;

struct Site {
    module: ModuleId,
    owner: SourceKey,
    callee: Value,
    /// The argument syntax, the same in every variant.
    selectors: Id<Selectors>,
    variants: indexmap::IndexSet<Variant>,
    /// The callees the site entered, with their binding, in order.
    edges: Vec<(Callable, Binding)>,
    /// The imported identities the site's callee value delivered.
    imported: Vec<PythonIdentity>,
    /// The namespace methods the site's callee value delivered.
    namespaces: Vec<NamespaceView>,
}

impl Site {
    fn variant(&self, variant: usize) -> &Variant {
        self.variants.get_index(variant).expect("site variant")
    }

    /// Any variant: for the facts every variant shares.
    fn call(&self) -> &SiteCall {
        &self.variant(0).call
    }
}

/// What `Sites::register` found new.
struct Registered {
    site: usize,
    variant: usize,
    new_site: bool,
}

#[derive(Default)]
struct Sites {
    rows: indexmap::IndexMap<SiteKey, Site>,
    selectors: Interner<Selectors>,
}

impl Sites {
    /// Join a scan's row to its site. `None` when the scan did not reach
    /// the call or the site already holds the same variant.
    fn register(
        &mut self,
        module: ModuleId,
        call: SiteCall,
        scan: &DemandInput,
        callee: impl FnOnce(usize) -> Value,
    ) -> Option<Registered> {
        if scan.reached_call_sites.binary_search(&call.owner).is_err() {
            return None;
        }
        let imports = scan
            .call_imports
            .iter()
            .filter(|row| row.source == call.owner)
            .cloned()
            .collect();
        let key = SiteKey {
            module,
            owner: call.owner,
            member: matches!(call, SiteCall::Member(_)),
        };
        let selectors = self.selectors.intern(
            call.arguments
                .iter()
                .map(|(selector, _, _)| selector.clone())
                .collect(),
        );
        let entry = self.rows.entry(key);
        let site = entry.index();
        let new_site = matches!(entry, indexmap::map::Entry::Vacant(_));
        let row = entry.or_insert_with(|| Site {
            module,
            owner: key.owner,
            callee: callee(site),
            selectors,
            variants: indexmap::IndexSet::new(),
            edges: Vec::new(),
            imported: Vec::new(),
            namespaces: Vec::new(),
        });
        debug_assert!(row.selectors == selectors, "a site's argument syntax");
        let (variant, new_variant) = row.variants.insert_full(Variant { call, imports });
        new_variant.then_some(Registered {
            site,
            variant,
            new_site,
        })
    }

    fn binding(&self, id: usize, target: Callable, binding: Binding) -> BindingKey {
        BindingKey {
            target,
            binding,
            selectors: self.get(id).selectors,
        }
    }

    fn get(&self, id: usize) -> &Site {
        self.rows.get_index(id).expect("registered call site").1
    }

    fn get_mut(&mut self, id: usize) -> &mut Site {
        self.rows.get_index_mut(id).expect("registered call site").1
    }
}

/// Why a class may have instances the pass does not see.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub enum OpenClass {
    /// The class may hold or inherit members its body does not name.
    Open,
    /// Another live class inherits from it.
    Subclassed,
    /// The class or an instance reaches code the pass cannot follow.
    Unfollowed(DemandPhase),
}

/// Why a call or read can enter a method other than as a method of its
/// class's instances.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub enum UnboundEntry {
    Escaped,
    DirectCall,
    ClassSelection,
    OtherClass,
}

/// Why a constructed class's initializer may have an unresolved entry.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub enum InitializerRefusal {
    ForeignConstruction { line: u32 },
    AmbiguousCallee { line: u32 },
    PackedArguments { line: u32 },
    Class(OpenClass),
    NoSourceInitializer,
    Initializer(UnboundEntry),
    InstanceExposure { line: u32 },
}

impl std::fmt::Display for OpenClass {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(match self {
            OpenClass::Open => "the class may hold or inherit members its body does not name",
            OpenClass::Subclassed => "another class inherits the initializer",
            OpenClass::Unfollowed(phase) => {
                return write!(
                    f,
                    "the class or an instance reaches untracked code through {phase:?}"
                );
            }
        })
    }
}

impl std::fmt::Display for UnboundEntry {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(match self {
            UnboundEntry::Escaped => "code the analysis cannot follow may call it",
            UnboundEntry::DirectCall => "a call enters it directly",
            UnboundEntry::ClassSelection => "it is selected through the class",
            UnboundEntry::OtherClass => "another class's instance selects it",
        })
    }
}

impl std::fmt::Display for InitializerRefusal {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            InitializerRefusal::ForeignConstruction { line } => {
                write!(f, "{line}: a construction in another module")
            }
            InitializerRefusal::AmbiguousCallee { line } => {
                write!(
                    f,
                    "{line}: a construction whose callee may be another object"
                )
            }
            InitializerRefusal::PackedArguments { line } => {
                write!(
                    f,
                    "{line}: a construction with keyword or unpacked arguments"
                )
            }
            InitializerRefusal::Class(reason) => reason.fmt(f),
            InitializerRefusal::NoSourceInitializer => {
                f.write_str("the initializer is not one source function of the class")
            }
            InitializerRefusal::Initializer(reason) => write!(f, "the initializer: {reason}"),
            InitializerRefusal::InstanceExposure { line } => write!(
                f,
                "line {line}: an instance may reach an unresolved writer or entry"
            ),
        }
    }
}

/// A deferred body in the owning source, including the spellings propagated
/// by its reached caller. An empty argument list denotes the ordinary scan.
#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub struct DemandOwner {
    pub source: SourceKey,
    pub arguments: Vec<(usize, Box<str>)>,
}

/// One source fact whose activation still needs the general runtime/value
/// semantics. Source and consumer remain in this operation's catalog.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct OpenDemand {
    pub module: ModuleId,
    pub source: SourceKey,
    pub phase: DemandPhase,
    pub argument_count: Option<u32>,
    pub enclosing_owner: Option<SourceKey>,
    pub argument_call: Option<SourceKey>,
}

/// A write to a namespace mapping transported as a value across call sites.
/// The owner of the mapping can differ from the module executing the write.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub enum MappingOwner {
    Globals(ModuleId),
    Builtins,
}

#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub struct MappingWrite {
    pub target: MappingOwner,
    pub writer: ModuleId,
    pub site: SourceKey,
    /// The written key's finite string set; `None` when it is unbounded.
    pub key: Option<crate::string_set::StringSet>,
    pub acquisition: (ModuleId, SourceKey),
    /// An escape admits a possible writer. A store has no escape phase.
    pub exposure: Option<DemandPhase>,
}

#[derive(Debug, PartialEq, Eq)]
pub struct DemandDiscovery {
    pub modules: BTreeMap<ModuleId, ModuleDiscovery>,
    pub read_callables: BTreeSet<(ModuleId, SourceKey)>,
    pub open_demands: BTreeSet<OpenDemand>,
    /// Unary mappings observed without exposing the operand in any execution.
    pub observed_mappings: BTreeSet<(ModuleId, SourceKey)>,
    /// The positional operands `(caller, call, position)` that reach the
    /// receiver of a reached member write (`setattr`, `delattr`, an
    /// attribute store or delete) through bound formals. A module passed
    /// there does not stay borrowed.
    /// Each reached key is distinct. None denotes an unbounded writer.
    pub member_write_operands: BTreeMap<Operand, BTreeSet<Option<Box<str>>>>,
    pub receivers: BTreeMap<ModuleId, ReceiverFacts>,
    pub mapping_writes: BTreeSet<MappingWrite>,
    pub runtime_calls: HashSet<molt_codegen_abi::RuntimeCallable>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum DemandError {
    Catalog(ProgramInputError),
    Body(ModuleId, OwnerQueryError),
}

/// One declaration and binding mode determine the formal slots for an
/// ordered selector sequence. The operand sources and strings stay at
/// each invocation, even when the mapping is shared.
#[derive(Clone, Copy, PartialEq, Eq, Hash)]
struct BindingKey {
    target: Callable,
    binding: Binding,
    selectors: Id<Selectors>,
}

/// One row per binding shape. Its sites are the exact inverse image of
/// that binding, shared by all its formals and the import sink worklist.
struct BindingPlan {
    operands: Option<Box<[BoundOperand]>>,
    sites: BTreeSet<usize>,
}

struct BoundOperand {
    parameter: SourceKey,
    slot: usize,
    index: usize,
}

/// Bind explicit, direct operands with the declaration's own positional and
/// keyword tables. A packed, missing, multiply-bound or unknown actual has
/// no finite-string specialization. Generic activation remains available.
fn direct_operands(
    selectors: &[Option<Selector>],
    declaration: &Declaration,
    binding: Binding,
) -> Option<Box<[BoundOperand]>> {
    if selectors.is_empty() {
        return None;
    }
    let mut slots = declaration.positional.clone();
    for (_, parameter) in &declaration.keywords {
        if !slots.contains(parameter) {
            slots.push(*parameter);
        }
    }
    let mut assigned = BTreeSet::new();
    // A bound receiver or class takes the first positional parameter.
    let offset = match binding {
        Binding::Unbound => 0,
        Binding::Instance | Binding::Class => {
            assigned.insert(*declaration.positional.first()?);
            1
        }
    };
    let mut arguments = Vec::new();
    for (index, selector) in selectors.iter().enumerate() {
        let parameter = match selector {
            Some(Selector::Position(index)) => declaration.positional.get(*index + offset),
            Some(Selector::Keyword(name)) => declaration
                .keywords
                .iter()
                .find(|(formal, _)| formal == name.as_ref())
                .map(|(_, parameter)| parameter),
            None => return None,
        }?;
        if !assigned.insert(*parameter) {
            return None;
        }
        let slot = slots
            .iter()
            .position(|p| p == parameter)
            .expect("a declared formal");
        arguments.push(BoundOperand {
            parameter: *parameter,
            slot,
            index,
        });
    }
    if declaration
        .required
        .iter()
        .any(|formal| !assigned.contains(formal))
    {
        return None;
    }
    arguments.sort_unstable_by_key(|arg| arg.slot);
    Some(arguments.into_boxed_slice())
}

/// A positional operand: the calling module, the call and the position.
type Operand = (ModuleId, SourceKey, u32);

/// Contextual activations consume the literal domain. Only ordinary
/// activations may widen it or establish a new parameter partition.
type Batches = BTreeMap<ModuleId, Vec<(Arc<DemandInput>, Activation)>>;

#[derive(Clone, Copy)]
enum Activation {
    Ordinary,
    Contextual,
}

/// A solve grows by initializer batches and demanded owners. Each batch
/// enters once, in module order, before any of its calls can fire.
#[derive(Default)]
struct Frontier {
    units: Batches,
    declarations: HashMap<Callable, Declaration>,
}

/// One member selection. A class receiver stays the same while the search
/// follows its bases and its metaclass.
#[derive(Clone, Copy, PartialEq, Eq, Hash)]
struct Selection {
    name: Symbol,
    target: Value,
    receiver: Option<Callable>,
}

#[derive(Default)]
struct SourceDemands {
    unit_visits: usize,
    projected: BTreeMap<Callable, BTreeSet<OpenDemand>>,
    projections: HashMap<Callable, Arc<UnitBody>>,
    flow: CallableFlow,
    /// Only projections that can mutate a mapping need joining after the
    /// positive source flow settles. The scan owns all receiver slices.
    mapping_sinks: Vec<(
        ModuleId,
        SourceKey,
        SourceKey,
        Option<crate::string_set::StringSet>,
    )>,
    has_mapping_source: bool,
    /// Element reads of unknown source values, each a row of its scan.
    elements: Vec<(ModuleId, Arc<UnitBody>, usize)>,
    names: Symbols,
    /// Join module slots to program identities once as each immutable
    /// initializer enters this solve. Demand grows only by adding modules.
    published: HashMap<ModuleId, HashMap<Symbol, usize>>,
    sites: Sites,
    bindings: indexmap::IndexMap<BindingKey, BindingPlan>,
    /// A reached call, the variant and the conditional import transfer
    /// selected by its callee.
    imports: Vec<(usize, usize, usize)>,
    runtime_calls: HashSet<molt_codegen_abi::RuntimeCallable>,
    /// A newly reached import sink wakes only sites that call it.
    callers: HashMap<Callable, Vec<Id<BindingPlan>>>,
    /// An edge to refine: the callee, the site, the binding and the variant.
    refinements: Vec<(Callable, usize, Binding, usize)>,
    /// A contextual argument outside the finite literal domain can become
    /// admissible when an ordinary call supplies another literal.
    awaiting_literal: BTreeSet<(Callable, usize, Binding, usize)>,
    initialized: HashSet<ModuleId>,
    /// Retain only the inputs of the late shadow check. A new class
    /// origin can reach these receivers after the scan is gone.
    writes: HashSet<(Callable, Option<Vec<Box<str>>>)>,
    dictionaries: HashSet<Callable>,
    read: BTreeSet<(ModuleId, SourceKey)>,
    open: BTreeSet<OpenDemand>,
    entered: BTreeSet<(ModuleId, SourceKey)>,
    waiting: HashMap<(ModuleId, SourceKey), BTreeSet<OpenDemand>>,
    partitions: HashMap<(ModuleId, SourceKey), Vec<ParameterClass>>,
    scheduled: BTreeSet<(ModuleId, DemandOwner)>,
    literal_inputs: BTreeSet<Box<str>>,
    sinks: BTreeSet<(ModuleId, SourceKey)>,
    /// Project a formal to sites only when a reached writer needs it.
    actuals: HashMap<Callable, Vec<(Id<BindingPlan>, usize)>>,
    /// Without a direct binding any operand may reach a writer.
    unbound_operands: BTreeSet<Operand>,
    unary_invocations: HashMap<Callable, crate::closed_world::scan::MappingOperand>,
    /// Member selections: the name and the value that receives the member.
    selects: Vec<Selection>,
    select_ids: HashMap<Selection, usize>,
    classes: HashMap<Callable, Arc<ClassFacts>>,
    /// The class whose body defines each function.
    enclosing: HashMap<Callable, Callable>,
    creations: indexmap::IndexSet<Creation>,
    /// Each `classmethod` or `staticmethod` descriptor: what it binds and
    /// the functions it holds.
    descriptors: HashMap<Callable, (Binding, Vec<Callable>)>,
    /// The descriptors that hold each function.
    held: HashMap<Callable, Vec<Callable>>,
    /// Functions a `property` holds. An attribute load or store on an
    /// instance calls them with no call site, as a protocol calls a dunder.
    accessors: HashSet<Callable>,
    /// A live implementer supplies every existing dispatch column.
    dispatches: HashMap<Symbol, Vec<MemberDispatch>>,
    /// A new column receives every already live implementer.
    implementers: HashMap<Symbol, Vec<Callable>>,
    /// Classes available for dispatch at reached member calls.
    live: HashSet<Callable>,
    escaped_modules: HashSet<ModuleId>,
    /// Called importer entries whose object does not reach the program yet.
    withheld: HashSet<molt_codegen_abi::RuntimeCallable>,
    /// How a native import object can reach the program.
    importer_reach: ImporterReach,
    opened_modules: HashSet<ModuleId>,
    module_implementers: HashMap<Symbol, HashSet<Callable>>,
    stores: Vec<(Symbol, Callable)>,
    module_stores: HashMap<ModuleId, HashMap<Symbol, HashSet<Callable>>>,
    /// Member-call edges whose callee the receiver's value flow selects:
    /// the only member edges that carry literal contexts (`refine`).
    proven: HashSet<(usize, Callable, Binding)>,
    /// Member selections made on each reached module object. A submodule
    /// reached later binds to them (`collect`).
    module_selects: HashMap<(ModuleId, Symbol), Vec<Value>>,
    /// Reached modules whose completion steps the runtime runs, and the
    /// ones the program has not admitted the imports of yet.
    completed: HashSet<RuntimeRoot>,
    completions: Vec<(ModuleId, RuntimeRoot)>,
    /// Origins code the pass cannot follow may receive.
    escaped: HashSet<Callable>,
    /// Live classes some live class inherits from.
    subclassed: HashSet<Callable>,
    /// A class that escapes exposes even members without a named call.
    unfollowed: HashMap<Callable, DemandPhase>,
    /// The call sites that invoke each class.
    constructions: HashMap<Callable, BTreeSet<usize>>,
    instance_losses: HashMap<Callable, SourceKey>,
}

/// What a member read by name can take from the runtime. The namespace is a
/// descriptor when a class namespace holds it, so it counts as contents.
fn runtime_members() -> impl Iterator<Item = (molt_codegen_abi::NameId, Origin)> {
    use molt_codegen_abi::NameId;
    runtime_entries()
        .map(|(name, entry)| (name, Origin::Runtime(entry)))
        .chain([
            (
                NameId::DunderDict,
                Origin::Namespace(NamespaceView::Contents),
            ),
            (
                NameId::DunderGetattribute,
                Origin::Namespace(NamespaceView::Getter),
            ),
        ])
}

/// The runtime entries an object's namespace can hold, by member name.
fn runtime_entries()
-> impl Iterator<Item = (molt_codegen_abi::NameId, molt_codegen_abi::RuntimeCallable)> {
    molt_codegen_abi::RuntimeCallable::ROOTED_OBJECT_METHODS
        .iter()
        .copied()
        .chain(crate::closed_world::importer_members())
}

/// The reads that can give the program a native import object. A computed name
/// on a module reads each source that the module has.
#[derive(Default)]
struct ImporterReach {
    names: HashSet<molt_codegen_abi::NameId>,
    /// Some reached read computes its member name on an unknown object.
    computed: bool,
    /// The modules that such a read can have as its object.
    unknown_modules: Vec<Box<str>>,
}

impl ImporterReach {
    fn has(&self, row: &molt_codegen_abi::ImporterEntry) -> bool {
        self.names.iter().any(|&name| row.is_reached_by(name))
    }

    fn read_every_name(&mut self, module: &str) {
        self.names.extend(
            molt_codegen_abi::RuntimeCallable::IMPORTERS
                .iter()
                .flat_map(|row| row.reached_by)
                .filter(|source| source.owner == "*" || source.owner == module)
                .map(|source| source.name),
        );
    }
}

impl SourceDemands {
    fn observe(
        &mut self,
        module: ModuleId,
        root: SourceKey,
        scan: &DemandInput,
        providers: &HashMap<Symbol, ModuleId>,
    ) {
        self.unit_visits += 1;
        self.importer_reach.names.extend(&scan.importer_names);
        for &(_, value) in &scan.runtime_values {
            match value {
                RuntimeValue::Importers(name) => {
                    self.importer_reach.names.insert(name);
                }
                RuntimeValue::Namespace | RuntimeValue::Getter | RuntimeValue::Reflector => {
                    self.importer_reach.computed = true;
                }
                RuntimeValue::Entry(_) | RuntimeValue::Copied(_) => {}
            }
        }
        self.reach_importers();
        for &(call, effect) in &scan.unary_invocations {
            self.unary_invocations
                .entry((module, call))
                .and_modify(|current| {
                    if *current != effect {
                        *current = crate::closed_world::scan::MappingOperand::Open;
                    }
                })
                .or_insert(effect);
        }
        if let Some(function) = &scan.function {
            self.enter(module, function.owner);
            let result = Value::Returned((module, function.owner));
            for &source in &function.returned {
                self.flow
                    .register(Value::Source(module, source), Use::Forward(result));
            }
        }
        for &(site, value) in &scan.runtime_values {
            let target = Value::Source(module, site);
            match value {
                RuntimeValue::Entry(entry) => self.flow.produce(target, Origin::Runtime(entry)),
                RuntimeValue::Importers(_) => {}
                RuntimeValue::Namespace => self
                    .flow
                    .produce(target, Origin::Namespace(NamespaceView::Mapping)),
                RuntimeValue::Getter => self
                    .flow
                    .produce(target, Origin::Namespace(NamespaceView::Getter)),
                RuntimeValue::Reflector => self
                    .flow
                    .produce(target, Origin::Namespace(NamespaceView::Method)),
                RuntimeValue::Copied(operand) => self
                    .flow
                    .register(Value::Source(module, operand), Use::Copied),
            }
        }
        for &(source, identities) in &scan.callables {
            for &identity in IMPORT_CALLABLE_IDENTITIES {
                if identities.intersects(identity.mask()) {
                    self.flow
                        .produce(Value::Source(module, source), Origin::Import(identity));
                }
            }
        }
        for (name, sources) in &scan.global_stores {
            for &source in sources {
                let id = self.stores.len();
                self.stores
                    .push((self.names.intern(name), (module, source)));
                self.flow
                    .register(Value::Source(module, root), Use::Store(id));
            }
        }
        for write in &scan.attribute_writes {
            if write.stored.is_empty() {
                continue;
            }
            // An imported receiver can be native or supplied by a registry
            // write. A deferred store is private only while every possible
            // base has a source namespace whose readers we can track.
            let external = write.receivers.iter().any(|receiver| {
                receiver.kind == SourceKind::Alias
                    && !scan.bindings.iter().any(|binding| {
                        binding.alias == *receiver
                            && binding.member == ImportedMember::Module
                            && !binding.bases.is_empty()
                            && binding.bases.iter().all(|base| {
                                self.names
                                    .find(base)
                                    .is_some_and(|id| providers.contains_key(&id))
                            })
                    })
            });
            for &source in &write.stored {
                if external {
                    self.expose_stored((module, source));
                }
                // Keep registering stores. A later provider still receives
                // the write even after the value escaped to another receiver.
                for name in write.names.iter().flatten() {
                    let id = self.stores.len();
                    self.stores
                        .push((self.names.intern(name), (module, source)));
                    for &receiver in &write.receivers {
                        self.flow
                            .register(Value::Source(module, receiver), Use::Store(id));
                    }
                }
            }
        }
        // Track exposures with the same origin queue as the callable
        // graph. A plain field store is attributable to the method. A
        // computed write, a class change or access to the dictionary is not.
        let mut expose = |source, site| {
            self.flow
                .register(Value::Source(module, source), Use::InstanceLoss(site))
        };
        for write in &scan.attribute_writes {
            self.writes.extend(
                write
                    .receivers
                    .iter()
                    .map(|&key| ((module, key), write.names.clone())),
            );
            if write.source.kind != SourceKind::Attribute
                || write.names.as_ref().is_none_or(|names| {
                    names.iter().any(|name| {
                        matches!(
                            self.names.find(name),
                            Some(sym::DUNDER_CLASS | sym::DUNDER_DICT | sym::DUNDER_INIT)
                        )
                    })
                })
            {
                for &receiver in &write.receivers {
                    expose(receiver, write.source);
                }
            }
        }
        for attr in &scan.attributes {
            if self.names.find(&attr.name) == Some(sym::DUNDER_DICT) {
                self.dictionaries
                    .extend(attr.receivers.iter().map(|&key| (module, key)));
            }
            if matches!(
                self.names.find(&attr.name),
                Some(sym::DUNDER_DICT | sym::DUNDER_INIT | sym::DUNDER_CLASS)
            ) {
                for &receiver in &attr.receivers {
                    expose(receiver, attr.source);
                }
            }
        }
        for element in &scan.elements {
            for &origin in &element.origins {
                expose(origin, element.source);
            }
        }
        if let Some(function) = &scan.function {
            for &source in function
                .returned
                .iter()
                .chain(&function.returned_exposed)
                .chain(&function.yielded)
                .chain(&function.yielded_exposed)
            {
                expose(source, source);
            }
        }
        for call in scan
            .calls
            .iter()
            .map(Arc::as_ref)
            .chain(scan.member_calls.iter().map(|row| &row.call))
        {
            for (_, values, contents) in &call.arguments {
                for &source in values.iter().chain(contents) {
                    expose(source, call.owner);
                }
            }
        }
        for decl in &scan.declarations {
            self.flow
                .publish(Value::Source(module, decl.owner), (module, decl.owner));
        }
        // A `classmethod` or `staticmethod` descriptor's element row names
        // the functions it holds; its source is the member's origin.
        for (row, element) in scan.elements.iter().enumerate() {
            let binding = match element.protocol {
                // Preserve mapping capabilities through the same operand
                // and formal edges as positive callable origins. An unknown
                // selection may expose builtins, but reading it is no write.
                ElementProtocol::MappingWrite => {
                    self.mapping_sinks.extend(
                        element.origins.iter().map(|&receiver| {
                            (module, element.source, receiver, element.key.clone())
                        }),
                    );
                    continue;
                }
                ElementProtocol::ReflectedGlobals => {
                    self.has_mapping_source = true;
                    self.flow.produce(
                        Value::Source(module, element.source),
                        Origin::Mapping(MappingOwner::Globals(module), module, element.source),
                    );
                    continue;
                }
                // Only an owner with a builtins environment can yield the
                // mapping (`__builtins__`, `f_builtins`); its origins decide.
                ElementProtocol::ReflectedBuiltins => {
                    self.has_mapping_source = true;
                    for &owner in &element.origins {
                        self.flow.register(
                            Value::Source(module, owner),
                            Use::BuiltinsEnvironment(module, element.source),
                        );
                    }
                    continue;
                }
                ElementProtocol::Property => {
                    self.accessors
                        .extend(element.origins.iter().map(|&origin| (module, origin)));
                    continue;
                }
                ElementProtocol::Subscript
                | ElementProtocol::Iterate
                | ElementProtocol::AsyncIterate => {
                    let read = self.elements.len();
                    self.elements.push((module, Arc::clone(&scan.body), row));
                    for &owner in &element.origins {
                        self.flow
                            .register(Value::Source(module, owner), Use::Element(read));
                    }
                    continue;
                }
                ElementProtocol::ClassMethod => Binding::Class,
                ElementProtocol::StaticMethod => Binding::Unbound,
                _ => continue,
            };
            let descriptor = (module, element.source);
            if !self.descriptors.contains_key(&descriptor) {
                let functions: Vec<Callable> = element
                    .origins
                    .iter()
                    .map(|&origin| (module, origin))
                    .collect();
                for &function in &functions {
                    self.held.entry(function).or_default().push(descriptor);
                }
                self.descriptors.insert(descriptor, (binding, functions));
            }
            self.flow
                .publish(Value::Source(module, element.source), descriptor);
        }
        for class in &scan.classes {
            let origin = (module, class.source);
            if !self.classes.contains_key(&origin) {
                let facts = Arc::new(self.class_facts(module, class));
                for &definition in &facts.definitions {
                    self.enclosing.insert((module, definition), origin);
                }
                self.classes.insert(origin, facts);
            }
            self.flow
                .publish(Value::Source(module, class.source), origin);
        }
        for access in &scan.registry {
            use crate::closed_world::scan::RegistryAccess;
            match access {
                RegistryAccess::Read(name, source) => {
                    let slot = name.as_deref().map_or(Value::RegistryRead, |name| {
                        Value::Registry(self.names.intern(name))
                    });
                    let read = Use::Forward(Value::Source(module, *source));
                    self.flow.register(slot, read);
                    self.flow.register(Value::RegistryWrite, read);
                }
                RegistryAccess::Write(name, sources) => {
                    let slot = name.as_deref().map_or(Value::RegistryWrite, |name| {
                        Value::Registry(self.names.intern(name))
                    });
                    for &source in sources {
                        self.flow
                            .register(Value::Source(module, source), Use::Forward(slot));
                    }
                    self.flow.register(slot, Use::Forward(Value::RegistryRead));
                }
            }
        }
        for &source in &scan.open_members {
            self.flow
                .register(Value::Source(module, source), Use::OpenMembers);
        }
        for attribute in &scan.attributes {
            // A bound mutator can be saved, passed to a callback or used
            // after returning. Without a closed use set its key is unknown.
            if crate::namespace_summary::mapping_write_scope(&attribute.name).is_some() {
                self.mapping_sinks.extend(
                    attribute
                        .receivers
                        .iter()
                        .map(|&receiver| (module, attribute.source, receiver, None)),
                );
            }
            let name = self.names.intern(&attribute.name);
            let select = self.select(name, Value::Source(module, attribute.source));
            for &receiver in &attribute.receivers {
                self.flow
                    .register(Value::Source(module, receiver), Use::Select(select));
            }
        }
        for call in &scan.calls {
            let Some(registered) = self.sites.register(
                module,
                SiteCall::Direct(Arc::clone(call)),
                scan,
                Value::Callee,
            ) else {
                continue;
            };
            let site = registered.site;
            let selected = self.sites.get(site).callee;
            if registered.new_site {
                self.flow.register(selected, Use::Invoke(site));
            }
            for callee in &call.callees {
                self.flow
                    .register(Value::Source(module, *callee), Use::Forward(selected));
            }
            self.join_variant(site, registered.variant);
        }
        for row in &scan.member_calls {
            let name = self.names.intern(&row.member);
            let dispatch = MemberDispatch {
                name,
                descriptors: self.descriptors.len(),
                after: match row.supers.as_slice() {
                    &[class] => Some((module, class)),
                    _ => None,
                },
            };
            let Some(registered) =
                self.sites
                    .register(module, SiteCall::Member(Arc::clone(row)), scan, |_| {
                        Value::Member(dispatch)
                    })
            else {
                continue;
            };
            let site = registered.site;
            // `super()` selects the member from the classes after each searched
            // class in its MRO.
            for &class in &row.supers {
                let select = self.select(name, Value::Source(module, row.selection));
                self.flow
                    .register(Value::Source(module, class), Use::SelectSuper(select));
            }
            self.join_variant(site, registered.variant);
            if !registered.new_site {
                continue;
            }
            // The receiver's origins select proven callees into the member
            // expression; name dispatch adds every live implementer.
            self.flow
                .register(Value::Source(module, row.selection), Use::Invoke(site));
            self.flow
                .register(Value::Member(dispatch), Use::Dispatch(site));
            self.flow
                .register(Value::Bound(dispatch), Use::InvokeBound(site));
            let columns = self.dispatches.entry(name).or_default();
            if !columns
                .iter()
                .rev()
                .take_while(|prior| prior.descriptors == dispatch.descriptors)
                .any(|prior| *prior == dispatch)
            {
                columns.push(dispatch);
                for class in self.implementers.get(&name).cloned().unwrap_or_default() {
                    self.dispatch(dispatch, class);
                }
                for root in self
                    .module_implementers
                    .get(&name)
                    .cloned()
                    .unwrap_or_default()
                {
                    self.dispatch_module(root, dispatch);
                }
            }
        }
        for request in scan.demands.iter() {
            let demand = OpenDemand {
                module,
                source: request.source,
                phase: request.phase,
                argument_count: request.argument_count,
                enclosing_owner: request.owner,
                argument_call: request.argument_call,
            };
            if let Some(site) = request.projected_call {
                self.projections
                    .insert((module, site), Arc::clone(&scan.body));
                self.projected
                    .entry((module, site))
                    .or_default()
                    .insert(demand);
                continue;
            }
            if let Some(owner) = request.owner
                && !self.entered.contains(&(module, owner))
            {
                self.waiting
                    .entry((module, owner))
                    .or_default()
                    .insert(demand);
            } else {
                self.activate(demand);
            }
        }
    }

    /// What one origin of a member is: a descriptor the scans recorded, or
    /// the definition its source kind names.
    fn origin_kind(&self, module: ModuleId, origin: SourceKey) -> MemberKind {
        match self.descriptors.get(&(module, origin)) {
            Some(&(binding, _)) => MemberKind::of_descriptor(binding),
            None => MemberKind::of_definition(origin.kind),
        }
    }

    /// The kind a member has under `name`. Class creation wraps a function
    /// named `__new__` as a static method.
    fn bound_kind(&self, member: Callable, name: Symbol) -> MemberKind {
        match self.origin_kind(member.0, member.1) {
            MemberKind::Function if self.names.get(name) == NameId::DunderNew.as_str() => {
                MemberKind::StaticMethod
            }
            kind => kind,
        }
    }

    /// A member's kind: the one kind all its origins share, `Data` for no
    /// origin, and `Opaque` for mixed kinds or unnamed origins.
    fn member_kind(&self, module: ModuleId, origins: Option<&[SourceKey]>) -> MemberKind {
        let Some(origins) = origins else {
            return MemberKind::Opaque;
        };
        let mut kinds = origins
            .iter()
            .map(|&origin| self.origin_kind(module, origin));
        let Some(first) = kinds.next() else {
            return MemberKind::Data;
        };
        if kinds.all(|kind| kind == first) {
            first
        } else {
            MemberKind::Opaque
        }
    }

    fn class_facts(&mut self, module: ModuleId, class: &SourceClass) -> ClassFacts {
        let mut members: Vec<Member> = class
            .members
            .iter()
            .map(|(name, origins)| Member {
                name: self.names.intern(name),
                kind: self.member_kind(module, origins.as_deref()),
                origins: origins.clone(),
            })
            .collect();
        members.sort_by_key(|member| member.name.index());
        let mut defined: Vec<(Symbol, SourceKey)> = class
            .defined
            .iter()
            .map(|(name, key)| (self.names.intern(name), *key))
            .collect();
        defined.sort_by_key(|(name, key)| (name.index(), *key));
        ClassFacts {
            bases: class.bases.clone(),
            metaclass: class.metaclass.clone(),
            members,
            definitions: class.definitions.clone(),
            implicit: class
                .defined
                .iter()
                .filter(|(name, _)| {
                    // A subscription runs the first (`subscribe_class`), a
                    // test against a class the others (`test_class`).
                    crate::namespace_summary::is_dunder(name)
                        && ![
                            NameId::DunderClassGetitem,
                            NameId::DunderInstancecheck,
                            NameId::DunderSubclasscheck,
                        ]
                        .iter()
                        .any(|selected| **name == *selected.as_str())
                })
                .map(|(_, key)| *key)
                .collect(),
            defined,
            open: class.open,
            known_constructor: class.known_constructor,
        }
    }

    /// The may-origins of member `name` of a class: what the namespace facts
    /// name, or, when they cannot name its value, the body's definitions of
    /// that name. A function a descriptor holds is reached through it.
    fn member_origins(&self, class: Callable, name: Symbol) -> Vec<SourceKey> {
        let (module, _) = class;
        let Some(facts) = self.classes.get(&class) else {
            return Vec::new();
        };
        match facts.member(name) {
            Some(Member {
                origins: Some(origins),
                ..
            }) => origins.clone(),
            Some(Member { origins: None, .. }) => facts
                .defined(name)
                .flat_map(|definition| match self.held.get(&(module, definition)) {
                    Some(descriptors) => descriptors.iter().map(|&(_, key)| key).collect(),
                    None => vec![definition],
                })
                .collect(),
            None => Vec::new(),
        }
    }

    /// A call dispatched by `name` may select the member `name` of a live
    /// class: each origin flows to the callee its kind binds.
    fn dispatch(&mut self, dispatch: MemberDispatch, class: Callable) {
        if dispatch.after == Some(class) {
            return;
        }
        let (module, _) = class;
        for origin in self.member_origins(class, dispatch.name) {
            let callee = self
                .bound_kind((module, origin), dispatch.name)
                .instance_callee(dispatch);
            self.flow
                .register(Value::Source(module, origin), Use::Forward(callee));
        }
    }

    /// The call at `site` enters `function` with `binding`. `proven`: the
    /// value flow selects `function` at this site; name dispatch does not.
    fn invoke(
        &mut self,
        site: usize,
        function: Callable,
        binding: Binding,
        proven: bool,
        declarations: &HashMap<Callable, Declaration>,
    ) {
        let newly_proven = proven
            && matches!(self.sites.get(site).call(), SiteCall::Member(_))
            && self.proven.insert((site, function, binding));
        let Some(declaration) = declarations.get(&function) else {
            return;
        };
        let key = self.sites.binding(site, function, binding);
        let entry = self.bindings.entry(key);
        let plan = Id::from_index(u32::try_from(entry.index()).expect("binding plan index"));
        let row = entry.or_insert_with(|| {
            // The declaration's ordinary body is a property of the target,
            // independent of the number of reached sites and selector shapes.
            self.callers
                .entry(function)
                .or_insert_with(|| {
                    if declaration.kind == FunctionKind::Sync {
                        self.scheduled.insert((
                            function.0,
                            DemandOwner {
                                source: function.1,
                                arguments: Vec::new(),
                            },
                        ));
                    }
                    Vec::new()
                })
                .push(plan);
            let operands = if declaration.kind == FunctionKind::Sync {
                direct_operands(
                    self.sites.selectors.get(key.selectors),
                    declaration,
                    binding,
                )
            } else {
                None
            };
            if let Some(args) = &operands {
                for arg in args {
                    self.actuals
                        .entry((function.0, arg.parameter))
                        .or_default()
                        .push((plan, arg.index));
                }
            }
            BindingPlan {
                operands,
                sites: BTreeSet::new(),
            }
        });
        let bound = row.operands.is_some();
        let variants = self.sites.get(site).variants.len();
        if !row.sites.insert(site) || declaration.kind != FunctionKind::Sync {
            // A name-dispatched edge the flow later proves now carries
            // its literals (`refine`).
            if newly_proven && bound && self.sinks.contains(&function) {
                self.refinements
                    .extend((0..variants).map(|variant| (function, site, binding, variant)));
            }
            return;
        }
        if bound && self.sinks.contains(&function) {
            self.refinements
                .extend((0..variants).map(|variant| (function, site, binding, variant)));
        }
        let row = self.sites.get_mut(site);
        row.edges.push((function, binding));
        let (caller, owner) = (row.module, row.owner);
        let arguments = row.call().arguments.len();
        self.flow.register(
            Value::Returned(function),
            Use::Forward(Value::Source(caller, owner)),
        );
        if !bound {
            // An unbound operand may reach any formal.
            self.unbound_operands
                .extend((0..arguments).map(|position| (caller, owner, position as u32)));
            return;
        }
        for variant in 0..variants {
            self.bind_operands(site, variant, function, binding);
        }
    }

    /// The operand values of one variant of `site` flow into the formals
    /// of `function`, entered with `binding`.
    fn bind_operands(&mut self, site: usize, variant: usize, function: Callable, binding: Binding) {
        let key = self.sites.binding(site, function, binding);
        let Some(operands) = self.bindings[&key].operands.as_deref() else {
            return;
        };
        let row = self.sites.get(site);
        let call = &row.variant(variant).call;
        for &BoundOperand {
            parameter, index, ..
        } in operands
        {
            let formal = Value::Source(function.0, parameter);
            for source in &call.arguments[index].1 {
                self.flow
                    .register(Value::Source(row.module, *source), Use::Forward(formal));
            }
        }
    }

    /// A scan found a new variant of a known site: its operands, literals
    /// and import effects join every edge the site already has.
    fn join_variant(&mut self, site: usize, variant: usize) {
        let row = self.sites.get(site);
        let edges = row.edges.clone();
        let imported = row.imported.clone();
        let namespaces = row.namespaces.clone();
        for (function, binding) in edges {
            self.bind_operands(site, variant, function, binding);
            let key = self.sites.binding(site, function, binding);
            if self.bindings[&key].operands.is_some() && self.sinks.contains(&function) {
                self.refinements.push((function, site, binding, variant));
            }
        }
        for identity in imported {
            self.deliver_imports(site, variant, identity);
        }
        for view in namespaces {
            self.deliver_namespace(site, variant, view);
        }
    }

    /// The site's callee value holds the imported `identity`: the import
    /// effects of `variant` that may produce it run.
    fn deliver_imports(&mut self, site: usize, variant: usize, identity: PythonIdentity) {
        let row = self.sites.get(site);
        let result = Value::Source(row.module, row.owner);
        for (index, transfer) in row.variant(variant).imports.iter().enumerate() {
            if !transfer.identities.intersects(identity.mask()) {
                continue;
            }
            self.imports.push((site, variant, index));
            for &source in &transfer.returned_sources {
                self.flow
                    .register(Value::Source(row.module, source), Use::Forward(result));
            }
        }
    }

    fn enter(&mut self, module: ModuleId, owner: SourceKey) {
        if self.entered.insert((module, owner))
            && let Some(deferred) = self.waiting.remove(&(module, owner))
        {
            for demand in deferred {
                self.activate(demand);
            }
        }
    }

    fn activate(&mut self, demand: OpenDemand) {
        self.open.insert(demand);
        if demand.argument_call.is_none() || demand.phase == DemandPhase::Create {
            self.flow.register(
                Value::Source(demand.module, demand.source),
                Use::Demand(demand),
            );
        }
    }

    fn wake_callers(&mut self, target: Callable) {
        if let Some(plans) = self.callers.get(&target) {
            let start = self.refinements.len();
            for plan in plans {
                let (key, row) = self
                    .bindings
                    .get_index(plan.index())
                    .expect("reached binding");
                if row.operands.is_some() {
                    for &site in &row.sites {
                        let variants = self.sites.get(site).variants.len();
                        self.refinements.extend(
                            (0..variants).map(|variant| (target, site, key.binding, variant)),
                        );
                    }
                }
            }
            // Keep the original site order across different bindings.
            self.refinements[start..].sort_unstable();
        }
    }

    fn mark_sink(&mut self, target: Callable) {
        if self.sinks.insert(target) {
            self.wake_callers(target);
        }
    }

    /// The operand edges are already bound. Propagate only the import
    /// requirement and finite arguments along this incoming edge.
    ///
    /// A literal context is a fact about one call edge, so it travels only
    /// on an edge whose callee the value flow proves. A member call
    /// dispatched by name reaches every live implementer of the name; its
    /// literal is a fact about none of them. Each candidate keeps the
    /// ordinary activation `invoke` schedules, which widens every context,
    /// and the edge neither schedules a context nor makes its caller a sink.
    fn refine(&mut self, target: Callable, index: usize, binding: Binding, variant: usize) {
        let row = self.sites.get(index);
        if matches!(row.call(), SiteCall::Member(_))
            && !self.proven.contains(&(index, target, binding))
        {
            return;
        }
        let key = self.sites.binding(index, target, binding);
        let Some(operands) = self.bindings[&key].operands.as_deref() else {
            return;
        };
        let caller = row.module;
        let site = &row.variant(variant).call;
        let owner = row.owner;
        let frame = site.frame;
        let sink = frame.filter(|_| {
            operands.iter().any(|arg| {
                site.argument_strings
                    .get(arg.index)
                    .is_none_or(Option::is_none)
            })
        });
        let module = target.0;
        let classes = self.partitions.get(&target);
        let arguments: Vec<_> = operands
            .iter()
            .filter_map(|arg| {
                let formal = arg.slot;
                let value = site.argument_strings.get(arg.index)?.as_ref()?;
                let value = match classes
                    .and_then(|cs| cs.get(formal))
                    .and_then(Option::as_ref)
                {
                    Some(literals) if !literals.contains(value) => UNMATCHED_ARGUMENT.into(),
                    _ => value.clone(),
                };
                Some((formal, value))
            })
            .collect();
        if let Some(frame) = sink {
            self.mark_sink((caller, frame));
        }
        if !arguments.is_empty() {
            if arguments.iter().all(|(_, s)| {
                s.as_ref() == UNMATCHED_ARGUMENT || self.literal_inputs.contains(s)
                      // A split, strip or slice can only yield a substring.
                      // The union of all input substrings is still finite.
                      || self.literal_inputs.iter().any(|input| input.contains(s.as_ref()))
            }) {
                self.scheduled.insert((
                    module,
                    DemandOwner {
                        source: target.1,
                        arguments,
                    },
                ));
            } else {
                self.awaiting_literal
                    .insert((target, index, binding, variant));
                // A contextual string constructed by arbitrary recursion can
                // grow without bound. Keep the precise open call for the
                // general solver instead of scheduling an unbounded sequence.
                self.open.insert(OpenDemand {
                    module: caller,
                    source: owner,
                    phase: DemandPhase::Call,
                    argument_count: None,
                    enclosing_owner: frame,
                    argument_call: None,
                });
            }
        }
    }

    fn collect(
        &mut self,
        graph: &BTreeMap<ModuleId, ModuleDiscovery>,
        inputs: &CatalogModules<'_, '_, '_>,
        publications: &HashMap<ModuleId, Arc<InitializerPublication>>,
        frontier: &mut Frontier,
    ) {
        let mut arrived = HashSet::new();
        for (&id, module) in graph {
            if !self.initialized.insert(id) {
                continue;
            }
            arrived.insert(id);
            let batch = frontier.units.entry(id).or_default();
            batch.push((
                Arc::new(DemandInput::project(&module.initializer.scan)),
                Activation::Ordinary,
            ));
            batch.extend(module.owners.values().map(|unit| {
                (
                    Arc::new(DemandInput::project(&unit.scan)),
                    Activation::Ordinary,
                )
            }));
            batch.extend(module.contextual_calls.values().map(|call| {
                (
                    Arc::new(DemandInput::project(&call.unit.scan)),
                    Activation::Contextual,
                )
            }));
        }
        let fresh = std::mem::take(&mut frontier.units);
        let declarations = &mut frontier.declarations;
        let literals = self.literal_inputs.len();
        for (&id, batch) in &fresh {
            for (scan, activation) in batch {
                for declaration in &scan.declarations {
                    declarations
                        .entry((id, declaration.owner))
                        .or_insert_with(|| declaration.clone());
                }
                if matches!(activation, Activation::Contextual) {
                    continue;
                }
                for (owner, classes) in &scan.partitions {
                    let target = (id, *owner);
                    if let std::collections::hash_map::Entry::Vacant(entry) =
                        self.partitions.entry(target)
                    {
                        entry.insert(classes.clone());
                        if self.sinks.contains(&target) {
                            self.wake_callers(target);
                        }
                    }
                }
                self.literal_inputs.extend(
                    scan.calls
                        .iter()
                        .map(Arc::as_ref)
                        .chain(scan.member_calls.iter().map(|row| &row.call))
                        .flat_map(|call| call.argument_strings.iter().flatten().cloned()),
                );
                if let Some(function) = &scan.function
                    && scan
                        .sites
                        .iter()
                        .any(|site| site.request.is_none() && site.source.kind == SourceKind::Call)
                {
                    self.mark_sink((id, function.owner));
                }
            }
        }
        if self.literal_inputs.len() != literals {
            self.refinements
                .extend(std::mem::take(&mut self.awaiting_literal));
        }
        let by_name: HashMap<Symbol, ModuleId> = graph
            .keys()
            .map(|&id| (self.names.intern(inputs[&id].name), id))
            .collect();
        let mut children = HashMap::new();
        let mut submodules: HashMap<ModuleId, Vec<ModuleId>> = HashMap::new();
        let mut late = Vec::new();
        for &id in graph.keys() {
            if let Some(InitializerPublication::Normal { names, .. }) =
                publications.get(&id).map(Arc::as_ref)
            {
                self.published.entry(id).or_insert_with(|| {
                    // The provider joins the build once; its slots relocate
                    // by array index.
                    let relocation = self.names.join(&inputs[&id].source.table().names);
                    relocation
                        .symbols()
                        .zip(names)
                        .enumerate()
                        .filter_map(|(slot, (symbol, entry))| {
                            entry.as_ref().map(|_| (symbol, slot))
                        })
                        .collect()
                });
            }
            if let Some((parent, child)) = inputs[&id].name.rsplit_once('.')
                && let Some(&parent) = self.names.find(parent).and_then(|name| by_name.get(&name))
            {
                children.insert((parent, self.names.intern(child)), id);
                submodules.entry(parent).or_default().push(id);
                if arrived.contains(&id) {
                    late.push((parent, self.names.intern(child), id));
                }
            }
        }
        let members = Members {
            modules: inputs,
            publications,
            graph,
            children,
            submodules,
            declarations,
        };
        for (&id, batch) in &fresh {
            let (_, root) = members.root(id);
            self.flow.publish(Value::Source(id, root), (id, root));
            for (scan, _) in batch {
                self.observe(id, root, scan, &by_name);
            }
        }
        // A submodule that enters after its parent is a delta to every
        // selection already made on the parent object and to its escape.
        for (parent, name, child) in late {
            if let Some(targets) = self.module_selects.get(&(parent, name)).cloned() {
                for target in targets {
                    self.flow.publish(target, members.root(child));
                }
            }
            if self.escaped_modules.contains(&parent) {
                self.offer_module(members.root(parent), name);
            }
            if self.opened_modules.contains(&parent) {
                self.escape_module(&members, child);
            }
        }
        self.bind_aliases(&members, &fresh);
        for root in RuntimeRoot::COMPLETED {
            let name = self.names.intern(root.name());
            if let Some(&id) = by_name.get(&name)
                && fresh.contains_key(&id)
                && self.completed.insert(root)
            {
                self.completions.push((id, root));
                self.complete(&members, id, root);
            }
        }
        loop {
            self.propagate(&members);
            if self
                .scheduled
                .iter()
                .any(|(id, owner)| !graph[id].demanded.contains_key(owner))
                || !self.imports.is_empty()
                || !self.completions.is_empty()
            {
                break;
            }
            // Check at quiescence. Additional providers and later escapes can
            // reopen a previously closed site. Once exposed it stays exposed.
            let open: Vec<_> = self
                .projected
                .keys()
                .copied()
                .filter(|&site| !self.closed_projection(&members, site))
                .collect();
            if open.is_empty() {
                break;
            }
            for site in open {
                for demand in self.projected.remove(&site).unwrap() {
                    self.activate(demand);
                }
            }
        }
    }

    fn propagate(&mut self, members: &Members<'_, '_>) {
        while let Some((origin, usage)) = self.flow.next_effect() {
            if let Use::OpenMembers = usage {
                if let Origin::Callable((module, key)) = origin
                    && key.kind == SourceKind::Module
                {
                    self.open_module(members, module);
                }
                continue;
            }
            if let Use::Store(id) = usage {
                let (name, value) = self.stores[id];
                if let Origin::Callable((module, key)) = origin
                    && key.kind == SourceKind::Module
                {
                    if self
                        .module_stores
                        .entry(module)
                        .or_default()
                        .entry(name)
                        .or_default()
                        .insert(value)
                    {
                        for &target in self
                            .module_selects
                            .get(&(module, name))
                            .into_iter()
                            .flatten()
                        {
                            self.flow
                                .register(Value::Source(value.0, value.1), Use::Forward(target));
                        }
                    }
                    if self.escaped_modules.contains(&module) {
                        self.offer_module(members.root(module), name);
                    }
                    if !self.opened_modules.contains(&module) {
                        continue;
                    }
                }
                self.expose_stored(value);
                continue;
            }
            if let Use::BuiltinsEnvironment(module, source) = usage {
                // The unproved name can also select a member of a runtime
                // entry or of a namespace.
                let target = Value::Source(module, source);
                match origin {
                    Origin::Runtime(entry) => self.select_runtime(entry, None, target),
                    Origin::Namespace(_) => self
                        .flow
                        .produce(target, Origin::Namespace(NamespaceView::Method)),
                    _ => {}
                }
                // Modules, functions, bound methods and frames carry a
                // builtins environment. A class or instance has none: an
                // explicit `__builtins__` member is an ordinary selection.
                let environment = match origin {
                    Origin::Instance(_)
                    | Origin::Mapping(..)
                    | Origin::Runtime(_)
                    | Origin::Namespace(_) => false,
                    Origin::Callable((owner, key)) => {
                        self.origin_kind(owner, key) != MemberKind::Class
                    }
                    Origin::Import(_) | Origin::BoundMethod(_) => true,
                };
                if environment {
                    self.flow.produce(
                        Value::Source(module, source),
                        Origin::Mapping(MappingOwner::Builtins, module, source),
                    );
                }
                continue;
            }
            match origin {
                Origin::Runtime(entry) => {
                    if let Use::Select(select) = usage {
                        let Selection { name, target, .. } = self.selects[select];
                        self.select_runtime(entry, Some(name), target);
                    } else if matches!(
                        usage,
                        Use::Invoke(_) | Use::InvokeBound(_) | Use::Dispatch(_)
                    ) || matches!(usage, Use::Demand(d) if matches!(d.phase, DemandPhase::Call | DemandPhase::Escape | DemandPhase::Expose | DemandPhase::OpaqueArgument))
                    {
                        self.call_runtime(entry);
                    }
                }
                Origin::Namespace(view) => self.read_namespace(view, usage),
                Origin::Import(identity) => {
                    let (Use::Invoke(index) | Use::Dispatch(index)) = usage else {
                        continue;
                    };
                    let row = self.sites.get_mut(index);
                    if row.imported.contains(&identity) {
                        continue;
                    }
                    row.imported.push(identity);
                    for variant in 0..row.variants.len() {
                        self.deliver_imports(index, variant, identity);
                    }
                }
                Origin::Mapping(..) => {}
                Origin::Callable(key) => self.apply(members, key, usage),
                Origin::BoundMethod(key) => {
                    if let Use::Invoke(site) = usage {
                        self.invoke(site, key, Binding::Instance, true, members.declarations);
                    } else if let Use::InvokeBound(site) | Use::Dispatch(site) = usage {
                        self.invoke(site, key, Binding::Instance, false, members.declarations);
                    } else if let Use::Demand(demand) = usage
                        && !matches!(demand.phase, DemandPhase::Read | DemandPhase::Factory)
                    {
                        self.apply(members, key, usage);
                    }
                }
                Origin::Instance(key) => {
                    let site = match usage {
                        Use::Select(select) => {
                            let Selection { name, target, .. } = self.selects[select];
                            if name == sym::DUNDER_CLASS {
                                // The inherited class descriptor can return the
                                // receiver's class. Carry that origin through aliases
                                // to the same mutation and escape uses as a direct
                                // class reference. An override can add other origins.
                                self.flow.publish(target, key);
                            }
                            self.select_instance(key, name, target);
                            continue;
                        }
                        Use::InstanceLoss(site) => site,
                        // The statement that created the class holds the reads
                        // of its values (`creation_reads`), and `type.__new__`
                        // receives those of any other call.
                        Use::Demand(d) if d.phase == DemandPhase::ClassValues => continue,
                        // An instance of a class that a metaclass call made.
                        Use::Demand(d) if d.phase == DemandPhase::Create => {
                            self.expose_class(members, key, DemandPhase::OpaqueArgument);
                            d.source
                        }
                        // A class that a call of its metaclass made.
                        Use::Demand(d) if d.phase == DemandPhase::SubclassCheck => {
                            self.flow.produce(Value::CheckedClass, origin);
                            self.test_made_class(members, key, NameId::DunderSubclasscheck);
                            continue;
                        }
                        Use::Demand(d)
                            if matches!(
                                d.phase,
                                DemandPhase::Escape
                                    | DemandPhase::Expose
                                    | DemandPhase::OpaqueArgument
                            ) =>
                        {
                            self.expose_class(members, key, d.phase);
                            for name in CLASS_TESTS {
                                self.test_made_class(members, key, name);
                            }
                            d.source
                        }
                        Use::Invoke(site) | Use::InvokeBound(site) | Use::Dispatch(site) => {
                            self.sites.get(site).owner
                        }
                        Use::Base => key.1,
                        _ => continue,
                    };
                    self.instance_losses
                        .entry(key)
                        .and_modify(|s| *s = (*s).min(site))
                        .or_insert(site);
                }
            }
        }
        while let Some((target, site, binding, variant)) = self.refinements.pop() {
            self.refine(target, site, binding, variant);
        }
    }

    /// Every callable selected by a successful arm must have an ordinary
    /// binding plan. Missing members can only raise on a plain module with
    /// no attribute hook. Reopened calls keep the original operand demand.
    fn closed_projection(&self, members: &Members<'_, '_>, key: Callable) -> bool {
        let (module, owner) = key;
        let Some((id, _, site)) = self.sites.rows.get_full(&SiteKey {
            module,
            owner,
            member: false,
        }) else {
            return false;
        };
        let body = &self.projections[&key];
        if site.edges.is_empty()
            || !site.imported.is_empty()
            || site.edges.iter().any(|&(target, binding)| {
                self.escaped.contains(&target)
                    || self.bindings[&self.sites.binding(id, target, binding)]
                        .operands
                        .is_none()
                    || members.modules[&target.0]
                        .opaque_activation_sources
                        .is_none_or(|opaque| opaque.contains(&target.1))
            })
        {
            return false;
        }
        for variant in &site.variants {
            for &callee in &variant.call.callees {
                if callee.kind == SourceKind::FunctionDef {
                    if !site.edges.contains(&((module, callee), Binding::Unbound)) {
                        return false;
                    }
                    continue;
                }
                let Some(field) = body.attributes.iter().find(|a| a.source == callee) else {
                    return false;
                };
                let [receiver] = field.receivers.as_slice() else {
                    return false;
                };
                let Some(slot) = body.attributes.iter().find(|a| a.source == *receiver) else {
                    return false;
                };
                if slot.receivers != [members.root(module).1] {
                    return false;
                }
                let Some(name) = self.names.find(&field.name) else {
                    return false;
                };
                let Some(slot_name) = self.names.find(&slot.name) else {
                    return false;
                };
                let Some(writers) = self
                    .module_stores
                    .get(&module)
                    .and_then(|rows| rows.get(&slot_name))
                else {
                    return false;
                };
                let input = members.modules[&module];
                let table = input.source.table();
                let Some(writes) = table
                    .names
                    .find(&slot.name)
                    .and_then(|id| table.resolution.global_writes(id))
                else {
                    return false;
                };
                if !table.star_import_origins.is_empty() {
                    return false;
                }
                for &(scope, write) in writes {
                    use crate::closed_world::cfg::WriteSource;
                    use crate::tree::{Constant, Node};
                    let WriteSource::Value(rhs) = write else {
                        return false;
                    };
                    if matches!(
                        input.source.tree().node(rhs),
                        Node::Constant {
                            value: Constant::None
                        }
                    ) {
                        continue;
                    }
                    let Some(parameter) = table.formal_source(input.source.tree(), scope, rhs)
                    else {
                        return false;
                    };
                    let owner = (
                        module,
                        input
                            .source
                            .tree()
                            .source_key(table.scopes.scope(scope).node),
                    );
                    if self.escaped.contains(&owner)
                        || !writers.contains(&(module, parameter))
                        || members
                            .declarations
                            .get(&owner)
                            .is_none_or(|decl| !decl.required.contains(&parameter))
                        || self.callers.get(&owner).is_none_or(|plans| {
                            plans
                                .iter()
                                .any(|plan| self.bindings[plan.index()].operands.is_none())
                        })
                    {
                        return false;
                    }
                }
                for &writer in writers {
                    if !self.imported_actuals(writer) {
                        return false;
                    }
                }
                let mut receivers = self
                    .flow
                    .candidates(Value::Source(module, *receiver))
                    .peekable();
                if receivers.peek().is_none() {
                    return false;
                }
                for origin in receivers {
                    let Origin::Callable((provider, root)) = *origin else {
                        return false;
                    };
                    if root.kind != SourceKind::Module
                        || !self.closed_field(members, provider, name, site)
                    {
                        return false;
                    }
                }
            }
        }
        true
    }

    fn imported_actuals(&self, writer: Callable) -> bool {
        let Some(actuals) = self.actuals.get(&writer) else {
            return false;
        };
        actuals.iter().all(|&(plan,index)| {
            self.bindings[plan.index()].sites.iter().all(|&id| {
                let site=self.sites.get(id);
                site.variants.iter().all(|variant| {
                    variant.call.imported_arguments.contains(&index) &&
                    variant.call.arguments[index].1.iter().all(|&source| {
                        let mut values=self.flow.candidates(Value::Source(site.module,source)).peekable();
                        values.peek().is_some() && values.all(|value| matches!(value,Origin::Callable((_,root)) if root.kind==SourceKind::Module))
                    })
                })
            })
        })
    }

    fn closed_field(
        &self,
        members: &Members<'_, '_>,
        provider: ModuleId,
        name: Symbol,
        site: &Site,
    ) -> bool {
        let Some((names, false)) = members.exit_binding(provider) else {
            return false;
        };
        if self.binding(provider, names, sym::DUNDER_GETATTR).is_some()
            || members.children.contains_key(&(provider, name))
            || self
                .module_stores
                .get(&provider)
                .is_some_and(|writes| writes.contains_key(&name))
        {
            return false;
        }
        let input = members.modules[&provider];
        let policy = crate::closed_world::premise::PolicyReader::new(input.policy.callback, None);
        let table = input.source.table();
        if policy.is_unrestricted()
            || table
                .names
                .find(self.names.get(name))
                .is_some_and(|slot| policy.admits(slot))
        {
            return false;
        }
        let Some(binding) = self.binding(provider, names, name) else {
            return true;
        };
        binding.only_functions
            && binding.reexports.is_empty()
            && !binding.declarations.is_empty()
            && binding.declarations.iter().all(|&source| {
                source.kind == SourceKind::FunctionDef
                    && site.edges.contains(&((provider, source), Binding::Unbound))
            })
    }

    /// `super()` searched after `class`: the member `name` of the first class
    /// after it that defines `name`, bound to the instance. The walk follows
    /// a chain of closed source classes with one base each. An open class, a
    /// second base or a builtin base ends it with no source callee: name
    /// dispatch still activates every candidate.
    fn select_super(&mut self, class: Callable, name: Symbol, target: Value) {
        let mut class = class;
        let mut seen = HashSet::new();
        loop {
            let Some(facts) = self.classes.get(&class) else {
                return;
            };
            if facts.open || facts.bases.len() != 1 || !seen.insert(class) {
                return;
            }
            let base = (class.0, facts.bases[0]);
            let Some(base_facts) = self.classes.get(&base) else {
                return;
            };
            if base_facts.member(name).is_some() || base_facts.defined(name).next().is_some() {
                self.select_instance(base, name, target);
                return;
            }
            class = base;
        }
    }

    /// A class selects a member that it and its bases lack on its metaclass:
    /// the class is the instance that the member binds. The search follows
    /// the metaclass's own bases.
    fn select_metaclass(&mut self, members: &Members<'_, '_>, metaclass: Callable, select: usize) {
        let Selection {
            name,
            target,
            receiver,
        } = self.selects[select];
        let Some(class) = self.classes.get(&metaclass).cloned() else {
            return;
        };
        if class.member(name).is_none() && class.defined(name).next().is_none() {
            for &base in &class.bases {
                self.flow.register(
                    Value::Source(metaclass.0, base),
                    Use::SelectInstance(select),
                );
            }
            return;
        }
        self.select_instance(metaclass, name, target);
        if let Some(receiver) = receiver {
            self.bind_class_receiver(members, metaclass, name, MemberKind::Function, receiver);
        }
    }

    /// The class `receiver` selects `name`, which `owner` holds: each member
    /// of `kind` takes the receiver as its first parameter.
    fn bind_class_receiver(
        &mut self,
        members: &Members<'_, '_>,
        owner: Callable,
        name: Symbol,
        kind: MemberKind,
        receiver: Callable,
    ) {
        for member in self.member_origins(owner, name) {
            let member = (owner.0, member);
            if self.bound_kind(member, name) != kind {
                continue;
            }
            let functions = match self.descriptors.get(&member) {
                Some((_, held)) => held.clone(),
                None => vec![member],
            };
            for function in functions {
                if let Some(declaration) = members.declarations.get(&function)
                    && let Some(&first) = declaration.positional.first()
                {
                    self.flow
                        .publish(Value::Source(function.0, first), receiver);
                }
            }
        }
    }

    /// An instance of `class` selects member `name` into `target`: a
    /// function binds the instance; any other member is itself.
    fn select_instance(&mut self, class: Callable, name: Symbol, target: Value) {
        for member in self.member_origins(class, name) {
            if self.bound_kind((class.0, member), name) == MemberKind::Function {
                self.flow
                    .produce(target, Origin::BoundMethod((class.0, member)));
            } else {
                self.flow
                    .register(Value::Source(class.0, member), Use::Forward(target));
            }
        }
    }

    /// The program can call `entry`. An importer entry needs an object that
    /// has it, so its call waits until one can reach the program.
    fn call_runtime(&mut self, entry: molt_codegen_abi::RuntimeCallable) {
        let importer = molt_codegen_abi::RuntimeCallable::IMPORTERS
            .iter()
            .find(|row| row.entry == entry);
        if importer.is_some_and(|row| !self.importer_reach.has(row)) {
            self.withheld.insert(entry);
        } else {
            self.runtime_calls.insert(entry);
        }
    }

    /// Admit the importer entries that a new fact lets the program reach.
    fn reach_importers(&mut self) {
        if self.importer_reach.computed {
            for module in std::mem::take(&mut self.importer_reach.unknown_modules) {
                self.importer_reach.read_every_name(&module);
            }
        }
        for row in molt_codegen_abi::RuntimeCallable::IMPORTERS {
            if self.importer_reach.has(row)
                && (row.members.is_empty() || self.withheld.remove(&row.entry))
            {
                self.runtime_calls.insert(row.entry);
            }
        }
    }

    /// Select a member of a runtime entry; `None` is an unproved name. A
    /// pinned function has its name, module and docstring. Any other member
    /// of it needs its body. A member of an object method carries the method.
    fn select_runtime(
        &mut self,
        entry: molt_codegen_abi::RuntimeCallable,
        name: Option<Symbol>,
        target: Value,
    ) {
        if matches!(
            name,
            Some(
                sym::DUNDER_NAME
                    | sym::DUNDER_QUALNAME
                    | sym::DUNDER_MODULE
                    | sym::DUNDER_DOC
                    | sym::DUNDER_CLASS
            )
        ) {
            return;
        }
        if molt_codegen_abi::RuntimeCallable::IMPORTERS
            .iter()
            .any(|row| row.entry == entry)
        {
            self.call_runtime(entry);
        } else {
            self.flow.produce(target, Origin::Runtime(entry));
        }
    }

    /// One use reaches a namespace that can hold runtime entries. A read
    /// carries the entries it can yield and demands none of them. A use the
    /// flow does not follow demands all of them.
    fn read_namespace(&mut self, view: NamespaceView, usage: Use) {
        match usage {
            Use::Element(read) => {
                let (module, body, row) = &self.elements[read];
                let element = &body.elements[*row];
                let target = Value::Source(*module, element.source);
                let entries = match view {
                    NamespaceView::Mapping => element.protocol == ElementProtocol::Subscript,
                    NamespaceView::Contents => true,
                    NamespaceView::Method | NamespaceView::Lookup | NamespaceView::Getter => false,
                };
                if !entries {
                    return;
                }
                // A set that rests on a graph fact can lose it, so only an
                // unconditional set excludes a name.
                let keys = element
                    .key
                    .as_ref()
                    .filter(|keys| keys.premises.is_unconditional());
                if let Some(keys) = keys {
                    for (name, member) in runtime_members() {
                        if keys.names.contains(name.as_str()) {
                            self.flow.produce(target, member);
                        }
                    }
                    return;
                }
                for (_, member) in runtime_members() {
                    self.flow.produce(target, member);
                }
            }
            Use::Select(select) => {
                let Selection { name, target, .. } = self.selects[select];
                let lookup = matches!(view, NamespaceView::Mapping | NamespaceView::Contents)
                    && DictLookup::from_source(self.names.get(name)).is_some();
                let view = if lookup {
                    NamespaceView::Lookup
                } else {
                    NamespaceView::Method
                };
                self.flow.produce(target, Origin::Namespace(view));
            }
            Use::Invoke(site) | Use::InvokeBound(site) | Use::Dispatch(site) => {
                let row = self.sites.get_mut(site);
                if row.namespaces.contains(&view) {
                    return;
                }
                row.namespaces.push(view);
                for variant in 0..row.variants.len() {
                    self.deliver_namespace(site, variant, view);
                }
            }
            Use::Demand(demand)
                if !matches!(
                    demand.phase,
                    DemandPhase::Escape | DemandPhase::Expose | DemandPhase::OpaqueArgument
                ) => {}
            Use::Demand(_) | Use::Copied => {
                for (_, entry) in runtime_entries() {
                    self.call_runtime(entry);
                }
            }
            Use::Forward(_)
            | Use::InstanceLoss(_)
            | Use::Store(_)
            | Use::OpenMembers
            | Use::SelectInstance(_)
            | Use::CreateThrough(_)
            | Use::SelectMetaclass(_)
            | Use::SelectSuper(_)
            | Use::Base
            | Use::BuiltinsEnvironment(..) => {}
        }
    }

    /// The site's callee value is `view`: a call in `variant` yields the
    /// members its key can name.
    fn deliver_namespace(&mut self, site: usize, variant: usize, view: NamespaceView) {
        let row = self.sites.get(site);
        let strings = &row.variant(variant).call.argument_strings;
        let key = match view {
            NamespaceView::Method => None,
            NamespaceView::Lookup => strings.first(),
            NamespaceView::Getter => strings.last(),
            NamespaceView::Mapping | NamespaceView::Contents => return,
        };
        let key = key.and_then(|key| key.as_deref());
        let target = Value::Source(row.module, row.owner);
        for (name, member) in runtime_members() {
            if key.is_none_or(|key| key == name.as_str()) {
                self.flow.produce(target, member);
            }
        }
    }

    /// One use reaches one origin.
    fn apply(&mut self, members: &Members<'_, '_>, origin: Callable, usage: Use) {
        let (module, source) = origin;
        if let Use::Demand(demand) = usage
            && matches!(
                demand.phase,
                DemandPhase::Escape | DemandPhase::Expose | DemandPhase::OpaqueArgument
            )
        {
            self.escaped.insert(origin);
        }
        match (self.origin_kind(module, source), usage) {
            (_, Use::Forward(_)) => unreachable!("forwarding belongs to the value queue"),
            (_, Use::Select(select)) => {
                self.select_member(members, origin, select);
                return;
            }
            (MemberKind::Class, Use::SelectInstance(select)) => {
                self.select_metaclass(members, origin, select);
                return;
            }
            (MemberKind::Class, Use::SelectSuper(select)) => {
                let Selection { name, target, .. } = self.selects[select];
                self.select_super(origin, name, target);
                return;
            }
            (_, Use::CreateThrough(creation)) => {
                self.create_through(members, origin, creation);
                return;
            }
            (MemberKind::Class, Use::SelectMetaclass(select)) => {
                let Some(class) = self.classes.get(&origin).cloned() else {
                    return;
                };
                for &metaclass in &class.metaclass {
                    self.flow.register(
                        Value::Source(module, metaclass),
                        Use::SelectInstance(select),
                    );
                }
                for &base in &class.bases {
                    self.flow
                        .register(Value::Source(module, base), Use::SelectMetaclass(select));
                }
                return;
            }
            (_, Use::SelectInstance(_) | Use::SelectMetaclass(_)) => return,
            (_, Use::SelectSuper(_)) => return,
            (_, Use::Base) => {
                self.subclassed.insert(origin);
                self.make_live(members, origin);
                return;
            }
            (MemberKind::ClassMethod | MemberKind::StaticMethod, usage) => {
                // A descriptor stands for what it holds: a call invokes a
                // function with its binding; any other use reaches it.
                let Some((binding, functions)) = self.descriptors.get(&origin).cloned() else {
                    return;
                };
                for function in functions {
                    if self.origin_kind(function.0, function.1) == MemberKind::Class {
                        self.use_held_class(function, usage);
                        continue;
                    }
                    match usage {
                        Use::Invoke(site) => {
                            self.invoke(site, function, binding, true, members.declarations);
                        }
                        Use::InvokeBound(site) | Use::Dispatch(site) => {
                            self.invoke(site, function, binding, false, members.declarations);
                        }
                        Use::Demand(demand) => self
                            .flow
                            .register(Value::Source(function.0, function.1), Use::Demand(demand)),
                        Use::InstanceLoss(_)
                        | Use::Forward(_)
                        | Use::Select(_)
                        | Use::Store(_)
                        | Use::OpenMembers
                        | Use::SelectInstance(_)
                        | Use::CreateThrough(_)
                        | Use::SelectMetaclass(_)
                        | Use::SelectSuper(_)
                        | Use::Base
                        | Use::BuiltinsEnvironment(..)
                        | Use::Element(_)
                        | Use::Copied => {}
                    }
                }
                return;
            }
            (
                MemberKind::Class,
                Use::Invoke(site) | Use::InvokeBound(site) | Use::Dispatch(site),
            ) => {
                self.constructions.entry(origin).or_default().insert(site);
                let call = self.sites.get(site);
                self.flow.produce(
                    Value::Source(call.module, call.owner),
                    Origin::Instance(origin),
                );
                self.make_live(members, origin);
                return;
            }
            (MemberKind::Class, Use::Demand(demand)) if demand.phase == DemandPhase::Create => {
                self.create_instance(members, origin, demand);
                return;
            }
            (MemberKind::Class, Use::Demand(demand)) => {
                if matches!(
                    demand.phase,
                    DemandPhase::Escape
                        | DemandPhase::Expose
                        | DemandPhase::OpaqueArgument
                        | DemandPhase::Mutate
                        | DemandPhase::ClassValues
                ) {
                    self.expose_class(members, origin, demand.phase);
                } else if demand.phase == DemandPhase::ClassSubscription {
                    self.subscribe_class(origin);
                } else if demand.phase == DemandPhase::SubclassCheck {
                    self.flow.publish(Value::CheckedClass, origin);
                    self.test_class(origin, NameId::DunderSubclasscheck);
                } else if demand.phase == DemandPhase::InstanceCheck {
                    self.test_class(origin, NameId::DunderInstancecheck);
                }
                if demand.phase != DemandPhase::Read {
                    self.make_live(members, origin);
                }
                return;
            }
            _ => {}
        }
        if source.kind == SourceKind::Module {
            if let Use::Demand(demand) = usage
                && matches!(
                    demand.phase,
                    DemandPhase::Escape | DemandPhase::Expose | DemandPhase::OpaqueArgument
                )
            {
                self.escape_module(members, module);
            }
            return;
        }
        let Some(declaration) = members.declarations.get(&origin) else {
            return;
        };
        match usage {
            Use::Demand(demand) => match demand.phase {
                DemandPhase::Read | DemandPhase::Factory => {
                    self.read.insert(origin);
                }
                DemandPhase::Call if declaration.kind != FunctionKind::Sync => {}
                // Advancing a generator or awaiting a coroutine resumes its
                // body: a for statement, yield from or await turns the
                // call's Resume row into the protocol's own phase.
                DemandPhase::Iterate | DemandPhase::AsyncIterate | DemandPhase::Await
                    if declaration.kind != FunctionKind::Sync =>
                {
                    self.scheduled.insert((
                        module,
                        DemandOwner {
                            source,
                            arguments: Vec::new(),
                        },
                    ));
                }
                DemandPhase::Call
                | DemandPhase::Escape
                | DemandPhase::Expose
                | DemandPhase::Resume => {
                    self.scheduled.insert((
                        module,
                        DemandOwner {
                            source,
                            arguments: Vec::new(),
                        },
                    ));
                }
                _ => {}
            },
            Use::Invoke(site) => {
                self.invoke(site, origin, Binding::Unbound, true, members.declarations);
            }
            Use::Dispatch(site) => {
                self.invoke(site, origin, Binding::Unbound, false, members.declarations);
            }
            Use::InvokeBound(site) => {
                self.invoke(site, origin, Binding::Instance, false, members.declarations);
            }
            Use::InstanceLoss(_)
            | Use::Forward(_)
            | Use::Select(_)
            | Use::Store(_)
            | Use::OpenMembers
            | Use::SelectInstance(_)
            | Use::CreateThrough(_)
            | Use::SelectMetaclass(_)
            | Use::SelectSuper(_)
            | Use::Base
            | Use::BuiltinsEnvironment(..)
            | Use::Element(_)
            | Use::Copied => {
                unreachable!("handled above")
            }
        }
    }
}

/// The only entries to a source initializer, in the defining module.
#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub struct ResolvedInitializer {
    pub initializer: SourceKey,
    pub owner: SourceKey,
    pub sites: Vec<SourceKey>,
}

/// One module's receiver facts on the settled member selection (design 78,
/// 3.8 and 5.6): the methods whose first parameter is always an instance of
/// exactly one class statement of the module, and why each constructed
/// class's initializer may have an unresolved entry.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct ReceiverFacts {
    /// A class object escaped, or a write can change member selection on
    /// one of its instances. These are class sites, not deferred functions.
    pub exposed_classes: BTreeSet<SourceKey>,
    /// Classes on which a reached write may store a name that class
    /// creation selects (`is_creation_hook`).
    pub replaced_hooks: BTreeSet<SourceKey>,
    /// (method, class statement), sorted.
    pub exact_receivers: Vec<(SourceKey, SourceKey)>,
    pub resolved_initializers: Vec<ResolvedInitializer>,
    /// (class statement, the first entry or exposure that refused it).
    pub initializer_refusals: Vec<(SourceKey, InitializerRefusal)>,
}

impl SourceDemands {
    /// A class whose every instance the pass sees: not open, no live class
    /// inherits from it, and no code the pass cannot follow receives it.
    fn closed_class(&self, origin: Callable, class: &ClassFacts) -> Option<OpenClass> {
        if class.open {
            Some(OpenClass::Open)
        } else if self.subclassed.contains(&origin) {
            Some(OpenClass::Subclassed)
        } else if let Some(&phase) = self.unfollowed.get(&origin) {
            Some(OpenClass::Unfollowed(phase))
        } else {
            None
        }
    }

    /// Why a call or read can enter `function` other than as a method of
    /// its class's instances, if one can.
    fn entered_unbound(&self, function: Callable, class: Callable) -> Option<UnboundEntry> {
        if self.escaped.contains(&function) {
            Some(UnboundEntry::Escaped)
        } else if self.callers.get(&function).is_some_and(|plans| {
            plans.iter().any(|plan| {
                self.bindings
                    .get_index(plan.index())
                    .expect("reached binding")
                    .0
                    .binding
                    != Binding::Instance
            })
        }) {
            Some(UnboundEntry::DirectCall)
        } else if self.read.contains(&function) {
            Some(UnboundEntry::ClassSelection)
        } else if self.classes.iter().any(|(&other, facts)| {
            other != class
                && facts.members.iter().any(|member| {
                    member.origins.iter().flatten().any(|&origin| {
                        self.flow
                            .origins(Value::Source(other.0, origin))
                            .any(|&origin| origin == function)
                    })
                })
        }) {
            Some(UnboundEntry::OtherClass)
        } else {
            None
        }
    }

    fn receiver_facts(&self) -> BTreeMap<ModuleId, ReceiverFacts> {
        let mut facts: BTreeMap<ModuleId, ReceiverFacts> = BTreeMap::new();
        for (&origin, class) in &self.classes {
            let (module, source) = origin;
            if !self.live.contains(&origin) || self.closed_class(origin, class).is_some() {
                continue;
            }
            for member in &class.members {
                let (MemberKind::Function, Some([function])) =
                    (member.kind, member.origins.as_deref())
                else {
                    continue;
                };
                if function.kind == SourceKind::FunctionDef
                    && class.definitions.binary_search(function).is_ok()
                    && self.entered_unbound((module, *function), origin).is_none()
                {
                    facts
                        .entry(module)
                        .or_default()
                        .exact_receivers
                        .push((*function, source));
                }
            }
        }
        for (&origin, sites) in &self.constructions {
            let (module, source) = origin;
            let Some(class) = self.classes.get(&origin) else {
                continue;
            };
            let refusal = sites.iter().find_map(|&site| {
                let call = self.sites.get(site).call();
                let line = call.owner.line;
                if self.sites.get(site).module != module {
                    Some(InitializerRefusal::ForeignConstruction { line })
                } else if !self.flow.sole_callee(self.sites.get(site).callee, origin) {
                    Some(InitializerRefusal::AmbiguousCallee { line })
                } else if call
                    .arguments
                    .iter()
                    .any(|(selector, _, _)| !matches!(selector, Some(Selector::Position(_))))
                {
                    Some(InitializerRefusal::PackedArguments { line })
                } else {
                    None
                }
            });
            let refusal = refusal.or_else(|| {
                self.closed_class(origin, class)
                    .map(InitializerRefusal::Class)
            });
            let initializer =
                class
                    .member(sym::DUNDER_INIT)
                    .and_then(|member| match member.origins.as_deref() {
                        Some([function]) if function.kind == SourceKind::FunctionDef => {
                            Some(*function)
                        }
                        _ => None,
                    });
            let refusal = refusal.or_else(|| match initializer {
                None => Some(InitializerRefusal::NoSourceInitializer),
                Some(function) => self
                    .entered_unbound((module, function), origin)
                    .map(InitializerRefusal::Initializer),
            });
            let row = facts.entry(module).or_default();
            if let Some(reason) = refusal.or_else(|| {
                self.instance_losses
                    .get(&origin)
                    .map(|site| InitializerRefusal::InstanceExposure { line: site.line })
            }) {
                row.initializer_refusals.push((source, reason));
            } else if let Some(initializer) = initializer {
                let mut sites: Vec<_> = sites.iter().map(|&i| self.sites.get(i).owner).collect();
                sites.sort_unstable();
                sites.dedup();
                row.resolved_initializers.push(ResolvedInitializer {
                    initializer,
                    owner: source,
                    sites,
                });
            }
        }
        for row in facts.values_mut() {
            row.exact_receivers.sort();
            row.resolved_initializers.sort();
            row.initializer_refusals.sort();
        }
        facts
    }
}

/// The program a member selection reads: each reached module's source,
/// initializer publication and discovery, and the declarations it reached.
struct Members<'a, 'm> {
    modules: &'a CatalogModules<'m, 'm, 'm>,
    publications: &'a HashMap<ModuleId, Arc<InitializerPublication>>,
    graph: &'a BTreeMap<ModuleId, ModuleDiscovery>,
    /// Each reached submodule by its parent and its last name component.
    children: HashMap<(ModuleId, Symbol), ModuleId>,
    /// Each reached module's reached submodules.
    submodules: HashMap<ModuleId, Vec<ModuleId>>,
    declarations: &'a HashMap<Callable, Declaration>,
}

impl Members<'_, '_> {
    fn root(&self, module: ModuleId) -> Callable {
        (
            module,
            self.modules[&module].source.tree().source_key(Tree::ROOT),
        )
    }

    /// The module's normal-exit binding of `name`, if its initializer has a
    /// normal exit.
    fn exit_binding(
        &self,
        module: ModuleId,
    ) -> Option<(&[Option<super::publication::ExitBinding>], bool)> {
        match self.publications.get(&module)?.as_ref() {
            InitializerPublication::Normal {
                names,
                has_star_import,
            } => Some((names, *has_star_import)),
            InitializerPublication::NoNormalExit => None,
        }
    }
}

impl SourceDemands {
    fn binding<'b>(
        &self,
        module: ModuleId,
        names: &'b [Option<super::publication::ExitBinding>],
        name: Symbol,
    ) -> Option<&'b super::publication::ExitBinding> {
        names[*self.published[&module].get(&name)?].as_ref()
    }

    fn expose_stored(&mut self, (module, source): Callable) {
        self.activate(OpenDemand {
            module,
            source,
            phase: DemandPhase::Expose,
            argument_count: None,
            enclosing_owner: None,
            argument_call: None,
        });
    }

    fn select(&mut self, name: Symbol, target: Value) -> usize {
        self.select_on(name, target, None)
    }

    fn select_on(&mut self, name: Symbol, target: Value, receiver: Option<Callable>) -> usize {
        let key = Selection {
            name,
            target,
            receiver,
        };
        if let Some(&id) = self.select_ids.get(&key) {
            return id;
        }
        let id = self.selects.len();
        self.selects.push(key);
        self.select_ids.insert(key, id);
        id
    }

    /// Bind each import alias to what it reads: `import a.b` the module
    /// `a`, `from m import x` the submodule `m.x` and the member `x` that
    /// `m`'s namespace selects.
    fn bind_aliases(&mut self, members: &Members<'_, '_>, fresh: &Batches) {
        for &provider in fresh.keys() {
            let name = self.names.intern(members.modules[&provider].name);
            self.flow
                .publish(Value::Registry(name), members.root(provider));
            self.flow
                .publish(Value::RegistryRead, members.root(provider));
        }
        for (index, variant, row) in std::mem::take(&mut self.imports) {
            let site = self.sites.get(index);
            let target = Value::Source(site.module, site.owner);
            let transfer = Arc::clone(&site.variant(variant).imports[row]);
            for base in &transfer.returned_modules {
                self.bind_alias(base, target, None);
            }
        }
        for (&id, batch) in fresh {
            for (scan, _) in batch {
                for binding in &scan.bindings {
                    let target = Value::Source(id, binding.alias);
                    let member = match &binding.member {
                        ImportedMember::Module | ImportedMember::All => None,
                        ImportedMember::Name(member) => Some(self.names.intern(member)),
                    };
                    for base in &binding.bases {
                        self.bind_alias(base, target, member);
                    }
                }
            }
        }
    }

    fn bind_alias(&mut self, base: &str, target: Value, member: Option<Symbol>) {
        let name = self.names.intern(base);
        // A reached registration can supply an import before or after its
        // static provider arrives. Keep both positive origins.
        let use_ = match member {
            Some(field) => Use::Select(self.select(field, target)),
            None => Use::Forward(target),
        };
        self.flow.register(Value::Registry(name), use_);
        self.flow.register(Value::RegistryWrite, use_);
    }

    /// The members named `name` of one origin flow to the selection's value.
    /// An origin whose member the facts cannot name makes its owner live.
    fn select_member(&mut self, members: &Members<'_, '_>, origin: Callable, select: usize) {
        let Selection {
            name,
            target,
            receiver,
        } = self.selects[select];
        let (module, source) = origin;
        match source.kind {
            SourceKind::Module => {
                for &(owner, key) in self
                    .module_stores
                    .get(&module)
                    .and_then(|m| m.get(&name))
                    .into_iter()
                    .flatten()
                {
                    self.flow
                        .register(Value::Source(owner, key), Use::Forward(target));
                }
                self.module_selects
                    .entry((module, name))
                    .or_default()
                    .push(target);
                if let Some(&child) = members.children.get(&(module, name)) {
                    self.flow.publish(target, members.root(child));
                }
                let Some((names, has_star_import)) = members.exit_binding(module) else {
                    return;
                };
                let scan = members.graph[&module].initializer.scan();
                let binding = self.binding(module, names, name);
                if let Some(binding) = binding {
                    for &declaration in &binding.declarations {
                        self.flow.publish(target, (module, declaration));
                    }
                    for reexport in &binding.reexports {
                        self.flow.register(
                            Value::Source(module, scan.bindings[reexport.0].alias),
                            Use::Forward(target),
                        );
                    }
                }
                if binding.is_none_or(|binding| binding.may_be_absent) {
                    // A star import may bind it; PEP 562 `__getattr__` may
                    // supply it.
                    if has_star_import {
                        for star in scan
                            .bindings
                            .iter()
                            .filter(|binding| binding.member == ImportedMember::All)
                        {
                            let select = self.select(name, target);
                            self.flow
                                .register(Value::Source(module, star.alias), Use::Select(select));
                        }
                    }
                    if name != sym::DUNDER_GETATTR
                        && let Some(getattr) = self.binding(module, names, sym::DUNDER_GETATTR)
                    {
                        for &declaration in &getattr.declarations {
                            self.flow.register(
                                Value::Source(module, declaration),
                                Use::Demand(OpenDemand {
                                    module,
                                    source: declaration,
                                    phase: DemandPhase::Call,
                                    argument_count: None,
                                    enclosing_owner: None,
                                    argument_call: None,
                                }),
                            );
                        }
                    }
                }
            }
            SourceKind::ClassDef => {
                let Some(class) = self.classes.get(&origin).cloned() else {
                    self.make_live(members, origin);
                    return;
                };
                let receiver = receiver.unwrap_or(origin);
                self.bind_class_receiver(members, origin, name, MemberKind::ClassMethod, receiver);
                match class.member(name) {
                    Some(Member {
                        origins: Some(origins),
                        ..
                    }) => {
                        for &member in origins {
                            if self.origin_kind(module, member) == MemberKind::Opaque {
                                // A descriptor such as `property` runs a body
                                // the facts do not name.
                                self.make_live(members, origin);
                            }
                            self.flow
                                .register(Value::Source(module, member), Use::Forward(target));
                        }
                    }
                    Some(Member { origins: None, .. }) => {
                        self.make_live(members, origin);
                        for member in self.member_origins(origin, name) {
                            self.flow
                                .register(Value::Source(module, member), Use::Forward(target));
                        }
                    }
                    None => {
                        if class.open {
                            self.make_live(members, origin);
                        }
                        let select = self.select_on(name, target, Some(receiver));
                        for &base in &class.bases {
                            self.flow
                                .register(Value::Source(module, base), Use::Select(select));
                        }
                        // After the class and its bases, `type.__getattribute__`
                        // finds the member on the metaclass, with the class as
                        // the metaclass instance it binds.
                        for &metaclass in &class.metaclass {
                            self.flow.register(
                                Value::Source(module, metaclass),
                                Use::SelectInstance(select),
                            );
                        }
                    }
                }
            }
            // Calling a function's `__call__` calls the function.
            SourceKind::FunctionDef | SourceKind::AsyncFunctionDef | SourceKind::Lambda
                if name == sym::DUNDER_CALL =>
            {
                self.flow.publish(target, origin);
            }
            _ => {}
        }
    }

    /// A use of a descriptor that holds a class. The native wrapper calls
    /// what it holds when it is called and hands it out when it is exposed.
    /// Holding, binding or releasing the wrapper does not run the class. The
    /// binding shifts the constructor's arguments, so a call exposes the
    /// class instead of adding a construction with known operands.
    fn use_held_class(&mut self, class: Callable, usage: Use) {
        let runs = match usage {
            Use::Invoke(_) | Use::InvokeBound(_) | Use::Dispatch(_) => true,
            Use::Demand(demand) => matches!(
                demand.phase,
                DemandPhase::Call
                    | DemandPhase::Class
                    | DemandPhase::Escape
                    | DemandPhase::Expose
                    | DemandPhase::OpaqueArgument
            ),
            _ => false,
        };
        if runs {
            self.expose_stored(class);
        }
    }

    /// `C[item]` calls the `__class_getitem__` that `C`, a base or its
    /// metaclass supplies. A subscription of `C` or an opaque holder of `C`
    /// can run it; constructing `C` cannot.
    fn subscribe_class(&mut self, origin: Callable) {
        let target = Value::ClassItem(origin);
        let name = self
            .names
            .intern(molt_codegen_abi::NameId::DunderClassGetitem.as_str());
        let select = self.select(name, target);
        self.flow
            .register(Value::Source(origin.0, origin.1), Use::Select(select));
        self.flow.register(
            target,
            Use::Demand(OpenDemand {
                module: origin.0,
                source: origin.1,
                phase: DemandPhase::Expose,
                argument_count: None,
                enclosing_owner: None,
                argument_call: None,
            }),
        );
    }

    /// Only an opaque consumer can select an arbitrary member. Losing
    /// precision after an earlier construction must still wake its methods.
    fn expose_class(&mut self, members: &Members<'_, '_>, origin: Callable, phase: DemandPhase) {
        if let Some(old) = self.unfollowed.get_mut(&origin) {
            *old = (*old).min(phase);
            return;
        }
        self.unfollowed.insert(origin, phase);
        self.subscribe_class(origin);
        for name in CLASS_TESTS {
            self.test_class(origin, name);
        }
        if let Some(class) = self.classes.get(&origin) {
            for &source in &class.definitions {
                if members.declarations.contains_key(&(origin.0, source)) {
                    self.scheduled.insert((
                        origin.0,
                        DemandOwner {
                            source,
                            arguments: Vec::new(),
                        },
                    ));
                }
            }
        }
    }

    /// A test against `C` calls the check that its metaclass defines or
    /// inherits. Creating or using `C` in any other way does not.
    fn test_class(&mut self, origin: Callable, name: NameId) {
        let target = Value::Implied(origin);
        let name = self.names.intern(name.as_str());
        let select = self.select_on(name, target, Some(origin));
        self.flow.register(
            Value::Source(origin.0, origin.1),
            Use::SelectMetaclass(select),
        );
        self.demand_implied(origin);
    }

    /// The same test against a class that a call of its metaclass made.
    fn test_made_class(&mut self, members: &Members<'_, '_>, metaclass: Callable, name: NameId) {
        let target = Value::Implied(metaclass);
        let name = self.names.intern(name.as_str());
        let select = self.select(name, target);
        self.select_metaclass(members, metaclass, select);
        self.demand_implied(metaclass);
    }

    /// `super().__new__(cls)` in a method of a source class: the call makes
    /// an instance of `class`. A native `__new__` runs none of its methods
    /// but the `mro` of a metaclass; a source one is a call of its own; an
    /// unknown one may do anything with the class.
    fn create_instance(&mut self, members: &Members<'_, '_>, class: Callable, demand: OpenDemand) {
        if let Some(call) = demand.argument_call {
            self.flow
                .produce(Value::Source(demand.module, call), Origin::Instance(class));
        }
        self.make_live(members, class);
        let name = self.names.intern(NameId::Mro.as_str());
        let target = Value::Implied(class);
        let select = self.select(name, target);
        self.flow
            .register(Value::Source(class.0, class.1), Use::SelectInstance(select));
        self.demand_implied(class);
        let searched = demand
            .enclosing_owner
            .and_then(|owner| self.enclosing.get(&(demand.module, owner)).copied());
        // The bases of `class` can hold siblings of the calling class.
        match searched {
            Some(searched) => {
                for start in [searched, class] {
                    let creation = Creation {
                        class,
                        direct: true,
                    };
                    self.create_after(members, start, creation);
                }
            }
            None => self.expose_class(members, class, DemandPhase::OpaqueArgument),
        }
    }

    /// Search the bases of `searched` for the `__new__` of `creation`.
    fn create_after(&mut self, members: &Members<'_, '_>, searched: Callable, creation: Creation) {
        let facts = self
            .classes
            .get(&searched)
            .filter(|facts| facts.known_constructor)
            .cloned();
        let Some(facts) = facts else {
            self.expose_class(members, creation.class, DemandPhase::OpaqueArgument);
            return;
        };
        let direct = creation.direct && !facts.open && facts.bases.len() == 1;
        let (index, _) = self.creations.insert_full(Creation {
            class: creation.class,
            direct,
        });
        for &base in &facts.bases {
            self.flow
                .register(Value::Source(searched.0, base), Use::CreateThrough(index));
        }
    }

    fn create_through(&mut self, members: &Members<'_, '_>, base: Callable, creation: usize) {
        let creation = self.creations[creation];
        let name = self.names.intern(NameId::DunderNew.as_str());
        let Some(facts) = self.classes.get(&base) else {
            self.expose_class(members, creation.class, DemandPhase::OpaqueArgument);
            return;
        };
        if facts.member(name).is_none() && facts.defined(name).next().is_none() {
            self.create_after(members, base, creation);
        } else if !creation.direct {
            self.expose_class(members, creation.class, DemandPhase::OpaqueArgument);
        }
    }

    /// The runtime calls each member that reaches `Value::Implied(class)`.
    fn demand_implied(&mut self, class: Callable) {
        self.flow.register(
            Value::Implied(class),
            Use::Demand(OpenDemand {
                module: class.0,
                source: class.1,
                phase: DemandPhase::Expose,
                argument_count: None,
                enclosing_owner: None,
                argument_call: None,
            }),
        );
    }

    /// The subclass protocol gives each checked class to the methods of a
    /// live class that answer it: their second parameter.
    fn bind_checked_classes(&mut self, members: &Members<'_, '_>, class: Callable) {
        for name in [NameId::DunderSubclasscheck, NameId::DunderSubclasshook] {
            let name = self.names.intern(name.as_str());
            for member in self.member_origins(class, name) {
                let member = (class.0, member);
                let functions = match self.descriptors.get(&member) {
                    Some((_, held)) => held.clone(),
                    None => vec![member],
                };
                for function in functions {
                    if let Some(declaration) = members.declarations.get(&function)
                        && let Some(&subject) = declaration.positional.get(1)
                    {
                        self.flow.register(
                            Value::CheckedClass,
                            Use::Forward(Value::Source(function.0, subject)),
                        );
                    }
                }
            }
        }
    }

    /// A live class enables protocol hooks and member calls. Merely
    /// constructing an instance does not execute every named method.
    fn make_live(&mut self, members: &Members<'_, '_>, origin: Callable) {
        if !self.live.insert(origin) {
            return;
        }
        let (module, _) = origin;
        let Some(class) = self.classes.get(&origin).cloned() else {
            return;
        };
        for &definition in &class.definitions {
            if let Some(declaration) = members.declarations.get(&(module, definition)) {
                if let Some(&receiver) = declaration.positional.first() {
                    // `__new__` and the implicit class methods take the class.
                    let implicit = class
                        .defined
                        .iter()
                        .find(|(_, key)| *key == definition)
                        .is_some_and(|&(name, _)| {
                            [
                                NameId::DunderNew,
                                NameId::DunderInitSubclass,
                                NameId::DunderClassGetitem,
                            ]
                            .iter()
                            .any(|bound| self.names.get(name) == bound.as_str())
                        });
                    if !implicit {
                        self.flow
                            .produce(Value::Source(module, receiver), Origin::Instance(origin));
                    }
                    // A `classmethod` binds the class itself (or its subclass)
                    // to its first parameter.
                    let class_bound = implicit
                        || self.held.get(&(module, definition)).is_some_and(|held| {
                            held.iter().any(|descriptor| {
                                matches!(
                                    self.descriptors.get(descriptor),
                                    Some((Binding::Class, _))
                                )
                            })
                        });
                    if class_bound {
                        self.flow.publish(Value::Source(module, receiver), origin);
                    }
                }
                // A live class's instances reach its dunders through
                // protocols and its property accessors through attribute
                // access: implicit call edges with no call site.
                if class.open
                    || class.implicit.contains(&definition)
                    || self.accessors.contains(&(module, definition))
                {
                    self.scheduled.insert((
                        module,
                        DemandOwner {
                            source: definition,
                            arguments: Vec::new(),
                        },
                    ));
                }
            }
        }
        // A member descriptor may hold a function or class that the body
        // names but does not define.
        for &descriptor in class
            .members
            .iter()
            .flat_map(|member| member.origins.iter().flatten())
        {
            let Some((binding, held)) = self.descriptors.get(&(module, descriptor)).cloned() else {
                continue;
            };
            for function in held {
                if class.definitions.binary_search(&function.1).is_ok() {
                    continue;
                }
                if binding == Binding::Class
                    && let Some(declaration) = members.declarations.get(&function)
                    && let Some(&receiver) = declaration.positional.first()
                {
                    self.flow
                        .publish(Value::Source(function.0, receiver), origin);
                }
                if class.open {
                    // Unknown creation code receives the namespace.
                    self.expose_stored((module, descriptor));
                }
            }
        }
        self.bind_checked_classes(members, origin);
        for &base in &class.bases {
            self.flow.register(Value::Source(module, base), Use::Base);
        }
        for name in class.names() {
            self.implementers.entry(name).or_default().push(origin);
            for dispatch in self.dispatches.get(&name).cloned().unwrap_or_default() {
                self.dispatch(dispatch, origin);
            }
        }
    }

    fn dispatch_module(&mut self, root: Callable, dispatch: MemberDispatch) {
        let select = self.select(dispatch.name, Value::Member(dispatch));
        self.flow
            .register(Value::Source(root.0, root.1), Use::Select(select));
    }

    fn offer_module(&mut self, root: Callable, name: Symbol) {
        if self
            .module_implementers
            .entry(name)
            .or_default()
            .insert(root)
        {
            for dispatch in self.dispatches.get(&name).cloned().unwrap_or_default() {
                self.dispatch_module(root, dispatch);
            }
        }
    }

    /// The steps the runtime takes when `module`'s body completes. It calls
    /// each function from code the pass cannot follow, with known modules.
    fn complete(&mut self, members: &Members<'_, '_>, module: ModuleId, root: RuntimeRoot) {
        for step in root.completion() {
            match *step {
                CompletionStep::Load(_) => {}
                CompletionStep::Call {
                    function,
                    arguments,
                } => {
                    let name = self.names.intern(function.as_str());
                    let Some((names, _)) = members.exit_binding(module) else {
                        return;
                    };
                    let Some(binding) = self.binding(module, names, name) else {
                        continue;
                    };
                    for &source in &binding.declarations {
                        self.activate(OpenDemand {
                            module,
                            source,
                            phase: DemandPhase::Escape,
                            argument_count: None,
                            enclosing_owner: None,
                            argument_call: None,
                        });
                        let Some(declaration) = members.declarations.get(&(module, source)) else {
                            continue;
                        };
                        for (formal, argument) in declaration.positional.iter().zip(arguments) {
                            self.bind_alias(argument.name(), Value::Source(module, *formal), None);
                        }
                    }
                }
                CompletionStep::Store { name, into } => {
                    let id = self.stores.len();
                    self.stores
                        .push((self.names.intern(name.as_str()), members.root(module)));
                    let into = self.names.intern(into.name());
                    self.flow.register(Value::Registry(into), Use::Store(id));
                    self.flow.register(Value::RegistryWrite, Use::Store(id));
                }
            }
        }
    }

    /// An opaque receiver joins the same named calls as a live class.
    /// Selection by a known receiver still goes straight to select_member.
    fn escape_module(&mut self, members: &Members<'_, '_>, module: ModuleId) {
        if !self.escaped_modules.insert(module) {
            return;
        }
        self.importer_reach
            .unknown_modules
            .push(members.modules[&module].name.into());
        self.reach_importers();
        let names = self
            .published
            .get(&module)
            .into_iter()
            .flat_map(|m| m.keys())
            .chain(
                self.module_stores
                    .get(&module)
                    .into_iter()
                    .flat_map(|m| m.keys()),
            )
            .copied()
            .chain(
                members
                    .children
                    .keys()
                    .filter_map(|&(parent, name)| (parent == module).then_some(name)),
            )
            .collect::<Vec<_>>();
        let root = members.root(module);
        for name in names {
            self.offer_module(root, name);
        }
    }

    /// A computed selector can reach every field on its actual receiver.
    /// Children are values: selecting one does not observe its dictionary.
    fn open_module(&mut self, members: &Members<'_, '_>, module: ModuleId) {
        if !self.opened_modules.insert(module) {
            return;
        }
        self.importer_reach
            .read_every_name(members.modules[&module].name);
        self.reach_importers();
        for value in self
            .module_stores
            .get(&module)
            .into_iter()
            .flat_map(|m| m.values())
            .flatten()
            .copied()
            .collect::<Vec<_>>()
        {
            self.expose_stored(value);
        }
        let escape = |source| {
            Use::Demand(OpenDemand {
                module,
                source,
                phase: DemandPhase::Escape,
                argument_count: None,
                enclosing_owner: None,
                argument_call: None,
            })
        };
        if let Some((names, _)) = members.exit_binding(module) {
            let scan = members.graph[&module].initializer.scan();
            for binding in names.iter().flatten() {
                for &declaration in &binding.declarations {
                    self.flow
                        .register(Value::Source(module, declaration), escape(declaration));
                }
                for reexport in &binding.reexports {
                    let alias = scan.bindings[reexport.0].alias;
                    self.flow
                        .register(Value::Source(module, alias), escape(alias));
                }
            }
        }
        let children = members.submodules.get(&module).cloned().unwrap_or_default();
        for child in children {
            self.escape_module(members, child);
        }
    }
}

impl SourceDemands {
    /// Bind writes only after the last actual has reached its formal.
    /// A read-only use remains a borrow. An untracked escape loses the key.
    fn mapping_writes(&self) -> BTreeSet<MappingWrite> {
        let mut writes = BTreeSet::new();
        if !self.has_mapping_source {
            return writes;
        }
        let mut record =
            |writer, site, receiver, key: Option<&crate::string_set::StringSet>, exposure| {
                for (target, module, source) in self.flow.mappings(Value::Source(writer, receiver))
                {
                    writes.insert(MappingWrite {
                        target,
                        writer,
                        site,
                        key: key.cloned(),
                        acquisition: (module, source),
                        exposure,
                    });
                }
            };
        for (id, site, receiver, key) in &self.mapping_sinks {
            record(*id, *site, *receiver, key.as_ref(), None);
        }
        for demand in &self.open {
            if matches!(
                demand.phase,
                DemandPhase::Escape | DemandPhase::Expose | DemandPhase::OpaqueArgument
            ) {
                record(
                    demand.module,
                    demand.argument_call.unwrap_or(demand.source),
                    demand.source,
                    None,
                    Some(demand.phase),
                );
            }
        }
        writes
    }

    /// A field store is independent of method lookup only when no class
    /// in the receiver's ancestry can supply that member. Inspect the
    /// completed value flow so late imports and aliases count as bases.
    fn may_shadow(&self, receiver: Callable, names: Option<&[Box<str>]>) -> bool {
        let Some(names) = names else { return true };
        let mut pending = vec![receiver];
        let mut seen = HashSet::new();
        while let Some(owner) = pending.pop() {
            if !seen.insert(owner) {
                continue;
            }
            let Some(class) = self.classes.get(&owner) else {
                return true;
            };
            if class.open
                || names.iter().any(|name| {
                    self.names.find(name).is_some_and(|key| {
                        class.member(key).is_some() || class.defined(key).next().is_some()
                    })
                })
            {
                return true;
            }
            for &base in &class.bases {
                let slot = Value::Source(owner.0, base);
                if self.flow.mappings(slot).next().is_some() {
                    return true;
                }
                let before = pending.len();
                pending.extend(self.flow.origins(slot).copied());
                if pending.len() == before {
                    return true;
                }
            }
        }
        false
    }

    /// The operands whose value reaches a reached member write's receiver:
    /// the receivers, closed backward over bound formals' actuals.
    fn member_writers(
        &self,
        receivers: &mut BTreeMap<ModuleId, ReceiverFacts>,
    ) -> BTreeMap<Operand, BTreeSet<Option<Box<str>>>> {
        let mut expose = |(module, source): Callable| {
            receivers
                .entry(module)
                .or_default()
                .exposed_classes
                .insert(source);
        };
        for &origin in self.unfollowed.keys() {
            expose(origin);
        }
        let mut hooks: BTreeSet<Callable> = BTreeSet::new();
        let mut written = indexmap::IndexSet::new();
        for &((id, key), ref names) in &self.writes {
            match names {
                Some(keys) => written.extend(
                    keys.iter()
                        .map(|key_name| ((id, key), Some(key_name.as_ref()))),
                ),
                None => {
                    written.insert(((id, key), None));
                }
            }
            for receiver in self.flow.instances(Value::Source(id, key)) {
                if self.may_shadow(receiver, names.as_deref()) {
                    expose(receiver);
                }
            }
            if names.as_ref().is_none_or(|names| {
                names
                    .iter()
                    .any(|name| crate::closed_world::transfer::is_creation_hook(name))
            }) {
                hooks.extend(
                    self.flow
                        .origins(Value::Source(id, key))
                        .filter(|origin| self.classes.contains_key(*origin)),
                );
            }
        }
        for &(id, key) in &self.dictionaries {
            for receiver in self.flow.instances(Value::Source(id, key)) {
                expose(receiver);
            }
        }
        for (module, source) in hooks {
            receivers
                .entry(module)
                .or_default()
                .replaced_hooks
                .insert(source);
        }
        // Multiple possible callees may write the same argument. Expand
        // its sources once, even for cycles through keyword-only formals.
        let mut answer: BTreeMap<_, BTreeSet<Option<Box<str>>>> = self
            .unbound_operands
            .iter()
            .map(|&operand| (operand, BTreeSet::from([None])))
            .collect();
        let mut expanded = HashSet::new();
        let mut next = 0;
        while let Some(&(value, key)) = written.get_index(next) {
            next += 1;
            let Some(actuals) = self.actuals.get(&value) else {
                continue;
            };
            for (site, index) in actuals.iter().flat_map(|&(plan, index)| {
                self.bindings[plan.index()]
                    .sites
                    .iter()
                    .map(move |&site| (site, index))
            }) {
                if !expanded.insert((site, index, key)) {
                    continue;
                }
                let row = self.sites.get(site);
                for variant in &row.variants {
                    let (_, sources, _) = &variant.call.arguments[index];
                    written.extend(sources.iter().map(|&source| ((row.module, source), key)));
                }
                if let Some(Selector::Position(position)) = &row.call().arguments[index].0 {
                    answer
                        .entry((row.module, row.owner, *position as u32))
                        .or_default()
                        .insert(key.map(Into::into));
                }
            }
        }
        answer
    }
}

/// Local queries reached under one source and binding premise. The
/// projection's opaque set is a dependency only for guarded operands.
/// Code rebinding separately binds its full set in UnitPolicyInputs.
struct CachedDemandRows {
    source: Weak<ProgramSource>,
    context: Option<Box<str>>,
    is_package: bool,
    inputs: UnitPolicyInputs,
    callback: CallbackWritable,
    opaque: Option<Vec<SourceKey>>,
    rows: BTreeMap<DemandOwner, DemandTransfer>,
    // Contexts have independent identities and policy reads. Only immutable
    // outputs with equal contents share storage within this policy view.
    demands: Interner<Arc<[SourceDemand]>>,
    imports: Interner<Arc<ImportEffect>>,
    calls: Interner<Arc<SourceCall>>,
    members: Interner<Arc<MemberCall>>,
}

#[derive(Clone)]
struct DemandTransfer {
    scan: Arc<DemandInput>,
    reads: PolicyReads,
}

fn share<T: ?Sized + Eq + std::hash::Hash>(pool: &mut Interner<Arc<T>>, value: &mut Arc<T>) {
    let id = pool.intern(Arc::clone(value));
    *value = Arc::clone(pool.get(id));
}

impl CachedDemandRows {
    fn same_source(&self, module: &ProgramModule<'_, '_>) -> bool {
        std::ptr::eq(self.source.as_ptr(), Arc::as_ptr(module.source))
            && self.context.as_deref() == module.context.module_name
            && self.is_package == module.context.is_package
    }

    fn matches(&self, module: &ProgramModule<'_, '_>, inputs: &UnitPolicyInputs) -> bool {
        self.same_source(module) && &self.inputs == inputs
    }

    /// A row observed under another premise holds when every premise bit
    /// its evaluation read agrees, as for a module's local transfers.
    fn lookup(
        &self,
        module: &ProgramModule<'_, '_>,
        owner: &DemandOwner,
    ) -> Option<DemandTransfer> {
        let row = self.rows.get(owner)?;
        (self.same_source(module)
            && self.inputs.holds_under(module.policy, &row.reads)
            && (!row.scan.read_opaque
                || self.opaque.as_deref() == module.opaque_activation_sources)
            && (&self.callback == module.policy.callback
                || row.reads.holds_under(module.policy.callback)))
        .then(|| row.clone())
    }
}

/// Transfers reached during one discovery, including narrower premises
/// before all writers were resolved. No provider, edge or root is retained.
#[derive(Default)]
pub(super) struct DemandTransfers {
    sources: HashMap<ModuleId, Arc<Vec<CachedDemandRows>>>,
    #[cfg(test)]
    pub(super) evaluations: usize,
}

impl DemandTransfers {
    /// Keep prior groups for modules validated without scanning. A solve
    /// that actually read a module supersedes that group at publication.
    pub(super) fn inherit(&mut self, id: ModuleId, prior: &Self, source: &Arc<ProgramSource>) {
        if let Some(rows) = prior.sources.get(&id)
            && rows
                .first()
                .is_some_and(|view| std::ptr::eq(view.source.as_ptr(), Arc::as_ptr(source)))
        {
            self.sources.entry(id).or_insert_with(|| Arc::clone(rows));
        }
    }

    pub(super) fn publish(&mut self, reached: Self) {
        self.sources.extend(reached.sources);
    }

    fn input(
        &mut self,
        id: ModuleId,
        module: &ProgramModule<'_, '_>,
        owner: &DemandOwner,
        evaluation: &mut OwnerEvaluationCache,
        prior: Option<&DemandTransfers>,
    ) -> Result<Arc<DemandInput>, OwnerQueryError> {
        let inputs = UnitPolicyInputs::from(module.policy);
        let views = Arc::get_mut(self.sources.entry(id).or_default())
            .expect("only published transfers are shared");
        let lookup = |view: &CachedDemandRows| view.lookup(module, owner);
        if let Some(row) = views.iter().rev().find_map(lookup) {
            return Ok(row.scan);
        }
        let inherited = prior
            .and_then(|p| p.sources.get(&id))
            .and_then(|previous| previous.iter().find_map(lookup));
        let mut row = if let Some(row) = inherited {
            row
        } else {
            let query = OwnerQuery {
                owner: owner.source,
                arguments: &owner.arguments,
                opaque_activation_sources: module.opaque_activation_sources,
            };
            #[cfg(test)]
            {
                self.evaluations += 1;
            }
            let nested = evaluation.initializer_us + evaluation.profile_us;
            let start = std::time::Instant::now();
            let (mut scans, reads) = module.scan_owners_observed(Some(id), &[query], evaluation)?;
            evaluation.owner_us += (start.elapsed().as_micros() as u64)
                .saturating_sub(evaluation.initializer_us + evaluation.profile_us - nested);
            evaluation.owner_evaluations += 1;
            if !owner.arguments.is_empty() {
                evaluation.contextual_evaluations += 1;
            }
            DemandTransfer {
                scan: Arc::new(DemandInput::project(
                    &scans.pop().expect("one scheduled body"),
                )),
                reads,
            }
        };
        let same_view = |view: &CachedDemandRows| {
            view.matches(module, &inputs)
                && &view.callback == module.policy.callback
                && view.opaque.as_deref() == module.opaque_activation_sources
        };
        let index = views.iter().position(same_view).unwrap_or_else(|| {
            if prior.is_none() {
                // Standalone catalogs have no intermediate provider views.
                views.clear();
            }
            views.push(CachedDemandRows {
                source: Arc::downgrade(module.source),
                context: module.context.module_name.map(Into::into),
                is_package: module.context.is_package,
                inputs,
                callback: module.policy.callback.clone(),
                opaque: module.opaque_activation_sources.map(<[SourceKey]>::to_vec),
                rows: BTreeMap::new(),
                demands: Interner::default(),
                imports: Interner::default(),
                calls: Interner::default(),
                members: Interner::default(),
            });
            views.len() - 1
        });
        let view = &mut views[index];
        if !owner.arguments.is_empty()
            && let Some(scan) = Arc::get_mut(&mut row.scan)
        {
            // The first contextual row of this owner supplies a body
            // candidate. Never infer equality from a definition or a
            // spelling. Drop the fresh body only after full comparison.
            use std::ops::Bound::{Excluded, Unbounded};
            let ordinary = DemandOwner {
                source: owner.source,
                arguments: Vec::new(),
            };
            if let Some((key, prior)) = view.rows.range((Excluded(ordinary), Unbounded)).next()
                && key.source == owner.source
                && scan.body == prior.scan.body
            {
                scan.body = Arc::clone(&prior.scan.body);
            }
            share(&mut view.demands, &mut scan.demands);
            for import in &mut scan.call_imports {
                share(&mut view.imports, import);
            }
            for call in &mut scan.calls {
                share(&mut view.calls, call);
            }
            for member in &mut scan.member_calls {
                share(&mut view.members, member);
            }
        }
        let scan = Arc::clone(&row.scan);
        view.rows.insert(owner.clone(), row);
        Ok(scan)
    }
}

impl ProgramScanCache {
    /// Solve reached source calls without serializing local transfers. The
    /// caller owns actual source resolution and open runtime obligations.
    pub fn discover_demands(
        &mut self,
        modules: &[ProgramModule<'_, '_>],
        roots: &[ModuleId],
    ) -> Result<DemandDiscovery, DemandError> {
        let catalog = super::ProgramCatalog::new(modules).map_err(DemandError::Catalog)?;
        self.discover_catalog_demands(&catalog, roots)
    }

    pub fn discover_catalog_demands(
        &mut self,
        catalog: &super::ProgramCatalog<'_, '_, '_>,
        roots: &[ModuleId],
    ) -> Result<DemandDiscovery, DemandError> {
        let mut open = None;
        self.settle_open(
            &mut open,
            catalog,
            roots,
            &mut OwnerEvaluationCache::default(),
            None,
        )?;
        Ok(open
            .take()
            .expect("a settled solve stays open")
            .into_discovery())
    }

    /// Continue the open solve when this catalog changed no fact it
    /// consumed. Otherwise discard it and solve from the roots. Either way
    /// the slot holds the fixpoint for `catalog` on success and is empty on
    /// error.
    pub(super) fn settle_open<'open>(
        &mut self,
        slot: &'open mut Option<OpenSolve>,
        catalog: &super::ProgramCatalog<'_, '_, '_>,
        roots: &[ModuleId],
        evaluation: &mut OwnerEvaluationCache,
        prior: Option<&DemandTransfers>,
    ) -> Result<&'open OpenSolve, DemandError> {
        let carried = match slot.take() {
            Some(open) => {
                // Exclusive: evaluations the check triggers keep their own clocks.
                let nested = self.evaluation_us(evaluation);
                let start = std::time::Instant::now();
                let carried = self.carry(open, catalog, roots, evaluation, prior);
                let nested = self.evaluation_us(evaluation) - nested;
                evaluation.carry_us += (start.elapsed().as_micros() as u64).saturating_sub(nested);
                carried
            }
            None => None,
        };
        let mut open = match carried {
            Some(open) => open,
            None => {
                self.settled.solves += 1;
                OpenSolve::new(catalog, roots).map_err(DemandError::Catalog)?
            }
        };
        self.solve_open(&mut open, catalog, evaluation, prior)?;
        Ok(slot.insert(open))
    }

    /// The clocks of evaluations a phase can trigger; a phase clock excludes them.
    fn evaluation_us(&self, evaluation: &OwnerEvaluationCache) -> u64 {
        evaluation.owner_us + evaluation.initializer_us + evaluation.profile_us + self.local_us
    }

    /// The open solve is a prefix of the fixpoint under `catalog` when the
    /// roots only grew, no answered catalog read changed, and every
    /// transfer it consumed evaluates to an equal value under the new
    /// policy. Each retractable premise reaches the solve only through those
    /// transfers and reads. Returns the solve ready to resume.
    fn carry(
        &mut self,
        mut open: OpenSolve,
        catalog: &super::ProgramCatalog<'_, '_, '_>,
        roots: &[ModuleId],
        evaluation: &mut OwnerEvaluationCache,
        prior: Option<&DemandTransfers>,
    ) -> Option<OpenSolve> {
        if open.require_provider_read != catalog.require_provider_read
            || !open.roots.iter().all(|root| roots.contains(root))
        {
            return None;
        }
        let refined = catalog.refines_reads(&open.reads)?;
        for (&id, consumed) in &open.locals {
            let module = catalog.modules.get(&id)?;
            if !std::ptr::eq(consumed.source.as_ptr(), Arc::as_ptr(module.source))
                || *consumed.name != *module.name
                || consumed.context.as_deref() != module.context.module_name
                || consumed.package != module.context.is_package
                || self.evaluate(module) != consumed.scans
            {
                return None;
            }
        }
        for (id, owner, scan) in &open.owners {
            let module = catalog.modules[id];
            if self
                .demands
                .input(*id, module, owner, evaluation, prior)
                .ok()?
                != *scan
            {
                return None;
            }
        }
        let modules = &catalog.modules;
        let mut program = if refined {
            open.reads.clear();
            let mut program = ReachedProgram::reopen(
                catalog,
                std::mem::take(&mut open.reached),
                Some(&mut open.reads),
            );
            program.readmit_local(modules, &mut |module| self.evaluate(module));
            for (id, owner, scan) in &open.owners {
                let unit = program.admit(*id, Arc::clone(scan), modules, &mut |module| {
                    self.evaluate(module)
                });
                program
                    .discovered
                    .get_mut(id)
                    .expect("reached provider")
                    .demanded
                    .insert(owner.clone(), unit.settle());
            }
            program
        } else {
            ReachedProgram::reopen(
                catalog,
                std::mem::take(&mut open.reached),
                Some(&mut open.reads),
            )
        };
        program.add_roots(modules, roots).ok()?;
        open.reached = program.close();
        open.roots = roots.to_vec();
        Some(open)
    }

    fn solve_open(
        &mut self,
        open: &mut OpenSolve,
        catalog: &super::ProgramCatalog<'_, '_, '_>,
        evaluation: &mut OwnerEvaluationCache,
        prior: Option<&DemandTransfers>,
    ) -> Result<(), DemandError> {
        let modules = &catalog.modules;
        let OpenSolve {
            reached,
            reads,
            demands,
            frontier,
            owners,
            locals,
            reported,
            ..
        } = open;
        let mut program = ReachedProgram::reopen(catalog, std::mem::take(reached), Some(reads));
        loop {
            program.initialize(modules, &mut |module| self.evaluate(module));
            let start = std::time::Instant::now();
            demands.collect(
                &program.discovered,
                modules,
                &program.publications,
                frontier,
            );
            evaluation.propagation_us += start.elapsed().as_micros() as u64;
            evaluation.demand_rounds += 1;
            for &(index, variant, row) in &demands.imports {
                let site = demands.sites.get(index);
                let importer = site.module;
                let transfer = &site.variant(variant).imports[row];
                program.admit_indirect(importer, &transfer.modules);
            }
            let completions = std::mem::take(&mut demands.completions);
            for &(id, root) in &completions {
                program.admit_completion(id, root);
            }
            for (id, owner) in std::mem::take(&mut demands.scheduled) {
                if program.discovered[&id].demanded.contains_key(&owner) {
                    continue;
                }
                let module = modules[&id];
                let scan = self
                    .demands
                    .input(id, module, &owner, evaluation, prior)
                    .map_err(|err| DemandError::Body(id, err))?;
                frontier.units.entry(id).or_default().push((
                    Arc::clone(&scan),
                    if owner.arguments.is_empty() {
                        Activation::Ordinary
                    } else {
                        Activation::Contextual
                    },
                ));
                owners.push((id, owner.clone(), Arc::clone(&scan)));
                let unit = program.admit(id, scan, modules, &mut |module| self.evaluate(module));
                program
                    .discovered
                    .get_mut(&id)
                    .expect("reached provider")
                    .demanded
                    .insert(owner, unit.settle());
            }
            if frontier.units.is_empty() && demands.imports.is_empty() && completions.is_empty() {
                break;
            }
        }
        // The consumed local transfers: every reached module was evaluated
        // under this catalog, so each lookup returns the cached scans.
        *locals = program
            .discovered
            .keys()
            .map(|&id| {
                let module = modules[&id];
                let consumed = ConsumedLocal {
                    source: Arc::downgrade(module.source),
                    name: module.name.into(),
                    context: module.context.module_name.map(Into::into),
                    package: module.context.is_package,
                    scans: self.evaluate(module),
                };
                (id, consumed)
            })
            .collect();
        let units = program
            .discovered
            .values()
            .map(|module| module.local_units().count() + module.demanded.len())
            .sum::<usize>();
        evaluation.distinct_units += units.saturating_sub(reported.units);
        evaluation.unit_visits += demands.unit_visits.saturating_sub(reported.visits);
        evaluation.build_join += demands.names.joined().saturating_sub(reported.joins);
        *reported = Reported {
            units,
            visits: demands.unit_visits,
            joins: demands.names.joined(),
        };
        evaluation.tree_intern = program
            .discovered
            .keys()
            .filter_map(|id| modules.get(id))
            .map(|module| module.source.table().names.interned())
            .sum();
        *reached = program.close();
        self.demands.sources.retain(|id, views| {
            let Some(module) = modules.get(id) else {
                return false;
            };
            let views = Arc::get_mut(views).expect("only published transfers are shared");
            views.retain(|view| std::ptr::eq(view.source.as_ptr(), Arc::as_ptr(module.source)));
            !views.is_empty()
        });
        // Absence in a narrow catalog says nothing about a local transfer.
        // The admitted generation owns its lifetime, even across operations.
        self.modules.retain(|_, views| {
            views.retain(|row| row.observation.source.strong_count() != 0);
            !views.is_empty()
        });
        Ok(())
    }
}

/// One local transfer the open solve consumed, with the generation and
/// name that produced it.
struct ConsumedLocal {
    source: Weak<ProgramSource>,
    name: Box<str>,
    context: Option<Box<str>>,
    package: bool,
    scans: LocalScans,
}

/// The operation counters already reported for an open solve.
#[derive(Default)]
struct Reported {
    units: usize,
    visits: usize,
    joins: u64,
}

/// One demand fixpoint, open across the waves of a provider sequence.
/// Owner: `ProviderSequence`. It ends at the sequence's `finish`, or when a
/// wave changes a fact it consumed (`ProgramScanCache::carry`). Each wave
/// only adds roots, answers, modules and demanded owners to it.
pub(super) struct OpenSolve {
    roots: Vec<ModuleId>,
    require_provider_read: bool,
    reached: ReachedState,
    reads: CatalogReads,
    demands: SourceDemands,
    frontier: Frontier,
    locals: BTreeMap<ModuleId, ConsumedLocal>,
    owners: Vec<(ModuleId, DemandOwner, Arc<DemandInput>)>,
    reported: Reported,
}

impl OpenSolve {
    fn new(
        catalog: &super::ProgramCatalog<'_, '_, '_>,
        roots: &[ModuleId],
    ) -> Result<Self, ProgramInputError> {
        let mut reads = CatalogReads::new();
        let reached = ReachedProgram::new(catalog, roots, Some(&mut reads))?.close();
        Ok(Self {
            roots: roots.to_vec(),
            require_provider_read: catalog.require_provider_read,
            reached,
            reads,
            demands: SourceDemands::default(),
            frontier: Frontier::default(),
            locals: BTreeMap::new(),
            owners: Vec::new(),
            reported: Reported::default(),
        })
    }

    pub(super) fn modules(&self) -> &BTreeMap<ModuleId, ModuleDiscovery> {
        &self.reached.discovered
    }

    pub(super) fn reads(&self) -> &CatalogReads {
        &self.reads
    }

    /// The must-facts read the whole fixpoint. Derive them from the current
    /// one and keep it open for the next wave.
    pub(super) fn discovery(&self) -> DemandDiscovery {
        self.demands.discovery(self.reached.discovered.clone())
    }

    fn into_discovery(self) -> DemandDiscovery {
        self.demands.discovery(self.reached.discovered)
    }
}

impl SourceDemands {
    fn discovery(&self, modules: BTreeMap<ModuleId, ModuleDiscovery>) -> DemandDiscovery {
        let mut receivers = self.receiver_facts();
        let member_write_operands = self.member_writers(&mut receivers);
        DemandDiscovery {
            mapping_writes: self.mapping_writes(),
            runtime_calls: self.runtime_calls.clone(),
            modules,
            read_callables: self.read.clone(),
            receivers,
            open_demands: self.open.clone(),
            observed_mappings: self
                .unary_invocations
                .iter()
                .filter_map(|(&site, &effect)| {
                    (effect == crate::closed_world::scan::MappingOperand::Observed).then_some(site)
                })
                .collect(),
            member_write_operands,
        }
    }
}
