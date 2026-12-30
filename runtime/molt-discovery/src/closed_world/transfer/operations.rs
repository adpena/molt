//! Operations on values: subscription, truth tests, member and item stores,
//! decorators, source calls and reflective builtins.

use super::*;
use crate::SourceKind;

impl<'a> Evaluator<'a> {
    /// The effects of loading `owner[index]` (`_eval_expr`'s `Subscript`
    /// case, `_evaluate_member_target`): the operands' evaluation, the
    /// lookup's own boundary (a protocol that may run Python dispatches the
    /// operands' contents and the owner's class subscription), and the
    /// release of the evaluated operands, which a binding may still hold.
    /// Returns the effects and the selected value, widened when releasing
    /// an operand may run Python.
    pub(super) fn subscription(
        &mut self,
        results: &mut Results,
        node: NodeId,
        owner: Fact,
        index: Fact,
        selected: ResultId,
    ) -> (PythonEffectMask, ResultId) {
        use crate::closed_world::deferred::{RELEASE_CALLBACK_EFFECTS, operand_dispatch};
        use crate::effects_generated::{
            PYTHON_EFFECT_ALLOCATES as ALLOCATES,
            PYTHON_EFFECT_EXECUTES_ARBITRARY_PYTHON as EXECUTES_ARBITRARY_PYTHON,
            PYTHON_EFFECT_RELEASES_REFERENCE as RELEASES_REFERENCE,
        };
        let Node::Subscript { value, slice, .. } = self.tree.node(node) else {
            return (NO_EFFECTS, selected);
        };
        let (value, slice) = (*value, *slice);
        // The slice's parts, each evaluated (`None` when absent).
        let (index_effects, parts) = match self.tree.node(slice) {
            Node::Slice { lower, upper, step } => {
                let bounds = [*lower, *upper, *step];
                let mut effects = ALLOCATES;
                let mut parts = [results.unknown; 3];
                for (part, bound) in parts.iter_mut().zip(bounds) {
                    *part = match bound {
                        Some(bound) => {
                            let fact = self.expression(results, bound);
                            effects |= fact.effects;
                            fact.result
                        }
                        None => results.scalar(crate::value::Scalar::None, false),
                    };
                }
                (effects, Some(parts))
            }
            _ => (index.effects, None),
        };
        let target_effects = owner.effects | index_effects;
        let mut member = MEMBER_READ_EFFECTS;
        let sys_module_name = owner
            .identities
            .intersects(PythonIdentity::SYS_MODULES.mask())
            && matches!(self.tree.node(slice), Node::Name { id, .. } if &**id == "__name__");
        if sys_module_name {
            return (target_effects | member, selected);
        }
        let owner_result = if index_effects & effects::CALLEE_ELISION_FORBIDDEN_EFFECTS != 0 {
            results.without_mutable_contents(owner.result, false)
        } else {
            owner.result
        };
        let operands: Vec<ResultId> = match parts {
            Some(parts) => std::iter::once(owner_result).chain(parts).collect(),
            None => vec![owner_result, index.result],
        };
        let static_string = matches!(
            results.get(index.result).value.as_ref(),
            Some(crate::facts::result::LiteralKey(crate::value::Scalar::Str(
                _
            )))
        );
        // `subscription_is_inert_alias`.
        let inert_alias = (owner.identities.count() == 1
            && owner.identities.intersects(INERT_ALIAS_OWNER_IDENTITIES))
            || (owner.identities == PythonIdentity::TYPING_CLASSVAR.mask()
                && (static_string || exact_builtin_shape(index.identities)));
        let (_, invokes) = results.subscription_shape(owner_result, index.result, parts, false);
        let mut refs = Vec::new();
        if invokes && !inert_alias {
            member |= EXECUTES_ARBITRARY_PYTHON;
            let data = results.get(owner_result).clone();
            refs.extend(
                results
                    .keys(data.source_origins)
                    .iter()
                    .map(|&source| Deferred {
                        source,
                        phase: DemandPhase::ClassSubscription,
                        argument_call: None,
                    }),
            );
            refs.extend(
                results
                    .deferred_set(data.deferred)
                    .iter()
                    .filter(|reference| {
                        matches!(reference.phase, DemandPhase::Class | DemandPhase::Escape)
                    })
                    .map(|reference| Deferred {
                        source: reference.source,
                        phase: DemandPhase::ClassSubscription,
                        argument_call: None,
                    }),
            );
            refs.extend(operand_dispatch(
                results,
                EXECUTES_ARBITRARY_PYTHON,
                &operands,
                true,
                DemandPhase::Protocol,
            ));
        }
        // BINARY_SUBSCR releases its evaluated operands; an inert alias runs
        // no Python, so an operand a binding holds survives its release.
        member |= RELEASES_REFERENCE;
        let bound_operands = inert_alias
            && target_effects & EXECUTES_ARBITRARY_PYTHON == 0
            && self.binding_held(results, value, BindingRead::Owned)
            && self.binding_held(results, slice, BindingRead::Owned);
        let mut selected = selected;
        if !bound_operands
            && operands
                .iter()
                .any(|&operand| results.get(operand).release_may_call)
        {
            member |= RELEASE_CALLBACK_EFFECTS;
            refs.extend(operand_dispatch(
                results,
                RELEASE_CALLBACK_EFFECTS,
                &operands,
                true,
                DemandPhase::Protocol,
            ));
            selected = results.without_mutable_contents(selected, false);
        }
        self.record_deferred(node, refs);
        (target_effects | member, selected)
    }

    /// `_binding_held`: whether every reference `node` yields stays held by
    /// a binding until the caller releases the temporary (the caller proves
    /// no Python runs between): an admitted `read`, or `type(x)` of one
    /// through the exact builtin `type` (`x`'s class edge holds the class).
    pub(super) fn binding_held(
        &mut self,
        results: &mut Results,
        node: NodeId,
        read: BindingRead,
    ) -> bool {
        if read.admits(self.tree, node) {
            return true;
        }
        let Node::Call {
            func,
            args,
            keywords,
        } = self.tree.node(node)
        else {
            return false;
        };
        let func = *func;
        if !keywords.is_empty() || args.len() != 1 || !read.admits(self.tree, args[0]) {
            return false;
        }
        let invalidated = self
            .reads
            .get(&func)
            .copied()
            .is_some_and(|(at, var, value)| self.name_read(results, at, var, value).0.invalidated);
        !invalidated
            && self.expression(results, func).identities == PythonIdentity::BUILTIN_TYPE.mask()
    }

