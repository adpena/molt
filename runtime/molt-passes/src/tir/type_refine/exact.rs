//! Exact provenance, distinct from annotation/guard type refinement.
//!
//! A Python annotation admits overriding subclasses. Intrinsic producers and
//! computations on exact operands do not. This monotone SSA transfer uses the
//! existing generated result/effect rules without importing return hints.
//!
//! The lattice holds the exact scalars and `Class(id)`: an instance whose
//! class is exactly one class statement, produced only by that statement's
//! allocation (I6, design 78 section 5.1). Scalar consumers read
//! [`extract_exact_scalar_map`], which keeps the scalars; the type flow keys
//! its contexts on both (design 78 section 3.2).

use std::borrow::Cow;
use std::cell::OnceCell;
use std::collections::BTreeSet;

use molt_ir::deterministic_hash::{HashMap, HashSet};

use crate::tir::blocks::{BlockId, Terminator, TirBlock};
use crate::tir::dominators::executable_reverse_postorder;
use crate::tir::function::TirFunction;
use crate::tir::op_kinds_generated::{
    TypeRefineOperandTypeRule, comparison_scalar_domain, opcode_exact_scalar_result_tir_type,
    opcode_operand_independent_result_tir_type, opcode_type_refine_operand_type_rule_table,
    text_conversion_result_is_exact_str,
};
use crate::tir::ops::{OpCode, TirOp};
use crate::tir::types::TirType;
use crate::tir::value_edges::ValueEdges;
use crate::tir::values::ValueId;

use super::cfg_edges::{
    collect_branch_edges, collect_exception_edges, handler_entry_blocks, resumed_entry_blocks,
};
use super::checked_results::CheckedResults;
use super::result_inference::infer_result_facts_with_attrs;

fn exact_or_bottom(ty: TirType) -> TirType {
    // A machine-word int and a heap int are one Python type: their join is
    // an exact `int` of any size (a counter that starts at `operator_index`'s
    // result and steps by a small constant, for example).
    if let TirType::Union(members) = &ty
        && members
            .iter()
            .all(|member| matches!(member, TirType::I64 | TirType::BigInt))
    {
        return TirType::BigInt;
    }
    if let Some(outer) = ty.exact_container_outer() {
        // An exact builtin container keeps its kind, never its contents.
        return outer;
    }
    if ty == TirType::Never
        || comparison_scalar_domain(&ty).is_some()
        || matches!(ty, TirType::Class(_))
    {
        ty
    } else {
        TirType::DynBox
    }
}

/// A builder's result is exactly its builtin container: `BuildList`,
/// `BuildDict` and `BuildSet` by their fixed result type, `BuildTuple` by its
/// refine rule. No builder makes a subclass instance.
fn exact_container_builder(op: &TirOp) -> Option<TirType> {
    if op.results.len() != 1 {
        return None;
    }
    if opcode_type_refine_operand_type_rule_table(op.opcode)
        == TypeRefineOperandTypeRule::BuildTuple
    {
        return Some(TirType::Tuple(None));
    }
    opcode_operand_independent_result_tir_type(op.opcode, 0)?.exact_container_outer()
}

/// Permission to interpret a producer's scalar payload. Only the exact SSA
/// solver can construct this witness; declarations and guards cannot mint it.
#[derive(Clone, Copy, Debug, Eq, Hash, PartialEq)]
pub struct ExactScalarWitness {
    kind: crate::repr::ScalarKind,
}

impl ExactScalarWitness {
    pub fn kind(self) -> crate::repr::ScalarKind {
        self.kind
    }

    pub fn ty(self) -> TirType {
        use crate::repr::ScalarKind;
        match self.kind {
            ScalarKind::Int => TirType::I64,
            ScalarKind::Bool => TirType::Bool,
            ScalarKind::Float => TirType::F64,
            ScalarKind::Str => TirType::Str,
            ScalarKind::NoneValue => TirType::None,
        }
    }
}

