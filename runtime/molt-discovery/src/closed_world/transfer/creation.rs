//! What creating a class through a source metaclass runs.
//!
//! `type` prepares a plain dictionary, copies it into the new class and
//! returns that class. A metaclass written in source keeps those facts when
//! it only forwards its arguments to `type.__new__`. The new class may then
//! still go to a runtime entry with a declared effect
//! (`CLASS_VALUE_READERS`). Every other form of creation stays open.

use super::*;
use crate::catalog_generated::CLASS_VALUE_READERS;
use crate::closed_world::cfg::WriteSource;
use crate::closed_world::scan::{FlowFacts, reachable_blocks};
use molt_codegen_abi::NameId;

/// What creating a subclass of one class, or a class through it, runs.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub struct SourceCreation {
    /// A metaclass written in source creates its subclasses.
    pub source_metaclass: bool,
    /// The runtime entries that creation hands the new class to.
    pub readers: IdentityMask,
    /// For a class that derives from `type` and forwards creation: the
    /// entries a class created through it goes to.
    pub metaclass: Option<IdentityMask>,
}

impl SourceCreation {
    /// The value is one or the other class.
    fn or(self, other: Self) -> Self {
        Self {
            source_metaclass: self.source_metaclass | other.source_metaclass,
            readers: self.readers | other.readers,
            metaclass: self
                .metaclass
                .zip(other.metaclass)
                .map(|(left, right)| left | right),
        }
    }
}

/// What a provider proves of the value one from-import binds.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum ImportedValue {
    Class(SourceCreation),
    /// Exactly one runtime entry of `CLASS_VALUE_READERS`.
    Entry(PythonIdentity),
}

/// Names that type creation, or an attribute access it performs, selects on
/// the metaclass. `__new__` is read here; any other one runs its own code.
const CREATION_HOOKS: [NameId; 9] = [
    NameId::DunderNew,
    NameId::DunderInit,
    NameId::DunderPrepare,
    NameId::Mro,
    NameId::DunderCall,
    NameId::DunderGetattribute,
    NameId::DunderGetattr,
    NameId::DunderSetattr,
    NameId::DunderDelattr,
];

/// Whether a store of member `name` on a metaclass changes class creation.
pub fn is_creation_hook(name: &str) -> bool {
    CREATION_HOOKS.iter().any(|hook| hook.as_str() == name)
}

/// The bindings a scope's reached statements make.
#[derive(Default)]
pub(super) struct ScopeWrites {
    names: HashMap<LocalSymbol, Vec<WriteSource>>,
    /// The star imports, whose names their providers decide.
    stars: Vec<SourceKey>,
}

/// The questions of one scope that wait for their own answer.
#[derive(Clone, Default)]
pub(super) struct Solving {
    writes: bool,
    names: HashSet<LocalSymbol>,
}

impl Solving {
    fn idle(&self) -> bool {
        !self.writes && self.names.is_empty()
    }
}

struct ScopeFlow<'e, 'a, 'r> {
    evaluator: &'e mut Evaluator<'a>,
    results: &'r mut Results,
}

impl FlowFacts for ScopeFlow<'_, '_, '_> {
    fn test_truth(&mut self, test: NodeId) -> Option<bool> {
        let fact = self.evaluator.expression(self.results, test);
        self.results.get(fact.result).truth
    }

    fn suite_succeeded(&self, handler: BlockId) -> bool {
        self.evaluator.scope == ScopeId::MODULE && self.evaluator.callback.import_succeeded(handler)
    }
}

