//! The late lowering stage of TIR (HF-821): value-level fast paths written once,
//! as representation-level control flow, for every backend that consumes final
//! TIR. Backends then only select instructions; the NaN-box meaning of each
//! primitive comes from molt-codegen-abi's shared generators.
//!
//! `Add`, `Sub`, `Mul` and their in-place forms on boxed words take an
//! inline-int arm and a float arm. Two 47-bit payloads add and subtract
//! exactly in i64; their product may not, so the multiplication arm uses
//! `CheckedMul` and leaves for the runtime on overflow:
//!
//! ```text
//!   %r = Add %a, %b                          ; both boxed words
//! becomes
//!   %ta = IsInlineInt %a ; cond_br %ta, ^check_b, ^float_a
//! ^check_b: %tb = IsInlineInt %b ; cond_br %tb, ^int, ^float_a
//! ^int:   %x = UnboxInlineInt %a ; %y = UnboxInlineInt %b
//!         %s = Add %x, %y                    ; exact in i64: two 47-bit payloads
//!         %r1 = BoxVal %s                    ; inline if it fits, else a heap int
//!         br ^join(%r1)
//! ^float_a: %fa = IsFloatWord %a ; cond_br %fa, ^float_b, ^slow
//! ^float_b: %fb = IsFloatWord %b ; cond_br %fb, ^float, ^slow
//! ^float: %u = UnboxFloatWord %a ; %v = UnboxFloatWord %b
//!         %f = Add %u, %v ; %r2 = BoxVal %f  ; a float word is its own bits
//!         br ^join(%r2)
//! ^slow:  %r3 = CallRuntime[molt_add] %a, %b ; br ^join(%r3)
//! ^join(%r):  the rest of the block, then its terminator
//! ```
//!
//! Two mixed arms follow, one per order, for a float and an inline int: the
//! int payload converts exactly (`IntToFloat`; |x| < 2**46) and the float op
//! computes, as CPython converts the int first. True division (`Div`) has no
//! int arm: two inline ints convert and divide in F64, which is CPython's
//! correctly rounded quotient below 2**53; F64 division raises on a zero
//! divisor. An operand proven an exact int takes no arm that reads it as a
//! float payload, and one proven an exact float none that reads it as an int.
//! Floor division (`FloorDiv`) and modulo (`Mod`) take the int arm, which
//! leaves for the runtime on a zero divisor so the int ZeroDivisionError is
//! raised; modulo also takes the float and mixed arms. The raw ops follow
//! Python's floor and sign rules in the backend's division lane.
//!
//! A comparison (`Eq`, `Ne`, `Lt`, `Le`, `Gt`, `Ge`) takes the same shape. Its
//! fast arm compares the two payloads, which order exactly as the ints do, and
//! boxes the raw `Bool` as a bool word; the slow arm calls the comparison's
//! runtime entry, which runs the rich-comparison protocol.
//!
//! One operand may instead be a raw value in the inline window (`RawI64Safe`,
//! such as the literal in `n - 1`). It needs no tag test and feeds the fast arm
//! as it is; the slow arm boxes it with `BoxInlineInt` (which cannot raise) for
//! the runtime entry, which takes words.
//!
//! A comparison also takes a full-range raw int (`RawI64FullDeopt`: the
//! counter of `for i in range(n)` when `n` is unknown), in its int arm only:
//! comparing cannot overflow, and the int's conversion to float is inexact
//! past 2**53. The slow arm boxes it with `BoxVal`.
//!
//! `Add`, `Sub` and `Mul` take a full-range raw int through a checked op:
//! `CheckedAdd` or `CheckedMul` yields the wrapped result and an overflow
//! flag, and the arm leaves for the runtime when the flag is set. A
//! subtraction adds the negated right operand: an inline payload negates
//! exactly; a full-range right operand has
//! no exact negation (`i64::MIN`) and keeps the runtime entry. Two raw
//! operands stay the backend's raw lane.
//!
//! A shift (`Shl`, `Shr`) takes an int arm only:
//!
//! ```text
//!   %r = Shr %a, %c                          ; %a boxed, %c a raw inline int
//! becomes
//!   %ta = IsInlineInt %a ; cond_br %ta, ^int, ^slow
//! ^int:   %x = UnboxInlineInt %a
//!         %ge = Ge %c, 0 ; cond_br %ge, ^hi, ^slow
//! ^hi:    %le = Le %c, 63 ; cond_br %le, ^shift, ^slow
//! ^shift: %s = Shr %x, %c                    ; floors, as Python's `>>` does
//!         %r1 = BoxVal %s ; br ^join(%r1)
//! ^slow:  %r2 = CallRuntime[molt_rshift] %a, box(%c) ; br ^join(%r2)
//! ```
//!
//! A full-range value shifts right only inside the inline window (two more
//! compares), so the machine shift's result is an inline int by construction.
//! `x << c` is the checked product `x * (1 << c)` for a count in `[0, 45]`:
//! the power of two is an inline int and the product's overflow flag sends a
//! result past i64 to the runtime. A negative count (ValueError), a larger
//! count and a big int are the runtime's.
//!
//! Truthiness, `Bool` on a boxed word:
//!
//! ```text
//!   %t = Bool %x
//! becomes
//!   %tb = IsBoolWord %x ; cond_br %tb, ^bool, ^check_int
//! ^bool:      %t1 = UnboxBoolWord %x ; br ^join(%t1)
//! ^check_int: %ti = IsInlineInt %x ; cond_br %ti, ^int, ^slow
//! ^int:       %p = UnboxInlineInt %x ; %t2 = Ne %p, 0 ; br ^join(%t2)
//! ^slow:      %t3 = Bool %x                  ; the op's own lowering, unchanged
//! ^join(%t):  the rest of the block, then its terminator
//! ```
//!
//! The original result id becomes the join's argument, so no use is renamed.
//! No existing value changes representation: before it splits a block, the
//! stage marks each op whose integer results are proven inline
//! (`record_inline_int_proofs`), and the representation plan reads the mark. An in-place op on two ints has no
//! dunder to try, so both forms share the fast arm; the slow arm calls the op's
//! own runtime entry (`TirOp::numeric_runtime`), which tries `__i<op>__` first.
//! A failed heap box or a raising `__bool__` leaves a pending exception, which
//! the `CheckException` that already follows the op observes in the join.
//! Truthiness keeps the original `Bool` as its slow arm until `CallRuntime` can
//! carry a raw-bits result through type refinement.

use crate::tir::op_kinds_generated::ProofKind;
use crate::tir::op_semantics::{Arithmetic, NumericDomain};
use std::cell::OnceCell;

use molt_ir::backend_environment::{BackendEnv, BackendEnvironment};
use molt_ir::deterministic_hash::{HashMap, HashSet};

use super::PassStats;
use super::spliced_frame::OperationBracket;
use crate::tir::blocks::{BlockId, Terminator, TirBlock};
use crate::tir::function::TirFunction;
use crate::tir::op_kinds_generated::{
    ExceptionEdgeKind, FastPathExpansionRule, ReprRawI64FullDeoptSeedRule,
    opcode_fast_path_expansion_rule_table, opcode_repr_raw_i64_full_deopt_seed_rule_table,
    opcode_requires_i64_shift_count_guard_table,
};
use crate::tir::ops::{OpCode, TirOp};
use crate::tir::types::TirType;
use crate::tir::values::{TirValue, ValueId};
use molt_ir::ir::{CompiledCallArguments, GuardedDispatch};
use molt_ir::repr::Repr;
use molt_ir::tir::call_targets::guarded_dispatch;

/// Where an operation's inline fast path pays. The inline form is a speed
/// choice, so it belongs in code that can repeat: every loop, and every
/// ordinary block of hot code. Run-once code outside a loop takes the compact
/// form, a call of the runtime entry, and so does a block that only an
/// exception reaches: it runs once for each raise, which costs far more than
/// the call. A handler that goes back into its loop is in the loop.
///
/// The one placement rule: value-level expansions, inline site bodies such as
/// the sequence iterator step, and the reference-count transitions of every
/// backend read it.
pub enum FastPathBlocks {
    /// Hot code: every block but these.
    Except(HashSet<BlockId>),
    /// Run-once code: these blocks.
    Only(HashSet<BlockId>),
}

impl FastPathBlocks {
    /// The rule for `func`; `loops` is read only when the answer needs it.
    pub fn of<'a>(
        func: &TirFunction,
        loops: impl FnOnce() -> &'a crate::tir::analysis::LoopForestResult,
    ) -> Self {
        if !func.code_temperature.inline_fast_paths() {
            return Self::Only(loops().bodies.values().flatten().copied().collect());
        }
        let ordinary = crate::tir::dominators::reachable_blocks_with(
            func,
            crate::tir::dominators::CfgEdgePolicy::TerminatorOnly,
        );
        let mut exceptional: HashSet<BlockId> = func
            .block_ids()
            .filter(|block| !ordinary.contains(block))
            .collect();
        if !exceptional.is_empty() {
            for block in loops().bodies.values().flatten() {
                exceptional.remove(block);
            }
        }
        Self::Except(exceptional)
    }

    pub fn contains(&self, block: BlockId) -> bool {
        match self {
            Self::Except(blocks) => !blocks.contains(&block),
            Self::Only(blocks) => blocks.contains(&block),
        }
    }
}

/// Why an `IterNextUnboxed`'s iterable has no proven kind, for the build
/// diagnostic (call_anatomy.md 4.5a: a lost fact says why).
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum UnprovenIterable {
    /// The iterable is a parameter of the function.
    Parameter,
    /// The iterable is an element read from a container or another iterator.
    ContainerElement,
    /// The iterable joins values from several predecessors.
    JoinOfKinds,
    /// Another operation produced the iterable.
    OpaqueProducer(OpCode),
}

impl UnprovenIterable {
    fn describe(self) -> String {
        match self {
            Self::Parameter => "parameter".to_string(),
            Self::ContainerElement => "container element".to_string(),
            Self::JoinOfKinds => "join of kinds".to_string(),
            Self::OpaqueProducer(opcode) => format!("opaque producer ({opcode:?})"),
        }
    }
}

/// Expand every `IterNextUnboxed` where a fast path pays ([`FastPathBlocks`])
/// into the inline sequence step and its miss:
///
/// ```text
///   [link ops]                                ; the step's frame bracket, if any
///   %e, %d = IterNextUnboxed %it
///   [pop]
///   check_exception (Origin) -> handler
///   rest...
/// becomes
///   %item, %hit = SequenceIterStep %it        ; runs no Python, raises nothing
///   %f = ConstBool false
///   cond_br %hit, ^join(%item, %f), ^miss
/// ^miss: [link ops]
///        %e1, %d1 = IterNextUnboxed %it       ; the runtime step
///        [pop]
///        check_exception (Origin) -> handler
///        br ^join(%e1, %d1)
/// ^join(%e, %d): rest...
/// ```
///
/// The inline arm admits only the runtime's sequence iterators over a list,
/// tuple or unit range (`molt_codegen_abi::iter_step`), whose step runs no
/// Python, so nothing can observe a frame there: the bracket and the step's
/// own check cover the miss alone (spliced_frames.md 4.4). A check that also
/// services asynchronous work stays in the join. The expansion holds in every
/// concurrency mode: a free-threaded runtime's site emits only the miss
/// (iter_step G5), so every step takes the miss arm.
///
/// With `TIR_OPT_STATS=1` it reports, per site, why the iterable stays
/// unproven and whether the step was expanded. A proven list or range loop
/// never reaches here: `iter_devirt` and `range_devirt` already made it an
/// index loop.
pub fn expand_iter_steps(environment: &BackendEnvironment, func: &mut TirFunction) -> PassStats {
    let mut stats = PassStats::default();
    let mut sites: Vec<(BlockId, usize)> = Vec::new();
    for (block, body) in func.block_entries() {
        for (index, op) in body.ops.iter().enumerate() {
            if op.opcode == OpCode::IterNextUnboxed {
                sites.push((block, index));
            }
        }
    }
    if sites.is_empty() {
        return stats;
    }
    sites.sort_unstable();
    let loops = std::cell::OnceCell::new();
    let placement = FastPathBlocks::of(func, || {
        loops.get_or_init(|| {
            <crate::tir::analysis::LoopForest as crate::tir::analysis::Analysis>::compute(func)
        })
    });
    if environment.enabled(BackendEnv::TIR_OPT_STATS) {
        report_iter_steps(func, &sites, &placement);
    }
    sites.retain(|&(block, _)| placement.contains(block));
    if sites.is_empty() {
        return stats;
    }
    // A bracket's pop names its record count as a constant.
    let bracketed = func
        .blocks()
        .flat_map(|block| &block.ops)
        .any(|op| op.runtime == Some(molt_ir::runtime_fn_generated::RuntimeFn::SplicedFramePop));
    let ranges = bracketed.then(|| {
        let facts = super::value_identity::ScalarFacts::new(func);
        super::value_range::compute_with_scalar_facts(Some(environment), &facts)
    });
    let mut moved_terminators: HashMap<BlockId, BlockId> = HashMap::default();
    // The last site of a block first: an earlier site's index stays valid.
    for &(block, index) in sites.iter().rev() {
        let join = expand_iter_step(func, block, index, ranges.as_ref());
        moved_terminators.entry(block).or_insert(join);
        stats.ops_added += 2;
        stats.values_changed += 1;
    }
    func.remap_loop_terminators(&moved_terminators);
    stats
}