/// Project the exact solver's facts into non-forgeable lowering permissions.
pub fn exact_scalar_witnesses(func: &TirFunction) -> HashMap<ValueId, ExactScalarWitness> {
    use crate::repr::ScalarKind;
    extract_exact_scalar_map(func)
        .into_iter()
        .filter_map(|(id, ty)| {
            let kind = match ty.semantic_type() {
                TirType::I64 | TirType::BigInt => ScalarKind::Int,
                TirType::Bool => ScalarKind::Bool,
                TirType::F64 => ScalarKind::Float,
                TirType::Str => ScalarKind::Str,
                TirType::None => ScalarKind::NoneValue,
                _ => return None,
            };
            Some((id, ExactScalarWitness { kind }))
        })
        .collect()
}

/// Facts one solve starts from beyond the body's own producers: the exact
/// type of each parameter on entry and of the results of calls whose callee
/// is resolved (design 78, section 3.3). A plain solve reads the body's own
/// seeds, its `exact_param_types` and each op's `exact_result_proof`; the
/// type flow passes the seeds of the context it evaluates.
#[derive(Clone, Copy, Debug, Default)]
pub struct ExactSeeds<'a> {
    /// One type per parameter; a missing entry is `DynBox`.
    pub params: &'a [TirType],
    pub call_results: Option<ExactCallResults<'a>>,
}

/// A body's result-to-site index is shared by all its contexts. Only the
/// types change as the callees' return facts converge.
#[derive(Clone, Copy, Debug)]
pub struct ExactCallResults<'a> {
    pub sites: &'a HashMap<ValueId, usize>,
    /// `Never` while the callee's return type is still unknown.
    pub types: &'a [TirType],
}

pub fn extract_exact_scalar_map(func: &TirFunction) -> HashMap<ValueId, TirType> {
    exact_scalar_map_from_plan(ExactScalarPlan::new(func))
}

/// Add the joins of exact builtin scalars to an exact scalar map: a block
/// argument whose every executable input is an exact `int`, `bool`, `float`,
/// `str` or `None` (directly, through a value-forwarding copy, or through
/// another such join) holds one of those objects, typed as their `Union`.
/// No member defines a finalizer, so a release of the argument runs no Python
/// code, and none is a user class. The solve is optimistic: every join starts
/// admitted and loses its fact when an input does not hold one.
pub fn with_builtin_scalar_joins(func: &TirFunction, exact: &mut HashMap<ValueId, TirType>) {
    let builtin = |ty: &TirType| {
        matches!(
            ty.semantic_type(),
            TirType::I64
                | TirType::BigInt
                | TirType::Bool
                | TirType::F64
                | TirType::Str
                | TirType::None
        )
    };
    let handlers = handler_entry_blocks(func);
    let mut sources: HashMap<ValueId, ValueId> = HashMap::default();
    for op in func.blocks().flat_map(|block| &block.ops) {
        if let Some(source) = op.copy_value_source() {
            sources.insert(op.results[0], source);
        }
    }
    let root = |mut value: ValueId| {
        while let Some(&source) = sources.get(&value) {
            value = source;
        }
        value
    };
    let mut inputs: HashMap<ValueId, Vec<ValueId>> = HashMap::default();
    for block in func.blocks() {
        block.terminator.for_each_edge(|target, args| {
            if handlers.contains(&target) {
                return;
            }
            if let Some(params) = func.get_block(target).map(|t| &t.args) {
                for (param, &arg) in params.iter().zip(args) {
                    inputs.entry(param.id).or_default().push(root(arg));
                }
            }
        });
    }
    let mut joins: HashMap<ValueId, Vec<TirType>> = inputs
        .keys()
        .filter(|value| !exact.contains_key(value))
        .map(|&value| (value, Vec::new()))
        .collect();
    loop {
        let mut changed = false;
        let candidates: Vec<ValueId> = joins.keys().copied().collect();
        for join in candidates {
            let mut members: Vec<TirType> = Vec::new();
            let mut admitted = true;
            for &input in &inputs[&join] {
                if input == join {
                    continue;
                }
                let found = match exact.get(&input) {
                    Some(ty) if builtin(ty) => Some(vec![ty.semantic_type().clone()]),
                    Some(_) => None,
                    None => joins.get(&input).cloned(),
                };
                let Some(found) = found else {
                    admitted = false;
                    break;
                };
                for ty in found {
                    if !members.contains(&ty) {
                        members.push(ty);
                    }
                }
            }
            if !admitted {
                joins.remove(&join);
                changed = true;
            } else if joins[&join] != members {
                joins.insert(join, members);
                changed = true;
            }
        }
        if !changed {
            break;
        }
    }
    for (value, members) in joins {
        match members.as_slice() {
            [] => {}
            [only] => {
                exact.insert(value, only.clone());
            }
            _ => {
                exact.insert(value, TirType::Union(members));
            }
        }
    }
}

