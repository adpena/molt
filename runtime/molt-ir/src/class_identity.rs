//! Typed class identity (HF-847 slice 1, design 78 section 5.1, D6).
//!
//! A [`ClassId`] names one class statement: the stable hash of the statement's
//! injective `definition_symbol` (`class:module:qualname[@line:col]`, HF-220),
//! computed once where an allocation's `class_definition` enters TIR. Two
//! classes that share a `__name__` in different modules have different ids;
//! an id compares as an integer and needs no table. Like rustc's
//! `DefPathHash`, the id does not depend on document order, so a cached TIR
//! body that holds one stays valid in any later document. Decode rejects two
//! class statements of one program whose ids collide ([`check_class_identities`]).

use crate::deterministic_hash::HashMap;
use crate::tir::names::{TirNameId, TirNameInterner};
use crate::tir::op_routing::ClassDefinition;
use crate::tir::ops::TirOp;

use sha2::{Digest, Sha256};

use crate::FunctionIR;

/// Identity of one class statement (I6: `TirType::Class(id)` is exact).
#[derive(
    Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash, serde::Serialize, serde::Deserialize,
)]
#[serde(transparent)]
pub struct ClassId(pub u64);

impl ClassId {
    /// The id of the class statement `definition_symbol` names.
    pub fn of_definition(definition_symbol: &str) -> Self {
        let mut digest = Sha256::new();
        digest.update(b"molt.class-id.v1\0");
        digest.update(definition_symbol.as_bytes());
        let bytes: [u8; 32] = digest.finalize().into();
        let mut word = [0u8; 8];
        word.copy_from_slice(&bytes[..8]);
        Self(u64::from_le_bytes(word))
    }
}

/// Reject a program in which two distinct class statements share an id.
///
/// Requires: `functions` is one whole document as decoded.
/// Raises: Err naming both statements on a collision.
pub fn check_class_identities(functions: &[FunctionIR]) -> Result<(), ClassIdCollision> {
    check_class_symbols(
        functions
            .iter()
            .flat_map(|function| function.ops.iter().filter_map(class_symbol)),
    )
}

pub(crate) fn class_symbol(op: &crate::OpIR) -> Option<&str> {
    op.cold().class_definition.as_deref().or_else(|| {
        op.cold()
            .exact_method
            .as_ref()
            .map(|method| method.0.as_str())
    })
}

/// Two distinct class statements of one program whose ids collide.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ClassIdCollision {
    pub first: String,
    pub second: String,
    pub id: ClassId,
}

impl std::fmt::Display for ClassIdCollision {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(
            f,
            "class statements `{}` and `{}` share ClassId {:016x}",
            self.first, self.second, self.id.0
        )
    }
}

impl std::error::Error for ClassIdCollision {}

pub(crate) fn check_class_symbols<'a>(
    symbols: impl IntoIterator<Item = &'a str>,
) -> Result<(), ClassIdCollision> {
    let mut seen: HashMap<ClassId, &str> = HashMap::default();
    for symbol in symbols {
        let id = ClassId::of_definition(symbol);
        if let Some(other) = seen.insert(id, symbol)
            && other != symbol
        {
            return Err(ClassIdCollision {
                first: other.to_owned(),
                second: symbol.to_owned(),
                id,
            });
        }
    }
    Ok(())
}

/// The class of a stable allocation, shared by SSA lift and type refinement.
///
/// This is the one place an exact `TirType::Class` is minted. Release
/// observability judges a class quiet from its fields alone: the IR carries
/// no per-class finalizer fact, so an exact instance of a class whose MRO
/// defines `__del__` would let a holder's release look quiet. Today the
/// frontend never builds such a class inline (`classes.py`,
/// `_class_constructor_refusal`). Until the class stamp carries that fact,
/// a finalizer class reaching this point stops the build.
pub fn stable_allocation_class(op: &TirOp) -> Option<ClassId> {
    if !op.definition_facts().stable_instance_class {
        return None;
    }
    let definition = op.routing().class_definition.as_ref()?;
    assert!(
        !op.has_flag(crate::tir::op_flags::TirOpFlag::DefinesDel),
        "exact allocation of {:?}, whose MRO defines __del__: release observability has no per-class finalizer fact to refuse it",
        definition.id()
    );
    Some(definition.id())
}

/// A closed, ordinary method binding on the operation that creates its
/// function object. The operation's relocated callee and positional arity
/// identify the entry; the class statement and attribute name identify lookup.
#[derive(Clone, Debug, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(bound(deserialize = "N: serde::Deserialize<'de>, C: serde::Deserialize<'de>"))]
pub struct ExactMethod<N = String, C = String>(
    pub C,
    pub N,
    /// The sole run-once maker in a cell-eligible module. A later proven
    /// call can request a cell for this object from the owning document.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub Option<N>,
);

