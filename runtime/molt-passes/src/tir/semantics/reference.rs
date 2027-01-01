//! Reference execution for the differential corpus, tests and fuzzing.
//! The reference feature exposes document replay. A refusal is never an outcome because
//! two unsupported executions, even identical ones, cannot validate a rewrite.

use super::{ConstVal as Value, evaluate_builtin_call, evaluate_op, literal, truth};
use crate::tir::call_targets::static_call;
use crate::tir::module_phase::ModuleRows;
use crate::tir::op_kinds_generated::{
    ALL_OPCODES, SccpConstantSeedRule, opcode_canonical_kind_table,
    opcode_sccp_constant_seed_rule_table,
};
#[cfg(test)]
use crate::tir::pass_manager::{
    LoweringBoundary, PassBoundary, build_default_pipeline, lower_observed,
};
#[cfg(test)]
use crate::tir::passes::fast_path_expansion::guarded_targets;
#[cfg(test)]
use crate::tir::serialize::{parse_function_text, print_function_text};
use crate::tir::{
    BlockId, OpCode, TargetInfo, Terminator, TirFunction, TirModule, TirOp, TirType, ValueId,
};
#[cfg(test)]
use crate::tir::{IntRange, PassId};
#[cfg(test)]
use molt_codegen_abi::exception_layout::BuiltinExc;
use molt_ir::FunctionId;
use molt_ir::deterministic_hash::HashMap;
use molt_ir::runtime_fn_generated::{RuntimeFn, numeric_runtime_fn};
use molt_ir::tir::final_program::FinalBodies;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(in crate::tir) enum NumericFault {
    ZeroDivisor,
    NegativeShift,
}

#[cfg(test)]
impl NumericFault {
    fn exception(self) -> BuiltinExc {
        match self {
            Self::ZeroDivisor => BuiltinExc::ZeroDivisionError,
            Self::NegativeShift => BuiltinExc::ValueError,
        }
    }
}

/// Outcomes are disjoint from inability to execute. An unhandled Python
/// exception is observable even where no numeric result is produced.
#[derive(Debug, PartialEq)]
pub enum Completion<W, E> {
    Return(Vec<W>),
    Raised(E),
}

#[cfg(test)]
pub(in crate::tir) type Outcome = Completion<Value, NumericFault>;

/// Registers hold host handles, never interpreter-owned snapshots of objects.
/// Copying a register must preserve identity. The host owns isolation and
/// release of its handles on every exit, including refusal and fuel exhaustion.
pub trait ExecutionHost {
    type Word: Clone;
    type Exception;
    type Witness;

    /// Capture dynamic facts before an instruction can consume its inputs.
    /// Nested calls retain this witness with their suspended caller.
    fn begin_step(&self, op: &TirOp, args: &[Self::Word]) -> Result<Self::Witness, String>;
    fn finish_step(
        &self,
        op: &TirOp,
        witness: Self::Witness,
        result: Option<&Self::Word>,
        raised: bool,
    ) -> Result<(), String>;

    /// Control leaves a block by its terminator: it reads `passed` and binds
    /// `bound` to them, or returns them when `bound` is empty. A taken
    /// exception edge binds its handler's parameters without this call.
    fn transfer(
        &self,
        _passed: &[ValueId],
        _bound: &[crate::tir::values::TirValue],
    ) -> Result<(), String> {
        Ok(())
    }

    fn fuel_exhausted(&mut self) {}
    fn resume_state(&self) -> Result<i64, String> {
        Err("no suspended task".into())
    }

    /// The dynamic extent of an activation includes its nested calls.
    /// On refusal the host retires any outstanding activations on drop.
    /// Before drop placement, the caller has no explicit transfers.
    /// An already finalized callee still takes its declared owners.
    fn prepare_call(
        &mut self,
        _caller: &TirFunction,
        _callee: &TirFunction,
        _incoming: &mut [Self::Word],
    ) -> Result<(), String> {
        Ok(())
    }
    fn enter_activation(
        &mut self,
        _callable: Option<&Self::Word>,
        _args: &[Self::Word],
    ) -> Result<(), String> {
        Ok(())
    }
    fn closure(&mut self, _callable: &Self::Word) -> Result<Self::Word, String> {
        Err("this host has no closure objects".into())
    }

    fn copy_value(&mut self, _op: &TirOp, value: &Self::Word) -> Result<Self::Word, String> {
        Ok(value.clone())
    }
    /// Transfer results before the owning activation retires its homes.
    fn export_results(
        &mut self,
        _body: &TirFunction,
        _words: &mut [Self::Word],
    ) -> Result<(), String> {
        Ok(())
    }
    fn return_activation(&mut self) {}
    fn discard_result(&mut self, _word: Self::Word) -> Result<(), String> {
        Ok(())
    }

    /// On an unwind the physical result is not the logical result. The
    /// caller can inspect it only at the checked invocation boundary.
    fn unwind(&self) -> Result<(Self::Word, Self::Exception), String> {
        Err("host has no pending exception".into())
    }

    fn materialize(&mut self, op: &TirOp, rule: SccpConstantSeedRule)
    -> Result<Self::Word, String>;

    fn apply(
        &mut self,
        body: &TirFunction,
        op: &TirOp,
        args: &[Self::Word],
    ) -> Result<Effect<Self::Word, Self::Exception>, String>;

    fn predicate(&self, value: &Self::Word) -> Option<bool>;
    fn switch_key(&self, value: &Self::Word) -> Option<i64>;
}

/// Avoid allocating an operand-sized result vector for every scalar step.
/// A completed effect without a result is different from returning None.
pub enum Effect<W, E> {
    Done,
    One(W),
    Pair(W, W),
    Many(Vec<W>),
    Raised(E),
    /// The check took its exceptional edge. It may also bind a pending word.
    Taken(W),
}

/// Check actual operands independently of the optimizer's interval transfer.
/// An absent proof contributes no observation.
pub fn check_arithmetic<W>(
    op: &TirOp,
    args: &[W],
    integer: impl Fn(&W) -> Option<i64>,
) -> Result<bool, String> {
    use crate::tir::op_kinds_generated::ProofKind;
    use crate::tir::op_semantics::Arithmetic;
    if !op.has_proof(ProofKind::I64Exact) || op.opcode.arithmetic().is_none() {
        return Ok(false);
    }
    let [a, b] = args else {
        return Err(format!("invalid I64Exact arity on {:?}", op.opcode));
    };
    let (Some(a), Some(b)) = (integer(a), integer(b)) else {
        return Err(format!(
            "I64Exact lacks machine operands on {:?}",
            op.opcode
        ));
    };
    let wide = match op.opcode.arithmetic() {
        Some(Arithmetic::Add) => i128::from(a) + i128::from(b),
        Some(Arithmetic::Sub) => i128::from(a) - i128::from(b),
        Some(Arithmetic::Mul) => i128::from(a) * i128::from(b),
        None => return Err(format!("unsupported I64Exact operation {:?}", op.opcode)),
    };
    if i64::try_from(wide).is_err() {
        return Err(format!(
            "false {:?} on {:?}({a}, {b}): {wide}",
            ProofKind::I64Exact,
            op.opcode
        ));
    }
    Ok(true)
}

/// The host supplies the runtime tag and the lossless signed projection.
/// A heap integer can be an exact Python integer outside machine range.
pub fn check_scalar_result(
    op: &TirOp,
    actual: &TirType,
    integer: Option<i64>,
) -> Result<usize, String> {
    use crate::tir::IntRange;
    use crate::tir::op_kinds_generated::ProofKind;
    let mut checks = 0;
    if let Some(expected) = op.exact_result_proof() {
        // ExactResult witnesses a Python family (op_kinds.toml).
        // Neither the machine projection nor its absence distinguishes
        // two Python ints. Their magnitude is witnessed separately below.
        let same_integer_family = matches!(
            (&expected, actual),
            (
                TirType::I64 | TirType::BigInt,
                TirType::I64 | TirType::BigInt
            )
        );
        if expected != *actual && !same_integer_family {
            return Err(format!(
                "false {:?} on {:?}: expected {expected:?}, got {actual:?}",
                ProofKind::ExactResult,
                op.opcode
            ));
        }
        checks += 1;
    }
    for (kind, range) in [
        (ProofKind::ExactResultRange, op.exact_result_range()),
        (
            ProofKind::InlineInt,
            op.has_proof(ProofKind::InlineInt)
                .then_some(IntRange::INLINE),
        ),
    ] {
        if let Some(bounds) = range {
            if !integer.is_some_and(|n| (bounds.lo..=bounds.hi).contains(&n)) {
                return Err(format!(
                    "false {kind:?} on {:?}: {integer:?} outside {bounds:?}",
                    op.opcode
                ));
            }
            checks += 1;
        }
    }
    Ok(checks)
}

// Only consumers with the physical word ABI can supply this evaluator.
// The immutable lattice and the optimizer remain independent of its layout.
type WordEvaluator = fn(OpCode, &Value) -> Option<Value>;
struct Immutable(WordEvaluator, std::cell::Cell<bool>);

impl Immutable {
    fn checked<T>(&self, observation: Result<T, String>) -> Result<T, String> {
        observation.inspect_err(|_| self.1.set(true))
    }
}

impl ExecutionHost for Immutable {
    type Word = Value;
    type Exception = NumericFault;
    type Witness = ();

    fn begin_step(&self, op: &TirOp, args: &[Value]) -> Result<(), String> {
        self.checked(check_arithmetic(op, args, |word| match word {
            Value::Int(n) => Some(*n),
            Value::Bool(value) => Some(i64::from(*value)),
            _ => None,
        }))
        .map(|_| ())
    }

    fn finish_step(
        &self,
        op: &TirOp,
        (): (),
        result: Option<&Value>,
        raised: bool,
    ) -> Result<(), String> {
        use crate::tir::op_kinds_generated::ProofKind;
        if raised && op.has_proof(ProofKind::Nothrow) {
            return self.checked(Err(format!(
                "false {:?} on {:?}",
                ProofKind::Nothrow,
                op.opcode
            )));
        }
        if let Some(value) = result.filter(|_| op.results.len() == 1) {
            let (ty, integer) = match value {
                Value::Int(n) => (TirType::I64, Some(*n)),
                Value::Bool(_) => (TirType::Bool, None),
                Value::Float(_) => (TirType::F64, None),
                Value::None => (TirType::None, None),
                Value::Str(_) => (TirType::Str, None),
                _ => (TirType::DynBox, None),
            };
            self.checked(check_scalar_result(op, &ty, integer))?;
        }
        Ok(())
    }

