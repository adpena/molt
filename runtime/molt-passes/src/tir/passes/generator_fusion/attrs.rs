use super::super::super::ops::TirOp;

/// The poll function an `AllocTask` names, by its typed callee.
pub(in crate::tir::passes::generator_fusion) fn poll_callee(
    op: &TirOp,
) -> Option<molt_ir::FunctionId> {
    op.callee
}

/// Read an op's typed `origin` field (the SimpleIR op-name annotation
/// preserved on `Copy`-lowered ops such as `iter`).
pub(in crate::tir::passes::generator_fusion) fn attr_original_kind(
    op: &TirOp,
) -> Option<molt_ir::OpKind> {
    op.origin
}