/// Expand the `IterNextUnboxed` at `index` of `block` (`expand_iter_steps`);
/// answers the join, which now ends with the block's terminator.
fn expand_iter_step(
    func: &mut TirFunction,
    block: BlockId,
    index: usize,
    ranges: Option<&crate::tir::ValueRangeResult>,
) -> BlockId {
    let Split {
        op,
        rest,
        terminator,
    } = split(func, block, index);
    let span = op.source_span;
    let (&[iterator], &[element, done]) = (op.operands.as_slice(), op.results.as_slice()) else {
        panic!("IterNextUnboxed takes one iterator and answers [element, done]");
    };
    let mut tail = rest.into_iter().peekable();
    let bracket = ranges.and_then(|ranges| {
        OperationBracket::take(&mut func.block_mut(block).ops, &mut tail, ranges)
    });
    // The step's own Origin check observes only the runtime step.
    let check = tail.next_if(|next| {
        next.opcode == OpCode::CheckException
            && next.exception_edge_kind() == Some(ExceptionEdgeKind::Origin)
            && !next.is_async_work_poll()
    });

    let element_type = func
        .value_types
        .get(&element)
        .cloned()
        .unwrap_or(TirType::DynBox);
    let item = fresh_typed(func, element_type.clone());
    let hit = fresh_typed(func, TirType::Bool);
    let not_done = fresh_typed(func, TirType::Bool);
    let miss = func.fresh_block();
    let join = func.fresh_block();
    end_block(
        func,
        block,
        vec![
            new_op(
                OpCode::SequenceIterStep,
                vec![iterator],
                vec![item, hit],
                span,
            ),
            TirOp::const_bool(false, not_done).with_span(span),
        ],
        Terminator::CondBranch {
            cond: hit,
            then_block: join,
            then_args: vec![item, not_done],
            else_block: miss,
            else_args: Vec::new(),
        },
    );

    let runtime_element = fresh_typed(func, element_type.clone());
    let runtime_done = fresh_typed(func, TirType::Bool);
    let mut runtime_step = op;
    runtime_step.results = vec![runtime_element, runtime_done];
    let mut miss_ops = match bracket {
        Some(bracket) => bracket.surround(vec![runtime_step]),
        None => vec![runtime_step],
    };
    miss_ops.extend(check);
    func.insert_block(TirBlock {
        id: miss,
        args: Vec::new(),
        ops: miss_ops,
        terminator: Terminator::Branch {
            target: join,
            args: vec![runtime_element, runtime_done],
        },
    });
    func.insert_block(TirBlock {
        id: join,
        args: vec![
            TirValue {
                id: element,
                ty: element_type,
            },
            TirValue {
                id: done,
                ty: TirType::Bool,
            },
        ],
        ops: tail.collect(),
        terminator,
    });
    join
}

/// The producer class of the iterable behind `iterator`: through a `GetIter`
/// to its source, then the source's definition.
fn unproven_iterable(func: &TirFunction, iterator: ValueId) -> UnprovenIterable {
    let definition = |value: ValueId| -> Option<(BlockId, Option<&TirOp>)> {
        for (block, body) in func.block_entries() {
            if body.args.iter().any(|arg| arg.id == value) {
                return Some((block, None));
            }
            if let Some(op) = body.ops.iter().find(|op| op.results.contains(&value)) {
                return Some((block, Some(op)));
            }
        }
        None
    };
    // Through value copies and the `GetIter` to the iterable's own producer.
    let mut value = iterator;
    for _ in 0..func.block_count().max(1) * 4 {
        let source = match definition(value) {
            Some((_, Some(op))) if matches!(op.opcode, OpCode::GetIter | OpCode::Copy) => {
                op.operands.first().copied()
            }
            _ => None,
        };
        let Some(source) = source else { break };
        value = source;
    }
    match definition(value) {
        Some((block, None)) if block == func.entry_block => UnprovenIterable::Parameter,
        Some((_, None)) | None => UnprovenIterable::JoinOfKinds,
        Some((_, Some(op))) => match op.opcode {
            OpCode::Index
            | OpCode::IterNextUnboxed
            | OpCode::IterNextUnpack2
            | OpCode::UnpackSequence => UnprovenIterable::ContainerElement,
            opcode => UnprovenIterable::OpaqueProducer(opcode),
        },
    }
}

fn report_iter_steps(func: &TirFunction, sites: &[(BlockId, usize)], placement: &FastPathBlocks) {
    let mut text = String::new();
    for &(block, index) in sites {
        let op = &func.block(block).ops[index];
        let line = op
            .source_site()
            .map_or_else(|| "?".to_string(), |site| site.line.to_string());
        let reason = op.operands.first().map_or_else(
            || "no operand".to_string(),
            |&it| unproven_iterable(func, it).describe(),
        );
        let placed = if placement.contains(block) {
            "inline step placed"
        } else {
            "runtime call kept: run-once or exceptional code outside a loop"
        };
        text.push_str(&format!(
            "[iter_step] {} line {line}: unproven iterable ({reason}); {placed}\n",
            func.name
        ));
    }
    eprint!("{text}");
}

/// A checked op whose operand the representation plan keeps boxed.
///
/// `checked_int_loops` selects `CheckedAdd`/`CheckedMul` for operands it
/// expects to be raw carriers; the representation plan can still box one, for
/// example a loop counter stored into an object field (a full-width int must
/// keep one object per binding). A machine add cannot take a boxed word, so
/// such an op is the plain `Add`/`Mul` (exact on every input), whose overflow
/// flag is constantly false, and the numeric expansion below gives it its
/// inline-int arm. Without this the backend called the runtime add on every
/// iteration (struct_point, 2026-11-29: two `molt_add` calls per iteration).
/// `MOLT_CHECKED_INT_LOOPS_STATS=1` names each demoted site and its operand.
fn demote_boxed_checked_ops(environment: &BackendEnvironment, func: &mut TirFunction) -> usize {
    let checked = |op: &TirOp| op.opcode.checked_operation().is_some();
    if !func.blocks().flat_map(|block| &block.ops).any(checked) {
        return 0;
    }
    let facts = super::value_identity::ScalarFacts::new(func);
    let vr = super::value_range::compute_with_scalar_facts(Some(environment), &facts);
    let repr = crate::representation_facts::repr_by_value_from(&facts, Some(&vr));
    drop(facts);
    let report = environment.enabled(BackendEnv::MOLT_CHECKED_INT_LOOPS_STATS);
    let function_name = report.then(|| func.name.clone());
    let mut demoted = 0;
    let mut text = String::new();
    let mut block_ids: Vec<BlockId> = func.block_ids().collect();
    block_ids.sort_unstable();
    for block_id in block_ids {
        let block = func.get_block_mut(block_id).expect("listed block exists");
        let mut index = 0;
        while index < block.ops.len() {
            let op = &block.ops[index];
            let boxed = op
                .operands
                .iter()
                .copied()
                .find(|&operand| is_boxed_word(&repr, operand));
            if !checked(op) || op.results.len() != 2 {
                index += 1;
                continue;
            }
            let Some(boxed) = boxed else {
                index += 1;
                continue;
            };
            let flag = op.results[1];
            let op = &mut block.ops[index];
            op.opcode = op
                .opcode
                .checked_operation()
                .expect("only checked ops reach demotion");
            op.results.truncate(1);
            if let Some(function_name) = &function_name {
                text.push_str(&format!(
                    "[checked_int_loops] func '{}' {block_id:?}: {:?} takes boxed operand %{}; \
                     the plain op's inline-int arm replaces the machine op\n",
                    function_name, op.opcode, boxed.0
                ));
            }
            let never = TirOp::const_bool(false, flag);
            block.ops.insert(index + 1, never);
            demoted += 1;
            index += 2;
        }
    }
    if report && !text.is_empty() {
        eprint!("{text}");
    }
    demoted
}

/// Expand every eligible op of `func`. Requires: the module phase is complete
/// and drops are not inserted; `func` belongs to a target whose backend
/// consumes final TIR.
pub fn run(
    environment: &BackendEnvironment,
    func: &mut TirFunction,
    targets: &GuardedTargets,
) -> PassStats {
    let mut stats = PassStats::default();
    stats.values_changed += demote_boxed_checked_ops(environment, func);
    let hot = func.code_temperature.inline_fast_paths();
    // The verifier and both emitters admit executable blocks. Structural
    // loop or region labels can survive unreachable-code pruning along
    // with dead ops whose SSA inputs no longer exist.
    let mut pending: Vec<_> = crate::tir::dominators::executable_reverse_postorder(func)
        .into_iter()
        .filter_map(|id| {
            let block = func.block(id);
            let eligible = block.ops.iter().filter(|op| may_expand(op, targets));
            let mut required = false;
            let mut optional = false;
            for op in eligible {
                if requires_expansion(op) {
                    required = true;
                } else {
                    optional = true;
                }
                if required && optional {
                    break;
                }
            }
            (required || optional).then_some((id, required, optional))
        })
        .collect();
    if pending.is_empty() {
        return stats;
    }

    let facts = super::value_identity::ScalarFacts::new(func);
    let placement = if hot || pending.iter().any(|&(_, _, optional)| optional) {
        FastPathBlocks::of(func, || facts.loops())
    } else {
        FastPathBlocks::Only(HashSet::default())
    };
    pending.retain_mut(|(id, required, optional)| {
        *optional &= placement.contains(*id);
        *required || *optional
    });
    if pending.is_empty() {
        return stats;
    }
    let vr = super::value_range::compute_with_scalar_facts(Some(environment), &facts);
    let repr = crate::representation_facts::repr_by_value_from(&facts, Some(&vr));
    let exact = facts.types();
    let unbased = unbased_int_flags(func);
    let allowed = |op: &TirOp, optional| optional || requires_expansion(op);
    if !pending.iter().any(|(block, _, optional)| {
        func.block(*block).ops.iter().any(|op| {
            allowed(op, *optional) && expansion_of(op, &repr, exact, targets, &unbased).is_some()
        })
    }) {
        return stats;
    }
    // Capture the original body's exception and range proofs before the first rewrite.
    let implicit_handler_words = if pending.iter().any(|(block, _, _)| {
        func.block(*block).ops.iter().any(|op| {
            guarded_target(op)
                .and_then(|target| targets.get(&target))
                .is_some_and(|facts| !facts.callback_free)
        })
    }) {
        facts.implicit_handler_call_results()
    } else {
        HashSet::default()
    };
    let raise = super::check_exception_elim::classify::RaiseFacts::from_scalar_facts(facts);
    let exact = raise.exact_types();
    record_inline_int_proofs(func, &repr, &vr, exact);
    pending.sort_unstable_by_key(|(block, _, _)| *block);
    let exception_labels = std::cell::OnceCell::new();
    let mut moved_terminators = HashMap::default();
    for (block, _, optional) in pending {
        let plan = |op: &TirOp| {
            allowed(op, optional)
                .then(|| expansion_of(op, &repr, exact, targets, &unbased))
                .flatten()
        };
        let Some((index, mut expansion)) = func
            .block(block)
            .ops
            .iter()
            .enumerate()
            .find_map(|(index, op)| plan(op).map(|e| (index, e)))
        else {
            continue;
        };

        // Own one cursor over the original suffix. Each expansion emits only
        // its local CFG and hands the cursor to its continuation block.
        let Split {
            mut op,
            rest,
            terminator,
        } = split(func, block, index);
        let mut tail = rest.into_iter().peekable();
        let mut current = block;
        loop {
            // Comparisons and truth tests return immediate booleans. Their
            // representation arms cannot allocate or observe a spliced frame.
            let fast_arms_are_immediate = match &expansion {
                Expansion::Numeric { arms, .. } => arms.iter().all(|arm| arm.raw == TirType::Bool),
                Expansion::Truthiness => true,
                _ => false,
            };
            let bracket = if fast_arms_are_immediate {
                let prefix = &mut func.block_mut(current).ops;
                OperationBracket::take(prefix, &mut tail, &vr)
            } else {
                None
            };
            current = match expansion {
                Expansion::Numeric {
                    arms,
                    operands,
                    raw_result,
                } => {
                    let exact_operands = op
                        .operands
                        .iter()
                        .map(|operand| exact.get(operand).cloned())
                        .collect();
                    expand_numeric(
                        func,
                        current,
                        op,
                        &arms,
                        operands,
                        raw_result,
                        exact_operands,
                        &raise,
                    )
                    .publish_frames(func, bracket)
                }
                Expansion::FloatSqrt { operand } => expand_float_sqrt(func, current, op, operand),
                Expansion::Truthiness => {
                    expand_truthiness(func, current, op).publish_frames(func, bracket)
                }
                Expansion::RenderedInt => expand_rendered_int(func, current, op),
                Expansion::PackedAccess(access) => expand_packed_access(func, current, op, access),
                Expansion::CapturedCall {
                    closure: Some(closure),
                    callback_free: true,
                } => {
                    let (environment, call) = captured_direct_call(func, op, closure);
                    let ops = &mut func.block_mut(current).ops;
                    stats.ops_added += usize::from(environment.is_some());
                    ops.extend(environment);
                    ops.push(call);
                    current
                }
                Expansion::CapturedCall {
                    closure,
                    callback_free,
                } => expand_guarded_call(
                    func,
                    current,
                    op,
                    closure,
                    callback_free,
                    tail.peek(),
                    &exception_labels,
                    &implicit_handler_words,
                ),
            };
            // A replacement counts as a change even when it adds no ops.
            stats.values_changed += 1;
            let body = func.block_mut(current);
            let next = tail.by_ref().find_map(|op| {
                if let Some(expansion) = plan(&op) {
                    Some((op, expansion))
                } else {
                    body.ops.push(op);
                    None
                }
            });
            let Some((next_op, next_expansion)) = next else {
                body.terminator = terminator;
                break;
            };
            op = next_op;
            expansion = next_expansion;
        }
        if block != current {
            moved_terminators.insert(block, current);
        }
    }
    func.remap_loop_terminators(&moved_terminators);
    stats
}

