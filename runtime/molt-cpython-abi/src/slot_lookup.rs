//! How an implicit operation finds and calls the special method of a class.
//! The runtime and the C interface read this one table. It answers which
//! failures of a descriptor count as a missing method, and whether the call
//! binds a method descriptor.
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
    /// The rule of the operation that serves `name`. Two names depend on their
    /// caller: a binary operator is optional in `a + b`, and `__len__` is
    /// optional for a truth test whose `__bool__` is absent on the object.
    /// The callers of `__fspath__` and `__del__` drop every error themselves.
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
            | NameId::DunderGe
            | NameId::DunderAwait
            | NameId::DunderAiter
            | NameId::DunderAnext => Self::OptionalCleared,
            NameId::DunderBool
            | NameId::DunderContains
            | NameId::DunderRound
            | NameId::DunderTrunc
            | NameId::DunderFloor
            | NameId::DunderCeil => Self::Optional,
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

/// Whether the operation that serves `name` passes the receiver to a method
/// descriptor without binding it. The descriptor then checks its receiver, so
/// the error stays an error of the call: "descriptor '__iter__' requires a
/// 'list' object". `modern` is a target of 3.14 or later.
pub const fn calls_unbound(name: NameId, modern: bool) -> bool {
    match name {
        // CPython's `_PyObject_LookupSpecial` binds.
        NameId::DunderBytes
        | NameId::DunderComplex
        | NameId::DunderDir
        | NameId::DunderFormat
        | NameId::DunderFspath
        | NameId::DunderGetnewargs
        | NameId::DunderGetnewargsEx
        | NameId::DunderInstancecheck
        | NameId::DunderLengthHint
        | NameId::DunderMissing
        | NameId::DunderReversed
        | NameId::DunderSetName
        | NameId::DunderSizeof
        | NameId::DunderSubclasscheck => false,
        // These moved to the slot functions' lookup in 3.14.
        NameId::DunderAenter
        | NameId::DunderAexit
        | NameId::DunderCeil
        | NameId::DunderEnter
        | NameId::DunderExit
        | NameId::DunderFloor
        | NameId::DunderRound
        | NameId::DunderTrunc => modern,
        _ => true,
    }
}
