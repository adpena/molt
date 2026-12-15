//! Partial semantics of exact, immutable values. No analysis state, lookup by
//! spelling or host objects. An absent answer grants no rewrite or execution
//! evidence. SCCP owns reachability, joins and the decision to materialize.

mod builtins;
#[cfg(test)]
#[path = "abi/concrete.rs"]
mod concrete;
#[cfg(test)]
#[path = "abi/immutable.rs"]
mod immutable;
mod ops;
#[cfg(any(test, feature = "reference"))]
pub(super) mod reference;
#[cfg(test)]
mod tests;
#[cfg(test)]
#[path = "abi/word.rs"]
mod word;

use std::sync::Arc;

use super::op_kinds_generated::SccpConstantSeedRule;
use super::ops::TirOp;

pub(super) use self::builtins::evaluate_builtin_call;
pub(super) use self::ops::{evaluate_op, truth};

/// Immutable value constants carried through the flow-insensitive lattice.
///
/// Mutability is excluded by construction, including transitively through
/// tuples. A list/dict snapshot would become stale after mutation through any
/// alias or callback, even when its SSA identity is unchanged. Mutable object
/// producers and their dependent observations therefore remain overdefined.
///
/// Equality denotes exact lattice value identity, not Python `==` or `is`.
/// Float bits preserve signed zero and NaN sign/payload; tuples compare their
/// recursively immutable values without depending on allocation identity.
#[derive(Debug, Clone)]
pub enum ConstVal {
    Int(i64),
    Float(f64),
    Bool(bool),
    Str(String),
    None,
    /// Recursively immutable tuple (all elements are ConstVal).
    /// Capped at MAX_COMPOUND_ELEMENTS to avoid embedding huge data at compile time.
    /// Shared storage preserves the value DAG instead of expanding nested clones.
    Tuple(Arc<[ConstVal]>),
    /// Compile-time range(start, stop, step). Not materialized as a list,
    /// but supports len() and iteration count propagation.
    Range {
        start: i64,
        stop: i64,
        step: i64,
    },
}

impl PartialEq for ConstVal {
    fn eq(&self, other: &Self) -> bool {
        match (self, other) {
            (Self::Int(left), Self::Int(right)) => left == right,
            (Self::Float(left), Self::Float(right)) => left.to_bits() == right.to_bits(),
            (Self::Bool(left), Self::Bool(right)) => left == right,
            (Self::Str(left), Self::Str(right)) => left == right,
            (Self::None, Self::None) => true,
            (Self::Tuple(left), Self::Tuple(right)) => {
                Arc::ptr_eq(left, right) || left.as_ref() == right.as_ref()
            }
            (
                Self::Range {
                    start: ls,
                    stop: le,
                    step: ld,
                },
                Self::Range {
                    start: rs,
                    stop: re,
                    step: rd,
                },
            ) => (ls, le, ld) == (rs, re, rd),
            _ => false,
        }
    }
}

// Bit-exact floats make equality reflexive even for NaNs.
impl Eq for ConstVal {}

/// Maximum number of elements for compile-time compound value folding.
/// Counts recursive tuple nodes and UTF-8 bytes, not only immediate children.
/// Admission happens before allocation, bounding compiler work and output size.
const MAX_COMPOUND_ELEMENTS: usize = 1000;

impl ConstVal {
    fn materialization_cost(&self) -> Option<usize> {
        let cost = match self {
            Self::Str(value) => value.len().max(1),
            Self::Tuple(elements) => elements.iter().try_fold(1usize, |cost, value| {
                let cost = cost.checked_add(value.materialization_cost()?)?;
                (cost <= MAX_COMPOUND_ELEMENTS).then_some(cost)
            })?,
            _ => 1,
        };
        (cost <= MAX_COMPOUND_ELEMENTS).then_some(cost)
    }
}

/// SCCP computes one immutable result, never a broadcast into result siblings.
/// The generated operation contract owns structural validity for every caller.
pub(super) fn admits_constant_result(op: &TirOp) -> bool {
    op.has_valid_shape() && op.results.len() == 1
}

pub fn literal(op: &TirOp, rule: SccpConstantSeedRule) -> Option<ConstVal> {
    match rule {
        SccpConstantSeedRule::None => None,
        SccpConstantSeedRule::IntPayload => op.payload.int_value().map(ConstVal::Int),
        SccpConstantSeedRule::FloatPayload => op.payload.float_value().map(ConstVal::Float),
        SccpConstantSeedRule::BoolPayload => op.payload.bool_value().map(ConstVal::Bool),
        SccpConstantSeedRule::StrAttr => {
            use molt_ir::literal_payload::LiteralPayload;
            match LiteralPayload::from_tir(op).ok()? {
                LiteralPayload::Text(value) if value.len() <= MAX_COMPOUND_ELEMENTS => {
                    Some(ConstVal::Str(value.to_owned()))
                }
                // Never treat a surrogatepass byte carrier as a lossy Rust string.
                LiteralPayload::Text(_) | LiteralPayload::Bytes(_) => None,
            }
        }
        SccpConstantSeedRule::NoneSingleton => Some(ConstVal::None),
    }
}
