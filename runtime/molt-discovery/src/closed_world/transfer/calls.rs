//! Call semantics: operand evaluation, the call site's dispatch and
//! its demand rows.

use super::*;
use crate::SourceKind;

impl<'a> Evaluator<'a> {
    /// `_eval_call_arguments`: evaluating a call's operands in order. A step
    /// that may publish a retained value widens the operands evaluated
    /// before it (they cross the boundary); a step that may raise retires
    /// them, which runs their release callbacks on that exceptional path.
    pub(super) fn call_arguments(
        &mut self,
        results: &mut Results,
        node: NodeId,
        args: &[NodeId],
        keywords: &[NodeId],
        arguments: &[Fact],
    ) -> CallArguments {
        use crate::call_arguments::{Step, steps};
        use crate::closed_world::deferred::RELEASE_CALLBACK_EFFECTS;
        use crate::effects_generated::{
            PYTHON_EFFECT_RAISES as RAISES, PYTHON_EFFECT_RELEASES_REFERENCE as RELEASES_REFERENCE,
        };
        let plan = steps(self.tree, args, keywords);
        let mut effects = NO_EFFECTS;
        let mut evaluated: Vec<ResultId> = Vec::with_capacity(arguments.len());
        let mut keys = effects::KeyEffects::default();
        let (mut published_release, mut pending_release) = (false, false);
        let (mut release_observed, mut cursor) = (0usize, 0usize);
        for step in plan {
            let (boundary, appended) = match step {
                Step::Positional(_) | Step::Named(..) => continue,
                Step::Evaluate(value) => {
                    let fact = self.expression(results, value);
                    (fact.effects, Some((fact.result, value)))
                }
                Step::Star { index, .. } => (
                    effects::iterable_unpack_effects(results.get(evaluated[index]).kind),
                    None,
                ),
                Step::KeywordStar(index) => {
                    let mapping = evaluated[index];
                    let boundary = effects::mapping_unpack_effects(results, mapping)
                        | keys.extend(results, mapping);
                    let refs = crate::closed_world::deferred::operand_dispatch(
                        results,
                        boundary,
                        &[mapping],
                        true,
                        DemandPhase::Protocol,
                    );
                    self.record_operation(node, refs);
                    (boundary, None)
                }
            };
            // `record_exceptional_cleanup`, before an evaluated operand
            // joins the retired prefix.
            let publishes = boundary & effects::CALLEE_ELISION_FORBIDDEN_EFFECTS != 0;
            if !evaluated.is_empty() && (boundary & RAISES != 0 || publishes) {
                if publishes {
                    release_observed = release_observed.min(cursor);
                    for result in &mut evaluated[cursor..] {
                        *result = results.without_mutable_contents(*result, false);
                        published_release |= results.get(*result).release_may_call;
                    }
                    cursor = evaluated.len();
                    pending_release = false;
                }
                if boundary & RAISES != 0 {
                    let mut cleanup = RELEASES_REFERENCE;
                    if published_release || pending_release {
                        cleanup |= RELEASE_CALLBACK_EFFECTS;
                    }
                    effects |= cleanup;
                    if cleanup & RELEASE_CALLBACK_EFFECTS != 0 && release_observed < evaluated.len()
                    {
                        let refs = crate::closed_world::deferred::operand_dispatch(
                            results,
                            cleanup,
                            &evaluated[release_observed..],
                            true,
                            DemandPhase::Protocol,
                        );
                        self.record_operation(node, refs);
                        release_observed = evaluated.len();
                    }
                }
            }
            effects |= boundary;
            if let Some((result, value)) = appended {
                evaluated.push(result);
                pending_release |= results.get(result).release_may_call
                    && !matches!(self.tree.node(value), Node::Name { .. });
            }
        }
        let crossed = (0..evaluated.len()).map(|index| index < cursor).collect();
        CallArguments {
            effects,
            results: evaluated,
            crossed,
        }
    }