    fn materialize(&mut self, op: &TirOp, rule: SccpConstantSeedRule) -> Result<Value, String> {
        literal(op, rule).ok_or_else(|| format!("unsupported immutable literal {rule:?}"))
    }

    fn predicate(&self, value: &Value) -> Option<bool> {
        truth(value)
    }

    fn switch_key(&self, value: &Value) -> Option<i64> {
        if let Value::Int(n) = value {
            Some(*n)
        } else {
            None
        }
    }

    fn apply(
        &mut self,
        body: &TirFunction,
        op: &TirOp,
        args: &[Value],
    ) -> Result<Effect<Value, NumericFault>, String> {
        let code = if op.opcode == OpCode::CallRuntime {
            op.runtime
                .and_then(numeric_entry)
                .ok_or_else(|| format!("unsupported runtime {:?}", op.runtime))?
        } else {
            op.opcode
        };
        if let Some(fault) = numeric_fault(code, args) {
            return Ok(Effect::Raised(fault));
        }
        match step(body, op, code, args, self.0) {
            Some((value, None)) => Ok(Effect::One(value)),
            Some((value, Some(flag))) => Ok(Effect::Pair(value, flag)),
            None => Err(format!("unsupported operands {args:?}")),
        }
    }
}

fn numeric_fault(code: OpCode, args: &[Value]) -> Option<NumericFault> {
    use crate::tir::op_kinds_generated::{
        opcode_requires_i64_shift_count_guard_table, opcode_requires_i64_zero_divisor_guard_table,
    };
    use Value::{Bool, Float, Int};
    match args {
        [
            Int(_) | Float(_) | Bool(_),
            rhs @ (Int(_) | Float(_) | Bool(_)),
        ] if opcode_requires_i64_zero_divisor_guard_table(code) && !truth(rhs)? => {
            Some(NumericFault::ZeroDivisor)
        }
        [Int(_) | Bool(_), Int(n)]
            if opcode_requires_i64_shift_count_guard_table(code) && *n < 0 =>
        {
            Some(NumericFault::NegativeShift)
        }
        _ => None,
    }
}

/// Resolve document rows, not vector positions. Extern rows may interleave
/// bodies. Verify only the functions actually entered in this frozen module.
pub struct Program<'a> {
    entry: FunctionId,
    bodies: Vec<Option<ProgramRow<'a>>>,
    /// Nanoseconds in the verifier, over all threads.
    verifying: std::sync::atomic::AtomicU64,
}

// A function constructor reads the signature without entering the body.
// The read set must include it, even if a worker is the only reader.
struct ProgramRow<'a> {
    body: RowBody<'a>,
    read: std::sync::atomic::AtomicBool,
    verified: std::sync::OnceLock<Result<(), String>>,
}

#[derive(Clone, Copy)]
enum RowBody<'a> {
    Held(&'a TirFunction),
    /// Decoded when the program first asks for it.
    Encoded(&'a FinalBodies<'a>),
}

impl<'a> Program<'a> {
    pub fn into_reads(self) -> impl Iterator<Item = FunctionId> + use<'a> {
        self.bodies
            .into_iter()
            .enumerate()
            .filter_map(|(index, row)| {
                row?.read
                    .into_inner()
                    .then(|| FunctionId::from_index(index))
            })
    }

    pub fn new(view: ProgramView<'a>) -> Result<Self, String> {
        let rows = match view.rows {
            ViewRows::Module(rows) => rows,
            ViewRows::Final(bodies) => {
                let rows = bodies
                    .rows()
                    .map(|local| local.then_some(RowBody::Encoded(bodies)));
                return Ok(Self::of_rows(view.entry, rows));
            }
        };
        if rows.ids.len()
            != rows.before.len() + usize::from(rows.active.is_some()) + rows.after.len()
        {
            return Err("invalid function table binding".into());
        }
        let mut bodies = vec![None; rows.table.len()];
        let ordered = rows.before.iter().chain(rows.active).chain(rows.after);
        for (&id, body) in rows.ids.iter().zip(ordered) {
            let slot = bodies
                .get_mut(id.index())
                .ok_or("invalid function table row")?;
            if slot.replace(body).is_some()
                || !rows.table.defines(id)
                || rows.table.symbol(id) != body.name
            {
                return Err(format!("inconsistent function row {id:?}"));
            }
        }
        if let Some((id, body)) = view.current {
            let slot = bodies
                .get_mut(id.index())
                .ok_or("unknown observed function")?;
            if slot.replace(body).is_none() || rows.table.symbol(id) != body.name {
                return Err(format!("invalid observed row {id:?}"));
            }
        }
        let bodies = bodies.into_iter().map(|body| body.map(RowBody::Held));
        Ok(Self::of_rows(view.entry, bodies))
    }

    fn of_rows(entry: FunctionId, rows: impl Iterator<Item = Option<RowBody<'a>>>) -> Self {
        Self {
            entry,
            verifying: Default::default(),
            bodies: rows
                .map(|body| {
                    body.map(|body| ProgramRow {
                        body,
                        read: Default::default(),
                        verified: Default::default(),
                    })
                })
                .collect(),
        }
    }

    fn row(&self, id: FunctionId) -> Result<&ProgramRow<'a>, String> {
        let row = self
            .bodies
            .get(id.index())
            .and_then(Option::as_ref)
            .ok_or_else(|| format!("missing compiled body {id:?}"))?;
        row.read.store(true, std::sync::atomic::Ordering::Relaxed);
        Ok(row)
    }

    pub fn body(&self, id: FunctionId) -> Result<&'a TirFunction, String> {
        match self.row(id)?.body {
            RowBody::Held(body) => Ok(body),
            RowBody::Encoded(bodies) => bodies.body(id),
        }
    }

    fn enter(&self, id: FunctionId) -> Result<&'a TirFunction, String> {
        let check = |body: &TirFunction| {
            let started = std::time::Instant::now();
            let outcome = verify(body).map_err(|e| format!("function {id:?}: {e}"));
            self.verifying.fetch_add(
                started.elapsed().as_nanos() as u64,
                std::sync::atomic::Ordering::Relaxed,
            );
            outcome
        };
        let row = self.row(id)?;
        match row.body {
            RowBody::Held(body) => {
                let verified = row.verified.get_or_init(|| check(body));
                verified.as_ref().map_err(Clone::clone)?;
                Ok(body)
            }
            RowBody::Encoded(bodies) => bodies.admitted(id, check),
        }
    }

    pub fn entry(&self) -> FunctionId {
        self.entry
    }

    pub fn verify_time(&self) -> std::time::Duration {
        std::time::Duration::from_nanos(self.verifying.load(std::sync::atomic::Ordering::Relaxed))
    }

    /// Reentrant callbacks borrow this same row index, validation cache
    /// and budget. No borrow of the admitted set crosses a guest operation.
    pub fn invoke<H: ExecutionHost>(
        &self,
        entry: FunctionId,
        host: &mut H,
        inputs: &[H::Word],
        fuel: &std::sync::atomic::AtomicUsize,
        observe: impl FnMut(OpCode),
    ) -> Result<Completion<H::Word, H::Exception>, String> {
        let body = self.enter(entry)?;
        Verified::frame(body, Some(self)).interpret(host, inputs, fuel, observe)
    }
}

fn verify(body: &TirFunction) -> Result<(), String> {
    crate::tir::verify::verify_function(body).map_err(|e| format!("{e:?}"))?;
    crate::tir::verify_exception_regions(body).map_err(|e| format!("{e:?}"))
}

/// Before explicit drops, a discarded Python call still hands back one
/// owner. A binding that takes that owner as its only use also ends the
/// temporary. Inspect every use (including successor arguments) before
/// retiring the SSA credit. After placement only explicit operations pay.
#[derive(Default)]
struct CallTemporaries {
    unused: molt_ir::deterministic_hash::HashSet<ValueId>,
    published: molt_ir::deterministic_hash::HashSet<ValueId>,
}

impl CallTemporaries {
    fn in_body(body: &TirFunction) -> Self {
        let mut plan = Self::default();
        if body.drop_placement.is_placed() {
            return plan;
        }
        for op in body.blocks().flat_map(|block| &block.ops) {
            if let [value] = op.results.as_slice()
                && (crate::tir::call_targets::is_compiled_invocation(op)
                    || op.is_positional_source_call()
                    || op.builder_call().is_some())
            {
                plan.unused.insert(*value);
            }
        }
        // A single publication transfers the temporary. Any other use
        // (including a second publication) keeps it in the SSA frame.
        for block in body.blocks() {
            for op in &block.ops {
                for input in &op.operands {
                    if plan.unused.remove(input)
                        && op.operands.len() == 1
                        && op.frame_home_index().is_some()
                    {
                        plan.published.insert(*input);
                    } else {
                        plan.published.remove(input);
                    }
                }
            }
            block.terminator.for_each_value(|input| {
                plan.unused.remove(&input);
                plan.published.remove(&input);
            });
        }
        plan
    }
}

/// A suspended call owns its register file. The shared fuel bounds both
/// recursion and loops without consuming the host's call stack.
struct Caller<'a, W, P> {
    temporaries: CallTemporaries,
    witness: P,
    body: &'a TirFunction,
    block: BlockId,
    call: usize,
    values: HashMap<ValueId, W>,
}

/// At a resumed call the proof belongs to the suspended caller, even
/// though the callee is still the active body when its result is checked.
#[cold]
fn step_error(body: &TirFunction, block: BlockId, index: usize, error: String) -> String {
    let op = &body.block(block).ops[index];
    format!(
        "{} at {block:?}/{index} {:?} {:?} {:?} {:?} callee {:?}: {error}",
        body.name, op.opcode, op.origin, op.runtime, op.source_span, op.callee
    )
}

enum Transfer<W> {
    Edge(BlockId, Vec<W>),
    Resume(BlockId, usize),
}