    /// Whether the code tests `node`'s truth (`_eval_truth_test`): an `if`,
    /// `while`, `assert` or conditional test, a comprehension filter, a
    /// `not` operand, or a boolean operator's non-final value.
    pub(super) fn is_truth_test(&self, node: NodeId) -> bool {
        let Some(parent) = self.tree.parent(node) else {
            return false;
        };
        match self.tree.node(parent) {
            Node::If { test, .. }
            | Node::While { test, .. }
            | Node::IfExp { test, .. }
            | Node::Assert { test, .. } => *test == node,
            Node::Comprehension { ifs, .. } => ifs.contains(&node),
            Node::UnaryOp {
                op: ruff_python_ast::UnaryOp::Not,
                ..
            } => true,
            // A boolean operation tests each operand but its last, whose
            // value it returns; a branch on the operation tests that one too
            // (the graph branches on each operand in turn).
            Node::BoolOp { values, .. } => {
                values.last() != Some(&node) || self.is_truth_test(parent)
            }
            _ => false,
        }
    }

    /// Whether truth conversion itself can dispatch `__bool__` or `__len__`.
    fn truth_dispatches(results: &Results, fact: Fact) -> bool {
        use crate::facts::result::Kind;
        let data = results.get(fact.result);
        !effects::is_exact_scalar(results, fact.result)
            && matches!(data.kind, Kind::Unknown | Kind::FileText | Kind::FileBytes)
            && fact.identities != PythonIdentity::INERT_VALUE.mask()
            && fact.identities != PythonIdentity::STATIC_FALSE.mask()
    }

    /// The conversion also releases its temporary. An owned binding
    /// can keep the value alive while the conversion releases its reference.
    pub(super) fn truth_conversion_runs_code(
        &mut self,
        results: &mut Results,
        test: NodeId,
    ) -> bool {
        let fact = self.expression(results, test);
        Self::truth_dispatches(results, fact)
            || (!effects::is_exact_scalar(results, fact.result)
                && effects::identity_can_release(fact.identities)
                && results.get(fact.result).release_may_call
                && !self.binding_held(results, test, BindingRead::PlainLoad))
    }

    /// Record the operand's demand when conversion dispatches.
    pub(super) fn truth_test_dispatch(
        &mut self,
        results: &mut Results,
        node: NodeId,
        fact: Fact,
    ) -> PythonEffectMask {
        if !Self::truth_dispatches(results, fact) {
            return NO_EFFECTS;
        }
        let truth = crate::effects_generated::PYTHON_EFFECT_INVOKES_COMPARISON_CALLBACK
            | crate::effects_generated::PYTHON_EFFECT_RAISES;
        let refs = crate::closed_world::deferred::operand_dispatch(
            results,
            truth,
            &[fact.result],
            false,
            crate::facts::result::DemandPhase::Truth,
        );
        self.record_deferred(node, refs);
        truth
    }

    /// Record deferred executions of `node`'s own evaluation.
    pub(super) fn record_deferred(
        &mut self,
        node: NodeId,
        refs: Vec<crate::facts::result::Deferred>,
    ) {
        if refs.is_empty() {
            return;
        }
        let row = self.deferred_rows.entry(node).or_default();
        for reference in refs {
            if !row.contains(&reference) {
                row.push(reference);
            }
        }
    }

    /// Record an operation's executions on the statement that runs it
    /// (`_record_operation_execution` into the observed statement frame).
    pub(super) fn record_operation(
        &mut self,
        node: NodeId,
        refs: Vec<crate::facts::result::Deferred>,
    ) {
        // The statement of the scope that runs the operation. A lambda or
        // generator expression body has no statement: its operation
        // executions stay with the scope and no statement observes them.
        let scope = self.table.owner(node);
        if let Some(statement) = std::iter::successors(Some(node), |&at| self.tree.parent(at))
            .take_while(|&at| self.table.owner(at) == scope)
            .find(|&at| self.tree.node(at).is_stmt())
        {
            self.record_deferred(statement, refs);
        }
    }

    /// A member load's descriptor dispatch (`_eval_expr`'s `Attribute`
    /// case): a member the value may not have natively runs the owner's
    /// attribute hooks, its contents' descriptors when the hooks are unknown.
    pub(super) fn member_load_dispatch(
        &mut self,
        results: &mut Results,
        node: NodeId,
        owner: ResultId,
        member: &str,
        identities: IdentityMask,
    ) -> PythonEffectMask {
        use crate::catalog_generated::{BuiltinContainer, builtin_method_effect};
        use crate::effects_generated::{
            PYTHON_EFFECT_EXECUTES_ARBITRARY_PYTHON, PYTHON_EFFECT_INVOKES_DESCRIPTOR,
        };
        use crate::facts::result::Kind;
        let data = results.get(owner);
        let container = match data.kind {
            Kind::List => Some(BuiltinContainer::List),
            Kind::Dict => Some(BuiltinContainer::Dict),
            Kind::Tuple => Some(BuiltinContainer::Tuple),
            Kind::Str => Some(BuiltinContainer::Str),
            Kind::Bytes => Some(BuiltinContainer::Bytes),
            Kind::Bytearray => Some(BuiltinContainer::Bytearray),
            _ => None,
        };
        if !identities.intersects(OTHER_IDENTITY)
            || container.is_some_and(|kind| builtin_method_effect(kind, member).is_some())
        {
            return NO_EFFECTS;
        }
        let boundary = PYTHON_EFFECT_INVOKES_DESCRIPTOR | PYTHON_EFFECT_EXECUTES_ARBITRARY_PYTHON;
        let refs = match data.attribute_hooks {
            None => crate::closed_world::deferred::operand_dispatch(
                results,
                boundary,
                &[owner],
                true,
                crate::facts::result::DemandPhase::Protocol,
            ),
            Some(hooks) => results.deferred_set(hooks).to_vec(),
        };
        let effects = if refs.is_empty() && data.attribute_hooks.is_some() {
            NO_EFFECTS
        } else {
            boundary
        };
        self.record_deferred(node, refs);
        effects
    }

    /// The runtime function that `member` can select on `receiver`. Every
    /// object has the object methods. Only a native import object has the
    /// importer entries, so a proven builtin type excludes them here, and the
    /// program excludes them when no such object reaches it. The read demands
    /// no module; a call or an escape does.
    pub(super) fn runtime_method(
        &mut self,
        results: &Results,
        site: SourceKey,
        member: &str,
        receiver: ResultId,
    ) -> bool {
        use molt_codegen_abi::{NameId, RuntimeCallable};
        let name = NameId::from_bytes(member.as_bytes());
        self.importer_source(site, member);
        if name == Some(NameId::DunderDict) {
            return self.runtime_namespace(results, site, receiver);
        }
        if name == Some(NameId::DunderGetattribute) {
            self.runtime_values.insert((site, RuntimeValue::Getter));
            return true;
        }
        let Some(name) = name else {
            return false;
        };
        let mut found = false;
        for (_, entry) in RuntimeCallable::ROOTED_OBJECT_METHODS
            .iter()
            .copied()
            .chain(importer_members(results, receiver))
            .filter(|&(candidate, _)| candidate == name)
        {
            self.runtime_values
                .insert((site, RuntimeValue::Entry(entry)));
            found = true;
        }
        found
    }

