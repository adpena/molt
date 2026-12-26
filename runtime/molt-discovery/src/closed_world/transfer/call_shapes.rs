//! A call's result and effects (`_call_semantics`): builtin and intrinsic
//! shapes, `globals()` items and target properties.

use super::*;
use crate::catalog_generated::{CLASS_VALUE_READERS, SUBCLASS_CHECKS};

impl<'a> Evaluator<'a> {
    /// CPython checks tuple classinfo recursively. Short-circuiting can
    /// skip any suffix, so every possible leaf must exclude a custom
    /// instance check. An unpacked sequence has no such proof here.
    fn plain_classinfo(&mut self, results: &mut Results, operand: NodeId) -> bool {
        match self.tree.node(operand) {
            Node::Tuple { elts, .. } => {
                elts.iter().all(|&item| self.plain_classinfo(results, item))
            }
            _ => self.plain_class_value(results, operand),
        }
    }

    /// `_call_semantics`: the normal result of invoking `callee` with
    /// `arguments` and what the invocation does beside it: its effects,
    /// which arguments its result retains, and which argument protocols it
    /// runs or which arguments it lets escape. `prior` is the effects of
    /// evaluating the callee and the arguments.
    #[allow(clippy::too_many_arguments)]
    pub(super) fn call(
        &mut self,
        results: &mut Results,
        node: NodeId,
        callee: Fact,
        args: &[NodeId],
        keywords: &[NodeId],
        arguments: &[Fact],
        prior: PythonEffectMask,
    ) -> CallSemantics {
        use crate::effects_generated::{
            PYTHON_EFFECT_ALLOCATES as ALLOCATES,
            PYTHON_EFFECT_EXECUTES_ARBITRARY_PYTHON as EXECUTES_ARBITRARY_PYTHON,
            PYTHON_EFFECT_INVOKES_DESCRIPTOR as INVOKES_DESCRIPTOR,
            PYTHON_EFFECT_INVOKES_IMPORT_SYSTEM as INVOKES_IMPORT_SYSTEM,
            PYTHON_EFFECT_RAISES as RAISES, PYTHON_EFFECT_READS_FRAME_STATE as READS_FRAME_STATE,
            PYTHON_EFFECT_READS_GLOBAL_NAMESPACE as READS_GLOBAL_NAMESPACE,
            PYTHON_EFFECT_READS_OBJECT_STATE as READS_OBJECT_STATE,
            PYTHON_EFFECT_REFLECTS_NAMESPACE as REFLECTS_NAMESPACE,
            PYTHON_EFFECT_WRITES_OBJECT_STATE as WRITES_OBJECT_STATE, UNKNOWN_PYTHON_EFFECTS,
        };
        let exact = callee.identities.count() == 1;
        let exact_callee = PythonIdentity::ALL
            .into_iter()
            .find(|identity| identity.mask() == callee.identities);
        let starred =
            |tree: &Tree, argument: NodeId| matches!(tree.node(argument), Node::Starred { .. });
        let plain_arguments =
            keywords.is_empty() && !args.iter().any(|&argument| starred(self.tree, argument));
        let other = |results: &Results| Fact {
            effects: NO_EFFECTS,
            identities: OTHER_IDENTITY,
            result: results.unknown,
        };
        if let Some(property) = exact_callee.and_then(intrinsic_target_property)
            && args.is_empty()
            && keywords.is_empty()
        {
            let result = self.target_property_result(results, property);
            let fact = Fact {
                effects: NO_EFFECTS,
                identities: PythonIdentity::INERT_VALUE.mask(),
                result,
            };
            return CallSemantics::of(fact, ALLOCATES | RAISES);
        }
        if let Some(semantics) =
            self.intrinsic_member_read(results, node, exact_callee, args, keywords, arguments)
        {
            return semantics;
        }
        if exact_callee == Some(PythonIdentity::BUILTIN_SETATTR) {
            self.setattr_store(results, node, callee, args, arguments);
            let mut semantics = CallSemantics::of(
                other(results),
                WRITES_OBJECT_STATE
                    | INVOKES_DESCRIPTOR
                    | EXECUTES_ARBITRARY_PYTHON
                    | crate::closed_world::deferred::RELEASE_CALLBACK_EFFECTS
                    | RAISES,
            );
            let literal_name = args.get(1).is_some_and(|&name| {
                matches!(
                    self.tree.node(name),
                    Node::Constant {
                        value: crate::tree::Constant::Str(_)
                    }
                )
            });
            if args.len() == 3 && plain_arguments && literal_name {
                semantics.protocol = Some(ArgumentSet::of(&[0, 1]));
                // Attribute storage may publish the value to an opaque consumer.
                semantics.escape = ArgumentSet::of(&[2]);
            }
            return semantics;
        }
        if plain_arguments
            && let [operand] = arguments
            && let Some((wrapper, protocol)) =
                exact_callee.and_then(crate::catalog_generated::builtin_return_capture)
            && let Some(semantics) = self.wrapper_call(results, node, wrapper, protocol, *operand)
        {
            return semantics;
        }
        let shaped = Self::shape_arguments(self.tree, args, keywords, arguments);
        if let Some((_, method)) = globals_keyed_call(self.tree, node)
            && let Some(fact) = self.globals_keyed_result(results, node, method, arguments)
        {
            // The builtin dictionary method on the executing frame's globals.
            let mut semantics = CallSemantics::of(fact, READS_OBJECT_STATE | RAISES);
            semantics.specialization_valid = true;
            semantics.callee_release_safe = true;
            return semantics;
        }
        if let Node::Call { func, .. } = self.tree.node(node)
            && let Node::Attribute {
                value: receiver_node,
                attr,
                ..
            } = self.tree.node(*func)
        {
            let (receiver_node, attr) = (*receiver_node, attr.clone());
            let receiver = self.expression(results, receiver_node);
            if let Some(semantics) =
                self.mapping_value_call(results, node, receiver, &attr, &shaped, arguments)
            {
                return semantics;
            }
            if receiver.identities == PythonIdentity::BUILTIN_DICT.mask()
                && &*attr == "update"
                && args
                    .first()
                    .is_some_and(|&first| !starred(self.tree, first))
            {
                // `dict.update(mapping, ...)` receives the mapping as an
                // explicit operand without exporting it; the other operands
                // are stored in it.
                let mut semantics = CallSemantics::of(other(results), UNKNOWN_PYTHON_EFFECTS);
                semantics.protocol = Some(ArgumentSet::EMPTY);
                semantics.escape = ArgumentSet::starting_at(1);
                return semantics;
            }
            // A callback before the call may have changed the receiver's
            // contents (`receiver_boundary`).
            let receiver_boundary = WRITES_OBJECT_STATE
                | EXECUTES_ARBITRARY_PYTHON
                | INVOKES_DESCRIPTOR
                | crate::effects_generated::PYTHON_EFFECT_INVOKES_ITERATION_CALLBACK
                | crate::effects_generated::PYTHON_EFFECT_INVOKES_CONTEXT_CALLBACK
                | crate::effects_generated::PYTHON_EFFECT_INVOKES_COMPARISON_CALLBACK
                | crate::effects_generated::PYTHON_EFFECT_RUNS_FINALIZER
                | crate::effects_generated::PYTHON_EFFECT_RUNS_WEAKREF_CALLBACK;
            if let Some(method) = builtin_method_call_shape(
                results,
                self.tree.target.unicode(),
                receiver.result,
                &attr,
                &shaped,
            ) {
                // Releasing the evaluated bound method is safe when a live
                // binding still owns its receiver, or when the exact receiver
                // after the call retires without callbacks.
                let bound_receiver = matches!(self.tree.node(receiver_node), Node::Name { .. })
                    && prior & receiver_boundary == 0;
                let callee_release_safe = method
                    .receiver_after
                    .is_some_and(|after| bound_receiver || !results.get(after).release_may_call);
                return CallSemantics {
                    fact: Fact {
                        effects: NO_EFFECTS,
                        identities: results.get(method.result).identities,
                        result: method.result,
                    },
                    invocation_effects: method.invocation_effects,
                    argument_effects: method.argument_effects,
                    specialization_valid: method.specialization_valid,
                    callee_release_safe,
                    retained: method.retained,
                    protocol: None,
                    escape: ArgumentSet::EMPTY,
                    deferred: Vec::new(),
                    projected: false,
                };
            }
        }
        if let Some(shape) = exact_callee.and_then(builtin_shape) {
            let call = builtin_call_shape(results, shape, &shaped);
            let mut semantics = CallSemantics::of(
                Fact {
                    effects: NO_EFFECTS,
                    identities: results.get(call.result).identities,
                    result: call.result,
                },
                call.invocation_effects,
            );
            semantics.specialization_valid = call.specialization_valid;
            semantics.retained = call.retained;
            return semantics;
        }
        if results.get(callee.result).class_call_proofs & crate::facts::result::DEFAULT_CONSTRUCTOR
            != 0
            && prior & effects::CALLEE_RETENTION_FORBIDDEN_EFFECTS == 0
        {
            // The completed class namespace proves the default constructor;
            // arguments still evaluate and retire, invalid arity raises.
            return CallSemantics::of(other(results), ALLOCATES | RAISES);
        }
        if let Some(semantics) =
            self.reflective_member_call(results, node, callee, args, keywords, arguments)
        {
            return semantics;
        }
        if callee
            .identities
            .intersects(NAMESPACE_READER_CALL_IDENTITIES)
            && args.is_empty()
            && keywords.is_empty()
        {
            // `globals()`, `locals()`, `vars()` with no arguments return the
            // calling frame's namespace mapping.
            let mut identities = IdentityMask::EMPTY;
            let module_scope = self.scope == ScopeId::MODULE;
            if callee
                .identities
                .intersects(PythonIdentity::BUILTIN_GLOBALS.mask())
                || module_scope
            {
                identities |= PythonIdentity::CURRENT_GLOBALS.mask();
            }
            if !module_scope && callee.identities.intersects(LOCALS_READER_CALL_IDENTITIES) {
                identities |= PythonIdentity::CURRENT_LOCALS.mask();
            }
            let effects = if exact {
                REFLECTS_NAMESPACE
                    | if callee.identities == PythonIdentity::BUILTIN_GLOBALS.mask() {
                        READS_GLOBAL_NAMESPACE
                    } else {
                        READS_FRAME_STATE
                    }
            } else {
                // A rebound activation lookup can still select the builtin.
                identities |= OTHER_IDENTITY;
                UNKNOWN_PYTHON_EFFECTS
            };
            let mut fields = results.fields();
            fields.identities = identities;
            if module_scope && identities == PythonIdentity::CURRENT_GLOBALS.mask() {
                // Eager scopes inherit the module's exact globals dictionary
                // (`_record_expression`).
                fields.kind = crate::facts::result::Kind::Dict;
            }
            let fact = Fact {
                effects: NO_EFFECTS,
                identities,
                result: results.make(fields),
            };
            return CallSemantics::of(fact, effects);
        }
        if callee
            .identities
            .intersects(INTRINSIC_ACQUISITION_IDENTITIES)
        {
            let mut identities = self.intrinsic_acquisition(results, args, keywords, arguments);
            if !exact {
                identities |= OTHER_IDENTITY;
            }
            if callee
                .identities
                .intersects(OPTIONAL_INTRINSIC_ACQUISITION_IDENTITIES)
            {
                identities |= PythonIdentity::INERT_VALUE.mask();
            }
            let mut fields = results.fields();
            fields.identities = identities;
            let fact = Fact {
                effects: NO_EFFECTS,
                identities,
                result: results.make(fields),
            };
            // Only the acquisition's successful result identity is known.
            return CallSemantics::of(fact, UNKNOWN_PYTHON_EFFECTS);
        }
        if exact
            && self
                .callback
                .normal_none(callee.identities, self.policy.normal_none_intrinsics)
        {
            let result = results.scalar(crate::value::Scalar::None, true);
            let mut semantics = CallSemantics::of(
                Fact {
                    effects: NO_EFFECTS,
                    identities: results.get(result).identities,
                    result,
                },
                UNKNOWN_PYTHON_EFFECTS,
            );
            // This describes only normal completion. Invocation and argument
            // release may still raise, run Python, or mutate the namespace.
            semantics.projected = true;
            return semantics;
        }
        if callee
            .identities
            .intersects(PythonIdentity::INSPECT_CURRENTFRAME.mask())
            && args.is_empty()
            && keywords.is_empty()
        {
            let effects = READS_FRAME_STATE | REFLECTS_NAMESPACE | ALLOCATES;
            return CallSemantics::of(
                other(results),
                if exact {
                    effects
                } else {
                    UNKNOWN_PYTHON_EFFECTS
                },
            );
        }
        if callee
            .identities
            .intersects(PythonIdentity::MODULE_SPEC_CLASS.mask())
        {
            return CallSemantics::of(other(results), ALLOCATES | RAISES);
        }
        if callee
            .identities
            .intersects(IMPORT_MACHINERY_CALL_IDENTITIES)
        {
            return CallSemantics::of(
                other(results),
                EXECUTES_ARBITRARY_PYTHON | INVOKES_IMPORT_SYSTEM | ALLOCATES | RAISES,
            );
        }
        let one_plain_argument = args.len() == 1 && plain_arguments;
        if exact_callee == Some(PythonIdentity::BUILTIN_ISINSTANCE)
            && args.len() == 2
            && plain_arguments
            && self.plain_classinfo(results, args[1])
        {
            // The default instance check reads the real type and may look up
            // the subject's `__class__`; a class with no custom
            // `__instancecheck__` publishes neither operand.
            let mut semantics = CallSemantics::of(other(results), UNKNOWN_PYTHON_EFFECTS);
            semantics.protocol = Some(ArgumentSet::EMPTY);
            semantics.deferred = crate::closed_world::deferred::operand_dispatch(
                results,
                INVOKES_DESCRIPTOR | crate::closed_world::deferred::RELEASE_CALLBACK_EFFECTS,
                &[arguments[0].result],
                false,
                DemandPhase::Protocol,
            );
            semantics
                .deferred
                .extend(crate::closed_world::deferred::operand_dispatch(
                    results,
                    crate::closed_world::deferred::RELEASE_CALLBACK_EFFECTS,
                    &[arguments[1].result],
                    false,
                    DemandPhase::Protocol,
                ));
            if results.get(arguments[0].result).exposes_module_globals {
                semantics.deferred.push(module_escape(self.tree));
            }
            return semantics;
        }
        if let Some(&(_, returns_subclass)) = SUBCLASS_CHECKS
            .iter()
            .find(|&&(entry, _)| Some(entry) == exact_callee)
            && args.len() == 2
            && plain_arguments
        {
            // The entry runs the subclass protocol of both classes and keeps
            // neither. That protocol is Python code with its own demands.
            let mut semantics = CallSemantics::of(
                if returns_subclass {
                    Fact {
                        effects: NO_EFFECTS,
                        ..arguments[1]
                    }
                } else {
                    other(results)
                },
                UNKNOWN_PYTHON_EFFECTS,
            );
            semantics.protocol = Some(ArgumentSet::EMPTY);
            semantics.projected = true;
            for argument in arguments {
                semantics.deferred.extend(
                    results
                        .keys(results.get(argument.result).source_origins)
                        .iter()
                        .map(|&source| Deferred {
                            source,
                            phase: DemandPhase::SubclassCheck,
                            argument_call: None,
                        }),
                );
            }
            return semantics;
        }
        if one_plain_argument
            && CLASS_VALUE_READERS
                .iter()
                .any(|&(entry, _)| Some(entry) == exact_callee)
        {
            // The entry reads one attribute of each namespace value and keeps
            // neither the values nor the class.
            let mut semantics = CallSemantics::of(other(results), UNKNOWN_PYTHON_EFFECTS);
            semantics.protocol = Some(ArgumentSet::EMPTY);
            semantics.projected = true;
            semantics.deferred.extend(
                results
                    .keys(results.get(arguments[0].result).source_origins)
                    .iter()
                    .map(|&source| Deferred {
                        source,
                        phase: DemandPhase::ClassValues,
                        argument_call: None,
                    }),
            );
            return semantics;
        }
        if exact_callee == Some(PythonIdentity::BUILTIN_TYPE) && one_plain_argument {
            // `type(x)` reads the class edge of `x`'s header: it runs no
            // Python, cannot fail, and neither calls nor publishes `x`.
            use crate::facts::result::{Kind, NATIVE_CLASS, NATIVE_INSTANCE};
            let operand = results.get(arguments[0].result);
            let native =
                operand.kind != Kind::Unknown || operand.class_call_proofs & NATIVE_INSTANCE != 0;
            let mut class = other(results);
            if native {
                let mut fields = results.fields_of(class.result);
                fields.class_call_proofs = NATIVE_CLASS;
                class.result = results.make(fields);
            }
            let mut semantics = CallSemantics::of(class, NO_EFFECTS);
            semantics.protocol = Some(ArgumentSet::EMPTY);
            return semantics;
        }
        if exact && callee.identities.intersects(NATIVE_SELECTOR_CONSTRUCTORS) {
            // The native selector stores its operands; their callbacks run
            // at its later invocation.
            let mut semantics = CallSemantics::of(other(results), ALLOCATES | RAISES);
            semantics.protocol = Some(ArgumentSet::EMPTY);
            semantics.retained = ArgumentSet::ALL;
            return semantics;
        }
        if callee.identities == PythonIdentity::BUILTIN_ITER.mask() && one_plain_argument {
            // The source call owns iterator acquisition; the operand does
            // not escape to a separate unknown function.
            let mut semantics = CallSemantics::of(other(results), UNKNOWN_PYTHON_EFFECTS);
            semantics.protocol = Some(ArgumentSet::EMPTY);
            semantics.deferred = results
                .deferred_set(results.get(arguments[0].result).deferred)
                .iter()
                .filter(|reference| {
                    matches!(reference.phase, DemandPhase::Resume | DemandPhase::Escape)
                })
                .map(|reference| Deferred {
                    source: reference.source,
                    phase: DemandPhase::GetIter,
                    argument_call: None,
                })
                .collect();
            return semantics;
        }
        CallSemantics::of(other(results), UNKNOWN_PYTHON_EFFECTS)
    }

