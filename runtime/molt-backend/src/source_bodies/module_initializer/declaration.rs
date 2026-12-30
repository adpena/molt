//! Publish source declarations with executable bodies bound to their slots.

use super::task::{TaskLayout, TaskLocals};
use super::{
    BodyRefusal, CodeSite, Emitter, Lowered, ModuleCallableDeclaration, ModuleCallableEntry,
    ModuleInitializerInput, Operand,
};
use crate::source_bodies::{ModuleCallableContext, RefusalSite};
use molt_codegen_abi::exception_layout::BuiltinExc;
use molt_discovery::catalog_generated::SyntaxMember;
use molt_discovery::closed_world::program::{CallableDefinitionPlan, ProgramSource};
use molt_discovery::closed_world::scan::FunctionKind;
use molt_discovery::closed_world::scope::CodeNameLayout;
use molt_discovery::{Constant, Node, NodeId, Position};
use molt_ir::call_binding::PythonSignature;
use molt_ir::compiled_declaration::{CodeExecutionKind, CompiledDeclaration};
use molt_ir::frame_entry::FrameShape;
use molt_ir::function_table::FunctionId;
use molt_ir::runtime_fn_generated::RuntimeFn;
use molt_ir::{
    ExecutionContextPolicy, FunctionIR, FunctionReturnAbi, OpIR, OpKind, ParameterCustody,
};
use std::rc::Rc;

#[derive(Clone)]
pub(in crate::source_bodies) struct TypeBinding {
    pub(super) variadic: bool,
    pub(in crate::source_bodies) key: molt_discovery::symtable::BindingId,
    pub(in crate::source_bodies) value: String,
    pub(in crate::source_bodies) cell: String,
}

struct Annotations<'a> {
    qualname: Option<&'a str>,
    items: AnnotationItems<'a>,
}

enum AnnotationItems<'a> {
    Signature(&'a [(&'a str, NodeId)]),
    Namespace(&'a CodeNameLayout<'a>),
}

struct CallablePublication<'a> {
    entry: ModuleCallableEntry,
    freevars: &'a [&'a str],
    cellvars: &'a [&'a str],
    symbol: &'a str,
    signature: PythonSignature,
    vararg: Option<&'a str>,
    varkw: Option<&'a str>,
    declaration: Vec<u8>,
    location: Position,
    execution: CodeExecutionKind,
}

/// The one lowered body of a source callable, and what each function object
/// of it needs. Lowering copies a `finally` suite for each exit through it, so
/// one callable can have more than one function object.
#[derive(Clone)]
pub(super) struct PublishedBody {
    id: FunctionId,
    line_table: Rc<[u8]>,
    task: Option<Rc<TaskLayout>>,
}

/// A body that lowering refused. A later copy reports the same cause.
#[derive(Clone, Copy)]
pub(super) struct RefusedBody {
    cause: BodyRefusal,
    nested: Option<RefusalSite>,
}

/// Physical implementation of an issued source callable. The namespace
/// publisher still owns its code object, signature, defaults and binding.
pub(super) struct CallableExecutable {
    pub body: FunctionIR,
    pub line_table: Vec<u8>,
    pub task_locals: Option<TaskLocals>,
}

/// The compiler-issued physical obligations of one direct or poll body.
#[derive(Clone)]
pub(super) struct CallableFrameContract {
    pub symbol: String,
    pub parameters: Vec<String>,
    pub execution: CodeExecutionKind,
    pub first_line: u32,
    pub frame_locals_exposed: bool,
}

impl CallableFrameContract {
    fn new(
        plan: &CallableDefinitionPlan<'_>,
        publication: &CallablePublication<'_>,
        frame_locals_exposed: bool,
    ) -> Self {
        let CallablePublication {
            symbol,
            signature,
            vararg,
            varkw,
            execution,
            ..
        } = publication;
        let closure = (*execution == CodeExecutionKind::Direct && !plan.code.freevars.is_empty())
            .then_some(molt_ir::MOLT_CLOSURE_PARAM_NAME);
        let parameters = closure
            .into_iter()
            .chain(signature.positional.iter().map(String::as_str))
            .chain(*vararg)
            .chain(signature.keyword_only.iter().map(String::as_str))
            .chain(*varkw);
        Self {
            symbol: (*symbol).to_owned(),
            parameters: parameters.map(str::to_owned).collect(),
            execution: *execution,
            first_line: plan.first_line,
            frame_locals_exposed,
        }
    }
}

