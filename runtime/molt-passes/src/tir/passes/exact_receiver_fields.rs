//! Member access on proven exact receivers (design 78, 3.8 and 5.8).
//!
//! The frontend lowers an attribute access by name (`get_attr_generic_*`,
//! `set_attr_generic_*`) or behind a layout guard (`guarded_field_get/set`)
//! whenever it cannot prove the receiver's class at lowering time. The TIR
//! exact solver proves more: an allocation's result, and a parameter the type
//! flow cloned for an exact class (`ArgKind::Class`), hold an instance of
//! exactly one class statement. Each class statement's stamp
//! (`class_set_definition`) carries the attributes an exact instance reads and
//! writes at fixed offsets (`exact_field_slots`, the frontend's exact-receiver
//! rule: layout stable, no data descriptor, no attribute hook), so such an
//! access is the field load or store at that offset (`Load`/`Store`), the form
//! an exact `self` already gets. Ordinary method definitions publish the
//! name their exact receiver selects on the function creation that already
//! carries the typed callee. A matching method load/call pair keeps its two
//! owned results and enters that callee directly.

mod late_cells;
use crate::tir::blocks::BlockId;
use crate::tir::values::ValueId;
pub(super) use late_cells::CellRequests;
use molt_ir::class_identity::ExactMethod;
use molt_ir::deterministic_hash::HashMap;
use molt_ir::ir::GlobalSlotRef;
use molt_ir::tir::dominators::ProgramPointDominance;
use molt_ir::{ClassId, FunctionId, OpKind, ParameterCustody};

use crate::tir::function::{ModuleReach, TirFunction, TirModule};
use crate::tir::op_kinds_generated::{MethodLookupRule, opcode_method_lookup_rule_table};
use crate::tir::ops::{OpCode, TirOp};
use crate::tir::types::TirType;
use molt_ir::tir::names::{TirNameId, TirNameInterner};

/// The members whose lookup on an exact instance has a closed source proof.
#[derive(Default)]
pub struct ExactMembers {
    names: std::sync::Arc<TirNameInterner>,
    fields: HashMap<ClassId, HashMap<TirNameId, i64>>,
    /// The class statement each stamp names, for diagnostics.
    definitions: HashMap<ClassId, TirNameId>,
    methods: HashMap<TirNameId, MethodCandidates>,
    initializer_name: Option<TirNameId>,
    /// Per zero-argument `super()` lookup (defining class, name): the entry
    /// each exact receiver's lookup after the defining class selects.
    supers: HashMap<(ClassId, TirNameId), MethodCandidates>,
    /// Why a lookup has no entry for any receiver (HF-940).
    lookup_refusals: HashMap<Lookup, Refusal>,
    /// Why a lookup has no entry for one receiver class (HF-940).
    receiver_refusals: HashMap<(Lookup, ClassId), Refusal>,
    /// Per body, the dropped method creations and the `super()` loads whose
    /// lookup some receiver refuses.
    refused: Vec<(usize, RefusedLoad)>,
}

/// Why a method or `super()` load on an exact receiver keeps its runtime
/// lookup. The type-flow report names each refused load (HF-940).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Refusal {
    /// No method of this name is published for the receiver's class.
    NotPublished,
    /// The body cannot take a direct positional entry.
    NoDirectEntry,
    /// The class statement defines the name twice or is stamped twice.
    Ambiguous,
    /// No module owns the creation, so no late cell can hold it.
    NoOwnerModule,
    /// No `function_init_compiled` consumes the creation's result.
    Uninitialized,
    /// The initialization has no exception check of its own.
    UncheckedInitialization,
    /// The initialization's check polls async work.
    AsyncCheck,
    /// The class stamp can run before the creation is published.
    StampBeforePublication,
    /// The method's function cell has another writer.
    CellRewritten,
    /// The `super()` sites of this defining class and name select different owners.
    OwnersDisagree,
    /// The receiver's class statement is stamped more than once.
    ReceiverRestamped,
    /// The loaded pair has another consumer.
    PairShared,
    /// The owning module's cell block cannot grow.
    NoCellStorage,
}

