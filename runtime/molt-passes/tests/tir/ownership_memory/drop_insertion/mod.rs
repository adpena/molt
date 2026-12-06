pub(super) use molt_ir::deterministic_hash::HashSet;

pub(super) use molt_ir::ParameterCustody;
pub(super) use molt_passes::tir::analysis::AnalysisManager;
pub(super) use molt_passes::tir::blocks::{BlockId, LoopRole, Terminator, TirBlock};
pub(super) use molt_passes::tir::function::TirFunction;
pub(super) use molt_passes::tir::ops::{AttrDict, AttrValue, Dialect, OpCode, TirOp};
pub(super) use molt_passes::tir::passes::drop_insertion::{
    DROP_INSERTED_ATTR, EXCEPTION_REGION_DROPS_INSERTED_ATTR, run,
};
pub(super) use molt_passes::tir::passes::liveness::TirLiveness;
pub(super) use molt_passes::tir::types::TirType;
pub(super) use molt_passes::tir::values::{TirValue, ValueId};

use molt_passes::tir::op_kinds_generated::{
    copy_kind_mints_owned_alias_ref_table, kind_consumed_operand_table,
};

pub(super) fn op(opcode: OpCode, operands: Vec<ValueId>, results: Vec<ValueId>) -> TirOp {
    let mut op = TirOp {
        origin: None,
        runtime: None,
        callee: None,
        dialect: Dialect::Molt,
        opcode,
        operands,
        results,
        attrs: AttrDict::default(),
        source_span: None,
    };
    // Every lifted check names its edge kind (HF-764). A fixture's check
    // observes the operation in front of it: an Origin edge.
    if opcode == OpCode::CheckException {
        op.set_exception_edge_kind(molt_passes::tir::op_kinds_generated::ExceptionEdgeKind::Origin);
    }
    op
}

pub(super) fn const_str(result: ValueId) -> TirOp {
    let mut attrs = AttrDict::default();
    attrs.insert("s_value".into(), AttrValue::Str("x".into()));
    TirOp {
        origin: None,
        runtime: None,
        callee: None,
        dialect: Dialect::Molt,
        opcode: OpCode::ConstStr,
        operands: vec![],
        results: vec![result],
        attrs,
        source_span: None,
    }
}

pub(super) fn finalizer_object(result: ValueId) -> TirOp {
    let mut attrs = AttrDict::default();
    attrs.insert("defines_del".into(), AttrValue::Bool(true));
    attrs.insert(
        "class_definition".into(),
        AttrValue::Str("class:test:Fixture".into()),
    );
    TirOp {
        origin: None,
        runtime: None,
        callee: None,
        dialect: Dialect::Molt,
        opcode: OpCode::ObjectNewBound,
        operands: vec![],
        results: vec![result],
        attrs,
        source_span: None,
    }
}

/// A direct external fixture call. Its target is separate from its arguments;
/// naming it grants no purity, intrinsic identity, or primitive result fact.
pub(super) fn owned_string(result: ValueId) -> TirOp {
    named_call("fixture_new_string", vec![], vec![result])
}

pub(super) fn named_call(target: &str, operands: Vec<ValueId>, results: Vec<ValueId>) -> TirOp {
    assert!(!target.is_empty(), "a direct fixture call needs a target");
    let mut call = op(OpCode::Call, operands, results);
    call.attrs
        .insert("s_value".into(), AttrValue::Str(target.into()));
    call
}

