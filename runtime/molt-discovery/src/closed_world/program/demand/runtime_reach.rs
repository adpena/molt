//! What the program takes from the runtime itself: its rooted entries, the
//! members of the native import objects, and the steps that complete a module.

use std::collections::{HashMap, HashSet};

use molt_codegen_abi::{CompletionStep, RuntimeRoot};

use super::super::ModuleId;
use super::super::demand_flow::{NamespaceView, Origin, Use, Value};
use super::{Batches, DemandInput, Members, OpenDemand, Selection, SourceDemands};
use crate::catalog_generated::{
    BuiltinContainer, DICT_VIEW_MAPPING, DemandPhase, DictLookup, ElementProtocol,
    builtin_method_effect,
};
use crate::closed_world::transfer::RuntimeValue;
use crate::symbol::{Symbol, sym};

/// What a member read by name can take from the runtime. The namespace is a
/// descriptor when a class namespace holds it, so it counts as contents.
fn runtime_members() -> impl Iterator<Item = (molt_codegen_abi::NameId, Origin)> {
    use molt_codegen_abi::NameId;
    runtime_entries()
        .map(|(name, entry)| (name, Origin::Runtime(entry)))
        .chain([
            (
                NameId::DunderDict,
                Origin::Namespace(NamespaceView::Contents),
            ),
            (
                NameId::DunderGetattribute,
                Origin::Namespace(NamespaceView::Getter),
            ),
        ])
}

impl NamespaceView {
    /// Whether a value of this view can have the member `name`. Every type
    /// defines `__x__` members, and only the mapping and its contents (views,
    /// iterators and pairs) have others that can give an entry.
    fn defines(self, name: &str) -> bool {
        crate::namespace_summary::is_dunder(name)
            || match self {
                Self::Mapping | Self::Contents => {
                    [BuiltinContainer::Dict, BuiltinContainer::Tuple]
                        .into_iter()
                        .any(|kind| builtin_method_effect(kind, name).is_some())
                        || name == DICT_VIEW_MAPPING
                }
                Self::Method | Self::Lookup | Self::Getter => false,
            }
    }
}

/// The runtime entries an object's namespace can hold, by member name.
fn runtime_entries()
-> impl Iterator<Item = (molt_codegen_abi::NameId, molt_codegen_abi::RuntimeCallable)> {
    molt_codegen_abi::RuntimeCallable::ROOTED_OBJECT_METHODS
        .iter()
        .copied()
        .chain(crate::closed_world::importer_members())
}

/// The reads that can give the program a native import object. A computed name
/// on a module reads each source that the module has.
#[derive(Default)]
pub(super) struct ImporterReach {
    names: HashSet<molt_codegen_abi::NameId>,
    /// Some reached read computes its member name on an unknown object.
    computed: bool,
    /// The modules that such a read can have as its object.
    pub(super) unknown_modules: Vec<Box<str>>,
}

impl ImporterReach {
    fn has(&self, row: &molt_codegen_abi::ImporterEntry) -> bool {
        self.names.iter().any(|&name| row.is_reached_by(name))
    }

    pub(super) fn read_every_name(&mut self, module: &str) {
        self.names.extend(
            molt_codegen_abi::RuntimeCallable::IMPORTERS
                .iter()
                .flat_map(|row| row.reached_by)
                .filter(|source| source.owner == "*" || source.owner == module)
                .map(|source| source.name),
        );
    }
}

impl SourceDemands {
    /// The reads of a unit that can give the program a native import object.
    pub(super) fn observe_importers(&mut self, scan: &DemandInput) {
        self.importer_reach.names.extend(&scan.importer_names);
        for &(_, value) in &scan.runtime_values {
            match value {
                RuntimeValue::Importers(name) => {
                    self.importer_reach.names.insert(name);
                }
                RuntimeValue::Namespace | RuntimeValue::Getter | RuntimeValue::Reflector => {
                    self.importer_reach.computed = true;
                }
                RuntimeValue::Entry(_) | RuntimeValue::Copied(_) => {}
            }
        }
        self.reach_importers();
    }

    /// The values of a unit that hold runtime entries or a namespace of them.
    pub(super) fn observe_runtime_values(&mut self, module: ModuleId, scan: &DemandInput) {
        for &(site, value) in &scan.runtime_values {
            let target = Value::Source(module, site);
            match value {
                RuntimeValue::Entry(entry) => self.flow.produce(target, Origin::Runtime(entry)),
                RuntimeValue::Importers(_) => {}
                RuntimeValue::Namespace => self
                    .flow
                    .produce(target, Origin::Namespace(NamespaceView::Mapping)),
                RuntimeValue::Getter => self
                    .flow
                    .produce(target, Origin::Namespace(NamespaceView::Getter)),
                RuntimeValue::Reflector => self
                    .flow
                    .produce(target, Origin::Namespace(NamespaceView::Method)),
                RuntimeValue::Copied(operand) => self
                    .flow
                    .register(Value::Source(module, operand), Use::Copied),
            }
        }
    }