/// Only verified bodies may enter the stepper. The borrow freezes the body
/// for every case in this execution batch, and expires at the next mutation.
struct Verified<'a, W = Value> {
    program: Option<&'a Program<'a>>,
    body: &'a TirFunction,
    values: HashMap<ValueId, W>,
    arguments: Vec<W>,
}

impl<'a, W: Clone> Verified<'a, W> {
    fn new(body: &'a TirFunction) -> Result<Self, String> {
        verify(body)?;
        Ok(Self::frame(body, None))
    }

    fn frame(body: &'a TirFunction, program: Option<&'a Program<'a>>) -> Self {
        Self {
            program,
            body,
            values: HashMap::default(),
            arguments: Vec::new(),
        }
    }

    fn interpret<H: ExecutionHost<Word = W>>(
        &mut self,
        host: &mut H,
        inputs: &[W],
        fuel: &std::sync::atomic::AtomicUsize,
        mut observe: impl FnMut(OpCode),
    ) -> Result<Completion<W, H::Exception>, String> {
        // Keep capacity across invocations of the same graph. Never use
        // a serialized id or allocation counter to size a dense array.
        let mut body = self.body;
        let mut temporaries = CallTemporaries::in_body(body);
        let values = &mut self.values;
        values.clear();
        let args = &mut self.arguments;
        let mut callers = Vec::<Caller<'_, W, H::Witness>>::new();
        let mut transfer = Transfer::Edge(body.entry_block, inputs.to_vec());
        host.enter_activation(None, inputs)?;
        'dispatch: loop {
            let (next, start) = match transfer {
                Transfer::Edge(next, incoming) => {
                    let block = body.block(next);
                    // Every thread charges the same observation. The counter does
                    // not publish any other data to the next block.
                    use std::sync::atomic::Ordering::Relaxed;
                    fuel.try_update(Relaxed, Relaxed, |left| {
                        left.checked_sub(1 + block.ops.len())
                    })
                    .map_err(|_| {
                        host.fuel_exhausted();
                        format!("fuel exhausted in {} at {next:?}", body.name)
                    })?;
                    if incoming.len() != block.args.len() {
                        return Err(format!("argument count at {next:?}"));
                    }
                    for (arg, value) in block.args.iter().zip(incoming) {
                        values.insert(arg.id, value);
                    }
                    (next, 0)
                }
                Transfer::Resume(next, start) => (next, start),
            };
            let block = body.block(next);
            for (index, op) in block.ops.iter().enumerate().skip(start) {
                let at_site = |error| step_error(body, next, index, error);
                // Expansion already loaded the closure as an explicit
                // parameter. The leading callable publishes the frame only.
                let expanded = op.opcode == OpCode::DirectCall;
                let target = if expanded {
                    use crate::tir::call_targets::{StaticCall, final_call_arguments};
                    let (callee, _) = final_call_arguments(op).ok_or("unbound direct call")?;
                    let (&callable, arguments) =
                        op.operands.split_first().ok_or("missing direct callable")?;
                    Some(StaticCall {
                        callee,
                        callable: Some(callable),
                        arguments,
                    })
                } else {
                    static_call(op)
                };
                if let Some(call) = target {
                    let program = self.program.ok_or_else(|| {
                        format!("unlinked call {:?} at {next:?}/{index}", call.callee)
                    })?;
                    let callee = program.enter(call.callee)?;
                    let binding = if expanded {
                        (call.arguments.len() == callee.param_types.len()).then_some(
                            crate::tir::call_targets::BoundCallArguments {
                                closure_callable: None,
                                positional: call.arguments,
                            },
                        )
                    } else {
                        call.bind(callee)
                    }
                    .ok_or_else(|| {
                        format!(
                            "invalid arguments for {:?} at {next:?}/{index}",
                            call.callee
                        )
                    })?;
                    let callable = call.callable.map(|id| lookup(values, &id)).transpose()?;
                    let mut incoming = Vec::with_capacity(callee.param_types.len());
                    if let Some(closure) = binding.closure_callable {
                        incoming.push(host.closure(&lookup(values, &closure)?)?);
                    }
                    for id in binding.positional {
                        incoming.push(lookup(values, id)?);
                    }
                    observe(op.opcode);
                    let witness = host.begin_step(op, &incoming).map_err(at_site)?;
                    host.prepare_call(body, callee, &mut incoming)
                        .map_err(at_site)?;
                    host.enter_activation(callable.as_ref(), &incoming)
                        .map_err(at_site)?;
                    callers.push(Caller {
                        temporaries: std::mem::replace(
                            &mut temporaries,
                            CallTemporaries::in_body(callee),
                        ),
                        witness,
                        body,
                        block: next,
                        call: index,
                        values: std::mem::take(values),
                    });
                    body = callee;
                    transfer = Transfer::Edge(body.entry_block, incoming);
                    continue 'dispatch;
                }
                args.clear();
                for id in &op.operands {
                    args.push(lookup(values, id)?);
                }
                let witness = host.begin_step(op, args).map_err(at_site)?;
                let seed = opcode_sccp_constant_seed_rule_table(op.opcode);
                let effect = if seed != SccpConstantSeedRule::None
                    || crate::tir::op_kinds_generated::opcode_owned_literal_payload_kind_table(
                        op.opcode,
                    )
                    .is_some()
                {
                    if op.results.is_empty() {
                        Ok(Effect::Done)
                    } else {
                        host.materialize(op, seed).map(Effect::One)
                    }
                } else if crate::tir::op_kinds_generated::opcode_is_exception_handler_region_table(
                    op.opcode,
                ) {
                    // Checked exceptional edges, not nesting markers, carry
                    // the transfer once the graph is in SSA form.
                    Ok(Effect::Done)
                } else if op.copy_value_source().is_some() {
                    host.copy_value(op, &args[0]).map(Effect::One)
                } else {
                    host.apply(body, op, args)
                }
                .map_err(at_site)?;
                observe(op.opcode);
                let result = match &effect {
                    Effect::One(word) | Effect::Pair(word, _) => Some(word),
                    Effect::Many(words) => words.first(),
                    Effect::Done | Effect::Raised(_) | Effect::Taken(_) => None,
                };
                host.finish_step(op, witness, result, matches!(effect, Effect::Raised(_)))
                    .map_err(at_site)?;
                if let [input] = op.operands.as_slice()
                    && temporaries.published.contains(input)
                {
                    host.discard_result(args[0].clone())?;
                }
                match (&op.results[..], effect) {
                    (ids, Effect::Taken(pending)) => {
                        use molt_ir::tir::dominators::{
                            checked_exception_observer, exception_label_to_block,
                        };
                        let target = checked_exception_observer(op, |label| {
                            exception_label_to_block(body).get(&label).copied()
                        })
                        .ok_or_else(|| {
                            format!("missing exceptional successor at {next:?}/{index}")
                        })?;
                        match ids {
                            [] => {}
                            [id] => {
                                values.insert(*id, pending);
                            }
                            _ => {
                                return Err(format!(
                                    "invalid exception result at {next:?}/{index}"
                                ));
                            }
                        }
                        transfer = Transfer::Edge(target, read(values, op.exception_payload())?);
                        continue 'dispatch;
                    }
                    (_, Effect::Raised(fault)) => {
                        if std::iter::once(body)
                            .chain(callers.iter().map(|caller| caller.body))
                            .any(|f| f.has_exception_handling || f.has_exception_handlers())
                        {
                            return Err(format!(
                                "unsupported exception continuation at {next:?}/{index}"
                            ));
                        }
                        return Ok(Completion::Raised(fault));
                    }
                    ([], Effect::Done) => {}
                    ([id], Effect::One(result)) if temporaries.unused.contains(id) => {
                        host.discard_result(result)?;
                    }
                    ([id], Effect::One(result)) => {
                        values.insert(*id, result);
                    }
                    ([id, flag], Effect::Pair(result, overflow)) => {
                        values.insert(*id, result);
                        values.insert(*flag, overflow);
                    }
                    (ids, Effect::Many(words)) if ids.len() == words.len() => {
                        values.extend(ids.iter().copied().zip(words));
                    }
                    _ => return Err(format!("invalid result count at {next:?}/{index}")),
                }
            }
            // A suspension publishes its operand and exits the poll. After
            // drop lowering the same edge is an explicit StateSet + Return.
            let suspension = block
                .ops
                .last()
                .filter(|op| op.opcode == OpCode::StateYield)
                .map(|op| Terminator::Return {
                    values: op.operands.clone(),
                });
            let (target, args) = match suspension.as_ref().unwrap_or(&block.terminator) {
                exit @ (Terminator::Return { .. } | Terminator::Unwind) => {
                    let mut returned = if let Terminator::Return { values: ids } = exit {
                        host.transfer(ids, &[])?;
                        Completion::Return(read(values, ids)?)
                    } else {
                        let (word, fault) = host.unwind()?;
                        if callers.is_empty() {
                            Completion::Raised(fault)
                        } else {
                            Completion::Return(if body.return_abi.returns_value() {
                                vec![word]
                            } else {
                                Vec::new()
                            })
                        }
                    };
                    if let Completion::Return(words) = &mut returned {
                        host.export_results(body, words)?;
                    }
                    host.return_activation();
                    let Some(caller) = callers.pop() else {
                        return Ok(returned);
                    };
                    let Completion::Return(mut returned) = returned else {
                        unreachable!("nested unwinds return a physical result");
                    };
                    let call = &caller.body.block(caller.block).ops[caller.call];
                    // The physical ABI can elide Python's None. The caller
                    // may still bind that expression, or discard an owner.
                    if !body.return_abi.returns_value()
                        && returned.is_empty()
                        && call.results.len() == 1
                    {
                        returned.push(host.materialize(call, SccpConstantSeedRule::NoneSingleton)?);
                    }
                    if returned.len() != call.results.len()
                        && !(returned.len() == 1 && call.results.is_empty())
                    {
                        return Err(format!(
                            "invalid return arity from {} ({:?}, {} returned, {} bound)",
                            body.name,
                            body.return_abi,
                            returned.len(),
                            call.results.len()
                        ));
                    }
                    host.finish_step(
                        call,
                        caller.witness,
                        returned.first(),
                        matches!(exit, Terminator::Unwind),
                    )
                    .map_err(|error| step_error(caller.body, caller.block, caller.call, error))?;
                    temporaries = caller.temporaries;
                    if (call.results.is_empty()
                        || call
                            .results
                            .first()
                            .is_some_and(|id| temporaries.unused.contains(id)))
                        && let [word] = returned.as_slice()
                    {
                        host.discard_result(word.clone())?;
                    }
                    body = caller.body;
                    *values = caller.values;
                    values.extend(call.results.iter().copied().zip(returned));
                    transfer = Transfer::Resume(caller.block, caller.call + 1);
                    continue 'dispatch;
                }
                Terminator::Branch { target, args } => (*target, args),
                Terminator::CondBranch {
                    cond,
                    then_block,
                    then_args,
                    else_block,
                    else_args,
                } => {
                    if values
                        .get(cond)
                        .and_then(|word| host.predicate(word))
                        .ok_or("indeterminate predicate")?
                    {
                        (*then_block, then_args)
                    } else {
                        (*else_block, else_args)
                    }
                }
                Terminator::Switch {
                    value,
                    cases,
                    default,
                    default_args,
                } => {
                    let Some(key) = values.get(value).and_then(|word| host.switch_key(word)) else {
                        return Err(format!("non-integer switch at {next:?}"));
                    };
                    cases
                        .iter()
                        .find(|(k, _, _)| *k == key)
                        .map_or((*default, default_args), |(_, dest, args)| (*dest, args))
                }
                Terminator::StateDispatch {
                    cases,
                    default,
                    default_args,
                } => {
                    let key = host.resume_state()?;
                    cases
                        .iter()
                        .find(|(k, _, _)| *k == key)
                        .map_or((*default, default_args), |(_, dest, args)| (*dest, args))
                }
                Terminator::Unreachable => {
                    return Err(format!(
                        "unsupported exit at {next:?}: {:?}",
                        block.terminator
                    ));
                }
            };
            host.transfer(args, &body.block(target).args)?;
            // Read the whole tuple before rebinding any loop argument.
            transfer = Transfer::Edge(target, read(values, args)?);
        }
    }
}