impl<'a> Evaluator<'a> {
    /// What the creation at a class statement hands its class to, when the
    /// body's namespace is a plain dictionary that only `type.__new__`
    /// receives. `None` when a header value may prepare another mapping or
    /// take the namespace.
    pub(super) fn class_preparation(
        &mut self,
        results: &mut Results,
        definition: NodeId,
    ) -> Option<SourceCreation> {
        let Node::ClassDef {
            bases, keywords, ..
        } = self.tree.node(definition)
        else {
            return None;
        };
        let (bases, keywords) = (bases.clone(), keywords.clone());
        let object = PythonIdentity::BUILTIN_OBJECT.mask();
        let mut native_root = bases.is_empty();
        if let [base] = bases.as_slice()
            && !matches!(self.tree.node(*base), Node::Starred { .. })
        {
            native_root = self.expression(results, *base).identities == object;
        }
        if self.policy.native_class_preparation
            && self.scope_is_stable()
            && native_root
            && keywords.is_empty()
        {
            return Some(SourceCreation::default());
        }
        if !self.builder_exact(definition) {
            return None;
        }
        let mut creation = SourceCreation::default();
        for base in bases {
            if matches!(self.tree.node(base), Node::Starred { .. }) {
                return None;
            }
            let fact = self.expression(results, base);
            let native = results.get(fact.result).class_call_proofs
                & crate::facts::result::NATIVE_CLASS
                != 0;
            if fact.identities != object && !native {
                creation = creation.or(self.header_class(results, base)?);
            }
        }
        // The winning metaclass is the explicit one or a base's. Each has
        // the plain preparation, and the readers join over all of them.
        match keywords.as_slice() {
            [] => {}
            &[keyword] => {
                let Node::Keyword {
                    arg: Some(name),
                    value,
                } = self.tree.node(keyword)
                else {
                    return None;
                };
                if NameId::from_bytes(name.as_bytes()) != Some(NameId::Metaclass) {
                    return None;
                }
                let value = *value;
                if self.expression(results, value).identities != PythonIdentity::BUILTIN_TYPE.mask()
                {
                    creation.readers |= self.header_class(results, value)?.metaclass?;
                    creation.source_metaclass = true;
                }
            }
            _ => return None,
        }
        creation.metaclass = None;
        Some(creation)
    }

    /// The class a header name reads, when every value it may hold is one.
    fn header_class(&mut self, results: &mut Results, operand: NodeId) -> Option<SourceCreation> {
        if !matches!(self.tree.node(operand), Node::Name { .. }) {
            return None;
        }
        let (at, var, value) = self.reads.get(&operand).copied()?;
        let (fact, result) = self.name_read(results, at, var, value);
        if fact.invalidated {
            return None;
        }
        if fact.identities == PythonIdentity::BUILTIN_TYPE.mask() {
            return Some(SourceCreation {
                metaclass: Some(IdentityMask::EMPTY),
                ..SourceCreation::default()
            });
        }
        // Unknown values join without an origin of their own. Without the
        // exact identity, only the writes of the scope that binds the name
        // say that none exists.
        let exact = fact.identities == PythonIdentity::USER_CLASS.mask();
        if !exact && self.binds_here(var) {
            return self.bound_class(results, var.name);
        }
        let allowed = PythonIdentity::USER_CLASS.mask() | OTHER_IDENTITY | UNBOUND_IDENTITY;
        // A cut child (HF-1042) unions the origins of nested contents; its
        // origins are a may-set and never name the value itself.
        if !(fact.identities & !allowed).is_empty()
            || !fact
                .identities
                .intersects(PythonIdentity::USER_CLASS.mask())
            || results.get(result).cut
        {
            return None;
        }
        let origins = results.keys(results.get(result).source_origins).to_vec();
        let [origin] = origins.as_slice() else {
            return None;
        };
        let class = self.tree.walk(Tree::ROOT).into_iter().find(|&node| {
            matches!(self.tree.node(node), Node::ClassDef { .. })
                && self.tree.source_key(node) == *origin
        })?;
        self.created_class(results, class)
    }

    /// `_plain_class_value`: a name that reads a class whose metaclass is
    /// `type`.
    pub(super) fn plain_class_value(&mut self, results: &mut Results, operand: NodeId) -> bool {
        self.header_class(results, operand)
            .is_some_and(|class| !class.source_metaclass)
    }

    /// Whether this scope's own statements write `var`.
    fn binds_here(&self, var: Var) -> bool {
        match var.storage {
            Storage::Global => self.scope == ScopeId::MODULE,
            Storage::Cell(_) => false,
            _ => true,
        }
    }

