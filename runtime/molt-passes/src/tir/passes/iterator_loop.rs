//! Loops that consume one iterator through one step, recognized by the
//! iterator's producer rather than by the frontend's syntax.
//!
//! A `for` loop steps a hidden iterator once per iteration:
//!
//! ```text
//!   it = GetIter(iterable)            // outside the loop
//!   H(..):                            // loop header
//!     ...
//!     (item, done) = IterNextUnboxed(it)   // step S, once per iteration
//!     ...
//!   D: cond_br done, exit, next      // the step's test
//!   next: <body uses item> ... br H   // latches
//! ```
//!
//! After generator fusion the same loop carries the iterator through header
//! arguments, frame-state brackets bind it, and copies forward it; the step
//! need not sit in the header. A [`StepLoop`] is admitted by facts, not shape:
//!
//! 1. S executes exactly once per iteration: its block's innermost loop is
//!    the header's loop, and the step's test dominates every latch.
//! 2. `done` has one use, the test's branch, which leaves the loop when the
//!    iterator is exhausted and otherwise enters `next`, whose only
//!    predecessor is the test; every read of `item` but an exception
//!    observation lies in `next`'s dominance region.
//! 3. The iterator is the result of a `GetIter` outside the loop, reached
//!    through value-forwarding copies and joins whose every input carries
//!    the same value ([`DefUse::root`]).
//! 4. S is the iterator's only consumer. Every other use of every value that
//!    may carry it (a copy, a join an edge passes it to, a handler argument
//!    an exception edge's payload binds) observes the object without
//!    advancing it: an identity test, an exception payload, or a frame-state binding
//!    (a hidden iterator slot names no code local, so the runtime binds
//!    nothing for it). A user-named iterator (`it = iter(r); for x in it`)
//!    is the operand of a second `GetIter`, so its loop resolves to that
//!    iterator rather than to a sequence and is never admitted.
//!
//! Under these facts the loop's items are a pure function of the iterable's
//! producer, so a pass that knows the producer (a range, a function-built
//! tuple) may replace the step without changing what any other code reads.

use molt_ir::deterministic_hash::{HashMap, HashSet};
use molt_ir::runtime_fn_generated::RuntimeFn;

use crate::tir::analysis::{Analysis, LoopForest, LoopForestResult};
use crate::tir::blocks::{BlockId, Terminator};
use crate::tir::dominators::{
    CfgEdgePolicy, DominatorTree, build_pred_map, build_pred_map_with, compute_dominator_tree,
    exception_label_to_block, exception_transfer_target, executable_reachable_blocks,
};
use crate::tir::function::TirFunction;
use crate::tir::op_kinds_generated::{RangeDevirtRole, opcode_range_devirt_role_table};
use crate::tir::ops::{OpCode, TirOp};
use crate::tir::values::ValueId;
use molt_ir::OpKind;
use molt_ir::tir::decline::{DeclineSite, IteratorReader, StepLoopRefusal};

use super::value_identity::forwarded_python_value_source;

/// Where an SSA value is defined.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Def {
    Arg(BlockId),
    Op { block: BlockId, index: usize },
}

/// One read of an SSA value in executable code.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Use {
    Op {
        block: BlockId,
        index: usize,
    },
    /// Edge argument `index` into `target`, sent from `source`.
    Edge {
        source: BlockId,
        target: BlockId,
        index: usize,
    },
    /// A branch condition, switch value or returned value of `block`.
    Terminator {
        block: BlockId,
    },
}

/// What one value is known to carry, in the optimistic join lattice.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Carried {
    /// No input has reached the join yet (only cycles so far).
    Nothing,
    /// Every path carries this producer's value.
    Root(ValueId),
    /// Paths carry different values: the join is its own producer.
    Mixed,
}

impl Carried {
    fn join(self, other: Self) -> Self {
        match (self, other) {
            (Self::Nothing, x) | (x, Self::Nothing) => x,
            (Self::Root(a), Self::Root(b)) if a == b => self,
            _ => Self::Mixed,
        }
    }
}

/// Definitions and executable uses of every value, and each join's inputs.
pub(super) struct DefUse {
    defs: HashMap<ValueId, Def>,
    /// A block argument's inputs over executable terminator edges. A block an
    /// exception edge reaches gets no entry: its arguments are their own roots.
    incoming: HashMap<ValueId, Vec<ValueId>>,
    uses: HashMap<ValueId, Vec<Use>>,
    exception_targets: HashSet<BlockId>,
    labels: HashMap<i64, BlockId>,
    /// Each value's root ([`DefUse::root`]), solved once.
    roots: HashMap<ValueId, ValueId>,
}