    /// Record a name that can give a native import object: a member, a
    /// variable, or a part of a constant key (`d.get('__spec__')`,
    /// `attrgetter('__spec__.loader')`).
    pub(super) fn importer_source(&mut self, site: SourceKey, name: &str) {
        self.runtime_values.extend(
            name.split('.')
                .filter_map(crate::closed_world::importer_source)
                .map(|name| (site, RuntimeValue::Importers(name))),
        );
    }

    /// A read of `mapping` whose key the build does not know. In the module's
    /// own globals it can select what every module has.
    pub(super) fn computed_global(&mut self, results: &Results, node: NodeId, mapping: ResultId) {
        if results.get(mapping).exposes_module_globals {
            let site = self.tree.source_key(node);
            self.runtime_values.extend(
                molt_codegen_abi::RuntimeCallable::IMPORTERS
                    .iter()
                    .flat_map(|row| row.reached_by)
                    .filter(|source| source.owner == "*")
                    .map(|source| (site, RuntimeValue::Importers(source.name))),
            );
        }
    }

    /// The namespace of `receiver`, read at `site`. A value with a proven
    /// builtin shape has none.
    pub(super) fn runtime_namespace(
        &mut self,
        results: &Results,
        site: SourceKey,
        receiver: ResultId,
    ) -> bool {
        let unknown = unknown_shape(results, receiver);
        if unknown {
            self.runtime_values.insert((site, RuntimeValue::Namespace));
        }
        unknown
    }

    /// A builtin operation at `node` copies the contents of `operand`.
    pub(super) fn copies_contents(&mut self, results: &Results, node: NodeId, operand: ResultId) {
        let site = self.tree.source_key(node);
        let operands = results.keys(results.get(operand).exposed_source_origins);
        self.runtime_values.extend(
            operands
                .iter()
                .map(|&operand| (site, RuntimeValue::Copied(operand))),
        );
    }

    /// The value a member store target receives (`assign_target`'s
    /// `result`): an assignment's value, an augmented assignment's result;
    /// unknown otherwise.
    pub(super) fn stored_value(
        &mut self,
        results: &mut Results,
        target: NodeId,
        loaded: ResultId,
    ) -> ResultId {
        match self
            .tree
            .parent(target)
            .map(|parent| self.tree.node(parent))
        {
            Some(Node::Assign { value, .. })
            | Some(Node::AnnAssign {
                value: Some(value), ..
            }) => {
                let value = *value;
                self.expression(results, value).result
            }
            Some(Node::AugAssign { op, value, .. }) => {
                let (op, value) = (*op, *value);
                let right = self.expression(results, value).result;
                results.binary(loaded, op, right)
            }
            // A member of an unpacking target receives one element of the
            // unpacked value, as a name member does.
            Some(Node::Tuple { .. } | Node::List { .. }) => {
                let container = self.tree.parent(target).expect("a parent");
                match self.point_of(target) {
                    Some(at) => self.element(results, container, target, at).result,
                    None => results.unknown,
                }
            }
            _ => results.unknown,
        }
    }

    /// A member store or delete (`_store_evaluated_member` for an attribute):
    /// it mutates the owner's sources and the member it writes on an
    /// exposed owner, and runs the owner's descriptors and the retirement of
    /// the overwritten and stored values.
    /// `_store_evaluated_member` for a subscription target: the store
    /// writes the mapping (`_mapping_write_execution`, a `mutate` of its
    /// `Mapping.write` projection when the owner has source origins) and
    /// may run the owner's `__setitem__` with the key and value.
    pub(super) fn subscript_store(
        &mut self,
        results: &mut Results,
        target: NodeId,
        owner: NodeId,
        slice: NodeId,
        loaded: ResultId,
    ) {
        use crate::effects_generated::{
            PYTHON_EFFECT_EXECUTES_ARBITRARY_PYTHON as EXECUTES_ARBITRARY_PYTHON,
            PYTHON_EFFECT_RAISES as RAISES,
            PYTHON_EFFECT_WRITES_OBJECT_STATE as WRITES_OBJECT_STATE,
        };
        let owner = self.expression(results, owner);
        if self.exact_globals(results, owner) {
            // A literal key binds the global; the binding flow owns it. A
            // computed key may bind any global, so the stored value escapes,
            // as a published global assignment's does: a later read of any
            // global joins it without escaping the whole module.
            let literal = matches!(
                self.tree.node(slice),
                Node::Constant {
                    value: crate::tree::Constant::Str(_)
                }
            );
            if !literal
                && !matches!(
                    self.tree.node(target),
                    Node::Subscript { ctx: Ctx::Del, .. }
                )
            {
                let stored = self.stored_value(results, target, loaded);
                let refs = crate::closed_world::deferred::operand_dispatch(
                    results,
                    NO_EFFECTS,
                    &[stored],
                    true,
                    DemandPhase::Escape,
                );
                self.record_operation(target, refs);
            }
            return;
        }
        let mut operands = vec![owner.result];
        match self.tree.node(slice) {
            Node::Slice { lower, upper, step } => {
                for bound in [*lower, *upper, *step] {
                    operands.push(match bound {
                        Some(bound) => self.expression(results, bound).result,
                        None => results.scalar(crate::value::Scalar::None, false),
                    });
                }
            }
            _ => operands.push(self.expression(results, slice).result),
        }
        // A delete stores no value (`assign_target` with `UNBOUND`).
        let stored = if matches!(
            self.tree.node(target),
            Node::Subscript { ctx: Ctx::Del, .. }
        ) {
            results.unknown
        } else {
            self.stored_value(results, target, loaded)
        };
        operands.insert(2.min(operands.len()), stored);
        let mut refs = Vec::new();
        if results.get(owner.result).source_origins != results.empty_keys {
            refs.push(Deferred {
                source: SourceKey {
                    kind: SourceKind::MappingWrite,
                    ..self.tree.source_key(target)
                },
                phase: DemandPhase::Mutate,
                argument_call: None,
            });
        }
        refs.extend(crate::closed_world::deferred::operand_dispatch(
            results,
            WRITES_OBJECT_STATE
                | EXECUTES_ARBITRARY_PYTHON
                | crate::closed_world::deferred::RELEASE_CALLBACK_EFFECTS
                | RAISES,
            &operands,
            true,
            DemandPhase::Protocol,
        ));
        self.record_operation(target, refs);
    }

