//! SSA value solving: each value's resolution, the iteration and release
//! facts of loops, name reads and their taint.

use super::*;
use crate::symbol::Symbol;

impl<'a> Evaluator<'a> {
    fn resolution_can_release(results: &Results, previous: Resolution) -> bool {
        !(previous.identities & !UNBOUND_IDENTITY).is_empty()
            && effects::identity_can_release(previous.identities)
            && results.get(previous.result).release_may_call
    }

    /// A callback may have installed a finalizable value in a dirty slot,
    /// including one whose prior binding was unbound.
    pub(super) fn initializer_binding_can_release(
        &mut self,
        results: &mut Results,
        at: EventRef,
        value: ValueId,
    ) -> bool {
        let var = match *event(self.table, self.scope, at) {
            Event::Write {
                source: WriteSource::Parameter(_) | WriteSource::Receiver(_),
                ..
            } => {
                return false;
            }
            Event::Write { var, .. } | Event::Delete { var, .. } => var,
            _ => unreachable!("only writes and deletes displace bindings"),
        };
        let previous = self.resolve(results, value);
        let callback_writes = match var.storage {
            Storage::Global => self.callback.admits(var.name),
            Storage::ClassNamespace | Storage::TypeParameterCell(_) | Storage::UnresolvedOwner => {
                true
            }
            Storage::Cell(_) => self.cell_exposed(var, at),
            Storage::Fast => false,
        };
        !previous.clean && callback_writes
            || !previous.star_clean && var.storage == Storage::Global
            || Self::resolution_can_release(results, previous)
    }

    /// Solve every SSA value of the unit to its fixpoint: values only grow
    /// (identities by union, results by join), so rounds of evaluation reach
    /// it. Loops are where a value reads itself.
    ///
    /// A round evaluates in program order ([`Ssa::order`](crate::closed_world::ssa::Ssa)):
    /// only a loop's back edge reads a value the round has not yet evaluated.
    /// A value built from a missing operand can be no prefix of the final
    /// one (an element read of a partly known iterable is its own source),
    /// and a loop's copies would carry it around forever.
    pub(super) fn solve_values(&mut self, results: &mut Results) {
        let table = self.table;
        let ssa = table.graphs[self.scope.index()].ssa();
        let mut changing = Vec::new();
        for _round in 0..64 {
            changing.clear();
            self.forget_expressions();
            for &value in &ssa.order {
                let next = self.evaluate_value(results, ssa, value);
                let slot = &mut self.memo[value.index()];
                if *slot != Some(next) {
                    *slot = Some(next);
                    changing.push(value);
                }
            }
            self.binding_releases(results);
            if changing.is_empty() {
                return;
            }
        }
        let scope = self.tree.source_key(table.scopes.scope(self.scope).node);
        let changing: Vec<_> = changing
            .iter()
            .take(4)
            .map(|value| &ssa.values[value.index()])
            .collect();
        // Results have bounded height (`MAX_RESULT_HEIGHT`) and every other
        // fact lives in finite per-program sets, so the fixpoint exists
        // within the budget: missing it is an analysis defect (a transfer
        // that is not monotone), never a property of the source.
        panic!(
            "analysis defect: the unit's values did not reach a fixpoint in 64 rounds: scope at {}:{}, still changing {:?}",
            scope.line, scope.col, changing
        );
    }

    /// `PythonIterationFact` of every loop this scope runs, once the
    /// unit's executed expressions are evaluated: each `for`
    /// statement and each comprehension clause (an inline comprehension's
    /// in its definer, a generator expression's in its own body). Iterating
    /// runs the iterable's protocol (`iterate` of its origins and of the
    /// values it may resume), and the loop's end releases the iterable
    /// unless a binding holds it; a `for` statement records that release at
    /// the statement.
    pub(super) fn iterations(&mut self, results: &mut Results) {
        let scope_info = self.table.scopes.scope(self.scope);
        let own_generator = matches!(self.tree.node(scope_info.node), Node::GeneratorExp { .. })
            .then_some(scope_info.node);
        let mut loops: Vec<NodeId> = Vec::new();
        for node in self.tree.walk(scope_info.node) {
            let owned = self.table.owner(node) == self.scope;
            match self.tree.node(node) {
                Node::For { .. } if owned => loops.push(node),
                Node::ListComp { generators, .. }
                | Node::SetComp { generators, .. }
                | Node::DictComp { generators, .. }
                    if owned =>
                {
                    loops.extend(generators.iter().copied());
                }
                _ => {}
            }
        }
        if let Some(definition) = own_generator
            && let Node::GeneratorExp { generators, .. } = self.tree.node(definition)
        {
            loops.extend(generators.iter().copied());
        }
        for node in loops {
            let rows = self.iteration(results, node);
            self.iteration_rows.insert(node, rows);
        }
    }