impl Refusal {
    pub(super) fn describe(self) -> &'static str {
        match self {
            Self::NotPublished => "no method of this name is published for the receiver's class",
            Self::NoDirectEntry => "the method body cannot take a direct positional entry",
            Self::Ambiguous => "the class statement defines the name twice or is stamped twice",
            Self::NoOwnerModule => "no module owns the method's creation",
            Self::Uninitialized => "no function_init_compiled consumes the method's creation",
            Self::UncheckedInitialization => {
                "the method's initialization has no exception check of its own"
            }
            Self::AsyncCheck => "the method's initialization check polls async work",
            Self::StampBeforePublication => {
                "the class stamp can run before the method object is published"
            }
            Self::CellRewritten => "the method's function cell has another writer",
            Self::OwnersDisagree => {
                "the super() sites of this class and name select different owners"
            }
            Self::ReceiverRestamped => "the receiver's class statement is stamped more than once",
            Self::PairShared => "the loaded method pair has another consumer",
            Self::NoCellStorage => "the owning module's cell block cannot grow",
        }
    }
}

/// One refused method or `super()` load, for the type-flow report.
pub(super) struct RefusedLoad {
    block: BlockId,
    index: usize,
    lookup: String,
    /// The receiver class the refusal concerns; `None`: every receiver.
    receiver: Option<ClassId>,
    reason: Refusal,
}

impl RefusedLoad {
    pub(super) fn line(&self, function: &str, table: &ExactMembers) -> String {
        let receiver = self.receiver.map_or("every receiver".to_owned(), |class| {
            format!("exact {}", table.definition(class))
        });
        format!(
            "[type-flow-refused] {function}: block {} op {}: {} on {receiver}: {}",
            self.block.0,
            self.index,
            self.lookup,
            self.reason.describe(),
        )
    }
}

/// The lookup a method load performs: ordinary lookup of a name on the
/// receiver, or `super()` lookup past the method's defining class.
#[derive(Clone, Copy, PartialEq, Eq, Hash)]
pub(super) enum Lookup {
    Own(TirNameId),
    Super(ClassId, TirNameId),
}

impl Lookup {
    fn describe(self, names: &TirNameInterner) -> String {
        match self {
            Self::Own(name) => names.resolve(name).to_owned(),
            Self::Super(_, name) => format!("super().{}", names.resolve(name)),
        }
    }
}

#[derive(Default)]
pub(super) struct MethodCandidates(HashMap<ClassId, Option<MethodEntry>>);

impl MethodCandidates {
    fn entry(&self, class: ClassId) -> Option<&MethodEntry> {
        self.0.get(&class)?.as_ref()
    }

    pub(super) fn resolve(&self, class: ClassId, arity: usize) -> Option<FunctionId> {
        let entry = self.entry(class)?;
        (entry.arity == arity).then_some(entry.callee)
    }

    pub(super) fn callees(&self, arity: usize) -> impl Iterator<Item = FunctionId> + '_ {
        self.0
            .values()
            .flatten()
            .filter_map(move |entry| (entry.arity == arity).then_some(entry.callee))
    }
}

impl ExactMembers {
    pub(super) fn names(&self) -> &TirNameInterner {
        self.names.as_ref()
    }

    pub(super) fn scope_name(
        &self,
        name: TirNameId,
        source: &TirNameInterner,
    ) -> Option<TirNameId> {
        if std::ptr::eq(self.names(), source) {
            Some(name)
        } else {
            self.names.find(source.resolve(name))
        }
    }

    pub(super) fn scope_lookup(&self, lookup: Lookup, source: &TirNameInterner) -> Option<Lookup> {
        match lookup {
            Lookup::Own(name) => Some(Lookup::Own(self.scope_name(name, source)?)),
            Lookup::Super(defining, name) => {
                Some(Lookup::Super(defining, self.scope_name(name, source)?))
            }
        }
    }

    pub(super) fn candidates(&self, lookup: Lookup) -> Option<&MethodCandidates> {
        match lookup {
            Lookup::Own(name) => self.methods.get(&name),
            Lookup::Super(defining, name) => self.supers.get(&(defining, name)),
        }
    }

