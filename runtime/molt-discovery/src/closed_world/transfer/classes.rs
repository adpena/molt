//! Class and definition results: class creation, function wrappers and
//! function results.

use super::*;

impl<'a> Evaluator<'a> {
    /// The class object a class statement creates (`_exec_stmt`'s
    /// `ClassDef` case): its own source, the code calling it may run (its
    /// constructors and class body, `class`), what its namespace exposes,
    /// the attribute hooks of the class and its instances, and the default
    /// constructor and `__init_subclass__` proofs of a plain creation. A
    /// creation that is not plain records what it may run at the
    /// statement.
    pub(super) fn class_result(
        &mut self,
        results: &mut Results,
        definition: NodeId,
    ) -> (ResultId, Vec<Deferred>, bool) {
        let mut records = Vec::new();
        use crate::facts::result::{DEFAULT_CONSTRUCTOR, DEFAULT_INIT_SUBCLASS, NATIVE_CLASS};
        let Node::ClassDef {
            bases,
            keywords,
            decorator_list,
            ..
        } = self.tree.node(definition)
        else {
            return (results.unknown, records, false);
        };
        let (bases, keywords, decorated) =
            (bases.clone(), keywords.clone(), !decorator_list.is_empty());
        let key = self.tree.source_key(definition);
        let escape = |source: SourceKey| Deferred {
            source,
            phase: DemandPhase::Escape,
            argument_call: None,
        };
        let mut arguments: Vec<ResultId> = Vec::with_capacity(bases.len() + keywords.len());
        let mut base_identities = Vec::with_capacity(bases.len());
        for &base in &bases {
            let fact = self.expression(results, base);
            arguments.push(fact.result);
            base_identities.push(fact.identities);
        }
        for &keyword in &keywords {
            if let Node::Keyword { value, .. } = self.tree.node(keyword) {
                let value = *value;
                arguments.push(self.expression(results, value).result);
            }
        }
        let object = PythonIdentity::BUILTIN_OBJECT.mask();
        let native_root = bases.is_empty() || (bases.len() == 1 && base_identities[0] == object);
        let creation = self.class_preparation(results, definition);
        let plain_preparation = creation.is_some();
        // A source metaclass may add its own constructor and attributes.
        let source_metaclass = creation.is_some_and(|creation| creation.source_metaclass);
        let mut default_init_subclass = plain_preparation
            && !source_metaclass
            && arguments
                .iter()
                .zip(
                    base_identities
                        .iter()
                        .map(Some)
                        .chain(std::iter::repeat(None)),
                )
                .all(|(&argument, identities)| {
                    identities == Some(&object)
                        || results.get(argument).class_call_proofs
                            & (DEFAULT_INIT_SUBCLASS | NATIVE_CLASS)
                            != 0
                });
        let argument_data: Vec<crate::facts::result::ResultData> = arguments
            .iter()
            .map(|&argument| results.get(argument).clone())
            .collect();
        if !plain_preparation {
            // `__mro_entries__`, metaclass selection and `__prepare__` run
            // before the body and may receive every argument.
            let mut refs = Vec::new();
            for data in &argument_data {
                refs.extend(
                    results
                        .keys(data.exposed_source_origins)
                        .iter()
                        .map(|&source| escape(source)),
                );
                refs.extend(
                    results
                        .deferred_set(data.exposed_deferred)
                        .iter()
                        .map(|reference| escape(reference.source)),
                );
            }
            records.extend(refs);
        }
        // Creation calls the explicit metaclass. A base's metaclass was
        // called when the base was created.
        for data in argument_data[bases.len()..]
            .iter()
            .filter(|_| source_metaclass)
        {
            records.extend(
                results
                    .keys(data.source_origins)
                    .iter()
                    .map(|&source| Deferred {
                        source,
                        phase: DemandPhase::Call,
                        argument_call: None,
                    }),
            );
        }
        let base_origins: Vec<SourceKey> = argument_data[..bases.len()]
            .iter()
            .flat_map(|data| results.keys(data.source_origins).iter().copied())
            .collect();
        // A base with no source origin other than `object` may supply
        // members the facts cannot name.
        let unknown_base = base_identities
            .iter()
            .zip(&argument_data)
            .any(|(identities, data)| {
                *identities != object && data.source_origins == results.empty_keys
            });
        // The explicit metaclass: a class attribute missing from the class
        // and its bases is looked up on it (`type.__getattribute__`).
        let metaclass: Vec<SourceKey> = keywords
            .iter()
            .zip(&argument_data[bases.len()..])
            .filter(|(keyword, _)| {
                matches!(
                    self.tree.node(**keyword),
                    Node::Keyword { arg: Some(name), .. } if &**name == "metaclass"
                )
            })
            .flat_map(|(_, data)| results.keys(data.source_origins).iter().copied())
            .collect();
        let Some(mut body) = self.class_body(results, definition) else {
            self.record_class(definition, base_origins, metaclass, Vec::new(), true, false);
            return (results.unknown, records, false);
        };
        let class_scope = body.scope;
        if !native_root {
            // A body callback may install `__init_subclass__` on a base.
            let mut body_effects = NO_EFFECTS;
            for node in self.tree.walk(definition) {
                if self.table.owner(node) == class_scope && self.tree.node(node).is_expr() {
                    body_effects |= body.expression(results, node).effects;
                }
            }
            default_init_subclass &= body_effects & effects::CALLEE_ELISION_FORBIDDEN_EFFECTS == 0;
        }
        // The namespace where the body falls off its end.
        let ssa = self.table.graphs[class_scope.index()].ssa();
        let exits: Vec<(Box<str>, ValueId)> = ssa
            .exits
            .iter()
            .filter(|(var, _)| ssa.var(*var).storage == Storage::ClassNamespace)
            .map(|&(var, value)| (Box::from(self.table.names.get(ssa.var(var).name)), value))
            .collect();
        let mut namespace: Vec<(Box<str>, Resolution)> = Vec::new();
        for (name, value) in exits {
            let mut resolution = body.resolve(results, value);
            if !resolution.clean {
                // A callback since the store may have replaced the entry
                // (`_BindingResolution.public`): the namespace holds the
                // value or anything, without value facts.
                resolution.identities |= OTHER_IDENTITY;
                resolution.result = results.without_value_facts(resolution.result);
            }
            if resolution.identities != UNBOUND_IDENTITY && !resolution.identities.is_empty() {
                namespace.push((name, resolution));
            }
        }
        let members = namespace
            .iter()
            .map(|(name, resolution)| {
                let origins = results
                    .keys(results.get(resolution.result).source_origins)
                    .to_vec();
                let runs_nothing = !resolution.identities.intersects(OTHER_IDENTITY);
                let known = !origins.is_empty() || runs_nothing;
                (name.clone(), known.then_some(origins))
            })
            .collect();
        let nested = std::mem::take(&mut body.classes);
        self.classes.extend(nested);
        let open = unknown_base || decorated || body.dynamic_namespace;
        // The preparation proof names each base's class.
        let known_constructor = plain_preparation && !decorated && !body.dynamic_namespace;
        if let Some(creation) = creation {
            let values: Vec<ResultId> = namespace
                .iter()
                .map(|(_, resolution)| resolution.result)
                .collect();
            records.extend(self.creation_reads(results, definition, creation.readers, &values));
        }
        self.record_class(
            definition,
            base_origins,
            metaclass,
            members,
            open,
            known_constructor,
        );
        let held = PythonIdentity::INERT_VALUE.mask()
            | PythonIdentity::STATIC_FALSE.mask()
            | PythonIdentity::USER_FUNCTION.mask()
            | PythonIdentity::RETAINED_CALLABLE_WRAPPER.mask();
        let plain_creation = default_init_subclass
            && !source_metaclass
            && !decorated
            && !body.dynamic_namespace
            && namespace.iter().all(|(_, resolution)| {
                let identities = resolution.identities;
                identities == UNBOUND_IDENTITY
                    || (identities.count() == 1 && identities.intersects(held))
            });
        let lookup = |name: &str| {
            namespace
                .iter()
                .find(|(bound, _)| &**bound == name)
                .map(|(_, resolution)| *resolution)
        };
        // type_new calls __set_name__ only on entries of the new
        // namespace. Bases remain visible when the class escapes, and
        // contribute lookup hooks without replaying descriptor creation.
        let mut namespace_refs: Vec<Deferred> = Vec::new();
        for (_, resolution) in &namespace {
            namespace_refs.extend(
                results
                    .deferred_set(results.get(resolution.result).exposed_deferred)
                    .iter()
                    .copied(),
            );
        }
        namespace_refs.extend(body.class_escapes.iter().copied());
        // A stored function binds through Python's inert descriptor; any
        // other namespace object may have `__get__` and `__set_name__`.
        let function_like =
            PythonIdentity::USER_FUNCTION.mask() | PythonIdentity::RETAINED_CALLABLE_WRAPPER.mask();
        let descriptors: Vec<ResultId> = namespace
            .iter()
            .filter(|(_, resolution)| {
                !results.get(resolution.result).deferred_complete
                    || !resolution.identities.intersects(function_like)
            })
            .map(|(_, resolution)| resolution.result)
            .collect();
        let mut descriptor_refs: Vec<Deferred> = Vec::new();
        for &descriptor in &descriptors {
            descriptor_refs.extend(
                results
                    .deferred_set(results.get(descriptor).exposed_deferred)
                    .iter()
                    .map(|reference| escape(reference.source)),
            );
        }
        descriptor_refs.extend(
            namespace_refs
                .iter()
                .filter(|reference| {
                    !matches!(reference.phase, DemandPhase::Call | DemandPhase::Factory)
                })
                .map(|reference| escape(reference.source)),
        );
        let descriptor_refs = crate::closed_world::deferred::sorted(descriptor_refs);
        let unknown_descriptor = descriptors.iter().any(|&descriptor| {
            let data = results.get(descriptor);
            data.kind == crate::facts::result::Kind::Unknown && !data.deferred_complete
        });
        let inherited: Vec<Option<crate::facts::result::DeferredSet>> = argument_data
            .iter()
            .map(|data| data.instance_attribute_hooks)
            .collect();
        let hooks_known = !source_metaclass
            && !decorated
            && !unknown_descriptor
            && inherited.iter().all(Option::is_some);
        // An instance load of a property member runs the property's `__get__`,
        // which calls its getter (the demands turn this descriptor phase
        // into the getter's call).
        let property_getters: Vec<Deferred> = namespace
            .iter()
            .flat_map(|(_, resolution)| {
                results
                    .keys(results.get(resolution.result).source_origins)
                    .to_vec()
            })
            .filter(|origin| {
                body.elements
                    .get(origin)
                    .is_some_and(|element| element.protocol == ElementProtocol::Property)
            })
            .map(|source| Deferred {
                source,
                phase: DemandPhase::Descriptor,
                argument_call: None,
            })
            .collect();
        let (class_hooks, instance_hooks) = if hooks_known {
            let mut class = descriptor_refs.clone();
            for data in &argument_data {
                if let Some(hooks) = data.attribute_hooks {
                    class.extend(results.deferred_set(hooks).iter().copied());
                }
            }
            let mut instance = descriptor_refs.clone();
            instance.extend(property_getters);
            for hooks in inherited.into_iter().flatten() {
                instance.extend(results.deferred_set(hooks).iter().copied());
            }
            for name in ["__getattribute__", "__getattr__"] {
                if let Some(resolution) = lookup(name) {
                    instance.extend(
                        results
                            .deferred_set(results.get(resolution.result).deferred)
                            .iter()
                            .copied(),
                    );
                }
            }
            let instance = crate::closed_world::deferred::sorted(instance);
            (
                argument_data
                    .iter()
                    .all(|data| data.attribute_hooks.is_some())
                    .then(|| results.intern_deferred(crate::closed_world::deferred::sorted(class))),
                Some(results.intern_deferred(instance)),
            )
        } else {
            (None, None)
        };
        if !plain_creation {
            // Creation may run descriptor `__set_name__` hooks and an
            // inherited `__init_subclass__`.
            let mut refs = descriptor_refs.clone();
            if plain_preparation && !default_init_subclass {
                refs.push(Deferred {
                    source: key,
                    phase: DemandPhase::InitSubclass,
                    argument_call: None,
                });
            }
            records.extend(refs);
        }
        let mut constructors: Vec<Deferred> = Vec::new();
        for name in ["__new__", "__init__"] {
            if let Some(resolution) = lookup(name) {
                constructors.extend(
                    results
                        .deferred_set(results.get(resolution.result).deferred)
                        .iter()
                        .copied(),
                );
            }
        }
        for data in &argument_data {
            constructors.extend(results.deferred_set(data.deferred).iter().copied());
        }
        if body.dynamic_namespace {
            // A custom preparation mapping can replace constructor bindings.
            constructors.push(escape(key));
        }
        let mut class_call_proofs = 0;
        if plain_creation {
            // A native base other than `object` has its own constructor.
            let native_base = argument_data
                .iter()
                .any(|data| data.class_call_proofs & NATIVE_CLASS != 0);
            if constructors.is_empty() && !native_base {
                class_call_proofs |= DEFAULT_CONSTRUCTOR;
            }
            if lookup("__init_subclass__").is_none() {
                class_call_proofs |= DEFAULT_INIT_SUBCLASS;
            }
        }
        let mut deferred = constructors;
        deferred.push(Deferred {
            source: key,
            phase: DemandPhase::Class,
            argument_call: None,
        });
        let mut exposed = namespace_refs;
        for data in &argument_data {
            exposed.extend(results.deferred_set(data.exposed_deferred).iter().copied());
        }
        let exposes_module_globals = argument_data.iter().any(|data| data.exposes_module_globals)
            || namespace
                .iter()
                .any(|(_, resolution)| results.get(resolution.result).exposes_module_globals);
        let mut fields = results.fields();
        // With `type` as metaclass and no decorator the statement binds
        // exactly the class it creates; otherwise `__new__` of a metaclass or
        // a decorator may bind anything.
        fields.identities = if plain_preparation && !decorated {
            PythonIdentity::USER_CLASS.mask()
        } else {
            PythonIdentity::USER_CLASS.mask() | OTHER_IDENTITY
        };
        fields.source_origins = results.intern_keys(vec![key]);
        fields.deferred = results.intern_deferred(crate::closed_world::deferred::sorted(deferred));
        fields.exposed_deferred =
            results.intern_deferred(crate::closed_world::deferred::sorted(exposed));
        fields.exposes_module_globals = exposes_module_globals;
        fields.deferred_complete =
            !decorated && argument_data.iter().all(|data| data.deferred_complete);
        fields.attribute_hooks = class_hooks;
        fields.instance_attribute_hooks = instance_hooks;
        fields.class_call_proofs = class_call_proofs;
        (results.make(fields), records, plain_creation)
    }

