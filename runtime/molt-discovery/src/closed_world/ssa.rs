//! SSA form of one scope's variables (`rsolve.core.design.md` 5.2, 5.4).
//!
//! The construction is Braun et al., "Simple and Efficient Construction of
//! Static Single Assignment Form" (CC 2013), on a complete graph: a read
//! looks for the variable's last definition in its block, else asks each
//! predecessor, placing a phi where paths meet; a phi whose operands are all
//! one value (besides itself) is removed.
//!
//! Two extensions:
//!
//! - **Effect points.** A read after an effect point sees a
//!   [`ValueDef::Clobber`] of the definition before it. A memory variable
//!   (module globals and cells) can change there, through a callback the
//!   solve knows about: the solve gives its clobber the value
//!   `prev ⊔ writers(var)` when the point runs code and a callback may write
//!   the variable, and `prev` otherwise. Any variable's bound object can be
//!   written there through an alias: the solve expires the value's mutable
//!   contents when the point may write object state or run code
//!   (`invalidate_mutable_contents`). Both are decided per point, so each
//!   effect point after a definition gets its own clobber.
//! - **Exceptional edges** preserve the state before the throwing event's
//!   own write or delete, and carry the clobber of an effect that can run
//!   before it raises.
//!
//! A block that no path enters never runs, so an edge out of it brings no
//! definition to another block.

use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};
use std::num::NonZeroU32;

use crate::closed_world::cfg::{BlockId, Cfg, EffectKind, Event, Var, WriteSource};
use crate::closed_world::scope::{ScopeId, Storage};
use crate::tree::{Ctx, Node, NodeId, Tree};

/// A dense index of one SSA value of a scope.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct ValueId(pub u32);

impl ValueId {
    pub fn index(self) -> usize {
        self.0 as usize
    }
}

/// A dense index of one variable of a scope.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct VarId(pub u32);

impl VarId {
    pub fn index(self) -> usize {
        self.0 as usize
    }
}

/// One event's position: block and index in its event list.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct EventRef {
    pub block: BlockId,
    pub index: u32,
}

/// A phi's input range in its scope's operand arena.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct PhiOperands {
    start: u32,
    end: u32,
}

impl PhiOperands {
    fn range(self) -> std::ops::Range<usize> {
        self.start as usize..self.end as usize
    }
}

/// Where a value comes from.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ValueDef {
    /// The variable's value when the scope starts: unbound for a local or a
    /// class-namespace entry, the namespace's binding for a memory variable.
    Entry(VarId),
    /// The variable as written by an event (assignment, import, parameter).
    Write(EventRef),
    /// Unbound by a `del` (or the end of an `except ... as` handler).
    Delete(EventRef),
    /// A join where control paths meet.
    Phi {
        block: BlockId,
        operands: PhiOperands,
    },
    /// A variable after an effect point; `memory`: a callback may also
    /// rebind it there ([`crate::closed_world::cfg::Var::is_memory`]).
    Clobber {
        effect: EventRef,
        prev: ValueId,
        var: VarId,
        memory: bool,
    },
    /// No definition: no path enters the block, and the block has none before.
    Unreachable,
}

/// A module initializer's bare, operand-free call with a unique reaching
/// definition write if the intervening truth conversions are inert.
/// Captures are the globals read just before its callee.
#[derive(Clone, Debug)]
pub struct InitializerCall {
    pub definition: NodeId,
    pub callee: EventRef,
    pub truth_conversions: BTreeSet<EventRef>,
    pub captures: Vec<(VarId, ValueId)>,
}

/// The SSA form of one scope.
#[derive(Clone, Debug)]
pub struct Ssa {
    pub vars: Vec<Var>,
    pub values: Vec<ValueDef>,
    phi_operands: Vec<ValueId>,
    captured_bindings: HashMap<Var, Vec<ValueId>>,
    /// Every read event and the value it reads, in block and event order.
    pub reads: Vec<(EventRef, ValueId)>,
    /// Every write and delete event and the value it replaces, in block and
    /// event order.
    pub overwrites: Vec<(EventRef, ValueId)>,
    /// Implicit global reads at relative imports and eager class entry.
    pub(super) import_reads: Vec<(NodeId, [ValueId; 4])>,
    /// Each variable's value where the scope's code falls off its end;
    /// empty when the end is unreachable.
    pub exits: Vec<(VarId, ValueId)>,
    /// Every value in program order: blocks in reverse postorder, a block's
    /// phis before its events, each write, delete or clobber at its event.
    /// Only a loop's back edge reads a value later in this order, so a
    /// solve round in it sees each other operand already evaluated.
    pub order: Vec<ValueId>,
    /// Each variable a definition captures, at the entry of each loop head
    /// (a block a back edge enters): the value a later iteration starts
    /// from, joining the bindings made before the loop.
    pub loop_entries: Vec<(BlockId, VarId, ValueId)>,
    /// Sparse rows sorted by call node.
    initializer_calls: Vec<(NodeId, InitializerCall)>,
}

impl Ssa {
    pub fn var(&self, id: VarId) -> &Var {
        &self.vars[id.index()]
    }

