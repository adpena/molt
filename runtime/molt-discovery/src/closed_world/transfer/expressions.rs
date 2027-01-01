//! Expression evaluation: each expression's fact, member reads, displays,
//! comprehensions and formatting.

use super::*;
use crate::SourceKind;

impl<'a> Evaluator<'a> {
    /// The expression statement that discards `node`'s value: its own
    /// statement, or through the branches of enclosing conditional and
    /// boolean expressions that are that statement's value.
    pub(super) fn discarding_statement(&self, node: NodeId) -> Option<NodeId> {
        let mut current = node;
        loop {
            let parent = self.tree.parent(current)?;
            match self.tree.node(parent) {
                Node::Expr { .. } => return Some(parent),
                Node::IfExp { test, .. } if *test != current => current = parent,
                Node::BoolOp { .. } => current = parent,
                _ => return None,
            }
        }
    }

    /// What an expression evaluates to (`_eval_expr`).
    pub(super) fn expression(&mut self, results: &mut Results, node: NodeId) -> Fact {
        if let Some(&known) = self
            .expressions
            .get(&node)
            .or_else(|| self.enclosing_facts.get(&node))
        {
            return known;
        }
        self.evaluating.insert(node);
        let mut fact = self.evaluate(results, node);
        self.evaluating.remove(&node);
        let tree = self.tree;
        match tree.node(node) {
            Node::Name { id, .. } => self.importer_source(tree.source_key(node), id),
            Node::Constant {
                value: crate::Constant::Str(text),
            } => {
                if let Some(text) = text.as_utf8() {
                    self.importer_source(tree.source_key(node), text);
                }
            }
            _ => {}
        }
        // `_record_expression`: a name or attribute whose only identity is
        // the static `False` constant (`typing.TYPE_CHECKING`) is that scalar,
        // and one with a static string or integer value is that scalar: a
        // known value carries no source provenance. A static value flows
        // from literals and proven arguments (`PythonStaticValue`), not from
        // a call's result, so only a value whose provenance is parameters
        // is static.
        if matches!(
            self.tree.node(node),
            Node::Name { .. } | Node::Attribute { .. }
        ) {
            let attribute = matches!(self.tree.node(node), Node::Attribute { .. });
            let data = results.get(fact.result);
            let static_provenance = results
                .keys(data.source_origins)
                .iter()
                .all(|origin| origin.kind == SourceKind::Arg);
            if fact.identities == PythonIdentity::STATIC_FALSE.mask() {
                fact.result = results.scalar(
                    crate::value::Scalar::Bool(false),
                    attribute || fact.effects != NO_EFFECTS,
                );
            } else if static_provenance
                && let Some(crate::facts::result::LiteralKey(
                    value @ (crate::value::Scalar::Str(_) | crate::value::Scalar::Int(_)),
                )) = data.value.clone()
            {
                fact.result = results.scalar(value, true);
            }
        }
        // `_record_expression` seals the result with the expression's own
        // identities, so a display or element read of it sees them.
        if !fact.identities.is_empty() && results.get(fact.result).identities != fact.identities {
            let mut fields = results.fields_of(fact.result);
            fields.identities = fact.identities;
            fact.result = results.make(fields);
        }
        // A value that may be a followed callable is a source of its own
        // (`source_callables`): its call sites carry its value's flow.
        if fact.identities.intersects(SOURCE_CALLABLE_IDENTITIES) {
            let key = self.tree.source_key(node);
            fact.result = with_origin(results, fact.result, key);
        }
        // `getattr` used as a value selects a member where a later call of
        // it runs. A direct call is `reflective_member_call`.
        if fact
            .identities
            .intersects(PythonIdentity::BUILTIN_GETATTR.mask())
            && !self.tree.parent(node).is_some_and(
                |parent| matches!(self.tree.node(parent), Node::Call { func, .. } if *func == node),
            )
        {
            let key = self.tree.source_key(node);
            self.runtime_values.insert((key, RuntimeValue::Reflector));
            fact.result = with_origin(results, fact.result, key);
        }
        // A global lookup in a module with star imports may find a
        // star-bound name: it selects that name from the star-imported
        // modules, as an attribute read would (`star_export_lookup`).
        if let Node::Name { id, ctx: Ctx::Load } = self.tree.node(node)
            && !self.table.star_import_origins.is_empty()
            && self.reads.get(&node).is_some_and(|(_, var, _)| {
                matches!(var.storage, Storage::Global | Storage::ClassNamespace)
            })
        {
            let key = self.tree.source_key(node);
            fact.result = with_origin(results, fact.result, key);
            publish_attribute(
                &mut self.solved.attributes,
                key,
                id,
                &self.table.star_import_origins,
            );
        }
        // `_record_expression` publishes a loaded member whose value is a
        // source; a store or delete publishes the member it writes on an
        // exposed source owner (`_member_store_demand`).
        if let Node::Attribute { value, attr, ctx } = self.tree.node(node) {
            let (value, attr, ctx) = (*value, attr.clone(), *ctx);
            let read = is_loaded(self.tree, node)
                && results.get(fact.result).source_origins != results.empty_keys;
            if ctx != Ctx::Load {
                let owner = self.expression(results, value).result;
                self.member_store_dispatch(results, node, owner, fact.result);
            }
            if read || ctx != Ctx::Load {
                let owner = self.expression(results, value);
                let receivers = results
                    .keys(results.get(owner.result).exposed_source_origins)
                    .to_vec();
                if read || !receivers.is_empty() {
                    let site = self.tree.source_key(node);
                    publish_attribute(&mut self.attributes, site, &attr, &receivers);
                }
            }
        }
        if let Node::Subscript {
            value,
            slice,
            ctx: Ctx::Store | Ctx::Del,
        } = self.tree.node(node)
        {
            let (value, slice) = (*value, *slice);
            self.subscript_store(results, node, value, slice, fact.result);
        }
        // Raising normalizes or instantiates the exception and its cause,
        // which may run their Python.
        if let Some(statement) = self.tree.parent(node)
            && let Node::Raise { exc: Some(_), .. } = self.tree.node(statement)
        {
            let refs = crate::closed_world::deferred::operand_dispatch(
                results,
                crate::effects_generated::PYTHON_EFFECT_EXECUTES_ARBITRARY_PYTHON,
                &[fact.result],
                true,
                DemandPhase::Protocol,
            );
            self.record_operation(statement, refs);
        }
        if let Some(statement) = self.tree.parent(node)
            && let Node::AugAssign {
                target, value, op, ..
            } = self.tree.node(statement)
            && *target == node
        {
            let (value, op) = (*value, *op);
            self.inplace_operation(results, statement, node, value, op, fact);
        }
        if self.is_truth_test(node) {
            fact.effects |= self.truth_test_dispatch(results, node, fact);
        }
        // An expression statement discards its value (`POP_TOP`): releasing
        // it may run its finalizer. The graph evaluates a conditional or
        // boolean statement value branch by branch: each branch's value
        // may be the discarded one.
        if let Some(statement) = self.discarding_statement(node)
            && effects::identity_can_release(fact.identities)
            && results.get(fact.result).release_may_call
        {
            let release = crate::closed_world::deferred::RELEASE_CALLBACK_EFFECTS;
            fact.effects |= release;
            let refs = crate::closed_world::deferred::operand_dispatch(
                results,
                release,
                &[fact.result],
                true,
                DemandPhase::Protocol,
            );
            self.record_operation(statement, refs);
        }
        // `target |= value` may update the mapping the target loads
        // (`_mapping_write_execution` with no key).
        if let Some(parent) = self.tree.parent(node)
            && let Node::AugAssign {
                target,
                op: ruff_python_ast::Operator::BitOr,
                ..
            } = self.tree.node(parent)
            && *target == node
        {
            let origins = results
                .keys(results.get(fact.result).source_origins)
                .to_vec();
            if !origins.is_empty() {
                let write = ElementRead {
                    source: SourceKey {
                        kind: SourceKind::MappingWrite,
                        ..self.tree.source_key(node)
                    },
                    protocol: ElementProtocol::MappingWrite,
                    key: None,
                };
                record_element(&mut self.elements, write, origins);
            }
        }
        self.expressions.insert(node, fact);
        fact
    }