    /// Record a class statement's member facts with the functions and
    /// lambdas its body defines outside any nested function: a class body,
    /// a nested class body or a comprehension may enclose them.
    fn record_class(
        &mut self,
        definition: NodeId,
        mut bases: Vec<SourceKey>,
        mut metaclass: Vec<SourceKey>,
        members: Vec<(Box<str>, Option<Vec<SourceKey>>)>,
        open: bool,
        known_constructor: bool,
    ) {
        use crate::closed_world::scope::ScopeKind;
        let scopes = &self.table.scopes;
        let Some(class_scope) = scopes.scope_of(definition) else {
            return;
        };
        let mut definitions: Vec<SourceKey> = scopes
            .nested_scopes(class_scope)
            .iter()
            .filter(|scope| {
                scope.kind == ScopeKind::Function
                    && std::iter::successors(scope.parent, |&parent| scopes.scope(parent).parent)
                        .take_while(|&parent| parent != class_scope)
                        .all(|parent| scopes.scope(parent).kind != ScopeKind::Function)
            })
            .map(|scope| self.tree.source_key(scope.node))
            .collect();
        definitions.sort();
        let mut defined: Vec<(Box<str>, SourceKey)> = scopes
            .nested_scopes(class_scope)
            .iter()
            .filter(|scope| scope.parent == Some(class_scope))
            .filter_map(|scope| match self.tree.node(scope.node) {
                Node::FunctionDef { name, .. } | Node::ClassDef { name, .. } => {
                    Some((name.clone(), self.tree.source_key(scope.node)))
                }
                _ => None,
            })
            .collect();
        defined.sort_by_key(|(_, key)| *key);
        bases.sort();
        bases.dedup();
        metaclass.sort();
        metaclass.dedup();
        let source = self.tree.source_key(definition);
        self.classes.insert(
            source,
            SourceClass {
                source,
                bases,
                metaclass,
                members,
                definitions,
                defined,
                open,
                known_constructor,
            },
        );
    }

