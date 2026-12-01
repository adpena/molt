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
//! - **Exceptional edges** carry the values at the start of their source
//!   block (`cfg.rs`), so a handler's phi reads each such predecessor at its
//!   entry, not at its exit.

use std::collections::HashMap;

use crate::closed_world::cfg::{BlockId, Cfg, Event, Var};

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

/// Where a value comes from.
#[derive(Clone, Debug, PartialEq, Eq)]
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
        operands: Vec<ValueId>,
    },
    /// A variable after an effect point; `memory`: a callback may also
    /// rebind it there ([`crate::closed_world::cfg::Var::is_memory`]).
    Clobber {
        effect: EventRef,
        prev: ValueId,
        memory: bool,
    },
    /// No path reaches the read (an unreachable block).
    Unreachable,
}

/// The SSA form of one scope.
#[derive(Clone, Debug)]
pub struct Ssa {
    pub vars: Vec<Var>,
    pub values: Vec<ValueDef>,
    /// Every read event and the value it reads, in block and event order.
    pub reads: Vec<(EventRef, ValueId)>,
    /// Every write and delete event and the value it replaces, in block and
    /// event order.
    pub overwrites: Vec<(EventRef, ValueId)>,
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

    pub fn value(&self, id: ValueId) -> &ValueDef {
        &self.values[id.index()]
    }
}

struct Builder<'c> {
    cfg: &'c Cfg,
    preds: Vec<Vec<(BlockId, bool)>>,
    vars: Vec<Var>,
    var_ids: HashMap<Var, VarId>,
    values: Vec<ValueDef>,
    /// Per block: events as (var, kind) for definitions and effects.
    defs: Vec<Vec<Option<(VarId, ValueId)>>>,
    effects: Vec<Vec<u32>>,
    entry_memo: HashMap<(BlockId, VarId), ValueId>,
    exit_memo: HashMap<(BlockId, VarId), ValueId>,
    clobbers: HashMap<(EventRef, ValueId), ValueId>,
    entries: HashMap<VarId, ValueId>,
    unreachable: Option<ValueId>,
    replaced: Vec<Option<ValueId>>,
}