    /// The iteration fact rows of one loop (`iterations`).
    pub(super) fn iteration(&mut self, results: &mut Results, node: NodeId) -> Vec<Deferred> {
        use crate::effects_generated::{
            PYTHON_EFFECT_EXECUTES_ARBITRARY_PYTHON as EXECUTES_ARBITRARY_PYTHON,
            PYTHON_EFFECT_INVOKES_ITERATION_CALLBACK as INVOKES_ITERATION_CALLBACK,
            PYTHON_EFFECT_RAISES as RAISES, PYTHON_EFFECT_SUSPENDS as SUSPENDS,
        };
        let tree = self.tree;
        let (iter, is_async, body): (NodeId, bool, Vec<NodeId>) = match tree.node(node) {
            Node::For {
                is_async,
                iter,
                target,
                body,
                ..
            } => (
                *iter,
                *is_async,
                std::iter::once(*target)
                    .chain(body.iter().copied())
                    .collect(),
            ),
            Node::Comprehension { iter, is_async, .. } => {
                // The clause's loop body: the comprehension's other clauses
                // and its payload.
                let comprehension = tree.parent(node).unwrap_or(node);
                let body = tree
                    .children(comprehension)
                    .into_iter()
                    .filter(|&child| child != node)
                    .chain(
                        tree.children(node)
                            .into_iter()
                            .filter(|child| child != iter),
                    )
                    .collect();
                (*iter, *is_async, body)
            }
            _ => return Vec::new(),
        };
        let iterable = self.expression(results, iter);
        let data = results.get(iterable.result).clone();
        let effects = if is_async {
            INVOKES_ITERATION_CALLBACK | EXECUTES_ARBITRARY_PYTHON | SUSPENDS | RAISES
        } else {
            effects::iterable_unpack_effects(data.kind)
        };
        let mut rows = iteration_rows(results, iterable.result, is_async);
        // The loop's end releases the iterable (`terminal_release_effects`,
        // `release_effects`): a name a binding still holds is rooted.
        // The loop body's effects, from the expressions the unit's
        // execution evaluated (an unexecuted branch adds none).
        let mut retained = NO_EFFECTS;
        let mut inside = std::collections::HashSet::new();
        for root in body {
            for child in tree.walk(root) {
                inside.insert(child);
                if let Some(fact) = self.expressions.get(&child) {
                    retained |= fact.effects;
                }
            }
        }
        // The body's stores and deletes release the values they replace
        // (`_replace_bindings`), a loop target's previous item included.
        if self.body_releases_bindings(results, &inside) {
            retained |= crate::closed_world::deferred::RELEASE_CALLBACK_EFFECTS;
        }
        let boundary = effects | retained;
        let released =
            if data.fresh_container && boundary & effects::CALLEE_ELISION_FORBIDDEN_EFFECTS != 0 {
                results.without_mutable_contents(iterable.result, true)
            } else {
                effects::after_retained_boundary(results, iterable.result, boundary)
            };
        let owner_kind = self.table.scopes.scope(self.table.owner(iter)).kind;
        let rooted = matches!(tree.node(iter), Node::Name { .. })
            && owner_kind != crate::closed_world::scope::ScopeKind::Class
            && boundary & effects::CALLEE_ELISION_FORBIDDEN_EFFECTS == 0;
        if results.get(released).release_may_call && !rooted {
            let release = crate::closed_world::deferred::operand_dispatch(
                results,
                crate::closed_world::deferred::RELEASE_CALLBACK_EFFECTS,
                &[iterable.result],
                true,
                DemandPhase::Protocol,
            );
            self.record_operation(node, release.clone());
            rows.extend(release);
        }
        crate::closed_world::deferred::sorted(rows)
    }

    /// Whether a store or delete among `nodes` replaces a value whose
    /// release may call back (`_replace_bindings`' `releases_previous`).
    pub(super) fn body_releases_bindings(
        &mut self,
        results: &mut Results,
        nodes: &std::collections::HashSet<NodeId>,
    ) -> bool {
        let graph = &self.table.graphs[self.scope.index()];
        let overwrites: Vec<ValueId> = graph
            .ssa()
            .overwrites
            .iter()
            .filter_map(|&(at, value)| match event(self.table, self.scope, at) {
                Event::Write { node, source, .. }
                    if nodes.contains(node)
                        && !matches!(
                            source,
                            WriteSource::Parameter(_) | WriteSource::Receiver(_)
                        ) =>
                {
                    Some(value)
                }
                Event::Delete { node, .. } if nodes.contains(node) => Some(value),
                _ => None,
            })
            .collect();
        overwrites.into_iter().any(|value| {
            let previous = self.resolve(results, value);
            Self::resolution_can_release(results, previous)
        })
    }

    /// `_replace_bindings`: a store or delete of a name releases the value
    /// it replaces after publishing the new one; a value whose release may
    /// call back records that release at the statement. A parameter's
    /// entry binding and a container method's receiver update replace no
    /// reference.
    pub(super) fn binding_releases(&mut self, results: &mut Results) {
        let graph = &self.table.graphs[self.scope.index()];
        let overwrites: Vec<(NodeId, ValueId)> = graph
            .ssa()
            .overwrites
            .iter()
            .filter_map(|&(at, value)| match event(self.table, self.scope, at) {
                Event::Write { node, source, .. }
                    if !matches!(source, WriteSource::Parameter(_) | WriteSource::Receiver(_)) =>
                {
                    Some((*node, value))
                }
                Event::Delete { node, .. } => Some((*node, value)),
                _ => None,
            })
            .collect();
        for (node, value) in overwrites {
            let previous = self.resolve(results, value);
            if !Self::resolution_can_release(results, previous) {
                continue;
            }
            let refs = crate::closed_world::deferred::operand_dispatch(
                results,
                crate::closed_world::deferred::RELEASE_CALLBACK_EFFECTS,
                &[previous.result],
                true,
                DemandPhase::Protocol,
            );
            self.record_operation(node, refs);
        }
    }

    /// What a name holds where no write of the unit reaches it.
    fn unwritten(&self, results: &Results, storage: Storage) -> Resolution {
        let identities = match (storage, self.policy.entry) {
            (Storage::Global, UnitEntry::PassedGlobals) => OTHER_IDENTITY | UNBOUND_IDENTITY,
            _ => UNBOUND_IDENTITY,
        };
        Resolution {
            identities,
            result: results.unknown,
            clean: true,
            star_clean: true,
        }
    }