    pub(super) fn evaluate(&mut self, results: &mut Results, node: NodeId) -> Fact {
        let other = |results: &mut Results| Fact {
            effects: NO_EFFECTS,
            identities: OTHER_IDENTITY,
            result: results.unknown,
        };
        let bottom = |results: &mut Results| Fact {
            effects: NO_EFFECTS,
            identities: IdentityMask::EMPTY,
            result: results.unknown,
        };
        match self.tree.node(node) {
            Node::Constant { value } => {
                let identities = if matches!(value, Constant::False) {
                    PythonIdentity::STATIC_FALSE.mask()
                } else {
                    PythonIdentity::INERT_VALUE.mask()
                };
                Fact {
                    effects: NO_EFFECTS,
                    identities,
                    result: results.expression(self.tree, node, None),
                }
            }
            Node::Name { .. } => match self.reads.get(&node).copied() {
                Some((at, var, value)) => {
                    let (fact, mut result) = self.name_read(results, at, var, value);
                    // With no closed set of callback writers, a callback may
                    // have installed any module-owned callable here: the
                    // module escapes through the value (`_resolve_name`).
                    // When only the module's own computed stores open the
                    // premise, each store escapes the value it stores
                    // (`subscript_store`), so the read joins the static
                    // binding with values already demanded and the module
                    // does not escape. A foreign writer of an unspelled name,
                    // or another globals mapping (code rebinding), stores
                    // values no store here demands.
                    if (fact.invalidated || self.lookup_may_call(var))
                        && self.callback.is_unrestricted()
                        && (self.callback.foreign_unrestricted()
                            || !matches!(self.policy.code_rebinding, CodeRebinding::Closed))
                    {
                        let mut fields = results.fields_of(result);
                        let escape = results.intern_deferred(vec![module_escape(self.tree)]);
                        fields.deferred = results.union_deferred(fields.deferred, escape);
                        result = results.make(fields);
                    }
                    // A callback can bind a module slot after capture. Its direct
                    // stores and an attribute read on the module share a location.
                    if let Node::Name { id, .. } = self.tree.node(node)
                        && fact.invalidated
                        && var.storage == Storage::Global
                        && self.table.resolution.global_writes(var.name).is_some()
                    {
                        let site = self.tree.source_key(node);
                        let root = self.tree.source_key(Tree::ROOT);
                        result = with_origin(results, result, site);
                        publish_attribute(&mut self.attributes, site, id, &[root]);
                    }
                    // An unbound or rebound name may raise `NameError`; a
                    // lookup in a mapping that may run Python reads object
                    // state through it.
                    let mut effects =
                        if fact.identities.intersects(UNBOUND_IDENTITY) || fact.invalidated {
                            crate::effects_generated::PYTHON_EFFECT_RAISES
                        } else {
                            NO_EFFECTS
                        };
                    if self.lookup_may_call(var) {
                        effects |= crate::effects_generated::PYTHON_EFFECT_READS_OBJECT_STATE
                            | crate::effects_generated::PYTHON_EFFECT_EXECUTES_ARBITRARY_PYTHON
                            | crate::effects_generated::PYTHON_EFFECT_RAISES;
                    }
                    Fact {
                        effects,
                        identities: fact.identities,
                        result,
                    }
                }
                None => other(results),
            },
            Node::Attribute { value, attr, .. } => {
                let (value, attr) = (*value, attr.clone());
                let owner = self.expression(results, value);
                if !self.tree.parent(node).is_some_and(|call| {
                    crate::closed_world::cfg::globals_keyed_call(self.tree, call).is_some()
                }) {
                    self.computed_global(results, node, owner.result);
                }
                // A member read of a source value is a source of its own
                // (`source_attributes`); the member may be any value the
                // owner exposes, so it may run or resume what they hold.
                let result = self.member_result(results, node, &attr, owner.result);
                let identities = match self.point_of(node) {
                    Some(at) => self.member_value(owner.identities, &attr, at),
                    None => OTHER_IDENTITY,
                };
                // The build's `sys.platform` is a known string while the
                // member is unchanged (`_eval_expr`'s target platform read).
                if let Some(platform) = self.policy.target_sys_platform
                    && owner.identities == PythonIdentity::SYS_MODULE.mask()
                    && crate::catalog_generated::canonical_member_writes(&attr)
                        .iter()
                        .any(|&(member_owner, guards)| {
                            member_owner == PythonIdentity::SYS_MODULE
                                && guards.contains(&PythonMember::SYS_PLATFORM)
                        })
                    && self.point_of(node).is_some_and(|at| {
                        !self
                            .invalid_members_at(at, PythonMember::SYS_PLATFORM.mask())
                            .maybe
                            .intersects(PythonMember::SYS_PLATFORM.mask())
                    })
                {
                    let value = crate::value::Scalar::Str(platform.into());
                    return Fact {
                        effects: owner.effects | MEMBER_READ_EFFECTS,
                        identities: PythonIdentity::INERT_VALUE.mask(),
                        result: results.scalar(value, true),
                    };
                }
                let hooks = if is_loaded(self.tree, node) {
                    self.member_load_dispatch(results, node, owner.result, &attr, identities)
                } else {
                    NO_EFFECTS
                };
                Fact {
                    effects: owner.effects | MEMBER_READ_EFFECTS | hooks,
                    identities,
                    result,
                }
            }
            Node::BinOp { left, op, right } => {
                let (left, op, right) = (*left, *op, *right);
                let left = self.expression(results, left);
                let right = self.expression(results, right);
                if left.identities.is_empty() || right.identities.is_empty() {
                    return bottom(results);
                }
                // The left operand is retained across the right's evaluation
                // (`_result_after_retained_boundary`); the operator dispatches
                // both operands' protocols.
                let retained =
                    effects::after_retained_boundary(results, left.result, right.effects);
                let boundary =
                    effects::binary_operation_effects(results, retained, right.result, false);
                let dispatched = crate::closed_world::deferred::operand_dispatch(
                    results,
                    boundary,
                    &[retained, right.result],
                    true,
                    crate::facts::result::DemandPhase::Protocol,
                );
                self.record_deferred(node, dispatched);
                for operand in [left.result, right.result] {
                    self.copies_contents(results, node, operand);
                }
                let result = results.binary(retained, op, right.result);
                Fact {
                    effects: left.effects | right.effects | boundary,
                    identities: results.get(result).identities,
                    result,
                }
            }
            Node::Tuple { .. } | Node::List { .. } | Node::Set { .. } | Node::Dict { .. } => {
                let effects = if is_loaded(self.tree, node) {
                    self.display_effects(results, node)
                } else {
                    NO_EFFECTS
                };
                let result = self.static_result(results, node);
                Fact {
                    effects,
                    identities: PythonIdentity::INERT_VALUE.mask() | OTHER_IDENTITY,
                    result,
                }
            }
            Node::Subscript { value, slice, ctx } => {
                let (value, slice, load) = (*value, *slice, *ctx == Ctx::Load);
                let owner = self.expression(results, value);
                let index = self.expression(results, slice);
                if owner.identities.is_empty() || index.identities.is_empty() {
                    return bottom(results);
                }
                let result = self.static_result(results, node);
                let data = results.get(result);
                let identities = if data.kind == crate::facts::result::Kind::Unknown {
                    OTHER_IDENTITY
                } else {
                    data.identities
                };
                // A literal key is exact; a computed one may still take one
                // of a finite set of strings (`crate::string_set`, HF-1306).
                let key = match results.get(index.result).value.as_ref() {
                    Some(crate::facts::result::LiteralKey(crate::value::Scalar::Str(text))) => text
                        .as_utf8()
                        .map(|text| crate::string_set::StringSet::exact(text.into())),
                    _ => crate::string_set::string_set(self.tree, slice)
                        .or_else(|| closed_names(results, self.callback, index.result)),
                };
                let source = self.tree.source_key(node);
                match &key {
                    Some(key) => {
                        for name in &key.names {
                            self.importer_source(source, name);
                        }
                    }
                    None => self.computed_global(results, node, owner.result),
                }
                // A store or delete target writes the mapping, a projection
                // of its own (`_mapping_write_execution`); an augmented
                // target loads its element first.
                if !load {
                    let origins = results
                        .keys(results.get(owner.result).source_origins)
                        .to_vec();
                    let write = ElementRead {
                        source: SourceKey {
                            kind: SourceKind::MappingWrite,
                            ..source
                        },
                        protocol: ElementProtocol::MappingWrite,
                        key: key.clone(),
                    };
                    if !origins.is_empty() {
                        record_element(&mut self.elements, write, origins);
                    }
                }
                let augmented = self.tree.parent(node).is_some_and(|parent| {
                    matches!(self.tree.node(parent), Node::AugAssign { target, .. } if *target == node)
                });
                // A load selects an element; a slice selects a sequence
                // whose provenance its shape carries.
                let result = if (load || augmented)
                    && !matches!(self.tree.node(slice), Node::Slice { .. })
                {
                    let read = ElementRead {
                        source,
                        protocol: ElementProtocol::Subscript,
                        key,
                    };
                    source_element(results, &mut self.elements, read, owner.result, result)
                } else {
                    result
                };
                if !(load || augmented) {
                    return Fact {
                        effects: NO_EFFECTS,
                        identities,
                        result,
                    };
                }
                let result = if owner
                    .identities
                    .intersects(PythonIdentity::SYS_MODULES.mask())
                {
                    with_origin(results, result, source)
                } else {
                    result
                };
                let (effects, mut result) = self.subscription(results, node, owner, index, result);
                // Subscribing an exact builtin gives a native generic alias
                // or raises.
                if PythonIdentity::ALL.into_iter().any(|identity| {
                    identity.mask() == owner.identities
                        && crate::catalog_generated::builtin_guard_mask(identity).is_some()
                }) {
                    let mut fields = results.fields_of(result);
                    fields.class_call_proofs |= crate::facts::result::NATIVE_INSTANCE;
                    result = results.make(fields);
                }
                Fact {
                    effects,
                    identities,
                    result,
                }
            }
            Node::ListComp { .. } | Node::SetComp { .. } | Node::DictComp { .. } => {
                // A fresh builtin container whose element is the payload's
                // value (`static_expression_result`).
                let effects = self.comprehension_effects(results, node);
                let result = self.static_result(results, node);
                Fact {
                    effects,
                    identities: OTHER_IDENTITY,
                    result,
                }
            }
            Node::Lambda { args, .. } => {
                // `_deferred_function_result`: the definition is its
                // value's source; the defaults evaluate now.
                let effects = self.defaults_effects(results, *args)
                    | crate::effects_generated::PYTHON_EFFECT_ALLOCATES;
                Fact {
                    effects,
                    identities: PythonIdentity::USER_FUNCTION.mask(),
                    result: self.function_result(results, node),
                }
            }
            Node::GeneratorExp { elt, .. } => {
                // A generator expression's evaluation (`_eval_comprehension`):
                // the expression is its value's only source, and the value
                // exposes what its body may yield (`static_expression_result`
                // over the body's element).
                let elt = *elt;
                let key = self.tree.source_key(node);
                let mut result = results.unknown;
                if let Some(mut body) = self.activation_body(results, node) {
                    let mut yielded = Yielded {
                        body: &mut body,
                        elt,
                    };
                    result = results.expression(self.tree, node, Some(&mut yielded));
                }
                let effects = self.comprehension_effects(results, node);
                self.generator_creation(results, node);
                // The generator resumes its body when advanced; it has no
                // attribute hooks of its own.
                let mut fields = results.fields_of(result);
                fields.source_origins = results.intern_keys(vec![key]);
                fields.deferred = results.intern_deferred(vec![Deferred {
                    source: key,
                    phase: DemandPhase::Resume,
                    argument_call: None,
                }]);
                fields.deferred_complete = true;
                fields.attribute_hooks = Some(results.intern_deferred(Vec::new()));
                Fact {
                    effects,
                    identities: OTHER_IDENTITY,
                    result: results.make(fields),
                }
            }
            Node::Await { value } | Node::YieldFrom { value } => {
                // The completion's value is a source of its own when the
                // awaited or delegated value is one (`source_completions`);
                // awaiting or delegating runs the value's protocol.
                let awaits = matches!(self.tree.node(node), Node::Await { .. });
                let value = self.expression(results, *value);
                if value.identities.is_empty() {
                    return bottom(results);
                }
                let phase = if awaits {
                    crate::facts::result::DemandPhase::Await
                } else {
                    crate::facts::result::DemandPhase::Iterate
                };
                let data = results.get(value.result);
                let mut refs: Vec<crate::facts::result::Deferred> = results
                    .keys(data.source_origins)
                    .iter()
                    .map(|&source| crate::facts::result::Deferred {
                        source,
                        phase,
                        argument_call: None,
                    })
                    .collect();
                for reference in results.deferred_set(data.deferred) {
                    if matches!(
                        reference.phase,
                        crate::facts::result::DemandPhase::Resume
                            | crate::facts::result::DemandPhase::Escape
                    ) {
                        refs.push(crate::facts::result::Deferred {
                            source: reference.source,
                            phase: if reference.source.kind == SourceKind::Module {
                                crate::facts::result::DemandPhase::Escape
                            } else {
                                phase
                            },
                            argument_call: None,
                        });
                    }
                }
                self.record_deferred(node, refs);
                let effects = value.effects | SUSPENSION_EFFECTS;
                let origins = results
                    .keys(results.get(value.result).source_origins)
                    .to_vec();
                let result = if origins.is_empty() {
                    results.unknown
                } else {
                    let key = self.tree.source_key(node);
                    let row = self.completions.entry(key).or_default();
                    row.extend(origins);
                    row.sort();
                    row.dedup();
                    with_only_origin(results, results.unknown, key)
                };
                Fact {
                    effects,
                    identities: OTHER_IDENTITY,
                    result,
                }
            }
            Node::Yield { value } => {
                let effects = match *value {
                    Some(value) => self.expression(results, value).effects,
                    None => NO_EFFECTS,
                };
                Fact {
                    effects: effects | SUSPENSION_EFFECTS,
                    identities: OTHER_IDENTITY,
                    result: results.unknown,
                }
            }
            Node::NamedExpr { value, .. } => {
                let value = *value;
                self.expression(results, value)
            }
            Node::Starred { value, .. } => {
                // Unpacking iterates a value that is not a builtin container,
                // and runs the iteration protocol of what it unpacks (a call
                // argument's expansion is the call's step, not this node's).
                let value = *value;
                let mut fact = self.expression(results, value);
                fact.effects |= effects::iterable_unpack_effects(results.get(fact.result).kind);
                let call_argument = self
                    .tree
                    .parent(node)
                    .is_some_and(|parent| matches!(self.tree.node(parent), Node::Call { .. }));
                if !call_argument && is_loaded(self.tree, node) {
                    let refs = iteration_rows(results, fact.result, false);
                    self.record_deferred(node, refs);
                }
                fact
            }
            Node::JoinedStr { values } | Node::TemplateStr { values } => {
                let values = values.clone();
                self.formatting(results, &values)
            }
            Node::FormattedValue {
                value, format_spec, ..
            }
            | Node::Interpolation {
                value, format_spec, ..
            } => {
                let value = *value;
                let children: Vec<NodeId> = std::iter::once(value).chain(*format_spec).collect();
                if matches!(self.tree.node(node), Node::Interpolation { .. }) {
                    // The template keeps the value, and any reader can take it.
                    let kept = self.expression(results, value).result;
                    let refs = crate::closed_world::deferred::operand_dispatch(
                        results,
                        NO_EFFECTS,
                        &[kept],
                        true,
                        crate::facts::result::DemandPhase::Escape,
                    );
                    self.record_deferred(node, refs);
                }
                self.formatting(results, &children)
            }
            Node::UnaryOp {
                op: ruff_python_ast::UnaryOp::Not,
                ..
            } => {
                let result = self.static_result(results, node);
                Fact {
                    effects: NO_EFFECTS,
                    identities: PythonIdentity::INERT_VALUE.mask(),
                    result,
                }
            }
            Node::UnaryOp { op, operand } => {
                let (invert, operand) = (*op == ruff_python_ast::UnaryOp::Invert, *operand);
                let operand = self.expression(results, operand);
                let boundary = effects::unary_operation_effects(results, operand.result, invert);
                let dispatched = crate::closed_world::deferred::operand_dispatch(
                    results,
                    boundary,
                    &[operand.result],
                    false,
                    crate::facts::result::DemandPhase::Protocol,
                );
                self.record_deferred(node, dispatched);
                let result = self.static_result(results, node);
                let identities = if results.get(result).kind.is_exact_scalar() {
                    PythonIdentity::INERT_VALUE.mask()
                } else {
                    OTHER_IDENTITY
                };
                Fact {
                    effects: operand.effects | boundary,
                    identities,
                    result,
                }
            }
            Node::IfExp { test, body, orelse } => {
                let (test, body, orelse) = (*test, *body, *orelse);
                let test = self.expression(results, test);
                let body = self.expression(results, body);
                let orelse = self.expression(results, orelse);
                let effects = test.effects
                    | match results.get(test.result).truth {
                        Some(true) => body.effects,
                        Some(false) => orelse.effects,
                        None => body.effects | orelse.effects,
                    };
                Fact {
                    effects,
                    identities: body.identities | orelse.identities,
                    result: results.join(&[body.result, orelse.result]),
                }
            }
            Node::BoolOp { op, values } => {
                let (and, values) = (*op == ruff_python_ast::BoolOp::And, values.clone());
                let mut identities = IdentityMask::EMPTY;
                let mut joined = Vec::new();
                let mut effects = NO_EFFECTS;
                let mut running = true;
                for value in values {
                    let fact = self.expression(results, value);
                    identities |= fact.identities;
                    joined.push(fact.result);
                    // A value whose static truth ends the chain leaves the
                    // rest unrun.
                    if running {
                        effects |= fact.effects;
                        running = results.get(fact.result).truth != Some(!and);
                    }
                }
                Fact {
                    effects,
                    identities,
                    result: results.join(&joined),
                }
            }
            Node::Compare {
                left,
                ops,
                comparators,
            } => {
                let (left, ops, comparators) = (*left, ops.clone(), comparators.clone());
                let left_fact = self.expression(results, left);
                if left_fact.identities.is_empty() {
                    return bottom(results);
                }
                let mut identities = IdentityMask::EMPTY;
                let mut total = left_fact.effects;
                let mut left_value = left_fact.result;
                let class_scope = self.table.scopes.scope(self.scope).kind
                    == crate::closed_world::scope::ScopeKind::Class;
                for (index, (operator, comparator)) in ops.iter().zip(&comparators).enumerate() {
                    let right = self.expression(results, *comparator);
                    if right.identities.is_empty() {
                        return bottom(results);
                    }
                    total |= right.effects;
                    left_value =
                        effects::after_retained_boundary(results, left_value, right.effects);
                    let comparison = results.comparison(left_value, *operator, right.result);
                    let data = results.get(comparison);
                    let final_operator = index == ops.len() - 1;
                    // The comparison's own boundary, then the release of
                    // operands no binding holds (`_eval_expr`'s Compare).
                    let mut boundary = NO_EFFECTS;
                    if !matches!(
                        operator,
                        ruff_python_ast::CmpOp::Is | ruff_python_ast::CmpOp::IsNot
                    ) && data.truth.is_none()
                    {
                        boundary |= effects::COMPARISON_CALLBACK_EFFECTS;
                    }
                    if !final_operator && data.kind == crate::facts::result::Kind::Unknown {
                        boundary |=
                            crate::effects_generated::PYTHON_EFFECT_INVOKES_COMPARISON_CALLBACK
                                | crate::effects_generated::PYTHON_EFFECT_RAISES;
                    }
                    let left_node = if index == 0 {
                        left
                    } else {
                        comparators[index - 1]
                    };
                    let stable_loads = !class_scope
                        && self.binding_held(results, left_node, BindingRead::PlainLoad)
                        && self.binding_held(results, *comparator, BindingRead::PlainLoad)
                        && (right.effects | boundary) & effects::CALLEE_ELISION_FORBIDDEN_EFFECTS
                            == 0;
                    let left_release =
                        effects::after_retained_boundary(results, left_value, boundary);
                    let right_release =
                        effects::after_retained_boundary(results, right.result, boundary);
                    let left_identities = if index == 0 {
                        left_fact.identities
                    } else {
                        self.expression(results, left_node).identities
                    };
                    if !stable_loads
                        && ((effects::identity_can_release(left_identities)
                            && results.get(left_release).release_may_call)
                            || (effects::identity_can_release(right.identities)
                                && results.get(right_release).release_may_call))
                    {
                        boundary |= crate::closed_world::deferred::RELEASE_CALLBACK_EFFECTS;
                    }
                    let right_release =
                        effects::after_retained_boundary(results, right_release, boundary);
                    let dispatched = crate::closed_world::deferred::operand_dispatch(
                        results,
                        boundary,
                        &[left_value, right.result],
                        true,
                        crate::facts::result::DemandPhase::Protocol,
                    );
                    self.record_deferred(node, dispatched);
                    total |= boundary;
                    let data = results.get(comparison);
                    if final_operator || data.truth != Some(true) {
                        identities |= if data.kind == crate::facts::result::Kind::Bool {
                            PythonIdentity::INERT_VALUE.mask()
                        } else {
                            OTHER_IDENTITY
                        };
                    }
                    if final_operator || data.truth == Some(false) {
                        break;
                    }
                    left_value = right_release;
                }
                let result = self.static_result(results, node);
                Fact {
                    effects: total,
                    identities,
                    result,
                }
            }
            Node::Call {
                func,
                args,
                keywords,
            } => {
                let (func, args, keywords) = (*func, args.clone(), keywords.clone());
                let callee = self.expression(results, func);
                let mut arguments = Vec::with_capacity(args.len() + keywords.len());
                for &argument in &args {
                    arguments.push(self.expression(results, argument));
                }
                for &keyword in &keywords {
                    if let Node::Keyword { value, .. } = self.tree.node(keyword) {
                        let value = *value;
                        arguments.push(self.expression(results, value));
                    }
                }
                if callee.identities.is_empty()
                    || arguments.iter().any(|fact| fact.identities.is_empty())
                {
                    return bottom(results);
                }
                self.call_site(results, node, func, callee, &args, &keywords, &arguments)
            }
            _ => other(results),
        }
    }