pub(crate) fn exact_scalar_map_from_plan(plan: ExactScalarPlan<'_>) -> HashMap<ValueId, TirType> {
    plan.solve_scalars_and_spills().0
}

type SpillSources = HashMap<ValueId, Vec<ValueId>>;

/// Every value of `func` the exact solver proves an instance of exactly one
/// class statement (`TirType::Class`), from its own seeds and allocations.
pub fn extract_exact_class_map(func: &TirFunction) -> HashMap<ValueId, TirType> {
    let mut facts = solve_exact_scalars(
        func,
        ExactSeeds {
            params: &func.exact_param_types,
            call_results: None,
        },
    );
    facts.retain(|_, ty| matches!(ty, TirType::Class(_)));
    facts
}

/// The exact scalar facts of `func` from `seeds` and its producers: every
/// reachable value, with `Never` for one no executable path has reached and
/// `DynBox` for one that is not an exact scalar.
pub fn solve_exact_scalars(func: &TirFunction, seeds: ExactSeeds<'_>) -> HashMap<ValueId, TirType> {
    ExactScalarPlan::new(func).solve_once(seeds)
}

/// Input-independent shape of a body, shared by every interprocedural context.
pub(crate) struct ExactScalarPlan<'a> {
    func: &'a TirFunction,
    order: Cow<'a, [BlockId]>,
    /// Blocks entered by an exception transfer or a resume. Their arguments
    /// have no ordinary incoming edge.
    handlers: HashSet<BlockId>,
    /// Blocks a suspended activation resumes into: their arguments hold no
    /// fact. A handler's arguments join its binding exception payloads.
    resumed: HashSet<BlockId>,
    incoming: HashMap<BlockId, Vec<Vec<ValueId>>>,
    initial: HashMap<ValueId, TirType>,
    has_feedback: bool,
    spill_sources: SpillSources,
    users: OnceCell<ValueEdges<ValueId, usize>>,
    successful_integers: HashSet<ValueId>,
    checked: Cow<'a, CheckedResults>,
    projected_calls: HashMap<ValueId, &'a crate::tir::ops::TirOp>,
    returns: Vec<ValueId>,
    has_non_value_return: bool,
}

/// A sparse backwards walk of the values returned by one body. It can pause
/// at a checked invocation while the module derives that callee's origin.
pub(crate) struct ReturnParameterSearch {
    origins: HashMap<ValueId, ReturnOrigin>,
    pending: Vec<ValueId>,
    visited: HashSet<ValueId>,
    parameter: Option<usize>,
}

enum ReturnOrigin {
    Parameter(usize),
    Copy(ValueId),
    Join(BlockId, usize),
}

impl ReturnParameterSearch {
    fn new(plan: &ExactScalarPlan<'_>) -> Self {
        use crate::tir::passes::value_identity::forwarded_python_value_source;
        let entry = plan.func.block(plan.func.entry_block);
        let mut origins: HashMap<_, _> = entry
            .args
            .iter()
            .take(plan.func.param_types.len())
            .enumerate()
            .map(|(position, arg)| (arg.id, ReturnOrigin::Parameter(position)))
            .collect();
        for &id in plan.order.iter() {
            let block = plan.func.block(id);
            if plan.normal_incoming_edges(id).is_some() {
                for (position, arg) in block.args.iter().enumerate() {
                    origins.insert(arg.id, ReturnOrigin::Join(id, position));
                }
            }
            for op in &block.ops {
                // A checked projection must pass the continuation proof.
                // Copy forwarding would instead ask about the mixed-use ABI word.
                if op.has_valid_shape()
                    && op.checked_call_result_source().is_none()
                    && let Some(source) = forwarded_python_value_source(op)
                {
                    origins.insert(op.results[0], ReturnOrigin::Copy(source));
                }
            }
        }
        Self {
            origins,
            pending: plan.returns.clone(),
            visited: HashSet::default(),
            parameter: None,
        }
    }

