//! Per-class release observability (design 79, "Facts this design needs", 1).
//!
//! Releasing an instance of class `C` can be observed when `C` or a class on
//! its MRO defines `__del__`, when the program can form a weak reference to an
//! instance of `C`, or when the program reaches a global lifetime observer.
//! The frontend proves the first for every planned allocation: inline
//! construction refuses a class whose MRO resolves `__del__` and requires a
//! closed class namespace, so no code adds one later (`classes.py`,
//! `_class_constructor_refusal`). The runtime manifest declares the other two
//! per entry (`# release-observer:`, projected as
//! `RuntimeFn::release_observer`). This module pass reads every operation that
//! names such an entry: a direct call whose weakly referenced operands are
//! instances of known classes makes only those classes observable; any other
//! reference, and any global lifetime observer, makes every class observable.
//! Code the module cannot see may name any entry: an extern row makes every
//! class observable, and so does a module whose initializer has no body here,
//! unless the backend scanned the shared stdlib document compiled outside
//! this module (`ModuleRegistryIR::partition_release_scan`,
//! [`partition_observers`]) before the partition split off. The scan
//! quantifies over every body of that document, which is closed under static
//! callees, so it covers each extern row that declares one of its bodies; an
//! extern row it does not cover still refuses. Each refusal names the site
//! that caused it.
//!
//! Releasing an instance also releases what its fields hold. The type flow's
//! field facts (design 78, 3.3) give the exact type of every value each field
//! of a class holds; a class is quiet when each field holds an exact builtin
//! scalar, which owns no finalizer, or an instance of a quiet class (the
//! greatest fixed point, so a class may hold its own instances).
//!
//! The result is recorded once, on each planned allocation of a quiet class
//! (`TirOp::has_proof(ProofKind::ReleaseUnobservable)`), and every consumer reads it from there:
//! M2.1's binding releases and the fresh-store analysis.

use crate::tir::op_kinds_generated::ProofKind;
use molt_ir::deterministic_hash::{HashMap, HashSet};
use molt_ir::function_table::FunctionRowKind;
use molt_ir::runtime_fn_generated::{RuntimeFn, RuntimeReleaseObserver};
use molt_ir::{
    ClassId, FunctionIR, ModuleRegistryIR, PartitionReleaseObservers, PartitionReleaseScan,
};

use crate::tir::function::{ModuleReach, TirFunction, TirModule};
use crate::tir::ops::{FreshContainer, OpCode, TirOp};
use crate::tir::types::TirType;
use crate::tir::values::ValueId;

use super::type_flow::{ClassFields, FieldRefusal};

/// Why releasing an instance can be observed.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ReleaseRefusal {
    /// An operation names a runtime entry that observes releases.
    Observer {
        function: String,
        runtime: RuntimeFn,
    },
    /// The module cannot see a function's body.
    ExternFunction { symbol: String },
    /// The module cannot see a module initializer's body.
    UnseenModule { module: String },
    /// Any program can link the module.
    OpenModule,
}

impl std::fmt::Display for ReleaseRefusal {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Observer { function, runtime } => {
                write!(f, "{function} names {}", runtime.symbol())
            }
            Self::ExternFunction { symbol } => write!(f, "extern function {symbol} is not visible"),
            Self::UnseenModule { module } => {
                write!(f, "module {module} initializes outside this module")
            }
            Self::OpenModule => f.write_str("a program that links this module can observe it"),
        }
    }
}

/// Which classes' releases the closed program can observe.
#[derive(Debug, Default)]
pub struct ReleaseObservability {
    every_class: Option<ReleaseRefusal>,
    classes: HashMap<ClassId, ReleaseRefusal>,
}

impl ReleaseObservability {
    /// Why releasing an instance of `class` can be observed, or `None`.
    pub fn refusal(&self, class: ClassId) -> Option<&ReleaseRefusal> {
        self.every_class
            .as_ref()
            .or_else(|| self.classes.get(&class))
    }