    /// `_eval_expr`'s `Attribute` result: the member's own source when
    /// the owner exposes source values, and a deferred execution per value
    /// the owner exposes: calling the member through `__call__` keeps the
    /// value's phase; an iterator or awaitable protocol method of a value
    /// that resumes is that value's factory; any other member escapes.
    pub(super) fn member_result(
        &mut self,
        results: &mut Results,
        node: NodeId,
        member: &str,
        owner: ResultId,
    ) -> ResultId {
        let data = results.get(owner).clone();
        let key = self.tree.source_key(node);
        let factory_member = matches!(
            member,
            "__iter__" | "__aiter__" | "__await__" | "__anext__" | "asend" | "athrow" | "aclose"
        );
        let deferred: Vec<Deferred> = results
            .deferred_set(data.exposed_deferred)
            .iter()
            .map(|reference| {
                let resume = reference.phase == DemandPhase::Resume;
                Deferred {
                    source: if resume { reference.source } else { key },
                    phase: if member == "__call__" {
                        reference.phase
                    } else if resume && factory_member {
                        DemandPhase::Factory
                    } else {
                        DemandPhase::Escape
                    },
                    argument_call: None,
                }
            })
            .collect();
        let mut fields = results.fields();
        // An opaque receiver still inherits native descriptors. Preserve
        // the load site even when no source class flowed to it.
        let native = self.runtime_method(results, key, member, owner);
        if native || data.exposed_source_origins != results.empty_keys {
            fields.source_origins = results.intern_keys(vec![key]);
        }
        fields.deferred = results.intern_deferred(crate::closed_world::deferred::sorted(deferred));
        fields.deferred_complete = data.deferred_complete;
        results.make(fields)
    }