    fn evaluate_value(
        &mut self,
        results: &mut Results,
        ssa: &crate::closed_world::ssa::Ssa,
        value: ValueId,
    ) -> Resolution {
        match *ssa.value(value) {
            ValueDef::Entry(var) => {
                let var = ssa.var(var);
                match (self.scope == ScopeId::MODULE, var.storage) {
                    (true, Storage::Global)
                        if var.name.catalog() == Some(crate::symbol::sym::DUNDER_NAME)
                            && let UnitEntry::Module {
                                imported_as: Some(name),
                                ..
                            } = self.policy.entry =>
                    {
                        Resolution {
                            identities: PythonIdentity::INERT_VALUE.mask(),
                            result: results.scalar(crate::value::Scalar::Str(name.into()), false),
                            clean: true,
                            star_clean: true,
                        }
                    }
                    (false, Storage::Global | Storage::Cell(_)) => self
                        .entries
                        .get(var)
                        .copied()
                        .unwrap_or_else(|| self.unwritten(results, var.storage)),
                    _ => self.unwritten(results, var.storage),
                }
            }
            ValueDef::Delete(_) => Resolution {
                identities: UNBOUND_IDENTITY,
                result: results.unknown,
                clean: true,
                star_clean: true,
            },
            ValueDef::Unreachable => Resolution {
                identities: IdentityMask::EMPTY,
                result: results.unknown,
                clean: true,
                star_clean: true,
            },
            ValueDef::Write(at) => {
                let Event::Write {
                    source, var, node, ..
                } = event(self.table, self.scope, at)
                else {
                    unreachable!("a write value names a write event")
                };
                let (source, var, node) = (*source, *var, *node);
                if let WriteSource::Receiver(call) = source {
                    return self.receiver_update(results, call, at);
                }
                let fact = self.written(results, source, at);
                if var.storage == Storage::ClassNamespace {
                    // A class-namespace store publishes the value to the
                    // class (`_write_name`: `escaped_deferred`). Through a
                    // custom mapping the store may run Python, and the
                    // binding keeps nothing of the value.
                    let data = results.get(fact.result).clone();
                    let exposed = results.deferred_set(data.exposed_deferred).to_vec();
                    self.class_escapes.extend(exposed.iter().copied());
                    // `_namespace_can_call(write=True)`: a custom mapping, or
                    // a native one a callback may have written since the body
                    // began (reflection can add callback-bearing keys).
                    if self.class_namespace_open(at) {
                        let mut refs: Vec<Deferred> = exposed
                            .iter()
                            .map(|reference| Deferred {
                                source: reference.source,
                                phase: DemandPhase::Escape,
                                argument_call: None,
                            })
                            .collect();
                        refs.extend(results.keys(data.exposed_source_origins).iter().map(
                            |&source| Deferred {
                                source,
                                phase: DemandPhase::Escape,
                                argument_call: None,
                            },
                        ));
                        self.record_operation(node, refs);
                        return Resolution {
                            identities: OTHER_IDENTITY | UNBOUND_IDENTITY,
                            result: results.unknown,
                            clean: true,
                            star_clean: true,
                        };
                    }
                }
                Resolution {
                    identities: fact.identities,
                    result: results.for_publication(fact.result),
                    clean: true,
                    star_clean: true,
                }
            }
            ValueDef::Phi { operands, .. } => {
                let operands = ssa.phi_operands(operands);
                let mut identities = IdentityMask::EMPTY;
                let mut clean = true;
                let mut star_clean = true;
                let mut joined = Vec::with_capacity(operands.len());
                for &operand in operands {
                    let operand = self.resolve(results, operand);
                    if operand.identities.is_empty() {
                        continue;
                    }
                    identities |= operand.identities;
                    clean &= operand.clean;
                    star_clean &= operand.star_clean;
                    joined.push(operand.result);
                }
                let result = results.join(&joined);
                Resolution {
                    identities,
                    result,
                    clean,
                    star_clean,
                }
            }
            ValueDef::Clobber {
                effect,
                prev,
                var,
                memory,
            } => {
                let mut prev = self.resolve(results, prev);
                let data = results.get(prev.result);
                let contents = data.element.is_some()
                    || data.items.is_some()
                    || data.class_call_proofs & crate::facts::result::MUTABLE_CLASS_PROOFS != 0;
                if !prev.identities.is_empty() && contents {
                    // `invalidate_mutable_contents`: an alias may have
                    // written the bound object at this point.
                    let expired = results.without_mutable_contents(prev.result, false);
                    if expired != prev.result && self.effect_writes_contents(results, effect) {
                        prev.result = expired;
                    }
                }
                if !memory {
                    return prev;
                }
                // An import has two effects: acquisition and publication.
                // A held source cycle can do both without handing control to
                // an arbitrary writer. Its own bindings still clobber below.
                let mut active = self.active.get(&effect).copied().unwrap_or(false);
                if active
                    && self.scope == ScopeId::MODULE
                    && ssa.var(var).storage == Storage::Global
                    && let Event::Effect {
                        node,
                        kind: EffectKind::Import,
                    } = *event(self.table, self.scope, effect)
                {
                    let alias = self.tree.star_import_alias(node).unwrap_or(node);
                    active = !self.callback.reentrant_import(self.tree.source_key(alias));
                }
                let star = matches!(
                    event(self.table, self.scope, effect),
                    Event::Effect { node, .. }
                        if matches!(self.tree.node(*node), Node::Alias { name, .. } if &**name == "*")
                        && (ssa.var(var).storage != Storage::Global ||
                            self.callback.star_writes(self.tree.source_key(*node), ssa.var(var).name, &self.table.names))
                );
                Resolution {
                    clean: prev.clean && !active,
                    star_clean: prev.star_clean && !star,
                    ..prev
                }
            }
        }
    }