    /// The value the write or delete at `at` replaces ([`Ssa::overwrites`]
    /// is in event order).
    pub fn displaced(&self, at: EventRef) -> Option<ValueId> {
        self.overwrites
            .binary_search_by_key(&at, |&(write, _)| write)
            .ok()
            .map(|index| self.overwrites[index].1)
    }

    pub(super) fn import_read(&self, node: NodeId) -> Option<[ValueId; 4]> {
        let i = self
            .import_reads
            .binary_search_by_key(&node, |row| row.0)
            .ok()?;
        Some(self.import_reads[i].1)
    }

    pub fn value(&self, id: ValueId) -> &ValueDef {
        &self.values[id.index()]
    }

    /// Local definitions that may survive to a read. Follow the unchanged
    /// arm of each effect. Callers requiring certainty must independently
    /// exclude callback writes. Keep unbound paths for namespace fallback.
    pub(super) fn reaching_definitions(&self, read: ValueId) -> impl Iterator<Item = ValueId> + '_ {
        self.reaching_through(read, |_| true)
    }

    /// A known transfer across an effect may consume the incoming definition.
    pub(super) fn reaching_through<'a>(
        &'a self,
        read: ValueId,
        mut through: impl FnMut(EventRef) -> bool + 'a,
    ) -> impl Iterator<Item = ValueId> + 'a {
        let mut pending = vec![read];
        let mut seen = HashSet::new();
        std::iter::from_fn(move || {
            while let Some(value) = pending.pop() {
                if !seen.insert(value) {
                    continue;
                }
                match *self.value(value) {
                    ValueDef::Phi { operands, .. } => {
                        pending.extend_from_slice(self.phi_operands(operands))
                    }
                    ValueDef::Clobber { effect, prev, .. } => {
                        if through(effect) {
                            pending.push(prev);
                        }
                    }
                    ValueDef::Unreachable => {}
                    ValueDef::Entry(_) | ValueDef::Write(_) | ValueDef::Delete(_) => {
                        return Some(value);
                    }
                }
            }
            None
        })
    }

    /// A phi's input values in predecessor-edge order.
    pub fn phi_operands(&self, operands: PhiOperands) -> &[ValueId] {
        &self.phi_operands[operands.range()]
    }

    /// The writes and deletes of a captured variable, in graph event order.
    pub(super) fn captured_bindings(&self, var: Var) -> &[ValueId] {
        self.captured_bindings.get(&var).map_or(&[], Vec::as_slice)
    }

    pub fn initializer_call(&self, call: NodeId) -> Option<&InitializerCall> {
        self.initializer_calls
            .binary_search_by_key(&call, |&(site, _)| site)
            .ok()
            .map(|index| &self.initializer_calls[index].1)
    }
}

struct CallEvents {
    function: NodeId,
    read: Option<(EventRef, ValueId)>,
}

struct Builder<'c> {
    cfg: &'c Cfg,
    rank: &'c [usize],
    /// The edges into each block from the blocks that the entry reaches.
    preds: Vec<Vec<(BlockId, bool)>>,
    vars: Vec<Var>,
    var_ids: HashMap<Var, VarId>,
    values: Vec<ValueDef>,
    phi_operands: Vec<ValueId>,
    /// Per block: events as (var, kind) for definitions and effects.
    defs: Vec<Vec<Option<(VarId, ValueId)>>>,
    effects: Vec<Vec<u32>>,
    entry_memo: HashMap<(BlockId, VarId), ValueId>,
    exit_memo: HashMap<(BlockId, VarId), ValueId>,
    /// The first effect successor of each previous value. A clobber ID
    /// cannot be zero because it is allocated after its predecessor.
    first_clobbers: Vec<Option<NonZeroU32>>,
    other_clobbers: HashMap<(EventRef, ValueId, VarId), ValueId>,
    entries: HashMap<VarId, ValueId>,
    unreachable: Option<ValueId>,
    replaced: Vec<Option<ValueId>>,
}

/// Build the SSA form of a scope's graph.
///
/// Requires: `cfg` is complete (every block terminated). Ensures: each read
/// event maps to the value that reaches it; a phi has one operand per
/// edge from a block that the entry reaches; no trivial phi remains.
pub fn build(tree: &Tree, cfg: &Cfg) -> Ssa {
    build_scope(cfg, (cfg.scope == ScopeId::MODULE).then_some(tree))
}

/// Body SSA depends only on its graph. The module initializer additionally
/// uses the tree to recognize its syntactic call sites.
pub(super) fn build_body(cfg: &Cfg) -> Ssa {
    assert_ne!(cfg.scope, ScopeId::MODULE);
    build_scope(cfg, None)
}

