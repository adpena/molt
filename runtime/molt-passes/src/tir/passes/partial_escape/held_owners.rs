//! Owners for the borrowed values that virtual objects hold.
//!
//! A heap object takes a reference to each value stored into it. The pass
//! removes the object, and that reference with it. A value with a reference
//! of its own keeps that until its last use, wherever the pass moves it. A
//! borrowed value ends with its owner, which knows nothing of the moved read:
//! a slot write, the frame's exit or a frame proxy ends a home view. So the
//! pass takes an owner where the object took its reference
//! (`Replacements::record_held`), and no later event matters.

use crate::tir::function::TirFunction;
use crate::tir::ops::{OpCode, TirOp};
use crate::tir::passes::alias_analysis::{AliasUnionFind, build_alias_union_find};
use crate::tir::passes::ownership_lattice_min::{OwnershipRootFacts, Replacements};
use crate::tir::values::ValueId;
use molt_ir::deterministic_hash::HashSet;

use super::{EscapeRefusal, Kind, Plan, Use};

pub(super) struct HeldOwners {
    /// Facts of the body before the pass changes it. The values the pass
    /// makes own their references.
    aliases: AliasUnionFind,
    roots: OwnershipRootFacts,
    replacements: Replacements,
    /// The copies this pass placed.
    held: HashSet<ValueId>,
}

impl HeldOwners {
    pub(super) fn new(func: &TirFunction) -> Self {
        let aliases = build_alias_union_find(func);
        Self {
            roots: OwnershipRootFacts::compute(func, &aliases),
            aliases,
            replacements: Replacements::new(func),
            held: HashSet::default(),
        }
    }

    /// Give each borrowed value that `plan`'s object holds a copy of its own,
    /// at the operation that stored it. Whether it placed any: the operations
    /// moved then, so the plan is stale.
    pub(super) fn take(
        &mut self,
        func: &mut TirFunction,
        plan: &Plan,
    ) -> Result<bool, EscapeRefusal> {
        // A materialization reads the class where the class's definition, not
        // the allocation, dominates it: no place to take an owner.
        if let Kind::Instance { class, .. } = &plan.kind
            && self.may_end(*class)
        {
            return Err(EscapeRefusal::ClassBorrowEnds);
        }
        let mut placed = false;
        for (&(block, index), use_) in plan.uses.iter().rev() {
            let fields = match (use_, &plan.kind) {
                (Use::Store, _) => 1..2,
                (Use::Allocation, Kind::Constructor { template }) => 0..template.operands.len(),
                _ => continue,
            };
            let mut copies: Vec<TirOp> = Vec::new();
            for field in fields {
                let store = &func.block(block).ops[index];
                let (value, span) = (store.operands[field], store.source_span);
                if !self.may_end(value) {
                    continue;
                }
                let known = copies.iter().find(|copy| copy.operands[0] == value);
                let held = known.map(|copy| copy.results[0]).unwrap_or_else(|| {
                    let held = func.fresh_value();
                    if let Some(ty) = func.value_types.get(&value).cloned() {
                        func.value_types.insert(held, ty);
                    }
                    let copy = TirOp::new(OpCode::Copy, vec![value], vec![held]);
                    copies.push(copy.with_span(span));
                    self.held.insert(held);
                    self.replacements.record_held(held);
                    held
                });
                let block = func.get_block_mut(block).expect("a planned block");
                block.ops[index].operands[field] = held;
            }
            placed |= !copies.is_empty();
            let block = func.get_block_mut(block).expect("a planned block");
            block.ops.splice(index..index, copies);
        }
        Ok(placed)
    }

    fn may_end(&self, value: ValueId) -> bool {
        !self.held.contains(&value) && self.roots.borrow_may_end(self.aliases.root(value))
    }

    /// Make each copy that is read, and names a heap reference, an owner.
    pub(super) fn finish(self, func: &mut TirFunction) {
        self.replacements.finish(func, None);
    }
}