impl DefUse {
    pub(super) fn build(func: &TirFunction) -> Self {
        let reachable = executable_reachable_blocks(func);
        let exception_targets = exception_targets(func);
        let mut defs = HashMap::default();
        let mut incoming: HashMap<ValueId, Vec<ValueId>> = HashMap::default();
        let mut uses: HashMap<ValueId, Vec<Use>> = HashMap::default();
        for (block, body) in func.block_entries() {
            for arg in &body.args {
                defs.insert(arg.id, Def::Arg(block));
            }
            for (index, op) in body.ops.iter().enumerate() {
                for &result in &op.results {
                    defs.insert(result, Def::Op { block, index });
                }
                if reachable.contains(&block) {
                    for &operand in &op.operands {
                        uses.entry(operand)
                            .or_default()
                            .push(Use::Op { block, index });
                    }
                }
            }
            if !reachable.contains(&block) {
                continue;
            }
            body.terminator.for_each_edge(|target, args| {
                let params = func.get_block(target).map(|t| t.args.as_slice());
                for (index, &arg) in args.iter().enumerate() {
                    uses.entry(arg).or_default().push(Use::Edge {
                        source: block,
                        target,
                        index,
                    });
                    if let Some(param) = params.and_then(|params| params.get(index))
                        && !exception_targets.contains(&target)
                    {
                        incoming.entry(param.id).or_default().push(arg);
                    }
                }
            });
            let mut terminator_value = |value: ValueId| {
                uses.entry(value)
                    .or_default()
                    .push(Use::Terminator { block });
            };
            match &body.terminator {
                Terminator::CondBranch { cond, .. } => terminator_value(*cond),
                Terminator::Switch { value, .. } => terminator_value(*value),
                Terminator::Return { values } => values.iter().for_each(|&v| terminator_value(v)),
                Terminator::Branch { .. }
                | Terminator::StateDispatch { .. }
                | Terminator::Unwind
                | Terminator::Unreachable => {}
            }
        }
        let mut def_use = Self {
            defs,
            incoming,
            uses,
            exception_targets,
            labels: exception_label_to_block(func),
            roots: HashMap::default(),
        };
        def_use.roots = def_use.solve_roots(func);
        def_use
    }

    /// Solve every value's root at once: the optimistic fixpoint of "the one
    /// value every path carries", as SSA copy propagation through phis
    /// computes it (Wegman and Zadeck's lattice: nothing, one value, mixed).
    /// A join starts at nothing and rises; a copy carries its source; any
    /// other producer, and a join an exception edge reaches, carries itself.
    fn solve_roots(&self, func: &TirFunction) -> HashMap<ValueId, ValueId> {
        let mut state: HashMap<ValueId, Carried> = HashMap::default();
        let mut joins: Vec<ValueId> = Vec::new();
        for (&value, def) in &self.defs {
            match def {
                Def::Arg(block)
                    if !self.exception_targets.contains(block)
                        && self.incoming.contains_key(&value) =>
                {
                    joins.push(value);
                    state.insert(value, Carried::Nothing);
                }
                _ => {}
            }
        }
        joins.sort_unstable();
        // A copy chain is acyclic: follow it to the first non-copy, which is
        // a join (whose state the fixpoint owns) or a producer.
        let source_of = |value: ValueId| -> ValueId {
            let mut value = value;
            while let Some(source) = self
                .op(func, value)
                .and_then(forwarded_python_value_source)
                .or_else(|| self.tuple_item_source(func, value))
            {
                value = source;
            }
            value
        };
        let carried = |state: &HashMap<ValueId, Carried>, value: ValueId| -> Carried {
            let source = source_of(value);
            match state.get(&source) {
                Some(Carried::Mixed) => Carried::Root(source),
                Some(&known) => known,
                None => Carried::Root(source),
            }
        };
        let mut changed = true;
        while changed {
            changed = false;
            for &join in &joins {
                let inputs = &self.incoming[&join];
                let next = inputs.iter().fold(Carried::Nothing, |acc, &input| {
                    if source_of(input) == join {
                        acc
                    } else {
                        acc.join(carried(&state, input))
                    }
                });
                let current = state[&join];
                let next = current.join(next);
                if next != current {
                    state.insert(join, next);
                    changed = true;
                }
            }
        }
        let mut roots = HashMap::default();
        for &value in self.defs.keys() {
            let source = source_of(value);
            let root = match state.get(&source) {
                Some(Carried::Root(root)) => *root,
                Some(Carried::Nothing | Carried::Mixed) | None => source,
            };
            roots.insert(value, root);
        }
        roots
    }