    /// `_eval_expr`'s `Call` case after its operands evaluate: the call's
    /// semantics, the deferred executions it attaches to its callee and
    /// operands (generic exposure, operand protocols, escapes, method
    /// binding), and the retirement of its operands and callee.
    #[allow(clippy::too_many_arguments)]
    pub(super) fn call_site(
        &mut self,
        results: &mut Results,
        node: NodeId,
        func: NodeId,
        callee: Fact,
        args: &[NodeId],
        keywords: &[NodeId],
        arguments: &[Fact],
    ) -> Fact {
        use crate::closed_world::deferred::{RELEASE_CALLBACK_EFFECTS, operand_dispatch};
        use crate::effects_generated::{
            PYTHON_CAPABILITY_NO_PYTHON_CALLBACKS_FORBIDDEN_EFFECTS as NO_PYTHON_CALLBACKS,
            PYTHON_EFFECT_ALLOCATES as ALLOCATES,
            PYTHON_EFFECT_INVOKES_ITERATION_CALLBACK as INVOKES_ITERATION_CALLBACK,
            PYTHON_EFFECT_RAISES as RAISES, PYTHON_EFFECT_RELEASES_REFERENCE as RELEASES_REFERENCE,
        };
        let tree = self.tree;
        let key = tree.source_key(node);
        let module = module_escape(tree);
        let evaluated = self.call_arguments(results, node, args, keywords, arguments);
        let evaluation_effects = callee.effects | evaluated.effects;
        let published: Vec<Fact> = arguments
            .iter()
            .zip(&evaluated.results)
            .map(|(fact, &result)| Fact { result, ..*fact })
            .collect();
        let receiver = match tree.node(func) {
            Node::Attribute { value, .. } => {
                let value = *value;
                Some((value, self.expression(results, value)))
            }
            _ => None,
        };
        let mut refs: Vec<Deferred> = Vec::new();
        // An expanded operand may resume or escape what it holds.
        let expanded = |index: usize| {
            if index < args.len() {
                matches!(tree.node(args[index]), Node::Starred { .. })
            } else {
                matches!(
                    tree.node(keywords[index - args.len()]),
                    Node::Keyword { arg: None, .. }
                )
            }
        };
        for (index, argument) in published.iter().enumerate() {
            if expanded(index) {
                refs.extend(
                    results
                        .deferred_set(results.get(argument.result).deferred)
                        .iter()
                        .filter(|reference| {
                            matches!(reference.phase, DemandPhase::Resume | DemandPhase::Escape)
                        })
                        .copied(),
                );
            }
        }
        let callee_data = results.get(callee.result).clone();
        let callee_deferred = results.deferred_set(callee_data.deferred).to_vec();
        for reference in &callee_deferred {
            if matches!(reference.phase, DemandPhase::Call | DemandPhase::Escape) {
                refs.push(Deferred {
                    source: reference.source,
                    phase: if reference.source == module.source {
                        DemandPhase::Escape
                    } else {
                        DemandPhase::Call
                    },
                    argument_call: None,
                });
            }
        }
        let callee_invalidated = |this: &mut Self, results: &mut Results| {
            this.reads
                .get(&func)
                .copied()
                .is_some_and(|(at, var, value)| {
                    this.name_read(results, at, var, value).0.invalidated
                })
        };
        let incomplete = !callee_data.deferred_complete
            && (callee.identities.intersects(USER_CALLABLE_IDENTITIES)
                || !callee_deferred.is_empty()
                || callee_invalidated(self, results));
        let factory_only = !incomplete
            && callee.identities == PythonIdentity::USER_FUNCTION.mask()
            && !callee_deferred.is_empty()
            && evaluation_effects & effects::CALLEE_RETENTION_FORBIDDEN_EFFECTS == 0
            && callee_deferred
                .iter()
                .all(|reference| reference.phase == DemandPhase::Factory);
        let semantics = if factory_only {
            // A generator or coroutine function's call only allocates its
            // frame; the frame retains every operand.
            let mut fields = results.fields();
            for argument in &published {
                let data = results.get(argument.result).clone();
                fields.exposes_module_globals |= data.exposes_module_globals;
                fields.exposed_deferred =
                    results.union_deferred(fields.exposed_deferred, data.exposed_deferred);
            }
            let fact = Fact {
                effects: NO_EFFECTS,
                identities: OTHER_IDENTITY,
                result: results.make(fields),
            };
            let mut semantics = CallSemantics::of(fact, ALLOCATES | RAISES);
            semantics.retained = ArgumentSet::ALL;
            semantics
        } else {
            self.call(
                results,
                node,
                callee,
                args,
                keywords,
                &published,
                evaluation_effects,
            )
        };
        refs.extend(semantics.deferred.iter().copied());
        let mut fact = semantics.fact;
        // A call's value is not its callee: a source callee makes the call a
        // source of its own (`_publish_source_call`).
        // `super()` or `super(C, x)`: the classes after which the MRO is
        // searched, for a member call on its value.
        if callee.identities == PythonIdentity::BUILTIN_SUPER.mask() {
            let classes = self.super_classes(results, args, keywords, &published);
            if !classes.is_empty() {
                self.supers.insert(key, classes);
            }
        }
        let mut super_modelled = false;
        if callee_data.source_origins == results.empty_keys {
            if let Some(result) = self.super_receiver(results, node, callee, fact.result) {
                fact.result = result;
                super_modelled = true;
            }
        } else if !semantics.projected {
            self.publish_source_call(results, node, callee, args, keywords, &published);
            fact.result = with_origin(results, fact.result, key);
        }
        // A receiver that may be an instance dispatches by member name,
        // whatever source callees the selection also proves.
        if !super_modelled
            && let Some((_, receiver)) = receiver
            && receiver.identities.intersects(OTHER_IDENTITY)
        {
            self.publish_member_call(results, node, callee, args, keywords, &published);
        }
        if callee
            .identities
            .intersects(INTRINSIC_ACQUISITION_IDENTITIES)
            && let Some(entry) = self.acquired_entry(results, args, keywords, &published)
        {
            self.runtime_values
                .insert((key, RuntimeValue::Entry(entry)));
            fact.result = with_origin(results, fact.result, key);
        }
        if let [operand] = published[..] {
            let operand = operand.result;
            if callee
                .identities
                .intersects(PythonIdentity::BUILTIN_VARS.mask())
                && self.runtime_namespace(results, key, operand)
            {
                fact.result = with_origin(results, fact.result, key);
            }
            if copies_operand(callee.identities) {
                self.copies_contents(results, node, operand);
            }
        }
        if callee
            .identities
            .intersects(PythonIdentity::BUILTIN_SUPER.mask())
            && !super_modelled
        {
            // An unmodelled `super` keeps every enclosing class, and through
            // it each base, reachable by exposure.
            let mut current = Some(self.scope);
            while let Some(scope) = current {
                let info = self.table.scopes.scope(scope);
                if info.kind == crate::closed_world::scope::ScopeKind::Class {
                    refs.push(Deferred {
                        source: tree.source_key(info.node),
                        phase: DemandPhase::Escape,
                        argument_call: None,
                    });
                }
                current = info.parent;
            }
        }
        // Exact builtins follow their invocation effects; foreign calls may
        // invoke or resume every value they receive.
        let invocation = semantics.invocation_effects;
        let builtin = exact_builtin_shape(callee.identities)
            || (receiver.is_some()
                && semantics.specialization_valid
                && invocation & NO_PYTHON_CALLBACKS == 0);
        let mut protocol = semantics.protocol;
        let mut escape = semantics.escape;
        if published.len() == 1
            && callee.identities.intersects(
                PythonIdentity::BUILTIN_TYPE.mask() | PythonIdentity::BUILTIN_VARS.mask(),
            )
        {
            // The result is the operand's class or attribute mapping: a store
            // through either is a writer no member store names.
            escape = escape.union(ArgumentSet::of(&[0]));
        }
        let import_callable = PythonIdentity::ALL
            .into_iter()
            .find(|identity| identity.mask() == callee.identities)
            .and_then(crate::catalog_generated::import_callable);
        if protocol.is_none() && import_callable.is_some() {
            // Canonical import APIs inspect their operands; they do not call
            // every function stored in a module or fallback they receive.
            protocol = Some(ArgumentSet::ALL);
        }
        // A call of proven source functions hands its arguments to the
        // call/formal graph unless the unit's premise makes one of those
        // functions' activation opaque: the unit chooses (`GuardedRows`).
        let activation_group = protocol
            .is_none()
            .then(|| {
                GuardedRows::activation_group(results, callee)
                    .or_else(|| self.projected_group(results, func, callee))
            })
            .flatten();
        let truth_test = callee.identities == PythonIdentity::BUILTIN_BOOL.mask()
            && semantics.specialization_valid
            && published.len() == 1;
        let executes_protocol = !truth_test && invocation & INVOKES_ITERATION_CALLBACK != 0;
        let fallback = import_callable
            .filter(|callable| {
                callable.behavior == crate::catalog_generated::ImportBehavior::Fallback
            })
            .and_then(|callable| crate::closed_world::scan::bind_import_call(tree, node, &callable))
            .and_then(|bound| bound.role(crate::catalog_generated::ImportArgumentRole::Fallback));
        let operand_nodes: Vec<NodeId> = args
            .iter()
            .copied()
            .chain(keywords.iter().map(|&keyword| match tree.node(keyword) {
                Node::Keyword { value, .. } => *value,
                _ => keyword,
            }))
            .collect();
        let mut argument_call = None;
        // An attribute getter takes its receiver as an operand, so the
        // callee's origin does not bound what the operands reach.
        let getter = self
            .runtime_values
            .contains(&(tree.source_key(func), RuntimeValue::Getter));
        if !builtin && protocol.is_none() && !getter && self.calls.contains_key(&key) {
            let plain = keywords.is_empty()
                && !args
                    .iter()
                    .any(|&argument| matches!(tree.node(argument), Node::Starred { .. }));
            let global_receiver = match receiver {
                Some((receiver_node, _)) if plain => {
                    matches!(tree.node(receiver_node), Node::Name { .. })
                        && self.global_name_load(results, receiver_node)
                        // A star-export lookup selects from the star
                        // modules: its receiver is no plain global.
                        && self.table.star_import_origins.is_empty()
                        && results.keys(callee_data.source_origins) == [tree.source_key(func)]
                }
                _ => false,
            };
            if matches!(tree.node(func), Node::Call { .. }) || global_receiver {
                argument_call = Some(key);
            }
        }
        // `super().__new__(cls, ...)` makes an instance of its first operand.
        // The demand solve knows which `__new__` the bases have.
        let creates = matches!(
            tree.node(func),
            Node::Attribute { value, attr, .. }
                if &**attr == molt_codegen_abi::NameId::DunderNew.as_str()
                    && matches!(tree.node(*value), Node::Call { args, .. } if args.is_empty())
                    && self.supers.contains_key(&tree.source_key(*value))
        ) && args
            .first()
            .is_some_and(|&first| !matches!(tree.node(first), Node::Starred { .. }));
        // The operands' protocol or exposure rows under `protocol`.
        let argument_rows =
            |results: &mut Results, protocol: Option<ArgumentSet>| {
                let opaque_dispatch = !builtin && protocol.is_none();
                let argument_call = if opaque_dispatch { argument_call } else { None };
                let mut refs = Vec::new();
                if factory_only {
                    return refs;
                }
                for (index, argument) in published.iter().enumerate() {
                    if fallback == Some(operand_nodes[index]) {
                        // This API only returns its fallback; it neither calls nor
                        // exposes it.
                        continue;
                    }
                    if protocol.is_some_and(|set| !set.contains(index)) && !escape.contains(index) {
                        continue;
                    }
                    let data = results.get(argument.result).clone();
                    if !escape.contains(index) && (builtin || protocol.is_some()) {
                        refs.extend(operand_dispatch(
                            results,
                            invocation,
                            &[argument.result],
                            !truth_test,
                            if truth_test {
                                DemandPhase::Truth
                            } else {
                                DemandPhase::Protocol
                            },
                        ));
                        if executes_protocol {
                            refs.extend(
                                results
                                    .deferred_set(data.deferred)
                                    .iter()
                                    .filter(|reference| {
                                        matches!(
                                            reference.phase,
                                            DemandPhase::Resume | DemandPhase::Escape
                                        )
                                    })
                                    .map(|reference| Deferred {
                                        source: reference.source,
                                        phase: DemandPhase::Iterate,
                                        argument_call: None,
                                    }),
                            );
                        }
                    } else {
                        refs.extend(results.deferred_set(data.exposed_deferred).iter().map(
                            |reference| Deferred {
                                source: reference.source,
                                phase: DemandPhase::Escape,
                                argument_call: None,
                            },
                        ));
                        let (phase, argument_call) = if creates && index == 0 {
                            (DemandPhase::Create, Some(key))
                        } else if opaque_dispatch {
                            (DemandPhase::OpaqueArgument, argument_call)
                        } else {
                            (DemandPhase::Expose, argument_call)
                        };
                        refs.extend(results.keys(data.exposed_source_origins).iter().map(
                            |&source| Deferred {
                                source,
                                phase,
                                argument_call,
                            },
                        ));
                        if data.exposes_module_globals {
                            refs.push(module);
                        }
                    }
                }
                refs
            };
        match activation_group {
            Some(group) => {
                let opaque = argument_rows(results, None);
                let owned = argument_rows(results, Some(ArgumentSet::EMPTY));
                self.guarded_rows
                    .entry(node)
                    .or_default()
                    .push(GuardedRows {
                        group,
                        opaque,
                        owned,
                    });
            }
            None => refs.extend(argument_rows(results, protocol)),
        }
        if !builtin && let Some((_, receiver)) = receiver {
            // The attribute selection binds a source receiver to the first
            // parameter of each function it selects; the receiver escapes
            // only where that selection is incomplete.
            let receiver_data = results.get(receiver.result).clone();
            let receiver_origins = results.keys(receiver_data.source_origins).to_vec();
            let method_source = (!receiver_origins.is_empty()).then(|| tree.source_key(func));
            let bound: &[SourceKey] = match method_source {
                Some(site) if self.attributes.contains_key(&site) => &receiver_origins,
                _ => &[],
            };
            // Every value of the exact identity is a class with proven
            // creation. Its contents are reached by the member selected.
            // What a callback binds instead is demanded where it is stored.
            let class = self.stored_identities(results, func, receiver.identities)
                == PythonIdentity::USER_CLASS.mask()
                && !receiver_data.cut
                && !bound.is_empty()
                && bound
                    .iter()
                    .all(|origin| origin.kind == SourceKind::ClassDef);
            for reference in results
                .deferred_set(receiver_data.exposed_deferred)
                .iter()
                .filter(|reference| !class || bound.contains(&reference.source))
            {
                refs.push(match method_source {
                    Some(site)
                        if bound.contains(&reference.source)
                            && reference.source.kind != SourceKind::Module =>
                    {
                        Deferred {
                            source: site,
                            phase: DemandPhase::Method,
                            argument_call: None,
                        }
                    }
                    _ => Deferred {
                        source: reference.source,
                        phase: DemandPhase::Escape,
                        argument_call: None,
                    },
                });
            }
        }
        // What the call returns may run its callee's deferred code later.
        let returned: Vec<Deferred> = callee_deferred
            .iter()
            .map(|reference| {
                if reference.phase == DemandPhase::Factory {
                    Deferred {
                        source: reference.source,
                        phase: DemandPhase::Resume,
                        argument_call: None,
                    }
                } else {
                    Deferred {
                        source: key,
                        phase: DemandPhase::Escape,
                        argument_call: None,
                    }
                }
            })
            .collect();
        if !returned.is_empty() {
            let yielded: Vec<Deferred> = returned
                .iter()
                .filter(|reference| reference.phase == DemandPhase::Resume)
                .map(|reference| Deferred {
                    source: reference.source,
                    phase: DemandPhase::Escape,
                    argument_call: None,
                })
                .collect();
            let mut fields = results.fields_of(fact.result);
            fields.deferred = results.intern_deferred(returned);
            fields.deferred_complete = callee_data.deferred_complete;
            fields.attribute_hooks = if factory_only {
                Some(results.intern_deferred(Vec::new()))
            } else {
                callee_data.instance_attribute_hooks
            };
            fields.exposes_module_globals |= callee_data.exposes_module_globals;
            if !yielded.is_empty() {
                let mut element = results.fields();
                element.deferred = results.intern_deferred(yielded);
                fields.element = Some(results.make(element));
            }
            fact.result = results.make(fields);
        }
        // Retiring the operands and the evaluated callee
        // (`argument_cleanup_effects`, `cleanup_effects`).
        let argument_boundary = semantics.argument_effects;
        let mut argument_cleanup = if published.is_empty() {
            NO_EFFECTS
        } else {
            RELEASES_REFERENCE
        };
        for (index, argument) in published.iter().enumerate() {
            if semantics.retained.contains(index) {
                continue;
            }
            let after =
                effects::after_retained_boundary(results, argument.result, argument_boundary);
            let value_node = match tree.node(operand_nodes[index]) {
                Node::Starred { value, .. } => *value,
                _ => operand_nodes[index],
            };
            let held = matches!(tree.node(value_node), Node::Name { .. })
                && !evaluated.crossed[index]
                && argument_boundary & effects::CALLEE_ELISION_FORBIDDEN_EFFECTS == 0;
            if results.get(after).release_may_call && !held {
                argument_cleanup |= RELEASE_CALLBACK_EFFECTS;
            }
        }
        let named_callee = matches!(tree.node(func), Node::Name { .. } | Node::Attribute { .. });
        let elision_safe = semantics.specialization_valid
            && named_callee
            && (evaluation_effects | invocation | argument_cleanup)
                & effects::CALLEE_ELISION_FORBIDDEN_EFFECTS
                == 0;
        let retention_safe = (semantics.callee_release_safe
            && argument_cleanup & effects::CALLEE_RETENTION_FORBIDDEN_EFFECTS == 0)
            || (named_callee
                && (evaluation_effects | invocation | argument_cleanup)
                    & effects::CALLEE_RETENTION_FORBIDDEN_EFFECTS
                    == 0);
        let mut cleanup = argument_cleanup;
        if !elision_safe {
            cleanup |= RELEASES_REFERENCE;
            let callee_after = effects::after_retained_boundary(
                results,
                callee.result,
                evaluation_effects | invocation,
            );
            if results.get(callee_after).release_may_call && !retention_safe {
                cleanup |= RELEASE_CALLBACK_EFFECTS;
            }
        }
        if argument_cleanup & RELEASE_CALLBACK_EFFECTS != 0 {
            let released: Vec<ResultId> = published
                .iter()
                .enumerate()
                .filter(|(index, _)| !semantics.retained.contains(*index))
                .map(|(_, argument)| argument.result)
                .collect();
            refs.extend(operand_dispatch(
                results,
                argument_cleanup,
                &released,
                true,
                DemandPhase::Protocol,
            ));
        }
        if !retention_safe && cleanup & RELEASE_CALLBACK_EFFECTS != 0 {
            refs.extend(operand_dispatch(
                results,
                cleanup,
                &[callee.result],
                true,
                DemandPhase::Protocol,
            ));
        }
        if cleanup & effects::CALLEE_ELISION_FORBIDDEN_EFFECTS != 0 {
            let fresh = results.get(fact.result).fresh_container;
            fact.result = results.without_mutable_contents(fact.result, fresh);
        }
        self.record_deferred(node, refs);
        Fact {
            effects: evaluation_effects | invocation | cleanup,
            identities: fact.identities,
            result: fact.result,
        }
    }