    fn refuse_all(&mut self, refusal: ReleaseRefusal) {
        self.every_class.get_or_insert(refusal);
    }
}

/// The class statement a planned allocation instantiates.
fn allocation_class(op: &TirOp) -> Option<ClassId> {
    if op.opcode != OpCode::ObjectAllocPlanned {
        return None;
    }
    op.routing()
        .class_definition
        .as_ref()
        .map(|definition| definition.id())
}

/// Each value's planned allocation class, through identity forwarding.
fn value_classes(func: &TirFunction) -> HashMap<ValueId, ClassId> {
    let object_of = super::value_identity::build_forwarding_map(
        func,
        super::value_identity::forwarded_python_value_source,
    );
    let mut allocated = HashMap::default();
    for op in func.blocks().flat_map(|block| &block.ops) {
        if let (Some(class), [result]) = (allocation_class(op), op.results.as_slice()) {
            allocated.insert(*result, class);
        }
    }
    let mut classes = allocated.clone();
    for (&value, root) in &object_of {
        if let Some(&class) = allocated.get(root) {
            classes.insert(value, class);
        }
    }
    classes
}

/// What the shared stdlib document can observe, over all its bodies: the
/// first one that names a release-observer entry, or none. An operand's class
/// is not known here, so any observer counts.
pub fn partition_observers(functions: &[FunctionIR]) -> PartitionReleaseObservers {
    for function in functions {
        for op in &function.ops {
            if let Some(runtime) = op.runtime
                && runtime.release_observer().is_some()
            {
                return PartitionReleaseObservers::Named {
                    function: function.name.clone(),
                    runtime,
                };
            }
        }
    }
    PartitionReleaseObservers::Unobserved
}

/// Read every release observer the module names. `registry`: the program's
/// module registry, when the build has one.
pub fn analyze(module: &TirModule, registry: Option<&ModuleRegistryIR>) -> ReleaseObservability {
    let mut facts = ReleaseObservability::default();
    if module.reach == ModuleReach::Open {
        facts.refuse_all(ReleaseRefusal::OpenModule);
    }
    let scan = registry.and_then(|registry| registry.partition_release_scan.as_ref());
    if let Some(scan) = scan {
        scan.verify(&module.table);
    }
    // An observer anywhere in the partition reaches every class: name it,
    // not the extern rows that call into it. Its linker symbol names it here
    // because a function ID of the stdlib document means nothing in this one.
    if let Some(PartitionReleaseScan {
        observers: PartitionReleaseObservers::Named { function, runtime },
        ..
    }) = scan
    {
        facts.refuse_all(ReleaseRefusal::Observer {
            function: function.clone(),
            runtime: *runtime,
        });
    }
    for id in module.table.ids() {
        if module.table.kind(id) == FunctionRowKind::Extern
            && !scan.is_some_and(|scan| scan.covered.contains(id))
        {
            facts.refuse_all(ReleaseRefusal::ExternFunction {
                symbol: module.table.symbol(id).to_owned(),
            });
        }
    }
    match (registry, scan) {
        (None, _) | (Some(_), Some(_)) => {}
        (Some(registry), None) => {
            let bodies: HashSet<&str> = module.functions.iter().map(|f| f.name.as_str()).collect();
            for row in &registry.rows {
                if let Some(init) = &row.init_symbol
                    && !bodies.contains(init.as_str())
                {
                    facts.refuse_all(ReleaseRefusal::UnseenModule {
                        module: row.name.clone(),
                    });
                }
            }
        }
    }
    for func in &module.functions {
        let mut classes: Option<HashMap<ValueId, ClassId>> = None;
        for op in func.blocks().flat_map(|block| &block.ops) {
            let Some(runtime) = op.runtime else {
                continue;
            };
            let Some(observer) = runtime.release_observer() else {
                continue;
            };
            let refusal = ReleaseRefusal::Observer {
                function: func.name.clone(),
                runtime,
            };
            // A direct call passes the entry's parameters in order; any other
            // reference publishes the entry as a value.
            let direct = matches!(op.opcode, OpCode::Call | OpCode::CallRuntime)
                && op.operands.len() == runtime.params();
            match observer {
                RuntimeReleaseObserver::WeakReference(operands)
                    if direct && !operands.is_empty() =>
                {
                    let classes = classes.get_or_insert_with(|| value_classes(func));
                    for &index in operands {
                        match classes.get(&op.operands[usize::from(index)]) {
                            Some(&class) => {
                                facts
                                    .classes
                                    .entry(class)
                                    .or_insert_with(|| refusal.clone());
                            }
                            None => facts.refuse_all(refusal.clone()),
                        }
                    }
                }
                RuntimeReleaseObserver::WeakReference(_)
                | RuntimeReleaseObserver::GlobalLifetimes => facts.refuse_all(refusal),
            }
        }
    }
    facts
}