    fn op<'f>(&self, func: &'f TirFunction, value: ValueId) -> Option<&'f TirOp> {
        match self.defs.get(&value)? {
            Def::Op { block, index } => func.get_block(*block)?.ops.get(*index),
            Def::Arg(_) => None,
        }
    }

    /// The item a result of an unpack of a tuple the function built carries:
    /// a tuple never changes, so its unpack's result `k` is its item `k`.
    fn tuple_item_source(&self, func: &TirFunction, value: ValueId) -> Option<ValueId> {
        let unpack = self.op(func, value)?;
        let [tuple] = unpack.operands.as_slice() else {
            return None;
        };
        if unpack.opcode != OpCode::UnpackSequence {
            return None;
        }
        let mut tuple = *tuple;
        while let Some(source) = self.op(func, tuple).and_then(forwarded_python_value_source) {
            tuple = source;
        }
        let built = self.op(func, tuple)?;
        let Some(crate::tir::ops::FreshContainer::Tuple(items)) = built.fresh_container() else {
            return None;
        };
        if built.results != [tuple] || items.len() != unpack.results.len() {
            return None;
        }
        let position = unpack.results.iter().position(|&r| r == value)?;
        Some(items[position])
    }

    /// The producer whose value `value` always carries: through
    /// value-forwarding copies, and through joins whose every executable input
    /// (ignoring cycles back to the join) carries one value.
    pub(super) fn root(&self, value: ValueId) -> ValueId {
        self.roots.get(&value).copied().unwrap_or(value)
    }

    /// The operation that produces `value`'s root, if an operation does.
    pub(super) fn root_op<'f>(&self, func: &'f TirFunction, value: ValueId) -> Option<&'f TirOp> {
        self.op(func, self.root(value))
    }

    /// The handler arguments an exception edge of `op` binds to `value`.
    fn payload_params(&self, func: &TirFunction, op: &TirOp, value: ValueId) -> Vec<ValueId> {
        let Some(target) = exception_transfer_target(op, &self.labels) else {
            return Vec::new();
        };
        let params = &func.block(target).args;
        op.exception_payload()
            .iter()
            .zip(params)
            .filter(|(carried, _)| **carried == value)
            .map(|(_, param)| param.id)
            .collect()
    }

    /// Every value that may carry `root`'s object: forwarding copies of it,
    /// every join an edge passes it to (a join may merge it with another
    /// iterator, as a shared raise path does), and the handler arguments
    /// exception edges bind to it.
    fn aliases(&self, func: &TirFunction, root: ValueId) -> HashSet<ValueId> {
        let mut set = HashSet::from_iter([root]);
        let mut pending = vec![root];
        while let Some(value) = pending.pop() {
            for site in self.uses.get(&value).into_iter().flatten() {
                let carried: Vec<ValueId> = match *site {
                    Use::Op { block, index } => {
                        let op = &func.block(block).ops[index];
                        if forwarded_python_value_source(op) == Some(value) {
                            op.results.first().copied().into_iter().collect()
                        } else {
                            self.payload_params(func, op, value)
                        }
                    }
                    Use::Edge { target, index, .. } => func
                        .block(target)
                        .args
                        .get(index)
                        .map(|param| param.id)
                        .into_iter()
                        .collect(),
                    Use::Terminator { .. } => Vec::new(),
                };
                for carried in carried {
                    if set.insert(carried) {
                        pending.push(carried);
                    }
                }
            }
        }
        set
    }

    /// Whether the step at `step` is the only operation that advances or
    /// reads the iterator `root` (fact 4 of the module documentation); if
    /// not, the first reader that shares it.
    fn sole_consumer(
        &self,
        func: &TirFunction,
        root: ValueId,
        step: (BlockId, usize),
    ) -> Result<(), IteratorReader> {
        let aliases = self.aliases(func, root);
        let mut steps = 0usize;
        for &value in &aliases {
            for site in self.uses.get(&value).into_iter().flatten() {
                match *site {
                    Use::Op { block, index } => {
                        if (block, index) == step {
                            steps += 1;
                            continue;
                        }
                        let op = &func.block(block).ops[index];
                        // An exception edge's payload moves the object into
                        // a handler argument, itself one of the aliases. A
                        // custody end reads nothing; it retires with the
                        // iterator.
                        let observes = op.is_custody_end()
                            || forwarded_python_value_source(op) == Some(value)
                            || op.opcode == OpCode::CheckException
                            || matches!(op.opcode, OpCode::Is | OpCode::IsNot)
                            || op.runtime == Some(RuntimeFn::SplicedFrameBindHome);
                        if !observes {
                            return Err(IteratorReader::Op(op.opcode));
                        }
                    }
                    Use::Edge { target, index, .. } => {
                        let carried = func.block(target).args.get(index).map(|p| p.id);
                        if !carried.is_some_and(|param| aliases.contains(&param)) {
                            return Err(IteratorReader::UnboundEdge);
                        }
                    }
                    Use::Terminator { .. } => return Err(IteratorReader::Terminator),
                }
            }
        }
        if steps == 1 {
            Ok(())
        } else {
            Err(IteratorReader::StepTwice)
        }
    }
}