    /// An augmented assignment's in-place operator (`_exec_stmt`'s
    /// `AugAssign` case): it receives the retained target and the value,
    /// and `|=` writes the target's mapping.
    pub(super) fn inplace_operation(
        &mut self,
        results: &mut Results,
        statement: NodeId,
        target: NodeId,
        value: NodeId,
        op: ruff_python_ast::Operator,
        target_fact: Fact,
    ) {
        let value = self.expression(results, value);
        let retained = effects::after_retained_boundary(results, target_fact.result, value.effects);
        let mut operation =
            effects::binary_operation_effects(results, retained, value.result, true);
        if results.get(target_fact.result).exposes_module_globals {
            operation |= crate::effects_generated::PYTHON_EFFECT_WRITES_GLOBAL_NAMESPACE
                | crate::effects_generated::PYTHON_EFFECT_WRITES_MODULE_METADATA;
        }
        let mut refs = Vec::new();
        if op == ruff_python_ast::Operator::BitOr && self.exact_globals(results, target_fact) {
            // `globals() |= mapping` stores the mapping's values under its
            // keys: they escape as a computed-key store's value does.
            refs.extend(crate::closed_world::deferred::operand_dispatch(
                results,
                NO_EFFECTS,
                &[value.result],
                true,
                DemandPhase::Escape,
            ));
        }
        if op == ruff_python_ast::Operator::BitOr
            && results.get(target_fact.result).source_origins != results.empty_keys
        {
            refs.push(Deferred {
                source: SourceKey {
                    kind: SourceKind::MappingWrite,
                    ..self.tree.source_key(target)
                },
                phase: DemandPhase::Mutate,
                argument_call: None,
            });
        }
        refs.extend(crate::closed_world::deferred::operand_dispatch(
            results,
            operation,
            &[retained, value.result],
            true,
            DemandPhase::Protocol,
        ));
        self.record_operation(statement, refs);
    }

    pub(super) fn member_store_dispatch(
        &mut self,
        results: &mut Results,
        target: NodeId,
        owner: ResultId,
        loaded: ResultId,
    ) {
        use crate::effects_generated::{
            PYTHON_EFFECT_EXECUTES_ARBITRARY_PYTHON, PYTHON_EFFECT_INVOKES_DESCRIPTOR,
            PYTHON_EFFECT_RAISES, PYTHON_EFFECT_WRITES_OBJECT_STATE,
        };
        use crate::facts::result::{Deferred, DemandPhase};
        let value = if matches!(
            self.tree.node(target),
            Node::Attribute { ctx: Ctx::Del, .. }
        ) {
            results.unknown
        } else {
            self.stored_value(results, target, loaded)
        };
        let data = results.get(owner);
        let mut refs: Vec<crate::facts::result::Deferred> = results
            .keys(data.source_origins)
            .iter()
            .map(|&source| Deferred {
                source,
                phase: DemandPhase::Mutate,
                argument_call: None,
            })
            .collect();
        if data.exposed_source_origins != results.empty_keys {
            refs.push(Deferred {
                source: self.tree.source_key(target),
                phase: DemandPhase::Mutate,
                argument_call: None,
            });
        }
        refs.extend(crate::closed_world::deferred::operand_dispatch(
            results,
            PYTHON_EFFECT_WRITES_OBJECT_STATE
                | PYTHON_EFFECT_EXECUTES_ARBITRARY_PYTHON
                | crate::closed_world::deferred::RELEASE_CALLBACK_EFFECTS
                | PYTHON_EFFECT_RAISES
                | PYTHON_EFFECT_INVOKES_DESCRIPTOR,
            &[owner, value],
            true,
            DemandPhase::Protocol,
        ));
        self.record_operation(target, refs);
    }

    /// Apply a definition's decorators, innermost first
    /// (`_apply_source_decorator`): a decorator with source origins is a
    /// source call of the decorated value (its `Decorator.apply`
    /// projection), and the decorated value gains that projection.
    pub(super) fn apply_source_decorators(
        &mut self,
        results: &mut Results,
        definition: NodeId,
        mut subject: ResultId,
    ) -> ResultId {
        let decorators = match self.tree.node(definition) {
            Node::FunctionDef { decorator_list, .. } | Node::ClassDef { decorator_list, .. } => {
                decorator_list.clone()
            }
            _ => return subject,
        };
        let function = matches!(self.tree.node(definition), Node::FunctionDef { .. });
        for &expression in decorators.iter().rev() {
            let decorator = self.expression(results, expression);
            let mut wrappers = Vec::new();
            if function {
                // An unknown decorator may call the function immediately.
                // A source decorator receives it through the application
                // row below. Its body decides whether to call or hold it.
                let data = results.get(subject);
                let escaped: Vec<Deferred> = results
                    .keys(data.exposed_source_origins)
                    .iter()
                    .map(|&source| Deferred {
                        source,
                        phase: DemandPhase::Escape,
                        argument_call: None,
                    })
                    .collect();
                if let Some(group) = GuardedRows::activation_group(results, decorator) {
                    self.guarded_rows
                        .entry(definition)
                        .or_default()
                        .push(GuardedRows {
                            group,
                            opaque: escaped,
                            owned: Vec::new(),
                        });
                } else {
                    self.record_operation(definition, escaped);
                }
                let origins = results.keys(results.get(subject).source_origins).to_vec();
                for (identity, kind) in [
                    (
                        PythonIdentity::BUILTIN_CLASSMETHOD,
                        SourceKind::DecoratorClassMethod,
                    ),
                    (
                        PythonIdentity::BUILTIN_STATICMETHOD,
                        SourceKind::DecoratorStaticMethod,
                    ),
                ] {
                    if !decorator.identities.intersects(identity.mask()) {
                        continue;
                    }
                    let Some((_, protocol)) =
                        crate::catalog_generated::builtin_return_capture(identity)
                    else {
                        continue;
                    };
                    let owner = SourceKey {
                        kind,
                        ..self.tree.source_key(expression)
                    };
                    let read = ElementRead {
                        source: owner,
                        protocol,
                        key: None,
                    };
                    record_element(&mut self.elements, read, origins.clone());
                    wrappers.push(owner);
                }
            }
            let mut callees = results
                .keys(results.get(decorator.result).source_origins)
                .to_vec();
            if callees.is_empty() {
                for owner in wrappers {
                    subject = with_origin(results, subject, owner);
                }
                continue;
            }
            callees.sort();
            let site = decorator_application(self.tree, expression);
            let data = results.get(subject);
            let mut direct = results.keys(data.source_origins).to_vec();
            let mut exposed = results.keys(data.exposed_source_origins).to_vec();
            direct.sort();
            exposed.sort();
            let call = SourceCall {
                owner: site,
                callees,
                intrinsic_result: IdentityMask::EMPTY,
                arguments: vec![(Some(Selector::Position(0)), direct, exposed)],
                argument_strings: vec![None],
                imported_arguments: Vec::new(),
                bound_update_keys: None,
                unbound_update_keys: None,
                dispatch: CallDispatch::Open,
                frame: None,
            };
            publish_call(&mut self.calls, call);
            for owner in wrappers {
                subject = with_origin(results, subject, owner);
            }
            // An unused result still executes the decorator with its actual.
            self.record_operation(
                definition,
                vec![Deferred {
                    source: site,
                    phase: DemandPhase::Read,
                    argument_call: None,
                }],
            );
            subject = with_origin(results, subject, site);
        }
        subject
    }