    /// `class_result` through this scope's cache: the class body's captured
    /// bindings and the statement's arguments decide the creation.
    pub(super) fn class_creation(&mut self, results: &mut Results, definition: NodeId) -> ResultId {
        let mut captures: Vec<((NodeId, LocalSymbol), ValueId)> = self
            .captures
            .iter()
            .filter(|((node, _), _)| *node == definition)
            .map(|(key, value)| (*key, *value))
            .collect();
        captures.sort_by_key(|(_, value)| value.index());
        let captures: Vec<Resolution> = captures
            .into_iter()
            .map(|(_, value)| self.resolve(results, value))
            .collect();
        let mut operand_facts = Vec::new();
        if let Node::ClassDef {
            bases, keywords, ..
        } = self.tree.node(definition)
        {
            let operands: Vec<NodeId> = bases
                .iter()
                .copied()
                .chain(
                    keywords
                        .iter()
                        .filter_map(|&keyword| match self.tree.node(keyword) {
                            Node::Keyword { value, .. } => Some(*value),
                            _ => None,
                        }),
                )
                .collect();
            for operand in operands {
                let fact = self.expression(results, operand);
                operand_facts.push((fact.identities, fact.result));
            }
        }
        let tainted = self
            .define_event(definition)
            .is_some_and(|at| self.tainted_before(at));
        if let Some(cached) = self.class_results.get(&definition)
            && cached.captures == captures
            && cached.operands == operand_facts
            && cached.tainted == tainted
        {
            let (result, records) = (cached.result, cached.records.clone());
            self.record_operation(definition, records);
            return result;
        }
        let (result, records, plain) = self.class_result(results, definition);
        self.record_operation(definition, records.clone());
        self.class_results.insert(
            definition,
            ClassCreation {
                captures,
                operands: operand_facts,
                tainted,
                result,
                records,
                plain,
            },
        );
        result
    }