    /// All returned values must trace to one formal. Copies may retain or
    /// release ownership and a call may still fail. This proves the successful
    /// result's Python value only.
    pub(crate) fn advance<E>(
        &mut self,
        plan: &ExactScalarPlan<'_>,
        mut call_actual: impl FnMut(&TirOp) -> Result<Option<ValueId>, E>,
    ) -> Result<Option<usize>, E> {
        while let Some(value) = self.pending.pop() {
            if !self.visited.insert(value) {
                continue;
            }
            match self.origins.get(&value) {
                Some(&ReturnOrigin::Parameter(origin)) => {
                    if self.parameter.is_some_and(|current| current != origin) {
                        return Ok(None);
                    }
                    self.parameter = Some(origin);
                }
                Some(&ReturnOrigin::Copy(source)) => self.pending.push(source),
                Some(&ReturnOrigin::Join(block, position)) => {
                    for edge in &plan.incoming[&block] {
                        let Some(&actual) = edge.get(position) else {
                            return Ok(None);
                        };
                        self.pending.push(actual);
                    }
                }
                None => {
                    let Some(call) = plan.checked.checked_compiled_call(plan.func, value) else {
                        return Ok(None);
                    };
                    match call_actual(call) {
                        Ok(Some(actual)) => self.pending.push(actual),
                        Ok(None) => return Ok(None),
                        Err(dependency) => {
                            // Resume at exactly this projection after the
                            // callee becomes known. A CFG backedge is visited
                            // once and cannot invent a formal seed.
                            self.visited.remove(&value);
                            self.pending.push(value);
                            return Err(dependency);
                        }
                    }
                }
            }
        }
        Ok(self.parameter)
    }
}

impl<'a> ExactScalarPlan<'a> {
    pub(crate) fn new(func: &'a TirFunction) -> Self {
        let order = executable_reverse_postorder(func);
        let checked = CheckedResults::collect(func, &order);
        Self::from_checked(func, Cow::Owned(order), Cow::Owned(checked))
    }

    pub(crate) fn from_checked(
        func: &'a TirFunction,
        order: Cow<'a, [BlockId]>,
        checked: Cow<'a, CheckedResults>,
    ) -> Self {
        let handlers = handler_entry_blocks(func);
        let resumed = resumed_entry_blocks(func);
        let labels = crate::tir::dominators::exception_label_to_block(func);
        let mut initial = HashMap::default();
        let mut incoming: HashMap<BlockId, Vec<Vec<ValueId>>> = HashMap::default();
        let mut returns = Vec::new();
        let mut has_non_value_return = false;
        let projected_calls = checked
            .projections
            .iter()
            .map(|(&projection, word)| {
                let site = checked.sites[word];
                (projection, &func.block(site.block).ops[site.call])
            })
            .collect();
        let mut seen = HashSet::default();
        let spill_sources = super::spill_slot_sources(func);
        // A resume load can depend on a definition visited later in RPO,
        // including a definition after that load in the very same block.
        let mut has_feedback = !spill_sources.is_empty();
        for id in order.iter() {
            seen.insert(*id);
            let block = func.block(*id);
            for arg in &block.args {
                initial.insert(arg.id, TirType::Never);
            }
            for op in &block.ops {
                for &result in &op.results {
                    initial.insert(result, TirType::Never);
                }
            }
            let edges = collect_branch_edges(block)
                .into_iter()
                .chain(collect_exception_edges(block, &labels));
            for (target, args) in edges {
                // Ordinary SSA operands are dominated by their definitions.
                // Only a payload on a backward edge can make an earlier
                // block's input depend on a later definition.
                has_feedback |= !args.is_empty() && seen.contains(&target);
                incoming.entry(target).or_default().push(args);
            }
            if let Terminator::Return { values } = &block.terminator {
                if let [value] = values.as_slice() {
                    returns.push(*value);
                } else {
                    has_non_value_return = true;
                }
            }
        }
        let successful_integers = checked
            .sites
            .iter()
            .filter_map(|(&word, site)| (!site.compiled && !site.physical_use).then_some(word))
            .collect();
        Self {
            func,
            successful_integers,
            checked,
            projected_calls,
            order,
            handlers,
            resumed,
            incoming,
            initial,
            spill_sources,
            has_feedback,
            users: OnceCell::new(),
            returns,
            has_non_value_return,
        }
    }