    /// Why `lookup` has no entry for an exact `receiver`.
    fn refusal(&self, lookup: Lookup, receiver: ClassId) -> Refusal {
        self.receiver_refusals
            .get(&(lookup, receiver))
            .or_else(|| self.lookup_refusals.get(&lookup))
            .copied()
            .unwrap_or(Refusal::NotPublished)
    }

    /// Per body index, the dropped method creations and refused `super()` loads.
    pub(super) fn refused(&self) -> &[(usize, RefusedLoad)] {
        &self.refused
    }

    pub(super) fn has_methods(&self) -> bool {
        !self.methods.is_empty()
    }

    /// Each class statement's fixed field offsets by attribute name.
    pub(super) fn field_slots(&self) -> &HashMap<ClassId, HashMap<TirNameId, i64>> {
        &self.fields
    }

    /// The class statement `class` names, for diagnostics.
    /// Every class with a closed source proof: the classes the frontend
    /// stamps as namespace-closed.
    pub(super) fn classes(&self) -> impl Iterator<Item = ClassId> + '_ {
        self.definitions.keys().copied()
    }

    pub(super) fn definition(&self, class: ClassId) -> &str {
        self.definitions
            .get(&class)
            .map_or("?", |&name| self.names.resolve(name))
    }

    /// The body `__init__` selects on an exact instance of `class`.
    pub(super) fn initializer(&self, class: ClassId) -> Option<FunctionId> {
        Some(
            self.methods
                .get(&self.initializer_name?)?
                .entry(class)?
                .callee,
        )
    }

    pub(super) fn late_modules(&self) -> impl Iterator<Item = TirNameId> + '_ {
        self.methods
            .values()
            .flat_map(|methods| methods.0.values().flatten())
            .filter_map(|entry| entry.maker.as_ref().map(|maker| maker.module))
    }
}

#[derive(Clone)]
struct Maker {
    module: TirNameId,
    body: usize,
    block: BlockId,
    value: ValueId,
}

#[derive(Clone)]
struct MethodEntry {
    callee: FunctionId,
    arity: usize,
    cell: Option<GlobalSlotRef<TirNameId>>,
    maker: Option<Maker>,
    /// Why neither a cell nor the maker publishes the object: a `super()`
    /// load needs one of them (`run_with_cells`).
    unpublished: Option<Refusal>,
}

/// The maker's publication point: the exception check that observes the one
/// `function_init_compiled` consuming the maker's result (def-use), as the
/// exception-observation authority locates it. Before that check the
/// creation may have failed or the function may lack its declaration.
fn publication_check(func: &TirFunction, maker: ValueId) -> Result<(BlockId, usize), Refusal> {
    use super::exception_observation::{
        PostOperationObservation, check_label, post_operation_observation,
    };
    let mut inits = func.block_entries().flat_map(|(block, body)| {
        body.ops.iter().enumerate().filter_map(move |(index, op)| {
            (op.origin == Some(OpKind::FunctionInitCompiled) && op.operands.first() == Some(&maker))
                .then_some((block, index))
        })
    });
    let (Some((block, index)), None) = (inits.next(), inits.next()) else {
        return Err(Refusal::Uninitialized);
    };
    let predecessors = crate::tir::dominators::build_pred_map(func);
    let raise = super::check_exception_elim::classify::RaiseFacts::of(func);
    match post_operation_observation(func, block, index, &predecessors, &raise) {
        Some(PostOperationObservation::Check(check_block, check)) => {
            let op = &func.block(check_block).ops[check];
            if op.is_async_work_poll() {
                Err(Refusal::AsyncCheck)
            } else if check_label(op).is_none() {
                Err(Refusal::UncheckedInitialization)
            } else {
                Ok((check_block, check))
            }
        }
        Some(PostOperationObservation::DeferredFinally(..)) | None => {
            Err(Refusal::UncheckedInitialization)
        }
    }
}