impl<N: AsRef<str>, C: AsRef<str>> ExactMethod<N, C> {
    pub fn validate(
        &self,
        kind: Option<crate::OpKind>,
        arity: Option<i64>,
    ) -> Result<(), &'static str> {
        if !matches!(
            kind,
            Some(crate::OpKind::FuncNew | crate::OpKind::FuncNewClosure)
        ) || self.0.as_ref().is_empty()
            || self.1.as_ref().is_empty()
            || self.2.as_ref().is_some_and(|name| name.as_ref().is_empty())
            || arity.is_none_or(|n| n < 1)
        {
            return Err(
                "exact_method requires a class statement, member name and a function creation with positive positional arity",
            );
        }
        Ok(())
    }

    pub(crate) fn intern(
        &self,
        names: &mut TirNameInterner,
    ) -> ExactMethod<TirNameId, ClassDefinition> {
        ExactMethod(
            ClassDefinition::intern(self.0.as_ref(), names),
            names.intern(self.1.as_ref()),
            self.2.as_ref().map(|name| names.intern(name.as_ref())),
        )
    }
}

impl ExactMethod<TirNameId, ClassDefinition> {
    pub(crate) fn project_names<'a, N>(
        &self,
        names: &'a TirNameInterner,
        mut project: impl FnMut(&'a str) -> N,
    ) -> ExactMethod<N, N> {
        ExactMethod(
            project(self.0.symbol(names)),
            project(names.resolve(self.1)),
            self.2.map(|name| project(names.resolve(name))),
        )
    }

    pub fn validate_tir(&self, op: &TirOp, names: &TirNameInterner) -> Result<(), &'static str> {
        if op.opcode != crate::tir::ops::OpCode::Copy
            || op.task_kind().is_some()
            || op.results.len() != 1
        {
            return Err("exact_method must describe a synchronous function creation");
        }
        let arity = op.payload.callable_arity();
        self.project_names(names, std::convert::identity)
            .validate(op.origin, arity)
    }
}

/// The members a zero-argument `super()` load selects on exact receivers
/// (design 78, S4 step 3). A method of class `defining` may run on an
/// instance of any later subclass, which the frontend has not modeled when it
/// lowers the method. The frontend resolves the selection once the module's
/// class model is final, under the premises that hold for every receiver: the
/// `__class__` cell holds `defining`, `super` is the builtin, and no code
/// object is reachable. Each `(receiver, owner)` pair names the class
/// statement an exact receiver instantiates and the statement whose own
/// function the lookup after `defining` selects. TIR enters that function
/// only in a context that proves the receiver's exact class.
#[derive(Clone, Debug, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(deny_unknown_fields)]
pub struct SuperOwners<C = String> {
    pub defining: C,
    pub owners: Vec<(C, C)>,
}

impl<C> SuperOwners<C> {
    fn validate_with(
        &self,
        kind: Option<crate::OpKind>,
        has_name: impl Fn(&C) -> bool,
    ) -> Result<(), &'static str> {
        if kind != Some(crate::OpKind::LoadSuperMethod)
            || !has_name(&self.defining)
            || self.owners.is_empty()
            || self
                .owners
                .iter()
                .any(|(receiver, owner)| !has_name(receiver) || !has_name(owner))
        {
            return Err(
                "super_owners requires a super method load, its defining class statement and at least one (receiver, owner) pair",
            );
        }
        Ok(())
    }
}

impl SuperOwners {
    pub fn validate(&self, kind: Option<crate::OpKind>) -> Result<(), &'static str> {
        self.validate_with(kind, |symbol| !symbol.is_empty())
    }

    pub(crate) fn intern(&self, names: &mut TirNameInterner) -> SuperOwners<ClassDefinition> {
        SuperOwners {
            defining: ClassDefinition::intern(&self.defining, names),
            owners: self
                .owners
                .iter()
                .map(|(receiver, owner)| {
                    (
                        ClassDefinition::intern(receiver, names),
                        ClassDefinition::intern(owner, names),
                    )
                })
                .collect(),
        }
    }
}

impl SuperOwners<ClassDefinition> {
    pub(crate) fn project_names<'a, N>(
        &self,
        names: &'a TirNameInterner,
        mut project: impl FnMut(&'a str) -> N,
    ) -> SuperOwners<N> {
        SuperOwners {
            defining: project(self.defining.symbol(names)),
            owners: self
                .owners
                .iter()
                .map(|(receiver, owner)| {
                    (
                        project(receiver.symbol(names)),
                        project(owner.symbol(names)),
                    )
                })
                .collect(),
        }
    }

    pub fn validate_tir(&self, op: &TirOp, names: &TirNameInterner) -> Result<(), &'static str> {
        if op.opcode != crate::tir::ops::OpCode::LoadSuperMethod {
            return Err("super_owners must describe a super method load");
        }
        self.validate_with(Some(crate::OpKind::LoadSuperMethod), |class| {
            !class.symbol(names).is_empty()
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn same_named_classes_in_two_modules_have_distinct_ids() {
        let a = ClassId::of_definition("class:geometry:Point");
        let b = ClassId::of_definition("class:physics:Point");
        assert_ne!(a, b);
        assert_eq!(a, ClassId::of_definition("class:geometry:Point"));
    }
}