    pub(crate) fn forwarded_return_parameter(&self) -> Option<usize> {
        self.return_parameter_search()?
            .advance(self, |_| Ok::<_, ()>(None))
            .ok()
            .flatten()
    }

    /// Only executable, value-returning paths can establish a forwarded formal.
    pub(crate) fn return_parameter_search(&self) -> Option<ReturnParameterSearch> {
        let entry = self.func.entry_block;
        if self.incoming.contains_key(&entry)
            || self.handlers.contains(&entry)
            || self.returns.is_empty()
            || self.has_non_value_return
        {
            return None;
        }
        Some(ReturnParameterSearch::new(self))
    }

    pub(crate) fn return_values(&self) -> &[ValueId] {
        &self.returns
    }

    pub(crate) fn has_non_value_return(&self) -> bool {
        self.has_non_value_return
    }

    pub(crate) fn block_order(&self) -> &[BlockId] {
        &self.order
    }

    pub(crate) fn normal_incoming_edges(&self, block: BlockId) -> Option<&[Vec<ValueId>]> {
        if block == self.func.entry_block || self.handlers.contains(&block) {
            return None;
        }
        self.incoming.get(&block).map(Vec::as_slice)
    }

    pub(crate) fn checked_call_values<T>(
        &self,
        fact_of: impl Fn(&TirOp) -> Option<T>,
    ) -> Vec<(ValueId, T)> {
        self.checked.checked_call_values(self.func, fact_of)
    }

    pub(crate) fn solve(&self, seeds: ExactSeeds<'_>) -> HashMap<ValueId, TirType> {
        self.solve_from(self.initial.clone(), seeds)
    }

    pub(super) fn solve_scalars_and_spills(mut self) -> (HashMap<ValueId, TirType>, SpillSources) {
        let seeds = ExactSeeds {
            params: &self.func.exact_param_types,
            call_results: None,
        };
        let initial = std::mem::take(&mut self.initial);
        let mut facts = self.solve_from(initial, seeds);
        facts.retain(|_, ty| comparison_scalar_domain(ty).is_some());
        (facts, self.spill_sources)
    }

    fn solve_once(mut self, seeds: ExactSeeds<'_>) -> HashMap<ValueId, TirType> {
        let initial = std::mem::take(&mut self.initial);
        self.solve_from(initial, seeds)
    }

    fn solve_from(
        &self,
        mut facts: HashMap<ValueId, TirType>,
        seeds: ExactSeeds<'_>,
    ) -> HashMap<ValueId, TirType> {
        if !self.has_feedback {
            for id in self.order.iter() {
                self.refine_block(self.func.block(*id), &mut facts, seeds, |_| {});
            }
            return facts;
        }

        // All contexts of this body share its input-dependent edges. Same-block
        // SSA uses have already seen the new value, except block arguments fed
        // by a self edge, which are recorded separately.
        let users = self.users.get_or_init(|| self.cross_block_users());
        let mut dirty = BTreeSet::new();
        let mut first_visit = 0;
        loop {
            let rank = if first_visit < self.order.len() {
                let rank = first_visit;
                first_visit += 1;
                rank
            } else if let Some(rank) = dirty.pop_first() {
                rank
            } else {
                break;
            };
            self.refine_block(
                self.func.block(self.order[rank]),
                &mut facts,
                seeds,
                |value| {
                    dirty.extend(
                        users
                            .from(&value)
                            .copied()
                            .filter(|&rank| rank < first_visit),
                    )
                },
            );
        }
        facts
    }