fn declared_entry(op: &TirOp, module: &TirModule, bodies: &[Option<usize>]) -> Option<MethodEntry> {
    let callee = op.callee?;
    let body = &module.functions[bodies.get(callee.index()).copied().flatten()?];
    let arity = usize::try_from(op.payload.callable_arity()?).ok()?;
    let closure = usize::from(body.has_closure_parameter());
    if body.has_state_machine()
        || body.return_abi != molt_ir::FunctionReturnAbi::Value
        || body.execution_context == molt_ir::ExecutionContextPolicy::Inherited
        || (closure != 0) != (op.origin == Some(OpKind::FuncNewClosure))
        || arity.checked_add(closure)? != body.param_types.len()
        || !(closure..body.param_types.len())
            .all(|i| body.parameter_custody(i) == ParameterCustody::Transferred)
    {
        return None;
    }
    Some(MethodEntry {
        callee,
        arity,
        cell: None,
        maker: None,
        unpublished: None,
    })
}

pub fn exact_members(module: &TirModule, bodies: &[Option<usize>]) -> ExactMembers {
    let mut table = ExactMembers {
        names: module.shared_names(),
        ..Default::default()
    };
    // Another module can write a class that this one stamps as closed.
    if module.reach == ModuleReach::Open {
        return table;
    }
    let mut stamps = HashMap::default();
    let mut cell_stores = HashMap::default();
    // (defining, name) -> the (receiver, owner) pairs every site agrees on.
    let mut super_owners: HashMap<(ClassId, TirNameId), Option<Vec<(ClassId, ClassId)>>> =
        HashMap::default();
    let mut super_sites = Vec::new();
    let mut refused = Vec::new();
    for (body_index, function) in module.functions.iter().enumerate() {
        let shares_names = std::ptr::eq(table.names.as_ref(), function.names());
        let mut imported_names = HashMap::default();
        let mut relocate = |name| {
            if shares_names {
                return name;
            }
            *imported_names.entry(name).or_insert_with(|| {
                std::sync::Arc::make_mut(&mut table.names).intern(function.names().resolve(name))
            })
        };
        let mut publications = HashMap::default();
        let mut class_points = HashMap::default();
        let mut methods = Vec::new();
        for (block, body) in function.block_entries() {
            for (index, op) in body.ops.iter().enumerate() {
                if op.origin == Some(OpKind::ClassSetDefinition)
                    && let Some(definition) = &op.routing().class_definition
                {
                    let class = definition.id();
                    table
                        .definitions
                        .insert(class, relocate(definition.name_id()));
                    stamps
                        .entry(class)
                        .and_modify(|unique| *unique = false)
                        .or_insert(true);
                    class_points.insert(class, (block, index));
                    if let Some(slots) = &op.definition_facts().exact_field_slots {
                        table.fields.insert(
                            class,
                            slots
                                .iter()
                                .map(|&(name, offset)| (relocate(name), offset))
                                .collect(),
                        );
                    }
                } else if (op.opcode == OpCode::StaticCellSet
                    || matches!(op.origin, Some(OpKind::ModuleSetAttr | OpKind::DictSet)))
                    && let Some(mut slot) = op.global_slot()
                    && slot.cell
                {
                    slot.module = relocate(slot.module);
                    *cell_stores
                        .entry((slot.module, slot.index))
                        .or_insert(0usize) += 1;
                    if op.opcode == OpCode::StaticCellSet
                        && slot.init_once
                        && let [_, value] = op.operands[..]
                    {
                        publications.insert(value, (block, index, slot));
                    }
                } else if let Some(owners) = &op.definition_facts().super_owners
                    && owners.validate_tir(op, function.names()).is_ok()
                    && let Some(name) = op.name_id()
                {
                    let defining = owners.defining.id();
                    let name = relocate(name);
                    let pairs = owners
                        .owners
                        .iter()
                        .map(|(receiver, owner)| (receiver.id(), owner.id()))
                        .collect();
                    super_sites.push((body_index, block, index, defining, name));
                    super_owners
                        .entry((defining, name))
                        .and_modify(|agreed| {
                            if agreed.as_ref() != Some(&pairs) {
                                *agreed = None;
                            }
                        })
                        .or_insert(Some(pairs));
                } else if let Some(method) = &op.definition_facts().exact_method
                    && method.validate_tir(op, function.names()).is_ok()
                {
                    let ExactMethod(definition, name, owner) = method;
                    methods.push((
                        op,
                        definition.id(),
                        relocate(*name),
                        owner.map(&mut relocate),
                        block,
                        index,
                    ));
                }
            }
        }
        let mut dominance = None;
        for (op, class, name, owner, block, index) in methods {
            // The existing function cell holds this very creation's object.
            // Its publication must precede the class stamp on every path: a
            // receiver bearing that class then witnesses an initialized cell.
            let mut entry = declared_entry(op, module, bodies);
            if let Some(entry) = entry.as_mut()
                && let Some((store_block, store, slot)) = publications.get(&op.results[0])
                && let Some(&(stamp_block, stamp)) = class_points.get(&class)
                && dominance
                    .get_or_insert_with(|| ProgramPointDominance::compute(function))
                    .definition_available(*store_block, Some(*store), stamp_block, stamp)
            {
                entry.cell = Some(*slot);
            }
            if let Some(entry) = entry.as_mut()
                && entry.cell.is_none()
            {
                // The maker can fail, and its object lacks its declaration
                // until `function_init_compiled` runs. Only the continuation
                // of that initialization's own check has an object to publish.
                let publication = owner.ok_or(Refusal::NoOwnerModule).and_then(|module| {
                    let (check_block, check) = publication_check(function, op.results[0])?;
                    let &(stamp_block, stamp) = class_points
                        .get(&class)
                        .ok_or(Refusal::StampBeforePublication)?;
                    dominance
                        .get_or_insert_with(|| ProgramPointDominance::compute(function))
                        .definition_available(check_block, Some(check), stamp_block, stamp)
                        .then_some(module)
                        .ok_or(Refusal::StampBeforePublication)
                });
                match publication {
                    Ok(module) => {
                        entry.maker = Some(Maker {
                            module,
                            body: body_index,
                            block,
                            value: op.results[0],
                        });
                    }
                    Err(reason) => {
                        // The dropped candidate names its creation op (HF-940).
                        entry.unpublished = Some(reason);
                        refused.push((
                            body_index,
                            RefusedLoad {
                                block,
                                index,
                                lookup: format!("creation of {}", table.names.resolve(name)),
                                receiver: Some(class),
                                reason,
                            },
                        ));
                    }
                }
            }
            let key = (Lookup::Own(name), class);
            match table.methods.entry(name).or_default().0.entry(class) {
                std::collections::hash_map::Entry::Occupied(mut previous) => {
                    previous.insert(None);
                    table.receiver_refusals.insert(key, Refusal::Ambiguous);
                }
                std::collections::hash_map::Entry::Vacant(slot) => {
                    if entry.is_none() {
                        table.receiver_refusals.insert(key, Refusal::NoDirectEntry);
                    }
                    slot.insert(entry);
                }
            }
        }
    }
    let receiver_refusals = &mut table.receiver_refusals;
    table.methods.retain(|name, methods| {
        methods.0.retain(|class, entry| {
            let Some(entry) = entry else {
                return false;
            };
            if entry
                .cell
                .as_ref()
                .is_some_and(|slot| cell_stores.get(&(slot.module, slot.index)) != Some(&1))
            {
                entry.cell = None;
                entry.unpublished = Some(Refusal::CellRewritten);
            }
            let unique = stamps.get(class) == Some(&true);
            if !unique {
                receiver_refusals.insert((Lookup::Own(*name), *class), Refusal::Ambiguous);
            }
            unique
        });
        !methods.0.is_empty()
    });
    // A super lookup enters the owner's own published entry, for receivers
    // whose class statement is stamped once, through its function cell.
    for ((defining, name), pairs) in super_owners {
        let key = Lookup::Super(defining, name);
        let Some(pairs) = pairs else {
            table.lookup_refusals.insert(key, Refusal::OwnersDisagree);
            continue;
        };
        let mut candidates: HashMap<ClassId, Option<MethodEntry>> = HashMap::default();
        for (receiver, owner) in pairs {
            let selected = if stamps.get(&receiver) != Some(&true) {
                Err(Refusal::ReceiverRestamped)
            } else {
                match table.methods.get(&name).and_then(|own| own.entry(owner)) {
                    None => Err(table.refusal(Lookup::Own(name), owner)),
                    // Only a function cell lets the load go (`run_with_cells`).
                    Some(entry) if entry.cell.is_none() && entry.maker.is_none() => {
                        Err(entry.unpublished.unwrap_or(Refusal::NotPublished))
                    }
                    Some(entry) => Ok(entry.clone()),
                }
            };
            match selected {
                Ok(entry) => {
                    candidates.insert(receiver, Some(entry));
                }
                Err(reason) => {
                    table.receiver_refusals.insert((key, receiver), reason);
                }
            }
        }
        if !candidates.is_empty() {
            table
                .supers
                .insert((defining, name), MethodCandidates(candidates));
        }
    }
    // Each `super()` load the frontend resolved names every receiver its
    // lookup refuses, exact at this site or not (HF-940).
    let mut by_lookup: HashMap<&Lookup, Vec<(ClassId, Refusal)>> = HashMap::default();
    for ((key, receiver), reason) in &table.receiver_refusals {
        if matches!(key, Lookup::Super(..)) {
            by_lookup.entry(key).or_default().push((*receiver, *reason));
        }
    }
    for (body, block, index, defining, name) in super_sites {
        let key = Lookup::Super(defining, name);
        let lookup = key.describe(&table.names);
        let refusal = |receiver, reason| RefusedLoad {
            block,
            index,
            lookup: lookup.clone(),
            receiver,
            reason,
        };
        if let Some(&reason) = table.lookup_refusals.get(&key) {
            refused.push((body, refusal(None, reason)));
            continue;
        }
        let mut receivers = by_lookup.get(&key).cloned().unwrap_or_default();
        receivers.sort_unstable_by_key(|(receiver, _)| table.definition(*receiver));
        for (receiver, reason) in receivers {
            refused.push((body, refusal(Some(receiver), reason)));
        }
    }
    table.refused = refused;
    table.initializer_name = table.names.find("__init__");
    table
}

