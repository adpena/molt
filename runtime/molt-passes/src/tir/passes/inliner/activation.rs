//! The inlined activation of a call site (design 20 §1.6).
//!
//! A call binds its arguments to the callee's parameters, runs the body,
//! clears the callee frame at each exit and hands the caller one owned result.
//! A splice keeps that contract with the drop pass's own plan rather than a
//! model of its own:
//!
//! * **Bindings.** A parameter the activation owns binds to an owned
//!   `binding_alias` of its argument: every `Transferred` parameter, and a
//!   `Borrowed` one whose argument the caller could otherwise release inside
//!   the body (an owned value the caller does not read after the call). Any
//!   other argument binds directly: a raw carrier holds no reference, and a
//!   caller parameter or a value the caller reads later outlives the
//!   activation by itself.
//! * **Frame clear.** Before each exit the activation releases what the
//!   callee's own `Return` releases there ([`frame_clear`]). A callee that
//!   links its own record releases its home bindings last, in the target's
//!   slot clear order (last slot first on CPython 3.14+), as its record would.
//!   Then come its `Borrowed` bindings, as the caller releases a
//!   borrowed argument after the call. Each release is a `DelBoundary`: a
//!   Python boundary that the caller's DropInsertion places once and never
//!   moves.
//! * **Result.** A return that names a frame binding returns an owned
//!   `binding_alias` taken before that frame clear, as CPython's `LOAD_FAST`
//!   precedes its frame clear, so the call's result never carries a binding of
//!   the activation on to the caller's boundary.
//!
//! A `del` of a parameter the activation owns no reference for releases
//! nothing. Any other explicit release of one would end the caller's reference
//! and has no activation equivalent: eligibility refuses a callee that releases
//! a `Borrowed` parameter so (`InlineWhyNot::UnownedParameterRelease`), and a
//! site whose raw argument binds a `Transferred` parameter that the callee
//! releases so is not spliced.

use molt_ir::FunctionId;
use molt_ir::deterministic_hash::{HashMap, HashSet};

use crate::ir::ParameterCustody;
use crate::tir::blocks::{BlockId, Terminator};
use crate::tir::function::TirFunction;
use crate::tir::op_kinds_generated::{
    ExplicitReleaseOperands, opcode_explicit_release_operands_table,
};
use crate::tir::ops::{AttrDict, AttrValue, Dialect, OpCode, TirOp};
use crate::tir::passes::alias_analysis::{AliasUnionFind, build_alias_union_find};
use crate::tir::passes::drop_insertion::{DROP_INSERTED_ATTR, frame_clear};
use crate::tir::passes::escape_analysis::{ParameterCapture, op_result_defines_del};
use crate::tir::passes::frame_home_placement::{HomeBinding, HomeBindings, JoinPolicy};
use crate::tir::passes::liveness::{TirLivenessResult, surviving_read_liveness};
use crate::tir::passes::ownership_lattice_min::{OwnershipRootFacts, owned_alias};
use crate::tir::types::TirType;
use crate::tir::values::ValueId;

use crate::tir::call_graph::StaticCallSite;

use super::sync_frame;

/// How a call argument binds its callee parameter in the activation.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub(super) enum Binding {
    /// The parameter names the argument; the activation holds no reference.
    Direct,
    /// This fresh temporary's existing reference supplies the activation's
    /// binding. Its frame clear releases the original owner at the same exit.
    Move,
    /// The parameter names an owned `binding_alias` of the argument, which the
    /// activation releases at its frame clear.
    Owned,
}

/// The activations one inliner run prepares, and what the caller being
/// spliced guarantees about its arguments. A callee is final before any
/// caller splices it, so its prepared bodies serve every later caller.
#[derive(Default)]
pub(super) struct Activations {
    caller: Option<CallerFacts>,
    rewritten_reads: HashSet<(BlockId, usize)>,
    pub(super) capture: ParameterCapture,
    prepared: HashMap<(FunctionId, Vec<Binding>), Option<TirFunction>>,
    /// The target lowers `AsyncWorkPending`, so an observable splice services
    /// a poll's work on a cold arm and keeps its frame state there.
    pub(super) split_polls: bool,
}