impl Emitter<'_> {
    /// Lower a body at its first copy only. Nested suites would otherwise
    /// multiply the work at each level.
    fn published_body(
        &mut self,
        entry: ModuleCallableEntry,
        lower: impl FnOnce(&mut Self) -> Lowered<(FunctionIR, Vec<u8>, Option<TaskLayout>)>,
    ) -> Lowered<PublishedBody> {
        let missing = BodyRefusal::MissingActivation;
        let known = &mut *self.namespace.as_mut().ok_or(missing)?.declarations;
        match known.bodies.get(&entry) {
            Some(Ok(body)) => return Ok(body.clone()),
            Some(Err(refused)) => {
                known.refusals.extend(refused.nested);
                return Err(refused.cause);
            }
            None => {}
        }
        let checkpoint = self.refusal_count();
        let lowered = lower(self);
        let nested = self.failure_since(checkpoint);
        let known = &mut *self.namespace.as_mut().ok_or(missing)?.declarations;
        match lowered {
            Ok((body, line_table, task)) => {
                known.functions.push(body);
                let body = PublishedBody {
                    id: FunctionId::from_index(known.functions.len()),
                    line_table: line_table.into(),
                    task: task.map(Rc::new),
                };
                known.bodies.insert(entry, Ok(body.clone()));
                Ok(body)
            }
            Err(cause) => {
                let refused = RefusedBody { cause, nested };
                known.bodies.insert(entry, Err(refused));
                Err(cause)
            }
        }
    }

    pub(in crate::source_bodies) fn emit_callable(
        &mut self,
        id: NodeId,
    ) -> Lowered<Option<String>> {
        let context = self
            .namespace
            .as_ref()
            .ok_or(BodyRefusal::MissingActivation)?;
        let source = context.source;
        let input = context.input;
        let frame_locals_exposed = context.frame_locals_exposed;
        let tree = self.tree;
        let plan = source
            .callable_definition(id)
            .ok_or(BodyRefusal::CallablePlan)?;
        let source_declaration = plan.definition;
        let layout = &plan.code;
        let location = plan.position;
        let execution = match source_declaration.kind {
            FunctionKind::Sync => CodeExecutionKind::Direct,
            FunctionKind::Generator => CodeExecutionKind::Generator,
            FunctionKind::Async => CodeExecutionKind::Coroutine,
            FunctionKind::AsyncGenerator => CodeExecutionKind::AsyncGenerator,
        };
        if plan
            .binding
            .is_some_and(|(_, storage)| !self.declaration_binding_valid(plan.enclosing, storage))
        {
            return Err(BodyRefusal::BindingStorage);
        }
        let (posonlyargs, args, vararg, kwonlyargs, kw_defaults, kwarg, defaults) =
            match plan.arguments.map(|id| tree.node(id)) {
                Some(Node::Arguments {
                    posonlyargs,
                    args,
                    vararg,
                    kwonlyargs,
                    kw_defaults,
                    kwarg,
                    defaults,
                }) => (
                    posonlyargs.as_ref(),
                    args.as_ref(),
                    *vararg,
                    kwonlyargs.as_ref(),
                    kw_defaults.as_ref(),
                    *kwarg,
                    defaults.as_ref(),
                ),
                None => (&[][..], &[][..], None, &[][..], &[][..], None, &[][..]),
                Some(
                    Node::Module { .. }
                    | statements!()
                    | expressions!()
                    | Node::Comprehension { .. }
                    | Node::ExceptHandler { .. }
                    | Node::Arg { .. }
                    | Node::Keyword { .. }
                    | Node::Alias { .. }
                    | Node::WithItem { .. }
                    | Node::MatchCase { .. }
                    | patterns!()
                    | type_parameters!(),
                ) => return Err(BodyRefusal::ParameterLayout),
            };
        if kwonlyargs.len() != kw_defaults.len() {
            return Err(BodyRefusal::ParameterLayout);
        }
        let mut annotations = Vec::new();
        let annotated_positional = if source.target().minor() >= 15 {
            [posonlyargs, args]
        } else {
            [args, posonlyargs]
        };
        for &parameter in annotated_positional
            .into_iter()
            .flatten()
            .chain(&vararg)
            .chain(kwonlyargs)
            .chain(&kwarg)
        {
            let Node::Arg { arg, annotation } = tree.node(parameter) else {
                return Err(BodyRefusal::ParameterLayout);
            };
            if let Some(annotation) = annotation {
                annotations.push((arg.as_ref(), *annotation));
            }
        }
        if let Some(returns) = plan.returns {
            annotations.push(("return", returns));
        }
        let reserved_symbol = *input
            .code_symbols
            .get(&CodeSite::Definition(source_declaration.owner))
            .filter(|symbol| !symbol.is_empty() && **symbol != input.symbol)
            .ok_or(BodyRefusal::MissingSymbol)?;
        let poll_symbol;
        let symbol = if execution == CodeExecutionKind::Direct {
            reserved_symbol
        } else {
            poll_symbol = format!("{reserved_symbol}_poll");
            &poll_symbol
        };
        let doc = plan
            .statements
            .first()
            .and_then(|&stmt| tree.statement_docstring(stmt))
            .and_then(|value| match value {
                Constant::Str(text) => Some(text),
                Constant::Bytes(_)
                | Constant::Int(_)
                | Constant::Float(_)
                | Constant::Complex(..)
                | Constant::True
                | Constant::False
                | Constant::None
                | Constant::Ellipsis => None,
            });
        // The source-level call solver sees no user argument for a
        // generator expression. Its code object takes the outer iterator.
        let implicit = usize::from(plan.arguments.is_none());
        let positional_count = source_declaration.positional.len() + implicit;
        let (positional, rest) = layout
            .variables
            .split_at_checked(positional_count)
            .ok_or(BodyRefusal::ParameterLayout)?;
        let (keyword_only, rest) = rest
            .split_at_checked(kwonlyargs.len())
            .ok_or(BodyRefusal::ParameterLayout)?;
        let mut variadic = rest.iter().copied();
        let vararg_name = vararg
            .is_some()
            .then(|| variadic.next().ok_or(BodyRefusal::ParameterLayout))
            .transpose()?;
        let varkw_name = kwarg
            .is_some()
            .then(|| variadic.next().ok_or(BodyRefusal::ParameterLayout))
            .transpose()?;
        let count = |length| u32::try_from(length).map_err(|_| BodyRefusal::ParameterLayout);
        let (positional_or_keyword, keyword_parameters) = source_declaration
            .keywords
            .split_at_checked(args.len())
            .ok_or(BodyRefusal::ParameterLayout)?;
        if !positional_or_keyword
            .iter()
            .map(|(name, _)| name.as_str())
            .eq(positional[implicit + posonlyargs.len()..].iter().copied())
            || !keyword_parameters
                .iter()
                .map(|(name, _)| name.as_str())
                .eq(keyword_only.iter().copied())
        {
            return Err(BodyRefusal::ParameterLayout);
        }
        let has_default = |parameter| {
            source_declaration
                .required
                .binary_search(parameter)
                .is_err()
        };
        let shape = PythonSignature {
            positional: positional.iter().copied().map(String::from).collect(),
            positional_only: count(posonlyargs.len())?,
            keyword_only: keyword_only.iter().copied().map(String::from).collect(),
            positional_defaults: count(
                source_declaration
                    .positional
                    .iter()
                    .filter(|parameter| has_default(parameter))
                    .count(),
            )?,
            keyword_only_defaults: keyword_parameters
                .iter()
                .filter(|(_, parameter)| has_default(parameter))
                .map(|(name, _)| name.clone())
                .collect(),
            var_positional: vararg.is_some(),
            var_keyword: kwarg.is_some(),
        };
        if !shape.is_well_formed() {
            return Err(BodyRefusal::SignatureLayout);
        }
        let qualname = plan.qualname.as_ref();
        let declaration = CompiledDeclaration {
            first_line: plan.first_line,
            posonly: shape.positional_only,
            positional: count(positional.len())?,
            keyword_only: count(keyword_only.len())?,
            execution,
            vararg: shape.var_positional,
            varkw: shape.var_keyword,
            future_annotations: source.future_annotations(),
            module_scope: false,
            method: source.target().minor() >= 14 && self.class_namespace.is_some(),
            has_docstring: source.target().minor() >= 14 && doc.is_some(),
            name: plan.name,
            qualname,
            filename: input.filename,
            doc,
            varnames: &layout.variables,
            code_names: &layout.names,
            freevars: &layout.freevars,
            cellvars: &layout.cellvars,
        }
        .encode()
        .map_err(|_| BodyRefusal::CodeEncoding)?;
        let entry = ModuleCallableEntry::Body(plan.owner);
        let publication = CallablePublication {
            entry,
            freevars: &layout.freevars,
            cellvars: &layout.cellvars,
            symbol,
            signature: shape,
            vararg: vararg_name,
            varkw: varkw_name,
            declaration,
            location,
            execution,
        };
        let body = self.published_body(entry, |emitter| {
            let context = emitter
                .namespace
                .take()
                .ok_or(BodyRefusal::MissingActivation)?;
            let frame = CallableFrameContract::new(&plan, &publication, frame_locals_exposed);
            let executable = emitter.lower_declared_callable(
                source,
                input,
                &plan,
                &publication,
                frame.clone(),
                context.declarations,
            );
            emitter.namespace = Some(context);
            let CallableExecutable {
                body,
                line_table,
                task_locals,
            } = executable?;
            let Some(slots) = task_locals else {
                return Ok((body, line_table, None));
            };
            let variables = layout
                .variables
                .iter()
                .chain(
                    layout
                        .cellvars
                        .iter()
                        .filter(|name| !layout.variables.contains(name)),
                )
                .map(|name| (*name).to_owned())
                .collect::<Vec<_>>();
            let free = layout
                .freevars
                .iter()
                .map(|name| (*name).to_owned())
                .collect::<Vec<_>>();
            let task = TaskLayout::admit(
                execution,
                &frame.parameters,
                &publication.signature,
                &variables,
                &free,
                slots,
                &body.ops,
            )?;
            Ok((body, line_table, Some(task)))
        })?;
        // Decorators and defaults run in this activation, once for each copy.
        // They can publish their own lambdas and generator expressions
        // before the new binding.
        let mut decorators = Vec::with_capacity(plan.decorators.len());
        for &decorator in plan.decorators {
            decorators.push((self.expression(decorator)?.name, tree.position(decorator)));
        }
        let none = self.value(OpIR::new(OpKind::ConstNone), None).name;
        // Defaults execute in the defining activation, in source order.
        // The signature only records which arguments can consume defaults.
        let defaults = if defaults.is_empty() {
            none.clone()
        } else if let Some(site) = plan.arguments
            && source.tuple_constants().at(site).is_some()
        {
            self.load_tuple(site, Some(location))?
        } else {
            let mut elements = Vec::with_capacity(defaults.len());
            for &default in defaults {
                elements.push(self.expression(default)?.name);
            }
            self.emit_value(OpKind::TupleNew, elements, Some(location))
        };
        let mut keywords = Vec::new();
        for (name, &default) in keyword_only.iter().zip(kw_defaults) {
            if let Some(value) = default {
                keywords.push(self.string(name));
                keywords.push(self.expression(value)?.name);
            }
        }
        let keyword_defaults = if keywords.is_empty() {
            none.clone()
        } else {
            self.emit_value(OpKind::DictNew, keywords, Some(location))
        };

        let type_params = self.type_parameters(plan.parameters, location)?;
        // The order is the child's co_freevars, irrespective of the
        // order in which the enclosing activation produced those cells.
        let mut captures = Vec::with_capacity(layout.freevars.len());
        for &(key, storage) in &layout.captures {
            let cell = if let Some(parameter) = type_params.iter().find(|param| param.key == key) {
                Some(parameter.cell.clone())
            } else {
                use molt_discovery::closed_world::scope::Storage;
                match storage {
                    Storage::Cell(_) | Storage::TypeParameterCell(_) => {
                        self.capture_cell(key, Some(location))
                    }
                    Storage::UnresolvedOwner => return Err(BodyRefusal::UnresolvedOwner),
                    Storage::ClassNamespace | Storage::Fast | Storage::Global => {
                        return Err(BodyRefusal::BindingStorage);
                    }
                }
            };
            captures.push(cell.ok_or(BodyRefusal::MissingCell)?);
        }
        let (mut function, closure) = self.publish_source_callable(
            publication,
            &body,
            [defaults, keyword_defaults],
            captures,
        )?;
        if let Node::GeneratorExp { generators, .. } = tree.node(id) {
            // This fresh function cannot be replaced by evaluating the
            // iterable. Construct its task directly with the admitted layout.
            let task = body.task.ok_or(BodyRefusal::TaskLayout)?;
            let Node::Comprehension { iter, is_async, .. } = tree.node(generators[0]) else {
                return Err(BodyRefusal::syntax(tree, generators[0]));
            };
            let pos = tree
                .position(*iter)
                .ok_or_else(|| BodyRefusal::syntax(tree, *iter))?;
            let iterable = self.captured_expression(*iter)?;
            let mut words = vec![function];
            words.extend(closure);
            if task.prepared_iterator.is_some() {
                words.push(iterable.name.clone());
            }
            words.push(self.prepare_iterator(iterable, *is_async, pos)?);
            let mut allocation = OpIR::new(OpKind::AllocTask);
            allocation.s_value = Some(symbol.to_owned());
            allocation.value = Some(task.size);
            allocation.cold_mut().task_kind = Some(task.kind_name().into());
            allocation.args = Some(words);
            return Ok(Some(self.value(allocation, Some(location)).name));
        }
        if !annotations.is_empty() {
            if source.target().minor() >= 14 {
                let evaluator = self.deferred_type(
                    plan.owner,
                    &type_params,
                    Some(Annotations {
                        qualname: Some(qualname),
                        items: AnnotationItems::Signature(&annotations),
                    }),
                )?;
                self.set_attribute(
                    &function,
                    molt_codegen_abi::NameId::DunderAnnotate.as_str(),
                    evaluator,
                );
            } else {
                let metadata =
                    self.annotation_mapping(&annotations, Some(location), &type_params)?;
                self.set_attribute(
                    &function,
                    molt_codegen_abi::NameId::DunderAnnotations.as_str(),
                    metadata.name,
                );
            }
        }
        if !type_params.is_empty() {
            let values = type_params.into_iter().map(|p| p.value).collect::<Vec<_>>();
            let tuple = self.emit_value(OpKind::TupleNew, values, Some(location));
            self.set_attribute(
                &function,
                molt_discovery::catalog_generated::TYPE_PARAMETERS,
                tuple,
            );
        }
        for (decorator, position) in decorators.into_iter().rev() {
            function = self.emit_value(OpKind::CallFunc, [decorator, function], position);
        }
        if let Some((name, _)) = plan.binding {
            if plan.enclosing == molt_discovery::closed_world::scope::ScopeId::MODULE
                && let Some(origins) = self
                    .namespace
                    .as_mut()
                    .and_then(|ns| ns.declarations.entry.as_mut())
            {
                origins.insert(
                    function.clone(),
                    super::EntryOrigin::Definition {
                        body: body.id,
                        decorated: !plan.decorators.is_empty(),
                        execution,
                        captures: !layout.freevars.is_empty(),
                    },
                );
            }
            self.store_declaration(id, name, function, location)?;
            Ok(None)
        } else {
            Ok(Some(function))
        }
    }

    fn lower_declared_callable(
        &mut self,
        source: &ProgramSource,
        input: &ModuleInitializerInput<'_>,
        plan: &CallableDefinitionPlan<'_>,
        publication: &CallablePublication<'_>,
        frame: CallableFrameContract,
        declarations: &mut super::class::NamespaceDeclarations,
    ) -> Lowered<CallableExecutable> {
        let frame_locals_exposed = frame.frame_locals_exposed;
        let context = ModuleCallableContext {
            scopes: source.lexical_scopes(),
            scope: plan.scope,
            variables: &plan.code.variables,
            module: input.owner(),
            global_layout: input.global_layout,
            frame: &plan.code.frame,
            captures: &plan.code.captures,
            imports: input.imports,
            reserved_code_symbols: self
                .reserved_code_symbols
                .ok_or(BodyRefusal::MissingSymbol)?,
        };
        let enclosing_regions = std::mem::take(&mut declarations.regions);
        let namespace = super::NamespaceEmission {
            source,
            input,
            frame_locals_exposed,
            declarations,
        };
        if publication.execution != CodeExecutionKind::Direct {
            let result = Emitter::lower_stateful_callable(source, plan, &frame, context, namespace);
            declarations.regions = enclosing_regions;
            let (executable, imports) = result?;
            self.used_module_imports.extend(imports);
            return Ok(executable);
        }
        let has_closure = !context.captures.is_empty();
        let body = Emitter::lower(
            source,
            plan.owner,
            frame_locals_exposed,
            crate::source_bodies::BodyContext::Declared(context, namespace),
        );
        let regions = std::mem::replace(&mut declarations.regions, enclosing_regions);
        let mut body = body.map_err(|(cause, _)| cause)?;
        // Home slots follow co_varnames. At the physical entry *args
        // precedes the keyword-only parameters. FrameHomeStore binds
        // each incoming operand by name to its lexical slot.
        if body.parameters.len() != publication.signature.parameter_count()
            || !plan.code.variables.iter().copied().eq(body
                .parameters
                .iter()
                .chain(&body.locals)
                .map(String::as_str))
        {
            return Err(BodyRefusal::ParameterLayout);
        }
        self.used_global_slots.append(&mut body.used_global_slots);
        self.used_module_imports
            .append(&mut body.used_module_imports);
        body.ops[0].op.s_value = Some(frame.symbol.clone());
        let (ops, line_table) =
            super::class::publish_locations(body.ops, regions, |_, locations| {
                locations.code_table(i64::from(plan.first_line))
            });
        let params = frame.parameters;
        let mut parameter_custody = vec![ParameterCustody::Transferred; params.len()];
        if has_closure {
            if parameter_custody.len() == 1 {
                // Closure-only entries transfer no parameters.
                parameter_custody.clear();
            } else {
                parameter_custody[0] = ParameterCustody::Borrowed;
            }
        }
        let function_body = FunctionIR {
            name: frame.symbol,
            module: input.owner().map(str::to_owned),
            source_file: Some(input.filename.to_owned()),
            return_abi: FunctionReturnAbi::Value,
            execution_context: ExecutionContextPolicy::Local,
            frame_locals_exposed,
            parameter_custody,
            param_types: (!params.is_empty()).then(|| vec!["i64".to_owned(); params.len()]),
            params,
            ops,
            ..FunctionIR::default()
        };
        Ok(CallableExecutable {
            body: function_body,
            line_table,
            task_locals: None,
        })
    }

    /// Make one function object of a published body.
    fn publish_source_callable(
        &mut self,
        publication: CallablePublication<'_>,
        body: &PublishedBody,
        defaults: [String; 2],
        captures: Vec<String>,
    ) -> Lowered<(String, Option<String>)> {
        let task = body.task.as_deref();
        let CallablePublication {
            entry,
            freevars,
            cellvars,
            symbol,
            signature,
            vararg,
            varkw,
            declaration,
            location,
            execution,
        } = publication;
        let position = Some(location);
        let [defaults, keyword_defaults] = defaults;
        if captures.len() != freevars.len() {
            return Err(BodyRefusal::CellLayout);
        }
        let closure =
            (!captures.is_empty()).then(|| self.emit_value(OpKind::TupleNew, captures, position));
        let mut make = if let Some(closure) = &closure {
            let mut make = OpIR::new(OpKind::FuncNewClosure);
            make.args = Some(vec![closure.clone()]);
            make
        } else {
            let mut make = OpIR::new(OpKind::FuncNew);
            make.direct_shape = signature.direct_shape();
            make
        };
        make.s_value = Some(symbol.to_owned());
        make.value = Some(
            i64::try_from(signature.parameter_count()).map_err(|_| BodyRefusal::IndexOverflow)?,
        );
        if execution == CodeExecutionKind::Direct {
            make.cold_mut().python_signature = Some(signature.clone());
        }
        if let Some(task) = task {
            task.stamp_constructor(&mut make);
        }
        let tree = self.tree;
        self.namespace
            .as_mut()
            .ok_or(BodyRefusal::MissingActivation)?
            .declarations
            .published
            .0
            .entry(entry)
            .or_insert_with(|| ModuleCallableDeclaration {
                owner: match entry {
                    ModuleCallableEntry::Body(owner) => Some(tree.source_key(owner).coordinates()),
                    ModuleCallableEntry::Annotation(_) | ModuleCallableEntry::TypeValue(_) => None,
                },
                symbol: symbol.to_owned(),
                signature,
                vararg: vararg.map(str::to_owned),
                varkw: varkw.map(str::to_owned),
                freevars: freevars.iter().copied().map(String::from).collect(),
                cellvars: cellvars.iter().copied().map(String::from).collect(),
                execution_kind: execution,
            });
        let function = self.value(make, position).name;
        self.check(self.exception_label);
        let globals = self.runtime_call(RuntimeFn::GlobalsBuiltin, [], position);
        let name = self.string(molt_codegen_abi::NameId::DunderName.as_str());
        let none = self.value(OpIR::new(OpKind::ConstNone), None).name;
        let runtime_name =
            self.emit_value(OpKind::DictGet, [globals.clone(), name, none], position);
        let declaration = self.bytes(declaration);
        let locations = self.bytes(body.line_table.to_vec());
        let mut initialize = OpIR::new(OpKind::FunctionInitCompiled);
        initialize.s_value = Some(symbol.to_owned());
        initialize.args = Some(vec![
            function.clone(),
            runtime_name,
            defaults,
            keyword_defaults,
            declaration,
            locations,
        ]);
        let code = self.value(initialize, position).name;
        let mut bind = OpIR::new(OpKind::CodeSlotSet);
        bind.s_value = Some(symbol.to_owned());
        bind.args = Some(vec![code, globals]);
        self.effect(bind, position);
        self.check(self.exception_label);
        if execution != CodeExecutionKind::Direct {
            // Only a fully admitted poll body can replace these operands
            // with its checked, ordinary runtime layout tuple.
            let mut register = OpIR::new(OpKind::StatefulLocalsRegister);
            register.s_value = Some(symbol.to_owned());
            if let Some(task) = task {
                register.args = Some(vec![self.temp(), self.temp()]);
                let mut registration = Vec::new();
                task.emit_registration(register, self.exception_label, &mut registration)?;
                for operation in registration {
                    self.push(operation, position);
                }
            } else {
                let names = self.value(OpIR::new(OpKind::ConstNone), None).name;
                let layout = self.value(OpIR::new(OpKind::ConstNone), None).name;
                register.args = Some(vec![names, layout]);
                self.effect(register, position);
            }
            self.check(self.exception_label);
        }
        Ok((function, closure))
    }

    fn type_qualname(&self, name: &str) -> Lowered<String> {
        let (owner, local) = if let Some(class) = &self.class_namespace {
            (class.scope, false)
        } else if let Some((_, owner)) = self.callable_scope {
            (owner, true)
        } else {
            return Ok(name.to_owned());
        };
        let parent = self.source.lexical_scopes().scope(owner).node;
        let qualname = self
            .source
            .definition_qualname(parent)
            .ok_or(BodyRefusal::QualifiedName)?;
        Ok(if local {
            format!("{qualname}.<locals>.{name}")
        } else {
            format!("{qualname}.{name}")
        })
    }

    pub(super) fn emit_alias(
        &mut self,
        site: NodeId,
        target: NodeId,
        parameters: &[NodeId],
        value: NodeId,
    ) -> Lowered<()> {
        let position = self.statement_line(site)?;
        let pos = Some(position);
        let Node::Name { id: binding, .. } = self.tree.node(target) else {
            return Err(BodyRefusal::BindingStorage);
        };
        let name = &self
            .source
            .type_evaluator(value)
            .ok_or(BodyRefusal::EvaluatorPlan)?
            .name;
        let factory = self.syntax_member(SyntaxMember::Alias, pos);
        let params = self.type_parameters(parameters, position)?;
        let evaluator = self.type_value(value, &params)?;
        let args = params.iter().map(|p| p.value.clone()).collect::<Vec<_>>();
        let tuple = self.emit_value(OpKind::TupleNew, args, pos);
        let globals = self.runtime_call(RuntimeFn::GlobalsBuiltin, [], pos);
        let module_key = self.string(molt_codegen_abi::NameId::DunderName.as_str());
        let module = self.emit_value(OpKind::Index, [globals, module_key], pos);
        let qualname = self.string(&self.type_qualname(name)?);
        let simple = self.string(name);
        let alias = self.emit_value(
            OpKind::CallFunc,
            [factory, simple, evaluator, tuple, module, qualname],
            pos,
        );
        self.store_declaration(target, binding, alias, position)
    }

    pub(super) fn type_parameters(
        &mut self,
        parameters: &[NodeId],
        position: Position,
    ) -> Lowered<Vec<TypeBinding>> {
        if parameters.is_empty() {
            return Ok(Vec::new());
        }
        let pos = Some(position);
        let factory = self.syntax_member(SyntaxMember::Parameter, pos);
        let mut params = Vec::with_capacity(parameters.len());
        let mut evaluators = Vec::with_capacity(parameters.len());
        for &parameter in parameters {
            let node = self.tree.node(parameter);
            let (name, bound, default) = match node {
                Node::TypeVar {
                    name,
                    bound,
                    default_value,
                } => (name, *bound, *default_value),
                Node::ParamSpec {
                    name,
                    default_value,
                }
                | Node::TypeVarTuple {
                    name,
                    default_value,
                } => (name, None, *default_value),
                Node::Module { .. }
                | statements!()
                | expressions!()
                | auxiliary!()
                | patterns!() => return Err(BodyRefusal::TypeParameterLayout),
            };
            let spelling = self.string(name);
            let kind = self.string(node.kind().as_str());
            let value = self.emit_value(OpKind::CallFunc, [factory.clone(), spelling, kind], pos);
            let cell = self.runtime_call(RuntimeFn::CellNew, [value.clone()], pos);
            params.push(TypeBinding {
                variadic: matches!(node, Node::TypeVarTuple { .. }),
                key: self.binding(parameter)?,
                value,
                cell,
            });
            evaluators.push((bound, default));
        }
        // A bound or default may reference any parameter, including itself.
        // Install lazy code only after all cells have been allocated.
        let mut attach = None;
        for (parameter, (bound, default)) in params.iter().zip(evaluators) {
            if bound.is_none() && default.is_none() {
                continue;
            }
            let setter = attach
                .get_or_insert_with(|| self.syntax_member(SyntaxMember::Evaluators, pos))
                .clone();
            let none = self.value(OpIR::new(OpKind::ConstNone), None).name;
            let (bound, constraints) = match bound {
                Some(expr) if matches!(self.tree.node(expr), Node::Tuple { .. }) => {
                    (none.clone(), self.type_value(expr, &params)?)
                }
                Some(expr) => (self.type_value(expr, &params)?, none.clone()),
                None => (none.clone(), none.clone()),
            };
            let default = match default {
                Some(expr) => self.type_value(expr, &params)?,
                None => none,
            };
            self.emit_value(
                OpKind::CallFunc,
                [setter, parameter.value.clone(), bound, constraints, default],
                pos,
            );
        }
        Ok(params)
    }

    fn type_value(&mut self, expression: NodeId, parameters: &[TypeBinding]) -> Lowered<String> {
        self.deferred_type(expression, parameters, None)
    }

    pub(super) fn namespace_annotation_function(
        &mut self,
        owner: NodeId,
        qualname: Option<&str>,
        layout: &CodeNameLayout<'_>,
    ) -> Lowered<String> {
        self.deferred_type(
            owner,
            &[],
            Some(Annotations {
                qualname,
                items: AnnotationItems::Namespace(layout),
            }),
        )
    }

    fn deferred_type(
        &mut self,
        expression: NodeId,
        parameters: &[TypeBinding],
        annotations: Option<Annotations<'_>>,
    ) -> Lowered<String> {
        let ctx = self
            .namespace
            .as_ref()
            .ok_or(BodyRefusal::MissingActivation)?;
        let source = ctx.source;
        let input = ctx.input;
        let exposed = ctx.frame_locals_exposed;
        let info = source
            .type_evaluator(expression)
            .ok_or(BodyRefusal::EvaluatorPlan)?;
        let location = if expression == molt_discovery::Tree::ROOT {
            // The module prologue and its evaluator start on line one,
            // even when the first annotation follows executable statements.
            Position {
                line: 1,
                col: 0,
                end_line: 1,
                end_col: 0,
            }
        } else {
            self.tree
                .position(expression)
                .ok_or(BodyRefusal::SourcePosition)?
        };
        let pos = Some(location);
        let format = source.target().minor() >= 14;
        let (qualname, symbol, entry, names) = if let Some(annotation) = &annotations {
            (
                annotation.qualname.map_or_else(
                    || info.name.to_string(),
                    |parent| format!("{parent}.{}", info.name),
                ),
                self.evaluator_symbol(expression)?,
                ModuleCallableEntry::Annotation(expression),
                vec!["format"],
            )
        } else {
            (
                self.type_qualname(&info.name)?,
                self.evaluator_symbol(expression)?,
                ModuleCallableEntry::TypeValue(expression),
                if format {
                    vec![molt_discovery::symtable::TYPE_FORMAT]
                } else {
                    Vec::new()
                },
            )
        };
        let has_default = format && annotations.is_none();
        let freevars = info
            .freevars
            .iter()
            .map(AsRef::as_ref)
            .collect::<Vec<&str>>();
        // The ordinal check is emitted by the namespace evaluator. Its
        // operand belongs in co_names, not in the child's source symbols.
        let state = match &annotations {
            Some(Annotations {
                items: AnnotationItems::Namespace(layout),
                ..
            }) if layout.shared_annotation_state => {
                Some(molt_discovery::symtable::CONDITIONAL_ANNOTATIONS)
            }
            _ => None,
        };
        let globals = state
            .into_iter()
            .chain(
                info.globals
                    .iter()
                    .map(AsRef::as_ref)
                    .filter(|name| Some(*name) != state),
            )
            .collect::<Vec<&str>>();
        let mut captures = Vec::with_capacity(freevars.len());
        let frame = info.frame.as_ref().ok_or(BodyRefusal::UnresolvedOwner)?;
        let ids = info.captures.as_ref().ok_or(BodyRefusal::UnresolvedOwner)?;
        for &key in ids {
            let cell = parameters
                .iter()
                .find(|p| p.key == key)
                .map(|p| p.cell.clone())
                .or_else(|| self.capture_cell(key, pos))
                .ok_or(BodyRefusal::MissingCell)?;
            captures.push(cell);
        }
        let mut variables = names.clone();
        variables.extend(info.variables.iter().map(AsRef::as_ref));
        let cells = info
            .cellvars
            .iter()
            .map(AsRef::as_ref)
            .collect::<Vec<&str>>();
        let declaration = CompiledDeclaration {
            first_line: location.line,
            posonly: u32::from(format),
            positional: u32::from(format),
            keyword_only: 0,
            execution: CodeExecutionKind::Direct,
            vararg: false,
            varkw: false,
            future_annotations: source.future_annotations(),
            module_scope: false,
            method: false,
            has_docstring: false,
            name: &info.name,
            qualname: &qualname,
            filename: input.filename,
            doc: None,
            varnames: &variables,
            code_names: &globals,
            freevars: &freevars,
            cellvars: &cells,
        }
        .encode()
        .map_err(|_| BodyRefusal::CodeEncoding)?;
        let signature = PythonSignature {
            positional: names.iter().map(|s| s.to_string()).collect(),
            positional_only: u32::from(format),
            keyword_only: Vec::new(),
            positional_defaults: u32::from(has_default),
            keyword_only_defaults: Vec::new(),
            var_positional: false,
            var_keyword: false,
        };
        let body = self.published_body(entry, |emitter| {
            let mut emit = Emitter::new(
                source,
                input.owner(),
                input.global_layout,
                frame
                    .format
                    .filter(|_| !names.is_empty())
                    .into_iter()
                    .map(|key| {
                        source
                            .lexical_scopes()
                            .symbols()
                            .home(frame.id(), key)
                            .map(|home| (home, 0))
                    })
                    .collect::<Option<_>>()
                    .ok_or(BodyRefusal::MissingCodeLayout)?,
                input.imports,
            );
            emit.evaluating_type = true;
            emit.reserved_code_symbols = emitter.reserved_code_symbols;
            emit.frame = Some(frame.id());
            for (&key, &name) in frame.variables.iter().zip(&variables[names.len()..]) {
                emit.local_slot(emit.home(key).ok_or(BodyRefusal::MissingCodeLayout)?, name);
            }
            emit.writable_frame = exposed;
            let mut enter = OpIR::new(OpKind::TraceEnterSlot);
            enter.s_value = Some(symbol.clone());
            enter.value = Some(
                FrameShape {
                    homes: u32::try_from(variables.len() + freevars.len())
                        .map_err(|_| BodyRefusal::IndexOverflow)?,
                    descending: format,
                }
                .entry_value(),
            );
            emit.push(enter, None);
            emit.check(super::NO_FRAME_FAILURE);
            if let Some(name) = names.first() {
                let mut store = OpIR::new(OpKind::FrameHomeStore);
                store.args = Some(vec![name.to_string()]);
                store.value = Some(0);
                let view = emit.value(store, None);
                emit.bind_parameter(0, view.name);
            }
            // An evaluator's cells are inline variables. Its layout has no
            // additional cell-only suffix before the captures.
            if !emit.create_cells(frame, names.len())?.is_empty() {
                return Err(BodyRefusal::CellLayout);
            }
            emit.mapping = crate::source_bodies::MappingFact::Absent;
            for (index, &key) in ids.iter().enumerate() {
                if frame.captures_mapping(key) {
                    emit.mapping = crate::source_bodies::MappingFact::Present(
                        crate::source_bodies::MappingSource::Capture(key),
                    );
                }
                let ordinal = emit.int(index as i64);
                let cell = emit.runtime_call(
                    RuntimeFn::ClosureCell,
                    [molt_ir::MOLT_CLOSURE_PARAM_NAME.to_owned(), ordinal],
                    None,
                );
                emit.bind_cell_home(
                    key,
                    cell,
                    index + variables.len(),
                    frame.shadowed_capture(key),
                );
            }
            if let Some(name) = names.first() {
                let arg = emit.load_local(0, name, pos);
                emit.check_annotation_format(arg.name, pos);
            }
            emit.namespace = emitter.namespace.take();
            let lowered = (|| {
                let result = if let Some(annotation) = annotations {
                    match annotation.items {
                        AnnotationItems::Signature(items) => {
                            emit.annotation_mapping(items, pos, &[])?
                        }
                        AnnotationItems::Namespace(layout) => {
                            emit.namespace_annotation_mapping(layout, pos)?
                        }
                    }
                } else {
                    emit.expression(expression)?
                };
                emit.exit(result, pos)
            })();
            emitter.namespace = emit.namespace.take();
            lowered?;
            emit.append_callable_unwind();
            emitter
                .used_global_slots
                .append(&mut emit.used_global_slots);
            emitter
                .used_module_imports
                .append(&mut emit.used_module_imports);
            let (ops, table) =
                super::class::publish_locations(emit.ops, Vec::new(), |_, locations| {
                    locations.code_table(i64::from(location.line))
                });
            let mut params = signature.positional.clone();
            let mut custody = vec![ParameterCustody::Transferred; params.len()];
            if !freevars.is_empty() {
                params.insert(0, molt_ir::MOLT_CLOSURE_PARAM_NAME.to_owned());
                if format {
                    custody.insert(0, ParameterCustody::Borrowed);
                }
            }
            let body = FunctionIR {
                name: symbol.clone(),
                module: input.owner().map(str::to_owned),
                source_file: Some(input.filename.to_owned()),
                return_abi: FunctionReturnAbi::Value,
                execution_context: ExecutionContextPolicy::Local,
                frame_locals_exposed: exposed,
                parameter_custody: custody,
                param_types: (!params.is_empty()).then(|| vec!["i64".to_owned(); params.len()]),
                params,
                ops,
                ..FunctionIR::default()
            };
            Ok((body, table, None))
        })?;
        let none = self.value(OpIR::new(OpKind::ConstNone), None).name;
        let defaults = if has_default {
            let one = self.int(1);
            self.emit_value(OpKind::TupleNew, [one], pos)
        } else {
            none.clone()
        };
        let (function, _) = self.publish_source_callable(
            CallablePublication {
                entry,
                symbol: &symbol,
                signature,
                vararg: None,
                varkw: None,
                declaration,
                location,
                execution: CodeExecutionKind::Direct,
                freevars: &freevars,
                cellvars: &cells,
            },
            &body,
            [defaults, none],
            captures,
        )?;
        Ok(function)
    }

    /// The symbol the source's reservation issued for the evaluator code
    /// object of `owner`. The reservation is the one authority for every
    /// code object the module declares.
    fn evaluator_symbol(&self, owner: NodeId) -> Lowered<String> {
        let ctx = self
            .namespace
            .as_ref()
            .ok_or(BodyRefusal::MissingActivation)?;
        ctx.input
            .code_symbols
            .get(&CodeSite::Evaluator(ctx.source.tree().source_key(owner)))
            .map(|symbol| (*symbol).to_owned())
            .ok_or(BodyRefusal::MissingSymbol)
    }

    fn check_annotation_format(&mut self, format: String, pos: Option<Position>) {
        let limit = self.int(2);
        let ordering = self.emit_value(OpKind::Gt, [format, limit], pos);
        let no = self.literal(&Constant::False, None).name;
        let supported = self.emit_value(OpKind::Is, [ordering, no], pos);
        let unsupported = self.emit_value(OpKind::Not, [supported], pos);
        self.begin_if(unsupported, pos);
        self.raise_builtin(BuiltinExc::NotImplementedError, None, pos);
        self.push(OpIR::new(OpKind::EndIf), pos);
    }

    fn annotation_mapping(
        &mut self,
        items: &[(&str, NodeId)],
        pos: Option<Position>,
        parameters: &[TypeBinding],
    ) -> Lowered<Operand> {
        let mut args = Vec::with_capacity(items.len() * 2);
        let enclosing = self.type_names.len();
        self.type_names.extend_from_slice(parameters);
        for &(key, expr) in items {
            args.push(self.string(key));
            let value = if self.source.future_annotations() {
                let text = self
                    .tree
                    .annotation_text(expr)
                    .ok_or(BodyRefusal::AnnotationText)?;
                self.string(text)
            } else if let Node::Starred { value, .. } = self.tree.node(expr) {
                // A variadic annotation unpacks exactly one item.
                let value = self.captured_expression(*value)?;
                self.unpack_items(value.name, 1, None, self.tree.position(expr))
                    .next()
                    .expect("one unpack target")
            } else {
                self.captured_expression(expr)?.name
            };
            args.push(value);
        }
        self.type_names.truncate(enclosing);
        let mut dict = OpIR::new(OpKind::DictNew);
        dict.args = Some(args);
        Ok(self.value(dict, pos))
    }
}