/// What [`run`] recorded.
#[derive(Debug, Default)]
pub struct ReleaseObservabilityOutcome {
    /// Planned allocations now marked release-unobservable.
    pub marked: usize,
    /// Bodies acquiring one or more release proofs during this run.
    pub(crate) written: molt_ir::FunctionSet,
    /// One line per planned allocation left observable, naming why.
    pub refusals: Vec<String>,
}

#[derive(Debug)]
enum QuietClassRefusal<'a> {
    ReleaseObserved(&'a ReleaseRefusal),
    FieldUnknown(&'a FieldRefusal),
    HoldsObservableClass,
    HoldsInexactValue,
}

impl std::fmt::Display for QuietClassRefusal<'_> {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::ReleaseObserved(reason) => reason.fmt(f),
            Self::FieldUnknown(reason) => write!(f, "a field keeps no fact: {reason}"),
            Self::HoldsObservableClass => {
                f.write_str("a field holds an instance of an observable class")
            }
            Self::HoldsInexactValue => {
                f.write_str("a field holds a value of no exact builtin type")
            }
        }
    }
}

/// The classes whose release no code observes, or why each other one is
/// observable: no observer names it and every field holds an exact builtin
/// scalar or an instance of such a class (greatest fixed point).
fn quiet_classes<'a>(
    facts: &'a ReleaseObservability,
    class_fields: &'a ClassFields,
) -> HashMap<ClassId, Result<(), QuietClassRefusal<'a>>> {
    let mut verdicts: HashMap<ClassId, _> = class_fields
        .iter()
        .map(|(&class, fields)| {
            let verdict = match (facts.refusal(class), fields) {
                (Some(refusal), _) => Err(QuietClassRefusal::ReleaseObserved(refusal)),
                (None, Err(reason)) => Err(QuietClassRefusal::FieldUnknown(reason)),
                (None, Ok(_)) => Ok(()),
            };
            (class, verdict)
        })
        .collect();
    loop {
        let mut refuted = Vec::new();
        for (&class, fields) in class_fields {
            let (Some(Ok(())), Ok(fields)) = (verdicts.get(&class), fields) else {
                continue;
            };
            let held = fields.iter().flatten().find_map(|ty| match ty {
                TirType::Class(held) if verdicts.get(held).is_some_and(Result::is_ok) => None,
                TirType::Class(_) => Some(QuietClassRefusal::HoldsObservableClass),
                TirType::I64
                | TirType::BigInt
                | TirType::Bool
                | TirType::F64
                | TirType::Str
                | TirType::None => None,
                _ => Some(QuietClassRefusal::HoldsInexactValue),
            });
            if let Some(reason) = held {
                refuted.push((class, reason));
            }
        }
        if refuted.is_empty() {
            return verdicts;
        }
        for (class, reason) in refuted {
            verdicts.insert(class, Err(reason));
        }
    }
}