fn requires_expansion(op: &TirOp) -> bool {
    packed_access(op).is_some() || guarded_dispatch(op) == Some(GuardedDispatch::Required)
}

fn may_expand(op: &TirOp, targets: &GuardedTargets) -> bool {
    if packed_access(op).is_some()
        || sqrt_call_operand(op).is_some()
        || op.origin == Some(molt_ir::OpKind::IntFromStrOfObj)
    {
        return true;
    }
    match opcode_fast_path_expansion_rule_table(op.opcode) {
        FastPathExpansionRule::None => false,
        FastPathExpansionRule::GuardedCall => {
            guarded_target(op).is_some_and(|id| targets.contains_key(&id))
        }
        _ => true,
    }
}

/// Record on each op the proof that its integer results fit the inline window.
///
/// The range analysis proves a loop's induction variable from the loop's
/// shape: a guard block, a body path and a latch. Expansion splits body
/// blocks, so an analysis that runs afterwards (drop insertion, a backend's
/// carrier plan) no longer recognizes the loop and would carry the variable
/// as a possible big int: reference counts on every iteration and a runtime
/// call for `i < n` and `i + 1`. The proof is about the value, not the block
/// it sits in, so it stays true; this stage is the last point where it can be
/// read, and the op is where it travels. Phis and copies need no mark: the
/// plan derives them from their sources.
fn record_inline_int_proofs(
    func: &mut TirFunction,
    repr: &HashMap<ValueId, Repr>,
    ranges: &crate::tir::ValueRangeResult,
    exact: &HashMap<ValueId, TirType>,
) {
    let is_int = |func: &TirFunction, value: ValueId| {
        matches!(
            func.value_types.get(&value),
            Some(TirType::I64 | TirType::BigInt)
        )
    };
    let proven: Vec<(BlockId, usize)> = func
        .block_entries()
        .flat_map(|(block, body)| {
            body.ops
                .iter()
                .enumerate()
                .map(move |(index, op)| (block, index, op))
        })
        .filter(|(_, _, op)| {
            let mut ints = op.results.iter().filter(|&&r| is_int(func, r)).peekable();
            ints.peek().is_some() && ints.all(|r| repr.get(r) == Some(&Repr::RawI64Safe))
        })
        .map(|(block, index, _)| (block, index))
        .collect();
    for (block, index) in proven {
        let op = &mut func
            .get_block_mut(block)
            .expect("the block was just scanned")
            .ops[index];
        op.mark_proof(ProofKind::InlineInt);
        // The result fits inline and both operands are already integer
        // carriers. Carry the count proof as well: later block splitting
        // can hide the range without reintroducing any Python fallibility.
        if opcode_requires_i64_shift_count_guard_table(op.opcode)
            && let [left, count] = op.operands.as_slice()
            && [left, count].into_iter().all(|value| {
                repr.get(value)
                    .is_some_and(|repr| repr.is_raw_i64_carrier())
            })
            && super::effects::guarded_throw_condition_disproven(
                op,
                exact,
                ranges.range_at(block, *count).proves_i64_shift_count(),
                false,
            )
        {
            op.mark_proof(ProofKind::Nothrow);
        }
    }
}

/// What the stage does with one op, from the generated
/// `fast_path_expansion_rules` table.
enum Expansion {
    /// Add, subtract, multiply or compare; in-place forms share the binary
    /// arms. Each arm tests its tag on the boxed operands, computes on the
    /// payloads with `fast`, and yields a value of type `raw`.
    Numeric {
        arms: Vec<NumericArm>,
        operands: [NumOperand; 2],
        /// The op's result is a raw bool: the arms join without boxing it.
        raw_result: bool,
    },
    FloatSqrt {
        operand: NumOperand,
    },
    Truthiness,
    /// `int(str(x))` with no base: an inline int arm yields `x` itself.
    RenderedInt,
    PackedAccess(PackedAccess),
    /// Call through a function object. `closure` is known when the target
    /// is proven. A speculative direct arm only accepts closure-free entries.
    CapturedCall {
        closure: Option<bool>,
        callback_free: bool,
    },
}

/// What the stage needs of a guarded call's target, from its linkage row.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct CalleeFacts {
    /// Declared parameters, the closure included.
    pub arity: usize,
    pub has_closure: bool,
    /// Proven from the finalized body, including ownership releases.
    pub callback_free: bool,
}

/// The linkage facts of every target a function's guarded calls name.
pub type GuardedTargets = std::collections::BTreeMap<molt_ir::FunctionId, CalleeFacts>;

/// The speculative target a guarded call names: the compiled function its
/// frontend expected, by its typed callee. The callee word may be any
/// object at run time.
pub(crate) fn guarded_target(op: &TirOp) -> Option<molt_ir::FunctionId> {
    guarded_dispatch(op)?;
    op.callee
}

/// Project the signatures of the targets `func`'s guarded calls name.
pub fn guarded_targets(
    func: &TirFunction,
    linkage: Option<&molt_ir::linkage_abi::FunctionSignatures>,
    leaves: &molt_ir::FunctionSet,
) -> GuardedTargets {
    resolve_guarded_targets(
        &func.name,
        func.blocks()
            .flat_map(|block| &block.ops)
            .filter_map(guarded_target),
        linkage,
        leaves,
    )
}

pub(in crate::tir) fn resolve_guarded_targets(
    owner: &str,
    callees: impl IntoIterator<Item = molt_ir::FunctionId>,
    linkage: Option<&molt_ir::linkage_abi::FunctionSignatures>,
    leaves: &molt_ir::FunctionSet,
) -> GuardedTargets {
    let Some(linkage) = linkage else {
        return GuardedTargets::new();
    };
    callees
        .into_iter()
        .map(|callee| {
            let signature = linkage.get(callee.index()).unwrap_or_else(|| {
                panic!(
                    "guarded call in `{owner}` names function #{}, outside its document",
                    callee.0
                )
            });
            (
                callee,
                CalleeFacts {
                    arity: signature.arity,
                    has_closure: signature.has_closure,
                    callback_free: leaves.contains(callee),
                },
            )
        })
        .collect()
}

/// How an integer operand reaches the fast arm: a boxed word is tag-tested
/// and unboxed; an inline-safe raw value is used as it is. Two values in the
/// inline window sum exactly in i64.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum NumOperand {
    /// A boxed word: each arm tests its tag.
    Boxed,
    /// A raw value in the inline-int window (`RawI64Safe`).
    InlineInt,
    /// A raw f64 (`FloatUnboxed`).
    RawFloat,
    /// A raw exact int of the full i64 range (`RawI64FullDeopt`): a loop
    /// counter whose bound is unknown. Its conversion to float is inexact
    /// past 2**53, so it joins int arms only, and a sum or product of it
    /// could leave i64, so those arms use a checked op (`FullRange`).
    RawInt,
    /// A raw bool (`Repr::Bool`) of an int-valued op (`+ - *`, comparisons):
    /// the int 0 or 1, since bool subclasses int. It joins int arms only (its
    /// raw lane widens the bit), and the slow arm boxes it as the bool it is,
    /// so a runtime operator or a user `__radd__` still receives True/False.
    RawBool,
}

/// How an op's int arm takes a full-range raw int.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum FullRange {
    /// No arm takes it: the op keeps its lowering.
    Declined,
    /// The arm is exact on any i64: a comparison, or a shift, whose arm
    /// guards its operands.
    Exact,
    /// The arm computes with this checked op and leaves for the runtime on
    /// overflow.
    Checked(OpCode),
    /// `a - b` is `CheckedAdd(a, -b)` where `-b` is exact.
    CheckedSub,
}

/// The largest count the `<<` arm takes: `1 << 45` is an inline int.
const SHL_COUNT_MAX: i64 = 45;
/// The largest count a machine shift of an i64 takes.
const SHR_COUNT_MAX: i64 = 63;

/// One fast arm: the payload each operand must hold, the type it computes in
/// (`I64` for two ints; `F64` otherwise, an int payload converted exactly by
/// `IntToFloat`), the op it computes with, and the raw type that op yields.
#[derive(Clone, Debug)]
struct NumericArm {
    payloads: [NumericDomain; 2],
    compute: TirType,
    fast: OpCode,
    raw: TirType,
    shape: ArmShape,
    /// The arm adds the negated right operand (a full-range subtraction).
    negate_rhs: bool,
    /// The arm leaves for the runtime on a zero int divisor, which raises
    /// the int ZeroDivisionError; a division rule sets it on its two-int arm.
    zero_guard: bool,
}

/// A division rule's expansion: its two-int arm guards a zero divisor.
fn guarding_int_divisor(expansion: Option<Expansion>) -> Option<Expansion> {
    let mut expansion = expansion?;
    if let Expansion::Numeric { arms, .. } = &mut expansion {
        for arm in arms {
            arm.zero_guard = arm.payloads == [NumericDomain::Int, NumericDomain::Int];
        }
    }
    Some(expansion)
}

/// Expand an exact-float MathSqrt call. One ordered comparison sends
/// negatives and NaNs to the original call, which owns the exception
/// source and the portable NaN result bits.
fn expand_float_sqrt(
    func: &mut TirFunction,
    block: BlockId,
    mut op: TirOp,
    operand: NumOperand,
) -> BlockId {
    let span = op.source_span;
    let input = op.operands[0];
    let result = op.results[0];
    let slow = func.fresh_block();
    let join = func.fresh_block();
    let domain = func.fresh_block();
    let fast = func.fresh_block();
    let raw = if matches!(operand, NumOperand::RawFloat) {
        end_block(func, block, Vec::new(), branch_to(domain));
        input
    } else {
        let inline = fresh_typed(func, TirType::Bool);
        let raw = fresh_typed(func, TirType::F64);
        let unbox = func.fresh_block();
        end_block(
            func,
            block,
            vec![new_op(OpCode::IsFloatWord, vec![input], vec![inline], span)],
            cond_branch(inline, unbox, slow),
        );
        func.insert_block(new_block(
            unbox,
            vec![new_op(OpCode::UnboxFloatWord, vec![input], vec![raw], span)],
            branch_to(domain),
        ));
        raw
    };
    let zero = fresh_typed(func, TirType::F64);
    let nonnegative = fresh_typed(func, TirType::Bool);
    let zero_op = TirOp::const_float(0.0, zero).with_span(span);
    func.insert_block(new_block(
        domain,
        vec![
            zero_op,
            new_op(OpCode::Ge, vec![raw, zero], vec![nonnegative], span),
        ],
        cond_branch(nonnegative, fast, slow),
    ));
    let root = fresh_typed(func, TirType::F64);
    let fast_result = fresh_typed(func, TirType::DynBox);
    let mut root_box = new_op(OpCode::BoxVal, vec![root], vec![fast_result], span);
    root_box.mark_proof(ProofKind::Nothrow);
    func.insert_block(new_block(
        fast,
        vec![
            new_op(OpCode::FloatSqrt, vec![raw], vec![root], span),
            root_box,
        ],
        branch(join, fast_result),
    ));
    let mut slow_ops = Vec::new();
    if matches!(operand, NumOperand::RawFloat) {
        let word = fresh_typed(func, TirType::DynBox);
        let mut boxed = new_op(OpCode::BoxVal, vec![input], vec![word], span);
        boxed.mark_proof(ProofKind::Nothrow);
        slow_ops.push(boxed);
        op.operands = vec![word];
    }
    let slow_result = fresh_typed(func, TirType::DynBox);
    op.opcode = OpCode::CallRuntime;
    op.origin = None;
    op.results = vec![slow_result];
    slow_ops.push(op);
    func.insert_block(new_block(slow, slow_ops, branch(join, slow_result)));
    finish(func, join, result, vec![], Terminator::Unwind);
    join
}