    fn cross_block_users(&self) -> ValueEdges<ValueId, usize> {
        let mut owners = HashMap::default();
        for (rank, id) in self.order.iter().enumerate() {
            let block = self.func.block(*id);
            for arg in &block.args {
                owners.insert(arg.id, rank);
            }
            for op in &block.ops {
                for &result in &op.results {
                    owners.insert(result, rank);
                }
            }
        }
        let mut users = ValueEdges::default();
        for (rank, id) in self.order.iter().enumerate() {
            let block = self.func.block(*id);
            if !self.resumed.contains(id)
                && let Some(edges) = self.incoming.get(id)
            {
                for edge in edges {
                    for &value in edge.iter().take(block.args.len()) {
                        users.add(value, rank);
                    }
                }
            }
            for op in &block.ops {
                if op.results.is_empty() {
                    continue;
                }
                if let Some(sources) = self.spill_sources.get(&op.results[0]) {
                    for &source in sources {
                        users.add(source, rank);
                    }
                }
                for &value in &op.operands {
                    if owners.get(&value).is_some_and(|&owner| owner != rank) {
                        users.add(value, rank);
                    }
                }
            }
        }
        users
    }

    fn refine_block(
        &self,
        block: &TirBlock,
        facts: &mut HashMap<ValueId, TirType>,
        seeds: ExactSeeds<'_>,
        mut changed: impl FnMut(ValueId),
    ) {
        let block_id = block.id;
        for (index, arg) in block.args.iter().enumerate() {
            // A parameter holds its seed on function entry; a branch back
            // to the entry block joins its own arguments to that seed.
            let entry_seed = (block_id == self.func.entry_block)
                .then(|| seeds.params.get(index).cloned().unwrap_or(TirType::DynBox));
            let ty = if self.resumed.contains(&block_id) {
                TirType::DynBox
            } else if let Some(edges) = self.incoming.get(&block_id) {
                edges
                    .iter()
                    .fold(entry_seed.unwrap_or(TirType::Never), |ty, edge| {
                        let incoming = edge
                            .get(index)
                            .and_then(|value| facts.get(value))
                            .unwrap_or(&TirType::DynBox);
                        ty.meet(incoming)
                    })
            } else {
                entry_seed.unwrap_or(TirType::DynBox)
            };
            let next = exact_or_bottom(facts[&arg.id].meet(&ty));
            if facts[&arg.id] != next {
                facts.insert(arg.id, next);
                changed(arg.id);
            }
        }
        for op in &block.ops {
            let Some(&first_result) = op.results.first() else {
                continue;
            };
            let valid_shape = op.has_valid_shape();
            let origin = if op.operands.len() == 1 && op.results.len() == 1 {
                op.origin
            } else {
                None
            };
            // A fixed result shape needs neither operand facts nor a
            // temporary vector to describe its one result.
            if valid_shape
                && op.results.len() == 1
                && let Some(ty) = opcode_exact_scalar_result_tir_type(op.opcode, origin, 0)
            {
                let previous = facts.get_mut(&first_result).expect("planned result");
                let next = exact_or_bottom(previous.meet(&ty));
                if *previous != next {
                    *previous = next;
                    changed(first_result);
                }
                continue;
            }
            let call = self
                .projected_calls
                .get(&first_result)
                .copied()
                .unwrap_or(op);
            let seeded = if matches!(call.opcode, OpCode::Call | OpCode::CallLoadedMethod) {
                seeds.call_results.and_then(|results| {
                    results
                        .sites
                        .get(&call.results[0])
                        .map(|&index| &results.types[index])
                })
            } else {
                None
            };
            let types = if !valid_shape || self.checked.unproven.contains(&first_result) {
                vec![TirType::DynBox; op.results.len()]
            } else if let Some(seeded) = seeded {
                // The callee context's return type (design 78, 3.3).
                vec![seeded.clone(); op.results.len()]
            } else if let Some(proven) = call.exact_result_proof()
                && call.checked_call_result_source().is_none()
            {
                // The late stage replaced an op whose result was exact.
                vec![proven; op.results.len()]
            } else if let Some(sources) = self.spill_sources.get(&first_result) {
                // The physical reload restores a Python value. It can carry
                // exact identity without changing the slot's boxed ABI.
                vec![sources.iter().fold(TirType::Never, |ty, source| {
                    ty.meet(facts.get(source).unwrap_or(&TirType::DynBox))
                })]
            } else if self.successful_integers.contains(&first_result) {
                // Semantic Python int, including a heap-backed BigInt.
                vec![TirType::I64]
            } else if let Some(source) =
                crate::tir::passes::value_identity::forwarded_python_value_source(op)
            {
                vec![facts.get(&source).cloned().unwrap_or(TirType::DynBox)]
            } else if let Some(container) = exact_container_builder(op) {
                vec![container]
            } else if let Some(class) = super::result_inference::exact_allocation_class(op) {
                // An allocation's result is exactly its class statement's
                // instance (I6, C1).
                vec![class; op.results.len()]
            } else {
                let operand_types: Vec<_> = op
                    .operands
                    .iter()
                    .map(|value| facts.get(value).cloned().unwrap_or(TirType::DynBox))
                    .collect();
                if op.opcode == OpCode::Copy
                    && let [operand] = operand_types.as_slice()
                    && text_conversion_result_is_exact_str(op.origin, operand)
                {
                    // The operand's builtin __str__/__repr__ slot builds an
                    // exact str (op_kinds.toml text_conversion_exact_str).
                    for &result in &op.results {
                        let next = exact_or_bottom(facts[&result].meet(&TirType::Str));
                        if facts[&result] != next {
                            facts.insert(result, next);
                            changed(result);
                        }
                    }
                    continue;
                }
                let instance =
                    crate::tir::op_semantics::op_instance_facts(op.opcode, &operand_types);
                let effects = instance
                    .as_ref()
                    .map_or_else(|| op.opcode.definition().effects, |facts| facts.effects);
                if let Some(ty) = instance.and_then(|facts| facts.result_type) {
                    vec![ty; op.results.len()]
                } else if let Some(ty) =
                    crate::tir::call_targets::gpu_runtime_result_type_for_op(op)
                {
                    vec![ty; op.results.len()]
                } else if op.opcode != OpCode::Copy && effects.consistent && effects.effect_free {
                    infer_result_facts_with_attrs(op.opcode, &operand_types, None, op.results.len())
                } else {
                    vec![TirType::DynBox; op.results.len()]
                }
            };
            for (index, (&result, inferred)) in op.results.iter().zip(types).enumerate() {
                // Output shape is independent of purity: a mutable runtime
                // read or checked arithmetic may still produce an exact
                // Boolean status. Never broadcast slot zero into siblings.
                let ty = if valid_shape {
                    opcode_exact_scalar_result_tir_type(op.opcode, origin, index)
                        .unwrap_or(inferred)
                } else {
                    inferred
                };
                let next = exact_or_bottom(facts[&result].meet(&ty));
                if facts[&result] != next {
                    facts.insert(result, next);
                    changed(result);
                }
            }
        }
    }
}