    /// The reaching definition of a bare name proven to hold a source
    /// function for an operand-free call.
    pub(super) fn source_function_read(
        &mut self,
        results: &mut Results,
        function: NodeId,
        callee: Fact,
    ) -> Option<ValueId> {
        if callee.identities != PythonIdentity::USER_FUNCTION.mask() {
            return None;
        }
        let (at, var, value) = self.reads.get(&function).copied()?;
        (!self.name_read(results, at, var, value).0.invalidated).then_some(value)
    }

    /// Publish a call of a source callee (`_publish_source_call`): the
    /// callee's origins, the intrinsic acquisition result, each argument's
    /// selector and origins, the known string arguments, the literal update
    /// keys, the proven dispatch form and the lexical frame.
    pub(super) fn publish_source_call(
        &mut self,
        results: &mut Results,
        node: NodeId,
        callee: Fact,
        args: &[NodeId],
        keywords: &[NodeId],
        arguments: &[Fact],
    ) {
        if let Some(call) = self.source_call_row(results, node, callee, args, keywords, arguments) {
            publish_call(&mut self.calls, call);
        }
    }

    /// Publish `receiver.member(...)` whose receiver may be an instance:
    /// the program dispatches it by member name to every live class that
    /// defines the member (rapid type analysis).
    pub(super) fn publish_member_call(
        &mut self,
        results: &mut Results,
        node: NodeId,
        callee: Fact,
        args: &[NodeId],
        keywords: &[NodeId],
        arguments: &[Fact],
    ) {
        let tree = self.tree;
        let Node::Call { func, .. } = tree.node(node) else {
            return;
        };
        let Node::Attribute { attr, .. } = tree.node(*func) else {
            return;
        };
        if let Some(call) = self.source_call_row(results, node, callee, args, keywords, arguments) {
            let supers = match tree.node(*func) {
                Node::Attribute { value, .. } => self
                    .supers
                    .get(&tree.source_key(*value))
                    .cloned()
                    .unwrap_or_default(),
                _ => Vec::new(),
            };
            self.member_calls
                .entry(call.owner)
                .or_insert_with(|| (attr.clone(), tree.source_key(*func), supers));
            publish_call(&mut self.member_call_rows, call);
        }
    }

    fn source_call_row(
        &mut self,
        results: &mut Results,
        node: NodeId,
        callee: Fact,
        args: &[NodeId],
        keywords: &[NodeId],
        arguments: &[Fact],
    ) -> Option<SourceCall> {
        let tree = self.tree;
        let Node::Call { func, .. } = tree.node(node) else {
            return None;
        };
        let func = *func;
        let starred = |argument: &NodeId| matches!(tree.node(*argument), Node::Starred { .. });
        let mut dispatch = CallDispatch::Open;
        if matches!(tree.node(func), Node::Call { .. })
            && keywords.is_empty()
            && matches!(args, [only] if matches!(tree.node(*only), Node::Tuple { .. }))
        {
            dispatch = CallDispatch::TupleLiteralReceiver;
        } else if callee.identities == PythonIdentity::OPERATOR_ITEMGETTER.mask()
            && !args.is_empty()
            && keywords.is_empty()
            && !args.iter().any(starred)
            && arguments.iter().all(|fact| {
                matches!(
                    results.get(fact.result).value.as_ref(),
                    Some(crate::facts::result::LiteralKey(crate::value::Scalar::Int(
                        _
                    )))
                )
            })
        {
            dispatch = CallDispatch::ItemgetterIntegerKeys;
        } else if args.is_empty()
            && keywords.is_empty()
            && self.source_function_read(results, func, callee).is_some()
        {
            dispatch = CallDispatch::SourceFunction;
        }
        let first_starred = args.iter().position(starred).unwrap_or(args.len());
        let module = tree.source_key(Tree::ROOT);
        let mut call_arguments = Vec::with_capacity(arguments.len());
        let selectors = (0..args.len())
            .map(|index| (index < first_starred).then_some(Selector::Position(index)))
            .chain(keywords.iter().map(|&keyword| match tree.node(keyword) {
                Node::Keyword {
                    arg: Some(name), ..
                } => Some(Selector::Keyword(name.clone())),
                _ => None,
            }));
        let nodes =
            args.iter()
                .copied()
                .chain(keywords.iter().map(|&keyword| match tree.node(keyword) {
                    Node::Keyword { value, .. } => *value,
                    _ => keyword,
                }));
        let mut imported_arguments = Vec::new();
        for ((selector, argument), fact) in selectors.zip(nodes).zip(arguments) {
            let data = results.get(fact.result);
            let mut direct = results.keys(data.source_origins).to_vec();
            let mut exposed = results.keys(data.exposed_source_origins).to_vec();
            if selector.is_some() && self.exact_globals(results, *fact) {
                // The exact globals mapping reaches a formal as a capability.
                let source = SourceKey {
                    kind: SourceKind::ArgumentReflectedGlobals,
                    ..tree.source_key(argument)
                };
                let read = ElementRead {
                    source,
                    protocol: ElementProtocol::ReflectedGlobals,
                    key: None,
                };
                record_element(&mut self.elements, read, vec![module]);
                direct.push(source);
                exposed.push(source);
            }
            for keys in [&mut direct, &mut exposed] {
                keys.sort();
                keys.dedup();
            }
            if !direct.is_empty()
                && direct.iter().all(|key| key.kind == SourceKind::Alias)
                && self.import_operand(results, argument, &direct)
            {
                imported_arguments.push(call_arguments.len());
            }
            call_arguments.push((selector, direct, exposed));
        }
        let strings = arguments
            .iter()
            .map(|fact| match results.get(fact.result).value.as_ref() {
                Some(crate::facts::result::LiteralKey(crate::value::Scalar::Str(text))) => {
                    text.as_utf8().map(Box::from)
                }
                _ => None,
            })
            .collect();
        // A comprehension's code, even one built inline, runs in no frame
        // of a `def` or `lambda` (the analysis gives it its own scope).
        let scope = self.table.scopes.scope(self.scope);
        // (Its first iterable runs in the enclosing code.)
        let path: Vec<NodeId> = std::iter::successors(Some(node), |&at| tree.parent(at))
            .take_while(|&at| at != scope.node)
            .collect();
        let in_comprehension = path.iter().any(|&at| match tree.node(at) {
            Node::ListComp { generators, .. }
            | Node::SetComp { generators, .. }
            | Node::DictComp { generators, .. } => {
                let first_iter =
                    generators
                        .first()
                        .and_then(|&generator| match tree.node(generator) {
                            Node::Comprehension { iter, .. } => Some(*iter),
                            _ => None,
                        });
                at != node && !first_iter.is_some_and(|iter| path.contains(&iter))
            }
            _ => false,
        });
        let frame = (scope.kind == crate::closed_world::scope::ScopeKind::Function
            && !in_comprehension)
            .then(|| tree.source_key(scope.node));
        let mut callees = results
            .keys(results.get(callee.result).source_origins)
            .to_vec();
        callees.sort();
        let call = SourceCall {
            owner: tree.source_key(node),
            callees,
            intrinsic_result: self.intrinsic_acquisition(results, args, keywords, arguments),
            arguments: call_arguments,
            argument_strings: strings,
            imported_arguments,
            bound_update_keys: literal_mapping_update_keys(tree, node, false),
            unbound_update_keys: literal_mapping_update_keys(tree, node, true),
            dispatch,
            frame,
        };
        Some(call)
    }