    /// An unproved name can select a member of a runtime entry or of a
    /// namespace.
    pub(super) fn select_unproved_runtime(&mut self, origin: Origin, target: Value) {
        match origin {
            Origin::Runtime(entry) => self.select_runtime(entry, None, target),
            Origin::Namespace(_) => self
                .flow
                .produce(target, Origin::Namespace(NamespaceView::Method)),
            _ => {}
        }
    }

    /// Complete each module that the runtime finishes and that is new here.
    pub(super) fn complete_fresh(
        &mut self,
        members: &Members<'_, '_>,
        by_name: &HashMap<Symbol, ModuleId>,
        fresh: &Batches,
    ) {
        for &root in RuntimeRoot::COMPLETED {
            let name = self.names.intern(root.name());
            if let Some(&id) = by_name.get(&name)
                && fresh.contains_key(&id)
                && self.completed.insert(root)
            {
                self.completions.push((id, root));
                self.complete(members, id, root);
            }
        }
    }

    /// The program can call `entry`. An importer entry needs an object that
    /// has it, so its call waits until one can reach the program.
    pub(super) fn call_runtime(&mut self, entry: molt_codegen_abi::RuntimeCallable) {
        let importer = molt_codegen_abi::RuntimeCallable::IMPORTERS
            .iter()
            .find(|row| row.entry == entry);
        if importer.is_some_and(|row| !self.importer_reach.has(row)) {
            self.withheld.insert(entry);
        } else {
            self.runtime_calls.insert(entry);
        }
    }

    /// The runtime entries the program can call. An object's reduction calls
    /// the reduction of its own type, so a program that makes a template and
    /// reduces an object can call the template's.
    pub(super) fn reached_runtime_calls(&self) -> HashSet<molt_codegen_abi::RuntimeCallable> {
        use molt_codegen_abi::RuntimeCallable;
        let mut calls = self.runtime_calls.clone();
        if self.makes_template
            && RuntimeCallable::ROOTED_OBJECT_METHODS
                .iter()
                .any(|(_, entry)| calls.contains(entry))
        {
            let maker = crate::flow::extent::SyntaxEntry::Template.symbol();
            calls.extend(RuntimeCallable::reduction_of(maker).map(|row| row.entry));
        }
        calls
    }

    /// Admit the importer entries that a new fact lets the program reach.
    pub(super) fn reach_importers(&mut self) {
        if self.importer_reach.computed {
            for module in std::mem::take(&mut self.importer_reach.unknown_modules) {
                self.importer_reach.read_every_name(&module);
            }
        }
        for row in molt_codegen_abi::RuntimeCallable::IMPORTERS {
            if self.importer_reach.has(row)
                && (row.members.is_empty() || self.withheld.remove(&row.entry))
            {
                self.runtime_calls.insert(row.entry);
            }
        }
    }

    /// Select a member of a runtime entry; `None` is an unproved name. A
    /// pinned function has its name, module and docstring. Any other member
    /// of it needs its body. A member of an object method carries the method.
    /// Functions and methods define only `__x__` members. Any other member is
    /// a value that the program stored, and a store carries its own value.
    pub(super) fn select_runtime(
        &mut self,
        entry: molt_codegen_abi::RuntimeCallable,
        name: Option<Symbol>,
        target: Value,
    ) {
        if name.is_some_and(|name| !crate::namespace_summary::is_dunder(self.names.get(name))) {
            return;
        }
        if matches!(
            name,
            Some(
                sym::DUNDER_NAME
                    | sym::DUNDER_QUALNAME
                    | sym::DUNDER_MODULE
                    | sym::DUNDER_DOC
                    | sym::DUNDER_CLASS
            )
        ) {
            return;
        }
        if molt_codegen_abi::RuntimeCallable::IMPORTERS
            .iter()
            .any(|row| row.entry == entry)
        {
            self.call_runtime(entry);
        } else {
            self.flow.produce(target, Origin::Runtime(entry));
        }
    }