/// Source-call custody is instruction data; method spellings retain their
/// generated opcode instead of pretending every source call is a plain Call.
pub(super) fn source_call(
    kind: molt_ir::OpKind,
    target: Option<&str>,
    operands: Vec<ValueId>,
    results: Vec<ValueId>,
    custody: &[ParameterCustody],
) -> TirOp {
    use molt_passes::tir::op_kinds_generated::{
        SimpleIrCallTargetRole, kind_is_source_call, kind_to_opcode_table,
        simpleir_call_target_role,
    };
    assert!(kind_is_source_call(kind));
    let mut call = match simpleir_call_target_role(kind) {
        Some(
            SimpleIrCallTargetRole::InternalRequired | SimpleIrCallTargetRole::ExternalOrRuntime,
        ) => named_call(
            target.expect("a direct source call needs its symbol"),
            operands,
            results,
        ),
        _ => {
            assert!(
                target.is_none(),
                "a dynamic source call takes its target from operands"
            );
            assert!(
                !operands.is_empty(),
                "a dynamic source call needs its callable or receiver"
            );
            op(
                kind_to_opcode_table(kind).expect("registered source call opcode"),
                operands,
                results,
            )
        }
    };
    call.origin = Some(kind);
    call.set_argument_custody(custody);
    call
}

pub(super) fn produce(result: ValueId) -> TirOp {
    named_call("fixture_produce_owned", vec![], vec![result])
}

pub(super) fn borrow(operands: Vec<ValueId>) -> TirOp {
    named_call("fixture_borrow_operands", operands, vec![])
}

/// An external source call adopts each argument. A real module call uses its
/// declared internal target instead, so document-level reference checks apply.
pub(super) fn transfer(operands: Vec<ValueId>) -> TirOp {
    let custody = vec![ParameterCustody::Transferred; operands.len()];
    source_call(
        molt_ir::OpKind::Call,
        Some("fixture_adopt_operands"),
        operands,
        vec![],
        &custody,
    )
}

pub(super) fn call_bind(callable: ValueId, builder: ValueId, results: Vec<ValueId>) -> TirOp {
    let mut call = op(OpCode::Call, vec![callable, builder], results);
    call.origin = Some(molt_ir::OpKind::CallBind);
    call
}

pub(super) fn finalizer_call(result: ValueId) -> TirOp {
    let mut call = produce(result);
    call.attrs
        .insert("defines_del".into(), AttrValue::Bool(true));
    call
}

pub(super) fn finalizer_call_bind(callable: ValueId, builder: ValueId, result: ValueId) -> TirOp {
    let mut call = call_bind(callable, builder, vec![result]);
    call.attrs
        .insert("defines_del".into(), AttrValue::Bool(true));
    call
}

pub(super) fn count_decrefs(func: &TirFunction) -> usize {
    func.blocks
        .values()
        .flat_map(|b| b.ops.iter())
        .filter(|o| o.opcode == OpCode::DecRef)
        .count()
}
pub(super) fn count_increfs(func: &TirFunction) -> usize {
    func.blocks
        .values()
        .flat_map(|b| b.ops.iter())
        .filter(|o| o.opcode == OpCode::IncRef)
        .count()
}

pub(super) fn original_copy(kind: molt_ir::OpKind, results: Vec<ValueId>) -> TirOp {
    let mut copy = op(OpCode::Copy, vec![], results);
    copy.origin = Some(kind);
    copy
}

pub(super) fn original_copy_with_operands(
    kind: molt_ir::OpKind,
    operands: Vec<ValueId>,
    results: Vec<ValueId>,
) -> TirOp {
    let mut copy = op(OpCode::Copy, operands, results);
    copy.origin = Some(kind);
    copy
}

/// A store that binds a Python name, which only `bound_local` establishes. A
/// bare `StoreVar` is a compiler slot (a phi transport, an accumulator), whose
/// value dies at its last use even when it may run a finalizer (HF-1054).
pub(super) fn python_local_store(operands: Vec<ValueId>, results: Vec<ValueId>) -> TirOp {
    let mut copy = original_copy_with_operands(molt_ir::OpKind::StoreVar, operands, results);
    copy.attrs
        .insert("bound_local".into(), AttrValue::Bool(true));
    copy
}