    /// `_fresh_function_wrapper_result`: a definition whose one decorator is
    /// an exact builtin that retains the function (`builtin_return_capture`:
    /// `property`, `classmethod`, `staticmethod`) binds the wrapper. The
    /// wrapper is the decorator's source; its element reads the function
    /// through the wrapper's protocol (`_record_function_wrapper`), and
    /// holding the wrapper runs nothing.
    pub(super) fn function_wrapper(
        &mut self,
        results: &mut Results,
        definition: NodeId,
        function: ResultId,
    ) -> Option<Fact> {
        if !self.inert_wrappers.contains(&definition) {
            return None;
        }
        let Node::FunctionDef { decorator_list, .. } = self.tree.node(definition) else {
            return None;
        };
        let decorator = *decorator_list.first()?;
        let constructor = self.expression(results, decorator).identities;
        let (wrapper, protocol) = PythonIdentity::ALL
            .into_iter()
            .find(|identity| identity.mask() == constructor)
            .and_then(crate::catalog_generated::builtin_return_capture)?;
        let owner = self.tree.source_key(decorator);
        Some(self.wrapper_value(results, owner, wrapper, protocol, function))
    }

    /// The wrapper `owner` creates over `held`: its element reads `held`
    /// through the wrapper's protocol, and holding it runs nothing.
    pub(super) fn wrapper_value(
        &mut self,
        results: &mut Results,
        owner: SourceKey,
        wrapper: PythonIdentity,
        protocol: ElementProtocol,
        held: ResultId,
    ) -> Fact {
        let origins = results.keys(results.get(held).source_origins).to_vec();
        let read = ElementRead {
            source: owner,
            protocol,
            key: None,
        };
        record_element(&mut self.elements, read, origins);
        let mut fields = results.fields();
        fields.identities = wrapper.mask();
        fields.source_origins = results.intern_keys(vec![owner]);
        fields.deferred_complete = true;
        fields.evaluation_required = true;
        Fact {
            effects: NO_EFFECTS,
            identities: wrapper.mask(),
            result: results.make(fields),
        }
    }

