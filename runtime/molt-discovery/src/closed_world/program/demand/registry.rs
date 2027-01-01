//! How a reached import or registry read acquires its possible values.
//! All inputs and subscriptions belong to the current demand solve.

use super::{
    Batches, DemandPhase, ImportedMember, Members, ModuleId, OpenDemand, Selection, SourceDemands,
    Symbol, Use, Value, sym,
};
use crate::closed_world::scan::RegistryAccess;
use std::collections::{HashMap, HashSet};
use std::sync::Arc;

/// A single projection can read every reached module. Store the modules
/// together so a miss costs one id, not a collection per module and name.
#[derive(Default)]
pub(super) struct ModuleSelections(HashMap<Symbol, indexmap::IndexMap<Value, HashSet<ModuleId>>>);

impl ModuleSelections {
    fn insert(&mut self, module: ModuleId, name: Symbol, target: Value) -> bool {
        self.0
            .entry(name)
            .or_default()
            .entry(target)
            .or_default()
            .insert(module)
    }

    pub(super) fn targets(&self, module: ModuleId, name: Symbol) -> impl Iterator<Item = Value> {
        self.0
            .get(&name)
            .into_iter()
            .flatten()
            .filter_map(move |(&target, providers)| providers.contains(&module).then_some(target))
    }
}

impl SourceDemands {
    pub(super) fn observe_registry(&mut self, module: ModuleId, accesses: &[RegistryAccess]) {
        for access in accesses {
            match access {
                RegistryAccess::Read(name, source) => {
                    let slot = name.as_deref().map_or(Value::RegistryRead, |name| {
                        Value::Registry(self.names.intern(name))
                    });
                    let read = Use::Forward(Value::Source(module, *source));
                    self.flow.register(slot, read);
                    self.flow.register(Value::RegistryReaders, read);
                }
                RegistryAccess::Write(name, sources) => {
                    if sources.is_empty() {
                        continue;
                    }
                    let slot = name.as_deref().map_or(Value::RegistryWrite, |name| {
                        Value::Registry(self.names.intern(name))
                    });
                    for &source in sources {
                        self.flow
                            .register(Value::Source(module, source), Use::Forward(slot));
                    }
                    if name.is_none() {
                        self.flow.connect_registry();
                    } else {
                        self.flow.register(slot, Use::Forward(Value::RegistryRead));
                    }
                }
            }
        }
    }

    /// Bind each import alias to what it reads: `import a.b` the module
    /// `a`, `from m import x` the submodule `m.x` and the member `x` that
    /// `m`'s namespace selects.
    pub(super) fn bind_aliases(&mut self, members: &Members<'_, '_>, fresh: &Batches) {
        for &provider in fresh.keys() {
            // No import reaches a text, so no registry row holds it.
            let Some(name) = members.modules[&provider].identity.module() else {
                continue;
            };
            let name = self.names.intern(name);
            self.flow
                .publish(Value::Registry(name), members.root(provider));
            self.flow
                .publish(Value::RegistryRead, members.root(provider));
        }
        for (index, variant, row) in std::mem::take(&mut self.imports) {
            let site = self.sites.get(index);
            let target = Value::Source(site.module, site.owner);
            let transfer = Arc::clone(&site.variant(variant).imports[row]);
            for base in &transfer.returned_modules {
                self.bind_alias(base, target, None);
            }
        }
        for (&id, batch) in fresh {
            for (scan, _) in batch {
                for binding in &scan.bindings {
                    let target = Value::Source(id, binding.alias);
                    let member = match &binding.member {
                        ImportedMember::Module | ImportedMember::All => None,
                        ImportedMember::Name(member) => Some(self.names.intern(member)),
                    };
                    for base in &binding.bases {
                        self.bind_alias(base, target, member);
                    }
                }
            }
        }
    }

