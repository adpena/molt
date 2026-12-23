//! Recovery is part of lowering. A failed activation cannot publish code.
//! Keep the diagnostic graph in the source domain, outside executable IR.
use super::{
    BodyRefusal, Ctx, Emitter, Lowered, Node, NodeId, Operand, RefusalSite, StatementExit,
};
use std::collections::{BTreeMap, BTreeSet};

#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub(super) enum Binding {
    Lexical(super::ScopeId, usize),
}

/// Allocate only after a refusal. The namespace owns the results across
/// nested activations; binding provenance belongs to this activation alone.
#[derive(Default)]
pub(super) struct Recovery {
    visited: BTreeSet<NodeId>,
    bindings: BTreeMap<Binding, RefusalSite>,
}

impl Emitter<'_> {
    fn sites(&self) -> &[RefusalSite] {
        self.namespace
            .as_ref()
            .map_or(&[], |ns| &ns.declarations.refusals)
    }

    pub(super) fn failure_since(&self, checkpoint: usize) -> Option<RefusalSite> {
        self.sites().get(checkpoint).copied()
    }

    // Keep one bit per visited source node, shared across nested emitters.
    // Only recovery consults it. Ordinary control-flow expansion may emit
    // a finally suite on several distinct edges.
    pub(super) fn enter_site(&mut self, id: NodeId) -> usize {
        let ns = self.namespace.as_mut().expect("source activation");
        let words = &mut ns.declarations.entered;
        if words.is_empty() {
            words.resize(self.tree.len().div_ceil(64), 0);
        }
        words[id.index() / 64] |= 1u64 << (id.index() % 64);
        ns.declarations.refusals.len()
    }

    pub(super) fn refusal_count(&self) -> usize {
        self.sites().len()
    }

    pub(super) fn take_refusals(&mut self) -> Option<Vec<RefusalSite>> {
        let sites = &mut self.namespace.as_mut()?.declarations.refusals;
        (!sites.is_empty()).then(|| std::mem::take(sites))
    }

    fn remember(&mut self, site: RefusalSite) {
        let state = self.recovery.get_or_insert_with(Default::default);
        if state.visited.insert(site.node) {
            self.namespace
                .as_mut()
                .expect("source activation")
                .declarations
                .refusals
                .push(site);
        }
    }

    // Slots are authoritative for fast locals. Namespace and cell names
    // use the ordinal within the declaring lexical scope's bound set, even
    // when the optimizer did not reserve a direct global slot.
    fn binding(&self, id: NodeId) -> Option<Binding> {
        let Node::Name { id: name, .. } = self.tree.node(id) else {
            return None;
        };
        let scopes = self.source.lexical_scopes();
        let scope = self
            .class_namespace
            .as_ref()
            .map(|class| class.scope)
            .or_else(|| self.callable_scope.map(|(_, scope)| scope))
            .unwrap_or(super::ScopeId::MODULE);
        let defining = match scopes.storage(scope, name) {
            super::Storage::Fast if self.fast_slot(id).is_some() => return None,
            super::Storage::Fast | super::Storage::ClassNamespace => scope,
            super::Storage::Global => super::ScopeId::MODULE,
            super::Storage::Cell(owner) => owner,
        };
        scopes
            .scope(defining)
            .declarations
            .bound
            .iter()
            .position(|item| item == name)
            .map(|slot| Binding::Lexical(defining, slot))
    }

    pub(super) fn namespace_origins(&self) -> Option<BTreeMap<Binding, RefusalSite>> {
        self.recovery.as_ref().map(|state| state.bindings.clone())
    }

    pub(super) fn swap_origins(
        &mut self,
        entry: Option<BTreeMap<Binding, RefusalSite>>,
    ) -> Option<BTreeMap<Binding, RefusalSite>> {
        let state = self.recovery.as_mut()?;
        Some(std::mem::replace(
            &mut state.bindings,
            entry.unwrap_or_default(),
        ))
    }

    pub(super) fn join_origins(&mut self, incoming: Option<BTreeMap<Binding, RefusalSite>>) {
        if let (Some(state), Some(incoming)) = (&mut self.recovery, incoming) {
            state.bindings.extend(incoming);
        }
    }

    pub(super) fn bind_poison(&mut self, id: NodeId, value: Option<RefusalSite>) {
        if self.recovery.is_none() && value.is_none() {
            return;
        }
        if let Node::Tuple { elts, .. } | Node::List { elts, .. } = self.tree.node(id) {
            for &item in elts {
                self.bind_poison(item, value);
            }
            return;
        }
        if let Node::Starred { value: inner, .. } = self.tree.node(id) {
            self.bind_poison(*inner, value);
            return;
        }
        if let Some(slot) = self.fast_slot(id) {
            if let Some(site) = value {
                self.homes[slot] = super::Home::Refused(site.root());
            }
            return;
        }
        let Some(binding) = self.binding(id) else {
            return;
        };
        let state = self.recovery.get_or_insert_with(Default::default);
        if let Some(site) = value {
            state.bindings.insert(binding, site);
        } else {
            state.bindings.remove(&binding);
        }
    }

    pub(super) fn poisoned_read(&self, id: NodeId) -> Option<RefusalSite> {
        let recovery = self.recovery.as_ref()?;
        if let Some(slot) = self.fast_slot(id) {
            if let super::Home::Refused(node) = self.homes[slot] {
                return self.sites().iter().find(|site| site.node == node).copied();
            }
            return None;
        }
        recovery.bindings.get(&self.binding(id)?).copied()
    }

    pub(super) fn poison_operand(&mut self, site: RefusalSite) -> Operand {
        // Reserve a unique temporary but emit no defining instruction. This
        // body has already lost publication authority.
        Operand {
            poison: Some(site),
            ..Operand::owned(self.temp())
        }
    }

    fn dependent(&mut self, node: NodeId, source: RefusalSite) -> RefusalSite {
        let site = RefusalSite {
            node,
            cause: source.cause,
            origin: Some(source.root()),
        };
        self.remember(site);
        site
    }

    fn refused_site(&mut self, id: NodeId, cause: BodyRefusal) -> RefusalSite {
        let node = cause.site(id);
        let site = RefusalSite {
            node,
            cause,
            origin: None,
        };
        self.remember(site);
        self.remaining_children(id, site);
        if node == id {
            site
        } else {
            self.dependent(id, site)
        }
    }

    fn store_target(node: &Node) -> bool {
        matches!(
            node,
            Node::Name {
                ctx: Ctx::Store,
                ..
            } | Node::Tuple {
                ctx: Ctx::Store,
                ..
            } | Node::List {
                ctx: Ctx::Store,
                ..
            }
        )
    }

    fn entered(&self, id: NodeId) -> bool {
        self.namespace.as_ref().is_some_and(|ns| {
            ns.declarations.entered[id.index() / 64] & (1u64 << (id.index() % 64)) != 0
        })
    }

    // When a declaration fails before opening its frame, its defaults
    // and decorators still belong to this owner. Its body and deferred
    // annotations depend on the missing frame. Never execute those against
    // the enclosing scope's homes or exception stack.
    fn remaining_children(&mut self, parent: NodeId, origin: RefusalSite) {
        let children = if molt_discovery::lexical::is_definition(self.tree, parent) {
            let regions = molt_discovery::lexical::regions(
                self.tree,
                parent,
                self.source.lexical_scopes().annotation_execution,
            );
            for child in regions.annotations.into_iter().chain(regions.body) {
                if !self.entered(child) {
                    self.dependent(child, origin);
                }
            }
            regions.enclosing
        } else {
            self.tree.children(parent)
        };
        for &child in &children {
            if self.entered(child) {
                continue;
            }
            if self
                .recovery
                .as_ref()
                .is_some_and(|state| state.visited.contains(&child))
            {
                self.remaining_children(child, origin);
                continue;
            }
            let node = self.tree.node(child);
            if Self::store_target(node) {
                continue;
            }
            if node.is_stmt() {
                let _ = self.statement(child);
            } else if node.is_expr()
                && !matches!(
                    node,
                    Node::Name {
                        ctx: Ctx::Store | Ctx::Del,
                        ..
                    } | Node::Attribute {
                        ctx: Ctx::Store | Ctx::Del,
                        ..
                    } | Node::Subscript {
                        ctx: Ctx::Store | Ctx::Del,
                        ..
                    } | Node::Starred { .. }
                        | Node::FormattedValue { .. }
                )
            {
                let _ = self.expression(child);
            } else {
                self.remaining_children(child, origin);
            }
        }
        // Stores depend on the missing operation. Process them after reads
        // so an RHS referring to the old binding never depends on itself.
        for child in children {
            if Self::store_target(self.tree.node(child)) {
                self.bind_poison(child, Some(origin));
            }
        }
    }

    pub(super) fn finish_expression(
        &mut self,
        id: NodeId,
        before: usize,
        value: Lowered<Operand>,
    ) -> Lowered<Operand> {
        let origin = self.sites().get(before).copied();
        match value {
            Ok(mut value) => {
                if let Some(site) = value.poison.or(origin) {
                    value.poison = Some(self.dependent(id, site));
                }
                Ok(value)
            }
            Err(cause) => {
                let site = if let Some(source) = origin {
                    self.remaining_children(id, source);
                    self.dependent(id, source)
                } else {
                    self.refused_site(id, cause)
                };
                Ok(self.poison_operand(site))
            }
        }
    }

    pub(super) fn finish_statement(
        &mut self,
        id: NodeId,
        before: usize,
        value: Lowered<StatementExit>,
    ) -> Lowered<StatementExit> {
        if let Some(origin) = self.sites().get(before).copied() {
            if value.is_err() {
                self.remaining_children(id, origin);
            }
            self.dependent(id, origin);
        } else if let Err(cause) = value {
            self.refused_site(id, cause);
        }
        Ok(value.unwrap_or(StatementExit::Normal))
    }
}