    /// The same wrapper from a call, `classmethod(X)`: it holds `X` and
    /// neither calls nor publishes it. Only a class or function statement's
    /// own value, or a native class, is known to be the whole operand; any
    /// other operand keeps the general call.
    pub(super) fn wrapper_call(
        &mut self,
        results: &mut Results,
        node: NodeId,
        wrapper: PythonIdentity,
        protocol: ElementProtocol,
        operand: Fact,
    ) -> Option<CallSemantics> {
        use crate::effects_generated::{
            PYTHON_EFFECT_ALLOCATES as ALLOCATES,
            PYTHON_EFFECT_EXECUTES_ARBITRARY_PYTHON as EXECUTES_ARBITRARY_PYTHON,
            PYTHON_EFFECT_INVOKES_DESCRIPTOR as INVOKES_DESCRIPTOR, PYTHON_EFFECT_RAISES as RAISES,
            PYTHON_EFFECT_READS_OBJECT_STATE as READS_OBJECT_STATE,
        };
        use crate::facts::result::NATIVE_CLASS;
        let data = results.get(operand.result).clone();
        let native = data.class_call_proofs & NATIVE_CLASS != 0;
        if protocol == ElementProtocol::Property {
            // An instance read calls what a property holds.
            return None;
        }
        let source = data.source_origins != results.empty_keys
            && (operand.identities == PythonIdentity::USER_CLASS.mask()
                || operand.identities == PythonIdentity::USER_FUNCTION.mask());
        if !native && !source {
            return None;
        }
        let owner = self.tree.source_key(node);
        let fact = self.wrapper_value(results, owner, wrapper, protocol, operand.result);
        // `functools_wraps` (funcobject.c) copies four attributes of the
        // operand. `type` and `function` answer them; only a `__doc__` with
        // its own `__get__` runs source, and the class creation or the store
        // that bound such an object already published it.
        let hooks = data
            .attribute_hooks
            .map(|hooks| results.deferred_set(hooks).to_vec());
        let mut effects = ALLOCATES | READS_OBJECT_STATE | RAISES;
        if !native && hooks.as_ref().is_none_or(|hooks| !hooks.is_empty()) {
            effects |= INVOKES_DESCRIPTOR | EXECUTES_ARBITRARY_PYTHON;
        }
        let mut semantics = CallSemantics::of(fact, effects);
        semantics.deferred = hooks.unwrap_or_default();
        semantics.protocol = Some(ArgumentSet::EMPTY);
        semantics.retained = ArgumentSet::ALL;
        semantics.projected = true;
        Some(semantics)
    }

    /// `_deferred_function_result`: a function object is the source of its
    /// value; calling it runs its body (a generator or coroutine function's
    /// call only creates the frame its body later resumes in), and it has
    /// no attribute hooks of its own.
    pub(super) fn function_result(
        &mut self,
        results: &mut Results,
        definition: NodeId,
    ) -> ResultId {
        let key = self.tree.source_key(definition);
        let sync = self
            .table
            .callable_declaration(self.tree, definition)
            .is_none_or(|declaration| {
                declaration.kind == crate::closed_world::scan::FunctionKind::Sync
            });
        let mut fields = results.fields();
        fields.identities = PythonIdentity::USER_FUNCTION.mask();
        fields.source_origins = results.intern_keys(vec![key]);
        fields.deferred = results.intern_deferred(vec![Deferred {
            source: key,
            phase: if sync {
                DemandPhase::Call
            } else {
                DemandPhase::Factory
            },
            argument_call: None,
        }]);
        fields.deferred_complete = true;
        fields.attribute_hooks = Some(results.intern_deferred(Vec::new()));
        results.make(fields)
    }
}