    /// The effects of evaluating a display (`_eval_expr`'s `Tuple`, `List`,
    /// `Set` and `Dict` cases): its operands, the hashing of set elements
    /// and dictionary keys (whose protocol rows it records), the unpacking
    /// of `**mapping`, and the allocation.
    pub(super) fn display_effects(
        &mut self,
        results: &mut Results,
        node: NodeId,
    ) -> PythonEffectMask {
        let mut effects = crate::effects_generated::PYTHON_EFFECT_ALLOCATES;
        let mut keys = effects::KeyEffects::default();
        let mut hashed: Vec<(PythonEffectMask, ResultId)> = Vec::new();
        match self.tree.node(node) {
            Node::Tuple { elts, .. } | Node::List { elts, .. } => {
                for element in elts.clone() {
                    let fact = self.expression(results, element);
                    effects |= fact.effects;
                    if let Node::Starred { value, .. } = self.tree.node(element) {
                        let value = self.expression(results, *value).result;
                        self.copies_contents(results, node, value);
                    }
                }
            }
            Node::Set { elts } => {
                for element in elts.clone() {
                    let fact = self.expression(results, element);
                    effects |= fact.effects;
                    let hashing = match self.tree.node(element) {
                        Node::Starred { value, .. } => {
                            let value = self.expression(results, *value).result;
                            self.copies_contents(results, node, value);
                            (keys.extend(results, value), value)
                        }
                        _ => (keys.add(results, fact.result), fact.result),
                    };
                    hashed.push(hashing);
                }
            }
            Node::Dict {
                keys: entries,
                values,
            } => {
                for (key, value) in entries.clone().into_iter().zip(values.clone()) {
                    let key_fact = key.map(|key| self.expression(results, key));
                    let value_fact = self.expression(results, value);
                    effects |=
                        key_fact.map_or(NO_EFFECTS, |fact| fact.effects) | value_fact.effects;
                    if key_fact.is_none() {
                        self.copies_contents(results, node, value_fact.result);
                    }
                    hashed.push(match key_fact {
                        Some(fact) => (keys.add(results, fact.result), fact.result),
                        None => (
                            effects::mapping_unpack_effects(results, value_fact.result)
                                | keys.extend(results, value_fact.result),
                            value_fact.result,
                        ),
                    });
                }
            }
            _ => {}
        }
        for (boundary, operand) in hashed {
            effects |= boundary;
            let refs = crate::closed_world::deferred::operand_dispatch(
                results,
                boundary,
                &[operand],
                true,
                crate::facts::result::DemandPhase::Protocol,
            );
            self.record_deferred(node, refs);
        }
        effects
    }

