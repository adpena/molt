//! Bind TIR sites to physical ABI tags where both vocabularies meet.
//! Shared by the machine walker and the runtime document host. The pass
//! library itself has no dependency on machine layouts.

use molt_codegen_abi::method_site::{MethodSiteLookup, OperatorMethod, SpecialMethod};
use molt_ir::OpKind;
use molt_ir::tir::function::TirFunction;
use molt_ir::tir::op_kinds_generated::{
    MethodLookupRule, OperatorSiteMethod, opcode_method_lookup_rule_table,
    opcode_operator_site_method_table,
};
use molt_ir::tir::ops::{OpPayload, TirOp};

/// The generated member ID of a proven exception field.
pub fn exception_field(
    op: &TirOp,
) -> Option<molt_codegen_abi::exception_layout::ExceptionTypedField> {
    let OpPayload::ExceptionFieldIndex(tag) = op.payload else {
        return None;
    };
    molt_codegen_abi::exception_layout::ExceptionTypedField::from_u8(u8::try_from(tag).ok()?)
}

/// Bind a site's lookup policy to its interned name. The operation
/// carries this meaning before the numbering pass allocates storage.
pub fn binding<'a>(func: &'a TirFunction, op: &TirOp) -> Option<(&'a str, MethodSiteLookup)> {
    // An operator's site names its special method by opcode, not by operand.
    let operator = opcode_operator_site_method_table(op.opcode);
    let lookup = match operator {
        OperatorSiteMethod::GetItem => Some(OperatorMethod::GetItem),
        OperatorSiteMethod::None => None,
    };
    if let (Some(method), Some(name)) = (lookup, operator.special_name()) {
        return Some((name, MethodSiteLookup::Operator(method)));
    }
    let names = func.names();
    let name = op.name_id()?;
    let lookup = match opcode_method_lookup_rule_table(op.opcode) {
        MethodLookupRule::Own => MethodSiteLookup::Ordinary,
        MethodLookupRule::Special => MethodSiteLookup::Special(
            SpecialMethod::ALL
                .into_iter()
                .find(|method| names.find(method.name()) == Some(name))?,
        ),
        MethodLookupRule::None | MethodLookupRule::ZeroArgumentSuper => return None,
    };
    Some((names.resolve(name), lookup))
}

/// The tag published by a frame write. A full-range integer can stay
/// unboxed only while the physical carrier still holds its raw bits.
pub fn stored_kind(kind: OpKind, raw_integer: bool) -> Option<molt_codegen_abi::FrameHomeKind> {
    use molt_codegen_abi::FrameHomeKind;
    Some(match kind {
        OpKind::FrameHomeStore if raw_integer => FrameHomeKind::RawInt,
        OpKind::FrameHomeStore => FrameHomeKind::Plain,
        OpKind::FrameHomeCell => FrameHomeKind::Cell,
        OpKind::FrameHomePrivateCell => FrameHomeKind::PrivateCell,
        OpKind::FrameHomeClear => FrameHomeKind::Unbound,
        _ => return None,
    })
}

/// The task layout of the IR constructor kind
/// (`molt_codegen_abi::task_site`).
pub(crate) const fn task_layout(
    kind: molt_ir::task_kind::TaskKind,
) -> molt_codegen_abi::task_site::TaskConstructorLayout {
    use molt_codegen_abi::task_site::TaskConstructorLayout;
    use molt_ir::task_kind::TaskKind;
    match kind {
        TaskKind::Generator => TaskConstructorLayout::generator(),
        TaskKind::Coroutine => TaskConstructorLayout::coroutine(),
        TaskKind::AsyncGenerator => TaskConstructorLayout::async_generator(),
        TaskKind::Future => TaskConstructorLayout::future(),
    }
}

/// AllocTask without callable metadata constructs a runtime future.
pub(crate) fn allocation_layout(op: &TirOp) -> molt_codegen_abi::task_site::TaskConstructorLayout {
    task_layout(
        op.task_kind()
            .unwrap_or(molt_ir::task_kind::TaskKind::Future),
    )
}