#[cfg(test)]
impl Verified<'_, Value> {
    fn run(&mut self, inputs: &[Value], fuel: usize) -> Result<Outcome, String> {
        self.run_observed(inputs, fuel, |_| {})
    }

    fn run_observed(
        &mut self,
        inputs: &[Value],
        fuel: usize,
        observe: impl FnMut(OpCode),
    ) -> Result<Outcome, String> {
        self.interpret(
            &mut Immutable(super::immutable::immutable_word, Default::default()),
            inputs,
            &std::sync::atomic::AtomicUsize::new(fuel),
            observe,
        )
    }
}

/// The exact, ordered position that produced a program observation. A
/// function pass is identified by its document row and pass-list position,
/// even when another invocation of the same pass later repairs the result.
#[cfg(feature = "reference")]
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ProgramStage {
    /// The TIR that the compiler made its object from.
    Final,
    Frontend,
    RefineInput(FunctionId),
    Optimize(FunctionId, crate::tir::pass_manager::PassBoundary),
    RefineOutput(FunctionId),
    BindCapturedCalls,
    Module(crate::tir::module_phase::ModuleBoundary),
    Reentry(
        crate::tir::module_phase::ModuleBoundary,
        FunctionId,
        crate::tir::module_phase::ReentryPoint,
    ),
    Terminal(FunctionId, crate::tir::drop_phase::TerminalBoundary),
}

/// A pass borrows one row mutably. Execute its current body in the frozen
/// caller graph, including recursive calls, without copying a module per pass.
#[derive(Clone, Copy)]
pub struct ProgramView<'a> {
    rows: ViewRows<'a>,
    entry: FunctionId,
    current: Option<(FunctionId, &'a TirFunction)>,
}

#[derive(Clone, Copy)]
enum ViewRows<'a> {
    Module(ModuleRows<'a>),
    Final(&'a FinalBodies<'a>),
}

impl<'a> ProgramView<'a> {
    /// The program of a build, which starts at the entry of its document.
    pub fn of_final(bodies: &'a FinalBodies<'a>) -> Result<Self, String> {
        let entry = bodies
            .id(molt_ir::PROGRAM_ENTRY_SYMBOL)
            .ok_or("missing local program entry")?;
        Ok(Self {
            rows: ViewRows::Final(bodies),
            entry,
            current: None,
        })
    }
}

impl ProgramView<'_> {
    /// Only row-local passes can reuse the previous execution. Frontend and
    /// whole-module boundaries always require a fresh observation.
    pub fn changed_row(&self) -> Option<FunctionId> {
        self.current.map(|(id, _)| id)
    }

    pub fn execute<H: ExecutionHost>(
        self,
        host: &mut H,
        inputs: &[H::Word],
        fuel: usize,
        observe: impl FnMut(OpCode),
    ) -> Result<Completion<H::Word, H::Exception>, String> {
        Program::new(self)?.invoke(
            self.entry,
            host,
            inputs,
            &std::sync::atomic::AtomicUsize::new(fuel),
            observe,
        )
    }
}

/// The image route supplies one complete program. Its form selects the
/// evidence: a final observation can route a backend discrepancy but cannot
/// attribute a change to an intermediate pass.
#[cfg(feature = "reference")]
#[derive(serde::Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ReplaySubject {
    /// A complete lease of bodies before TIR. The program runs after each pass.
    Source(std::path::PathBuf),
    /// The TIR that the compiler made its object from, with the digest that
    /// the build reply gives. The program runs once and no pass runs.
    Final {
        path: std::path::PathBuf,
        digest: String,
    },
}

/// Immutable process inputs for one program in a shared replay stream.
#[cfg(feature = "reference")]
#[derive(serde::Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ReplayInputs {
    pub environment: std::collections::BTreeMap<String, String>,
    pub grants: String,
    pub module_roots: String,
    pub executable: String,
    pub argv0: String,
    /// Program operands, excluding argv[0]. No host or test-runner arguments.
    #[serde(default)]
    pub args: Vec<String>,
}

/// What a replay spends its time on.
#[cfg(feature = "reference")]
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, serde::Serialize)]
#[serde(rename_all = "snake_case")]
pub enum ReplayPhase {
    /// Read the rows. Source rows are also prepared for the lift.
    Read,
    /// Lift each function and run its own passes.
    Optimize,
    /// The passes over the whole program.
    Module,
    /// Run the program and compare what it did. It contains no [`Self::Verify`].
    Execute,
    /// Decode and verify each body when the program first enters it.
    Verify,
}