    /// Every successful local definition must name a source function or
    /// select a field on a module slot. A union of positive origins alone
    /// cannot certify this: an opaque arm can have no origin at all.
    fn projected_group(
        &mut self,
        results: &mut Results,
        func: NodeId,
        callee: Fact,
    ) -> Option<Vec<SourceKey>> {
        let data = results.get(callee.result);
        let group = results.keys(data.source_origins);
        if data.cut
            || !group.iter().any(|key| key.kind == SourceKind::Attribute)
            || !group
                .iter()
                .all(|key| matches!(key.kind, SourceKind::FunctionDef | SourceKind::Attribute))
        {
            return None;
        }
        let group = group.to_vec();
        let (at, var, value) = self.reads.get(&func).copied()?;
        if var.storage != Storage::Fast || self.name_read(results, at, var, value).0.invalidated {
            return None;
        }
        self.reaching_writes(value,|source| match source {
            WriteSource::Definition(node) => matches!(self.tree.node(node), Node::FunctionDef{decorator_list,..} if decorator_list.is_empty())
                && group.contains(&self.tree.source_key(node)),
            WriteSource::Value(node) => {
                let Node::Attribute {value,..}=self.tree.node(node) else {return false};
                let Some(&(_,slot,_))=self.reads.get(value) else {return false};
                slot.storage==Storage::Global && self.table.resolution.global_writes(slot.name).is_some()
                    && !self.callback.is_unrestricted() && !self.callback.foreign_write(Some(slot.name))
                    && group.contains(&self.tree.source_key(node))
            }
            _=>false,
        }).then_some(group)
    }