    /// The effects of a comprehension's evaluation in its definer: its
    /// first iterable, the iteration of a value that is not a builtin
    /// container, and the allocation.
    pub(super) fn comprehension_effects(
        &mut self,
        results: &mut Results,
        node: NodeId,
    ) -> PythonEffectMask {
        let generators = match self.tree.node(node) {
            Node::ListComp { generators, .. }
            | Node::SetComp { generators, .. }
            | Node::DictComp { generators, .. }
            | Node::GeneratorExp { generators, .. } => generators.clone(),
            _ => return NO_EFFECTS,
        };
        let mut effects = crate::effects_generated::PYTHON_EFFECT_ALLOCATES;
        if let Some(&first) = generators.first()
            && let Node::Comprehension { iter, .. } = self.tree.node(first)
        {
            let iterable = self.expression(results, *iter);
            effects |= iterable.effects
                | effects::iterable_unpack_effects(results.get(iterable.result).kind);
        }
        // A set or dict comprehension inserts each key: hashing it, and
        // comparing it with the keys an earlier iteration inserted.
        let key = match self.tree.node(node) {
            Node::DictComp { key, .. } => Some(*key),
            Node::SetComp { elt, .. } => Some(*elt),
            _ => None,
        };
        if let Some(key) = key {
            let key = self.expression(results, key).result;
            let mut insertion = effects::KeyEffects::default();
            let first = insertion.add(results, key);
            let insertion = first | insertion.add(results, key);
            effects |= insertion;
            let refs = crate::closed_world::deferred::operand_dispatch(
                results,
                insertion,
                &[key],
                true,
                DemandPhase::Protocol,
            );
            self.record_operation(node, refs);
        }
        effects
    }