/// Run the compiler's passes and observe the program after each one. The caller supplies the
/// independent oracle and creates a fresh host per observation. Stop at
/// the first difference or refusal, never attribute through a missing step.
#[cfg(feature = "reference")]
pub fn replay_document(
    document: molt_ir::BackendIrDocument,
    target: &TargetInfo,
    enter: impl Fn(ReplayPhase),
    mut compare: impl FnMut(
        ProgramStage,
        ProgramView<'_>,
        &molt_ir::code_slots::CodeSlotBindings,
        &[Option<u32>],
    ) -> Result<(), String>,
) -> Result<(), String> {
    use crate::tir::module_phase::{ModuleBoundary, ModuleInputs, ModuleStep, run_module_observed};
    use crate::tir::passes::call_binding::bind_captured_calls;
    use crate::tir::type_refine::refine_types;
    use molt_ir::backend_environment::BackendEnvironment;
    let environment = BackendEnvironment::default();
    enter(ReplayPhase::Optimize);
    let mut registry = document.module_registry;
    let declarations = document.ir.functions;
    let signatures = molt_ir::linkage_abi::document_signatures(&declarations);
    let table = molt_ir::FunctionTable::of(&declarations);
    let entry = table
        .ids()
        .find(|&id| table.defines(id) && table.symbol(id) == molt_ir::PROGRAM_ENTRY_SYMBOL)
        .ok_or("missing local program entry")?;
    let mut rows: Vec<_> = declarations
        .into_iter()
        .map(|header| {
            (
                header.is_extern,
                crate::tir::lower_from_simple::lower_to_tir_for_target(
                    &environment,
                    &header,
                    target,
                ),
            )
        })
        .collect();
    // Hold only the image layout between callbacks. The module driver owns
    // the registry mutably during transformations.
    let layout = |registry: &molt_ir::ModuleRegistryIR| {
        registry
            .rows
            .iter()
            .map(|row| row.static_cells)
            .collect::<Vec<_>>()
    };
    let cells = std::cell::RefCell::new(registry.as_ref().map(layout).unwrap_or_default());
    // Only consecutive immutable snapshots within a row-local pipeline
    // share all other inputs. Compare actual typed bodies (including bits,
    // proofs and ownership), never pass statistics. A splice may be discarded
    // and a module boundary may change other rows or the cell layout.
    let mut previous: Option<(FunctionId, TirFunction)> = None;
    let mut check = |stage: ProgramStage, view: ProgramView<'_>| {
        let local = match stage {
            ProgramStage::RefineInput(_)
            | ProgramStage::Optimize(..)
            | ProgramStage::RefineOutput(_)
            | ProgramStage::Terminal(..) => view.current,
            _ => None,
        };
        if let Some((id, body)) = local
            && previous
                .as_ref()
                .is_some_and(|(last, before)| *last == id && before == body)
        {
            return Ok(());
        }
        compare(stage, view, &document.code_slots, &cells.borrow())
            .map_err(|reason| format!("{stage:?}: {reason}"))?;
        previous = local.map(|(id, body)| (id, body.clone()));
        Ok(())
    };
    // Each observation needs a coherent view of the other functions.
    let mut mirror = TirModule::from_document(
        molt_ir::PROGRAM_ENTRY_SYMBOL,
        table,
        rows.iter()
            .enumerate()
            .filter(|(_, (external, _))| !*external)
            .map(|(i, (_, body))| (FunctionId::from_index(i), body.clone()))
            .collect(),
    );
    check(
        ProgramStage::Frontend,
        ProgramView {
            rows: ViewRows::Module(ModuleRows::from(&mirror)),
            entry,
            current: None,
        },
    )?;
    let pipeline = crate::tir::pass_manager::build_default_pipeline(target.clone());
    for (pos, (index, (_, body))) in rows
        .iter_mut()
        .enumerate()
        .filter(|(_, (external, _))| !*external)
        .enumerate()
    {
        let id = FunctionId::from_index(index);
        let mut inspect = |stage, body: &TirFunction| {
            check(
                stage,
                ProgramView {
                    rows: ViewRows::Module(ModuleRows::from(&mirror)),
                    entry,
                    current: Some((id, body)),
                },
            )
        };
        refine_types(body);
        inspect(ProgramStage::RefineInput(id), body)?;
        let mut result = Ok(());
        pipeline.run_inner_with_options(&environment, body, false, false, |pass, current| {
            if result.is_ok() {
                result = inspect(ProgramStage::Optimize(id, pass), current);
            }
        });
        result?;
        refine_types(body);
        inspect(ProgramStage::RefineOutput(id), body)?;
        mirror.functions[pos] = body.clone();
    }
    let table = mirror.table;
    enter(ReplayPhase::Module);
    bind_captured_calls(&environment, &mut rows);
    let mut module = TirModule::from_document(
        molt_ir::PROGRAM_ENTRY_SYMBOL,
        table,
        rows.into_iter()
            .enumerate()
            .filter(|(_, (external, _))| !*external)
            .map(|(i, (_, body))| (FunctionId::from_index(i), body))
            .collect(),
    );
    let mut result = Ok(());
    // Finalization borrows the row collection mutably, in leaf order.
    // Mirror it once, replacing each completed row as the pass returns.
    let mut terminal = None;
    let mut candidate = None;
    run_module_observed(
        ModuleInputs {
            environment: &environment,
            tti: target,
            non_inlinable: &Default::default(),
            linkage: Some(&signatures),
        },
        &mut module,
        registry.as_mut(),
        None,
        |step| {
            use crate::tir::module_phase::{Candidate, ReentryPoint};
            if result.is_err() {
                return;
            }
            if let ModuleStep::Candidate(decision) = step {
                match decision {
                    Candidate::Begin => candidate = Some(Ok(())),
                    Candidate::Commit => result = candidate.take().expect("begun splice"),
                    Candidate::Discard => candidate = None,
                }
                return;
            }
            // A speculative failure suppresses only the remaining observations
            // of this candidate. A refusal restores its original caller.
            let outcome = candidate.as_mut().unwrap_or(&mut result);
            if outcome.is_err() {
                return;
            }
            match step {
                ModuleStep::CellLayout(registry) => *cells.borrow_mut() = layout(registry),
                ModuleStep::Candidate(_) => unreachable!(),
                ModuleStep::Reentry(parent, id, point, rows) => {
                    // A transform can change adjacent rows and the table
                    // before re-entry. Observe its first state unconditionally.
                    let current = if point == ReentryPoint::Transformed {
                        None
                    } else {
                        rows.active.map(|body| (id, body))
                    };
                    *outcome = check(
                        ProgramStage::Reentry(parent, id, point),
                        ProgramView {
                            rows: ViewRows::Module(rows),
                            entry,
                            current,
                        },
                    );
                }
                ModuleStep::Module(boundary, current) => {
                    let stage = match boundary {
                        ModuleBoundary::Input => ProgramStage::BindCapturedCalls,
                        other => ProgramStage::Module(other),
                    };
                    *outcome = check(
                        stage,
                        ProgramView {
                            rows: ViewRows::Module(ModuleRows::from(current)),
                            entry,
                            current: None,
                        },
                    );
                    if boundary == ModuleBoundary::ReadyAwait && outcome.is_ok() {
                        terminal = Some((current.clone(), current.body_index()));
                    }
                }
                ModuleStep::Terminal(id, phase, body) => {
                    let (module, positions) = terminal.as_mut().expect("terminal phase started");
                    *outcome = check(
                        ProgramStage::Terminal(id, phase),
                        ProgramView {
                            rows: ViewRows::Module(ModuleRows::from(&*module)),
                            entry,
                            current: Some((id, body)),
                        },
                    );
                    if phase == crate::tir::drop_phase::TerminalBoundary::PackedRegion {
                        let index = positions[id.index()].expect("finalized local body");
                        module.functions[index].clone_from(body);
                    }
                }
            }
        },
    );
    assert!(candidate.is_none(), "unresolved splice");
    result
}

/// The only linked execution path. A host is borrowed for one invocation,
/// including all nested calls, and never survives into the next pass.
pub fn execute_with<H: ExecutionHost>(
    module: &TirModule,
    entry: FunctionId,
    host: &mut H,
    inputs: &[H::Word],
    fuel: usize,
    observe: impl FnMut(OpCode),
) -> Result<Completion<H::Word, H::Exception>, String> {
    ProgramView {
        rows: ViewRows::Module(ModuleRows::from(module)),
        entry,
        current: None,
    }
    .execute(host, inputs, fuel, observe)
}

/// Relocate the same terminal rows as the native and JIT readers. The
/// entry is selected by the document contract. Never invoke a declaration
/// as a local body, synthesize one for an external, or rerun a pass here.
#[cfg(feature = "reference")]
pub fn execute_terminal<H: ExecutionHost>(
    declarations: &[crate::FunctionIR],
    wires: Vec<Option<impl AsRef<[u8]>>>,
    host: &mut H,
    fuel: usize,
    observe: impl FnMut(OpCode),
) -> Result<Completion<H::Word, H::Exception>, String> {
    let mut functions = Vec::with_capacity(wires.len());
    let mut entry = None;
    molt_ir::tir::serialize::read_terminal_functions(
        declarations,
        wires,
        |id, declaration, body| {
            if let Some(body) = body {
                if declaration.name == molt_ir::PROGRAM_ENTRY_SYMBOL {
                    entry = Some(id);
                }
                functions.push((id, body));
            }
        },
    )?;
    let entry = entry.ok_or("missing local program entry")?;
    let module = TirModule::from_document(
        molt_ir::PROGRAM_ENTRY_SYMBOL,
        molt_ir::FunctionTable::of(declarations),
        functions,
    );
    execute_with(&module, entry, host, &[], fuel, observe)
}

/// Callers compare before and after observations independently of pass statistics.
#[cfg(test)]
pub(in crate::tir) fn execute(
    module: &TirModule,
    entry: FunctionId,
    inputs: &[Value],
    fuel: usize,
) -> Result<Outcome, String> {
    execute_with(
        module,
        entry,
        &mut Immutable(super::immutable::immutable_word, Default::default()),
        inputs,
        fuel,
        |_| {},
    )
}

fn lookup<W: Clone>(values: &HashMap<ValueId, W>, id: &ValueId) -> Result<W, String> {
    values
        .get(id)
        .cloned()
        .ok_or_else(|| format!("unbound {id}"))
}

fn read<W: Clone>(values: &HashMap<ValueId, W>, ids: &[ValueId]) -> Result<Vec<W>, String> {
    ids.iter().map(|id| lookup(values, id)).collect()
}

/// Runtime calls retain the *actual* callee. Never use the opcode that the
/// expansion was supposed to lower as evidence for the emitted call.
fn numeric_entry(runtime: RuntimeFn) -> Option<OpCode> {
    use std::sync::OnceLock;
    static ENTRIES: OnceLock<HashMap<RuntimeFn, OpCode>> = OnceLock::new();
    ENTRIES
        .get_or_init(|| {
            let mut entries = HashMap::default();
            for &code in ALL_OPCODES {
                if let Some(callee) = opcode_canonical_kind_table(code).and_then(numeric_runtime_fn)
                {
                    assert!(
                        entries.insert(callee, code).is_none(),
                        "ambiguous numeric entry {callee:?}"
                    );
                }
            }
            entries
        })
        .get(&runtime)
        .copied()
}

fn step(
    body: &TirFunction,
    op: &TirOp,
    code: OpCode,
    args: &[Value],
    immutable_word: WordEvaluator,
) -> Option<(Value, Option<Value>)> {
    use OpCode::*;
    use Value::{Bool as Bit, Float, Int};
    if let Some(checked) = op.opcode.checked_binary() {
        let [Int(a), Int(b)] = args else { return None };
        let (low, overflow) = crate::tir::op_semantics::Arithmetic::from(checked).checked(*a, *b);
        return Some((Int(low), Some(Bit(overflow))));
    }

    let result = match (code, args) {
        // Execute the actual runtime's integer correction on a slow arm.
        // A drift in the IR folder is observable on the other side.
        (FloorDiv | Mod, [Int(a), Int(b)]) if op.opcode == CallRuntime => {
            let (q, r) = crate::divmod::python_integer_divmod((*a).into(), (*b).into())?;
            Int(i64::try_from(if code == FloorDiv { q } else { r }).ok()?)
        }
        (BoxVal, [value]) => value.clone(),
        (_, [v])
            if code.word_operation() != crate::tir::op_kinds_generated::WordOperation::None =>
        {
            immutable_word(code, v)?
        }
        (Pos, [v @ (Int(_) | Float(_))]) => v.clone(),
        (BitNot, [Int(n)]) => Int(!n),
        (BitAnd | BitOr | BitXor, [a, b]) => {
            use crate::tir::op_semantics::Bitwise;
            let integral = |x: &Value| match x {
                Int(n) => Some(*n),
                Bit(b) => Some(i64::from(*b)),
                _ => None,
            };
            let value = opcode_canonical_kind_table(code)?
                .bitwise()?
                .apply(integral(a)?, integral(b)?);
            if Bitwise::preserves_bool(matches!(a, Bit(_)), matches!(b, Bit(_))) {
                Bit(value != 0)
            } else {
                Int(value)
            }
        }
        (Shr, [Int(n), Int(count)]) if *count >= 0 => Int(n >> (*count).min(63)),
        (Shl, [Int(n), Int(count)]) if (0..64).contains(count) => {
            Int(i64::try_from(i128::from(*n) << count).ok()?)
        }
        (CallBuiltin, _) => {
            evaluate_builtin_call(op, body.names(), &args.iter().map(Some).collect::<Vec<_>>())?
        }
        _ => scalar(code, args)?,
    };
    Some((result, None))
}