    /// Whether an effect point may write a bound object or run code
    /// ([`effects::CONTENT_INVALIDATING_EFFECTS`]), from the effects the
    /// point's operation evaluates to.
    pub(super) fn effect_writes_contents(&mut self, results: &mut Results, at: EventRef) -> bool {
        let Event::Effect { node, kind } = *event(self.table, self.scope, at) else {
            unreachable!("a clobber names an effect event")
        };
        match kind {
            EffectKind::Import | EffectKind::TruthConversion => {
                return self.active.get(&at).copied().unwrap_or(false);
            }
            EffectKind::Context | EffectKind::Suspend => return true,
            EffectKind::Operation => {}
        }
        let tree = self.tree;
        let writes = |mask: PythonEffectMask| mask & effects::CONTENT_INVALIDATING_EFFECTS != 0;
        // A loop's or comprehension's iteration step.
        let iteration =
            match tree.parent(node).map(|parent| tree.node(parent)) {
                Some(
                    Node::For { iter, is_async, .. } | Node::Comprehension { iter, is_async, .. },
                ) if *iter == node => Some(*is_async),
                _ => None,
            };
        if let Some(is_async) = iteration {
            if is_async {
                return true;
            }
            let fact = self.expression(results, node);
            let kind = results.get(fact.result).kind;
            return writes(fact.effects | effects::iterable_unpack_effects(kind));
        }
        match tree.node(node) {
            // An augmented name: the in-place operator.
            Node::Name { .. } => {
                let Some(Node::AugAssign { value, .. }) =
                    tree.parent(node).map(|statement| tree.node(statement))
                else {
                    return true;
                };
                let value = *value;
                let left = self.expression(results, node);
                let right = self.expression(results, value);
                writes(
                    left.effects
                        | right.effects
                        | effects::binary_operation_effects(
                            results,
                            left.result,
                            right.result,
                            true,
                        ),
                )
            }
            // Unpacking a value into a target list iterates it.
            Node::Tuple {
                ctx: Ctx::Store, ..
            }
            | Node::List {
                ctx: Ctx::Store, ..
            } => {
                match self.table.graphs[self.scope.index()]
                    .cfg()
                    .target_sources
                    .get(&node)
                {
                    Some(&WriteSource::Value(value)) => {
                        let fact = self.expression(results, value);
                        writes(effects::iterable_unpack_effects(
                            results.get(fact.result).kind,
                        ))
                    }
                    _ => true,
                }
            }
            Node::Attribute { ctx: Ctx::Load, .. }
            | Node::Subscript { ctx: Ctx::Load, .. }
            | Node::Starred { ctx: Ctx::Load, .. } => {
                writes(self.expression(results, node).effects)
            }
            // Stores and deletes of members and items write object state.
            Node::Attribute { .. } | Node::Subscript { .. } | Node::Starred { .. } => true,
            expression if expression.is_expr() => writes(self.expression(results, node).effects),
            // A decorator runs code; a plain class creation only allocates
            // (`creation_effects`), decided once the definer settles.
            Node::ClassDef { decorator_list, .. } => {
                if !decorator_list.is_empty() || !self.classes_final {
                    return true;
                }
                self.class_creation(results, node);
                !self
                    .class_results
                    .get(&node)
                    .is_some_and(|creation| creation.plain)
            }
            Node::FunctionDef { .. } => self.active.get(&at).copied().unwrap_or(true),
            // Other statements (raises, assertions, module annotations,
            // type aliases) and match patterns.
            _ => true,
        }
    }

