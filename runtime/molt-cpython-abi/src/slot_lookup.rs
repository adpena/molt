//! What an implicit operation does when the descriptor of its special method
//! fails. The runtime and the C interface read this one table.
//!
//! CPython's slot functions find a special method with `lookup_maybe_method`.
//! From 3.14 that call drops an `AttributeError`, and the slot goes on as if
//! the class had no such method. Before, it dropped nothing, and some slot
//! functions cleared every error themselves.

use molt_codegen_abi::NameId;

/// These contracts apply to descriptor binding, never to the body of the
/// resulting callable.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum DescriptorCallPolicy {
    /// The error stays.
    Required,
    /// Generic attribute lookup: an `AttributeError` is a miss on every version.
    AttributeLookup,
    /// Before 3.14 the error stays.
    Optional,
    /// Before 3.14 every error is a miss.
    OptionalCleared,
}

impl DescriptorCallPolicy {
    /// The rule of the slot function that serves `name`. A binary operator is
    /// not here: `__add__` is optional in `a + b` and required elsewhere.
    pub const fn of_slot(name: NameId) -> Self {
        match name {
            NameId::DunderIter
            | NameId::DunderHash
            | NameId::DunderRepr
            | NameId::DunderLt
            | NameId::DunderLe
            | NameId::DunderEq
            | NameId::DunderNe
            | NameId::DunderGt
            | NameId::DunderGe => Self::OptionalCleared,
            NameId::DunderBool | NameId::DunderContains => Self::Optional,
            _ => Self::Required,
        }
    }

    /// Whether a failed binding counts as a missing method. `modern` is a
    /// target of 3.14 or later.
    pub fn drops(self, modern: bool, attribute_error: impl FnOnce() -> bool) -> bool {
        match self {
            Self::Required => false,
            Self::AttributeLookup => attribute_error(),
            Self::Optional => modern && attribute_error(),
            Self::OptionalCleared => !modern || attribute_error(),
        }
    }
}