/// What a caller, read before its first splice, guarantees about the values
/// it passes. Every site's arguments are values of the unspliced caller.
struct CallerFacts {
    aliases: AliasUnionFind,
    raw: HashSet<ValueId>,
    full_range_raw: HashSet<ValueId>,
    liveness: TirLivenessResult,
    last_read: HashMap<(BlockId, ValueId), usize>,
    parameters: HashSet<ValueId>,
    immutable_cells: HashSet<ValueId>,
    physical_home_arguments: HashSet<(BlockId, usize, ValueId)>,
    checked_results: HashSet<ValueId>,
    single_use_sequences: HashSet<ValueId>,
}

impl Activations {
    /// Begins a caller's sites: its facts are read before its first splice.
    pub(super) fn enter_caller<'a>(&mut self, sites: impl IntoIterator<Item = &'a StaticCallSite>) {
        self.caller = None;
        self.rewritten_reads.clear();
        self.rewritten_reads
            .extend(sites.into_iter().map(|site| (site.block, site.op_index)));
    }

    /// How each argument of the call at `site` binds its parameter of `callee`,
    /// starting after any environment parameter supplied by the splice.
    pub(super) fn bindings(
        &mut self,
        caller: &TirFunction,
        callee: &TirFunction,
        site: &StaticCallSite,
        arguments: &[ValueId],
        first_parameter: usize,
    ) -> Vec<Binding> {
        let facts = self
            .caller
            .get_or_insert_with(|| CallerFacts::compute(caller, &self.rewritten_reads));
        arguments
            .iter()
            .enumerate()
            .map(|(position, &argument)| {
                let position = first_parameter + position;
                if facts.raw.contains(&argument) {
                    return Binding::Direct;
                }
                if callee.parameter_custody(position) == ParameterCustody::Transferred {
                    return Binding::Owned;
                }
                if facts.kept_alive_at(site, argument) {
                    return Binding::Direct;
                }
                if facts.single_use_sequences.contains(&argument) {
                    let op = &caller.blocks[&site.block].ops[site.op_index];
                    // The static site has already bound its positional arguments.
                    // Locate the actual physical operand, including any callable.
                    if let Some(index) = op.operands.iter().position(|&operand| operand == argument)
                        && self.capture.noncapturing_operand(op, index, |id| {
                            (id == site.callee).then_some(callee)
                        })
                    {
                        return Binding::Move;
                    }
                }
                Binding::Owned
            })
            .collect()
    }

    /// Whether a stable owner independently keeps this value alive until
    /// the rewritten invocation exits. `bindings` records the original body.
    pub(super) fn caller_keeps_alive(&self, site: &StaticCallSite, value: ValueId) -> bool {
        self.caller
            .as_ref()
            .is_some_and(|facts| facts.kept_alive_at(site, value))
    }

    /// An initialized immutable cell can independently own a captured
    /// callable even when there is no surviving syntactic SSA use.
    pub(super) fn immutable_cell_holds(&self, value: ValueId) -> bool {
        self.caller
            .as_ref()
            .is_some_and(|facts| facts.immutable_cells.contains(&facts.aliases.root(value)))
    }

    /// Only reference-bearing homes need a runtime owner during the splice.
    pub(super) fn frame_parameter_outlives(&self, site: &StaticCallSite, value: ValueId) -> bool {
        self.caller.as_ref().is_some_and(|facts| {
            // A raw full-range int has no carrier refcount, but boxing
            // it for a Python home can create a separate heap object.
            !facts.full_range_raw.contains(&value)
                && (facts.raw.contains(&value)
                    || facts.kept_alive_at(site, value)
                    || facts.physical_frame_holds(site, value))
        })
    }

    /// The body to splice for `callee` under `bindings`, or `None` when no
    /// activation keeps the call's reference contract.
    pub(super) fn prepare(
        &mut self,
        callee_id: FunctionId,
        callee: &TirFunction,
        bindings: &[Binding],
    ) -> Option<&TirFunction> {
        // A moved credit and a retained one use the same prepared callee.
        // Only the caller-side parameter binding emits a different operation.
        let frame: Vec<_> = bindings
            .iter()
            .map(|&binding| {
                if binding == Binding::Move {
                    Binding::Owned
                } else {
                    binding
                }
            })
            .collect();
        self.prepared
            .entry((callee_id, frame))
            .or_insert_with_key(|(_, frame)| prepare_activation(callee, frame))
            .as_ref()
    }

    /// The driver splices only original sites. A splice can copy its own
    /// observer onto the callee's unwind path, with the same external
    /// successor and payload. It cannot introduce a new bypass of another
    /// original call's observer or use an original value it did not receive.
    pub(super) fn checked_result_is_success_only(&self, result: ValueId) -> bool {
        self.caller
            .as_ref()
            .is_some_and(|facts| facts.checked_results.contains(&result))
    }
}

