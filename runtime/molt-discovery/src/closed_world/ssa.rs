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
//! - **Memory variables** (module globals and cells) can change at any
//!   effect point, through a callback the solve knows about. A read after an
//!   effect point sees a [`ValueDef::Clobber`] of the definition before it.
//!   The solve gives a clobber the value `prev ⊔ writers(var)` when the point
//!   runs code and a callback may write the variable, and `prev` otherwise.
//!   Whether a point runs code is decided per point, so each effect point
//!   after a definition gets its own clobber.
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
    /// A memory variable after an effect point.
    Clobber { effect: EventRef, prev: ValueId },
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
}

impl Ssa {
    pub fn var(&self, id: VarId) -> &Var {
        &self.vars[id.index()]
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
    for (index, block) in cfg.blocks.iter().enumerate() {
        let block_id = BlockId(index as u32);
        for (position, event) in block.events.iter().enumerate() {
            if let Event::Read { var, .. } = event {
                let var = builder.var_id(var);
                let value = builder.read_before(block_id, position, var);
                let at = EventRef {
                    block: block_id,
                    index: position as u32,
                };
                reads.push((at, value));
            }
        }
    }
    builder.remove_trivial_phis();
    let reads = reads
        .into_iter()
        .map(|(at, value)| (at, builder.find(value)))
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
    Ssa {
        vars: builder.vars,
        values,
        reads,
    }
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

    fn clobber(&mut self, effect: EventRef, prev: ValueId) -> ValueId {
        if let Some(&value) = self.clobbers.get(&(effect, prev)) {
            return value;
        }
        let value = self.new_value(ValueDef::Clobber { effect, prev });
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
        if memory {
            // One clobber per effect point after the definition: whether a
            // point runs code is the solve's decision, so each keeps its own.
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
                value = self.clobber(effect, value);
            }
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
        let (future, eager) = lexical::module_annotation_execution(&tree, target);
        let scopes = ScopeTree::build(&tree, eager, future);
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
        while let ValueDef::Clobber { effect, prev } = form.value(current) {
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