/// The blocks some exception edge of `func` reaches.
pub(super) fn exception_targets(func: &TirFunction) -> HashSet<BlockId> {
    let labels = exception_label_to_block(func);
    func.blocks()
        .flat_map(|block| &block.ops)
        .filter_map(|op| exception_transfer_target(op, &labels))
        .collect()
}

/// The iterator constructor: a `GetIter`, or its preserved frontend carrier
/// (a `Copy` of kind `Iter`) that generator bodies keep.
pub(super) fn is_iterator_constructor(op: &TirOp) -> bool {
    match opcode_range_devirt_role_table(op.opcode) {
        RangeDevirtRole::IteratorCandidate => true,
        _ => op.opcode == OpCode::Copy && op.origin == Some(OpKind::Iter),
    }
}

/// One `next` step and what [`StepLoopFacts::step_loop_outcomes`] found.
pub(super) struct StepOutcome {
    pub(super) site: DeclineSite,
    /// The iterable of the step's iterator constructor, when there is one.
    pub(super) iterable: Option<ValueId>,
    pub(super) outcome: Result<StepLoop, StepLoopRefusal>,
}

struct ConstructedIterator {
    iterator: ValueId,
    block: BlockId,
    iterable: ValueId,
}

/// A loop that consumes one iterator through one step (module documentation).
#[derive(Clone, Debug)]
pub(super) struct StepLoop {
    pub(super) header: BlockId,
    /// The header's terminator predecessors inside the loop.
    pub(super) latches: Vec<BlockId>,
    pub(super) step_block: BlockId,
    pub(super) step_index: usize,
    pub(super) item: ValueId,
    pub(super) done: ValueId,
    /// The block whose branch tests `done`: exhausted, it leaves the loop;
    /// with an item, it enters the body.
    pub(super) test: BlockId,
    /// Where the test goes with an item: the body's entry, whose only
    /// predecessor is the test and which dominates every latch.
    pub(super) next: BlockId,
    /// The `GetIter` result the step consumes.
    pub(super) iterator: ValueId,
    /// The root of the value the `GetIter` iterates.
    pub(super) iterable: ValueId,
}

/// The loop facts every step query reads, computed once per body.
pub(super) struct StepLoopFacts {
    pub(super) loops: LoopForestResult,
    pub(super) dominators: DominatorTree,
    pub(super) def_use: DefUse,
    terminator_preds: HashMap<BlockId, Vec<BlockId>>,
    /// Each loop block's innermost header.
    innermost: HashMap<BlockId, BlockId>,
}

impl StepLoopFacts {
    pub(super) fn compute(func: &TirFunction) -> Self {
        let loops = <LoopForest as Analysis>::compute(func);
        let mut by_size: Vec<BlockId> = loops.headers.clone();
        by_size.sort_by_key(|header| (std::cmp::Reverse(loops.bodies[header].len()), header.0));
        let mut innermost = HashMap::default();
        for header in by_size {
            for &block in &loops.bodies[&header] {
                innermost.insert(block, header);
            }
        }
        Self {
            dominators: compute_dominator_tree(func, &build_pred_map(func)),
            def_use: DefUse::build(func),
            terminator_preds: build_pred_map_with(func, CfgEdgePolicy::TerminatorOnly),
            innermost,
            loops,
        }
    }

    /// The loop body of `header`, header included.
    pub(super) fn body(&self, header: BlockId) -> &HashSet<BlockId> {
        &self.loops.bodies[&header]
    }

    /// Every step that forms a [`StepLoop`], in block order.
    pub(super) fn step_loops(&self, func: &TirFunction) -> Vec<StepLoop> {
        self.step_loop_outcomes(func)
            .into_iter()
            .filter_map(|step| step.outcome.ok())
            .collect()
    }