    /// Creating a generator expression gets the iterator of its first
    /// iterable in the definer (`_eval_comprehension`'s deferred case): the
    /// first clause's iteration fact, each row at `get_iter` (or
    /// `get_async_iter`) unless it escapes, at the definer's statement.
    pub(super) fn generator_creation(&mut self, results: &mut Results, node: NodeId) {
        let Node::GeneratorExp { generators, .. } = self.tree.node(node) else {
            return;
        };
        let Some(&first) = generators.first() else {
            return;
        };
        let Node::Comprehension { iter, is_async, .. } = self.tree.node(first) else {
            return;
        };
        let (iter, is_async) = (*iter, *is_async);
        let iterable = self.expression(results, iter);
        let data = results.get(iterable.result).clone();
        let phase = if is_async {
            DemandPhase::GetAsyncIter
        } else {
            DemandPhase::GetIter
        };
        let mut refs: Vec<Deferred> = results
            .keys(data.source_origins)
            .iter()
            .map(|&source| Deferred {
                source,
                phase,
                argument_call: None,
            })
            .collect();
        refs.extend(
            results
                .deferred_set(data.deferred)
                .iter()
                .filter(|reference| {
                    matches!(reference.phase, DemandPhase::Resume | DemandPhase::Escape)
                })
                .map(|reference| Deferred {
                    source: reference.source,
                    phase: if reference.source.kind == SourceKind::Module {
                        DemandPhase::Escape
                    } else {
                        phase
                    },
                    argument_call: None,
                }),
        );
        self.record_operation(node, refs);
    }