/// What a fast arm does around its op. The rule sets it; the arm's builder
/// reads it and never re-derives it from the opcode.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum ArmShape {
    /// The op computes the result.
    Plain,
    /// The inline pair fits the arithmetic in one signed machine word.
    /// Boxing the result may still require a heap integer.
    ExactInteger,
    /// The op (`CheckedAdd`, `CheckedMul`) yields the result and an overflow
    /// flag; the arm leaves for the runtime on overflow.
    Checked,
    /// `>>`: guard the count to [0, 63] and a full-range value to the inline
    /// window, then shift.
    ShiftRight,
    /// `<<`: guard the count to [0, 45], then a checked product with the
    /// inline power of two.
    ShiftLeft,
}

fn is_boxed_word(repr: &HashMap<ValueId, Repr>, value: ValueId) -> bool {
    matches!(
        repr.get(&value),
        Some(Repr::DynBox | Repr::MaybeBigInt | Repr::BoxedImmortal)
    )
}

/// `admit_bool`: the op's result is an int or a comparison whatever its int
/// operands are (`+ - *`, comparisons), so a raw bool is the int 0 or 1, an
/// inline int. Bitwise ops refuse it: `True & True` is the bool True.
fn num_operand(
    repr: &HashMap<ValueId, Repr>,
    value: ValueId,
    admit_bool: bool,
) -> Option<NumOperand> {
    match repr.get(&value) {
        _ if is_boxed_word(repr, value) => Some(NumOperand::Boxed),
        Some(Repr::RawI64Safe) => Some(NumOperand::InlineInt),
        Some(Repr::Bool) if admit_bool => Some(NumOperand::RawBool),
        Some(Repr::FloatUnboxed) => Some(NumOperand::RawFloat),
        Some(Repr::RawI64FullDeopt) => Some(NumOperand::RawInt),
        _ => None,
    }
}

fn sqrt_call_operand(op: &TirOp) -> Option<ValueId> {
    let [operand] = op.operands[..] else {
        return None;
    };
    (op.opcode == OpCode::Call
        && op.callee.is_none()
        && op.runtime == Some(molt_ir::runtime_fn_generated::RuntimeFn::MathSqrt))
    .then_some(operand)
}

fn expansion_of(
    op: &TirOp,
    repr: &HashMap<ValueId, Repr>,
    exact: &HashMap<ValueId, TirType>,
    targets: &GuardedTargets,
    unbased: &HashSet<ValueId>,
) -> Option<Expansion> {
    if !op.has_valid_shape() || op.results.len() != 1 {
        return None;
    }
    if let Some(access) = packed_access(op) {
        return Some(Expansion::PackedAccess(access));
    }
    if let Some(value) = rendered_int_operand(op, unbased) {
        return matches!(num_operand(repr, value, false), Some(NumOperand::Boxed))
            .then_some(Expansion::RenderedInt);
    }
    // Runtime identity is decoded and verified at ingest; annotations alone
    // do not prove the carrier of an exact semantic float.
    if let Some(value) = sqrt_call_operand(op) {
        let operand = num_operand(repr, value, false)?;
        if matches!(operand, NumOperand::RawFloat)
            || (matches!(operand, NumOperand::Boxed)
                && exact.get(&value).map(TirType::semantic_type) == Some(&TirType::F64))
        {
            return Some(Expansion::FloatSqrt { operand });
        }
    }
    // `int` is the two-int arm's op, raw type and shape, or None where the op
    // has no such arm (true division computes on floats); `float` is the op
    // and raw type every other arm computes with in F64, or None where a float
    // operand is the runtime's (bitwise ops raise TypeError on floats).
    let numeric = |int: Option<(OpCode, TirType, ArmShape)>,
                   float: Option<(OpCode, TirType)>,
                   full: FullRange,
                   admit_bool: bool| {
        let [lhs, rhs] = op.operands[..] else {
            return None;
        };
        let operands = [
            num_operand(repr, lhs, admit_bool)?,
            num_operand(repr, rhs, admit_bool)?,
        ];
        op.numeric_runtime()?;
        let full_range = operands.contains(&NumOperand::RawInt);
        // Two raw operands are the backend's raw lane. An expansion of one
        // whose result is boxed measured 4x slower per iteration: such an op
        // is a checked loop's overflow exit, and boxing its result here gave
        // the loop's raw carriers refcount ops on every iteration.
        if !operands.contains(&NumOperand::Boxed) {
            return None;
        }
        // The int arm's op for a full-range operand, and the negation a
        // subtraction needs.
        let mut negate_rhs = false;
        let int = match (full_range, full) {
            (false, _) | (true, FullRange::Exact) => int,
            (true, FullRange::Declined) => return None,
            (true, FullRange::Checked(checked)) => Some((checked, TirType::I64, ArmShape::Checked)),
            (true, FullRange::CheckedSub) => {
                // The right operand is the boxed one (two raw operands are
                // the backend's): its inline payload negates exactly.
                if operands[1] != NumOperand::Boxed {
                    return None;
                }
                negate_rhs = true;
                Some((OpCode::CheckedAdd, TirType::I64, ArmShape::Checked))
            }
        };
        // The payloads an operand may hold: a raw value is its own kind, and a
        // boxed operand proven an exact int (or float) takes no arm that reads
        // it as the other kind.
        let admits = |i: usize, payload: NumericDomain| match operands[i] {
            NumOperand::InlineInt | NumOperand::RawInt | NumOperand::RawBool => {
                payload == NumericDomain::Int
            }
            NumOperand::RawFloat => payload == NumericDomain::Float,
            NumOperand::Boxed => match exact.get(&op.operands[i]).map(TirType::semantic_type) {
                // Non-number words leave for the runtime immediately.
                Some(TirType::Str | TirType::Bytes | TirType::None) => false,
                ty => ty
                    .and_then(NumericDomain::of)
                    .is_none_or(|domain| domain == payload),
            },
        };
        let mut arms = Vec::new();
        for payloads in NumericDomain::PAIRS {
            if !(admits(0, payloads[0]) && admits(1, payloads[1])) {
                continue;
            }
            // A float arm would convert the raw bool's bit as an i64 word;
            // the slow arm owns bool with float.
            let domain = NumericDomain::promote(payloads);
            if operands.contains(&NumOperand::RawBool) && domain == NumericDomain::Float {
                continue;
            }
            let (fast, raw, compute, shape) = match (&int, &float, domain) {
                (Some((fast, raw, shape)), _, NumericDomain::Int) => {
                    (*fast, raw.clone(), TirType::I64, *shape)
                }
                // A full-range int converts to float inexactly: int arms only.
                (_, Some(_), _) if full_range => continue,
                (_, Some((fast, raw)), _) => (*fast, raw.clone(), TirType::F64, ArmShape::Plain),
                _ => continue,
            };
            arms.push(NumericArm {
                payloads,
                compute,
                fast,
                raw,
                shape,
                negate_rhs,
                zero_guard: false,
            });
        }
        // A comparison planned as a raw bool (two exact numbers, one of them
        // a boxed word) joins its arms raw; without this case no stage and no
        // backend lane owned the op, and it fell to the runtime with a
        // truthiness call on its result.
        // An int-only op whose result the plan proves inline-safe (a range
        // proof such as `x & 63`) joins raw too; otherwise the backend saw a
        // raw result over a boxed operand and called the runtime.
        let raw_result = arms.first().is_some_and(|arm| match arm.raw {
            TirType::Bool => repr.get(&op.results[0]) == Some(&Repr::Bool),
            TirType::I64 => {
                arms.iter().all(|arm| arm.compute == TirType::I64)
                    && repr.get(&op.results[0]) == Some(&Repr::RawI64Safe)
            }
            _ => false,
        });
        (!arms.is_empty() && (raw_result || is_boxed_word(repr, op.results[0]))).then_some(
            Expansion::Numeric {
                arms,
                operands,
                raw_result,
            },
        )
    };
    match opcode_fast_path_expansion_rule_table(op.opcode) {
        FastPathExpansionRule::NumericAdd
        | FastPathExpansionRule::NumericSub
        | FastPathExpansionRule::NumericMul => {
            let arithmetic = op.opcode.arithmetic()?;
            let plain = OpCode::from(arithmetic);
            let full = match arithmetic {
                Arithmetic::Add => FullRange::Checked(OpCode::CheckedAdd),
                Arithmetic::Sub => FullRange::CheckedSub,
                Arithmetic::Mul => FullRange::Checked(OpCode::CheckedMul),
            };
            let (int, shape) =
                if molt_ir::tir::numeric_facts::IntRange::INLINE.pair_fits_i64(arithmetic) {
                    (
                        plain,
                        match opcode_repr_raw_i64_full_deopt_seed_rule_table(plain) {
                            ReprRawI64FullDeoptSeedRule::ExactSumOfInlinePayloads => {
                                ArmShape::ExactInteger
                            }
                            _ => ArmShape::Plain,
                        },
                    )
                } else {
                    let FullRange::Checked(checked) = full else {
                        return None;
                    };
                    (checked, ArmShape::Checked)
                };
            numeric(
                Some((int, TirType::I64, shape)),
                Some((plain, TirType::F64)),
                full,
                true,
            )
        }
        // True division computes in F64 on every arm, two ints included: two
        // inline payloads convert exactly, and one IEEE division of exact
        // operands is CPython's correctly rounded int quotient below 2**53
        // (`long_true_divide`). Raw F64 division raises on a zero divisor.
        FastPathExpansionRule::NumericTrueDiv => guarding_int_divisor(numeric(
            None,
            Some((OpCode::Div, TirType::F64)),
            FullRange::Declined,
            false,
        )),
        // `//` of two inline payloads: the quotient is no larger than the
        // dividend, so it is an inline int, and the arm's divisor guard sends
        // zero to the runtime. No float arm: no backend lowers a raw float
        // floor division. A full-range dividend declines, since
        // `i64::MIN // -1` is `2**63`.
        FastPathExpansionRule::NumericFloorDiv => guarding_int_divisor(numeric(
            Some((OpCode::FloorDiv, TirType::I64, ArmShape::Plain)),
            None,
            FullRange::Declined,
            false,
        )),
        // `%` takes the int arm behind the divisor guard and the float and
        // mixed arms, whose int payload converts exactly as CPython converts
        // it. A remainder fits i64 for any operands (`x % -1` is 0), so a
        // full-range int takes the int arm.
        FastPathExpansionRule::NumericMod => guarding_int_divisor(numeric(
            Some((OpCode::Mod, TirType::I64, ArmShape::Plain)),
            Some((OpCode::Mod, TirType::F64)),
            FullRange::Exact,
            false,
        )),
        // AND, OR and XOR of two inline-int payloads stay within the inline
        // range, so the int arm never overflows; a float operand is the
        // runtime's, which raises TypeError.
        // A full-range operand keeps the runtime entry: its result is not
        // an inline int, and no backend holds a full-range bitwise result raw.
        FastPathExpansionRule::NumericBitwise => numeric(
            Some((op.opcode, TirType::I64, ArmShape::Plain)),
            None,
            FullRange::Declined,
            false,
        ),
        // A shift of two ints; the arm guards the count (and a full-range
        // value) before the machine shift. A float operand is the runtime's,
        // which raises TypeError.
        FastPathExpansionRule::NumericShiftLeft => numeric(
            Some((OpCode::Shl, TirType::I64, ArmShape::ShiftLeft)),
            None,
            FullRange::Exact,
            false,
        ),
        FastPathExpansionRule::NumericShiftRight => numeric(
            Some((OpCode::Shr, TirType::I64, ArmShape::ShiftRight)),
            None,
            FullRange::Exact,
            false,
        ),
        // A comparison on two payloads is the same comparison on raw values;
        // float comparisons keep IEEE order, so NaN compares unequal.
        FastPathExpansionRule::NumericCompare => numeric(
            Some((op.opcode, TirType::Bool, ArmShape::Plain)),
            Some((op.opcode, TirType::Bool)),
            FullRange::Exact,
            true,
        ),
        FastPathExpansionRule::Truthiness => (op.operands.len() == 1
            && is_boxed_word(repr, op.operands[0]))
        .then_some(Expansion::Truthiness),
        // An unproven closure-taking target and an arity mismatch keep the
        // runtime lane: binding, not a static ABI, must answer them.
        FastPathExpansionRule::GuardedCall => {
            let facts = targets.get(&guarded_target(op)?)?;
            let boxed_callee = is_boxed_word(repr, op.operands[0]);
            if guarded_dispatch(op) == Some(GuardedDispatch::Required) {
                // Integration proved the callee is the target's function
                // object with an exact positional call (HF-846 slice 2); the
                // linkage row must agree, or the wiring is broken. A closure
                // target's arity counts its environment, which the call
                // takes from that function object (design 78 5.10).
                let parameters =
                    CompiledCallArguments::Captured(op.operands.len(), GuardedDispatch::Required)
                        .parameter_count(facts.has_closure);
                assert!(
                    boxed_callee && parameters == Ok(Some(facts.arity)),
                    "proven call of function #{} disagrees with its linkage row: \
                     operands={:?}, callable_repr={:?}, physical_count={parameters:?}, \
                     declared_count={}, closure={}",
                    guarded_target(op).map_or(u32::MAX, |id| id.0),
                    op.operands,
                    repr.get(&op.operands[0]),
                    facts.arity,
                    facts.has_closure,
                );
                return Some(Expansion::CapturedCall {
                    closure: Some(facts.has_closure),
                    callback_free: facts.callback_free,
                });
            }
            let admitted =
                !facts.has_closure && facts.arity + 1 == op.operands.len() && boxed_callee;
            admitted.then_some(Expansion::CapturedCall {
                closure: None,
                callback_free: facts.callback_free,
            })
        }
        FastPathExpansionRule::None => None,
    }
}