    pub(super) fn bind_alias(&mut self, base: &str, target: Value, member: Option<Symbol>) {
        let name = self.names.intern(base);
        // A reached registration can supply an import before or after its
        // static provider arrives. Keep both positive origins.
        let use_ = match member {
            Some(field) => Use::Select(self.select(field, target)),
            None => Use::Forward(target),
        };
        self.flow.register(Value::Registry(name), use_);
        self.flow.register(Value::RegistryReaders, use_);
    }

    /// Selection distributes over the union of unknown registry writes.
    /// Project each name once even through recursive star imports. A search
    /// begun on a subclass must retain the receiver that binds the method.
    pub(super) fn subscribe_registry(&mut self, usage: Use) {
        // The caller keeps every OpenDemand for diagnostics and mapping
        // writes. On the origin side only creation reads the whole site.
        // Exposure also records the earliest loss, including through a
        // descriptor, so forward a real demand whenever that site improves.
        if let Use::Demand(demand) = usage
            && demand.phase != DemandPhase::Create
        {
            match self.registry_demands.entry(demand.phase) {
                std::collections::btree_map::Entry::Vacant(e) => {
                    e.insert(demand.source);
                }
                std::collections::btree_map::Entry::Occupied(mut e) => {
                    if !matches!(
                        demand.phase,
                        DemandPhase::Escape | DemandPhase::Expose | DemandPhase::OpaqueArgument
                    ) || *e.get() <= demand.source
                    {
                        return;
                    }
                    e.insert(demand.source);
                }
            }
        }
        if let Use::Select(id) = usage
            && let Selection {
                name,
                target,
                receiver: None,
            } = self.selects[id]
        {
            let field = Value::RegistryProjection(name);
            let shared = self.select(name, field);
            self.flow
                .register(Value::RegistryWrite, Use::Select(shared));
            if field != target {
                self.flow.register(field, Use::Forward(target));
            }
        } else {
            self.flow.register(Value::RegistryWrite, usage);
        }
    }

    pub(super) fn select_module(
        &mut self,
        members: &Members<'_, '_>,
        module: ModuleId,
        name: Symbol,
        target: Value,
    ) {
        if !self.module_selects.insert(module, name, target) {
            return;
        }
        for &(owner, key) in self
            .module_stores
            .get(&module)
            .and_then(|m| m.get(&name))
            .into_iter()
            .flatten()
        {
            self.flow
                .register(Value::Source(owner, key), Use::Forward(target));
        }
        if let Some(&child) = members.children.get(&(module, name)) {
            self.flow.publish(target, members.root(child));
        }
        let Some((names, has_star_import)) = members.exit_binding(module) else {
            return;
        };
        let scan = members.graph[&module].initializer.scan();
        let binding = self.binding(module, names, name);
        if let Some(binding) = binding {
            for &declaration in &binding.declarations {
                self.flow.publish(target, (module, declaration));
            }
            for reexport in &binding.reexports {
                self.flow.register(
                    Value::Source(module, scan.bindings[reexport.0].alias),
                    Use::Forward(target),
                );
            }
            for &entry in &binding.entries {
                self.flow
                    .register(Value::Source(module, entry), Use::Forward(target));
            }
        }
        if binding.is_none_or(|binding| binding.may_be_absent) {
            // A star import may bind it; PEP 562 `__getattr__` may
            // supply it.
            if has_star_import {
                for star in scan
                    .bindings
                    .iter()
                    .filter(|binding| binding.member == ImportedMember::All)
                {
                    let select = self.select(name, target);
                    self.flow
                        .register(Value::Source(module, star.alias), Use::Select(select));
                }
            }
            if name != sym::DUNDER_GETATTR
                && let Some(getattr) = self.binding(module, names, sym::DUNDER_GETATTR)
            {
                for &declaration in &getattr.declarations {
                    self.flow.register(
                        Value::Source(module, declaration),
                        Use::Demand(OpenDemand {
                            module,
                            source: declaration,
                            phase: DemandPhase::Call,
                            argument_count: None,
                            enclosing_owner: None,
                            argument_call: None,
                        }),
                    );
                }
            }
        }
    }
}
