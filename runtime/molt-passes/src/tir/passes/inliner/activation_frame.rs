//! The frame bookkeeping every observable splice of a synchronous activation
//! shares (docs/design/foundation/spliced_frames.md 4.6 and 5.3): the
//! recursion charge and the activation's identity word on entry, the call
//! site's location, and the retirement of an observed activation at each exit.
//! A splice that keeps a frame-entering callee observable takes these
//! operations from here, so every such splice charges and retires alike.

use crate::tir::blocks::{BlockId, Terminator, TirBlock};
use crate::tir::function::TirFunction;
use crate::tir::ops::{AttrValue, OpCode, TirOp};
use crate::tir::passes::spliced_frame::{self, Level};
use crate::tir::types::TirType;
use crate::tir::values::ValueId;

/// Insert a fresh block of `ops` ending in `terminator`.
pub(super) fn insert(func: &mut TirFunction, ops: Vec<TirOp>, terminator: Terminator) -> BlockId {
    let id = func.fresh_block();
    func.blocks.insert(
        id,
        TirBlock {
            id,
            args: vec![],
            ops,
            terminator,
        },
    );
    id
}

/// An argument-free branch to `target`.
pub(super) fn jump(target: BlockId) -> Terminator {
    Terminator::Branch {
        target,
        args: vec![],
    }
}

/// A fresh value of type `ty`.
pub(super) fn word(func: &mut TirFunction, ty: TirType) -> ValueId {
    let id = func.fresh_value();
    func.value_types.insert(id, ty);
    id
}

/// Enter one spliced activation: charge the recursion limit as a call would,
/// and return the activation's zeroed identity word.
pub(super) fn enter(func: &mut TirFunction, ops: &mut Vec<TirOp>) -> ValueId {
    let id = word(func, TirType::I64);
    ops.push(TirOp::new(OpCode::RecursionCount, vec![], vec![]));
    ops.push(TirOp::new(OpCode::SplicedFrameSlot, vec![], vec![id]));
    id
}

/// Release the recursion charge of one spliced activation.
pub(super) fn leave() -> TirOp {
    TirOp::new(OpCode::RecursionRelease, vec![], vec![])
}

/// Publish the call site's location in the record-owning caller, so an Origin
/// check inside the spliced body captures the caller at its call site
/// (spliced_frames.md 4.2), and return a Boolean `true` for the presence of
/// each home the frame states bind.
pub(super) fn present(
    func: &mut TirFunction,
    caller_location: Option<i64>,
    ops: &mut Vec<TirOp>,
) -> ValueId {
    if let Some(location) = caller_location {
        let mut op = TirOp::new(OpCode::FrameSetLocation, vec![], vec![]);
        op.attrs.insert("value".into(), AttrValue::Int(location));
        ops.push(op);
    }
    let id = word(func, TirType::Bool);
    let mut op = TirOp::new(OpCode::ConstBool, vec![], vec![id]);
    op.attrs.insert("value".into(), AttrValue::Bool(true));
    ops.push(op);
    id
}

/// Release a value the splice holds for the activation.
pub(super) fn release(held: ValueId) -> TirOp {
    TirOp::new(OpCode::DelBoundary, vec![held], vec![])
}

/// A block that retires the activation `identity` and continues at `next`:
/// an observed activation first takes its final frame state `exit` under its
/// virtual `callers`, then the splice releases its `callable` and the
/// recursion charge.
pub(super) fn retire(
    func: &mut TirFunction,
    identity: ValueId,
    exit: Option<&Level>,
    callers: &[Level],
    callable: ValueId,
    next: BlockId,
) -> BlockId {
    let released = insert(func, vec![release(callable), leave()], jump(next));
    let retire = insert(func, vec![], jump(released));
    spliced_frame::retire_if_observed_under(func, retire, identity, exit, callers);
    retire
}