    /// What a write stores.
    pub(super) fn written(
        &mut self,
        results: &mut Results,
        source: WriteSource,
        at: EventRef,
    ) -> Fact {
        let unknown = results.unknown;
        let identities = |identities: IdentityMask| Fact {
            effects: NO_EFFECTS,
            identities,
            result: unknown,
        };
        match source {
            WriteSource::Value(node) => self.expression(results, node),
            WriteSource::Parameter(parameter) => {
                self.callback.observe_parameter();
                if let Some((_, argument)) = self
                    .policy
                    .activation_arguments
                    .iter()
                    .find(|(bound, _)| *bound == parameter)
                {
                    // The scanned activation's proven string argument.
                    let result =
                        results.scalar(crate::value::Scalar::Str(argument.as_ref().into()), false);
                    let key = self.tree.source_key(parameter);
                    return Fact {
                        effects: NO_EFFECTS,
                        identities: PythonIdentity::INERT_VALUE.mask(),
                        result: with_origin(results, result, key),
                    };
                }
                // An activation binds any argument, or the default
                // (`_analyze_function_job`): its identities stay possible,
                // its value facts do not, and the parameter is a source of
                // its value beside the default's.
                let default = self.parameter_defaults.get(&parameter).copied();
                let result =
                    default.map_or(unknown, |fact| results.without_value_facts(fact.result));
                let key = self.tree.source_key(parameter);
                Fact {
                    effects: NO_EFFECTS,
                    identities: OTHER_IDENTITY
                        | default.map_or(IdentityMask::EMPTY, |fact| fact.identities),
                    result: with_origin(results, result, key),
                }
            }
            WriteSource::Import(alias) => {
                let Node::Alias { name, asname } = self.tree.node(alias) else {
                    return identities(OTHER_IDENTITY);
                };
                let Some(statement) = self.tree.parent(alias) else {
                    return identities(OTHER_IDENTITY);
                };
                let (candidate, deferred) = match self.tree.node(statement) {
                    Node::Import { is_lazy, .. } => {
                        // Only an explicit alias binds the entire dotted path.
                        let module = if asname.is_some() {
                            &**name
                        } else {
                            name.split('.').next().unwrap_or(name)
                        };
                        (self.import_identity(module, at), *is_lazy)
                    }
                    Node::ImportFrom {
                        module,
                        level,
                        is_lazy,
                        ..
                    } => {
                        let provider = module.as_deref().filter(|_| *level == 0);
                        // The provider can prove which runtime entry its name
                        // holds. A lazy import binds a proxy, not the entry.
                        if !*is_lazy
                            && let Some(ImportedValue::Entry(entry)) =
                                self.callback.imported(self.tree.source_key(alias))
                        {
                            return Fact {
                                effects: NO_EFFECTS,
                                identities: entry.mask(),
                                result: with_origin(results, unknown, self.tree.source_key(alias)),
                            };
                        }
                        if let Some(direct) = CompilerImport::of(self.tree.node(statement)) {
                            return match direct.callable(name) {
                                Some(binding) => identities(binding.identity.mask()),
                                None => Fact {
                                    effects: NO_EFFECTS,
                                    identities: PythonIdentity::INERT_VALUE.mask(),
                                    result: results.scalar(crate::value::Scalar::None, false),
                                },
                            };
                        }
                        let member = match provider {
                            // A deferred binding keeps the possible target
                            // alongside the open result of resolving it.
                            Some(module) if *is_lazy && is_compiler_intrinsics_module(module) => {
                                compiler_intrinsic_callable(name)
                                    .map_or(OTHER_IDENTITY, |binding| binding.identity.mask())
                            }
                            Some(module)
                                if self.provider_is_canonical(&format!("{module}.{name}")) =>
                            {
                                self.member_value(self.import_identity(module, at), name, at)
                            }
                            _ => OTHER_IDENTITY,
                        };
                        (member, *is_lazy)
                    }
                    _ => return identities(OTHER_IDENTITY),
                };
                // A deferred declaration retains its possible targets for reachability,
                // but the provider at declaration cannot prove the value at resolution.
                Fact {
                    effects: NO_EFFECTS,
                    identities: if deferred {
                        candidate | OTHER_IDENTITY
                    } else {
                        candidate
                    },
                    result: with_origin(results, unknown, self.tree.source_key(alias)),
                }
            }
            WriteSource::Definition(node) => {
                // The definition's own result carries its identities
                // (`_deferred_function_result`, the class result), so an
                // element read of a display that holds it keeps them.
                let mask = match self.tree.node(node) {
                    Node::FunctionDef { decorator_list, .. } if decorator_list.is_empty() => {
                        PythonIdentity::USER_FUNCTION.mask()
                    }
                    Node::FunctionDef { .. } => {
                        PythonIdentity::USER_FUNCTION.mask() | OTHER_IDENTITY
                    }
                    Node::ClassDef { .. } => PythonIdentity::USER_CLASS.mask() | OTHER_IDENTITY,
                    _ => OTHER_IDENTITY,
                };
                let mut result = match self.tree.node(node) {
                    Node::FunctionDef { .. } => self.function_result(results, node),
                    Node::ClassDef { .. } if self.classes_final => {
                        self.class_creation(results, node)
                    }
                    Node::ClassDef { .. } => {
                        // Until the definer settles, the class is only its
                        // own source and its creation runs its body.
                        let key = self.tree.source_key(node);
                        let mut fields = results.fields();
                        fields.source_origins = results.intern_keys(vec![key]);
                        fields.deferred = results.intern_deferred(vec![Deferred {
                            source: key,
                            phase: DemandPhase::Class,
                            argument_call: None,
                        }]);
                        results.make(fields)
                    }
                    _ => {
                        let mut fields = results.fields();
                        fields.source_origins =
                            results.intern_keys(vec![self.tree.source_key(node)]);
                        results.make(fields)
                    }
                };
                // A settled class statement knows whether its value is exactly
                // the class it creates (`class_result`). A creation it could
                // not follow keeps the unknown identity.
                let exact = PythonIdentity::USER_CLASS.mask();
                let mask = match self.tree.node(node) {
                    Node::ClassDef { decorator_list, .. }
                        if self.classes_final
                            && decorator_list.is_empty()
                            && results.get(result).identities == exact =>
                    {
                        exact
                    }
                    _ => mask,
                };
                let mut fields = results.fields_of(result);
                fields.identities = mask;
                result = results.make(fields);
                if let Some(wrapper) = self.function_wrapper(results, node, result) {
                    return wrapper;
                }
                if !self.inert_wrappers.contains(&node) {
                    result = self.apply_source_decorators(results, node, result);
                }
                Fact {
                    effects: NO_EFFECTS,
                    identities: mask,
                    result,
                }
            }
            WriteSource::TypeAlias(_) => identities(PythonIdentity::INERT_VALUE.mask()),
            WriteSource::NamespaceItem(call) => self.namespace_item(results, call),
            WriteSource::Iteration(iterable_node) => {
                let iterable = self.expression(results, iterable_node);
                if iterable.identities.is_empty() {
                    return Fact {
                        effects: NO_EFFECTS,
                        identities: IdentityMask::EMPTY,
                        result: unknown,
                    };
                }
                // The loop or comprehension target reads the element
                // (`_source_element_result` keyed by `target`).
                let read = match self
                    .tree
                    .parent(iterable_node)
                    .map(|parent| self.tree.node(parent))
                {
                    Some(Node::For {
                        target, is_async, ..
                    })
                    | Some(Node::Comprehension {
                        target, is_async, ..
                    }) => ElementRead {
                        source: self.tree.source_key(*target),
                        protocol: if *is_async {
                            ElementProtocol::AsyncIterate
                        } else {
                            ElementProtocol::Iterate
                        },
                        key: None,
                    },
                    _ => {
                        let Event::Write { node, .. } = event(self.table, self.scope, at) else {
                            unreachable!("a write value names a write event")
                        };
                        ElementRead {
                            source: self.tree.source_key(*node),
                            protocol: ElementProtocol::Iterate,
                            key: None,
                        }
                    }
                };
                let (identities, element) = match results.iterable_element(iterable.result) {
                    Some(element) => (results.get(element).identities, element),
                    None => (OTHER_IDENTITY, unknown),
                };
                Fact {
                    effects: NO_EFFECTS,
                    identities,
                    result: source_element(
                        results,
                        &mut self.elements,
                        read,
                        iterable.result,
                        element,
                    ),
                }
            }
            WriteSource::Element(container) => {
                let Event::Write { node, .. } = event(self.table, self.scope, at) else {
                    unreachable!("a write value names a write event")
                };
                let member = *node;
                self.element(results, container, member, at)
            }
            WriteSource::Augmented(value) => {
                let Some(Node::AugAssign { op, target, .. }) = self
                    .tree
                    .parent(value)
                    .map(|statement| self.tree.node(statement))
                else {
                    return identities(OTHER_IDENTITY);
                };
                let (op, target) = (*op, *target);
                let left = self.expression(results, target);
                let right = self.expression(results, value);
                if left.identities.is_empty() || right.identities.is_empty() {
                    return Fact {
                        effects: NO_EFFECTS,
                        identities: IdentityMask::EMPTY,
                        result: unknown,
                    };
                }
                for operand in [left.result, right.result] {
                    self.copies_contents(results, target, operand);
                }
                let result = results.binary(left.result, op, right.result);
                Fact {
                    effects: NO_EFFECTS,
                    identities: results.get(result).identities,
                    result,
                }
            }
            _ => identities(OTHER_IDENTITY),
        }
    }

