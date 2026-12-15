use super::types::TirType;

/// Unique identifier for an SSA value within a function.
#[derive(
    Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, serde::Deserialize, serde::Serialize,
)]
pub struct ValueId(pub u32);

/// The machine carrier alone cannot say whether a definition can flow
/// through a block argument. An activation place is borrowed by identity.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ValueKind {
    Data,
    ActivationPlace,
}

impl ValueKind {
    pub fn of_definition(op: &super::ops::TirOp) -> Self {
        use super::op_kinds_generated::{ActivationSlot, activation_slot};
        match activation_slot(op.opcode) {
            Some(ActivationSlot::Reserve) => Self::ActivationPlace,
            _ => Self::Data,
        }
    }

    pub fn can_join(self) -> bool {
        matches!(self, Self::Data)
    }
}

/// A typed SSA value.
#[derive(Debug, Clone, serde::Deserialize, serde::Serialize, PartialEq)]
pub struct TirValue {
    pub id: ValueId,
    pub ty: TirType,
}

impl std::fmt::Display for ValueId {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "%{}", self.0)
    }
}