pub(crate) fn prepare_scalar_edges(func: &mut TirFunction) -> usize {
    let mut representations = OnceCell::new();
    let threaded = thread_inline_int_edges(func, &representations);
    if threaded != 0 {
        representations.take();
    }
    threaded + box_raw_edge_args(func, &representations)
}

/// Bypass an inline-int test and decode on incoming edges that already carry
/// the raw payload. Other edges keep the original test and its boxed failure
/// arguments. In particular, a composed packed read can pass its hit directly
/// to arithmetic after its observers, while the ordinary getter result is
/// still checked and may leave for the wide-integer loop.
fn thread_inline_int_edges(
    func: &mut TirFunction,
    representations: &OnceCell<HashMap<ValueId, Repr>>,
) -> usize {
    let mut projections: Vec<_> = func
        .blocks()
        .filter_map(|dispatch| {
            let [word] = dispatch.args.as_slice() else {
                return None;
            };
            let [test] = dispatch.ops.as_slice() else {
                return None;
            };
            let Terminator::CondBranch {
                cond,
                then_block,
                then_args,
                else_block,
                else_args,
            } = &dispatch.terminator
            else {
                return None;
            };
            if test.opcode != OpCode::IsInlineInt
                || test.operands.as_slice() != [word.id]
                || test.results.as_slice() != [*cond]
                || !then_args.is_empty()
                || then_block == else_block
                || *then_block == func.entry_block
                || func.loop_roles.contains_key(then_block)
            {
                return None;
            }
            let decode = func.get_block(*then_block)?;
            let unbox = decode.ops.first()?;
            let [payload] = unbox.results.as_slice() else {
                return None;
            };
            (decode.args.is_empty()
                && unbox.opcode == OpCode::UnboxInlineInt
                && unbox.operands.as_slice() == [word.id])
            .then(|| {
                let boxed_uses = 2 + else_args.iter().filter(|&&v| v == word.id).count();
                (
                    dispatch.id,
                    word.id,
                    *cond,
                    *then_block,
                    *payload,
                    boxed_uses,
                )
            })
        })
        .collect();
    if projections.is_empty() {
        return 0;
    }
    projections.sort_unstable();
    let uses = super::dce::build_use_counts(func);
    let preds = crate::tir::dominators::build_pred_map(func);
    let repr =
        representations.get_or_init(|| crate::representation_facts::analyze_representations(func));
    let mut threaded = 0;
    for (dispatch, word, test, success, payload, boxed_uses) in projections {
        // Once the success block has another entry, the original phi word no
        // longer dominates it. Leave its remaining uses in the tested arm.
        if preds[&success] != [dispatch]
            || uses.get(&word) != Some(&boxed_uses)
            || uses.get(&test) != Some(&1)
        {
            continue;
        }
        if !is_boxed_word(repr, word) {
            continue;
        }
        let incoming: Vec<_> = preds[&dispatch]
            .iter()
            .filter_map(|&from| {
                let Terminator::Branch { target, args } = &func.block(from).terminator else {
                    return None;
                };
                let [value] = args.as_slice() else {
                    return None;
                };
                (*target == dispatch && repr.get(value) == Some(&Repr::RawI64Safe)).then_some(from)
            })
            .collect();
        if incoming.is_empty() {
            continue;
        }
        let decode = func.fresh_block();
        let decoded = func.fresh_value();
        func.value_types.insert(decoded, TirType::I64);
        let success_body = func.block_mut(success);
        let mut unbox = success_body.ops.remove(0);
        unbox.results[0] = decoded;
        success_body.args.push(TirValue {
            id: payload,
            ty: TirType::I64,
        });
        func.insert_block(new_block(decode, vec![unbox], branch(success, decoded)));
        let Terminator::CondBranch { then_block, .. } = &mut func.block_mut(dispatch).terminator
        else {
            unreachable!("inline-int dispatch");
        };
        *then_block = decode;
        for from in incoming {
            let Terminator::Branch { target, .. } = &mut func.block_mut(from).terminator else {
                unreachable!("admitted branch");
            };
            *target = success;
            threaded += 1;
        }
    }
    threaded
}

/// Split each conditional edge that passes a raw scalar to a boxed block
/// argument.
///
/// A backend boxes a raw scalar that meets a boxed block argument in the
/// edge's source block, before the branch, so on a conditional branch the box
/// runs on both edges. A loop whose exit passes its raw carrier to a boxed
/// join boxed it on every iteration: one `molt_int_from_i64` call per
/// iteration of `for i in range(n): total += i`. A forwarding block on the
/// edge becomes the box's source block, so it runs only where the value
/// leaves. The block holds no op: an explicit `BoxVal` would be a boxed
/// observation of the binding, and the representation plan would then box
/// the whole loop carrier. Returns the edges it split.
fn box_raw_edge_args(
    func: &mut TirFunction,
    representations: &OnceCell<HashMap<ValueId, Repr>>,
) -> usize {
    let mut blocks: Vec<_> = func
        .block_entries()
        .filter_map(|(id, block)| match &block.terminator {
            Terminator::CondBranch {
                then_args,
                else_args,
                ..
            } if !then_args.is_empty() || !else_args.is_empty() => Some(id),
            _ => None,
        })
        .collect();
    if blocks.is_empty() {
        return 0;
    }
    blocks.sort_unstable();

    let repr =
        representations.get_or_init(|| crate::representation_facts::analyze_representations(func));
    let raw_scalar = |value: ValueId| {
        matches!(
            repr.get(&value),
            Some(Repr::RawI64Safe | Repr::RawI64FullDeopt | Repr::FloatUnboxed)
        )
    };
    let mut split = 0;
    for block in blocks {
        let Terminator::CondBranch {
            then_block,
            then_args,
            else_block,
            else_args,
            ..
        } = &func.block(block).terminator
        else {
            continue;
        };
        let to_split = |target, args: &[ValueId]| {
            (!args.is_empty()
                && args
                    .iter()
                    .zip(&func.block(target).args)
                    .any(|(&arg, param)| raw_scalar(arg) && is_boxed_word(repr, param.id)))
            .then(|| (target, args.to_vec()))
        };
        let edges = [
            to_split(*then_block, then_args),
            to_split(*else_block, else_args),
        ];
        let mut retargets = [None, None];
        for (side, edge) in edges.into_iter().enumerate() {
            let Some((target, args)) = edge else {
                continue;
            };
            let edge = func.fresh_block();
            func.insert_block(new_block(
                edge,
                Vec::new(),
                Terminator::Branch { target, args },
            ));
            retargets[side] = Some(edge);
            split += 1;
        }
        if let Terminator::CondBranch {
            then_block,
            then_args,
            else_block,
            else_args,
            ..
        } = &mut func.get_block_mut(block).expect("listed block").terminator
        {
            if let Some(edge) = retargets[0] {
                *then_block = edge;
                then_args.clear();
            }
            if let Some(edge) = retargets[1] {
                *else_block = edge;
                else_args.clear();
            }
        }
    }
    split
}

fn new_op(
    opcode: OpCode,
    operands: Vec<ValueId>,
    results: Vec<ValueId>,
    span: Option<(u32, u32)>,
) -> TirOp {
    TirOp::new(opcode, operands, results).with_span(span)
}

fn fresh_typed(func: &mut TirFunction, ty: TirType) -> ValueId {
    let value = func.fresh_value();
    func.value_types.insert(value, ty);
    value
}

fn new_block(id: BlockId, ops: Vec<TirOp>, terminator: Terminator) -> TirBlock {
    TirBlock {
        id,
        args: Vec::new(),
        ops,
        terminator,
    }
}

fn branch(target: BlockId, value: ValueId) -> Terminator {
    Terminator::Branch {
        target,
        args: vec![value],
    }
}

fn branch_to(target: BlockId) -> Terminator {
    Terminator::Branch {
        target,
        args: Vec::new(),
    }
}

fn cond_branch(cond: ValueId, then_block: BlockId, else_block: BlockId) -> Terminator {
    Terminator::CondBranch {
        cond,
        then_block,
        then_args: Vec::new(),
        else_block,
        else_args: Vec::new(),
    }
}

/// The op being expanded and what followed it in its block.
struct Split {
    op: TirOp,
    rest: Vec<TirOp>,
    terminator: Terminator,
}

/// Remove the op at `index` and everything after it from `block`; the caller
/// gives the block its new tail and terminator.
fn split(func: &mut TirFunction, block: BlockId, index: usize) -> Split {
    let original = func.get_block_mut(block).expect("pending block exists");
    let rest = original.ops.split_off(index + 1);
    let op = original.ops.pop().expect("eligible op at index");
    let terminator = std::mem::replace(
        &mut original.terminator,
        Terminator::Branch {
            target: block,
            args: Vec::new(),
        },
    );
    Split {
        op,
        rest,
        terminator,
    }
}

/// End `block` with `ops` and `terminator`.
fn end_block(func: &mut TirFunction, block: BlockId, ops: Vec<TirOp>, terminator: Terminator) {
    let original = func.get_block_mut(block).expect("pending block exists");
    original.ops.extend(ops);
    original.terminator = terminator;
}

/// Insert a continuation binding the original result.
fn finish(
    func: &mut TirFunction,
    join: BlockId,
    result: ValueId,
    rest: Vec<TirOp>,
    terminator: Terminator,
) {
    let ty = func
        .value_types
        .get(&result)
        .cloned()
        .unwrap_or(TirType::DynBox);
    func.insert_block(TirBlock {
        id: join,
        args: vec![TirValue { id: result, ty }],
        ops: rest,
        terminator,
    });
}

/// Supply the lexical environment that a raw direct call leaves implicit.
/// Each local construction defines a fresh SSA name for its capture. The
/// caller's own environment is the initial definition on a recursive edge.
/// SSA repair merges reaching definitions at joins without rebinding another
/// use of the original capture. The physical call then has exactly one
/// operand per declared parameter, including the borrowed environment.
pub fn lower_static_call_arguments(
    func: &mut TirFunction,
    owner: molt_ir::FunctionId,
    signatures: &[molt_ir::ir::ExternFunctionSignature],
) -> bool {
    lower_static_call_arguments_with_shape(func, owner, |target| {
        let signature = signatures[target.index()];
        (signature.arity, signature.has_closure)
    })
}