impl CallerFacts {
    fn compute(caller: &TirFunction, rewritten_reads: &HashSet<(BlockId, usize)>) -> Self {
        let aliases = build_alias_union_find(caller);
        let (carriers, checked_results) =
            crate::representation_facts::analyze_representations_and_checked_calls(caller);
        let mut single_use_sequences = HashSet::default();
        if !caller.frame_locals_exposed() && !caller.has_state_machine() {
            for op in caller.blocks.values().flat_map(|block| &block.ops) {
                if matches!(op.opcode, OpCode::BuildList | OpCode::BuildTuple)
                    && let [result] = op.results[..]
                    && !op_result_defines_del(op)
                    && OwnershipRootFacts::result_holds_own_reference(op, result, &aliases)
                    && op.operands.iter().all(|value| {
                        carriers
                            .get(value)
                            .is_some_and(|carrier| carrier.boxed_refcount_is_noop())
                    })
                {
                    single_use_sequences.insert(result);
                }
            }
            if !single_use_sequences.is_empty() {
                let uses = super::super::dce::build_use_counts(caller);
                single_use_sequences.retain(|value| uses.get(value) == Some(&1));
            }
        }
        let physical_home_arguments = super::super::frame_location_placement::held_call_arguments(
            caller,
            rewritten_reads,
            &aliases,
            &carriers,
        );
        let full_range_raw = carriers
            .iter()
            .filter_map(|(&id, carrier)| carrier.is_raw_i64_full_deopt().then_some(id))
            .collect();
        let raw = carriers
            .into_iter()
            .filter_map(|(id, carrier)| carrier.carrier_refcount_is_noop().then_some(id))
            .collect();
        let liveness = surviving_read_liveness(caller, &aliases, &raw, rewritten_reads);
        let mut last_read = HashMap::default();
        let mut immutable_cells = HashSet::default();
        for (&id, block) in &caller.blocks {
            for (index, op) in block.ops.iter().enumerate() {
                if op.opcode == OpCode::StaticCellLoad
                    && let [result] = op.results[..]
                    && op
                        .global_slot()
                        .is_some_and(|slot| slot.cell && slot.init_once)
                {
                    immutable_cells.insert(aliases.root(result));
                }
                if !rewritten_reads.contains(&(id, index)) {
                    for &operand in &op.operands {
                        last_read.insert((id, aliases.root(operand)), index);
                    }
                }
            }
            block.terminator.for_each_value(|value| {
                last_read.insert((id, aliases.root(value)), block.ops.len());
            });
        }
        let parameters = caller.blocks[&caller.entry_block]
            .args
            .iter()
            .map(|parameter| aliases.root(parameter.id))
            .collect();
        Self {
            aliases,
            raw,
            full_range_raw,
            liveness,
            last_read,
            parameters,
            immutable_cells,
            physical_home_arguments,
            checked_results,
            single_use_sequences,
        }
    }