    /// The join of the classes this scope binds to `name`.
    fn bound_class(&mut self, results: &mut Results, name: LocalSymbol) -> Option<SourceCreation> {
        // Settle the bindings first, so that they are kept.
        self.scope_writes(results)?;
        if !self.solving.names.insert(name) {
            return None;
        }
        let class = self.join_bound_classes(results, name);
        self.solving.names.remove(&name);
        class
    }

    fn join_bound_classes(
        &mut self,
        results: &mut Results,
        name: LocalSymbol,
    ) -> Option<SourceCreation> {
        let writes = self.bindings_of(results, name)?;
        let mut joined: Option<SourceCreation> = None;
        for write in writes {
            let class = match write {
                WriteSource::Definition(node)
                    if matches!(self.tree.node(node), Node::ClassDef { .. }) =>
                {
                    self.created_class(results, node)?
                }
                WriteSource::Import(alias) => {
                    match self.callback.imported(self.tree.source_key(alias))? {
                        ImportedValue::Class(class) => class,
                        ImportedValue::Entry(_) => return None,
                    }
                }
                WriteSource::Value(value)
                    if self.expression(results, value).identities
                        == PythonIdentity::BUILTIN_OBJECT.mask() =>
                {
                    SourceCreation::default()
                }
                _ => return None,
            };
            joined = Some(joined.map_or(class, |known| known.or(class)));
        }
        joined
    }

    /// The bindings of `name` in this scope, unless a star import may write
    /// it or none exists.
    fn bindings_of(
        &mut self,
        results: &mut Results,
        name: LocalSymbol,
    ) -> Option<Vec<WriteSource>> {
        let writes = self.scope_writes(results)?;
        if self.star_binds(&writes, name) {
            return None;
        }
        writes.names.get(&name).cloned()
    }

    fn star_binds(&self, writes: &ScopeWrites, name: LocalSymbol) -> bool {
        writes
            .stars
            .iter()
            .any(|&star| self.callback.star_writes(star, name, &self.table.names))
    }

    /// The bindings this scope's reached statements make. `None` while a
    /// test that decides which statements those are asks for them.
    fn scope_writes(&mut self, results: &mut Results) -> Option<std::sync::Arc<ScopeWrites>> {
        if let Some(writes) = &self.writes {
            return Some(writes.clone());
        }
        if std::mem::replace(&mut self.solving.writes, true) {
            return None;
        }
        let cfg = self.table.graphs[self.scope.index()].cfg();
        let reached = reachable_blocks(
            cfg,
            &mut ScopeFlow {
                evaluator: self,
                results,
            },
        );
        self.solving.writes = false;
        let mut writes = ScopeWrites::default();
        for (block, live) in cfg.blocks.iter().zip(reached) {
            for event in block.events.iter().filter(|_| live) {
                match event {
                    Event::Write { var, source, .. } if source.binds() => {
                        writes.names.entry(var.name).or_default().push(*source);
                    }
                    Event::Effect { node, .. }
                        if matches!(self.tree.node(*node),
                            Node::Alias { name, .. } if &**name == "*") =>
                    {
                        writes.stars.push(self.tree.source_key(*node));
                    }
                    _ => {}
                }
            }
        }
        let writes = std::sync::Arc::new(writes);
        if self.classes_final && self.solving.idle() {
            self.writes = Some(writes.clone());
        }
        Some(writes)
    }

    /// The creation facts of a class statement of this or an enclosing scope.
    fn created_class(
        &mut self,
        results: &mut Results,
        definition: NodeId,
    ) -> Option<SourceCreation> {
        if self.define_event(definition).is_some() {
            self.class_creation_facts(results, definition)
        } else {
            self.source_classes.get(&definition).copied().flatten()
        }
    }

    /// `PythonSourceClass.plain_metaclass`: plain preparation, the exact
    /// builder and no decorators, and what a class created through this one
    /// runs.
    pub(super) fn class_creation_facts(
        &mut self,
        results: &mut Results,
        definition: NodeId,
    ) -> Option<SourceCreation> {
        if let Some(&known) = self.creations.get(&definition) {
            return known;
        }
        // A header that names its own class in a loop proves nothing.
        self.creations.insert(definition, None);
        let creation = self.solve_creation(results, definition);
        if self.classes_final && self.solving.idle() {
            self.creations.insert(definition, creation);
        } else {
            self.creations.remove(&definition);
        }
        creation
    }