fn scalar(code: OpCode, args: &[Value]) -> Option<Value> {
    use Value::{Bool, Float, Int};
    let code = code.arithmetic().map_or(code, OpCode::from);
    // Numeric promotion is valid for arithmetic, never for identity or
    // bitwise boolean operations. A mixed comparison beyond the exact window
    // needs the runtime's integer/float comparison protocol.
    let numeric = code.arithmetic().is_some()
        || crate::tir::op_kinds_generated::opcode_requires_i64_zero_divisor_guard_table(code)
        || opcode_canonical_kind_table(code)
            .and_then(molt_ir::OpKind::rich_comparison)
            .is_some();
    if numeric && let [left, right] = args {
        use crate::tir::op_semantics::NumericDomain;
        let domain = |value: &Value| match value {
            Bool(_) | Int(_) => Some(NumericDomain::Int),
            Float(_) => Some(NumericDomain::Float),
            _ => None,
        };
        let (Some(a), Some(b)) = (domain(left), domain(right)) else {
            return evaluate_op(code, &[Some(left), Some(right)]);
        };
        let promoted = NumericDomain::promote([a, b]);
        let convert = |v: &Value| {
            let n = match v {
                Bool(b) => i64::from(*b),
                Int(n) => *n,
                _ => return Some(v.clone()),
            };
            match promoted {
                NumericDomain::Int => Some(Int(n)),
                NumericDomain::Float
                    if code.arithmetic().is_some() || super::ops::exactly_representable_i64(n) =>
                {
                    Some(Float(n as f64))
                }
                NumericDomain::Float => None,
            }
        };
        let pair = [convert(left)?, convert(right)?];
        // SCCP intentionally declines host float divmod. For concrete
        // observations run the runtime's correction including signed zero.
        if matches!(code, OpCode::Mod | OpCode::FloorDiv)
            && let [Float(a), Float(b)] = pair
        {
            let (q, r) = crate::divmod::python_float_divmod(a, b)?;
            let value = if code == OpCode::Mod { r } else { q };
            return (!value.is_nan()).then_some(Float(value));
        }
        return evaluate_op(code, &[Some(&pair[0]), Some(&pair[1])]);
    }
    evaluate_op(code, &args.iter().map(Some).collect::<Vec<_>>())
}

/// Replay a type-correct input at every executed pass, including restoration.
/// A refusal ends the comparable prefix. Structural validation still runs on
/// the whole pipeline. The caller owns the original bytes for reproduction.
#[cfg(feature = "reference")]
pub fn check_translation(
    original: &TirFunction,
    body: &mut TirFunction,
    target: &TargetInfo,
    bytes: &[u8],
    evaluator: WordEvaluator,
    mut on_difference: impl FnMut(),
) -> Result<(), String> {
    use crate::tir::pass_manager::build_default_pipeline;
    let contradicted = std::cell::Cell::new(false);
    let run = |body: &TirFunction, inputs: &[Value]| {
        let mut host = Immutable(evaluator, Default::default());
        let execution = Verified::new(body)?.interpret(
            &mut host,
            inputs,
            &std::sync::atomic::AtomicUsize::new(4096),
            |_| {},
        );
        contradicted.set(host.1.get());
        execution
    };
    let mut bytes = bytes.iter().copied().chain(std::iter::repeat(0));
    let inputs = original
        .param_types
        .iter()
        .map(|ty| {
            let bits = u64::from_le_bytes(std::array::from_fn(|_| bytes.next().unwrap()));
            match ty {
                TirType::I64 | TirType::DynBox => Ok(Value::Int(bits as i64)),
                TirType::Bool => Ok(Value::Bool(bits & 1 == 1)),
                TirType::F64 => Ok(Value::Float(f64::from_bits(bits))),
                TirType::None => Ok(Value::None),
                _ => Err(format!("unsupported parameter {ty:?}")),
            }
        })
        .collect::<Result<Vec<_>, String>>();
    let mut baseline = inputs.and_then(|inputs| {
        let expected = run(original, &inputs)?;
        Ok((inputs, expected))
    });
    let mut compare = |point: &dyn std::fmt::Debug, current: &TirFunction| {
        let Ok((args, expected)) = &baseline else {
            return;
        };
        match run(current, args) {
            Ok(actual) if *expected != actual => {
                on_difference();
                panic!("{point:?} with {args:?}: expected {expected:?}, observed {actual:?}");
            }
            Ok(_) => {}
            Err(reason) if contradicted.get() => {
                on_difference();
                panic!("{point:?}: {reason}");
            }
            Err(reason) => baseline = Err(format!("{point:?}: {reason}")),
        }
    };
    compare(&"TIR text", body);
    // A saved terminal artifact can be replayed, but cannot be fed back
    // into an optimizer expecting ownership still to be placed.
    if !body.drop_placement.is_placed() {
        let environment = Default::default();
        crate::tir::type_refine::refine_types(body);
        compare(&"input refinement", body);
        build_default_pipeline(target.clone()).run_inner_with_options(
            &environment,
            body,
            false,
            true,
            |point, current| compare(&point, current),
        );
        crate::tir::type_refine::refine_types(body);
        compare(&"output refinement", body);
        crate::tir::drop_phase::finalize_observed(
            &environment,
            body,
            target,
            None,
            |point, current| compare(&point, current),
        );
    }
    baseline.map(|_| ())
}

/// `return a <op> b` over two parameters of the given types.
#[cfg(test)]
pub(in crate::tir) fn binary(opcode: OpCode, params: [TirType; 2]) -> (TirFunction, ValueId) {
    let mut func = TirFunction::new(
        "f".into(),
        params.to_vec(),
        TirType::DynBox,
        molt_ir::FunctionReturnAbi::Value,
    );
    let result = func.fresh_value();
    func.value_types.insert(result, TirType::DynBox);
    let entry = func.entry_block;
    let block = func.block_mut(entry);
    block.ops.push(TirOp::new(
        opcode,
        vec![ValueId(0), ValueId(1)],
        vec![result],
    ));
    block.terminator = Terminator::Return {
        values: vec![result],
    };
    (func, result)
}

/// Compare a single transformation or a whole pipeline against the
/// original answers. Retain only the baseline. Check one case at a time.
#[cfg(test)]
pub(in crate::tir) struct Observations<'a> {
    inputs: &'a [Vec<Value>],
    expected: Vec<Outcome>,
    expression: &'a str,
}

#[cfg(test)]
impl<'a> Observations<'a> {
    pub(in crate::tir) fn new(
        body: &TirFunction,
        inputs: &'a [Vec<Value>],
        expression: &'a str,
    ) -> Self {
        assert!(!inputs.is_empty());
        let mut verified =
            Verified::new(body).unwrap_or_else(|e| panic!("input {expression}: {e}"));
        let expected = inputs
            .iter()
            .map(|args| {
                verified
                    .run(args, 4096)
                    .unwrap_or_else(|e| panic!("input {expression} {args:?}: {e}"))
            })
            .collect();
        Self {
            inputs,
            expected,
            expression,
        }
    }

    fn mismatch(
        &self,
        phase: impl std::fmt::Display,
        body: &TirFunction,
    ) -> Option<(usize, Outcome)> {
        let expr = self.expression;
        let mut verified = Verified::new(body).unwrap_or_else(|e| panic!("{phase} {expr}: {e}"));
        for (index, (args, expected)) in self.inputs.iter().zip(&self.expected).enumerate() {
            let observed = verified
                .run(args, 4096)
                .unwrap_or_else(|e| panic!("{phase} {expr} {args:?}: {e}"));
            if *expected != observed {
                return Some((index, observed));
            }
        }
        None
    }

    pub(in crate::tir) fn check(&self, phase: &str, body: &TirFunction) {
        if let Some((index, observed)) = self.mismatch(phase, body) {
            panic!(
                "{phase} {} {:?} in {}: expected {:?}, observed {observed:?}",
                self.expression, self.inputs[index], body.name, self.expected[index]
            );
        }
    }
}

#[cfg(test)]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Point {
    Optimization(PassBoundary),
    Lowering(LoweringBoundary),
    Exit,
}

#[cfg(test)]
type Observer<'a> = dyn FnMut(Point, &TirFunction) + 'a;

#[cfg(test)]
fn transform(body: &mut TirFunction, target: &TargetInfo, observe: &mut Observer<'_>) {
    let env = Default::default();
    build_default_pipeline(target.clone()).run_inner_with_options(
        &env,
        body,
        false,
        false,
        |point, f| observe(Point::Optimization(point), f),
    );
    let targets = guarded_targets(body, None, &Default::default());
    lower_observed(&env, body, target, &targets, |point, f| {
        observe(Point::Lowering(point), f)
    });
    observe(Point::Exit, body);
}

#[cfg(test)]
struct Disagreement<'a> {
    point: Point,
    inputs: &'a [Value],
    expected: &'a Outcome,
    observed: &'a Outcome,
}