    /// `setattr(owner, "name", value)` through the exact builtin
    /// (`_call_semantics`): it mutates the owner's sources and, for a
    /// closed set of names and a callee with no source origins, writes those
    /// members on an exposed owner (`_member_store_demand`); an unknown
    /// member may shadow any class attribute, so the owner's contents escape.
    pub(super) fn setattr_store(
        &mut self,
        results: &mut Results,
        node: NodeId,
        callee: Fact,
        args: &[NodeId],
        arguments: &[Fact],
    ) {
        use crate::facts::result::{Deferred, DemandPhase};
        let Some(owner) = arguments.first() else {
            return;
        };
        let data = results.get(owner.result);
        let mut refs: Vec<crate::facts::result::Deferred> = results
            .keys(data.source_origins)
            .iter()
            .map(|&source| Deferred {
                source,
                phase: DemandPhase::Mutate,
                argument_call: None,
            })
            .collect();
        let members = arguments
            .get(1)
            .filter(|_| {
                args.len() > 1
                    && !args[..2]
                        .iter()
                        .any(|&arg| matches!(self.tree.node(arg), Node::Starred { .. }))
            })
            .and_then(|name| closed_names(results, self.callback, name.result));
        let exposed = results.keys(data.exposed_source_origins).to_vec();
        let source_callee = results.get(callee.result).source_origins != results.empty_keys;
        match members {
            Some(members) if !source_callee => {
                if !exposed.is_empty() {
                    let site = self.tree.source_key(node);
                    for member in &members.names {
                        publish_attribute(&mut self.attributes, site, member, &exposed);
                    }
                    refs.push(Deferred {
                        source: site,
                        phase: DemandPhase::Mutate,
                        argument_call: None,
                    });
                }
            }
            _ => refs.extend(exposed.into_iter().map(|source| Deferred {
                source,
                phase: DemandPhase::Escape,
                argument_call: None,
            })),
        }
        self.record_deferred(node, refs);
    }

    /// An exact intrinsic that reads one member of an argument
    /// (`INTRINSIC_ATTRIBUTE_READS`), or one entry of an argument's
    /// `__dict__` (`INTRINSIC_NAMESPACE_ENTRY_READS`, `owner.__dict__.get(
    /// name, missing)`): its `Call.attribute` projection publishes the member
    /// on the owner's origins, and an entry read is a `subscript` element of
    /// that projection (`Call.mapping_value`), keyed by a known name.
    pub(super) fn intrinsic_member_read(
        &mut self,
        results: &mut Results,
        node: NodeId,
        callee: Option<PythonIdentity>,
        args: &[NodeId],
        keywords: &[NodeId],
        arguments: &[Fact],
    ) -> Option<CallSemantics> {
        use crate::effects_generated::{
            PYTHON_EFFECT_INVOKES_DESCRIPTOR as INVOKES_DESCRIPTOR, PYTHON_EFFECT_RAISES as RAISES,
            PYTHON_EFFECT_READS_OBJECT_STATE as READS_OBJECT_STATE,
        };
        let callee = callee?;
        if !keywords.is_empty()
            || arguments.len() != args.len()
            || args
                .iter()
                .any(|&arg| matches!(self.tree.node(arg), Node::Starred { .. }))
        {
            return None;
        }
        let site = self.tree.source_key(node);
        let mapping = SourceKey {
            kind: SourceKind::CallAttribute,
            ..site
        };
        if let Some((owner, member)) = intrinsic_attribute_read(callee)
            && args.len() == 1
        {
            let owners = results
                .keys(results.get(arguments[owner].result).source_origins)
                .to_vec();
            publish_attribute(&mut self.attributes, mapping, member, &owners);
            let fact = Fact {
                effects: NO_EFFECTS,
                identities: OTHER_IDENTITY,
                result: with_only_origin(results, results.unknown, mapping),
            };
            // The read runs the owner's descriptors, not its object protocol.
            let effects = READS_OBJECT_STATE | INVOKES_DESCRIPTOR | RAISES;
            let mut semantics = CallSemantics::of(fact, effects);
            semantics.projected = true;
            semantics.protocol = Some(ArgumentSet::EMPTY);
            semantics.deferred = attribute_dispatch(results, arguments[owner].result, effects);
            return Some(semantics);
        }
        let (owner, name, missing) = intrinsic_namespace_entry_read(callee)?;
        if args.len() != 3 {
            return None;
        }
        let owners = results
            .keys(results.get(arguments[owner].result).source_origins)
            .to_vec();
        self.runtime_namespace(results, mapping, arguments[owner].result);
        publish_attribute(&mut self.attributes, mapping, "__dict__", &owners);
        let selected = SourceKey {
            kind: SourceKind::CallMappingValue,
            ..site
        };
        let key = closed_names(results, self.callback, arguments[name].result);
        let read = ElementRead {
            source: selected,
            protocol: ElementProtocol::Subscript,
            key,
        };
        record_element(&mut self.elements, read, vec![mapping]);
        let projected = with_only_origin(results, results.unknown, selected);
        let result = results.join(&[projected, arguments[missing].result]);
        let fact = Fact {
            effects: NO_EFFECTS,
            identities: results.get(result).identities,
            result,
        };
        // The runtime reads the static cell, then the mapping: no lookup
        // hook runs and no operand escapes.
        let mut semantics = CallSemantics::of(fact, READS_OBJECT_STATE | RAISES);
        semantics.projected = true;
        semantics.protocol = Some(ArgumentSet::EMPTY);
        Some(semantics)
    }