pub(super) fn original_store_var(var: &str, operand: ValueId, result: ValueId) -> TirOp {
    let mut copy =
        original_copy_with_operands(molt_ir::OpKind::StoreVar, vec![operand], vec![result]);
    copy.attrs.insert("_var".into(), AttrValue::Str(var.into()));
    copy
}

pub(super) fn try_start(label: i64) -> TirOp {
    let mut start = op(OpCode::TryStart, vec![], vec![]);
    start.attrs.insert("value".into(), AttrValue::Int(label));
    start
}

/// A real zero-operand observable primitive. `WarnStderr` requires an input.
pub(super) fn marker() -> TirOp {
    original_copy(molt_ir::OpKind::PrintNewline, vec![])
}

pub(super) fn is_observation(op: &TirOp) -> bool {
    op.opcode == OpCode::WarnStderr
        || (op.opcode == OpCode::Copy && op.origin == Some(molt_ir::OpKind::PrintNewline))
}

/// One ownership event along an executed path.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum Event {
    /// A diagnostic read or newline, standing for an observable statement.
    Marker,
    /// The last reference to an object, numbered in creation order, went away.
    Freed(usize),
}

#[derive(Clone, Copy)]
enum Binding {
    /// A raw scalar carrier.
    Raw,
    Object(usize),
}

/// Objects and reference counts along one executed path.
#[derive(Default)]
struct RcPath {
    bindings: molt_ir::deterministic_hash::HashMap<ValueId, Binding>,
    counts: Vec<Option<i64>>,
    /// What each frame home holds, by code slot.
    homes: std::collections::BTreeMap<i64, Binding>,
}

impl RcPath {
    fn create(&mut self) -> usize {
        self.counts.push(Some(1));
        self.counts.len() - 1
    }

    fn create_immortal(&mut self) -> usize {
        self.counts.push(None);
        self.counts.len() - 1
    }

    fn retain(&mut self, binding: Binding) {
        if let Binding::Object(object) = binding
            && let Some(count) = &mut self.counts[object]
        {
            *count += 1;
        }
    }

    /// The binding of a defined value whose object is still referenced.
    fn read(&self, value: ValueId) -> Result<Binding, String> {
        match self.bindings.get(&value) {
            None => Err(format!("{value:?} is undefined on this path")),
            Some(&Binding::Object(object))
                if self.counts[object].is_some_and(|count| count <= 0) =>
            {
                Err(format!("{value:?} names released object {object}"))
            }
            Some(&binding) => Ok(binding),
        }
    }

    /// Releases one reference to what `binding` names; a raw carrier holds none.
    fn release(&mut self, binding: Binding, events: &mut Vec<Event>) {
        if let Binding::Object(object) = binding
            && let Some(count) = &mut self.counts[object]
        {
            *count -= 1;
            if *count == 0 {
                events.push(Event::Freed(object));
            }
        }
    }

    /// Runs one frame home access, by the home kinds' runtime semantics.
    fn access_home(
        &mut self,
        access: HomeAccess,
        op: &TirOp,
        events: &mut Vec<Event>,
    ) -> Result<(), String> {
        if let HomeAccess::Exit = access {
            for held in std::mem::take(&mut self.homes).into_values() {
                self.release(held, events);
            }
            return Ok(());
        }
        let slot = match op.attrs.get("value") {
            Some(&AttrValue::Int(slot)) => slot,
            _ => return Err(format!("{op:?} names no home slot")),
        };
        let unbound = || format!("home {slot} is unbound at {op:?}");
        match access {
            HomeAccess::Store => {
                // The home takes the operand's reference, then releases what it
                // held; the result views the stored object.
                let &[operand] = op.operands.as_slice() else {
                    return Err(format!("{op:?} stores no single operand"));
                };
                let stored = self.read(operand)?;
                let displaced = self.homes.insert(slot, stored);
                for &result in &op.results {
                    self.bindings.insert(result, stored);
                }
                if let Some(displaced) = displaced {
                    self.release(displaced, events);
                }
            }
            HomeAccess::Load => {
                let held = *self.homes.get(&slot).ok_or_else(unbound)?;
                for &result in &op.results {
                    self.bindings.insert(result, held);
                }
            }
            HomeAccess::Take => {
                let held = self.homes.remove(&slot).ok_or_else(unbound)?;
                for &result in &op.results {
                    self.bindings.insert(result, held);
                }
            }
            HomeAccess::Clear => {
                let held = self.homes.remove(&slot).ok_or_else(unbound)?;
                self.release(held, events);
            }
            HomeAccess::Exit => unreachable!("handled above"),
        }
        Ok(())
    }
}