#[cfg(test)]
impl Disagreement<'_> {
    /// A refusal or an earlier, different discrepancy cannot reproduce a
    /// failure. A pass name is diagnostic only. Repeated passes and optional
    /// snapshot restores have distinct typed positions.
    fn reproduces(
        &self,
        candidate: &TirFunction,
        replay: &impl Fn(&mut TirFunction, &mut Observer<'_>),
    ) -> bool {
        let execute = |body: &TirFunction| Verified::new(body)?.run(self.inputs, 4096);
        if !execute(candidate).is_ok_and(|answer| answer == *self.expected) {
            return false;
        }
        let mut verdict = None;
        replay(&mut candidate.clone(), &mut |point, body| {
            if verdict.is_none() {
                match execute(body) {
                    Ok(result) if result == *self.expected => {}
                    Ok(result) => verdict = Some(point == self.point && result == *self.observed),
                    Err(_) => verdict = Some(false),
                }
            }
        });
        verdict == Some(true)
    }

    /// Greedy instruction deletion and same-type substitution. Every
    /// accepted change strictly decreases the number of instructions.
    /// Stable block order makes the witness independent of table order.
    fn reduce(
        &self,
        original: &TirFunction,
        replay: impl Fn(&mut TirFunction, &mut Observer<'_>),
    ) -> TirFunction {
        let mut best = original.clone();
        let mut order = best.block_ids().collect::<Vec<_>>();
        order.sort_unstable();
        'smaller: loop {
            for &block in &order {
                for index in (0..best.block(block).ops.len()).rev() {
                    let op = &best.block(block).ops[index];
                    let replacement = op.operands.iter().filter_map(|input| {
                        let [out] = op.results[..] else { return None };
                        let ty = best.value_types.get(input)?;
                        (Some(ty) == best.value_types.get(&out)).then_some((out, *input))
                    });
                    let mut improved = None;
                    for substitution in std::iter::once(None).chain(replacement.map(Some)) {
                        let mut candidate = best.clone();
                        let removed = candidate.block_mut(block).ops.remove(index);
                        for result in removed.results {
                            candidate.value_types.remove(&result);
                        }
                        if let Some((from, to)) = substitution {
                            let replace = |id: &mut ValueId| {
                                if *id == from {
                                    *id = to;
                                }
                            };
                            for bb in candidate.blocks_mut() {
                                for instruction in &mut bb.ops {
                                    instruction.operands.iter_mut().for_each(replace);
                                }
                                bb.terminator.for_each_value_mut(replace);
                            }
                        }
                        // An optimizer panic on a smaller input is a different defect.
                        // Preserve the already-observed discrepancy.
                        if std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                            self.reproduces(&candidate, &replay)
                        }))
                        .is_ok_and(|same| same)
                        {
                            improved = Some(candidate);
                            break;
                        }
                    }
                    if let Some(candidate) = improved {
                        best = candidate;
                        continue 'smaller;
                    }
                }
            }
            return best;
        }
    }
}

/// Check every pass in order against one immutable observation. Stops at the
/// first bad intermediate even when a later pass would repair it.
#[cfg(test)]
fn validate(
    body: &mut TirFunction,
    inputs: &[Vec<Value>],
    target: TargetInfo,
    expression: &str,
) -> Vec<Outcome> {
    let baseline = Observations::new(body, inputs, expression);
    let original = body.clone();
    transform(body, &target, &mut |point, func| {
        if let Some((index, observed)) = baseline.mismatch(format_args!("{point:?}"), func) {
            let inputs = &inputs[index];
            let expected = &baseline.expected[index];
            let failed = Disagreement {
                point,
                inputs,
                expected,
                observed: &observed,
            };
            let reduced = failed.reduce(&original, |f, check| transform(f, &target, check));
            let text = print_function_text(&reduced, &Default::default())
                .unwrap_or_else(|reason| format!("cannot relocate reduced function: {reason:?}"));
            panic!(
                "{point:?} {expression} {inputs:?}: expected {expected:?}, observed {observed:?}\n{target:?}\n{text}"
            );
        }
    });
    baseline.expected
}

/// HF-1029 and HF-214. A false arithmetic claim can leave the observed
/// answer unchanged on ordinary inputs, and the wrapping rewrite loses
/// information before there is a result to compare on the overflow edge.
#[test]
fn judge_checks_the_claim_even_when_the_result_is_unchanged() {
    use crate::tir::op_kinds_generated::ProofKind;
    let (mut body, _) = binary(OpCode::Add, [TirType::I64, TirType::I64]);
    let op = &mut body.block_mut(body.entry_block).ops[0];
    op.mark_proof(ProofKind::I64Exact);
    // HF-214: the exact result of an unbounded product remains int.
    // The same value refutes an attached finite range. Bool is distinct.
    assert!(op.mark_exact_result_proof(&TirType::I64));
    assert_eq!(check_scalar_result(op, &TirType::BigInt, None), Ok(1));
    assert!(check_scalar_result(op, &TirType::Bool, None).is_err());
    assert!(op.set_exact_result_range(Some(IntRange::INLINE)));
    assert!(
        check_scalar_result(op, &TirType::BigInt, None)
            .unwrap_err()
            .contains("ExactResultRange")
    );
    assert!(op.clear_exact_result_proof());
    let inputs = [Value::Int(i64::MAX), Value::Int(1)];
    let mut judge = Verified::new(&body).unwrap();
    assert!(judge.run(&inputs, 4).unwrap_err().contains("I64Exact"));
    let edge = [Value::Int(IntRange::INLINE.hi), Value::Int(1)];
    assert_eq!(
        judge.run(&edge, 4).unwrap(),
        Completion::Return(vec![Value::Int(IntRange::INLINE.hi + 1)])
    );
    body.block_mut(body.entry_block).ops[0].mark_proof(ProofKind::InlineInt);
    assert!(
        Verified::new(&body)
            .unwrap()
            .run(&edge, 4)
            .unwrap_err()
            .contains("InlineInt")
    );
}

/// An editable pass regression: deleting the sign of zero is invisible to
/// numeric equality, but changes the result's IEEE representation.
#[test]
fn text_sccp_preserves_negative_zero() {
    let text = r#"{
      "name":"negative_zero","callee_symbols":[],"return_abi":"value",
      "execution_context":"none","param_names":[],"param_types":[],"exact_param_types":[],
      "return_type":"F64","entry_block":0,"next_value":2,"next_block":1,
      "blocks":[[0,{"id":0,"args":[],"ops":[
        {"dialect":"Molt","opcode":"ConstFloat","payload":{"FloatBits":0},
         "operands":[],"results":[0]},
        {"dialect":"Molt","opcode":"Neg","operands":[0],"results":[1]}
      ],"terminator":{"Return":{"values":[1]}}}]],
      "value_types":[[0,"F64"],[1,"F64"]],"has_exception_handling":false,
      "label_id_map":[],"loop_roles":[],"loop_pairs":[],"loop_break_kinds":[],"loop_cond_blocks":[]
    }"#;
    let mut body = parse_function_text(text, &|_| None).unwrap();
    let input = [vec![]];
    let before = validate(&mut body, &input, TargetInfo::native_release_fast(), "-0.0");
    assert_eq!(before, [Outcome::Return(vec![Value::Float(-0.0)])]);
    assert!(
        !body
            .blocks()
            .flat_map(|b| &b.ops)
            .any(|op| op.opcode == OpCode::Neg)
    );
    // The reducer must keep the sign-producing instruction even if
    // another pass with the same printed label produces the same error.
    let result = body.fresh_value();
    body.value_types.insert(result, TirType::F64);
    let block = body.block_mut(body.entry_block);
    let Terminator::Return { values } = &mut block.terminator else {
        panic!("lost return")
    };
    block
        .ops
        .push(TirOp::new(OpCode::Pos, vec![values[0]], vec![result]));
    values[0] = result;
    let corrupt = |f: &mut TirFunction, check: &mut Observer<'_>| {
        for op in &mut f.block_mut(f.entry_block).ops {
            if op.opcode == OpCode::ConstFloat {
                op.payload = crate::tir::ops::OpPayload::float(0.0);
            }
        }
        check(
            Point::Optimization(PassBoundary::Applied {
                position: 1,
                pass: PassId::Sccp,
            }),
            f,
        );
    };
    let wrong = Outcome::Return(vec![Value::Float(0.0)]);
    let mut mismatch = Disagreement {
        point: Point::Optimization(PassBoundary::Applied {
            position: 0,
            pass: PassId::Sccp,
        }),
        inputs: &[],
        expected: &before[0],
        observed: &wrong,
    };
    assert!(!mismatch.reproduces(&body, &corrupt));
    // A different pipeline can put a different pass in the same slot.
    mismatch.point = Point::Optimization(PassBoundary::Applied {
        position: 1,
        pass: PassId::Gvn,
    });
    assert!(!mismatch.reproduces(&body, &corrupt));
    mismatch.point = Point::Optimization(PassBoundary::Applied {
        position: 1,
        pass: PassId::Sccp,
    });
    assert!(mismatch.reproduces(&body, &corrupt));
    let reduced = mismatch.reduce(&body, corrupt);
    assert_eq!(reduced.block(reduced.entry_block).ops.len(), 1);
    let serialized = print_function_text(&reduced, &Default::default()).unwrap();
    let parsed = parse_function_text(&serialized, &|_| None).unwrap();
    assert!(mismatch.reproduces(&parsed, &corrupt));
    assert!(
        parse_function_text(
            &text.replace("[0],\"results\":[1]", "[2],\"results\":[1]"),
            &|_| None
        )
        .is_err()
    );
    // A stale counter would let the next transformation reuse a live id.
    for counter in [r#""next_value":2"#, r#""next_block":1"#] {
        let stale = text.replace(counter, &format!("{}0", &counter[..counter.len() - 1]));
        assert!(parse_function_text(&stale, &|_| None).is_err());
    }
    assert!(Verified::new(&body).unwrap().run(&[], 0).is_err());
}

#[cfg(test)]
fn python_literal(value: &Value) -> String {
    match value {
        Value::Int(x) => x.to_string(),
        Value::Float(x) if x.is_finite() => format!("{x:?}"),
        Value::Float(x) if x.is_nan() => "float('nan')".into(),
        Value::Float(x) if x.is_sign_negative() => "-float('inf')".into(),
        Value::Float(_) => "float('inf')".into(),
        Value::Bool(true) => "True".into(),
        Value::Bool(false) => "False".into(),
        Value::Tuple(values) => {
            format!(
                "({},)",
                values
                    .iter()
                    .map(python_literal)
                    .collect::<Vec<_>>()
                    .join(", ")
            )
        }
        _ => panic!("generator left its scalar domain: {value:?}"),
    }
}

/// Augmented assignment rebinds the left operand. Observe truth before
/// and after so that a wrong value number or tag test after the join
/// cannot disappear behind a correct final arithmetic result.
#[cfg(test)]
fn observe_rebinding(body: &mut TirFunction, result: ValueId) {
    let old = body.fresh_value();
    let new = body.fresh_value();
    let negated = body.fresh_value();
    let tuple = body.fresh_value();
    for id in [old, new, negated] {
        body.value_types.insert(id, TirType::Bool);
    }
    body.value_types.insert(tuple, TirType::DynBox);
    let block = body.block_mut(body.entry_block);
    block
        .ops
        .insert(0, TirOp::new(OpCode::Bool, vec![ValueId(0)], vec![old]));
    block
        .ops
        .push(TirOp::new(OpCode::Bool, vec![result], vec![new]));
    block
        .ops
        .push(TirOp::new(OpCode::Not, vec![new], vec![negated]));
    block.ops.push(TirOp::new(
        OpCode::BuildTuple,
        vec![old, result, new, negated],
        vec![tuple],
    ));
    block.terminator = Terminator::Return {
        values: vec![tuple],
    };
}

