//! Compiled method sites (call_anatomy.md 4.5 "Methods", invariant J3).
//!
//! Every method load gets its site index, and the call that consumes the
//! load's whole pair gets the same index:
//!
//! ```text
//!   %f, %s = LoadMethod %obj              {name m}          -> {method_site k}
//!   %r     = CallLoadedMethod %f, %s, %a                    -> {method_site k}
//! ```
//!
//! The index names the site's record in the program's data; a backend lowers
//! both ops through the shared `molt_codegen_abi::method_site` generators
//! against that record. A call whose pair comes from elsewhere (a
//! zero-argument `super()` load) keeps the runtime call.
//!
//! An operator that calls a special method on its receiver's type (`Index`
//! calls `__getitem__`, design 78 section 5.13) is one op that loads and
//! calls, so it gets its own index. The walker decides whether its receiver
//! needs the record; an unused index emits nothing.

use molt_ir::deterministic_hash::HashMap;
use molt_ir::tir::op_routing::MethodSiteId;

use super::PassStats;
use crate::tir::function::TirFunction;
use crate::tir::ops::OpCode;
use crate::tir::values::ValueId;
use molt_ir::tir::op_kinds_generated::{
    MethodLookupRule, OperatorSiteMethod, opcode_method_lookup_rule_table,
    opcode_operator_site_method_table,
};

/// The loads a method site serves: ordinary lookup, and the type-only
/// lookup of a special method (the site's record carries which).
fn is_site_load(opcode: OpCode) -> bool {
    matches!(
        opcode_method_lookup_rule_table(opcode),
        MethodLookupRule::Own | MethodLookupRule::Special
    )
}

/// An operator whose special-method call a site record serves.
fn is_operator_site(opcode: OpCode) -> bool {
    opcode_operator_site_method_table(opcode) != OperatorSiteMethod::None
}

/// Number `func`'s method sites. Requires: the module phase is done and
/// drops are not inserted. Idempotent: an already numbered function keeps
/// its numbers.
pub fn run(func: &mut TirFunction) -> PassStats {
    let mut stats = PassStats::default();
    // `blocks` is a HashMap: visit in id order so the numbers, and the
    // emitted code, are the same in every process.
    let mut block_ids: Vec<_> = func.block_ids().collect();
    block_ids.sort_unstable();
    let numbered = func.blocks().flat_map(|block| &block.ops).any(|op| {
        (is_site_load(op.opcode) || is_operator_site(op.opcode)) && op.method_site().is_some()
    });
    if numbered {
        return stats;
    }
    let mut pairs: HashMap<(ValueId, ValueId), MethodSiteId> = HashMap::default();
    let mut next = 0u32;
    for &block in &block_ids {
        for op in &mut func.block_mut(block).ops {
            if is_site_load(op.opcode) && op.results.len() == 2 {
                let site = MethodSiteId::from_index(next);
                op.set_method_site(Some(site));
                pairs.insert((op.results[0], op.results[1]), site);
                next += 1;
                stats.values_changed += 1;
            } else if is_operator_site(op.opcode) {
                op.set_method_site(Some(MethodSiteId::from_index(next)));
                next += 1;
                stats.values_changed += 1;
            }
        }
    }
    for &block in &block_ids {
        for op in &mut func.block_mut(block).ops {
            // A keyword call (HF-670) binds in the runtime's vector entry,
            // which no site record serves; its load keeps its site.
            if op.opcode == OpCode::CallLoadedMethod
                && op.operands.len() >= 2
                && op.keyword_names().is_none()
                && let Some(&site) = pairs.get(&(op.operands[0], op.operands[1]))
            {
                op.set_method_site(Some(site));
                stats.values_changed += 1;
            }
        }
    }
    stats
}

#[cfg(test)]
#[path = "method_sites_tests.rs"]
mod tests;