pub(in crate::tir) fn lower_static_call_arguments_with_shape(
    func: &mut TirFunction,
    owner: molt_ir::FunctionId,
    shape: impl Fn(molt_ir::FunctionId) -> (usize, bool),
) -> bool {
    use crate::tir::call_targets::direct_callee;
    use crate::tir::ssa_update::{Variable, repair};
    use std::collections::BTreeMap;

    let mut environments = BTreeMap::new();
    for op in func.blocks().flat_map(|block| &block.ops) {
        let Some(target) = direct_callee(op) else {
            continue;
        };
        let (arity, has_closure) = shape(target);
        // First-class TIR may already spell its physical arguments. Source
        // calls omit the lexical environment at the transport boundary.
        if op.origin.is_none() && op.operands.len() == arity {
            continue;
        }
        assert_eq!(
            op.operands.len() + usize::from(has_closure),
            arity,
            "static call argument ABI mismatch for function #{} in {}",
            target.index(),
            func.name
        );
        if has_closure {
            environments.entry(target).or_insert_with(|| Variable {
                names: Vec::new(),
                ty: TirType::DynBox,
            });
        }
    }
    if environments.is_empty() {
        return false;
    }

    let mut definitions = Vec::new();
    if environments.contains_key(&owner) {
        let incoming = func.block(func.entry_block).args[0].id;
        definitions.push((func.entry_block, 0, owner, incoming, None));
    }
    for (block, body) in func.block_entries() {
        for (index, op) in body.ops.iter().enumerate() {
            if op.origin == Some(molt_ir::OpKind::FuncNewClosure)
                && let Some(target) = op.callee
                && environments.contains_key(&target)
            {
                definitions.push((block, index + 1, target, op.operands[0], op.source_span));
            }
        }
    }
    definitions.sort_unstable_by_key(|&(block, index, ..)| std::cmp::Reverse((block, index)));
    let mut insertions: HashMap<BlockId, Vec<(usize, TirOp)>> = HashMap::default();
    for (block, index, target, capture, span) in definitions {
        let name = fresh_typed(func, TirType::DynBox);
        let alias = new_op(OpCode::Copy, vec![capture], vec![name], span);
        insertions.entry(block).or_default().push((index, alias));
        environments.get_mut(&target).unwrap().names.push(name);
    }
    // Merge definitions into each affected block once. Inserting one alias
    // at a time repeatedly shifts the same operations in generated code.
    for (block, mut insertions) in insertions {
        let ops = &mut func.block_mut(block).ops;
        let original = std::mem::take(ops);
        ops.reserve(original.len() + insertions.len());
        for (index, op) in original.into_iter().enumerate() {
            while insertions.last().is_some_and(|&(at, _)| at == index) {
                ops.push(insertions.pop().unwrap().1);
            }
            ops.push(op);
        }
        ops.extend(insertions.into_iter().rev().map(|(_, alias)| alias));
    }
    let (function_name, blocks) = func.blocks_mut_with_name();
    for op in blocks.flat_map(|block| &mut block.ops) {
        if let Some(target) = direct_callee(op)
            && !(op.origin.is_none() && op.operands.len() == shape(target).0)
            && let Some(variable) = environments.get(&target)
        {
            let seed = variable.names.first().unwrap_or_else(|| {
                panic!(
                    "{} has no lexical environment for function #{}",
                    function_name,
                    target.index()
                )
            });
            let custody = op.argument_custody().map(<[_]>::to_vec);
            op.operands.insert(0, *seed);
            if let Some(mut custody) = custody {
                custody.insert(0, molt_ir::ParameterCustody::Borrowed);
                op.set_argument_custody(&custody);
            }
        }
    }
    let variables: Vec<_> = environments.into_values().collect();
    repair(func, &variables).unwrap_or_else(|cause| {
        panic!(
            "{}: no reaching closure environment on a static call edge: {cause:?}",
            func.name
        )
    });
    true
}

/// The same depth admission for a physical entry or an inlined activation.
pub(super) fn recursion_admission(
    func: &mut TirFunction,
    span: Option<(u32, u32)>,
    enter: BlockId,
    refuse: BlockId,
) -> (Vec<TirOp>, Terminator) {
    let admitted = fresh_typed(func, TirType::Bool);
    (
        vec![new_op(
            OpCode::RecursionAdmits,
            vec![],
            vec![admitted],
            span,
        )],
        cond_branch(admitted, enter, refuse),
    )
}

/// Follow the call's exceptional observer without publishing a successful
/// result. The refused call never adopts its arguments.
pub(super) fn recursion_refusal(
    func: &mut TirFunction,
    op: &TirOp,
    check: Option<&TirOp>,
    block: BlockId,
) -> TirBlock {
    let span = op.source_span;
    let mut raise = runtime_call(
        molt_ir::runtime_fn_generated::RuntimeFn::RaiseRecursionError,
        vec![],
        vec![],
        span,
    );
    raise.set_exception_source_kind(op.exception_source_kind());
    let mut failure = vec![raise];
    if let Some(mut check) = check.cloned() {
        if check
            .operands
            .iter()
            .any(|value| op.results.contains(value))
        {
            let none = fresh_typed(func, TirType::None);
            failure.push(new_op(OpCode::ConstNone, vec![], vec![none], span));
            for value in &mut check.operands {
                if op.results.contains(value) {
                    *value = none;
                }
            }
        }
        for result in &mut check.results {
            let ty = func
                .value_types
                .get(result)
                .cloned()
                .unwrap_or(TirType::DynBox);
            *result = fresh_typed(func, ty);
        }
        failure.push(check);
    }
    new_block(block, failure, Terminator::Unwind)
}

/// Charge ordinary compiled calls whose target can reenter Python. The callee's
/// finalized body proves when admission can be omitted. An extern has no such
/// proof. Guarded calls own admission in their guarded expansion.
pub(crate) fn charge_static_calls(
    func: &mut TirFunction,
    callback_free: impl Fn(molt_ir::FunctionId) -> bool,
) -> bool {
    let callback_free = &callback_free;
    let mut sites: Vec<_> = func
        .block_entries()
        .flat_map(|(block, body)| {
            body.ops.iter().enumerate().filter_map(move |(index, op)| {
                crate::tir::call_targets::direct_callee(op)
                    .filter(|&id| !callback_free(id))
                    .map(|_| (block, index))
            })
        })
        .collect();
    if sites.is_empty() {
        return false;
    }
    let implicit_handler_words = crate::tir::type_refine::implicit_handler_call_results(func);
    let exception_labels = std::cell::OnceCell::new();
    let mut moved_terminators = HashMap::default();
    // Split later sites first so indices in the original block stay valid.
    // Only the first split moves the original terminator.
    sites.sort_unstable_by(|a, b| b.cmp(a));
    for (block, index) in sites {
        let Split {
            op,
            rest,
            terminator,
        } = split(func, block, index);
        let span = op.source_span;
        let enter = func.fresh_block();
        let refuse = func.fresh_block();
        let (admission, guard_branch) = recursion_admission(func, span, enter, refuse);
        end_block(func, block, admission, guard_branch);

        let common_word = op
            .results
            .first()
            .copied()
            .filter(|word| implicit_handler_words.contains(word));
        let check = rest.first().filter(|check| {
            common_word.is_none()
                && crate::tir::type_refine::checked_result_observer(func, &exception_labels, check)
                    .is_some()
        });
        let mut failure = recursion_refusal(func, &op, check, refuse);
        let mut entered = Vec::with_capacity(rest.len() + 3);
        entered.push(new_op(OpCode::RecursionCount, vec![], vec![], span));
        let mut op = op;
        if let Some(word) = common_word {
            let direct_word = fresh_typed(func, TirType::DynBox);
            op.results[0] = direct_word;
            entered.push(op);
            entered.push(new_op(OpCode::RecursionRelease, vec![], vec![], span));
            let join = func.fresh_block();
            func.insert_block(new_block(enter, entered, branch(join, direct_word)));
            let sentinel = fresh_typed(func, TirType::None);
            failure
                .ops
                .push(new_op(OpCode::ConstNone, vec![], vec![sentinel], span));
            failure.terminator = branch(join, sentinel);
            func.insert_block(failure);
            finish(func, join, word, rest, terminator);
            moved_terminators.entry(block).or_insert(join);
            continue;
        }
        func.insert_block(failure);
        entered.push(op);
        entered.push(new_op(OpCode::RecursionRelease, vec![], vec![], span));
        entered.extend(rest);
        func.insert_block(new_block(enter, entered, terminator));
        moved_terminators.entry(block).or_insert(enter);
    }
    func.remap_loop_terminators(&moved_terminators);
    true
}

/// Every op an expansion creates states its own raise contract, from the one
/// instance classifier, over the values it creates (whose types it knows):
/// boxing a bool or float, a raw compare, an unbox after its tag test cannot
/// raise and carries the no-throw proof; anything that can (boxing a raw int
/// that may leave the inline window, a float division) keeps the original
/// op's exception source, as the slow arm's call does. Unmarked, such an op
/// read as a new origin source beside the slow arm's unwind source, and the
/// exception-region verifier rejected the join (HF-891: a `<` on two boxed
/// words in a generator's nested range loop).
///
/// An original op proven not to raise proves every op that replaces it: each
/// arm computes the op's result on part of its operand domain, so an arm op
/// that raised would be a raise of the op. The proof may rest on facts the
/// arm's own values no longer show (a float arm's `Mod` reads a converted
/// divisor, not the nonzero constant that proved the op), so the arm reads it
/// from the original rather than re-deriving it. Precondition: every arm,
/// with the conversions it inserts, computes the op on a subdomain of the
/// op's operands. A mixed arm converts only an inline-int payload
/// (|x| < 2**46), which `IntToFloat` represents exactly, so the conversion
/// cannot raise the OverflowError Python's int-to-float conversion can.
fn state_fast_arm_raise_proofs(func: &TirFunction, fast_ops: &mut [TirOp], original: &TirOp) {
    let source = original.exception_source_kind();
    let proven = original.has_proof(ProofKind::Nothrow);
    for fast in fast_ops.iter_mut() {
        if fast.has_proof(ProofKind::Nothrow) {
            continue;
        }
        if proven
            || crate::tir::op_semantics::op_instance_effects_for_op(fast, &func.value_types).nothrow
        {
            fast.mark_proof(ProofKind::Nothrow);
        } else {
            fast.set_exception_source_kind(source);
        }
    }
}

/// A fast arm under construction: its current block and that block's ops.
struct FastArm<'a> {
    block: BlockId,
    ops: Vec<TirOp>,
    slow: BlockId,
    original: &'a TirOp,
}

impl FastArm<'_> {
    /// End the current block on `holds`: the arm goes on in a new block where
    /// it is `expected`, and leaves for the slow arm otherwise.
    fn guard(&mut self, func: &mut TirFunction, holds: ValueId, expected: bool) {
        let next = func.fresh_block();
        state_fast_arm_raise_proofs(func, &mut self.ops, self.original);
        let end = if expected {
            cond_branch(holds, next, self.slow)
        } else {
            cond_branch(holds, self.slow, next)
        };
        func.insert_block(new_block(self.block, std::mem::take(&mut self.ops), end));
        self.block = next;
    }

    /// Leave for the slow arm unless `lo <= value <= hi`.
    fn within(&mut self, func: &mut TirFunction, value: ValueId, lo: i64, hi: i64) {
        let span = self.original.source_span;
        for (compare, bound) in [(OpCode::Ge, lo), (OpCode::Le, hi)] {
            let limit = fresh_typed(func, TirType::I64);
            let holds = fresh_typed(func, TirType::Bool);
            self.ops.push(const_int(limit, bound, span));
            self.ops
                .push(new_op(compare, vec![value, limit], vec![holds], span));
            self.guard(func, holds, true);
        }
    }
}

struct ExpandedValue {
    join: BlockId,
    slow: BlockId,
}

impl ExpandedValue {
    fn publish_frames(self, func: &mut TirFunction, bracket: Option<OperationBracket>) -> BlockId {
        if let Some(bracket) = bracket {
            let ops = &mut func.get_block_mut(self.slow).expect("generic arm").ops;
            *ops = bracket.surround(std::mem::take(ops));
        }
        self.join
    }
}