    /// Whether `receiver` is the module's own exact globals dictionary
    /// (`current_globals_dict_is_exact`).
    pub(super) fn exact_globals(&self, results: &Results, receiver: Fact) -> bool {
        receiver.identities == PythonIdentity::CURRENT_GLOBALS.mask()
            && results.get(receiver.result).kind == crate::facts::result::Kind::Dict
    }

    /// The receiver of a `globals().method(...)` call.
    pub(super) fn globals_receiver(&mut self, results: &mut Results, call: NodeId) -> Option<Fact> {
        let Node::Call { func, .. } = self.tree.node(call) else {
            return None;
        };
        let Node::Attribute { value, .. } = self.tree.node(*func) else {
            return None;
        };
        let value = *value;
        Some(self.expression(results, value))
    }

    /// `_current_globals_item`: the binding a keyed `globals()` method selects,
    /// with `default` when the key may be absent; `None` when the namespace
    /// is not bounded enough to say.
    pub(super) fn current_globals_item(
        &mut self,
        results: &mut Results,
        call: NodeId,
        default: Option<ResultId>,
    ) -> Option<ResultId> {
        if self.callback.is_unrestricted() {
            return None;
        }
        let (at, var, value) = self.reads.get(&call).copied()?;
        let _ = at;
        let resolution = self.resolve(results, value);
        let dirty = (self.callback.admits(var.name) && !resolution.clean) || !resolution.star_clean;
        let present =
            resolution.identities != UNBOUND_IDENTITY && !resolution.identities.is_empty();
        if self.callback.admits(var.name) && (!present || dirty) {
            return None;
        }
        let mut identities = resolution.identities;
        let mut result = resolution.result;
        if dirty && self.has_slot(var) {
            identities |= OTHER_IDENTITY;
            result = results.without_value_facts(result);
        }
        let mut selected = if present {
            let mut fields = results.fields_of(result);
            fields.identities = identities;
            results.make(fields)
        } else {
            results.unknown
        };
        if let Some(default) = default {
            if !present || identities == UNBOUND_IDENTITY {
                selected = default;
            } else if identities.intersects(UNBOUND_IDENTITY) {
                let mut fields = results.fields_of(selected);
                fields.identities = identities & !UNBOUND_IDENTITY;
                let bound = results.make(fields);
                selected = results.join(&[bound, default]);
            }
        }
        Some(results.for_publication(selected))
    }