/// Record the fact on every planned allocation of a quiet class.
pub fn run(
    module: &mut TirModule,
    registry: Option<&ModuleRegistryIR>,
    class_fields: &ClassFields,
) -> ReleaseObservabilityOutcome {
    let facts = analyze(module, registry);
    let verdicts = quiet_classes(&facts, class_fields);
    let mut outcome = ReleaseObservabilityOutcome::default();
    for (&id, func) in module.ids.iter().zip(&mut module.functions) {
        let (function_name, blocks) = func.blocks_mut_with_name();
        for op in blocks.flat_map(|block| &mut block.ops) {
            let Some(class) = allocation_class(op) else {
                continue;
            };
            if op.has_proof(ProofKind::ReleaseUnobservable) {
                continue;
            }
            if super::escape_analysis::op_result_defines_del(op) {
                outcome
                    .refusals
                    .push(format!("{}: the class defines __del__", function_name));
                continue;
            }
            match verdicts.get(&class) {
                Some(Ok(())) => {
                    op.mark_proof(ProofKind::ReleaseUnobservable);
                    outcome.marked += 1;
                    outcome.written.insert(id);
                }
                Some(Err(reason)) => outcome
                    .refusals
                    .push(format!("{}: {reason}", function_name)),
                None => outcome.refusals.push(format!(
                    "{}: the class statement records no fields",
                    function_name
                )),
            }
        }
    }
    // A tuple or dict cannot be weakly referenced, so only a global
    // lifetime observer makes its release observable.
    if let Some(refusal) = &facts.every_class {
        let externs = module
            .table
            .ids()
            .filter(|&id| module.table.kind(id) == FunctionRowKind::Extern)
            .count();
        let scan = match registry.map(|registry| &registry.partition_release_scan) {
            None => "no registry",
            Some(None) => "no partition scan",
            Some(Some(scan)) => match scan.observers {
                PartitionReleaseObservers::Unobserved => "partition scan: unobserved",
                PartitionReleaseObservers::Named { .. } => "partition scan: observed",
            },
        };
        outcome.refusals.push(format!(
            "fresh tuples and dicts: {refusal} ({externs} extern row(s); {scan})"
        ));
    } else {
        for (&id, func) in module.ids.iter().zip(&mut module.functions) {
            let marked = mark_quiet_containers(func);
            outcome.marked += marked;
            if marked > 0 {
                outcome.written.insert(id);
            }
        }
    }
    outcome
}

#[cfg(test)]
mod provenance_tests {
    use super::*;
    use molt_ir::ir::{FunctionIR, OpIR};

    #[test]
    fn a_new_external_observer_changes_the_release_answer_without_editing_its_reader() {
        let source = FunctionIR {
            name: "reader".into(),
            return_abi: molt_ir::FunctionReturnAbi::Value,
            ops: vec![
                OpIR {
                    out: Some("tuple".into()),
                    ..OpIR::new(molt_ir::OpKind::TupleNew)
                },
                OpIR {
                    args: Some(vec!["tuple".into()]),
                    ..OpIR::new(molt_ir::OpKind::Ret)
                },
            ],
            ..Default::default()
        };
        let body = crate::tir::lower_from_simple::lower_to_tir(&Default::default(), &source);
        let reader = molt_ir::FunctionId::from_index(0);
        let mut closed = TirModule::with_own_table("closed", vec![body.clone()]);
        let outcome = run(&mut closed, None, &Default::default());
        assert_eq!(outcome.marked, 1);
        assert_eq!(outcome.written.iter().collect::<Vec<_>>(), [reader]);

        let table = molt_ir::FunctionTable::from_rows([
            ("reader", FunctionRowKind::Body),
            ("observer", FunctionRowKind::Extern),
        ]);
        let mut open = TirModule::from_document("open", table, vec![(reader, body)]);
        let outcome = run(&mut open, None, &Default::default());
        assert_eq!(outcome.marked, 0);
        assert!(outcome.written.is_empty());
    }
}