    /// One use reaches a namespace that can hold runtime entries. A read
    /// carries the entries it can yield and demands none of them. A use the
    /// flow does not follow demands all of them.
    pub(super) fn read_namespace(&mut self, view: NamespaceView, usage: Use) {
        match usage {
            Use::Element(read) => {
                let (module, body, row) = &self.elements[read];
                let element = &body.elements[*row];
                let target = Value::Source(*module, element.source);
                let entries = match view {
                    NamespaceView::Mapping => element.protocol == ElementProtocol::Subscript,
                    NamespaceView::Contents => true,
                    NamespaceView::Method | NamespaceView::Lookup | NamespaceView::Getter => false,
                };
                if !entries {
                    return;
                }
                // A set that rests on a graph fact can lose it, so only an
                // unconditional set excludes a name.
                let keys = element
                    .key
                    .as_ref()
                    .filter(|keys| keys.premises.is_unconditional());
                if let Some(keys) = keys {
                    for (name, member) in runtime_members() {
                        if keys.names.contains(name.as_str()) {
                            self.flow.produce(target, member);
                        }
                    }
                    return;
                }
                for (_, member) in runtime_members() {
                    self.flow.produce(target, member);
                }
            }
            Use::Select(select) => {
                let Selection { name, target, .. } = self.selects[select];
                if !view.defines(self.names.get(name)) {
                    return;
                }
                let lookup = matches!(view, NamespaceView::Mapping | NamespaceView::Contents)
                    && DictLookup::from_source(self.names.get(name)).is_some();
                let view = if lookup {
                    NamespaceView::Lookup
                } else {
                    NamespaceView::Method
                };
                self.flow.produce(target, Origin::Namespace(view));
            }
            Use::Invoke(site) | Use::InvokeBound(site) | Use::Dispatch(site) => {
                let row = self.sites.get_mut(site);
                if row.namespaces.contains(&view) {
                    return;
                }
                row.namespaces.push(view);
                for variant in 0..row.variants.len() {
                    self.deliver_namespace(site, variant, view);
                }
            }
            Use::Demand(demand)
                if !matches!(
                    demand.phase,
                    DemandPhase::Escape | DemandPhase::Expose | DemandPhase::OpaqueArgument
                ) => {}
            Use::Demand(_) | Use::Copied => {
                for (_, entry) in runtime_entries() {
                    self.call_runtime(entry);
                }
            }
            Use::Forward(_)
            | Use::InstanceLoss(_)
            | Use::Store(_)
            | Use::OpenMembers
            | Use::SelectInstance(_)
            | Use::CreateThrough(_)
            | Use::SelectMetaclass(_)
            | Use::SelectSuper(_)
            | Use::Base
            | Use::BuiltinsEnvironment(..) => {}
        }
    }

    /// The site's callee value is `view`: a call in `variant` yields the
    /// members its key can name.
    pub(super) fn deliver_namespace(&mut self, site: usize, variant: usize, view: NamespaceView) {
        let row = self.sites.get(site);
        let strings = &row.variant(variant).call.argument_strings;
        let key = match view {
            NamespaceView::Method => None,
            NamespaceView::Lookup => strings.first(),
            NamespaceView::Getter => strings.last(),
            NamespaceView::Mapping | NamespaceView::Contents => return,
        };
        let key = key.and_then(|key| key.as_deref());
        let target = Value::Source(row.module, row.owner);
        for (name, member) in runtime_members() {
            if key.is_none_or(|key| key == name.as_str()) {
                self.flow.produce(target, member);
            }
        }
    }

    /// The steps the runtime takes when `module`'s body completes. It calls
    /// each function from code the pass cannot follow, with known modules.
    fn complete(&mut self, members: &Members<'_, '_>, module: ModuleId, root: RuntimeRoot) {
        for step in root.completion() {
            match *step {
                CompletionStep::Load(_) => {}
                CompletionStep::Call {
                    function,
                    arguments,
                } => {
                    let name = self.names.intern(function.as_str());
                    let Some((names, _)) = members.exit_binding(module) else {
                        return;
                    };
                    let Some(binding) = self.binding(module, names, name) else {
                        continue;
                    };
                    for &source in &binding.declarations {
                        self.activate(OpenDemand {
                            module,
                            source,
                            phase: DemandPhase::Escape,
                            argument_count: None,
                            enclosing_owner: None,
                            argument_call: None,
                        });
                        let Some(declaration) = members.declarations.get(&(module, source)) else {
                            continue;
                        };
                        for (formal, argument) in declaration.positional.iter().zip(arguments) {
                            self.bind_alias(argument.name(), Value::Source(module, *formal), None);
                        }
                    }
                }
                CompletionStep::Store { name, into } => {
                    let id = self.stores.len();
                    self.stores
                        .push((self.names.intern(name.as_str()), members.root(module)));
                    let into = self.names.intern(into.name());
                    self.flow.register(Value::Registry(into), Use::Store(id));
                    self.flow.register(Value::RegistryWrite, Use::Store(id));
                }
            }
        }
    }
}