    /// The effects of evaluating a definition's defaults (`_eval_arguments`).
    pub(super) fn defaults_effects(
        &mut self,
        results: &mut Results,
        arguments: NodeId,
    ) -> PythonEffectMask {
        let Node::Arguments {
            defaults,
            kw_defaults,
            ..
        } = self.tree.node(arguments)
        else {
            return NO_EFFECTS;
        };
        let defaults: Vec<NodeId> = defaults
            .iter()
            .copied()
            .chain(kw_defaults.iter().flatten().copied())
            .collect();
        defaults.into_iter().fold(NO_EFFECTS, |effects, default| {
            effects | self.expression(results, default).effects
        })
    }

    /// A formatted string or one of its fields (`_eval_expr`'s fallback):
    /// formatting runs each operand's `__format__`, so the operands'
    /// contents dispatch their protocol.
    pub(super) fn formatting(&mut self, results: &mut Results, children: &[NodeId]) -> Fact {
        let boundary = crate::effects_generated::PYTHON_EFFECT_EXECUTES_ARBITRARY_PYTHON
            | crate::effects_generated::PYTHON_EFFECT_RAISES;
        let mut effects = boundary;
        let mut operands = Vec::with_capacity(children.len());
        let mut node = None;
        for &child in children {
            let fact = self.expression(results, child);
            effects |= fact.effects;
            operands.push(fact.result);
            node = node.or(self.tree.parent(child));
        }
        if let Some(node) = node {
            let refs = crate::closed_world::deferred::operand_dispatch(
                results,
                boundary,
                &operands,
                true,
                crate::facts::result::DemandPhase::Protocol,
            );
            self.record_deferred(node, refs);
        }
        Fact {
            effects,
            identities: OTHER_IDENTITY,
            result: results.unknown,
        }
    }
}
