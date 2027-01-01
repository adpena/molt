pub mod blocks;
pub mod call_targets;
pub mod cfg;
pub mod cfg_liveness;
pub mod clone_support;
pub mod decline;
pub mod dominators;
pub mod final_program;
pub mod footprint;
pub mod function;
pub mod lowering_model;
pub mod names;
pub mod numeric_facts;
pub mod op_flags;
pub mod op_kinds_generated;
pub mod op_routing;
pub mod op_semantics;
pub mod ops;
pub mod printer;
pub mod serialize;
pub mod simple_def_use;
pub mod ssa;
pub mod target_info;
mod traversal;
pub mod types;
pub mod value_range;
pub mod values;
pub mod verify;

/// Returns true for SimpleIR ops that are purely structural control-flow
/// markers and should be skipped during SSA conversion and type hint
/// correlation.
pub(crate) fn is_structural(kind: crate::OpKind) -> bool {
    kind.is_structural()
}

// Re-export primary types for convenience.
pub use self::blocks::{BlockId, Terminator, TirBlock};
pub use self::function::{TirFunction, TirModule};
pub use self::numeric_facts::{IntRange, ScevExpr, TripCount};
pub use self::ops::{Dialect, OpCode, TirOp};
pub use self::target_info::{BuildProfile, ProfileData, TargetInfo, TargetKind};
pub use self::types::{FuncSignature, TirType};
pub use self::value_range::{LengthWitness, ValueRangeResult};
pub use self::values::{TirValue, ValueId};