    fn physical_frame_holds(&self, site: &StaticCallSite, value: ValueId) -> bool {
        self.physical_home_arguments.contains(&(
            site.block,
            site.op_index,
            self.aliases.root(value),
        ))
    }

    /// A later read must survive every admitted splice. Original coordinates
    /// remain usable even when a prior splice moves the read to a continuation.
    fn kept_alive_at(&self, site: &StaticCallSite, value: ValueId) -> bool {
        let root = self.aliases.root(value);
        self.parameters.contains(&root)
            || self
                .last_read
                .get(&(site.block, root))
                .is_some_and(|&last| last > site.op_index)
            || self.liveness.is_live_out(site.block, root)
    }
}

/// The callee body the splice clones for `bindings`: the parameter custody
/// the activation holds, each exit's frame clear, and owned captures of the
/// frame bindings a return names.
fn prepare_activation(callee: &TirFunction, bindings: &[Binding]) -> Option<TirFunction> {
    // The module phase inlines before terminal DropInsertion. A body whose RC
    // is already placed for its own frame has no plan left to reproduce.
    if matches!(
        callee.attrs.get(DROP_INSERTED_ATTR),
        Some(AttrValue::Bool(true))
    ) {
        return None;
    }
    let owns = |position: usize| {
        bindings[position] == Binding::Owned
            && callee.parameter_custody(position) == ParameterCustody::Transferred
    };
    if releases_unowned_parameter(callee, |position| !owns(position)) {
        return None;
    }
    let parameters: Vec<ValueId> = callee.blocks[&callee.entry_block]
        .args
        .iter()
        .map(|parameter| parameter.id)
        .collect();
    let aliases = build_alias_union_find(callee);
    let unowned: HashSet<ValueId> = (0..parameters.len())
        .filter(|&position| !owns(position))
        .map(|position| aliases.root(parameters[position]))
        .collect();
    let mut body = callee.clone();
    for block in body.blocks.values_mut() {
        block.ops.retain_mut(|op| {
            if op.opcode != OpCode::DelBoundary {
                return true;
            }
            op.operands
                .retain(|&value| !unowned.contains(&aliases.root(value)));
            !op.operands.is_empty()
        });
    }
    let custody: Vec<ParameterCustody> = (0..parameters.len())
        .map(|position| {
            if owns(position) {
                ParameterCustody::Transferred
            } else {
                ParameterCustody::Borrowed
            }
        })
        .collect();
    body.set_parameter_custody(&custody);
    let clears = frame_clear(&body);
    // A callee that links its own record clears its homes at each exit, in
    // the target's slot order, which differs across versions. The splice
    // turns its home stores into plain copies, so the teardown ends each
    // home's binding there itself, in that order.
    let record = match HomeBindings::entry_shape(callee) {
        Some(shape) => {
            let mut ranks: HashMap<ValueId, usize> = HashMap::default();
            for (value, rank) in sync_frame::record_clear_ranks(callee, shape)? {
                let entry = ranks.entry(aliases.root(value)).or_insert(rank);
                *entry = (*entry).min(rank);
            }
            Some((
                ranks,
                HomeBindings::analyze(callee, JoinPolicy::ExistingValues)?,
            ))
        }
        None => None,
    };
    let borrowed: Vec<ValueId> = (0..parameters.len())
        .filter(|&position| bindings[position] == Binding::Owned && !owns(position))
        .map(|position| parameters[position])
        .collect();
    let mut exits: Vec<BlockId> = body
        .blocks
        .iter()
        .filter(|(_, block)| block.terminator.exits_activation())
        .map(|(&exit, _)| exit)
        .collect();
    exits.sort_unstable_by_key(|exit| exit.0);
    for exit in exits {
        let clear = clears.get(&exit);
        let captured: HashSet<ValueId> = clear
            .into_iter()
            .flat_map(|clear| clear.published.iter().copied())
            .chain(borrowed.iter().map(|&parameter| aliases.root(parameter)))
            .collect();
        let mut releases = clear.map(|clear| clear.teardown()).unwrap_or_default();
        if let Some((ranks, homes)) = &record {
            // What a home binds at the exit ends there, not at its last use.
            // A parameter the activation holds no reference for ends with
            // the caller's binding, which may be a view of the caller's own
            // home, so it gets no boundary.
            let ops = callee.blocks[&exit].ops.len();
            let mut ended: HashSet<ValueId> = releases
                .iter()
                .map(|&value| aliases.root(value))
                .chain(unowned.iter().copied())
                .collect();
            for binding in homes.before(exit, ops).unwrap_or_default() {
                if let HomeBinding::Bound(value) = *binding
                    && ended.insert(aliases.root(value))
                {
                    releases.push(value);
                }
            }
            // DropInsertion places what no home binds before the record
            // clears; the record then clears its homes in slot order.
            releases.sort_by_key(|value| ranks.get(&aliases.root(*value)).copied());
        }
        releases.extend(&borrowed);
        let mut values = body.blocks[&exit]
            .terminator
            .exit_values()
            .expect("activation exit")
            .to_vec();
        let mut teardown = Vec::with_capacity(releases.len());
        for value in &mut values {
            if captured.contains(&aliases.root(*value)) {
                let capture = body.fresh_value();
                if let Some(ty) = value_type(&body, *value) {
                    body.value_types.insert(capture, ty);
                }
                teardown.push(owned_alias(*value, capture, None));
                *value = capture;
            }
        }
        teardown.extend(releases.into_iter().map(del_boundary));
        let block = body.blocks.get_mut(&exit).expect("frame exit block");
        block.ops.extend(teardown);
        if let Terminator::Return { values: returned } = &mut block.terminator {
            *returned = values;
        }
    }
    Some(body)
}