/// Mark every fresh tuple and dict of `func` whose release runs no code:
/// each item, key and value releases no code (an exact builtin scalar or a
/// quiet object), and each dict key hashes and compares without code. A
/// tuple of quiet tuples is quiet too (a fixed point). Returns how many.
fn mark_quiet_containers(func: &mut TirFunction) -> usize {
    let mut marked = 0;
    loop {
        let quiet = release_unobservable_instances(func);
        let types = &func.value_types;
        let mut found: Vec<(crate::tir::blocks::BlockId, usize)> = Vec::new();
        for (bid, block) in func.block_entries() {
            for (index, op) in block.ops.iter().enumerate() {
                if !op.has_proof(ProofKind::ReleaseUnobservable)
                    && container_release_runs_no_code(op, types, &quiet)
                {
                    found.push((bid, index));
                }
            }
        }
        if found.is_empty() {
            return marked;
        }
        marked += found.len();
        for (bid, index) in found {
            func.get_block_mut(bid).expect("found block").ops[index]
                .mark_proof(ProofKind::ReleaseUnobservable);
        }
    }
}

/// Whether `op` is a fresh tuple or dict whose release runs no code: each
/// item, key and value releases no code, and each key hashes and compares
/// without code. A set is never marked.
fn container_release_runs_no_code(
    op: &TirOp,
    types: &HashMap<ValueId, TirType>,
    quiet: &HashSet<ValueId>,
) -> bool {
    let releases = |value: &ValueId| release_runs_no_code(types, quiet, *value);
    match op.fresh_container() {
        Some(FreshContainer::Tuple(items)) => items.iter().all(releases),
        Some(FreshContainer::Dict(pairs)) => {
            pairs.iter().all(releases)
                && pairs.iter().step_by(2).all(|key| {
                    types.get(key).is_some_and(|ty| {
                        crate::tir::op_semantics::hashes_without_code(ty.semantic_type())
                    })
                })
        }
        Some(FreshContainer::Set(_)) | None => false,
    }
}

/// Why an allocation in `func` carries no `ReleaseUnobservable` proof, read
/// from the facts at this point of the pipeline. Only the partial-escape
/// trace reads it.
pub(crate) fn unproven_release_cause(func: &TirFunction, op: &TirOp) -> &'static str {
    if allocation_class(op).is_some() {
        return "a field of the class keeps no quiet fact";
    }
    match op.fresh_container() {
        Some(FreshContainer::Set(_)) => "sets are never marked",
        Some(_) => {
            let quiet = release_unobservable_instances(func);
            if container_release_runs_no_code(op, &func.value_types, &quiet) {
                "the marking rule accepts it now: it was created or typed after marking"
            } else {
                "an element's type does not prove a quiet release"
            }
        }
        None => "not a fresh container or class allocation",
    }
}

/// Whether releasing any value of exact type `ty` runs no code: an exact
/// builtin scalar, or a join of them, owns no finalizer. An exact class type
/// alone proves nothing: its fields may hold a finalizer. Effect classifiers
/// that see only types read this; a quiet instance's release carries the
/// callback-free proof instead ([`prove_quiet_releases`]).
pub(crate) fn type_releases_no_code(ty: &TirType) -> bool {
    match ty.semantic_type() {
        TirType::I64
        | TirType::BigInt
        | TirType::Bool
        | TirType::F64
        | TirType::Str
        | TirType::None => true,
        // A join of builtin scalars (`with_builtin_scalar_joins`).
        TirType::Union(members) => members.iter().all(type_releases_no_code),
        _ => false,
    }
}

/// Whether releasing `value` runs no code: its exact type releases no code
/// ([`type_releases_no_code`]), or it holds a quiet instance (`quiet`, from
/// [`release_unobservable_instances`]).
pub(crate) fn release_runs_no_code(
    types: &HashMap<ValueId, TirType>,
    quiet: &HashSet<ValueId>,
    value: ValueId,
) -> bool {
    quiet.contains(&value) || types.get(&value).is_some_and(type_releases_no_code)
}