/// An access to a frame home (frame-slot custody), modelled by the spelling's
/// runtime semantics rather than by the pass's ownership facts.
#[derive(Clone, Copy)]
enum HomeAccess {
    /// `frame_home_store`, `frame_home_cell`, `frame_home_private_cell`.
    Store,
    /// `frame_home_load`.
    Load,
    /// `frame_home_take`.
    Take,
    /// `frame_home_clear`, a `del`.
    Clear,
    /// `trace_exit`: the frame's exit releases every home.
    Exit,
}

fn home_access(op: &TirOp) -> Option<HomeAccess> {
    if op.opcode != OpCode::Copy {
        return None;
    }
    let kind = op.origin?;
    match kind {
        molt_ir::OpKind::FrameHomeStore
        | molt_ir::OpKind::FrameHomeCell
        | molt_ir::OpKind::FrameHomePrivateCell => Some(HomeAccess::Store),
        molt_ir::OpKind::FrameHomeLoad => Some(HomeAccess::Load),
        molt_ir::OpKind::FrameHomeTake => Some(HomeAccess::Take),
        molt_ir::OpKind::FrameHomeClear => Some(HomeAccess::Clear),
        molt_ir::OpKind::TraceExit => Some(HomeAccess::Exit),
        _ => None,
    }
}