fn expand_numeric(
    func: &mut TirFunction,
    block: BlockId,
    op: TirOp,
    arms: &[NumericArm],
    kinds: [NumOperand; 2],
    raw_result: bool,
    exact_operands: Option<Vec<TirType>>,
    raise: &super::check_exception_elim::classify::RaiseFacts,
) -> ExpandedValue {
    let operands = [op.operands[0], op.operands[1]];
    let result = op.results[0];
    let span = op.source_span;
    let runtime = op
        .numeric_runtime()
        .expect("eligible ops have a runtime entry");
    // An op on two exact numbers cannot raise, and the check that would have
    // observed it is gone. The ops that replace it box a result or call the
    // runtime, which the op tables declare as raising; unmarked, each would be
    // a new exception source in front of a check that expects none.
    let cannot_raise = !raise.op_may_raise(&op);
    // Record the proof on the op itself: every op that replaces it reads it
    // there (`state_fast_arm_raise_proofs`).
    let mut op = op;
    if cannot_raise {
        op.mark_proof(ProofKind::Nothrow);
    }
    // The op's own exact result type, from its operands' exact types: an add
    // of two exact ints is an exact int. The runtime call that replaces it is
    // typed "an object" by its contract, and the join would lose the fact.
    let exact_result = exact_operands
        .and_then(|types| crate::tir::op_semantics::op_instance_facts(op.opcode, &types))
        .and_then(|facts| facts.result_type);
    let boxed: Vec<(usize, ValueId)> = (0..2)
        .filter(|&i| kinds[i] == NumOperand::Boxed)
        .map(|i| (i, operands[i]))
        .collect();

    let slow = func.fresh_block();
    let join = func.fresh_block();
    // Each arm: one tag test per boxed operand, then its fast block. A failed
    // test goes to the next arm's first test, and the last arm's to the slow
    // arm. The first test ends the original block.
    let arm_entries: Vec<BlockId> = (0..arms.len())
        .map(|index| {
            if index == 0 {
                block
            } else {
                func.fresh_block()
            }
        })
        .collect();
    let mut fast_results = Vec::new();
    for (index, arm) in arms.iter().enumerate() {
        let on_failure = arm_entries.get(index + 1).copied().unwrap_or(slow);
        let fast_block = func.fresh_block();
        let payload_ops = |payload: NumericDomain| match payload {
            NumericDomain::Int => (OpCode::IsInlineInt, OpCode::UnboxInlineInt, TirType::I64),
            NumericDomain::Float => (OpCode::IsFloatWord, OpCode::UnboxFloatWord, TirType::F64),
        };
        let checks: Vec<BlockId> = std::iter::once(arm_entries[index])
            .chain((1..boxed.len()).map(|_| func.fresh_block()))
            .collect();
        for (k, &(index, operand)) in boxed.iter().enumerate() {
            let holds = fresh_typed(func, TirType::Bool);
            let next = checks.get(k + 1).copied().unwrap_or(fast_block);
            let (test_op, _, _) = payload_ops(arm.payloads[index]);
            let test = vec![new_op(test_op, vec![operand], vec![holds], span)];
            let check_end = cond_branch(holds, next, on_failure);
            if checks[k] == block {
                end_block(func, block, test, check_end);
            } else {
                func.insert_block(new_block(checks[k], test, check_end));
            }
        }
        let mut code = FastArm {
            block: fast_block,
            ops: Vec::new(),
            slow,
            original: &op,
        };
        let mut payloads = operands;
        for i in 0..2 {
            if kinds[i] == NumOperand::Boxed {
                let (_, unbox_op, payload_ty) = payload_ops(arm.payloads[i]);
                payloads[i] = fresh_typed(func, payload_ty);
                code.ops
                    .push(new_op(unbox_op, vec![operands[i]], vec![payloads[i]], span));
            }
        }
        // Two ints divided by zero raise the int message ("division by
        // zero", "integer modulo by zero"), not a float lane's: a zero int
        // divisor leaves for the runtime with the original words.
        if arm.zero_guard {
            let zero = fresh_typed(func, TirType::I64);
            let nonzero = fresh_typed(func, TirType::Bool);
            code.ops.push(const_int(zero, 0, span));
            code.ops.push(new_op(
                OpCode::Ne,
                vec![payloads[1], zero],
                vec![nonzero],
                span,
            ));
            code.guard(func, nonzero, true);
        }
        // A machine shift takes a count in [0, 63]; a negative count raises
        // and a larger one is the runtime's. `>>` of a value in the inline
        // window stays in it; `<<` multiplies by an inline power of two.
        match arm.shape {
            ArmShape::ShiftRight => {
                code.within(func, payloads[1], 0, SHR_COUNT_MAX);
                if kinds[0] == NumOperand::RawInt {
                    code.within(
                        func,
                        payloads[0],
                        molt_ir::tir::numeric_facts::IntRange::INLINE.lo,
                        molt_ir::tir::numeric_facts::IntRange::INLINE.hi,
                    );
                }
            }
            ArmShape::ShiftLeft => {
                code.within(func, payloads[1], 0, SHL_COUNT_MAX);
                let one = fresh_typed(func, TirType::I64);
                let power = fresh_typed(func, TirType::I64);
                code.ops.push(const_int(one, 1, span));
                let mut shift = new_op(OpCode::Shl, vec![one, payloads[1]], vec![power], span);
                shift.mark_proof(ProofKind::InlineInt);
                shift.mark_proof(ProofKind::Nothrow);
                code.ops.push(shift);
                payloads[1] = power;
            }
            ArmShape::Plain | ArmShape::ExactInteger | ArmShape::Checked => {}
        }
        // `0 - payload` is exact in i64 for an inline payload.
        if arm.negate_rhs {
            let zero = fresh_typed(func, TirType::I64);
            let negated = fresh_typed(func, TirType::I64);
            code.ops.push(const_int(zero, 0, span));
            let mut negate = new_op(OpCode::Sub, vec![zero, payloads[1]], vec![negated], span);
            // Minus the smallest inline integer leaves the inline window
            // but remains a valid operand of the checked machine addition.
            negate.mark_proof(ProofKind::I64Exact);
            code.ops.push(negate);
            payloads[1] = negated;
        }
        for i in 0..2 {
            // A float arm reads an int payload as its exact f64.
            if arm.compute == TirType::F64 && arm.payloads[i] == NumericDomain::Int {
                let converted = fresh_typed(func, TirType::F64);
                code.ops.push(new_op(
                    OpCode::IntToFloat,
                    vec![payloads[i]],
                    vec![converted],
                    span,
                ));
                payloads[i] = converted;
            }
        }
        let raw = fresh_typed(func, arm.raw.clone());
        // A checked op yields an overflow flag beside its value; on overflow
        // the arm leaves for the runtime, which computes the big int.
        match arm.shape {
            ArmShape::Checked | ArmShape::ShiftLeft => {
                // `x << c` is the checked product `x * (1 << c)`.
                let checked = if arm.shape == ArmShape::ShiftLeft {
                    OpCode::CheckedMul
                } else {
                    arm.fast
                };
                let overflow = fresh_typed(func, TirType::Bool);
                code.ops.push(new_op(
                    checked,
                    payloads.to_vec(),
                    vec![raw, overflow],
                    span,
                ));
                code.guard(func, overflow, false);
            }
            ArmShape::ShiftRight => {
                // The guards hold here: the count is a machine count and the
                // value is in the inline window, so the result is too.
                let mut shift = new_op(arm.fast, payloads.to_vec(), vec![raw], span);
                shift.mark_proof(ProofKind::InlineInt);
                shift.mark_proof(ProofKind::Nothrow);
                code.ops.push(shift);
            }
            ArmShape::Plain | ArmShape::ExactInteger => {
                let mut compute = new_op(arm.fast, payloads.to_vec(), vec![raw], span);
                if arm.shape == ArmShape::ExactInteger {
                    // Record the fact while the guards still dominate these
                    // payloads. Cleanup can replace the unbox by an edge
                    // argument and lose the evidence of where it came from.
                    compute.mark_proof(ProofKind::I64Exact);
                }
                code.ops.push(compute);
            }
        }
        let fast_result = if raw_result {
            raw
        } else {
            let boxed_result = fresh_typed(func, TirType::DynBox);
            let mut box_op = new_op(OpCode::BoxVal, vec![raw], vec![boxed_result], span);
            if cannot_raise {
                box_op.mark_proof(ProofKind::Nothrow);
            }
            // The boxed word is the op's result: an exact number stays one.
            if let Some(ty) = &exact_result {
                box_op.mark_exact_result_proof(ty);
            }
            code.ops.push(box_op);
            boxed_result
        };
        state_fast_arm_raise_proofs(func, &mut code.ops, &op);
        func.insert_block(new_block(code.block, code.ops, branch(join, fast_result)));
        fast_results.push(fast_result);
    }

    // The slow arm is the original op's semantics: it keeps its attributes
    // (exception source, location) and calls the op's typed runtime entry,
    // which takes boxed words, so a raw operand is boxed first: an inline int
    // by BoxInlineInt, a float by BoxVal. Neither allocates nor raises, so no
    // Origin source mixes into the join's check.
    let mut slow_ops = Vec::new();
    let mut words = operands;
    for i in 0..2 {
        let boxing = match kinds[i] {
            NumOperand::Boxed => continue,
            NumOperand::InlineInt => OpCode::BoxInlineInt,
            NumOperand::RawFloat | NumOperand::RawInt | NumOperand::RawBool => OpCode::BoxVal,
        };
        words[i] = fresh_typed(func, TirType::DynBox);
        let mut box_op = new_op(boxing, vec![operands[i]], vec![words[i]], span);
        // As the fast arm's result box: an op on two exact numbers cannot
        // raise, so its replacement states no new exception source.
        if cannot_raise {
            box_op.mark_proof(ProofKind::Nothrow);
        }
        slow_ops.push(box_op);
    }
    // Otherwise boxing a full-range int may allocate: it keeps the original's
    // source.
    state_fast_arm_raise_proofs(func, &mut slow_ops, &op);
    let slow_result = fresh_typed(func, TirType::DynBox);
    let mut call = op;
    call.opcode = OpCode::CallRuntime;
    call.origin = None;
    call.runtime = Some(runtime);
    call.operands = words.to_vec();
    call.results = vec![slow_result];
    if cannot_raise {
        call.mark_proof(ProofKind::Nothrow);
    }
    if let Some(ty) = &exact_result {
        call.mark_exact_result_proof(ty);
    }
    slow_ops.push(call);
    // Two exact numbers compare to a bool word, and a range-proven int result
    // is an inline-int word: read its payload, as the fast arms' raw value, so
    // the join carries one representation.
    let slow_result = if raw_result {
        let (raw_type, unbox) = if arms[0].raw == TirType::I64 {
            (TirType::I64, OpCode::UnboxInlineInt)
        } else {
            (TirType::Bool, OpCode::UnboxBoolWord)
        };
        let raw = fresh_typed(func, raw_type);
        slow_ops.push(new_op(unbox, vec![slow_result], vec![raw], span));
        raw
    } else {
        slow_result
    };
    func.insert_block(new_block(slow, slow_ops, branch(join, slow_result)));
    finish(func, join, result, vec![], Terminator::Unwind);
    ExpandedValue { join, slow }
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) enum PackedAccess {
    Read,
    Write,
}

impl PackedAccess {
    /// A failed probe has no Python effects and never commits a write.
    pub(super) fn probe(self, call: &TirOp, result: ValueId, hit: ValueId) -> TirOp {
        let (opcode, outputs) = match self {
            Self::Read => (OpCode::TryBuffer2dLoadI64, vec![result, hit]),
            Self::Write => (OpCode::TryBuffer2dStoreI64, vec![hit]),
        };
        new_op(opcode, call.operands.clone(), outputs, call.source_span)
    }
}

pub(super) fn packed_access(op: &TirOp) -> Option<PackedAccess> {
    use molt_ir::ir::ParameterCustody;
    use molt_ir::runtime_fn_generated::RuntimeFn;
    use molt_ir::tir::call_targets::direct_boxed_runtime;

    let access = match (direct_boxed_runtime(op)?, op.operands.len()) {
        (RuntimeFn::Buffer2dGet, 3) => PackedAccess::Read,
        (RuntimeFn::Buffer2dSet, 4) => PackedAccess::Write,
        _ => return None,
    };
    (op.results.len() == 1
        && (0..op.operands.len())
            .all(|index| op.operand_custody(index) == ParameterCustody::Borrowed))
    .then_some(access)
}

fn expand_packed_access(
    func: &mut TirFunction,
    current: BlockId,
    mut call: TirOp,
    access: PackedAccess,
) -> BlockId {
    let original = call.results[0];
    let span = call.source_span;
    let commit = func.fresh_block();
    let miss = func.fresh_block();
    let join = func.fresh_block();
    let hit = fresh_typed(func, TirType::Bool);
    let (probe_result, result, materialize) = match access {
        PackedAccess::Read => {
            let raw = fresh_typed(func, TirType::I64);
            let result = fresh_typed(func, TirType::DynBox);
            (
                raw,
                result,
                new_op(OpCode::BoxVal, vec![raw], vec![result], span),
            )
        }
        PackedAccess::Write => {
            let result = fresh_typed(func, TirType::None);
            (
                result,
                result,
                new_op(OpCode::ConstNone, vec![], vec![result], span),
            )
        }
    };
    let operation = access.probe(&call, probe_result, hit);
    end_block(
        func,
        current,
        vec![operation],
        cond_branch(hit, commit, miss),
    );
    func.insert_block(new_block(commit, vec![materialize], branch(join, result)));

    let residual = fresh_typed(func, TirType::DynBox);
    call.results[0] = residual;
    func.insert_block(new_block(miss, vec![call], branch(join, residual)));

    // The original continuation, including any call-return observation,
    // runs once on either edge. It may expose the returned None or unwind.
    finish(func, join, original, vec![], Terminator::Unreachable);
    join
}