/// The fixed-offset operation and whether it discards the layout operand.
fn field_rewrite(op: &TirOp) -> Option<(OpKind, bool)> {
    match (op.origin?, op.operands.len()) {
        (OpKind::GetAttrGenericObj | OpKind::GetAttrGenericPtr, 1) => Some((OpKind::Load, false)),
        (OpKind::GuardedFieldGet, 2) => Some((OpKind::Load, true)),
        (OpKind::SetAttrGenericObj | OpKind::SetAttrGenericPtr, 2) => Some((OpKind::Store, false)),
        (OpKind::GuardedFieldSet, 3) => Some((OpKind::Store, true)),
        _ => None,
    }
}

/// A method value and bound receiver are created together, before arguments.
/// A `super()` load reads the `__class__` cell (operand 0) and binds its
/// second operand; only a load whose selection the frontend resolved for
/// exact receivers (`SuperOwners`) has a lookup here.
pub(super) fn method_load(
    op: &TirOp,
    names: &TirNameInterner,
) -> Option<((ValueId, ValueId), ValueId, Lookup)> {
    let [callable, bound_self] = op.results[..] else {
        return None;
    };
    let name = op.name_id()?;
    match opcode_method_lookup_rule_table(op.opcode) {
        // On an exact, closed instance a candidate exists only where no
        // instance field shadows the name, so type-only special lookup
        // selects what ordinary lookup selects.
        MethodLookupRule::Own | MethodLookupRule::Special => {
            let [receiver] = op.operands[..] else {
                return None;
            };
            Some(((callable, bound_self), receiver, Lookup::Own(name)))
        }
        MethodLookupRule::ZeroArgumentSuper => {
            let [_, receiver] = op.operands[..] else {
                return None;
            };
            let owners = op.definition_facts().super_owners.as_ref()?;
            owners.validate_tir(op, names).ok()?;
            let defining = owners.defining.id();
            Some((
                (callable, bound_self),
                receiver,
                Lookup::Super(defining, name),
            ))
        }
        MethodLookupRule::None => None,
    }
}