fn build_scope(cfg: &Cfg, initializer: Option<&Tree>) -> Ssa {
    let rank = block_ranks(cfg);
    let mut preds = cfg.predecessors();
    for edges in &mut preds {
        edges.retain(|&(from, _)| rank[from.index()] != usize::MAX);
    }
    let mut builder = Builder {
        cfg,
        rank: &rank,
        preds,
        vars: Vec::new(),
        var_ids: HashMap::new(),
        values: Vec::new(),
        phi_operands: Vec::new(),
        defs: Vec::new(),
        effects: Vec::new(),
        entry_memo: HashMap::new(),
        exit_memo: HashMap::new(),
        first_clobbers: Vec::new(),
        other_clobbers: HashMap::new(),
        entries: HashMap::new(),
        unreachable: None,
        replaced: Vec::new(),
    };
    builder.index_definitions();
    let mut reads = Vec::new();
    let mut overwrites = Vec::new();
    let mut import_reads = Vec::with_capacity(cfg.import_sites.len());
    for &(node, block, position) in &cfg.import_sites {
        let reads = super::cfg::ImportSlot::ALL.map(|slot| {
            let var = builder.var_id(&slot.var());
            builder.read_before(block, position, var)
        });
        import_reads.push((node, reads));
    }
    for (index, block) in cfg.blocks.iter().enumerate() {
        let block_id = BlockId(index as u32);
        for (position, event) in block.events.iter().enumerate() {
            let (var, list) = match event {
                Event::Read { var, .. } => (var, &mut reads),
                Event::Write { var, .. } | Event::Delete { var, .. } => (var, &mut overwrites),
                _ => continue,
            };
            let var = builder.var_id(var);
            let value = builder.read_before(block_id, position, var);
            let at = EventRef {
                block: block_id,
                index: position as u32,
            };
            list.push((at, value));
        }
    }
    let definition_captures = builder.definition_captures(&reads);
    let mut captured: Vec<_> = definition_captures.values().flatten().copied().collect();
    captured.sort_unstable();
    captured.dedup();
    let mut captured_bindings = HashMap::<Var, Vec<ValueId>>::new();
    let mut loop_entries = Vec::new();
    if !captured.is_empty() {
        for &(var, value) in builder.defs.iter().flatten().flatten() {
            if captured.binary_search(&var).is_ok() {
                captured_bindings
                    .entry(builder.vars[var.index()])
                    .or_default()
                    .push(value);
            }
        }
        for index in 0..builder.preds.len() {
            let block = BlockId(index as u32);
            let head = builder.preds[index]
                .iter()
                .any(|&(pred, _)| rank[pred.index()] >= rank[index] && rank[index] != usize::MAX);
            if head {
                for &var in &captured {
                    let value = builder.read_at_entry(block, var);
                    loop_entries.push((block, var, value));
                }
            }
        }
    }
    let mut exits = Vec::new();
    if let Some(exit) = cfg.exit {
        for var in 0..builder.vars.len() {
            let var = VarId(var as u32);
            exits.push((var, builder.read_at_exit(exit, var)));
        }
    }
    builder.remove_trivial_phis();
    let value_count = builder.values.len();
    let mut initializer_calls = initializer.map_or_else(Vec::new, |tree| {
        builder.initializer_calls(tree, &reads, &definition_captures)
    });
    if builder.values.len() != value_count {
        builder.remove_trivial_phis();
    }
    for (_, call) in &mut initializer_calls {
        for (_, value) in &mut call.captures {
            *value = builder.find(*value);
        }
    }
    let resolve = |list: Vec<(EventRef, ValueId)>| -> Vec<(EventRef, ValueId)> {
        list.into_iter()
            .map(|(at, value)| (at, builder.find(value)))
            .collect()
    };
    let reads = resolve(reads);
    let overwrites = resolve(overwrites);
    import_reads.sort_unstable_by_key(|&(node, _)| node);
    for (_, values) in &mut import_reads {
        *values = values.map(|value| builder.find(value));
    }
    let exits = exits
        .into_iter()
        .map(|(var, value)| (var, builder.find(value)))
        .collect();
    let loop_entries = loop_entries
        .into_iter()
        .map(|(block, var, value)| (block, var, builder.find(value)))
        .collect();
    let mut values = std::mem::take(&mut builder.values);
    let mut phi_operands = std::mem::take(&mut builder.phi_operands);
    for operand in &mut phi_operands {
        *operand = builder.find(*operand);
    }
    for value in &mut values {
        if let ValueDef::Clobber { prev, .. } = value {
            *prev = builder.find(*prev);
        }
    }
    let order = program_order(cfg, &rank, &values);
    Ssa {
        vars: builder.vars,
        values,
        phi_operands,
        captured_bindings,
        reads,
        overwrites,
        import_reads,
        exits,
        order,
        loop_entries,
        initializer_calls,
    }
}

/// Lay values out directly in their block's reverse-postorder interval.
/// Each interval starts with the phis and then has one slot per event.
/// Unreachable blocks share the final interval, ordered by event position.
fn program_order(cfg: &Cfg, rank: &[usize], values: &[ValueDef]) -> Vec<ValueId> {
    if values.is_empty() {
        return Vec::new();
    }
    let unreachable = cfg.blocks.len();
    let mut starts = vec![0; unreachable + 1];
    for (block, &block_rank) in cfg.blocks.iter().zip(rank) {
        let group = block_rank.min(unreachable);
        starts[group] = starts[group].max(1 + block.events.len());
    }
    let slots = exclusive_offsets(&mut starts);
    let block_start = |block: BlockId| starts[rank[block.index()].min(unreachable)];
    let slot = |value: &ValueDef| match value {
        ValueDef::Entry(_) | ValueDef::Unreachable => 0,
        ValueDef::Phi { block, .. } => block_start(*block),
        ValueDef::Write(at) | ValueDef::Delete(at) | ValueDef::Clobber { effect: at, .. } => {
            block_start(at.block) + 1 + at.index as usize
        }
    };
    let mut next = vec![0; slots];
    for value in values {
        next[slot(value)] += 1;
    }
    exclusive_offsets(&mut next);
    let mut order = vec![ValueId(0); values.len()];
    for (index, value) in values.iter().enumerate() {
        let cursor = &mut next[slot(value)];
        order[*cursor] = ValueId(index as u32);
        *cursor += 1;
    }
    order
}