    pub(super) fn import_operand(
        &mut self,
        results: &mut Results,
        node: NodeId,
        origins: &[SourceKey],
    ) -> bool {
        let Some(&(at, var, value)) = self.reads.get(&node) else {
            return false;
        };
        if self.name_read(results, at, var, value).0.invalidated {
            return false;
        }
        self.reaching_writes(value,|source| matches!(source,WriteSource::Import(alias) if origins.contains(&self.tree.source_key(alias))))
    }

    /// A clean read excludes the callback arm of a clobber. Every other
    /// incoming write needs its own witness, including arms with no origin.
    fn reaching_writes(&self, value: ValueId, accept: impl Fn(WriteSource) -> bool) -> bool {
        let ssa = self.table.graphs[self.scope.index()].ssa();
        let mut pending = vec![value];
        let mut seen = HashSet::new();
        let mut reaches = false;
        while let Some(value) = pending.pop() {
            if !seen.insert(value) {
                continue;
            }
            match *ssa.value(value) {
                ValueDef::Phi { operands, .. } => {
                    pending.extend_from_slice(ssa.phi_operands(operands))
                }
                ValueDef::Clobber { prev, .. } => pending.push(prev),
                ValueDef::Unreachable => {}
                ValueDef::Write(at) if matches!(*event(self.table,self.scope,at),Event::Write{source,..} if accept(source)) => {
                    reaches = true
                }
                _ => return false,
            }
        }
        reaches
    }

    /// Whether `name` loads a module global from a function or module
    /// scope (`name_lookup == "global"`) whose binding no callback may have
    /// replaced.
    pub(super) fn global_name_load(&mut self, results: &mut Results, name: NodeId) -> bool {
        let class_scope = self.table.scopes.scope(self.scope).kind
            == crate::closed_world::scope::ScopeKind::Class;
        match self.reads.get(&name).copied() {
            Some((at, var, value)) => {
                var.storage == Storage::Global
                    && !class_scope
                    && !self.name_read(results, at, var, value).0.invalidated
            }
            None => false,
        }
    }

    /// The identities of a method receiver before a callback could rebind the
    /// name that holds it. Any other receiver keeps the ones it has.
    fn stored_identities(
        &mut self,
        results: &mut Results,
        func: NodeId,
        receiver: IdentityMask,
    ) -> IdentityMask {
        let Node::Attribute { value, .. } = self.tree.node(func) else {
            return receiver;
        };
        match self.reads.get(value).copied() {
            Some((_, _, stored)) => self.resolve(results, stored).identities,
            None => receiver,
        }
    }
}
