//! Track exact tuple identities that require an interpreter code-constant pool.

use super::{BodyRefusal, Emitter, Lowered};
use molt_discovery::value::Scalar;
use molt_discovery::{Constant, Node, NodeId};
use std::collections::{BTreeMap, BTreeSet};

enum ConstantValue {
    Scalar(Scalar),
    Ellipsis,
}

impl ConstantValue {
    fn same_literal(&self, other: &Self) -> bool {
        match (self, other) {
            (Self::Scalar(left), Self::Scalar(right)) => left.same_literal(right),
            (Self::Ellipsis, Self::Ellipsis) => true,
            _ => false,
        }
    }
}

#[derive(Default)]
pub(in crate::source_bodies) struct ConstantTuples {
    // A callable owns its defaults check without a module object operand.
    // Inline class frames in any activation own distinct code constants.
    defaults: BTreeMap<Option<String>, Vec<Vec<ConstantValue>>>,
    fromlists: BTreeSet<(Option<String>, Vec<String>)>,
}

impl Emitter<'_> {
    fn constant_scope(&self) -> Option<String> {
        self.class_namespace
            .as_ref()
            .map(|namespace| &namespace.mapping)
            .or(self.module.as_ref())
            .cloned()
    }

    pub(super) fn check_fromlist_identity(&mut self, members: &[&str]) -> Lowered<()> {
        if members.is_empty() {
            return Ok(());
        }
        let scope = self.constant_scope();
        let names = members.iter().map(|name| (*name).to_owned()).collect();
        if self.constant_tuples.fromlists.insert((scope, names)) {
            Ok(())
        } else {
            // A live hook receives the actual from-list object. Two equivalent
            // constants in one activation must be the same Python tuple.
            Err(BodyRefusal::ImportDecision)
        }
    }

    pub(super) fn check_default_tuple_identity(&mut self, defaults: &[NodeId]) -> Lowered<()> {
        if defaults.is_empty() {
            return Ok(());
        }
        let literals: Option<Vec<_>> = defaults
            .iter()
            .map(|&id| match self.tree.node(id) {
                Node::Constant {
                    value: Constant::Ellipsis,
                } => Some(ConstantValue::Ellipsis),
                Node::Constant { value } => value.scalar().map(ConstantValue::Scalar),
                _ => None,
            })
            .collect();
        let Some(literals) = literals else {
            return Ok(());
        };
        let scope = self.constant_scope();
        let retained = self.constant_tuples.defaults.entry(scope).or_default();
        if retained.iter().any(|prior| {
            prior.len() == literals.len()
                && prior
                    .iter()
                    .zip(&literals)
                    .all(|(left, right)| left.same_literal(right))
        }) {
            return Err(BodyRefusal::Expression);
        }
        retained.push(literals);
        Ok(())
    }
}