/// Replace each interval length with its start and return the total length.
fn exclusive_offsets(lengths: &mut [usize]) -> usize {
    let mut total = 0;
    for length in lengths {
        let start = total;
        total += *length;
        *length = start;
    }
    total
}

#[cfg(test)]
pub(super) fn assert_program_order(cfg: &Cfg, form: &Ssa) {
    let rank = block_ranks(cfg);
    let mut expected: Vec<_> = (0..form.values.len()).map(|i| ValueId(i as u32)).collect();
    expected.sort_unstable_by_key(|&id| {
        let (block, event) = match &form.values[id.index()] {
            ValueDef::Entry(_) | ValueDef::Unreachable => (0, 0),
            ValueDef::Phi { block, .. } => (rank[block.index()], 0),
            ValueDef::Write(at) | ValueDef::Delete(at) | ValueDef::Clobber { effect: at, .. } => {
                (rank[at.block.index()], 1 + at.index as usize)
            }
        };
        (block, event, id)
    });
    assert_eq!(form.order, expected);
}

/// Each block's reverse-postorder index over normal and exceptional edges;
/// `usize::MAX` for a block the entry does not reach.
fn block_ranks(cfg: &Cfg) -> Vec<usize> {
    let blocks = cfg.blocks.len();
    let mut postorder = Vec::with_capacity(blocks);
    let mut visited = vec![false; blocks];
    // Iterative DFS: (block, successors still to visit).
    let edges = |block: BlockId| {
        let mut targets = cfg.successors(block);
        if let Some(handler) = cfg.blocks[block.index()].exception {
            targets.push(handler);
        }
        targets
    };
    visited[cfg.entry.index()] = true;
    let mut stack = vec![(cfg.entry, edges(cfg.entry), 0usize)];
    while let Some((block, targets, next)) = stack.last_mut() {
        if let Some(&target) = targets.get(*next) {
            *next += 1;
            if !visited[target.index()] {
                visited[target.index()] = true;
                let successors = edges(target);
                stack.push((target, successors, 0));
            }
        } else {
            postorder.push(*block);
            stack.pop();
        }
    }
    let mut rank = vec![usize::MAX; blocks];
    for (index, block) in postorder.iter().rev().enumerate() {
        rank[block.index()] = index;
    }
    rank
}