    fn solve_creation(
        &mut self,
        results: &mut Results,
        definition: NodeId,
    ) -> Option<SourceCreation> {
        let Node::ClassDef { decorator_list, .. } = self.tree.node(definition) else {
            return None;
        };
        if !decorator_list.is_empty() || !self.builder_exact(definition) {
            return None;
        }
        let mut creation = self.class_preparation(results, definition)?;
        if !creation.source_metaclass {
            creation.metaclass = self.metaclass_readers(results, definition);
        }
        Some(creation)
    }

    /// The entries a class created through this one goes to, when the class
    /// derives from `type`, its own metaclass is `type`, and creation does
    /// no more than forward to `type.__new__`.
    fn metaclass_readers(
        &mut self,
        results: &mut Results,
        definition: NodeId,
    ) -> Option<IdentityMask> {
        let Node::ClassDef {
            bases, keywords, ..
        } = self.tree.node(definition)
        else {
            return None;
        };
        if self.scope != ScopeId::MODULE || bases.is_empty() || !keywords.is_empty() {
            return None;
        }
        let mut readers = IdentityMask::EMPTY;
        for base in bases.clone() {
            readers |= if self.expression(results, base).identities
                == PythonIdentity::BUILTIN_TYPE.mask()
            {
                IdentityMask::EMPTY
            } else {
                self.header_class(results, base)?.metaclass?
            };
        }
        let source = self.tree.source_key(definition);
        let scope = self.table.scopes.scope_of(definition)?;
        if self.callback.creation_hook_replaced(source) || !self.namespace_is_closed(scope) {
            return None;
        }
        let bound = &self.table.scopes.scope(scope).declarations.bound;
        let own = |hook: &NameId| bound.contains(hook.as_str());
        if CREATION_HOOKS[1..].iter().any(own) {
            return None;
        }
        if own(&NameId::DunderNew) {
            readers |= self.forwarded_creation(results, scope)?;
        }
        Some(readers)
    }

    /// Whether only the body's own statements bind names in a class
    /// namespace: no effect can run in it, or none can reach its mapping.
    fn namespace_is_closed(&self, scope: ScopeId) -> bool {
        let effects = self.table.graphs[scope.index()]
            .cfg()
            .blocks
            .iter()
            .flat_map(|block| &block.events)
            .any(|event| matches!(event, Event::Effect { .. }));
        !effects
            || (!self.scope_reflects_namespace(scope)
                && self.policy.target_minor >= 13
                && !self.callback.writes_frame_locals())
    }