    /// The binding a method call on a name leaves (`_call_semantics`): a
    /// builtin container method's receiver after the call
    /// (`MethodShape::receiver_after`) when no operand evaluated after the
    /// receiver may run code or write objects (`receiver_boundary`); the
    /// binding as the call left it otherwise, its mutable contents expired
    /// when the call may have written them.
    pub(super) fn receiver_update(
        &mut self,
        results: &mut Results,
        call: NodeId,
        at: EventRef,
    ) -> Resolution {
        let Node::Call {
            func,
            args,
            keywords,
        } = self.tree.node(call)
        else {
            unreachable!("a receiver update names a call")
        };
        let (args, keywords) = (args.clone(), keywords.clone());
        let Node::Attribute {
            value: receiver,
            attr,
            ..
        } = self.tree.node(*func)
        else {
            unreachable!("a receiver update calls a method")
        };
        let (receiver, attr) = (*receiver, attr.clone());
        let Some((_, _, value)) = self.reads.get(&receiver).copied() else {
            unreachable!("the receiver name is read")
        };
        let previous = self.resolve(results, value);
        if previous.identities.is_empty() {
            return previous;
        }
        // The binding the update replaces: the receiver after the call's
        // effect points.
        let replaced = self.table.graphs[self.scope.index()]
            .ssa()
            .displaced(at)
            .expect("a receiver update replaces a binding");
        let unchanged = self.resolve(results, replaced);
        let tree = self.tree;
        let boundary = args.iter().chain(&keywords).any(|&operand| {
            tree.walk(operand).into_iter().any(|node| {
                self.table.owner(node) == self.scope
                    && matches!(
                        tree.node(node),
                        Node::Call { .. }
                            | Node::Attribute { .. }
                            | Node::Subscript { .. }
                            | Node::BinOp { .. }
                            | Node::FormattedValue { .. }
                            | Node::Interpolation { .. }
                            | Node::Await { .. }
                            | Node::Yield { .. }
                            | Node::YieldFrom { .. }
                            | Node::Starred { .. }
                    )
                    || matches!(tree.node(node), Node::UnaryOp { op, .. }
                        if *op != ruff_python_ast::UnaryOp::Not)
                    // Identity tests call nothing; other comparisons may.
                    || matches!(tree.node(node), Node::Compare { ops, .. }
                        if ops.iter().any(|op| !matches!(
                            op,
                            ruff_python_ast::CmpOp::Is | ruff_python_ast::CmpOp::IsNot
                        )))
            })
        });
        if boundary {
            return unchanged;
        }
        let mut arguments = Vec::with_capacity(args.len() + keywords.len());
        for &argument in &args {
            arguments.push(self.expression(results, argument));
        }
        for &keyword in &keywords {
            if let Node::Keyword { value, .. } = tree.node(keyword) {
                arguments.push(self.expression(results, *value));
            }
        }
        if arguments.iter().any(|fact| fact.identities.is_empty()) {
            return unchanged;
        }
        let shaped = Self::shape_arguments(tree, &args, &keywords, &arguments);
        match builtin_method_call_shape(
            results,
            tree.target.unicode(),
            previous.result,
            &attr,
            &shaped,
        )
        .and_then(|shape| shape.receiver_after)
        {
            Some(after) => Resolution {
                identities: previous.identities,
                result: results.for_publication(after),
                clean: true,
                star_clean: true,
            },
            None => unchanged,
        }
    }

    /// What a keyed `globals()` method leaves in its key's binding: the
    /// store (`pop` deletes, `setdefault` binds when absent) when the receiver
    /// is the module's exact dictionary, the previous binding otherwise.
    pub(super) fn namespace_item(&mut self, results: &mut Results, call: NodeId) -> Fact {
        let previous = match self.reads.get(&call).copied() {
            Some((_, _, value)) => self.resolve(results, value),
            None => {
                return Fact {
                    effects: NO_EFFECTS,
                    identities: OTHER_IDENTITY,
                    result: results.unknown,
                };
            }
        };
        let keep = Fact {
            effects: NO_EFFECTS,
            identities: previous.identities,
            result: previous.result,
        };
        let Some((_, method)) = globals_keyed_call(self.tree, call) else {
            return keep;
        };
        let Some(receiver) = self.globals_receiver(results, call) else {
            return keep;
        };
        if receiver.identities.is_empty() {
            return Fact {
                effects: NO_EFFECTS,
                identities: IdentityMask::EMPTY,
                result: results.unknown,
            };
        }
        if !self.exact_globals(results, receiver) {
            return keep;
        }
        match method {
            "pop" => Fact {
                effects: NO_EFFECTS,
                identities: UNBOUND_IDENTITY,
                result: results.unknown,
            },
            _ => {
                // setdefault: binds the default only where the key is absent.
                let Node::Call { args, .. } = self.tree.node(call) else {
                    return keep;
                };
                let default = match args.get(1).copied() {
                    Some(default) => self.expression(results, default),
                    None => Fact {
                        effects: NO_EFFECTS,
                        identities: PythonIdentity::INERT_VALUE.mask(),
                        result: results.scalar(crate::value::Scalar::None, true),
                    },
                };
                if !previous.identities.intersects(UNBOUND_IDENTITY) {
                    keep
                } else if previous.identities == UNBOUND_IDENTITY {
                    default
                } else {
                    Fact {
                        effects: NO_EFFECTS,
                        identities: (previous.identities & !UNBOUND_IDENTITY) | default.identities,
                        result: results.join(&[previous.result, default.result]),
                    }
                }
            }
        }
    }