/// Reference-count model of one path through a drop-inserted function.
///
/// A borrowed parameter holds the caller's reference; a transferred one holds a
/// reference the function owns. Every other result names a new object holding
/// one reference, except that a single-operand `Copy`
/// names its operand's object (an owned alias with a reference of its own) and
/// a `Bool` or `I64` result is a raw carrier. Literal cells produce immortal
/// values, which ignore reference operations. Getter results are independent
/// owned references, as in the Python runtime ABI. RC operations, copies,
/// branch arguments and exception payloads move bits. `IncRef`/`DecRef` adjust
/// the object a value names. An op adopts the reference at each operand
/// position its typed custody or its generated consuming spelling declares: its
/// callee releases that reference before the op completes, whether or not a
/// later observation raises, and every operand the op borrows must survive the
/// release. A frame home owns what it holds, by the home spellings' runtime
/// semantics: a store takes its operand's reference into the home and then
/// releases what the home held, a load names what the home holds, a take moves
/// it out, a `del` releases it, and the frame's exit (`trace_exit`) releases
/// every home. A store's or a load's result is a view that holds no reference.
/// Block arguments name what their arc passes, and a raising observation binds
/// its handler's arguments to its operands. Reading an undefined value or a
/// released object, or an RC operation on a raw carrier, fails the path. At
/// `Return` every home must be empty, every object the path created or was
/// given must be released, except one the Return transfers, and every borrowed
/// parameter must still hold exactly the caller's reference.
///
/// `choices` decides each `CondBranch` (true takes `then`) and each
/// `CheckException` (true raises) in execution order. Once they run out,
/// branches take `else` and nothing raises. `state` selects the
/// `StateDispatch` case. `TryStart` registers its region and never transfers
/// control, as at runtime.
pub(super) fn execute(
    func: &TirFunction,
    state: i64,
    choices: &[bool],
) -> Result<Vec<Event>, String> {
    let labels: molt_ir::deterministic_hash::HashMap<i64, BlockId> = func
        .label_id_map
        .iter()
        .map(|(&block, &label)| (label, BlockId(block)))
        .collect();
    let mut path = RcPath::default();
    let mut parameters: Vec<usize> = Vec::new();
    let mut events = Vec::new();
    let mut choices = choices.iter().copied();
    let mut current = func.entry_block;
    for (position, parameter) in func.blocks[&current].args.iter().enumerate() {
        // These path fixtures supply concrete bool control inputs. They are
        // not allocated heap objects and must not renumber the RC oracle.
        // Other annotated parameter families still model unknown heap values.
        if parameter.ty == TirType::Bool {
            path.bindings.insert(parameter.id, Binding::Raw);
            continue;
        }
        let object = path.create();
        if func.parameter_custody(position) != ParameterCustody::Transferred {
            parameters.push(object);
        }
        path.bindings.insert(parameter.id, Binding::Object(object));
    }
    for _ in 0..10_000 {
        let body = &func.blocks[&current];
        let mut raised = None;
        for op in &body.ops {
            for &operand in &op.operands {
                path.read(operand)?;
            }
            if let Some(access) = home_access(op) {
                path.access_home(access, op, &mut events)?;
                continue;
            }
            if is_observation(op) {
                events.push(Event::Marker);
                continue;
            }
            match op.opcode {
                OpCode::IncRef | OpCode::DecRef => {
                    let binding @ Binding::Object(_) = path.read(op.operands[0])? else {
                        return Err(format!("{:?} of raw {:?}", op.opcode, op.operands[0]));
                    };
                    if op.opcode == OpCode::IncRef {
                        path.retain(binding);
                    } else {
                        path.release(binding, &mut events);
                    }
                }
                OpCode::TryStart => {}
                OpCode::CheckException => {
                    if choices.next().unwrap_or(false) {
                        let Some(AttrValue::Int(label)) = op.attrs.get("value") else {
                            return Err("observation without a handler label".into());
                        };
                        let handler = labels
                            .get(label)
                            .copied()
                            .ok_or_else(|| format!("unresolved handler label {label}"))?;
                        raised = Some((handler, op.operands.clone()));
                        break;
                    }
                }
                OpCode::Copy if op.operands.len() == 1 => {
                    let source = path.read(op.operands[0])?;
                    // An owned alias names the same object with a reference
                    // of its own, which its lowering retains.
                    let owned_alias = matches!(
                        op.origin,
                        Some(kind) if copy_kind_mints_owned_alias_ref_table(kind)
                    );
                    if owned_alias {
                        path.retain(source);
                    }
                    for &result in &op.results {
                        path.bindings.insert(result, source);
                    }
                }
                OpCode::ConstStr | OpCode::ConstBytes | OpCode::ConstBigInt => {
                    for &result in &op.results {
                        let object = path.create_immortal();
                        path.bindings.insert(result, Binding::Object(object));
                    }
                }
                _ => {
                    for &result in &op.results {
                        let binding = match func.value_types.get(&result) {
                            Some(TirType::Bool | TirType::I64) => Binding::Raw,
                            _ => Binding::Object(path.create()),
                        };
                        path.bindings.insert(result, binding);
                    }
                }
            }
            adopt(&mut path, &mut events, op)?;
        }
        let (target, args) = match raised {
            Some(transfer) => transfer,
            None => match &body.terminator {
                Terminator::Branch { target, args } => (*target, args.clone()),
                Terminator::CondBranch {
                    cond,
                    then_block,
                    then_args,
                    else_block,
                    else_args,
                } => {
                    path.read(*cond)?;
                    if choices.next().unwrap_or(false) {
                        (*then_block, then_args.clone())
                    } else {
                        (*else_block, else_args.clone())
                    }
                }
                Terminator::StateDispatch {
                    cases,
                    default,
                    default_args,
                } => cases
                    .iter()
                    .find(|(case, _, _)| *case == state)
                    .map(|(_, target, args)| (*target, args.clone()))
                    .unwrap_or_else(|| (*default, default_args.clone())),
                Terminator::Return { values } => {
                    if let Some(slot) = path.homes.keys().next() {
                        return Err(format!("home {slot} is still bound at Return"));
                    }
                    let mut returned = Vec::new();
                    for &value in values {
                        if let Binding::Object(object) = path.read(value)? {
                            returned.push(object);
                        }
                    }
                    for (object, &count) in path.counts.iter().enumerate() {
                        let Some(count) = count else { continue };
                        let expected = parameters.iter().filter(|&&owner| owner == object).count()
                            + returned.iter().filter(|&&owner| owner == object).count();
                        let expected = i64::try_from(expected).unwrap();
                        if count != expected {
                            return Err(format!(
                                "object {object} ends with {count} references, expected {expected}"
                            ));
                        }
                    }
                    return Ok(events);
                }
                other => return Err(format!("unsupported terminator {other:?}")),
            },
        };
        let incoming = args
            .iter()
            .map(|&value| path.read(value))
            .collect::<Result<Vec<_>, _>>()?;
        let entered = &func.blocks[&target];
        if entered.args.len() != incoming.len() {
            return Err(format!(
                "{target:?} binds {} arguments to {} values",
                entered.args.len(),
                incoming.len()
            ));
        }
        for (argument, binding) in entered.args.iter().zip(incoming) {
            path.bindings.insert(argument.id, binding);
        }
        current = target;
    }
    Err("the path does not return".into())
}