    /// Every `next` step that could start a step loop, with the loop or the
    /// fact that refused it.
    pub(super) fn step_loop_outcomes(&self, func: &TirFunction) -> Vec<StepOutcome> {
        let mut blocks: Vec<BlockId> = func.block_ids().collect();
        blocks.sort_unstable();
        let mut found = Vec::new();
        for block in blocks {
            for (index, op) in func.block(block).ops.iter().enumerate() {
                if opcode_range_devirt_role_table(op.opcode)
                    == RangeDevirtRole::NextUnboxedCandidate
                {
                    found.push(StepOutcome {
                        site: DeclineSite::of(op),
                        iterable: self
                            .constructed_iterator(func, op)
                            .map(|constructed| constructed.iterable),
                        outcome: self.step_loop(func, block, index),
                    });
                }
            }
        }
        found
    }

    /// The iterator a `next` step reads, when it is the result of one
    /// iterator constructor, with that constructor's block and the iterable
    /// it reads. Def-use alone decides it, so a refusal of the loop's shape
    /// still knows what the step iterates.
    fn constructed_iterator(
        &self,
        func: &TirFunction,
        step: &TirOp,
    ) -> Option<ConstructedIterator> {
        let [iterator_use] = step.operands.as_slice() else {
            return None;
        };
        let iterator = self.def_use.root(*iterator_use);
        let constructor = self.def_use.op(func, iterator)?;
        let Def::Op { block, .. } = self.def_use.defs[&iterator] else {
            return None;
        };
        let [source] = constructor.operands.as_slice() else {
            return None;
        };
        is_iterator_constructor(constructor).then(|| ConstructedIterator {
            iterator,
            block,
            iterable: self.def_use.root(*source),
        })
    }

    fn step_loop(
        &self,
        func: &TirFunction,
        block: BlockId,
        index: usize,
    ) -> Result<StepLoop, StepLoopRefusal> {
        use StepLoopRefusal as Refusal;
        let op = &func.block(block).ops[index];
        let ([_], [item, done]) = (op.operands.as_slice(), op.results.as_slice()) else {
            return Err(Refusal::Shape);
        };
        if op.is_async_work_poll() {
            return Err(Refusal::AsyncWorkPoll);
        }
        let header = *self.innermost.get(&block).ok_or(Refusal::NotInLoop)?;
        let body = self.body(header);
        let latches: Vec<BlockId> = self
            .terminator_preds
            .get(&header)
            .ok_or(Refusal::NoLatch)?
            .iter()
            .copied()
            .filter(|pred| body.contains(pred))
            .collect();
        if latches.is_empty() {
            return Err(Refusal::NoLatch);
        }
        // Fact 2: `done` is read only by the test's branch.
        let Some([Use::Terminator { block: test }]) =
            self.def_use.uses.get(done).map(Vec::as_slice)
        else {
            return Err(Refusal::DoneReadElsewhere);
        };
        let Terminator::CondBranch {
            cond,
            then_block: exit,
            else_block: next,
            ..
        } = &func.block(*test).terminator
        else {
            return Err(Refusal::TestShape);
        };
        let (test, exit, next) = (*test, *exit, *next);
        if *cond != *done
            || body.contains(&exit)
            || !body.contains(&next)
            || self.innermost.get(&test) != Some(&header)
            || self.terminator_preds.get(&next).map(Vec::as_slice) != Some(&[test])
            || self.def_use.exception_targets.contains(&next)
        {
            return Err(Refusal::TestShape);
        }
        // Fact 1: the test, and so the step, runs once on every iteration.
        if !self.dominators.dominates(block, test)
            || !latches
                .iter()
                .all(|&latch| self.dominators.dominates(next, latch))
        {
            return Err(Refusal::NotEveryIteration);
        }
        // Fact 2: the item is read only where the step produced one.
        for site in self.def_use.uses.get(item).into_iter().flatten() {
            let at = match *site {
                Use::Op { block, index } => {
                    if func.block(block).ops[index].opcode == OpCode::CheckException {
                        continue;
                    }
                    block
                }
                Use::Edge { source, .. } => source,
                Use::Terminator { block } => block,
            };
            if !self.dominators.dominates(next, at) {
                return Err(Refusal::ItemOutsideStep);
            }
        }
        // Fact 3: the iterator is one `GetIter` outside the loop.
        let ConstructedIterator {
            iterator,
            block: constructor_block,
            iterable,
        } = self
            .constructed_iterator(func, op)
            .ok_or(Refusal::IteratorNotConstructed)?;
        if body.contains(&constructor_block) {
            return Err(Refusal::IteratorNotConstructed);
        }
        // Fact 4: nothing else advances or reads it.
        self.def_use
            .sole_consumer(func, iterator, (block, index))
            .map_err(Refusal::IteratorShared)?;
        Ok(StepLoop {
            header,
            latches,
            step_block: block,
            step_index: index,
            item: *item,
            done: *done,
            test,
            next,
            iterator,
            iterable,
        })
    }
}