fn expand_truthiness(func: &mut TirFunction, block: BlockId, op: TirOp) -> ExpandedValue {
    let value = op.operands[0];
    let result = op.results[0];
    let span = op.source_span;

    let bool_block = func.fresh_block();
    let check_int = func.fresh_block();
    let int_block = func.fresh_block();
    let slow = func.fresh_block();
    let join = func.fresh_block();
    let is_bool = fresh_typed(func, TirType::Bool);
    let bool_truth = fresh_typed(func, TirType::Bool);
    let is_int = fresh_typed(func, TirType::Bool);
    let payload = fresh_typed(func, TirType::I64);
    let zero = fresh_typed(func, TirType::I64);
    let int_truth = fresh_typed(func, TirType::Bool);
    let slow_truth = fresh_typed(func, TirType::Bool);

    end_block(
        func,
        block,
        vec![new_op(OpCode::IsBoolWord, vec![value], vec![is_bool], span)],
        cond_branch(is_bool, bool_block, check_int),
    );
    let unbox = vec![new_op(
        OpCode::UnboxBoolWord,
        vec![value],
        vec![bool_truth],
        span,
    )];
    func.insert_block(new_block(bool_block, unbox, branch(join, bool_truth)));
    let check = vec![new_op(OpCode::IsInlineInt, vec![value], vec![is_int], span)];
    func.insert_block(new_block(
        check_int,
        check,
        cond_branch(is_int, int_block, slow),
    ));
    let int_ops = vec![
        new_op(OpCode::UnboxInlineInt, vec![value], vec![payload], span),
        TirOp::const_int(0, zero).with_span(span),
        new_op(OpCode::Ne, vec![payload, zero], vec![int_truth], span),
    ];
    func.insert_block(new_block(int_block, int_ops, branch(join, int_truth)));
    let mut slow_op = op;
    slow_op.results = vec![slow_truth];
    func.insert_block(new_block(slow, vec![slow_op], branch(join, slow_truth)));
    finish(func, join, result, vec![], Terminator::Unwind);
    ExpandedValue { join, slow }
}

/// The `False` constants a fused `int(str(x))` may name as its "base given"
/// flag. Only a constant proves the call passed no base.
fn unbased_int_flags(func: &TirFunction) -> HashSet<ValueId> {
    func.blocks()
        .flat_map(|block| &block.ops)
        .filter(|op| op.opcode == OpCode::ConstBool && op.payload.bool_value() == Some(false))
        .flat_map(|op| op.results.iter().copied())
        .collect()
}

/// The operand of a fused `int(str(x))` (`IntFromStrOfObj`) that passes no
/// base, the only form whose result is `x` for an inline int.
pub(crate) fn rendered_int_operand(op: &TirOp, unbased: &HashSet<ValueId>) -> Option<ValueId> {
    let [value, _base, has_base] = op.operands[..] else {
        return None;
    };
    (op.opcode == OpCode::Copy
        && op.origin == Some(molt_ir::OpKind::IntFromStrOfObj)
        && op.results.len() == 1
        && unbased.contains(&has_base))
    .then_some(value)
}

/// `int(str(x))`, no base, round trips an inline int exactly: its decimal
/// form has at most 15 digits (far under the 4300-digit conversion limit),
/// `int.__str__` and the decimal parse call no Python code, and `bool`,
/// subclasses and heap ints are not inline ints. The arm yields `x`; every
/// other operand keeps the runtime call, which owns the general conversion
/// and its errors.
///
/// ```text
///   %r = IntFromStrOfObj %x, %base, %false
/// becomes
///   %t = IsInlineInt %x ; cond_br %t, ^join(%x), ^slow
/// ^slow: %r2 = IntFromStrOfObj %x, %base, %false ; br ^join(%r2)
/// ^join(%r): the rest of the block
/// ```
fn expand_rendered_int(func: &mut TirFunction, block: BlockId, op: TirOp) -> BlockId {
    let value = op.operands[0];
    let result = op.results[0];
    let span = op.source_span;
    let slow = func.fresh_block();
    let join = func.fresh_block();
    let inline = fresh_typed(func, TirType::Bool);
    end_block(
        func,
        block,
        vec![new_op(OpCode::IsInlineInt, vec![value], vec![inline], span)],
        Terminator::CondBranch {
            cond: inline,
            then_block: join,
            then_args: vec![value],
            else_block: slow,
            else_args: Vec::new(),
        },
    );
    let mut slow_op = op;
    let slow_result = fresh_typed(func, TirType::DynBox);
    slow_op.results = vec![slow_result];
    func.insert_block(new_block(slow, vec![slow_op], branch(join, slow_result)));
    finish(func, join, result, vec![], Terminator::Unwind);
    join
}

fn const_int(value: ValueId, constant: i64, span: Option<(u32, u32)>) -> TirOp {
    TirOp::const_int(constant, value).with_span(span)
}

fn runtime_call(
    runtime: molt_ir::runtime_fn_generated::RuntimeFn,
    operands: Vec<ValueId>,
    results: Vec<ValueId>,
    span: Option<(u32, u32)>,
) -> TirOp {
    let mut op = new_op(OpCode::CallRuntime, operands, results, span);
    op.runtime = Some(runtime);
    op
}

/// ```text
///   %r = Call[guarded @target] %f, args...
/// becomes
///   %e = CallRuntime[direct_call_eligible] %f, nargs, shape ; cond_br %e != 0, ^code, ^slow
/// ^code:   %c = CodeIs[@target] %f ; cond_br %c, ^enter, ^slow
/// ^enter:  %d = RecursionAdmits ; cond_br %d, ^direct, ^refuse
/// ^direct: RecursionCount ; %r1 = DirectCall[@target] %f, args... ; RecursionRelease
///          br ^join(%r1)
/// ^refuse: CallRuntime[raise_recursion_error] ; %n = ConstNone ; br ^join(%n)
/// ^slow:   %r2 = Call[guarded @target] %f, args...   ; the op, unchanged
/// ^join(%r): the rest of the block, then its terminator
/// ```
///
/// The admission ops cannot raise. The direct call and the RecursionError
/// raise keep the call's exception source, so the check after the join reads
/// one source. The direct call takes the call's argument custody but borrows
/// the callable, which therefore outlives the call; on the refused path no op
/// takes the inputs, so drop insertion releases them there.
///
/// A `proven` call (HF-846 slice 2) has no `^code` and no `^slow`: its block
/// ends in `^enter`'s recursion check. Integration proved the callee is the
/// target's function object, with an exact positional call of a
/// positional-only signature and matching entry custody, so the admission
/// call and the code guard would always pass. When that target takes a
/// closure (`proven == Some(true)`, design 78 5.10), `^direct` first reads the
/// callee's closure tuple and passes it after the callable, where the
/// target's entry takes its environment:
///
/// ```text
/// ^direct: RecursionCount ; %env = FunctionClosure %f
///          %r1 = DirectCall[@target] %f, %env, args... ; RecursionRelease
/// ```
///
/// The tuple is the one the runtime's binding would pass, read live, so a
/// write to one of its cells is seen by the callee. Both `%f` and `%env` are
/// borrowed; `%f` owns `%env` and outlives the call.
fn expand_guarded_call(
    func: &mut TirFunction,
    block: BlockId,
    op: TirOp,
    proven: Option<bool>,
    callback_free: bool,
    next_op: Option<&TirOp>,
    exception_labels: &std::cell::OnceCell<HashMap<i64, BlockId>>,
    implicit_handler_words: &HashSet<ValueId>,
) -> BlockId {
    use molt_ir::runtime_fn_generated::RuntimeFn;
    let callee = op.operands[0];
    let result = op.results[0];
    let span = op.source_span;
    let supplied = (op.operands.len() - 1) as i64;
    // Bit 0: the entry takes a closure (never, here). Bit 1: the entry's
    // custody must match this instruction's adoption of its arguments.
    let shape = if op.argument_custody().is_some() {
        0b10
    } else {
        0
    };

    let code = func.fresh_block();
    let enter = (!callback_free).then(|| func.fresh_block());
    let direct = func.fresh_block();
    let charge = enter.map(|enter| (enter, func.fresh_block()));
    let admission = charge.map_or(direct, |(enter, _)| enter);
    let [slow, join] = [(); 2].map(|()| func.fresh_block());

    if proven.is_some() {
        end_block(func, block, vec![], branch_to(admission));
    } else {
        let nargs = fresh_typed(func, TirType::I64);
        let shape_word = fresh_typed(func, TirType::I64);
        let eligible = fresh_typed(func, TirType::I64);
        let zero = fresh_typed(func, TirType::I64);
        let admitted = fresh_typed(func, TirType::Bool);
        end_block(
            func,
            block,
            vec![
                const_int(nargs, supplied, span),
                const_int(shape_word, shape, span),
                {
                    // The admission answer is a machine word, 0 or 1: the
                    // exact facts every raise question reads must know the
                    // compare on it cannot raise.
                    let mut admission = runtime_call(
                        RuntimeFn::FunctionDirectCallEligible,
                        vec![callee, nargs, shape_word],
                        vec![eligible],
                        span,
                    );
                    admission.mark_exact_result_proof(&TirType::I64);
                    admission
                },
                const_int(zero, 0, span),
                new_op(OpCode::Ne, vec![eligible, zero], vec![admitted], span),
            ],
            cond_branch(admitted, code, slow),
        );

        let same_code = fresh_typed(func, TirType::Bool);
        let mut code_is = new_op(OpCode::CodeIs, vec![callee], vec![same_code], span);
        code_is.callee = op.callee;
        func.insert_block(new_block(
            code,
            vec![code_is],
            cond_branch(same_code, admission, slow),
        ));
    }

    let observer = charge.and_then(|_| {
        next_op.filter(|check| {
            !implicit_handler_words.contains(&result)
                && crate::tir::type_refine::checked_result_observer(func, exception_labels, check)
                    .is_some()
        })
    });
    let direct_continuation = observer.is_some() && proven.is_some();
    let direct_result = if direct_continuation {
        result
    } else {
        fresh_typed(func, TirType::DynBox)
    };
    let mut call = op.clone();
    call.results = vec![direct_result];
    let (environment, call) = captured_direct_call(func, call, proven == Some(true));
    let mut direct_ops = Vec::new();
    if charge.is_some() {
        direct_ops.push(new_op(OpCode::RecursionCount, vec![], vec![], span));
    }
    direct_ops.extend(environment);
    direct_ops.push(call);
    if let Some((enter, refuse)) = charge {
        direct_ops.push(new_op(OpCode::RecursionRelease, vec![], vec![], span));
        let (admission, guard_branch) = recursion_admission(func, span, direct, refuse);
        func.insert_block(new_block(enter, admission, guard_branch));
        let mut failure = recursion_refusal(func, &op, observer, refuse);
        if observer.is_none() {
            // A handler that reads the result directly still needs the physical
            // word to dominate its use. An unobserved call exposes the sentinel.
            let none = fresh_typed(func, TirType::None);
            failure
                .ops
                .push(new_op(OpCode::ConstNone, vec![], vec![none], span));
            failure.terminator = branch(join, none);
        }
        func.insert_block(failure);
        if direct_continuation {
            func.insert_block(new_block(direct, direct_ops, Terminator::Unwind));
            return direct;
        }
    }
    func.insert_block(new_block(direct, direct_ops, branch(join, direct_result)));

    if proven.is_none() {
        let slow_result = fresh_typed(func, TirType::DynBox);
        let mut slow_call = op;
        slow_call.results = vec![slow_result];
        func.insert_block(new_block(slow, vec![slow_call], branch(join, slow_result)));
    }
    finish(func, join, result, vec![], Terminator::Unwind);
    join
}

fn captured_direct_call(
    func: &mut TirFunction,
    mut call: TirOp,
    closure: bool,
) -> (Option<TirOp>, TirOp) {
    call.opcode = OpCode::DirectCall;
    call.origin = None;
    let mut custody = call.argument_custody().map(<[_]>::to_vec);
    if let Some(custody) = custody.as_mut() {
        custody[0] = crate::ir::ParameterCustody::Borrowed;
    }
    let environment = closure.then(|| {
        let environment = fresh_typed(func, TirType::DynBox);
        let load = new_op(
            OpCode::FunctionClosure,
            vec![call.operands[0]],
            vec![environment],
            call.source_span,
        );
        call.operands.insert(1, environment);
        if let Some(custody) = custody.as_mut() {
            custody.insert(1, crate::ir::ParameterCustody::Borrowed);
        }
        load
    });
    if let Some(custody) = custody {
        call.set_argument_custody(&custody);
    }
    (environment, call)
}

#[cfg(test)]
mod tests;
