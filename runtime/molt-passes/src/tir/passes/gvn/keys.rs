use molt_ir::tir::names::TirNameId;

use crate::tir::op_kinds_generated::{GvnValueKeyKind, opcode_gvn_value_key_kind_table};
use crate::tir::ops::{OpCode, OpPayload, TirOp};
use crate::tir::values::ValueId;

/// Exact literal payload identity for scoped heap / block-local immediate numbering.
#[derive(Hash, Eq, PartialEq, Clone, Debug)]
pub(super) enum GvnValueKey {
    I64(i64),
    Bool(bool),
    NoneSingleton,
    F64Bits(u64),
    Str(String),
    Bytes(Vec<u8>),
    OpName(TirNameId),
}

/// A hashable representation of a computation for value numbering.
#[derive(Hash, Eq, PartialEq, Clone, Debug)]
pub(super) struct ValueKey {
    pub(super) opcode: OpCode,
    /// Operand value numbers (canonicalized through the scoped leader table).
    pub(super) operands: Vec<ValueId>,
    /// Optional attr payload participating in value identity. The payload shape
    /// is generated from op_kinds.toml; if a required attr is missing/malformed,
    /// the op is not numbered rather than colliding through a local default.
    pub(super) attr_key: Option<GvnValueKey>,
}

pub(super) fn gvn_value_key_from_kind(op: &TirOp, kind: GvnValueKeyKind) -> Option<GvnValueKey> {
    match kind {
        GvnValueKeyKind::OpName => op.name_id().map(GvnValueKey::OpName),
        GvnValueKeyKind::IntPayload => op.payload.int_value().map(GvnValueKey::I64),
        GvnValueKeyKind::BoolPayload => op.payload.bool_value().map(GvnValueKey::Bool),
        GvnValueKeyKind::NoneSingleton => Some(GvnValueKey::NoneSingleton),
        GvnValueKeyKind::FloatPayload => match op.payload {
            OpPayload::FloatBits(bits) => Some(GvnValueKey::F64Bits(bits)),
            _ => None,
        },
        GvnValueKeyKind::TextPayload => op
            .payload
            .literal_text_value()
            .map(|text| GvnValueKey::Str(text.to_owned())),
        GvnValueKeyKind::BytesPayload => op
            .payload
            .literal_bytes_value()
            .map(|bytes| GvnValueKey::Bytes(bytes.to_vec())),
    }
}

/// Extract a generated GVN value-key attr payload.
pub(super) fn gvn_value_key(op: &TirOp) -> Option<GvnValueKey> {
    gvn_value_key_from_kind(op, opcode_gvn_value_key_kind_table(op.opcode)?)
}