/// Carry the two source values through a diamond in opposite orders.
/// Checking both results and the predicate distinguishes an inverted
/// branch from a lost parallel assignment at the join.
#[cfg(test)]
fn observe_selection(body: &mut TirFunction, result: ValueId) {
    use crate::tir::{TirBlock, TirValue};
    let yes = body.fresh_block();
    let no = body.fresh_block();
    let join = body.fresh_block();
    let condition = body.fresh_value();
    let first = body.fresh_value();
    let second = body.fresh_value();
    let tuple = body.fresh_value();
    body.value_types.insert(condition, TirType::Bool);
    for id in [first, second, tuple] {
        body.value_types.insert(id, TirType::DynBox);
    }
    let entry = body.block_mut(body.entry_block);
    entry
        .ops
        .push(TirOp::new(OpCode::Bool, vec![result], vec![condition]));
    entry.terminator = Terminator::CondBranch {
        cond: condition,
        then_block: yes,
        then_args: vec![],
        else_block: no,
        else_args: vec![],
    };
    for (id, order) in [(yes, [0, 1]), (no, [1, 0])] {
        body.insert_block(TirBlock {
            id,
            args: vec![],
            ops: vec![],
            terminator: Terminator::Branch {
                target: join,
                args: order.map(ValueId).to_vec(),
            },
        });
    }
    body.insert_block(TirBlock {
        id: join,
        args: [first, second]
            .map(|id| TirValue {
                id,
                ty: TirType::DynBox,
            })
            .to_vec(),
        ops: vec![TirOp::new(
            OpCode::BuildTuple,
            vec![result, first, second],
            vec![tuple],
        )],
        terminator: Terminator::Return {
            values: vec![tuple],
        },
    });
}

/// Exhaust the finite grammar
/// in increasing source size. At a given pass and operator the first wrong
/// answer has no shorter operand pair in this domain.
#[test]
fn generated_scalar_translation() {
    use OpCode::*;
    use Value::{Float, Int};
    let start = std::time::Instant::now();
    let small = [Int(0), Int(1), Int(-1), Int(2), Int(-3), Int(7)];
    let full = [
        Int(IntRange::INLINE.hi),
        Int(IntRange::INLINE.lo),
        Int(IntRange::INLINE.hi + 1),
    ];
    let floats = [Float(0.0), Float(-0.0), Float(0.5), Float(-1.5), Float(0.1)];
    let mut total = 0;
    let mut late = 0;
    let mut reached = molt_ir::deterministic_hash::HashSet::default();
    let table = molt_ir::FunctionTable::default();
    let operators = [
        (Add, "+"),
        (Sub, "-"),
        (Mul, "*"),
        (Div, "/"),
        (FloorDiv, "//"),
        (Mod, "%"),
        (Eq, "=="),
        (Ne, "!="),
        (Lt, "<"),
        (Le, "<="),
        (Gt, ">"),
        (Ge, ">="),
        (BitAnd, "&"),
        (BitOr, "|"),
        (BitXor, "^"),
        (Shl, "<<"),
        (Shr, ">>"),
        (InplaceAdd, "+="),
        (InplaceSub, "-="),
        (InplaceMul, "*="),
    ];
    // Compose operations closed over small integral inputs. The inner
    // result and an original argument meet again after the expansion's
    // control-flow join. An incorrect live-in can survive every isolated
    // binary case. Keep the domain closed even for two multiplications.
    let integral = operators.into_iter().filter(|&(code, _)| {
        code.arithmetic().map(OpCode::from) == Some(code)
            || opcode_canonical_kind_table(code)
                .and_then(molt_ir::OpKind::bitwise)
                .is_some()
    });
    let compositions = integral.clone().flat_map(|(code, symbol)| {
        integral
            .clone()
            .map(move |outer| (code, symbol, false, Some(outer)))
    });
    let singles = operators.into_iter().flat_map(|(code, symbol)| {
        let comparison = opcode_canonical_kind_table(code)
            .and_then(molt_ir::OpKind::rich_comparison)
            .is_some();
        std::iter::once((code, symbol, false, None))
            .chain(comparison.then_some((code, symbol, true, None)))
    });
    for (index, (code, symbol, select, outer)) in singles.chain(compositions).enumerate() {
        let mut domain = small.to_vec();
        if outer.is_none() && !matches!(code, Mul | InplaceMul | Shl) {
            domain.extend_from_slice(&full);
        }
        if outer.is_none()
            && matches!(
                code,
                Add | Sub
                    | Mul
                    | InplaceAdd
                    | InplaceSub
                    | InplaceMul
                    | Div
                    | FloorDiv
                    | Mod
                    | Eq
                    | Ne
                    | Lt
                    | Le
                    | Gt
                    | Ge
            )
        {
            domain.extend_from_slice(&floats);
        }
        // NaN is an unordered value. Keep the Python comparison
        // independently observable even if an optimizer folds the inputs.
        if opcode_canonical_kind_table(code)
            .and_then(molt_ir::OpKind::rich_comparison)
            .is_some()
        {
            domain.extend([
                Float(f64::NAN),
                Float(f64::INFINITY),
                Float(f64::NEG_INFINITY),
            ]);
        }
        if !matches!(code, Shl | Shr) {
            domain.extend([Value::Bool(false), Value::Bool(true)]);
        }
        let mut inputs = Vec::new();
        for a in &domain {
            for b in &domain {
                inputs.push(vec![a.clone(), b.clone()]);
            }
        }
        inputs.sort_by_cached_key(|pair| {
            python_literal(&pair[0]).len() + python_literal(&pair[1]).len()
        });
        let (mut original, result) = binary(code, [TirType::DynBox, TirType::DynBox]);
        let rebind = matches!(code, InplaceAdd | InplaceSub | InplaceMul);
        if rebind {
            observe_rebinding(&mut original, result);
        } else if select {
            observe_selection(&mut original, result);
        }
        let expression = if let Some((outer_code, outer_symbol)) = outer {
            let output = original.fresh_value();
            original.value_types.insert(output, TirType::DynBox);
            let block = original.block_mut(original.entry_block);
            block.ops.push(TirOp::new(
                outer_code,
                vec![result, ValueId(0)],
                vec![output],
            ));
            block.terminator = Terminator::Return {
                values: vec![output],
            };
            format!("(x {symbol} y) {outer_symbol} x")
        } else {
            format!("x {symbol} y")
        };
        let initial_blocks = original.block_count();
        let text = print_function_text(&original, &table).unwrap();
        let mut body = parse_function_text(&text, &|_| None).unwrap();
        assert_eq!(print_function_text(&body, &table).unwrap(), text);
        let expected = validate(
            &mut body,
            &inputs,
            TargetInfo::native_release_fast(),
            &expression,
        );
        let llvm = validate(
            &mut original,
            &inputs,
            TargetInfo::llvm_release_fast(),
            &expression,
        );
        assert_eq!(llvm, expected);
        assert!(
            original.block_count() > initial_blocks,
            "{code:?} did not expand on LLVM"
        );
        assert!(
            body.block_count() > initial_blocks,
            "{code:?} did not expand"
        );
        let text = print_function_text(&body, &table).unwrap();
        let replay = parse_function_text(&text, &|_| None).unwrap();
        assert_eq!(print_function_text(&replay, &table).unwrap(), text);
        let mut verified = Verified::new(&replay).unwrap();
        late += body.blocks().map(|block| block.ops.len()).sum::<usize>();
        // Execute the same parameterized Python function in CPython and the
        // product. Printing keeps erasure of the assertion observable.
        if rebind {
            println!("PY> def binary_{index}(x, y):");
            println!("PY>     old = bool(x)");
            println!("PY>     x {symbol} y");
            println!("PY>     new = bool(x)");
            println!("PY>     return old, x, new, not new");
        } else if select {
            println!("PY> def binary_{index}(x, y):");
            println!("PY>     truth = x {symbol} y");
            println!("PY>     if truth:");
            println!("PY>         first, second = x, y");
            println!("PY>     else:");
            println!("PY>         first, second = y, x");
            println!("PY>     return truth, first, second");
        } else {
            println!("PY> def binary_{index}(x, y): return {expression}");
        }
        println!("PY> for x, y, want in (");
        for (args, answer) in inputs.iter().zip(expected) {
            assert_eq!(
                verified
                    .run_observed(args, 4096, |code| {
                        reached.insert(code);
                    })
                    .unwrap(),
                answer
            );
            let left = python_literal(&args[0]);
            let right = python_literal(&args[1]);
            let expected = match answer {
                Outcome::Return(values) => {
                    let [value] = &values[..] else {
                        panic!("expected one result")
                    };
                    python_literal(value)
                }
                Outcome::Raised(kind) => format!("'{}'", kind.exception().name()),
            };
            println!("PY>     ({left}, {right}, {expected}),");
            total += 1;
        }
        println!("PY> ):");
        println!("PY>     try:");
        println!("PY>         result = binary_{index}(x, y)");
        for fault in [NumericFault::ZeroDivisor, NumericFault::NegativeShift] {
            let kind = fault.exception();
            println!("PY>     except {}:", kind.name());
            println!("PY>         result = '{}'", kind.name());
        }
        println!("PY>     print({index}, repr(x), repr(y), repr(result))");
        println!("PY>     assert repr(result) == repr(want), (x, '{expression}', y, result, want)");
    }
    let exercised = ALL_OPCODES
        .iter()
        .copied()
        .filter(|code| reached.contains(code))
        .collect::<Vec<_>>();
    eprintln!(
        "executed {}/{} distinct late opcodes {exercised:?}",
        exercised.len(),
        ALL_OPCODES.len()
    );
    eprintln!(
        "translated {total} scalar cases, {late} late operations in {:?}",
        start.elapsed()
    );
}