pub(super) fn method_call(op: &TirOp) -> Option<((ValueId, ValueId), &[ValueId])> {
    let [callable, bound_self, args @ ..] = op.operands.as_slice() else {
        return None;
    };
    // A keyword call's values are not its parameters in order (HF-670): it
    // binds in the vector entry, never as a positional method call.
    (op.opcode == OpCode::CallLoadedMethod
        && op.keyword_names().is_none()
        && op.results.len() == 1
        && (0..op.operands.len()).all(|i| op.operand_custody(i) == ParameterCustody::Transferred))
    .then_some(((*callable, *bound_self), args))
}

#[cfg(test)]
pub fn run(func: &mut TirFunction, table: &ExactMembers) -> usize {
    run_with_cells(
        func,
        table,
        &mut CellRequests::default(),
        &HashMap::default(),
        &mut Vec::new(),
    )
    .0
}

pub(super) type MethodTargets = HashMap<(BlockId, usize), (FunctionId, FunctionId)>;

/// Type flow supplies a specialized body ID paired with the original callee
/// proved by this same member table.
pub(super) fn run_with_cells(
    func: &mut TirFunction,
    table: &ExactMembers,
    cells: &mut CellRequests,
    targets: &MethodTargets,
    refused: &mut Vec<RefusedLoad>,
) -> (usize, usize) {
    if !func.blocks().flat_map(|b| &b.ops).any(|op| {
        (!table.fields.is_empty() && field_rewrite(op).is_some())
            || (!table.methods.is_empty()
                && opcode_method_lookup_rule_table(op.opcode) != MethodLookupRule::None)
    }) {
        return (0, 0);
    }
    let exact = crate::tir::type_refine::extract_exact_class_map(func);
    if exact.is_empty() {
        return (0, 0);
    }
    let mut rewritten = 0;
    let mut specialized = 0;
    let mut pairs = HashMap::default();
    if !table.methods.is_empty() {
        // A super load that stays a runtime call may return a bound method
        // and the null sentinel (an unprepared namespace takes the generic
        // `super` path), which a direct call cannot take. Its pair is
        // admitted only when the load becomes the function cell's read.
        let uses = (!table.supers.is_empty()).then(|| super::dce::build_use_counts(func));
        let (names, blocks) = func.block_entries_mut_with_names();
        for (block, body) in blocks {
            for (index, op) in body.ops.iter_mut().enumerate() {
                let Some((pair, receiver, lookup)) = method_load(op, names) else {
                    continue;
                };
                let Some(&TirType::Class(class)) = exact.get(&receiver) else {
                    continue;
                };
                let scoped = table.scope_lookup(lookup, names);
                let selected = match scoped
                    .and_then(|key| table.candidates(key))
                    .and_then(|m| m.entry(class))
                {
                    // `exact_members` already names a refused super lookup.
                    None if matches!(lookup, Lookup::Super(..)) => continue,
                    None => {
                        Err(scoped.map_or(Refusal::NotPublished, |key| table.refusal(key, class)))
                    }
                    Some(entry) if matches!(lookup, Lookup::Own(_)) => Ok(entry),
                    Some(_)
                        if !uses.as_ref().is_some_and(|uses| {
                            uses.get(&pair.0) == Some(&1) && uses.get(&pair.1) == Some(&1)
                        }) =>
                    {
                        Err(Refusal::PairShared)
                    }
                    Some(entry)
                        if entry.cell.is_some()
                            || entry
                                .maker
                                .as_ref()
                                .is_some_and(|maker| cells.request(maker).is_some()) =>
                    {
                        Ok(entry)
                    }
                    Some(_) => Err(Refusal::NoCellStorage),
                };
                match selected {
                    Ok(entry) => {
                        pairs.insert(pair, entry);
                        if !op.proven_target() {
                            op.set_proven_target(true);
                            rewritten += 1;
                        }
                    }
                    Err(reason) => refused.push(RefusedLoad {
                        block,
                        index,
                        lookup: lookup.describe(names),
                        receiver: Some(class),
                        reason,
                    }),
                }
            }
        }
    }
    let mut cell_reads = HashMap::default();
    let (names, blocks) = func.block_entries_mut_with_names();
    for (block_id, block) in blocks {
        for (index, op) in block.ops.iter_mut().enumerate() {
            if let Some((pair, args)) = method_call(op)
                && let Some(entry) = pairs.get(&pair)
                && entry.arity == args.len() + 1
            {
                // Keep the captured operands. The direct entry uses the live
                // function object's globals and closure.
                if entry.cell.is_some() || entry.maker.is_some() {
                    cell_reads.insert(pair, *entry);
                }
                let callee = match targets.get(&(block_id, index)) {
                    Some(&(origin, clone)) if origin == entry.callee => {
                        specialized += 1;
                        clone
                    }
                    _ => entry.callee,
                };
                op.opcode = OpCode::Call;
                op.origin = Some(OpKind::CallGuarded);
                op.callee = Some(callee);
                op.set_method_site(None);
                op.set_proven_target(true);
                rewritten += 1;
                continue;
            }
            let Some((field_op, discard_layout)) = field_rewrite(op) else {
                continue;
            };
            let Some(TirType::Class(class)) = exact.get(&op.operands[0]) else {
                continue;
            };
            let Some(name) = op.name_id().and_then(|name| table.scope_name(name, names)) else {
                continue;
            };
            let Some(&offset) = table.fields.get(class).and_then(|slots| slots.get(&name)) else {
                continue;
            };
            if discard_layout {
                op.operands.remove(1);
            }
            op.origin = Some(field_op);
            op.set_simple_ir_var(None);
            op.set_field_offset(offset);
            let mut routing = op.routing().clone();
            routing.class_definition = None;
            op.set_routing(routing);
            rewritten += 1;
        }
    }
    (
        rewritten + replace_cell_loads(func, &cell_reads, cells, table.names()),
        specialized,
    )
}