/// The references `op` adopts, at the operand positions its typed custody or
/// its generated consuming spelling declares, in operand order. The callee
/// releases each one before the op completes; a raw carrier holds none. Every
/// operand the op borrows must survive those releases.
fn adopt(path: &mut RcPath, events: &mut Vec<Event>, op: &TirOp) -> Result<(), String> {
    let consumed = match op.origin {
        Some(kind) => kind_consumed_operand_table(kind, op.operands.len()),
        _ => None,
    };
    let adopted: Vec<bool> = (0..op.operands.len())
        .map(|position| {
            consumed == Some(position)
                || op.operand_custody(position) == ParameterCustody::Transferred
        })
        .collect();
    if !adopted.contains(&true) {
        return Ok(());
    }
    for (&operand, _) in op
        .operands
        .iter()
        .zip(&adopted)
        .filter(|&(_, &adopts)| adopts)
    {
        let binding = path.read(operand)?;
        path.release(binding, events);
    }
    for (&operand, _) in op
        .operands
        .iter()
        .zip(&adopted)
        .filter(|&(_, &adopts)| !adopts)
    {
        path.read(operand)?;
    }
    Ok(())
}

/// Runs DropInsertion and checks that a second run inserts nothing more.
pub(super) fn insert(func: &mut TirFunction) {
    molt_passes::tir::verify::verify_function(func).unwrap_or_else(|errors| {
        panic!(
            "{}: invalid ownership fixture before DropInsertion: {errors:?}",
            func.name
        )
    });
    run(func, &mut AnalysisManager::new());
    let printed = molt_passes::tir::printer::print_function(func);
    run(func, &mut AnalysisManager::new());
    assert_eq!(
        molt_passes::tir::printer::print_function(func),
        printed,
        "{}: a second run must not insert again",
        func.name
    );
}

/// The ownership events along one path; a defect fails with the function.
pub(super) fn trace(func: &TirFunction, state: i64, choices: &[bool]) -> Vec<Event> {
    execute(func, state, choices).unwrap_or_else(|defect| {
        panic!(
            "{} along {choices:?}: {defect}\n{}",
            func.name,
            molt_passes::tir::printer::print_function(func)
        )
    })
}

mod activation;
mod call_custody;
mod core_rc;
mod equal_values;
mod exception_edges;
mod exception_regions;
mod frame_homes;
mod phi_transport;
mod point_availability;
mod python_lifetimes;