impl Builder<'_> {
    fn event(&self, at: EventRef) -> &Event {
        &self.cfg.blocks[at.block.index()].events[at.index as usize]
    }

    /// Captures are the reads a scope's graph places at a definition node.
    fn definition_captures(&self, reads: &[(EventRef, ValueId)]) -> HashMap<NodeId, Vec<VarId>> {
        let mut captures: HashMap<_, Vec<_>> = self
            .cfg
            .blocks
            .iter()
            .flat_map(|block| &block.events)
            .filter_map(|event| match event {
                Event::Define { node } => Some((*node, Vec::new())),
                _ => None,
            })
            .collect();
        for &(at, _) in reads {
            if let Event::Read { var, node } = self.event(at)
                && let Some(vars) = captures.get_mut(node)
            {
                vars.push(self.var_ids[var]);
            }
        }
        for vars in captures.values_mut() {
            vars.sort_unstable();
            vars.dedup();
        }
        captures
    }

    /// Query the call-time SSA values only after the callee's reaching value
    /// has been simplified to an exact definition write.
    fn initializer_calls(
        &mut self,
        tree: &Tree,
        reads: &[(EventRef, ValueId)],
        definition_captures: &HashMap<NodeId, Vec<VarId>>,
    ) -> Vec<(NodeId, InitializerCall)> {
        let mut sites = BTreeMap::new();
        for event in self.cfg.blocks.iter().flat_map(|block| &block.events) {
            if let Event::Effect {
                node,
                kind: EffectKind::Operation,
            } = event
                && let Node::Call {
                    func,
                    args,
                    keywords,
                } = tree.node(*node)
                && args.is_empty()
                && keywords.is_empty()
                && matches!(tree.node(*func), Node::Name { ctx: Ctx::Load, .. })
            {
                sites
                    .entry(*node)
                    .and_modify(|site| *site = None)
                    .or_insert(Some(CallEvents {
                        function: *func,
                        read: None,
                    }));
            }
        }
        if sites.is_empty() {
            return Vec::new();
        }
        for &(at, value) in reads {
            if let Event::Read { node, .. } = self.event(at)
                && let Some(call) = tree.parent(*node)
                && let Some(site) = sites.get_mut(&call)
                && let Some(events) = site
                && events.function == *node
                && events.read.replace((at, value)).is_some()
            {
                *site = None;
            }
        }
        sites
            .into_iter()
            .filter_map(|(call, events)| {
                let (callee, value) = events?.read?;
                let (definition, truth_conversions) = self.initializer_definition(value)?;
                let vars = definition_captures.get(&definition)?;
                if vars
                    .iter()
                    .any(|var| self.vars[var.index()].storage != Storage::Global)
                {
                    return None;
                }
                let captures = vars
                    .iter()
                    .map(|&var| {
                        (
                            var,
                            self.read_before(callee.block, callee.index as usize, var),
                        )
                    })
                    .collect();
                Some((
                    call,
                    InitializerCall {
                        definition,
                        callee,
                        truth_conversions,
                        captures,
                    },
                ))
            })
            .collect()
    }

    /// A candidate may cross a conversion of a statically inert operand;
    /// leave those obligations for transfer. Every path must originate at
    /// the same write, and no other kind of clobber is transparent here.
    fn initializer_definition(&self, value: ValueId) -> Option<(NodeId, BTreeSet<EventRef>)> {
        match self.value_rep(value) {
            ValueDef::Write(at) => {
                return Some((self.definition_written_at(*at)?, BTreeSet::new()));
            }
            ValueDef::Phi { .. } | ValueDef::Clobber { .. } => {}
            _ => return None,
        }
        let mut conversions = BTreeSet::new();
        let mut write = None;
        let mut visited = HashSet::new();
        let mut work = vec![value];
        while let Some(value) = work.pop() {
            if !visited.insert(self.find(value)) {
                continue;
            }
            match self.value_rep(value) {
                ValueDef::Write(at) if write.is_none_or(|prior| prior == *at) => write = Some(*at),
                ValueDef::Phi { operands, .. } => {
                    work.extend(self.phi_operands[operands.range()].iter().copied())
                }
                ValueDef::Clobber { effect, prev, .. }
                    if matches!(
                        self.event(*effect),
                        Event::Effect {
                            kind: EffectKind::TruthConversion,
                            ..
                        }
                    ) =>
                {
                    conversions.insert(*effect);
                    work.push(*prev);
                }
                _ => return None,
            }
        }
        Some((self.definition_written_at(write?)?, conversions))
    }

    fn definition_written_at(&self, at: EventRef) -> Option<NodeId> {
        match self.event(at) {
            Event::Write {
                source: WriteSource::Definition(definition),
                ..
            } => Some(*definition),
            _ => None,
        }
    }

    fn value_rep(&self, value: ValueId) -> &ValueDef {
        &self.values[self.find(value).index()]
    }

    fn var_id(&mut self, var: &Var) -> VarId {
        if let Some(&id) = self.var_ids.get(var) {
            return id;
        }
        let id = VarId(u32::try_from(self.vars.len()).expect("fewer than 2**32 variables"));
        self.vars.push(*var);
        self.var_ids.insert(*var, id);
        id
    }

    fn new_value(&mut self, def: ValueDef) -> ValueId {
        let id = ValueId(u32::try_from(self.values.len()).expect("fewer than 2**32 values"));
        self.values.push(def);
        self.first_clobbers.push(None);
        self.replaced.push(None);
        id
    }

    /// Create the value of every write and delete, and note effect points.
    fn index_definitions(&mut self) {
        let cfg = self.cfg;
        for (index, block) in cfg.blocks.iter().enumerate() {
            let block_id = BlockId(index as u32);
            let mut defs = Vec::with_capacity(block.events.len());
            let mut effects = Vec::new();
            for (position, event) in block.events.iter().enumerate() {
                let at = EventRef {
                    block: block_id,
                    index: position as u32,
                };
                match event {
                    Event::Write { var, .. } => {
                        let var = self.var_id(var);
                        let value = self.new_value(ValueDef::Write(at));
                        defs.push(Some((var, value)));
                    }
                    Event::Delete { var, .. } => {
                        let var = self.var_id(var);
                        let value = self.new_value(ValueDef::Delete(at));
                        defs.push(Some((var, value)));
                    }
                    Event::Read { var, .. } => {
                        self.var_id(var);
                        defs.push(None);
                    }
                    Event::Effect { .. } => {
                        effects.push(position as u32);
                        defs.push(None);
                    }
                    Event::Define { .. } => defs.push(None),
                }
            }
            self.defs.push(defs);
            self.effects.push(effects);
        }
    }

    fn find(&self, mut value: ValueId) -> ValueId {
        while let Some(next) = self.replaced[value.index()] {
            value = next;
        }
        value
    }

    fn entry_value(&mut self, var: VarId) -> ValueId {
        if let Some(&value) = self.entries.get(&var) {
            return value;
        }
        let value = self.new_value(ValueDef::Entry(var));
        self.entries.insert(var, value);
        value
    }

    fn unreachable_value(&mut self) -> ValueId {
        if let Some(value) = self.unreachable {
            return value;
        }
        let value = self.new_value(ValueDef::Unreachable);
        self.unreachable = Some(value);
        value
    }

    fn clobber(&mut self, effect: EventRef, prev: ValueId, var: VarId) -> ValueId {
        let first = self.first_clobbers[prev.index()];
        if let Some(index) = first {
            let value = ValueId(index.get());
            if matches!(self.values[value.index()],
                ValueDef::Clobber { effect: prior, var: prior_var, .. }
                if effect == prior && var == prior_var)
            {
                return value;
            }
            if let Some(&value) = self.other_clobbers.get(&(effect, prev, var)) {
                return value;
            }
        }
        let value = self.new_value(ValueDef::Clobber {
            effect,
            prev,
            var,
            memory: self.vars[var.index()].is_memory(),
        });
        if first.is_some() {
            self.other_clobbers.insert((effect, prev, var), value);
        } else {
            self.first_clobbers[prev.index()] =
                Some(NonZeroU32::new(value.0).expect("the predecessor already has an ID"));
        }
        value
    }

    /// The value of `var` just before event `position` of `block`
    /// (`position == len` reads it at the block's exit).
    fn read_before(&mut self, block: BlockId, position: usize, var: VarId) -> ValueId {
        let last_def = self.defs[block.index()][..position]
            .iter()
            .enumerate()
            .rev()
            .find_map(|(at, def)| match def {
                Some((defined, value)) if *defined == var => Some((at, *value)),
                _ => None,
            });
        let (start, mut value) = match last_def {
            Some((at, value)) => (at + 1, value),
            None => (0, self.read_at_entry(block, var)),
        };
        // One clobber per effect point after the definition: what a point
        // runs is the solve's decision, so each keeps its own.
        let effects = &self.effects[block.index()];
        let first = effects.partition_point(|&at| (at as usize) < start);
        let end = first + effects[first..].partition_point(|&at| (at as usize) < position);
        for index in first..end {
            let effect = EventRef {
                block,
                index: self.effects[block.index()][index],
            };
            value = self.clobber(effect, value, var);
        }
        value
    }

    fn read_at_exit(&mut self, block: BlockId, var: VarId) -> ValueId {
        if let Some(&value) = self.exit_memo.get(&(block, var)) {
            return value;
        }
        let len = self.cfg.blocks[block.index()].events.len();
        let value = self.read_before(block, len, var);
        self.exit_memo.insert((block, var), value);
        value
    }

    fn read_on_edge(&mut self, pred: BlockId, exceptional: bool, var: VarId) -> ValueId {
        if exceptional
            && !matches!(
                self.cfg.blocks[pred.index()].events.as_slice(),
                [Event::Effect { .. }]
            )
        {
            self.read_at_entry(pred, var)
        } else {
            self.read_at_exit(pred, var)
        }
    }

    fn read_at_entry(&mut self, block: BlockId, var: VarId) -> ValueId {
        if let Some(&value) = self.entry_memo.get(&(block, var)) {
            return value;
        }
        if block == self.cfg.entry {
            let value = self.entry_value(var);
            self.entry_memo.insert((block, var), value);
            return value;
        }
        // A reachable single forward edge passes its value through directly.
        // Keep a placeholder at joins, back edges and in unreachable cycles.
        if let &[(pred, exceptional)] = self.preds[block.index()].as_slice()
            && self.rank[block.index()] != usize::MAX
            && self.rank[pred.index()] < self.rank[block.index()]
        {
            let value = self.read_on_edge(pred, exceptional, var);
            self.entry_memo.insert((block, var), value);
            return value;
        }
        let pred_count = self.preds[block.index()].len();
        let value = if pred_count == 0 {
            self.unreachable_value()
        } else {
            // Record the phi before following predecessors so back edges
            // can refer to it, including in a single-predecessor cycle.
            let start = self.phi_operands.len();
            let end = start.checked_add(pred_count).expect("phi operand count");
            let operands = PhiOperands {
                start: u32::try_from(start).expect("fewer than 2**32 phi operands"),
                end: u32::try_from(end).expect("fewer than 2**32 phi operands"),
            };
            self.phi_operands.resize(end, ValueId(0));
            let phi = self.new_value(ValueDef::Phi { block, operands });
            self.entry_memo.insert((block, var), phi);
            for offset in 0..pred_count {
                let (pred, exceptional) = self.preds[block.index()][offset];
                let value = self.read_on_edge(pred, exceptional, var);
                self.phi_operands[start + offset] = value;
            }
            phi
        };
        self.entry_memo.insert((block, var), value);
        value
    }

    /// Replace each phi whose operands are one value (besides itself) by that
    /// value, to a fixpoint.
    fn remove_trivial_phis(&mut self) {
        loop {
            let mut changed = false;
            for index in 0..self.values.len() {
                let id = ValueId(index as u32);
                if self.replaced[index].is_some() {
                    continue;
                }
                let ValueDef::Phi { operands, .. } = &self.values[index] else {
                    continue;
                };
                let mut same: Option<ValueId> = None;
                let mut trivial = true;
                for &operand in &self.phi_operands[operands.range()] {
                    let operand = self.find(operand);
                    if operand == id || Some(operand) == same {
                        continue;
                    }
                    if same.is_some() {
                        trivial = false;
                        break;
                    }
                    same = Some(operand);
                }
                if trivial {
                    let replacement = match same {
                        Some(value) => value,
                        None => self.unreachable_value(),
                    };
                    if replacement != id {
                        self.replaced[index] = Some(replacement);
                        changed = true;
                    }
                }
            }
            if !changed {
                break;
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::{ValueDef, build};
    use crate::closed_world::cfg::{self, Cfg, EffectKind, Event};
    use crate::closed_world::scope::{ScopeId, ScopeTree, Storage};
    use crate::symbol::LocalSymbols;
    use crate::tree::{Node, NodeId, Tree};
    use crate::{TargetMinor, canonical, lexical, lower, parse_module};

    fn module_graph(source: &str) -> (Tree, Cfg, LocalSymbols) {
        let target = TargetMinor::from_minor(12).expect("3.12");
        let parsed = parse_module(source, target).expect("the source parses");
        let mut tree = lower::lower_module(parsed.parsed.syntax(), source, parsed.target);
        canonical::canonicalize(&mut tree);
        let scopes = ScopeTree::build(
            &tree,
            tree.symbol_table().unwrap().clone(),
            lexical::module_annotation_execution(&tree, target),
        );
        let mut builder = cfg::ModuleGraphs::new(&tree, &scopes);
        let graph = builder.build(ScopeId::MODULE);
        let names = builder.into_names();
        (tree, graph, names)
    }

    fn call_at(tree: &Tree, line: u32) -> NodeId {
        tree.walk(Tree::ROOT)
            .into_iter()
            .find(|&node| tree.line(node) == line && matches!(tree.node(node), Node::Call { .. }))
            .expect("call on the requested line")
    }

    /// Each effect point after a definition keeps its own clobber, so the
    /// solve can find an active point behind an inert one: after
    /// `import marshal; import sys` a read of `__import__` sees both import
    /// points (the transfer proves `import sys` inert and `import marshal`
    /// active; one shared clobber keyed by the last point lost the first).
    #[test]
    fn every_effect_point_after_a_definition_keeps_its_clobber() {
        let source = "import marshal\nimport sys\n__import__('x')\n";
        let (tree, graph, mut names) = module_graph(source);
        let form = build(&tree, &graph);
        let wanted = names.intern("__import__".into());
        let (_, value) = form
            .reads
            .iter()
            .find(|(at, _)| {
                matches!(&graph.blocks[at.block.index()].events[at.index as usize],
                    Event::Read { var, .. } if var.name == wanted)
            })
            .copied()
            .expect("the read of __import__");
        let mut effects = Vec::new();
        let mut current = value;
        while let ValueDef::Clobber { effect, prev, .. } = form.value(current) {
            effects.push(*effect);
            current = *prev;
        }
        assert_eq!(
            effects.len(),
            2,
            "one clobber per import point: {effects:?}"
        );
        assert!(matches!(form.value(current), ValueDef::Entry(_)));
    }

    #[test]
    fn wide_effect_fanout_reuses_each_successor_without_merging_sites() {
        use crate::closed_world::cfg::{Block, BlockId, Terminator};

        let (tree, mut graph, mut names) = module_graph("");
        let entry = BlockId(0);
        let var = cfg::Var {
            name: names.intern("binding".into()),
            storage: Storage::Global,
            isolate: None,
        };
        graph.entry = entry;
        graph.exit = None;
        graph.blocks = vec![Block {
            events: Vec::new(),
            terminator: Terminator::Dispatch((1..=6).map(BlockId).collect()),
            exception: None,
        }];
        graph.blocks.extend((1..=6).map(|_| Block {
            events: vec![
                Event::Effect {
                    node: Tree::ROOT,
                    kind: EffectKind::Operation,
                },
                Event::Read {
                    var,
                    node: Tree::ROOT,
                },
                Event::Read {
                    var,
                    node: Tree::ROOT,
                },
            ],
            terminator: Terminator::Return,
            exception: None,
        }));

        let form = build(&tree, &graph);
        let mut prev = None;
        assert_eq!(form.reads.len(), 12);
        for pair in form.reads.as_chunks::<2>().0 {
            let (at, value) = pair[0];
            assert_eq!(pair[1].1, value);
            let ValueDef::Clobber {
                effect,
                prev: incoming,
                var: binding,
                memory: true,
            } = *form.value(value)
            else {
                panic!("expected a memory clobber for {at:?}");
            };
            assert_eq!(form.var(binding), &var);
            assert_eq!(effect.block, at.block);
            assert_eq!(effect.index, 0);
            assert_eq!(*prev.get_or_insert(incoming), incoming);
        }
        assert!(matches!(form.value(prev.unwrap()), ValueDef::Entry(_)));
    }

    #[test]
    fn memory_and_fast_clobbers_keep_their_modes_at_an_unreachable_value() {
        use crate::closed_world::cfg::{Block, Terminator};

        let (tree, mut graph, mut names) = module_graph("");
        let global = names.intern("global_binding".into());
        let local = names.intern("local_binding".into());
        graph.blocks.push(Block {
            events: std::iter::once(Event::Effect {
                node: Tree::ROOT,
                kind: EffectKind::Operation,
            })
            .chain(
                [(global, Storage::Global), (local, Storage::Fast)].map(|(name, storage)| {
                    Event::Read {
                        node: Tree::ROOT,
                        var: cfg::Var {
                            name,
                            storage,
                            isolate: None,
                        },
                    }
                }),
            )
            .collect(),
            terminator: Terminator::Return,
            exception: None,
        });
        let form = build(&tree, &graph);
        assert_eq!(form.reads.len(), 2);
        for (&(_, value), expected_memory) in form.reads.iter().zip([true, false]) {
            let ValueDef::Clobber { prev, memory, .. } = *form.value(value) else {
                panic!("expected a clobber for {value:?}");
            };
            assert!(matches!(form.value(prev), ValueDef::Unreachable));
            assert_eq!(memory, expected_memory);
        }
    }

    #[test]
    fn initializer_call_captures_only_its_definition_globals_at_the_call() {
        let (tree, graph, mut names) = module_graph(concat!(
            "if flag: activate()\n",
            "target = 'early'\n",
            "def activate(): return target + target\n",
            "def unrelated(): return other\n",
            "target = 'actual'\n",
            "activate()\n",
            "target = 'late'\n",
        ));
        let form = build(&tree, &graph);
        assert!(form.initializer_call(call_at(&tree, 1)).is_none());
        let site = call_at(&tree, 6);
        let row = form.initializer_call(site).expect("exact definition write");
        assert_eq!(tree.line(row.definition), 3);
        let Node::Call { func, .. } = tree.node(site) else {
            unreachable!()
        };
        assert!(matches!(
            graph.blocks[row.callee.block.index()].events[row.callee.index as usize],
            Event::Read { node, .. } if node == *func
        ));
        let &[(var, value)] = row.captures.as_slice() else {
            panic!("expected only the target capture, got {:?}", row.captures);
        };
        let target = names.intern("target".into());
        assert_eq!(form.var(var).storage, Storage::Global);
        assert_eq!(form.var(var).name, target);
        let ValueDef::Write(at) = form.value(value) else {
            panic!(
                "expected the call-time target write, got {:?}",
                form.value(value)
            );
        };
        assert!(matches!(
            graph.blocks[at.block.index()].events[at.index as usize],
            Event::Write { node, .. } if tree.line(node) == 5
        ));
    }

    #[test]
    fn initializer_call_accepts_trivial_callee_phi_and_keeps_capture_phi() {
        let (tree, graph, _) = module_graph(concat!(
            "def captured(): return target\n",
            "if flag:\n",
            "    target = 'first'\n",
            "else:\n",
            "    target = 'second'\n",
            "captured()\n",
            "def capture_free(): pass\n",
            "try:\n",
            "    capture_free()\n",
            "except:\n",
            "    pass\n",
        ));
        let form = build(&tree, &graph);
        let captured = form
            .initializer_call(call_at(&tree, 6))
            .expect("callee requires a conversion proof");
        assert_eq!(captured.truth_conversions.len(), 1);
        let &[(_, value)] = captured.captures.as_slice() else {
            panic!("expected one capture, got {:?}", captured.captures);
        };
        let ValueDef::Phi { operands, .. } = form.value(value) else {
            panic!("expected joined target writes, got {:?}", form.value(value));
        };
        let mut lines = form
            .phi_operands(*operands)
            .iter()
            .map(|&operand| match form.value(operand) {
                ValueDef::Write(at) => {
                    match graph.blocks[at.block.index()].events[at.index as usize] {
                        Event::Write { node, .. } => tree.line(node),
                        _ => unreachable!(),
                    }
                }
                _ => panic!(
                    "expected canonical write operand, got {:?}",
                    form.value(operand)
                ),
            })
            .collect::<Vec<_>>();
        lines.sort_unstable();
        assert_eq!(lines, [3, 5]);
        let capture_free = form
            .initializer_call(call_at(&tree, 9))
            .expect("capture-free row");
        assert!(capture_free.captures.is_empty());
    }

    #[test]
    fn initializer_call_requires_a_direct_definition_write() {
        let (tree, graph, _) = module_graph(concat!(
            "if flag:\n",
            "    def joined(): pass\n",
            "else:\n",
            "    def joined(): pass\n",
            "joined()\n",
            "def clobbered(): pass\n",
            "opaque()\n",
            "clobbered()\n",
        ));
        let form = build(&tree, &graph);
        assert!(form.initializer_call(call_at(&tree, 5)).is_none());
        assert!(form.initializer_call(call_at(&tree, 8)).is_none());
    }

    #[test]
    fn initializer_call_rejects_duplicate_callee_or_effect_events() {
        let (tree, graph, _) = module_graph("def activate(): pass\nactivate()\n");
        let form = build(&tree, &graph);
        let site = call_at(&tree, 2);
        let row = form.initializer_call(site).expect("single call event pair");
        let block = row.callee.block.index();
        let effect = graph.blocks[block]
            .events
            .iter()
            .position(|event| matches!(event, Event::Effect { node, kind: EffectKind::Operation } if *node == site))
            .expect("call effect");
        for duplicate in [row.callee.index as usize, effect] {
            let mut graph = graph.clone();
            let events = &mut graph.blocks[block].events;
            events.insert(duplicate, events[duplicate].clone());
            assert!(build(&tree, &graph).initializer_call(site).is_none());
        }
    }
}