#[cfg(test)]
mod builtin_join_tests {
    use super::*;
    use crate::tir::values::TirValue;

    /// entry: one = 1; check (payload one) -> handler h(x); return. The
    /// handler's argument holds what the binding exception transfer carried.
    #[test]
    fn a_handler_argument_joins_its_exception_payloads() {
        let mut func = TirFunction::new(
            "handled".into(),
            vec![],
            TirType::None,
            molt_ir::FunctionReturnAbi::Void,
        );
        func.has_exception_handling = true;
        let one = func.fresh_value();
        let caught = func.fresh_value();
        let handler = func.fresh_block();
        func.label_id_map.insert(handler.0, 5);
        let entry = func.entry_block;
        let one_op = TirOp::const_int(1, one);
        let mut check = TirOp::new(OpCode::CheckException, vec![one], vec![]);
        check.set_exception_label(Some(5));
        check.set_exception_edge_kind(crate::tir::op_kinds_generated::ExceptionEdgeKind::Origin);
        let block = func.block_mut(entry);
        block.ops = vec![one_op, check];
        block.terminator = Terminator::Return { values: vec![] };
        func.insert_block(TirBlock {
            id: handler,
            args: vec![TirValue {
                id: caught,
                ty: TirType::DynBox,
            }],
            ops: vec![],
            terminator: Terminator::Return { values: vec![] },
        });
        let exact = extract_exact_scalar_map(&func);
        assert_eq!(exact.get(&caught), Some(&TirType::I64));
    }