    /// Read `__new__` in a class body: `super().__new__` gets the function's
    /// own four parameters, nothing else gets the namespace, and every
    /// return gives the class that call created. The class goes to no code
    /// but a runtime entry that declares what it reads.
    fn forwarded_creation(
        &mut self,
        results: &mut Results,
        class: ScopeId,
    ) -> Option<IdentityMask> {
        let symbol = self.table.names.find(NameId::DunderNew.as_str())?;
        let mut constructors = self.table.graphs[class.index()]
            .cfg()
            .blocks
            .iter()
            .flat_map(|block| &block.events)
            .filter_map(|event| match event {
                Event::Write { var, source, .. } if var.name == symbol && source.binds() => {
                    Some(*source)
                }
                _ => None,
            });
        let (Some(WriteSource::Definition(function)), None) =
            (constructors.next(), constructors.next())
        else {
            return None;
        };
        let Node::FunctionDef {
            is_async: false,
            args,
            body,
            decorator_list,
            ..
        } = self.tree.node(function)
        else {
            return None;
        };
        let Node::Arguments {
            posonlyargs,
            args,
            vararg: None,
            kwarg,
            ..
        } = self.tree.node(*args)
        else {
            return None;
        };
        if !decorator_list.is_empty()
            || !matches!(self.tree.node(*body.last()?), Node::Return { .. })
        {
            return None;
        }
        let parameter = |&node: &NodeId| match self.tree.node(node) {
            Node::Arg { arg, .. } => self.table.names.find(arg),
            _ => None,
        };
        let parameters: Vec<LocalSymbol> = posonlyargs
            .iter()
            .chain(args)
            .map(parameter)
            .collect::<Option<_>>()?;
        let namespace = *<&[LocalSymbol; 4]>::try_from(parameters.as_slice())
            .ok()?
            .last()?;
        let kwarg = kwarg.as_ref().and_then(parameter);
        let scope = self.table.scopes.scope_of(function)?;
        let named = |node: NodeId| match self.tree.node(node) {
            Node::Name { id, ctx: Ctx::Load } => self.table.names.find(id),
            _ => None,
        };
        let creates = |node: NodeId| {
            let Node::Call {
                func,
                args,
                keywords,
            } = self.tree.node(node)
            else {
                return false;
            };
            let Node::Attribute { value, attr, .. } = self.tree.node(*func) else {
                return false;
            };
            let Node::Call {
                func: owner,
                args: none,
                keywords: no_keywords,
            } = self.tree.node(*value)
            else {
                return false;
            };
            let (Node::Name { id, .. }, [], []) = (
                self.tree.node(*owner),
                none.as_slice(),
                no_keywords.as_slice(),
            ) else {
                return false;
            };
            molt_python_identity::builtin_identity(id)
                .is_some_and(|(identity, _)| identity == PythonIdentity::BUILTIN_SUPER)
                && NameId::from_bytes(attr.as_bytes()) == Some(NameId::DunderNew)
                && args
                    .iter()
                    .map(|&arg| named(arg))
                    .eq(parameters.iter().copied().map(Some))
                && keywords.iter().all(|&keyword| {
                    matches!(self.tree.node(keyword),
                        Node::Keyword { arg: None, value }
                            if kwarg.is_some() && named(*value) == kwarg)
                })
        };
        // The parameters keep the caller's values, and one local at most
        // holds the created class.
        let mut created = HashSet::new();
        for event in self.table.graphs[scope.index()]
            .cfg()
            .blocks
            .iter()
            .flat_map(|block| &block.events)
        {
            match event {
                Event::Write {
                    var,
                    source: WriteSource::Parameter(_),
                    ..
                } if parameters.contains(&var.name) => {}
                Event::Write { var, .. } | Event::Delete { var, .. }
                    if parameters.contains(&var.name) =>
                {
                    return None;
                }
                Event::Write {
                    var,
                    source: WriteSource::Value(value),
                    ..
                } if creates(*value) => {
                    created.insert(var.name);
                }
                _ => {}
            }
        }
        for event in self.table.graphs[scope.index()]
            .cfg()
            .blocks
            .iter()
            .flat_map(|block| &block.events)
        {
            if let Event::Write { var, source, .. } = event
                && created.contains(&var.name)
                && !matches!(source, WriteSource::Value(value) if creates(*value))
            {
                return None;
            }
        }
        let mut entries = Vec::new();
        for node in self.tree.walk(function) {
            let parent = self.tree.parent(node);
            match self.tree.node(node) {
                Node::Nonlocal { .. }
                | Node::Global { .. }
                | Node::Yield { .. }
                | Node::YieldFrom { .. }
                | Node::Await { .. } => return None,
                Node::Return { value } if self.table.owner(node) == scope => {
                    let value = (*value)?;
                    if !creates(value) && !named(value).is_some_and(|name| created.contains(&name))
                    {
                        return None;
                    }
                }
                Node::Name { id, .. } => {
                    let name = self.table.names.find(id);
                    if name == Some(namespace) {
                        if !parent.is_some_and(creates) {
                            return None;
                        }
                    } else if name.is_some_and(|name| created.contains(&name))
                        && named(node).is_some()
                    {
                        match parent.map(|parent| self.tree.node(parent)) {
                            Some(Node::Return { .. }) if self.table.owner(node) == scope => {}
                            Some(Node::Call {
                                func,
                                args,
                                keywords,
                            }) if args.as_slice() == [node]
                                && keywords.is_empty()
                                && !self
                                    .table
                                    .scopes
                                    .binds(scope, named_text(self.tree, *func)?) =>
                            {
                                entries.push(named(*func)?);
                            }
                            _ => return None,
                        }
                    }
                }
                _ => {}
            }
        }
        // The function runs after its definition, so the graph's writes and
        // the module's later ones count too.
        let guard = PythonMember::BUILTINS_SUPER.mask();
        self.callback.observe_members(guard);
        if self.builtins_rebindable
            || (self.policy.entry_invalid_members | self.policy.callback_member_writes)
                .intersects(guard)
            || self.module_may_bind(results, "super")
        {
            return None;
        }
        let mut readers = IdentityMask::EMPTY;
        for entry in entries {
            readers |= self.bound_entry(results, entry)?;
        }
        Some(readers)
    }