/// Build the SSA form of a scope's graph.
///
/// Requires: `cfg` is complete (every block terminated). Ensures: each read
/// event maps to the value that reaches it; a phi has one operand per
/// predecessor edge; no trivial phi remains.
pub fn build(cfg: &Cfg) -> Ssa {
    let mut builder = Builder {
        cfg,
        preds: cfg.predecessors(),
        vars: Vec::new(),
        var_ids: HashMap::new(),
        values: Vec::new(),
        defs: Vec::new(),
        effects: Vec::new(),
        entry_memo: HashMap::new(),
        exit_memo: HashMap::new(),
        clobbers: HashMap::new(),
        entries: HashMap::new(),
        unreachable: None,
        replaced: Vec::new(),
    };
    builder.index_definitions();
    let mut reads = Vec::new();
    let mut overwrites = Vec::new();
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
    // The variables a definition captures: reads at a defined node.
    let defined: std::collections::HashSet<_> = cfg
        .blocks
        .iter()
        .flat_map(|block| &block.events)
        .filter_map(|event| match event {
            Event::Define { node } => Some(*node),
            _ => None,
        })
        .collect();
    let mut captured: Vec<VarId> = Vec::new();
    for event in cfg.blocks.iter().flat_map(|block| &block.events) {
        if let Event::Read { var, node } = event
            && defined.contains(node)
        {
            let id = builder.var_id(var);
            if !captured.contains(&id) {
                captured.push(id);
            }
        }
    }
    let mut loop_entries = Vec::new();
    if !captured.is_empty() {
        let rank = block_ranks(cfg);
        for (index, preds) in builder.preds.clone().iter().enumerate() {
            let block = BlockId(index as u32);
            let head = preds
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
    let resolve = |list: Vec<(EventRef, ValueId)>| -> Vec<(EventRef, ValueId)> {
        list.into_iter()
            .map(|(at, value)| (at, builder.find(value)))
            .collect()
    };
    let reads = resolve(reads);
    let overwrites = resolve(overwrites);
    let exits = exits
        .into_iter()
        .map(|(var, value)| (var, builder.find(value)))
        .collect();
    let loop_entries = loop_entries
        .into_iter()
        .map(|(block, var, value)| (block, var, builder.find(value)))
        .collect();
    let mut values = builder.values.clone();
    for value in values.iter_mut() {
        match value {
            ValueDef::Phi { operands, .. } => {
                for operand in operands.iter_mut() {
                    *operand = builder.find(*operand);
                }
            }
            ValueDef::Clobber { prev, .. } => *prev = builder.find(*prev),
            _ => {}
        }
    }
    let order = program_order(cfg, &values);
    Ssa {
        vars: builder.vars,
        values,
        reads,
        overwrites,
        exits,
        order,
        loop_entries,
    }
}

/// [`Ssa::order`]: sort by (block rank, event position), where a block's
/// rank is its reverse-postorder index over normal and exceptional edges
/// and a phi sits before the block's first event.
fn program_order(cfg: &Cfg, values: &[ValueDef]) -> Vec<ValueId> {
    let rank = block_ranks(cfg);
    let position = |at: &EventRef| (rank[at.block.index()], 1 + at.index as usize);
    let mut keyed: Vec<((usize, usize), ValueId)> = values
        .iter()
        .enumerate()
        .map(|(index, value)| {
            let key = match value {
                ValueDef::Entry(_) | ValueDef::Unreachable => (0, 0),
                ValueDef::Phi { block, .. } => (rank[block.index()], 0),
                ValueDef::Write(at) | ValueDef::Delete(at) => position(at),
                ValueDef::Clobber { effect, .. } => position(effect),
            };
            (key, ValueId(index as u32))
        })
        .collect();
    keyed.sort();
    keyed.into_iter().map(|(_, value)| value).collect()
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

    fn clobber(&mut self, effect: EventRef, prev: ValueId, memory: bool) -> ValueId {
        if let Some(&value) = self.clobbers.get(&(effect, prev)) {
            return value;
        }
        let value = self.new_value(ValueDef::Clobber {
            effect,
            prev,
            memory,
        });
        self.clobbers.insert((effect, prev), value);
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
        let memory = self.vars[var.index()].is_memory();
        let (start, mut value) = match last_def {
            Some((at, value)) => (at + 1, value),
            None => (0, self.read_at_entry(block, var)),
        };
        // One clobber per effect point after the definition: what a point
        // runs is the solve's decision, so each keeps its own.
        let effects: Vec<u32> = self.effects[block.index()]
            .iter()
            .copied()
            .filter(|&at| (at as usize) >= start && (at as usize) < position)
            .collect();
        for effect in effects {
            let effect = EventRef {
                block,
                index: effect,
            };
            value = self.clobber(effect, value, memory);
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

    fn read_at_entry(&mut self, block: BlockId, var: VarId) -> ValueId {
        if let Some(&value) = self.entry_memo.get(&(block, var)) {
            return value;
        }
        if block == self.cfg.entry {
            let value = self.entry_value(var);
            self.entry_memo.insert((block, var), value);
            return value;
        }
        let preds = self.preds[block.index()].clone();
        let value = match preds.as_slice() {
            [] => self.unreachable_value(),
            [(pred, exceptional)] => {
                // Memoize before recursing: a single-predecessor cycle (only
                // possible through unreachable code) must still terminate.
                let placeholder = self.new_value(ValueDef::Phi {
                    block,
                    operands: Vec::new(),
                });
                self.entry_memo.insert((block, var), placeholder);
                let operand = if *exceptional {
                    self.read_at_entry(*pred, var)
                } else {
                    self.read_at_exit(*pred, var)
                };
                self.values[placeholder.index()] = ValueDef::Phi {
                    block,
                    operands: vec![operand],
                };
                placeholder
            }
            _ => {
                let phi = self.new_value(ValueDef::Phi {
                    block,
                    operands: Vec::new(),
                });
                self.entry_memo.insert((block, var), phi);
                let mut operands = Vec::with_capacity(preds.len());
                for (pred, exceptional) in preds {
                    operands.push(if exceptional {
                        self.read_at_entry(pred, var)
                    } else {
                        self.read_at_exit(pred, var)
                    });
                }
                self.values[phi.index()] = ValueDef::Phi { block, operands };
                phi
            }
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
                for &operand in operands {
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
    use crate::closed_world::cfg::{self, Event, Names};
    use crate::closed_world::scope::{ScopeId, ScopeTree};
    use crate::{TargetMinor, canonical, lexical, lower, parse_module};

    /// Each effect point after a definition keeps its own clobber, so the
    /// solve can find an active point behind an inert one: after
    /// `import marshal; import sys` a read of `__import__` sees both import
    /// points (the transfer proves `import sys` inert and `import marshal`
    /// active; one shared clobber keyed by the last point lost the first).
    #[test]
    fn every_effect_point_after_a_definition_keeps_its_clobber() {
        let source = "import marshal\nimport sys\n__import__('x')\n";
        let target = TargetMinor::from_minor(12).expect("3.12");
        let parsed = parse_module(source, target).expect("the source parses");
        let mut tree = lower::lower_module(parsed.parsed.syntax(), source);
        canonical::canonicalize(&mut tree);
        let scopes = ScopeTree::build(&tree, lexical::module_annotation_execution(&tree, target));
        let mut names = Names::default();
        let graph = cfg::build(&tree, &scopes, ScopeId::MODULE, &mut names);
        let form = build(&graph);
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
}