    /// The element `member` of an unpacking target `container` receives.
    pub(super) fn element(
        &mut self,
        results: &mut Results,
        container: NodeId,
        member: NodeId,
        at: EventRef,
    ) -> Fact {
        let unknown = Fact {
            effects: NO_EFFECTS,
            identities: OTHER_IDENTITY,
            result: results.unknown,
        };
        let Some(&source) = self.table.graphs[self.scope.index()]
            .cfg()
            .target_sources
            .get(&container)
        else {
            return unknown;
        };
        if matches!(self.tree.node(container), Node::Starred { .. }) {
            // `*rest` receives the starred member of its tuple target.
            return match source {
                WriteSource::Element(tuple) => self.element(results, tuple, container, at),
                _ => unknown,
            };
        }
        let elts = match self.tree.node(container) {
            Node::Tuple { elts, .. } | Node::List { elts, .. } => elts.clone(),
            _ => return unknown,
        };
        // A nested target is itself an element of its parent target.
        let owner = match source {
            WriteSource::Element(parent) => self.element(results, parent, container, at),
            _ => self.written(results, source, at),
        };
        if owner.identities.is_empty() {
            return Fact {
                effects: NO_EFFECTS,
                identities: IdentityMask::EMPTY,
                result: results.unknown,
            };
        }
        let starred = elts
            .iter()
            .position(|&element| matches!(self.tree.node(element), Node::Starred { .. }));
        let Some(index) = elts.iter().position(|&element| element == member) else {
            return unknown;
        };
        // Each unpacked target reads one element of its source value
        // (`_source_element_result`, protocol `iterate`).
        let read = ElementRead {
            source: self.tree.source_key(member),
            protocol: ElementProtocol::Iterate,
            key: None,
        };
        let star = starred == Some(index);
        match results.unpack(owner.result, elts.len(), starred) {
            // `*rest` receives the list unpacking builds, not an element.
            Some(members) if star => Fact {
                effects: NO_EFFECTS,
                identities: results.get(members[index]).identities,
                result: members[index],
            },
            Some(members) => Fact {
                effects: NO_EFFECTS,
                identities: results.get(members[index]).identities,
                result: source_element(
                    results,
                    &mut self.elements,
                    read,
                    owner.result,
                    members[index],
                ),
            },
            None => {
                // An unknown iterable: each target reads one element; the
                // starred target's list carries no provenance of its own.
                let unknown = results.unknown;
                let element =
                    source_element(results, &mut self.elements, read, owner.result, unknown);
                Fact {
                    effects: NO_EFFECTS,
                    identities: OTHER_IDENTITY,
                    result: if star { unknown } else { element },
                }
            }
        }
    }

    pub(super) fn import_identity(&self, module: &str, at: EventRef) -> IdentityMask {
        let identity = if is_compiler_intrinsics_module(module) {
            Some(PythonIdentity::INTRINSICS_MODULE)
        } else {
            canonical_import_identity(module)
        };
        let Some(identity) = identity else {
            return OTHER_IDENTITY;
        };
        if self.provider_is_canonical(module) && self.canonical_imports_available(at) {
            identity.mask()
        } else {
            identity.mask() | OTHER_IDENTITY
        }
    }

    /// `_member_value` for the canonical member rows.
    pub(super) fn member_value(
        &self,
        base: IdentityMask,
        member: &str,
        at: EventRef,
    ) -> IdentityMask {
        let rows = canonical_member_identities(member);
        let asked = rows
            .iter()
            .filter(|(owner, ..)| base.intersects(owner.mask()))
            .fold(MemberMask::EMPTY, |asked, &(_, _, guard)| {
                asked | guard.mask()
            });
        let members = self.invalid_members_at(at, asked);
        let mut value = IdentityMask::EMPTY;
        for &(owner, identity, guard) in rows {
            if base.intersects(owner.mask()) {
                value |= guarded_member_identity(members, base, owner, identity, guard);
            }
        }
        if value.is_empty() {
            return OTHER_IDENTITY;
        }
        if base.intersects(OTHER_IDENTITY) {
            value |= OTHER_IDENTITY;
        }
        value
    }