    /// Whether this module, or code that writes its namespace, may bind a
    /// builtin's name.
    fn module_may_bind(&mut self, results: &mut Results, builtin: &str) -> bool {
        match self.table.names.find(builtin) {
            Some(name) => {
                let Some(writes) = self.scope_writes(results) else {
                    return true;
                };
                self.callback.admits(name)
                    || writes.names.contains_key(&name)
                    || self.star_binds(&writes, name)
            }
            None => self.callback.is_unrestricted(),
        }
    }

    /// The class value reader that every write of a module name binds.
    fn bound_entry(&mut self, results: &mut Results, name: LocalSymbol) -> Option<IdentityMask> {
        if self.callback.admits(name) {
            return None;
        }
        let writes = self.bindings_of(results, name)?;
        let mut joined = IdentityMask::EMPTY;
        for write in writes {
            let identity = match write {
                WriteSource::Import(alias) => {
                    match self.callback.imported(self.tree.source_key(alias))? {
                        ImportedValue::Entry(identity) => identity.mask(),
                        ImportedValue::Class(_) => return None,
                    }
                }
                WriteSource::Value(value) => self.expression(results, value).identities,
                _ => return None,
            };
            if !CLASS_VALUE_READERS
                .iter()
                .any(|(reader, _)| reader.mask() == identity)
            {
                return None;
            }
            joined |= identity;
        }
        Some(joined)
    }

    /// Each module global that can only hold a class with known creation.
    pub(super) fn exported_classes(
        &mut self,
        results: &mut Results,
    ) -> Vec<(Box<str>, SourceCreation)> {
        let Some(writes) = self.scope_writes(results) else {
            return Vec::new();
        };
        let mut names: Vec<LocalSymbol> = writes.names.keys().copied().collect();
        names.sort_by_key(|name| name.index());
        let mut classes = Vec::new();
        for name in names {
            if let Some(class) = self.bound_class(results, name)
                && !self.callback.admits(name)
            {
                classes.push((self.table.names.get(name).into(), class));
            }
        }
        classes
    }

    /// The reads that creation through a source metaclass makes of the
    /// namespace values: one named attribute of each, and nothing else.
    pub(super) fn creation_reads(
        &mut self,
        results: &mut Results,
        definition: NodeId,
        readers: IdentityMask,
        values: &[ResultId],
    ) -> Vec<Deferred> {
        use crate::effects_generated::{
            PYTHON_EFFECT_INVOKES_DESCRIPTOR as INVOKES_DESCRIPTOR, PYTHON_EFFECT_RAISES as RAISES,
            PYTHON_EFFECT_READS_OBJECT_STATE as READS_OBJECT_STATE,
        };
        let mut refs = Vec::new();
        let site = SourceKey {
            kind: SourceKind::CallAttribute,
            ..self.tree.source_key(definition)
        };
        for (reader, member) in CLASS_VALUE_READERS {
            if !readers.intersects(reader.mask()) {
                continue;
            }
            for &value in values {
                let owners = results.keys(results.get(value).source_origins).to_vec();
                publish_attribute(&mut self.attributes, site, member, &owners);
                refs.extend(attribute_dispatch(
                    results,
                    value,
                    READS_OBJECT_STATE | INVOKES_DESCRIPTOR | RAISES,
                ));
            }
            refs.push(Deferred {
                source: site,
                phase: DemandPhase::Read,
                argument_call: None,
            });
        }
        refs
    }
}

fn named_text(tree: &Tree, node: NodeId) -> Option<&str> {
    match tree.node(node) {
        Node::Name { id, .. } => Some(id),
        _ => None,
    }
}