/// The values of `func` that hold an instance whose release is unobservable,
/// or `None`: identity forwarding (copies and home-store views) and block
/// parameters every edge of which passes such a value or `None` (an optimistic
/// join, as `with_builtin_scalar_joins` admits builtin scalars). A carried
/// home binding is such a parameter (design 79, part 3).
pub(crate) fn release_unobservable_instances(func: &TirFunction) -> HashSet<ValueId> {
    let mut quiet = HashSet::default();
    let mut nones = HashSet::default();
    for op in func.blocks().flat_map(|block| &block.ops) {
        if let [result] = op.results.as_slice() {
            if op.has_proof(ProofKind::ReleaseUnobservable) {
                quiet.insert(*result);
            } else if op.opcode == OpCode::ConstNone {
                nones.insert(*result);
            }
        }
    }
    if quiet.is_empty() {
        return quiet;
    }
    let object_of = super::value_identity::build_forwarding_map(
        func,
        super::value_identity::forwarded_python_value_source,
    );
    let root = |value: ValueId| super::value_identity::resolve_copy(&object_of, value);
    // Every block parameter's incoming arguments, by root.
    let mut inputs: HashMap<ValueId, Vec<ValueId>> = HashMap::default();
    for block in func.blocks() {
        block.terminator.for_each_edge(|target, args| {
            if let Some(params) = func.get_block(target).map(|t| &t.args) {
                for (param, &arg) in params.iter().zip(args) {
                    inputs.entry(param.id).or_default().push(root(arg));
                }
            }
        });
    }
    // A handler's parameters arrive on exception edges too: never admitted.
    let handlers = crate::tir::type_refine::handler_entry_blocks(func);
    let mut joins: HashSet<ValueId> = func
        .blocks()
        .filter(|block| !handlers.contains(&block.id))
        .flat_map(|block| block.args.iter().map(|arg| arg.id))
        .filter(|param| inputs.contains_key(param))
        .collect();
    loop {
        let refuted: Vec<ValueId> = joins
            .iter()
            .copied()
            .filter(|join| {
                !inputs[join].iter().all(|input| {
                    input == join
                        || quiet.contains(input)
                        || nones.contains(input)
                        || joins.contains(input)
                })
            })
            .collect();
        if refuted.is_empty() {
            break;
        }
        for join in refuted {
            joins.remove(&join);
        }
    }
    // A join of `None`s alone holds no instance; it is a builtin scalar.
    quiet.extend(joins.into_iter().filter(|join| {
        inputs[join]
            .iter()
            .any(|input| !nones.contains(input) && input != join)
    }));
    let mut values = quiet.clone();
    values.extend(
        object_of
            .iter()
            .filter(|(_, source)| quiet.contains(source))
            .map(|(&value, _)| value),
    );
    values
}

/// Record the callback-free proof on every reference-count release of a
/// value whose release runs no code (`release_runs_no_code`), after drop
/// insertion placed them: a frame observer cannot run there, so a lazy home
/// need not be current (design 79, part 3).
pub fn prove_quiet_releases(func: &mut TirFunction) -> super::PassStats {
    let mut stats = super::PassStats::default();
    let quiet = release_unobservable_instances(func);
    if quiet.is_empty() {
        return stats;
    }
    use crate::tir::op_kinds_generated::{
        ExplicitReleaseOperands, opcode_explicit_release_operands_table,
    };
    let types = crate::tir::type_refine::extract_exact_scalar_map(func);
    for op in func.blocks_mut().flat_map(|block| &mut block.ops) {
        if op.has_proof(ProofKind::CallbackFree) || op.is_async_work_poll() {
            continue;
        }
        let quiet_release = |value: &ValueId| release_runs_no_code(&types, &quiet, *value);
        let proven = match opcode_explicit_release_operands_table(op.opcode, op.operands.len()) {
            ExplicitReleaseOperands::None => false,
            ExplicitReleaseOperands::All => {
                !op.operands.is_empty() && op.operands.iter().all(quiet_release)
            }
            ExplicitReleaseOperands::One(index) => {
                op.operands.get(index).is_some_and(quiet_release)
            }
        };
        // Only an op whose sole callback is that release is callback-free.
        if proven && op.opcode == OpCode::DecRef {
            op.mark_proof(ProofKind::CallbackFree);
            stats.attrs_changed += 1;
        }
    }
    stats
}

#[cfg(test)]
mod tests;