    /// The fact of one global name read (`_resolve_name`), with its result.
    pub(super) fn name_read(
        &mut self,
        results: &mut Results,
        at: EventRef,
        var: Var,
        value: ValueId,
    ) -> (NameFact, ResultId) {
        let Event::Read { node, .. } = event(self.table, self.scope, at) else {
            unreachable!("a read value names a read event")
        };
        let node = *node;
        let mut resolution = self.resolve(results, value);
        let class_local = var.storage == Storage::ClassNamespace;
        let lookup = self.table.scopes.symbols().resolve(node).lookup;
        let class_lookup =
            lookup == crate::symtable::Lookup::Class && self.class_namespace_open(at);
        let live_annotation_lookup = lookup == crate::symtable::Lookup::ClassMapping;
        if class_lookup || live_annotation_lookup {
            // A dynamic class lookup, or a later read of the live annotation
            // namespace, may observe a value supplied after the class body ran.
            resolution = Resolution {
                identities: OTHER_IDENTITY | UNBOUND_IDENTITY,
                result: results.without_value_facts(resolution.result),
                clean: false,
                star_clean: true,
            };
            let (mut identities, result) = (resolution.identities, resolution.result);
            let mut fallback = match var.name.catalog().and_then(Symbol::builtin) {
                Some((identity, guard)) => guarded_member_identity(
                    self.invalid_members_at(at, guard.mask()),
                    PythonIdentity::BUILTINS_MODULE.mask(),
                    PythonIdentity::BUILTINS_MODULE,
                    identity,
                    guard,
                ),
                None => OTHER_IDENTITY | UNBOUND_IDENTITY,
            };
            if self.builtins_rebindable {
                fallback |= OTHER_IDENTITY;
            }
            if !live_annotation_lookup || !matches!(var.storage, Storage::Cell(_)) {
                identities = (identities & !UNBOUND_IDENTITY) | fallback;
            }
            return (
                NameFact {
                    node,
                    identities,
                    invalidated: true,
                    bound: true,
                },
                results.without_value_facts(result),
            );
        }
        // A slot is dirty when a callback that may rebind it ran since its
        // write (its taint domain: module globals a callback may write, and
        // every class-namespace entry) or a star import did (any module slot).
        // A captured cell joins the callback taint domain once a closure
        // over it exists (`_activation_slot_bindings` registers it when the
        // definition runs): a callback may rebind it through that closure.
        let cell = self.cell_exposed(var, at);
        let admits = match var.storage {
            Storage::Global => self.callback.admits(var.name),
            Storage::ClassNamespace | Storage::TypeParameterCell(_) | Storage::UnresolvedOwner => {
                true
            }
            Storage::Cell(_) => cell,
            Storage::Fast => false,
        };
        let callback_dirty = admits && !resolution.clean;
        let dirty = callback_dirty || !resolution.star_clean;
        let (mut identities, mut result) = self.public_view(
            results,
            var,
            resolution,
            class_local
                || cell
                || (self.initializer_globals && var.storage == Storage::Global)
                || self.has_slot(var),
            dirty,
        );
        if class_local && identities.intersects(UNBOUND_IDENTITY) {
            // LOAD_NAME: an unbound class-local name falls back to the
            // module's binding, not an enclosing class or cell.
            let fallback = match self
                .entries
                .get(&Var {
                    storage: Storage::Global,
                    isolate: None,
                    ..var
                })
                .copied()
            {
                Some(global) => {
                    let global_var = Var {
                        storage: Storage::Global,
                        ..var
                    };
                    let global_dirty =
                        (self.callback.admits(var.name) && !global.clean) || !global.star_clean;
                    self.public_view(
                        results,
                        global_var,
                        global,
                        self.initializer_globals || self.has_slot(global_var),
                        global_dirty,
                    )
                }
                None => {
                    let unwritten = self.unwritten(results, Storage::Global);
                    (unwritten.identities, unwritten.result)
                }
            };
            if identities == UNBOUND_IDENTITY {
                (identities, result) = fallback;
            } else {
                identities = (identities & !UNBOUND_IDENTITY) | fallback.0;
                result = results.join(&[result, fallback.1]);
            }
        }
        let bound = identities != UNBOUND_IDENTITY;
        if identities.intersects(UNBOUND_IDENTITY) {
            let mut fallback = match var.name.catalog().and_then(Symbol::builtin) {
                Some((identity, guard)) => guarded_member_identity(
                    self.invalid_members_at(at, guard.mask()),
                    PythonIdentity::BUILTINS_MODULE.mask(),
                    PythonIdentity::BUILTINS_MODULE,
                    identity,
                    guard,
                ),
                None => OTHER_IDENTITY | UNBOUND_IDENTITY,
            };
            if self.builtins_rebindable {
                fallback |= OTHER_IDENTITY;
            }
            let unknown = results.unknown;
            result = if identities == UNBOUND_IDENTITY {
                unknown
            } else {
                results.join(&[result, unknown])
            };
            identities = (identities & !UNBOUND_IDENTITY) | fallback;
        }
        let mut invalidated = callback_dirty || !resolution.star_clean;
        if self.activation_lookup(var) {
            // Another globals mapping may hold any value under the name.
            identities |= OTHER_IDENTITY;
            invalidated = true;
        }
        let silently_bound = self.silently_bound(var, at);
        if silently_bound {
            // The value may be another one. The callables that the name's own
            // bindings publish stay possible origins.
            identities |= OTHER_IDENTITY;
        }
        if invalidated || silently_bound {
            result = results.without_value_facts(result);
        }
        (
            NameFact {
                node,
                identities,
                invalidated,
                bound,
            },
            result,
        )
    }

    /// Whether a callback may rebind cell `var` at read `at`: a free cell of
    /// an activation always; a scope's own cell once a nested definition
    /// that captures it may have run (a capture event reaches `at`).
    pub(super) fn cell_exposed(&mut self, var: Var, at: EventRef) -> bool {
        let Storage::Cell(owner) = var.storage else {
            return false;
        };
        let owner_node = self.table.scopes.scope(owner).node;
        let owned_inline = matches!(
            self.tree.node(owner_node),
            Node::ListComp { .. } | Node::SetComp { .. } | Node::DictComp { .. }
        ) && self.table.owner(owner_node) == self.scope;
        if owner != self.scope && !owned_inline {
            return true;
        }
        let (table, scope, tree) = (self.table, self.scope, self.tree);
        let points = self
            .capture_points
            .entry(var)
            .or_insert_with(|| {
                table.graphs[scope.index()]
                    .ssa()
                    .reads
                    .iter()
                    .filter(|&&(capture, _)| {
                        matches!(event(table, scope, capture),
                            Event::Read { node, var: read } if *read == var
                                && matches!(tree.node(*node),
                                    Node::FunctionDef { .. } | Node::Lambda { .. }
                                        | Node::ClassDef { .. } | Node::GeneratorExp { .. }))
                    })
                    .map(|&(capture, _)| capture)
                    .collect()
            })
            .clone();
        points.into_iter().any(|capture| {
            (capture.block == at.block && capture.index < at.index)
                || self.block_reaches(capture.block, at.block)
        })
    }

    /// Whether a path from the end of block `from` reaches block `to`.
    pub(super) fn block_reaches(&mut self, from: BlockId, to: BlockId) -> bool {
        let cfg = self.table.graphs[self.scope.index()].cfg();
        self.reach
            .entry(from)
            .or_insert_with(|| blocks_after(cfg, from))[to.index()]
    }

    /// `_BindingResolution.public`: a dirty slot may hold whatever was
    /// stored since its write, so it reads as its value or OTHER, without
    /// value facts.
    pub(super) fn public_view(
        &mut self,
        results: &mut Results,
        var: Var,
        resolution: Resolution,
        has_slot: bool,
        dirty: bool,
    ) -> (IdentityMask, ResultId) {
        let _ = var;
        if dirty && has_slot {
            (
                resolution.identities | OTHER_IDENTITY,
                results.without_value_facts(resolution.result),
            )
        } else {
            (resolution.identities, resolution.result)
        }
    }
}