/// Whether `callee` releases a parameter the activation owns no reference for
/// (`unowned`, by position) other than by a Python `del`. Such a release ends
/// the caller's reference, which no activation can give back.
pub(super) fn releases_unowned_parameter(
    callee: &TirFunction,
    unowned: impl Fn(usize) -> bool,
) -> bool {
    let released: Vec<ValueId> = callee
        .blocks
        .values()
        .flat_map(|block| &block.ops)
        .filter(|op| op.opcode != OpCode::DelBoundary)
        .flat_map(released_operands)
        .collect();
    if released.is_empty() {
        return false;
    }
    let aliases = build_alias_union_find(callee);
    let roots: HashSet<ValueId> = callee.blocks[&callee.entry_block]
        .args
        .iter()
        .enumerate()
        .filter(|&(position, _)| unowned(position))
        .map(|(_, parameter)| aliases.root(parameter.id))
        .collect();
    released
        .into_iter()
        .any(|value| roots.contains(&aliases.root(value)))
}

/// The operands `op` releases by itself, from the generated release table.
fn released_operands(op: &TirOp) -> Vec<ValueId> {
    match opcode_explicit_release_operands_table(op.opcode, op.operands.len()) {
        ExplicitReleaseOperands::None => Vec::new(),
        ExplicitReleaseOperands::All => op.operands.clone(),
        ExplicitReleaseOperands::One(index) => {
            op.operands.get(index).copied().into_iter().collect()
        }
    }
}

/// The Python boundary that ends the binding `value`.
fn del_boundary(value: ValueId) -> TirOp {
    TirOp {
        origin: None,
        runtime: None,
        callee: None,
        dialect: Dialect::Molt,
        opcode: OpCode::DelBoundary,
        operands: vec![value],
        results: Vec::new(),
        attrs: AttrDict::default(),
        source_span: None,
    }
}

/// The type `func` gives `value`, an op result or a block argument.
fn value_type(func: &TirFunction, value: ValueId) -> Option<TirType> {
    func.value_types.get(&value).cloned().or_else(|| {
        func.blocks
            .values()
            .flat_map(|block| &block.args)
            .find(|argument| argument.id == value)
            .map(|argument| argument.ty.clone())
    })
}