    /// entry: s = operator_index(p); br h(s); h(i): n = i + 1; br h(n). The
    /// counter joins a heap int with machine-word sums: an exact int.
    #[test]
    fn a_counter_joining_heap_and_machine_ints_is_an_exact_int() {
        let mut func = TirFunction::new(
            "counter".into(),
            vec![TirType::DynBox],
            TirType::None,
            molt_ir::FunctionReturnAbi::Void,
        );
        let param = func.block(func.entry_block).args[0].id;
        let start = func.fresh_value();
        let counter = func.fresh_value();
        let one = func.fresh_value();
        let next = func.fresh_value();
        let header = func.fresh_block();
        let entry = func.entry_block;
        let mut index = TirOp::new(OpCode::Copy, vec![param], vec![start]);
        index.origin = Some(molt_ir::OpKind::OperatorIndex);
        let block = func.block_mut(entry);
        block.ops = vec![index];
        block.terminator = Terminator::Branch {
            target: header,
            args: vec![start],
        };
        let one_op = TirOp::const_int(1, one);
        func.insert_block(TirBlock {
            id: header,
            args: vec![TirValue {
                id: counter,
                ty: TirType::DynBox,
            }],
            ops: vec![
                one_op,
                TirOp::new(OpCode::Add, vec![counter, one], vec![next]),
            ],
            terminator: Terminator::Branch {
                target: header,
                args: vec![next],
            },
        });
        let exact = extract_exact_scalar_map(&func);
        assert_eq!(exact.get(&start), Some(&TirType::BigInt));
        assert_eq!(exact.get(&counter), Some(&TirType::BigInt));
    }

    /// entry: br h(None); h(slot): v = iter item; br h(v) ... the slot joins
    /// None with an exact int; a second join also takes an opaque parameter.
    #[test]
    fn a_join_of_exact_builtin_scalars_is_a_union_and_an_opaque_input_is_not() {
        let mut func = TirFunction::new(
            "joins".into(),
            vec![TirType::DynBox],
            TirType::None,
            molt_ir::FunctionReturnAbi::Void,
        );
        let param = func.block(func.entry_block).args[0].id;
        let none = func.fresh_value();
        let one = func.fresh_value();
        let slot = func.fresh_value();
        let mixed = func.fresh_value();
        let next = func.fresh_value();
        let header = func.fresh_block();
        let entry = func.entry_block;
        let one_op = TirOp::const_int(1, one);
        let block = func.block_mut(entry);
        block.ops = vec![TirOp::new(OpCode::ConstNone, vec![], vec![none]), one_op];
        block.terminator = Terminator::Branch {
            target: header,
            args: vec![none, param],
        };
        func.insert_block(TirBlock {
            id: header,
            args: vec![
                TirValue {
                    id: slot,
                    ty: TirType::DynBox,
                },
                TirValue {
                    id: mixed,
                    ty: TirType::DynBox,
                },
            ],
            ops: vec![TirOp::new(OpCode::Copy, vec![one], vec![next])],
            terminator: Terminator::Branch {
                target: header,
                args: vec![next, next],
            },
        });
        let mut exact = extract_exact_scalar_map(&func);
        with_builtin_scalar_joins(&func, &mut exact);
        let Some(TirType::Union(members)) = exact.get(&slot) else {
            panic!("the slot joins None and an int: {:?}", exact.get(&slot));
        };
        assert!(members.contains(&TirType::None) && members.contains(&TirType::I64));
        assert!(!exact.contains_key(&mixed), "a parameter may be any object");
    }
}
