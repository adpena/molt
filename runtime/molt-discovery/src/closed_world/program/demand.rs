//! Source-call demand at the operation boundary. Retain unresolved effects
//! alongside every may-origin: periodic re-evaluation of C3 publications
//! must never turn a normal-exit candidate into proof of an actual import.

use crate::SourceKind;
use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};
use std::sync::{Arc, Weak};

use super::ProgramSource;
use super::demand_flow::{Callable, CallableFlow, Origin, Use, Value};
use super::publication::InitializerPublication;
use super::{
    CatalogModules, CatalogReads, ModuleDiscovery, ModuleId, OwnerEvaluationCache, OwnerQuery,
    OwnerQueryError, ProgramInputError, ProgramModule, ProgramScanCache, ReachedProgram,
};
use crate::SourceKey;
use crate::catalog_generated::{DemandPhase, ElementProtocol, IMPORT_CALLABLE_IDENTITIES};
use crate::closed_world::partitions::{ParameterClass, UNMATCHED_ARGUMENT};
use crate::closed_world::premise::{CallbackWritable, PolicyReads};
use crate::closed_world::scan::{Declaration, FunctionKind, ImportedMember, UnitScan};
use crate::closed_world::transfer::{Selector, SourceCall, SourceClass, UnitPolicyInputs};
use crate::symbol::{Symbol, Symbols, sym};
use crate::tree::Tree;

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
    fn instance_callee(self, site: usize) -> Value {
        match self {
            MemberKind::Function => Value::Bound(site),
            _ => Value::Callee(site),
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
    members: Vec<Member>,
    definitions: Vec<SourceKey>,
    implicit: HashSet<SourceKey>,
    /// The body's own `def` and `class` statements by the name they bind,
    /// in name order.
    defined: Vec<(Symbol, SourceKey)>,
    open: bool,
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

/// Which row of a scan a call site is.
#[derive(Clone, Copy, Debug)]
enum SiteRow {
    /// `UnitScan::calls`: a call of known source callees.
    Call(usize),
    /// `UnitScan::member_calls`: a call dispatched by member name.
    Member(usize),
}

struct Site {
    module: ModuleId,
    scan: Arc<UnitScan>,
    row: SiteRow,
}

impl Site {
    fn call(&self) -> &SourceCall {
        match self.row {
            SiteRow::Call(index) => &self.scan.calls[index],
            SiteRow::Member(index) => &self.scan.member_calls[index].call,
        }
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
    /// The positional operands `(caller, call, position)` that reach the
    /// receiver of a reached member write (`setattr`, `delattr`, an
    /// attribute store or delete) through bound formals. A module passed
    /// there does not stay borrowed.
    pub member_write_operands: BTreeSet<(ModuleId, SourceKey, u32)>,
    pub receivers: BTreeMap<ModuleId, ReceiverFacts>,
    pub mapping_writes: BTreeSet<MappingWrite>,
    pub runtime_calls: HashSet<molt_codegen_abi::RuntimeCallable>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum DemandError {
    Catalog(ProgramInputError),
    Body(ModuleId, OwnerQueryError),
}

fn parameters(declaration: &Declaration) -> Vec<SourceKey> {
    let mut slots = declaration.positional.clone();
    for (_, parameter) in &declaration.keywords {
        if !slots.contains(parameter) {
            slots.push(*parameter);
        }
    }
    slots
}

/// Bind explicit, direct operands with the declaration's own positional and
/// keyword tables. A packed, missing, multiply-bound or unknown actual has
/// no finite-string specialization. Generic activation remains available.
fn direct_operands(
    call: &SourceCall,
    declaration: &Declaration,
    binding: Binding,
) -> Option<Vec<(usize, usize)>> {
    if call.arguments.is_empty() {
        return None;
    }
    let slots = parameters(declaration);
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
    for (index, (selector, _, _)) in call.arguments.iter().enumerate() {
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
        arguments.push((slot, index));
    }
    if declaration
        .required
        .iter()
        .any(|formal| !assigned.contains(formal))
    {
        return None;
    }
    arguments.sort_unstable();
    Some(arguments)
}

/// A positional operand: the calling module, the call and the position.
type Operand = (ModuleId, SourceKey, u32);

/// Contextual activations consume the literal domain. Only ordinary
/// activations may widen it or establish a new parameter partition.
type Batches = BTreeMap<ModuleId, Vec<(Arc<UnitScan>, Activation)>>;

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

#[derive(Default)]
struct SourceDemands {
    unit_visits: usize,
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
    names: Symbols,
    /// Join module slots to program identities once as each immutable
    /// initializer enters this solve. Demand grows only by adding modules.
    published: HashMap<ModuleId, HashMap<Symbol, usize>>,
    sites: Vec<Site>,
    /// A reached call and the conditional import transfer selected by its callee.
    imports: Vec<(usize, usize)>,
    runtime_calls: HashSet<molt_codegen_abi::RuntimeCallable>,
    /// Pending import bindings drain when the provider is first reached.
    unbound: HashMap<Symbol, Vec<(Value, Option<Symbol>)>>,
    /// A newly reached import sink wakes only sites that call it.
    callers: HashMap<Callable, BTreeSet<(usize, Binding)>>,
    refinements: Vec<(Callable, usize, Binding)>,
    /// A contextual argument outside the finite literal domain can become
    /// admissible when an ordinary call supplies another literal.
    awaiting_literal: BTreeSet<(Callable, usize, Binding)>,
    observed: HashSet<(ModuleId, *const UnitScan)>,
    read: BTreeSet<(ModuleId, SourceKey)>,
    open: BTreeSet<OpenDemand>,
    entered: BTreeSet<(ModuleId, SourceKey)>,
    waiting: HashMap<(ModuleId, SourceKey), BTreeSet<OpenDemand>>,
    partitions: HashMap<(ModuleId, SourceKey), Vec<ParameterClass>>,
    scheduled: BTreeSet<(ModuleId, DemandOwner)>,
    literal_inputs: BTreeSet<Box<str>>,
    sinks: BTreeSet<(ModuleId, SourceKey)>,
    /// Each bound formal and the values its actuals read.
    actuals: HashMap<(ModuleId, SourceKey), HashSet<(ModuleId, SourceKey)>>,
    /// Each positional operand and the formal it binds; `None` when the
    /// call's operands do not bind directly.
    operands: BTreeSet<(Operand, Option<(ModuleId, SourceKey)>)>,
    /// Member selections: the name and the value that receives the member.
    selects: Vec<(Symbol, Value)>,
    select_ids: HashMap<(Symbol, Value), usize>,
    classes: HashMap<Callable, Arc<ClassFacts>>,
    /// Each `classmethod` or `staticmethod` descriptor: what it binds and
    /// the functions it holds.
    descriptors: HashMap<Callable, (Binding, Vec<Callable>)>,
    /// The descriptors that hold each function.
    held: HashMap<Callable, Vec<Callable>>,
    /// Functions a `property` holds. An attribute load or store on an
    /// instance calls them with no call site, as a protocol calls a dunder.
    accessors: HashSet<Callable>,
    /// The calls dispatched by each member name (`UnitScan::member_calls`).
    member_sites: HashMap<Symbol, Vec<usize>>,
    /// The live classes that define each member name. A class going live
    /// dispatches every pending call on its members: the fixed point.
    implementers: HashMap<Symbol, Vec<Callable>>,
    /// Classes available for dispatch at reached member calls.
    live: HashSet<Callable>,
    escaped_modules: HashSet<ModuleId>,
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

impl SourceDemands {
    fn observe(&mut self, module: ModuleId, scan: &Arc<UnitScan>) {
        self.unit_visits += 1;
        if !self.observed.insert((module, Arc::as_ptr(scan))) {
            return;
        }
        if let Some(function) = &scan.function {
            self.enter(module, function.owner);
            let result = Value::Returned((module, function.owner));
            for &source in &function.returned {
                self.flow
                    .register(Value::Source(module, source), Use::Forward(result));
            }
        }
        for &(site, entry) in &scan.runtime_values {
            self.flow
                .produce(Value::Source(module, site), Origin::Runtime(entry));
        }
        for &(source, identities) in &scan.callables {
            for &identity in IMPORT_CALLABLE_IDENTITIES {
                if identities.intersects(identity.mask()) {
                    self.flow
                        .produce(Value::Source(module, source), Origin::Import(identity));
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
        for element in &scan.elements {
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
                self.classes.insert(origin, facts);
            }
            self.flow
                .publish(Value::Source(module, class.source), origin);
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
        for (index, call) in scan.calls.iter().enumerate() {
            if scan.reached_call_sites.binary_search(&call.owner).is_err() {
                continue;
            }
            let site = self.sites.len();
            self.sites.push(Site {
                module,
                scan: Arc::clone(scan),
                row: SiteRow::Call(index),
            });
            let selected = Value::Callee(site);
            self.flow.register(selected, Use::Invoke(site));
            for callee in &call.callees {
                self.flow
                    .register(Value::Source(module, *callee), Use::Forward(selected));
            }
        }
        for (index, row) in scan.member_calls.iter().enumerate() {
            if scan
                .reached_call_sites
                .binary_search(&row.call.owner)
                .is_err()
            {
                continue;
            }
            let site = self.sites.len();
            self.sites.push(Site {
                module,
                scan: Arc::clone(scan),
                row: SiteRow::Member(index),
            });
            self.flow.register(Value::Callee(site), Use::Invoke(site));
            self.flow
                .register(Value::Bound(site), Use::InvokeBound(site));
            let name = self.names.intern(&row.member);
            self.member_sites.entry(name).or_default().push(site);
            let classes = self.implementers.get(&name).cloned().unwrap_or_default();
            for class in classes {
                self.dispatch(site, class, name);
            }
        }
        for request in &scan.demands {
            let demand = OpenDemand {
                module,
                source: request.source,
                phase: request.phase,
                argument_count: request.argument_count,
                enclosing_owner: request.owner,
                argument_call: request.argument_call,
            };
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
            members,
            definitions: class.definitions.clone(),
            implicit: class
                .defined
                .iter()
                .filter_map(|(name, key)| crate::namespace_summary::is_dunder(name).then_some(*key))
                .collect(),
            defined,
            open: class.open,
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
    fn dispatch(&mut self, site: usize, class: Callable, name: Symbol) {
        let (module, _) = class;
        for origin in self.member_origins(class, name) {
            let callee = self.origin_kind(module, origin).instance_callee(site);
            self.flow
                .register(Value::Source(module, origin), Use::Forward(callee));
        }
    }

    /// The call at `site` enters `function` with `binding`.
    fn invoke(
        &mut self,
        site: usize,
        function: Callable,
        binding: Binding,
        declarations: &HashMap<Callable, Declaration>,
    ) {
        let Some(declaration) = declarations.get(&function) else {
            return;
        };
        if !self
            .callers
            .entry(function)
            .or_default()
            .insert((site, binding))
        {
            return;
        }
        if self.sinks.contains(&function) {
            self.refinements.push((function, site, binding));
        }
        let caller = self.sites[site].module;
        let scan = Arc::clone(&self.sites[site].scan);
        let row = Site {
            module: caller,
            scan,
            row: self.sites[site].row,
        };
        self.call(caller, function.0, declaration, row.call(), binding);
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
        if demand.argument_call.is_none() {
            self.flow.register(
                Value::Source(demand.module, demand.source),
                Use::Demand(demand),
            );
        }
    }

    fn call(
        &mut self,
        caller: ModuleId,
        module: ModuleId,
        declaration: &Declaration,
        site: &SourceCall,
        binding: Binding,
    ) {
        if declaration.kind != FunctionKind::Sync {
            return;
        }
        self.scheduled.insert((
            module,
            DemandOwner {
                source: declaration.owner,
                arguments: Vec::new(),
            },
        ));
        self.flow.register(
            Value::Returned((module, declaration.owner)),
            Use::Forward(Value::Source(caller, site.owner)),
        );
        let Some(operands) = direct_operands(site, declaration, binding) else {
            // An unbound operand may reach any formal.
            self.operands.extend(
                (0..site.arguments.len())
                    .map(|position| ((caller, site.owner, position as u32), None)),
            );
            return;
        };
        let formals = parameters(declaration);
        for &(slot, index) in &operands {
            let formal = Value::Source(module, formals[slot]);
            if let Some(Selector::Position(position)) = site.arguments[index].0 {
                self.operands.insert((
                    (caller, site.owner, position as u32),
                    Some((module, formals[slot])),
                ));
            }
            let actuals = self.actuals.entry((module, formals[slot])).or_default();
            for source in &site.arguments[index].1 {
                actuals.insert((caller, *source));
                self.flow
                    .register(Value::Source(caller, *source), Use::Forward(formal));
            }
        }
    }

    fn wake_callers(&mut self, target: Callable) {
        if let Some(callers) = self.callers.get(&target) {
            self.refinements.extend(
                callers
                    .iter()
                    .map(|&(site, binding)| (target, site, binding)),
            );
        }
    }

    fn mark_sink(&mut self, target: Callable) {
        if self.sinks.insert(target) {
            self.wake_callers(target);
        }
    }

    /// The operand edges are already bound. Propagate only the import
    /// requirement and finite arguments along this incoming edge.
    fn refine(
        &mut self,
        target: Callable,
        index: usize,
        binding: Binding,
        declaration: &Declaration,
    ) {
        if declaration.kind != FunctionKind::Sync {
            return;
        }
        let row = &self.sites[index];
        let caller = row.module;
        let row = Site {
            module: caller,
            scan: Arc::clone(&row.scan),
            row: row.row,
        };
        let site = row.call();
        let Some(operands) = direct_operands(site, declaration, binding) else {
            return;
        };
        let module = target.0;
        if let Some(frame) = site.frame
            && operands.iter().any(|(_, index)| {
                site.argument_strings
                    .get(*index)
                    .is_none_or(Option::is_none)
            })
        {
            self.mark_sink((caller, frame));
        }
        let classes = self.partitions.get(&(module, declaration.owner));
        let arguments: Vec<_> = operands
            .into_iter()
            .filter_map(|(formal, actual)| {
                let value = site.argument_strings.get(actual)?.as_ref()?;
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
                        source: declaration.owner,
                        arguments,
                    },
                ));
            } else {
                self.awaiting_literal.insert((target, index, binding));
                // A contextual string constructed by arbitrary recursion can
                // grow without bound. Keep the precise open call for the
                // general solver instead of scheduling an unbounded sequence.
                self.open.insert(OpenDemand {
                    module: caller,
                    source: site.owner,
                    phase: DemandPhase::Call,
                    argument_count: None,
                    enclosing_owner: site.frame,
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
        for (&id, module) in graph {
            if self
                .observed
                .contains(&(id, Arc::as_ptr(&module.initializer.scan)))
            {
                continue;
            }
            let batch = frontier.units.entry(id).or_default();
            batch.push((Arc::clone(&module.initializer.scan), Activation::Ordinary));
            batch.extend(
                module
                    .owners
                    .values()
                    .map(|unit| (Arc::clone(&unit.scan), Activation::Ordinary)),
            );
            batch.extend(
                module
                    .contextual_calls
                    .values()
                    .map(|call| (Arc::clone(&call.unit.scan), Activation::Contextual)),
            );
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
            }
        }
        let members = Members {
            modules: inputs,
            publications,
            graph,
            by_name,
            children,
            submodules,
            declarations,
        };
        for (&id, batch) in &fresh {
            let (_, root) = members.root(id);
            self.flow.publish(Value::Source(id, root), (id, root));
            for (scan, _) in batch {
                self.observe(id, scan);
            }
        }
        self.bind_aliases(&members, &fresh);
        let mut effects = Vec::new();
        loop {
            self.flow.drain(&mut effects);
            if effects.is_empty() {
                break;
            }
            for (origin, usage) in effects.drain(..) {
                if let Use::BuiltinsEnvironment(module, source) = usage {
                    // Modules, functions, bound methods and frames carry a
                    // builtins environment. A class or instance has none: an
                    // explicit `__builtins__` member is an ordinary selection.
                    let environment = match origin {
                        Origin::Instance(_) | Origin::Mapping(..) | Origin::Runtime(_) => false,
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
                        if matches!(usage, Use::Invoke(_) | Use::InvokeBound(_))
                            || matches!(usage, Use::Demand(d) if matches!(d.phase, DemandPhase::Call | DemandPhase::Escape | DemandPhase::Expose | DemandPhase::OpaqueArgument))
                        {
                            self.runtime_calls.insert(entry);
                        }
                    }
                    Origin::Import(identity) => {
                        let Use::Invoke(index) = usage else {
                            continue;
                        };
                        let site = &self.sites[index];
                        let owner = site.call().owner;
                        for (row, transfer) in site.scan.call_imports.iter().enumerate() {
                            if transfer.site.source != owner
                                || !transfer.identities.intersects(identity.mask())
                            {
                                continue;
                            }
                            self.imports.push((index, row));
                            let result = Value::Source(site.module, owner);
                            for &source in &transfer.returned_sources {
                                self.flow.register(
                                    Value::Source(site.module, source),
                                    Use::Forward(result),
                                );
                            }
                        }
                    }
                    Origin::Mapping(..) => {}
                    Origin::Callable(key) => self.apply(&members, key, usage),
                    Origin::BoundMethod(key) => {
                        if let Use::Invoke(site) | Use::InvokeBound(site) = usage {
                            self.invoke(site, key, Binding::Instance, members.declarations);
                        } else if let Use::Demand(demand) = usage
                            && !matches!(demand.phase, DemandPhase::Read | DemandPhase::Factory)
                        {
                            self.apply(&members, key, usage);
                        }
                    }
                    Origin::Instance(key) => {
                        let site = match usage {
                            Use::Select(select) => {
                                let (name, target) = self.selects[select];
                                if name == sym::DUNDER_CLASS {
                                    // The inherited class descriptor can return the
                                    // receiver's class. Carry that origin through aliases
                                    // to the same mutation and escape uses as a direct
                                    // class reference. An override can add other origins.
                                    self.flow.publish(target, key);
                                }
                                for member in self.member_origins(key, name) {
                                    if self.origin_kind(key.0, member) == MemberKind::Function {
                                        self.flow
                                            .produce(target, Origin::BoundMethod((key.0, member)));
                                    } else {
                                        self.flow.register(
                                            Value::Source(key.0, member),
                                            Use::Forward(target),
                                        );
                                    }
                                }
                                continue;
                            }
                            Use::InstanceLoss(site) => site,
                            Use::Demand(d)
                                if matches!(
                                    d.phase,
                                    DemandPhase::Escape
                                        | DemandPhase::Expose
                                        | DemandPhase::OpaqueArgument
                                ) =>
                            {
                                self.expose_class(&members, key, d.phase);
                                d.source
                            }
                            Use::Invoke(site) | Use::InvokeBound(site) => {
                                self.sites[site].call().owner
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
        }
        while let Some((target, site, binding)) = self.refinements.pop() {
            self.refine(target, site, binding, &declarations[&target]);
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
            (_, Use::Base) => {
                self.subclassed.insert(origin);
                self.make_live(members, origin);
                return;
            }
            (MemberKind::ClassMethod | MemberKind::StaticMethod, usage) => {
                // A descriptor stands for the functions it holds: a call
                // invokes them with its binding; any other use reaches them.
                let Some((binding, functions)) = self.descriptors.get(&origin).cloned() else {
                    return;
                };
                for function in functions {
                    match usage {
                        Use::Invoke(site) | Use::InvokeBound(site) => {
                            self.invoke(site, function, binding, members.declarations);
                        }
                        Use::Demand(demand) => self
                            .flow
                            .register(Value::Source(function.0, function.1), Use::Demand(demand)),
                        Use::InstanceLoss(_)
                        | Use::Forward(_)
                        | Use::Select(_)
                        | Use::Base
                        | Use::BuiltinsEnvironment(..) => {}
                    }
                }
                return;
            }
            (MemberKind::Class, Use::Invoke(site) | Use::InvokeBound(site)) => {
                self.constructions.entry(origin).or_default().insert(site);
                let call = &self.sites[site];
                self.flow.produce(
                    Value::Source(call.module, call.call().owner),
                    Origin::Instance(origin),
                );
                self.make_live(members, origin);
                return;
            }
            (MemberKind::Class, Use::Demand(demand)) => {
                if matches!(
                    demand.phase,
                    DemandPhase::Escape
                        | DemandPhase::Expose
                        | DemandPhase::OpaqueArgument
                        | DemandPhase::Mutate
                ) {
                    self.expose_class(members, origin, demand.phase);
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
                    DemandPhase::Escape
                        | DemandPhase::Expose
                        | DemandPhase::OpaqueArgument
                        | DemandPhase::Mutate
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
            Use::Invoke(site) => self.invoke(site, origin, Binding::Unbound, members.declarations),
            Use::InvokeBound(site) => {
                self.invoke(site, origin, Binding::Instance, members.declarations);
            }
            Use::InstanceLoss(_)
            | Use::Forward(_)
            | Use::Select(_)
            | Use::Base
            | Use::BuiltinsEnvironment(..) => {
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
        } else if self.callers.get(&function).is_some_and(|sites| {
            sites
                .iter()
                .any(|&(_, binding)| binding != Binding::Instance)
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
                let call = self.sites[site].call();
                let line = call.owner.line;
                if self.sites[site].module != module {
                    Some(InitializerRefusal::ForeignConstruction { line })
                } else if !self.flow.sole_callee(site, origin) {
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
                let mut sites: Vec<_> = sites.iter().map(|&i| self.sites[i].call().owner).collect();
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
    /// Each reached module by its dotted name.
    by_name: HashMap<Symbol, ModuleId>,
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

    fn select(&mut self, name: Symbol, target: Value) -> usize {
        let key = (name, target);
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
            if let Some(waiting) = self.unbound.remove(&name) {
                for (target, member) in waiting {
                    self.bind_provider(members.root(provider), target, member);
                }
            }
        }
        for (index, row) in std::mem::take(&mut self.imports) {
            let site = &self.sites[index];
            let target = Value::Source(site.module, site.call().owner);
            let scan = Arc::clone(&site.scan);
            for base in &scan.call_imports[row].returned_modules {
                self.bind_alias(members, base, target, None);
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
                        self.bind_alias(members, base, target, member);
                    }
                }
            }
        }
    }

    fn bind_alias(
        &mut self,
        members: &Members<'_, '_>,
        base: &str,
        target: Value,
        member: Option<Symbol>,
    ) {
        let name = self.names.intern(base);
        if let Some(&provider) = members.by_name.get(&name) {
            self.bind_provider(members.root(provider), target, member);
        } else {
            self.unbound.entry(name).or_default().push((target, member));
        }
    }

    fn bind_provider(&mut self, root: Callable, target: Value, member: Option<Symbol>) {
        if let Some(name) = member {
            let select = self.select(name, target);
            self.flow
                .register(Value::Source(root.0, root.1), Use::Select(select));
        } else {
            self.flow.publish(target, root);
        }
    }

    /// The members named `name` of one origin flow to the selection's value.
    /// An origin whose member the facts cannot name makes its owner live.
    fn select_member(&mut self, members: &Members<'_, '_>, origin: Callable, select: usize) {
        let (name, target) = self.selects[select];
        let (module, source) = origin;
        match source.kind {
            SourceKind::Module => {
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
                        for &base in &class.bases {
                            let select = self.select(name, target);
                            self.flow
                                .register(Value::Source(module, base), Use::Select(select));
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

    /// Only an opaque consumer can select an arbitrary member. Losing
    /// precision after an earlier construction must still wake its methods.
    fn expose_class(&mut self, members: &Members<'_, '_>, origin: Callable, phase: DemandPhase) {
        if let Some(old) = self.unfollowed.get_mut(&origin) {
            *old = (*old).min(phase);
            return;
        }
        self.unfollowed.insert(origin, phase);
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
                    self.flow
                        .produce(Value::Source(module, receiver), Origin::Instance(origin));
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
        for &base in &class.bases {
            self.flow.register(Value::Source(module, base), Use::Base);
        }
        for name in class.names() {
            self.implementers.entry(name).or_default().push(origin);
            let sites = self.member_sites.get(&name).cloned().unwrap_or_default();
            for site in sites {
                self.dispatch(site, origin, name);
            }
        }
    }

    /// A module object escapes: code the pass cannot follow may read any
    /// member it publishes, including its submodules.
    fn escape_module(&mut self, members: &Members<'_, '_>, module: ModuleId) {
        if !self.escaped_modules.insert(module) {
            return;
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
        graph: &BTreeMap<ModuleId, ModuleDiscovery>,
        receivers: &mut BTreeMap<ModuleId, ReceiverFacts>,
    ) -> BTreeSet<Operand> {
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
        let mut written = HashSet::new();
        let mut pending = Vec::new();
        for (&id, module) in graph {
            for unit in module.reached_units() {
                for write in &unit.scan.attribute_writes {
                    for &key in &write.receivers {
                        pending.push((id, key));
                        for receiver in self.flow.instances(Value::Source(id, key)) {
                            if self.may_shadow(receiver, write.names.as_deref()) {
                                expose(receiver);
                            }
                        }
                    }
                }
                // Exposing the mapping permits writes without an attribute
                // store, including through aliases retained by other code.
                for attr in &unit.scan.attributes {
                    if self.names.find(&attr.name) == Some(sym::DUNDER_DICT) {
                        for &key in &attr.receivers {
                            for receiver in self.flow.instances(Value::Source(id, key)) {
                                expose(receiver);
                            }
                        }
                    }
                }
            }
        }
        while let Some(value) = pending.pop() {
            if written.insert(value)
                && let Some(actuals) = self.actuals.get(&value)
            {
                pending.extend(actuals.iter().copied());
            }
        }
        self.operands
            .iter()
            .filter(|(_, formal)| formal.is_none_or(|formal| written.contains(&formal)))
            .map(|(operand, _)| *operand)
            .collect()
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
}

#[derive(Clone)]
struct DemandTransfer {
    scan: Arc<UnitScan>,
    reads: PolicyReads,
}

impl CachedDemandRows {
    fn matches(&self, module: &ProgramModule<'_, '_>, inputs: &UnitPolicyInputs) -> bool {
        std::ptr::eq(self.source.as_ptr(), Arc::as_ptr(module.source))
            && &self.inputs == inputs
            && self.context.as_deref() == module.context.module_name
            && self.is_package == module.context.is_package
    }

    fn lookup(
        &self,
        module: &ProgramModule<'_, '_>,
        inputs: &UnitPolicyInputs,
        owner: &DemandOwner,
    ) -> Option<DemandTransfer> {
        let row = self.rows.get(owner)?;
        (self.matches(module, inputs)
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

    pub(super) fn scan(
        &mut self,
        id: ModuleId,
        module: &ProgramModule<'_, '_>,
        owner: &DemandOwner,
        evaluation: &mut OwnerEvaluationCache,
        prior: Option<&DemandTransfers>,
    ) -> Result<Arc<UnitScan>, OwnerQueryError> {
        let inputs = UnitPolicyInputs::from(module.policy);
        let views = Arc::get_mut(self.sources.entry(id).or_default())
            .expect("only published transfers are shared");
        let lookup = |view: &CachedDemandRows| view.lookup(module, &inputs, owner);
        if let Some(row) = views.iter().rev().find_map(lookup) {
            return Ok(row.scan);
        }
        let inherited = prior
            .and_then(|p| p.sources.get(&id))
            .and_then(|previous| previous.iter().find_map(lookup));
        let row = if let Some(row) = inherited {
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
            let (mut scans, reads) = module.scan_owners_observed(Some(id), &[query], evaluation)?;
            DemandTransfer {
                scan: Arc::new(scans.pop().expect("one scheduled body")),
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
            });
            views.len() - 1
        });
        let scan = Arc::clone(&row.scan);
        views[index].rows.insert(owner.clone(), row);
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
        self.solve_catalog_demands(
            catalog,
            roots,
            None,
            &mut OwnerEvaluationCache::default(),
            None,
        )
    }

    pub(super) fn solve_catalog_demands(
        &mut self,
        catalog: &super::ProgramCatalog<'_, '_, '_>,
        roots: &[ModuleId],
        reads: Option<&mut CatalogReads>,
        evaluation: &mut OwnerEvaluationCache,
        prior: Option<&DemandTransfers>,
    ) -> Result<DemandDiscovery, DemandError> {
        let modules = &catalog.modules;
        let mut program =
            ReachedProgram::new(catalog, roots, reads).map_err(DemandError::Catalog)?;
        let mut demands = SourceDemands::default();
        let mut frontier = Frontier::default();
        loop {
            program.initialize(modules, &mut |module| self.evaluate(module));
            let start = std::time::Instant::now();
            demands.collect(
                &program.discovered,
                modules,
                &program.publications,
                &mut frontier,
            );
            evaluation.propagation_us += start.elapsed().as_micros() as u64;
            evaluation.demand_rounds += 1;
            for &(index, row) in &demands.imports {
                let site = &demands.sites[index];
                let importer = site.module;
                let transfer = &site.scan.call_imports[row];
                program.admit_indirect(importer, &transfer.site.plan.modules);
            }
            for (id, owner) in std::mem::take(&mut demands.scheduled) {
                if program.discovered[&id].demanded.contains_key(&owner) {
                    continue;
                }
                let module = modules[&id];
                let scan = self
                    .demands
                    .scan(id, module, &owner, evaluation, prior)
                    .map_err(|err| DemandError::Body(id, err))?;
                frontier.units.entry(id).or_default().push((
                    Arc::clone(&scan),
                    if owner.arguments.is_empty() {
                        Activation::Ordinary
                    } else {
                        Activation::Contextual
                    },
                ));
                let unit = program.admit(id, scan, modules, &mut |module| self.evaluate(module));
                program
                    .discovered
                    .get_mut(&id)
                    .expect("reached provider")
                    .demanded
                    .insert(owner, unit);
            }
            if frontier.units.is_empty() && demands.imports.is_empty() {
                break;
            }
        }
        evaluation.distinct_units += demands.observed.len();
        evaluation.unit_visits += demands.unit_visits;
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
        let mut receivers = demands.receiver_facts();
        let member_write_operands = demands.member_writers(&program.discovered, &mut receivers);
        evaluation.build_join += demands.names.joined();
        evaluation.tree_intern = program
            .discovered
            .keys()
            .filter_map(|id| modules.get(id))
            .map(|module| module.source.table().names.interned())
            .sum();
        Ok(DemandDiscovery {
            mapping_writes: demands.mapping_writes(),
            runtime_calls: demands.runtime_calls.clone(),
            modules: program.discovered,
            read_callables: demands.read,
            receivers,
            open_demands: demands.open,
            member_write_operands,
        })
    }
}