    /// The keyed methods of `_current_globals_method`: `get`, `__getitem__`,
    /// `pop`, `setdefault` on the module's exact globals dictionary.
    pub(super) fn globals_keyed_result(
        &mut self,
        results: &mut Results,
        call: NodeId,
        method: &str,
        arguments: &[Fact],
    ) -> Option<Fact> {
        let receiver = self.globals_receiver(results, call)?;
        if !self.exact_globals(results, receiver) {
            return None;
        }
        let maximum = if method == "__getitem__" { 1 } else { 2 };
        if !(1..=maximum).contains(&arguments.len()) {
            return None;
        }
        let default = match arguments.get(1) {
            Some(default) => Some(default.result),
            None if matches!(method, "__getitem__" | "pop") => None,
            None => Some(results.scalar(crate::value::Scalar::None, true)),
        };
        let selected = match self.current_globals_item(results, call, default) {
            Some(selected) => selected,
            None if matches!(method, "get" | "__getitem__") => return None,
            None => {
                let unknown = results.unknown;
                let mut joined = vec![unknown];
                joined.extend(default);
                results.join(&joined)
            }
        };
        Some(Fact {
            effects: NO_EFFECTS,
            identities: results.get(selected).identities,
            result: selected,
        })
    }

    /// A call's arguments as the builtin shapes read them.
    pub(super) fn shape_arguments<'n>(
        tree: &'n Tree,
        args: &[NodeId],
        keywords: &[NodeId],
        arguments: &[Fact],
    ) -> Vec<Argument<'n>> {
        let mut shaped = Vec::with_capacity(arguments.len());
        for (index, &argument) in args.iter().enumerate() {
            shaped.push(Argument {
                keyword: None,
                starred: matches!(tree.node(argument), Node::Starred { .. }),
                result: arguments[index].result,
            });
        }
        for (index, &keyword) in keywords.iter().enumerate() {
            let Node::Keyword { arg, .. } = tree.node(keyword) else {
                continue;
            };
            shaped.push(Argument {
                keyword: Some(arg.as_deref()),
                starred: false,
                result: arguments[args.len() + index].result,
            });
        }
        shaped
    }

    /// `_target_property_result`: what a target-property intrinsic returns.
    pub(super) fn target_property_result(
        &self,
        results: &mut Results,
        property: TargetProperty,
    ) -> ResultId {
        use crate::facts::result::{Item, Kind};
        use crate::value::{PyInt, Scalar};
        let value = match property {
            TargetProperty::SysVersionInfo => {
                // Only major and minor are proven; micro, release level and
                // serial keep their kinds.
                let mut members = vec![
                    results.scalar(Scalar::Int(PyInt::Small(3)), false),
                    results.scalar(
                        Scalar::Int(PyInt::Small(i64::from(self.policy.target_minor))),
                        false,
                    ),
                ];
                for kind in [Kind::Int, Kind::Str, Kind::Int] {
                    let mut fields = results.fields();
                    fields.kind = kind;
                    fields.release_may_call = false;
                    members.push(results.make(fields));
                }
                let items = results.intern_items(
                    members
                        .into_iter()
                        .map(|result| Item {
                            result,
                            expanded: false,
                        })
                        .collect(),
                );
                let mut fields = results.fields();
                fields.truth = Some(true);
                fields.kind = Kind::Tuple;
                fields.identities = PythonIdentity::INERT_VALUE.mask();
                fields.items = Some(items);
                fields.length = Some(5);
                fields.fresh_container = true;
                fields.release_may_call = false;
                return results.make(fields);
            }
            TargetProperty::SysPlatform => self.policy.target_sys_platform.map(str::to_owned),
            TargetProperty::OsName => self
                .policy
                .target_sys_platform
                .map(|platform| if platform == "win32" { "nt" } else { "posix" }.to_owned()),
        };
        match value {
            Some(value) => results.scalar(Scalar::Str(value.into()), true),
            None => results.unknown,
        }
    }

    /// `_intrinsic_acquisition_identity`: the possible successful results of
    /// `require_intrinsic(name[, namespace])`.
    pub(super) fn intrinsic_acquisition(
        &self,
        results: &Results,
        args: &[NodeId],
        keywords: &[NodeId],
        arguments: &[Fact],
    ) -> IdentityMask {
        match self.acquired_name(results, args, keywords, arguments) {
            Ok(name) => {
                intrinsic_callable_identity(name).map_or(OTHER_IDENTITY, |identity| identity.mask())
            }
            Err(possible) => possible,
        }
    }

    /// The entry that an acquisition by a proven name gives, when a call of
    /// that entry imports a module.
    pub(super) fn acquired_entry(
        &self,
        results: &Results,
        args: &[NodeId],
        keywords: &[NodeId],
        arguments: &[Fact],
    ) -> Option<molt_codegen_abi::RuntimeCallable> {
        let name = self
            .acquired_name(results, args, keywords, arguments)
            .ok()?;
        let key = molt_codegen_abi::runtime_callable_key(name);
        molt_codegen_abi::RuntimeCallable::ROOTED
            .iter()
            .copied()
            .find(|entry| entry.key() == key)
    }

    /// The name that `require_intrinsic(name[, namespace])` receives, or the
    /// identities that its result can have without one.
    fn acquired_name<'r>(
        &self,
        results: &'r Results,
        args: &[NodeId],
        keywords: &[NodeId],
        arguments: &[Fact],
    ) -> Result<&'r str, IdentityMask> {
        let unknown = ALL_INTRINSIC_CALLABLE_IDENTITIES | OTHER_IDENTITY;
        let starred = args
            .iter()
            .any(|&argument| matches!(self.tree.node(argument), Node::Starred { .. }));
        let mapping = keywords
            .iter()
            .any(|&keyword| matches!(self.tree.node(keyword), Node::Keyword { arg: None, .. }));
        if starred || mapping {
            return Err(unknown);
        }
        if args.len() > 2 || arguments.len() != args.len() + keywords.len() {
            return Err(OTHER_IDENTITY);
        }
        let mut name: Option<Fact> = args.first().map(|_| arguments[0]);
        let mut namespace_bound = args.len() == 2;
        for (index, &keyword) in keywords.iter().enumerate() {
            let Node::Keyword { arg: Some(arg), .. } = self.tree.node(keyword) else {
                return Err(OTHER_IDENTITY);
            };
            let fact = arguments[args.len() + index];
            match &**arg {
                "name" if name.is_none() => name = Some(fact),
                "namespace" if !namespace_bound => namespace_bound = true,
                _ => return Err(OTHER_IDENTITY),
            }
        }
        let name = name.ok_or(OTHER_IDENTITY)?;
        let value = results.get(name.result).value.as_ref().ok_or(unknown)?;
        match &value.0 {
            crate::value::Scalar::Str(text) => text.as_utf8().ok_or(OTHER_IDENTITY),
            _ => Err(OTHER_IDENTITY),
        }
    }

    /// `static_expression_result` with this unit's child facts.
    pub(super) fn static_result(&mut self, results: &mut Results, node: NodeId) -> ResultId {
        let tree = self.tree;
        let mut children = Children { evaluator: self };
        results.expression(tree, node, Some(&mut children))
    }
}
