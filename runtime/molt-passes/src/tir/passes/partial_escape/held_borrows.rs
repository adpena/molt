//! The borrowed values a virtual object holds.
//!
//! A heap object takes a reference to each value stored into it. A virtual
//! object takes none, so a later read of a field needs the value's own owner.
//! A value with a reference of its own keeps it until its last use, wherever
//! that is. A borrowed value ends with its owner, which knows nothing of the
//! read the pass deferred.

use crate::tir::function::TirFunction;
use crate::tir::op_kinds_generated::opcode_owned_literal_payload_kind_table;
use crate::tir::ops::OpCode;
use crate::tir::passes::alias_analysis::build_alias_union_find;
use crate::tir::passes::ownership_lattice_min::{
    OwnershipRootFacts, binding_view_roots, expired_binding_view_read,
};
use crate::tir::values::ValueId;
use molt_ir::deterministic_hash::HashSet;

/// How long the values a virtual object holds stay valid.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum HeldBorrow {
    /// Each until its last use, wherever that is.
    Lasts,
    /// One is a view of a frame home: until the next write to the slot.
    HomeView,
    /// One ends where its producer says, which no fact states.
    MayEnd,
}

pub(super) fn held_borrow(func: &TirFunction, held: &HashSet<ValueId>) -> HeldBorrow {
    let aliases = build_alias_union_find(func);
    let held: HashSet<ValueId> = held.iter().map(|&value| aliases.root(value)).collect();
    let views = binding_view_roots(func, &aliases);
    // A block argument that is no view owns what its edges pass, and a
    // parameter lasts for the whole body.
    let ends = func.blocks().flat_map(|block| &block.ops).any(|op| {
        op.results.iter().any(|result| {
            held.contains(result)
                    && !views.contains(result)
                    && !OwnershipRootFacts::result_holds_own_reference(op, *result, &aliases)
                    // Bound before the read and never written again.
                    && op.opcode != OpCode::StaticCellLoad
                    && opcode_owned_literal_payload_kind_table(op.opcode).is_none()
        })
    });
    if ends {
        HeldBorrow::MayEnd
    } else if held.iter().any(|value| views.contains(value)) {
        HeldBorrow::HomeView
    } else {
        HeldBorrow::Lasts
    }
}

/// Whether `func` reads a view of a frame home after a write to its slot.
pub(super) fn reads_expired_view(func: &TirFunction) -> bool {
    expired_binding_view_read(func, &build_alias_union_find(func)).is_some()
}