fn replace_cell_loads(
    func: &mut TirFunction,
    reads: &HashMap<(ValueId, ValueId), &MethodEntry>,
    cells: &mut CellRequests,
    cell_names: &molt_ir::tir::names::TirNameInterner,
) -> usize {
    if reads.is_empty() {
        return 0;
    }
    let uses = super::dce::build_use_counts(func);
    let mut count = 0;
    let mut blocks: Vec<_> = func.block_ids().collect();
    blocks.sort_unstable();
    for block in blocks {
        let ops = std::mem::take(&mut func.block_mut(block).ops);
        let mut result = Vec::with_capacity(ops.len());
        for op in ops {
            if let Some(((callable, bound_self), receiver, _)) = method_load(&op, func.names())
                && let Some(entry) = reads.get(&(callable, bound_self))
                // Retain the pair protocol for builders, phi edges, and
                // any additional consumer which still needs the loaded pair.
                && uses.get(&callable) == Some(&1)
                && uses.get(&bound_self) == Some(&1)
                && let Some(slot) = entry.cell.map(|slot| {
                    slot.map_module(|name| func.intern_name(cell_names.resolve(*name)))
                }).or_else(|| {
                    cells.request(entry.maker.as_ref()?).map(|slot| {
                        slot.map_module(|name| func.intern_name(name))
                    })
                })
            {
                let view = func.fresh_value();
                func.value_types.insert(view, TirType::DynBox);
                let mut load = TirOp::new(OpCode::StaticCellLoad, vec![], vec![view]);
                load.set_global_slot(Some(slot));
                load.inherit_source_from(&op);
                result.push(load);
                // LOAD_METHOD acquired two owned references before any
                // argument ran. A cell read is borrowed; retain it and the
                // original receiver at exactly that point.
                for (from, to) in [(view, callable), (receiver, bound_self)] {
                    let mut alias = TirOp::new(OpCode::Copy, vec![from], vec![to])
                        .with_origin(OpKind::BindingAlias);
                    alias.inherit_source_from(&op);
                    result.push(alias);
                }
                count += 1;
            } else {
                result.push(op);
            }
        }
        func.block_mut(block).ops = result;
    }
    count
}