    /// `dict.get(mapping, key[, default])` through the exact builtin class
    /// (`_call_semantics`): the immutable descriptor reads the mapping like
    /// `mapping.get(key)`, and its `Call.mapping_value` projection is a
    /// `subscript` element of the mapping's origins, keyed by a known string.
    pub(super) fn mapping_value_call(
        &mut self,
        results: &mut Results,
        node: NodeId,
        receiver: Fact,
        method: &str,
        shaped: &[Argument<'_>],
        arguments: &[Fact],
    ) -> Option<CallSemantics> {
        if receiver.identities != PythonIdentity::BUILTIN_DICT.mask()
            || method != "get"
            || !(2..=3).contains(&shaped.len())
            || shaped
                .iter()
                .any(|argument| argument.keyword.is_some() || argument.starred)
        {
            return None;
        }
        let owner = arguments[0].result;
        let mut fields = results.fields_of(owner);
        fields.kind = crate::facts::result::Kind::Dict;
        let mapping = results.make(fields);
        let shape = builtin_method_call_shape(
            results,
            self.tree.target.unicode(),
            mapping,
            method,
            &shaped[1..],
        )?;
        let selected = SourceKey {
            kind: SourceKind::CallMappingValue,
            ..self.tree.source_key(node)
        };
        let key = closed_names(results, self.callback, arguments[1].result);
        let origins = results.keys(results.get(owner).source_origins).to_vec();
        let read = ElementRead {
            source: selected,
            protocol: ElementProtocol::Subscript,
            key,
        };
        record_element(&mut self.elements, read, origins);
        let mut value = with_origin(results, shape.result, selected);
        if let Some(default) = arguments.get(2) {
            value = results.join(&[value, default.result]);
        }
        let fact = Fact {
            effects: NO_EFFECTS,
            identities: results.get(value).identities,
            result: value,
        };
        Some(CallSemantics {
            fact,
            invocation_effects: shape.invocation_effects,
            argument_effects: shape.argument_effects,
            specialization_valid: shape.specialization_valid,
            callee_release_safe: false,
            retained: ArgumentSet::EMPTY,
            protocol: Some(ArgumentSet::of(&[0, 1])),
            escape: ArgumentSet::EMPTY,
            deferred: Vec::new(),
            projected: true,
        })
    }

    /// The classes a `super` call searches after: the class whose body
    /// encloses this `def` for `super()`, or the first operand's source
    /// origins for `super(C, x)`. Empty for any other shape.
    pub(super) fn super_classes(
        &self,
        results: &Results,
        args: &[NodeId],
        keywords: &[NodeId],
        arguments: &[Fact],
    ) -> Vec<SourceKey> {
        use crate::closed_world::scope::ScopeKind;
        if !keywords.is_empty()
            || args
                .iter()
                .any(|argument| matches!(self.tree.node(*argument), Node::Starred { .. }))
        {
            return Vec::new();
        }
        match args.len() {
            0 => {
                let scopes = &self.table.scopes;
                if scopes.scope(self.scope).kind != ScopeKind::Function {
                    return Vec::new();
                }
                std::iter::successors(Some(self.scope), |&scope| scopes.scope(scope).parent)
                    .find(|&scope| scopes.scope(scope).kind == ScopeKind::Class)
                    .map(|scope| vec![self.tree.source_key(scopes.scope(scope).node)])
                    .unwrap_or_default()
            }
            2 => results
                .keys(results.get(arguments[0].result).source_origins)
                .to_vec(),
            _ => Vec::new(),
        }
    }

    /// `super().name` in a `def` (`_super_receiver_origins`): when the callee
    /// may be the builtin and the frame's first argument, read where the
    /// call runs, has source origins, the call is an element of those
    /// origins (protocol `super`) and its value's only origin is the call.
    pub(super) fn super_receiver(
        &mut self,
        results: &mut Results,
        node: NodeId,
        callee: Fact,
        result: ResultId,
    ) -> Option<ResultId> {
        if !callee
            .identities
            .intersects(PythonIdentity::BUILTIN_SUPER.mask())
        {
            return None;
        }
        // The CFG reads the first argument only at a zero-operand call
        // that is an attribute's receiver in a `def`.
        let (_, _, value) = self.reads.get(&node).copied()?;
        let receiver = self.resolve(results, value);
        let origins = results
            .keys(results.get(receiver.result).source_origins)
            .to_vec();
        if origins.is_empty() {
            return None;
        }
        let source = self.tree.source_key(node);
        let read = ElementRead {
            source,
            protocol: ElementProtocol::Super,
            key: None,
        };
        record_element(&mut self.elements, read, origins);
        Some(with_only_origin(results, result, source))
    }

    /// The names that a computed `getattr` name at `operand` may spell. A
    /// string expression's spelling (`python_string_spelling`) may rule a
    /// name out; any other expression admits every name.
    fn computed_names(&self, operand: NodeId) -> impl Fn(&str) -> bool + use<> {
        use crate::namespace_summary::{NameArg, Spelling, string_spelling};
        let spelling = match self.tree.node(operand) {
            Node::JoinedStr { .. } | Node::BinOp { .. } | Node::Constant { .. } => {
                string_spelling(self.tree, NameArg::Expr(operand))
            }
            _ => Spelling::Unknown,
        };
        move |name| match &spelling {
            Spelling::Exact(exact) => **exact == *name,
            Spelling::Bound(bound) => bound.admits(name),
            Spelling::OneOf(_) | Spelling::Unknown => true,
        }
    }

    /// `getattr`, `hasattr` or `delattr` on an owner (`_call_semantics`).
    ///
    /// With a closed set of member names, the call selects each member the way
    /// `obj.member` does: its `Call.attribute` projection publishes the
    /// selection on the owner's origins, an exact `getattr` yields the
    /// member's identities, and every `getattr` value is that projection,
    /// with its default beside it; `hasattr` and `delattr` return a bool or
    /// `None`. A `getattr` whose name no fact proves may select a source
    /// owner's builtins environment: a `reflected_builtins` element of the
    /// owner's origins, whose projection is the value.
    pub(super) fn reflective_member_call(
        &mut self,
        results: &mut Results,
        node: NodeId,
        callee: Fact,
        args: &[NodeId],
        keywords: &[NodeId],
        arguments: &[Fact],
    ) -> Option<CallSemantics> {
        use crate::effects_generated::{
            PYTHON_EFFECT_INVOKES_DESCRIPTOR as INVOKES_DESCRIPTOR, PYTHON_EFFECT_RAISES as RAISES,
            PYTHON_EFFECT_READS_OBJECT_STATE as READS_OBJECT_STATE,
            PYTHON_EFFECT_WRITES_OBJECT_STATE as WRITES_OBJECT_STATE, UNKNOWN_PYTHON_EFFECTS,
        };
        let exact = callee.identities.count() == 1;
        let read_of = |source: SourceKey, phase: DemandPhase| Deferred {
            source,
            phase,
            argument_call: None,
        };
        let may_getattr = callee
            .identities
            .intersects(PythonIdentity::BUILTIN_GETATTR.mask());
        let other_reflector = callee.identities == PythonIdentity::BUILTIN_HASATTR.mask()
            || callee.identities == PythonIdentity::BUILTIN_DELATTR.mask();
        let arity = if may_getattr { 2..=3 } else { 2..=2 };
        if !(may_getattr || other_reflector)
            || !keywords.is_empty()
            || !arity.contains(&args.len())
            || args
                .iter()
                .any(|&arg| matches!(self.tree.node(arg), Node::Starred { .. }))
        {
            return None;
        }
        let site = self.tree.source_key(node);
        let owners = results
            .keys(results.get(arguments[0].result).source_origins)
            .to_vec();
        let members = match closed_names(results, self.callback, arguments[1].result) {
            Some(members) => members.names,
            None => {
                if !may_getattr {
                    return None;
                }
                let selected = SourceKey {
                    kind: SourceKind::CallReflectedBuiltins,
                    ..site
                };
                let read = ElementRead {
                    source: selected,
                    protocol: ElementProtocol::ReflectedBuiltins,
                    key: None,
                };
                let admits = self.computed_names(args[1]);
                let environment = [crate::module_names::MODULE_BUILTINS, "f_builtins"];
                if !owners.is_empty() && environment.into_iter().any(&admits) {
                    record_element(&mut self.elements, read, owners);
                }
                self.runtime_values.extend(
                    molt_codegen_abi::RuntimeCallable::ROOTED_OBJECT_METHODS
                        .iter()
                        .copied()
                        .chain(importer_members(results, arguments[0].result))
                        .filter(|(name, _)| admits(name.as_str()))
                        .map(|(_, entry)| (selected, RuntimeValue::Entry(entry))),
                );
                if admits(molt_codegen_abi::NameId::DunderDict.as_str()) {
                    self.runtime_namespace(results, selected, arguments[0].result);
                }
                if admits(molt_codegen_abi::NameId::DunderGetattribute.as_str()) {
                    self.runtime_values.insert((selected, RuntimeValue::Getter));
                }
                let mut result = with_only_origin(results, results.unknown, selected);
                if let Some(default) = arguments.get(2) {
                    result = results.join(&[result, default.result]);
                }
                let fact = Fact {
                    effects: NO_EFFECTS,
                    identities: OTHER_IDENTITY,
                    result,
                };
                let mut semantics = CallSemantics::of(fact, UNKNOWN_PYTHON_EFFECTS);
                semantics.deferred =
                    attribute_dispatch(results, arguments[0].result, UNKNOWN_PYTHON_EFFECTS);
                semantics
                    .deferred
                    .push(read_of(selected, DemandPhase::Read));
                if exact {
                    // Descriptor and retirement effects follow the bounded
                    // getattr protocol; a read need not expose the operand.
                    semantics.protocol = Some(ArgumentSet::ALL);
                }
                return Some(semantics);
            }
        };
        let selected = SourceKey {
            kind: SourceKind::CallAttribute,
            ..site
        };
        for member in &members {
            if may_getattr {
                self.runtime_method(results, selected, member, arguments[0].result);
            }
            publish_attribute(&mut self.attributes, selected, member, &owners);
        }
        // An exact reflector reads the owner's descriptors and its value is
        // the projection, not a source call.
        let mut effects = if exact {
            READS_OBJECT_STATE | INVOKES_DESCRIPTOR | RAISES
        } else {
            UNKNOWN_PYTHON_EFFECTS
        };
        let deleting = callee.identities == PythonIdentity::BUILTIN_DELATTR.mask();
        if deleting {
            effects |=
                WRITES_OBJECT_STATE | crate::closed_world::deferred::RELEASE_CALLBACK_EFFECTS;
        }
        let mut semantics = CallSemantics::of(
            Fact {
                effects: NO_EFFECTS,
                identities: PythonIdentity::INERT_VALUE.mask(),
                result: results.unknown,
            },
            effects,
        );
        semantics.projected = exact;
        if exact {
            semantics.protocol = Some(ArgumentSet::EMPTY);
        }
        semantics.deferred = attribute_dispatch(results, arguments[0].result, effects);
        if !may_getattr {
            if deleting {
                semantics
                    .deferred
                    .push(read_of(selected, DemandPhase::Release));
                semantics.deferred.extend(
                    owners
                        .iter()
                        .map(|&owner| read_of(owner, DemandPhase::Mutate)),
                );
            } else {
                semantics
                    .deferred
                    .push(read_of(selected, DemandPhase::Read));
                semantics
                    .deferred
                    .push(read_of(selected, DemandPhase::Release));
            }
            return Some(semantics);
        }
        semantics
            .deferred
            .push(read_of(selected, DemandPhase::Read));
        let mut identities = match self.point_of(node) {
            Some(at) if exact => members.iter().fold(IdentityMask::EMPTY, |value, member| {
                value | self.member_value(arguments[0].identities, member, at)
            }),
            _ => OTHER_IDENTITY,
        };
        let mut result = with_only_origin(results, results.unknown, selected);
        if let Some(default) = arguments.get(2) {
            identities |= default.identities;
            result = results.join(&[result, default.result]);
        }
        semantics.fact = Fact {
            effects: NO_EFFECTS,
            identities,
            result,
        };
        Some(semantics)
    }
}

/// The importer entries that `receiver` can have as members: none for a value
/// with a proven builtin type.
fn importer_members(
    results: &Results,
    receiver: ResultId,
) -> impl Iterator<Item = (molt_codegen_abi::NameId, molt_codegen_abi::RuntimeCallable)> {
    unknown_shape(results, receiver)
        .then(crate::closed_world::importer_members)
        .into_iter()
        .flatten()
}

/// Whether no fact proves a builtin type for `value`.
fn unknown_shape(results: &Results, value: ResultId) -> bool {
    let fact = results.get(value);
    fact.kind == crate::facts::result::Kind::Unknown && fact.scalar_kinds.is_empty()
}
