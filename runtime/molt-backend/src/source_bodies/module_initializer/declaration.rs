//! Publish source declarations with executable bodies bound to their slots.

use super::task::{TaskLayout, TaskLocal};
use super::{
    BodyRefusal, Emitter, FrameLocations, Lowered, ModuleCallableDeclaration, ModuleCallableEntry,
    ModuleInitializerInput, Operand, located_operations,
};
use crate::source_bodies::ModuleCallableContext;
use molt_codegen_abi::code_location::{CodeLocation, LocationRows};
use molt_codegen_abi::exception_layout::BuiltinExc;
use molt_discovery::closed_world::program::{CallableStatementPlan, ProgramSource};
use molt_discovery::closed_world::scan::FunctionKind;
use molt_discovery::closed_world::scope::ScopeKind;
use molt_discovery::{
    Constant, Node, NodeId, Position, SourceKey, TargetMinor, TargetPythonFeature,
};
use molt_ir::call_binding::PythonSignature;
use molt_ir::compiled_declaration::{CodeExecutionKind, CompiledDeclaration};
use molt_ir::frame_entry::{FRAME_ENTRY_STATEFUL, FrameEntryKind, FrameShape};
use molt_ir::runtime_fn_generated::RuntimeFn;
use molt_ir::tir::op_kinds_generated::ExceptionEdgeKind;
use molt_ir::{
    ExecutionContextPolicy, FunctionIR, FunctionReturnAbi, OpIR, OpKind, ParameterCustody,
};

struct CallablePublication<'a> {
    entry: ModuleCallableEntry,
    symbol: &'a str,
    signature: PythonSignature,
    vararg: Option<&'a str>,
    varkw: Option<&'a str>,
    declaration: Vec<u8>,
    location: Position,
    python_body: bool,
    execution: CodeExecutionKind,
}

/// Physical implementation of an issued source callable. The namespace
/// publisher still owns its code object, signature, defaults and binding.
pub(super) struct CallableExecutable {
    pub body: FunctionIR,
    pub line_table: Vec<u8>,
    pub task_locals: Option<Vec<TaskLocal>>,
}

/// The compiler-issued physical obligations of one direct or poll body.
#[derive(Clone)]
pub struct CallableFrameContract {
    pub symbol: String,
    pub parameters: Vec<String>,
    pub frame: FrameEntryKind,
    pub execution: CodeExecutionKind,
    pub first_line: u32,
    pub frame_locals_exposed: bool,
}

#[derive(Clone)]
pub struct RequestedCallableBody {
    pub(super) entry: ModuleCallableEntry,
    pub source: SourceKey,
    pub contract: CallableFrameContract,
    pub refusal: BodyRefusal,
    pub qualname: String,
    pub class_name: String,
    pub variables: Vec<String>,
    pub cells: Vec<String>,
    pub free: Vec<String>,
}

impl CallableFrameContract {
    fn new(
        plan: &CallableStatementPlan<'_>,
        publication: &CallablePublication<'_>,
        target: TargetMinor,
        frame_locals_exposed: bool,
    ) -> Lowered<Self> {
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
        let code = &plan.code;
        let homes = code.variables.len()
            + code
                .cellvars
                .iter()
                .filter(|name| !code.variables.contains(name))
                .count()
            + code.freevars.len();
        let frame = if *execution == CodeExecutionKind::Direct {
            FrameEntryKind::Synchronous(FrameShape {
                homes: u32::try_from(homes).map_err(|_| BodyRefusal::DeclarationLayout)?,
                descending: target.has(TargetPythonFeature::FrameClearDescending),
            })
        } else {
            FrameEntryKind::Stateful
        };
        Ok(Self {
            symbol: (*symbol).to_owned(),
            parameters: parameters.map(str::to_owned).collect(),
            frame,
            execution: *execution,
            first_line: plan.first_line,
            frame_locals_exposed,
        })
    }

    pub(super) fn bind(
        &self,
        executable: &CallableExecutable,
        module: &str,
        filename: &str,
    ) -> Lowered<()> {
        let body = &executable.body;
        let entry = body
            .ops
            .first()
            .filter(|op| op.kind == OpKind::TraceEnterSlot)
            .and_then(|op| op.s_value.as_deref().zip(op.value));
        let entry_value = match self.frame {
            FrameEntryKind::Synchronous(shape) => shape.entry_value(),
            FrameEntryKind::Stateful => FRAME_ENTRY_STATEFUL,
        };
        let parameters_match = match self.frame {
            FrameEntryKind::Synchronous(_) => {
                self.parameters == body.params && executable.task_locals.is_none()
            }
            FrameEntryKind::Stateful => body.params == ["self"] && executable.task_locals.is_some(),
        };
        let transferred = body.params.iter().enumerate().all(|(index, parameter)| {
            let expected = if self.frame == FrameEntryKind::Stateful
                || parameter == molt_ir::MOLT_CLOSURE_PARAM_NAME
            {
                ParameterCustody::Borrowed
            } else {
                ParameterCustody::Transferred
            };
            body.parameter_custody
                .get(index)
                .copied()
                .unwrap_or(ParameterCustody::Borrowed)
                == expected
        });
        if body.name != self.symbol
            || body.module.as_deref() != Some(module)
            || body.source_file.as_deref() != Some(filename)
            || body.return_abi != FunctionReturnAbi::Value
            || body.execution_context != ExecutionContextPolicy::Local
            || body.frame_locals_exposed != self.frame_locals_exposed
            || body.is_extern
            || body.codegen_partition
            || !parameters_match
            || !transferred
            || entry != Some((self.symbol.as_str(), entry_value))
            || !self.admits_locations(executable)
        {
            return Err(BodyRefusal::DeclarationLayout);
        }
        Ok(())
    }

    fn admits_locations(&self, executable: &CallableExecutable) -> bool {
        let line = i64::from(self.first_line);
        let mut rows = LocationRows::new(&executable.line_table, line);
        if rows.next()
            != Some(Ok(CodeLocation {
                line,
                end_line: line,
                column: -1,
                end_column: -1,
            }))
        {
            return false;
        }
        let Ok(row_count) = rows.try_fold(0_usize, |count, row| row.map(|_| count + 1)) else {
            return false;
        };
        let admitted =
            |location: i64| usize::try_from(location).is_ok_and(|index| index <= row_count);
        executable.body.ops.iter().all(|op| {
            op.cold().global_slot.is_none()
                && !matches!(
                    op.kind,
                    OpKind::CodeSlotSet
                        | OpKind::NamespaceCodeCompiled
                        | OpKind::FunctionInitCompiled
                        | OpKind::StatefulLocalsRegister
                )
                && (op.kind != OpKind::FrameSetLocation || op.value.is_some_and(admitted))
                && op.cold().frame_location.is_none_or(admitted)
        })
    }
}

impl Emitter<'_> {
    pub(super) fn emit_function_definition(
        &mut self,
        source: &ProgramSource,
        input: &ModuleInitializerInput<'_>,
        id: NodeId,
        frame_locals_exposed: bool,
        declarations: &mut super::class::NamespaceDeclarations,
    ) -> Lowered<[Option<FunctionIR>; 2]> {
        let tree = self.tree;
        let plan = source
            .callable_statement(id)
            .ok_or(BodyRefusal::DeclarationLayout)?;
        let source_declaration = plan.definition;
        let layout = &plan.code;
        let location = plan.position;
        let execution = match source_declaration.kind {
            FunctionKind::Sync => CodeExecutionKind::Direct,
            FunctionKind::Generator => CodeExecutionKind::Generator,
            FunctionKind::Async => CodeExecutionKind::Coroutine,
            FunctionKind::AsyncGenerator => CodeExecutionKind::AsyncGenerator,
        };
        if !plan.parameters.is_empty()
            || !self.declaration_binding_valid(plan.enclosing, plan.binding_storage)
        {
            return Err(BodyRefusal::DeclarationLayout);
        }
        let Node::Arguments {
            posonlyargs,
            args,
            vararg,
            kwonlyargs,
            kw_defaults,
            kwarg,
            defaults,
        } = tree.node(plan.arguments)
        else {
            return Err(BodyRefusal::DeclarationLayout);
        };
        if kwonlyargs.len() != kw_defaults.len() {
            return Err(BodyRefusal::DeclarationLayout);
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
            .chain(vararg)
            .chain(kwonlyargs)
            .chain(kwarg)
        {
            let Node::Arg { arg, annotation } = tree.node(parameter) else {
                return Err(BodyRefusal::DeclarationLayout);
            };
            if let Some(annotation) = annotation {
                let text = tree
                    .annotation_text(*annotation)
                    .ok_or(BodyRefusal::DeclarationLayout)?;
                annotations.push((arg.as_ref(), text));
            }
        }
        if let Some(returns) = plan.returns {
            let text = tree
                .annotation_text(returns)
                .ok_or(BodyRefusal::DeclarationLayout)?;
            annotations.push(("return", text));
        }
        let reserved_symbol = *input
            .code_symbols
            .get(&source_declaration.owner)
            .filter(|symbol| !symbol.is_empty() && **symbol != input.symbol)
            .ok_or(BodyRefusal::DeclarationLayout)?;
        let poll_symbol;
        let symbol = if execution == CodeExecutionKind::Direct {
            reserved_symbol
        } else {
            poll_symbol = format!("{reserved_symbol}_poll");
            &poll_symbol
        };
        let class_cell = match layout.freevars.as_slice() {
            [] => None,
            ["__class__"] => Some(
                self.class_namespace
                    .as_ref()
                    .and_then(|class| class.cell.clone())
                    .ok_or(BodyRefusal::DeclarationLayout)?,
            ),
            _ if execution != CodeExecutionKind::Direct => return Err(BodyRefusal::StatefulCells),
            _ => return Err(BodyRefusal::DeclarationLayout),
        };
        let doc = plan
            .statements
            .first()
            .and_then(|&stmt| tree.statement_docstring(stmt))
            .and_then(|value| match value {
                Constant::Str(text) => Some(text),
                _ => None,
            });
        let positional_count = source_declaration.positional.len();
        let (positional, rest) = layout
            .variables
            .split_at_checked(positional_count)
            .ok_or(BodyRefusal::DeclarationLayout)?;
        let (keyword_only, rest) = rest
            .split_at_checked(kwonlyargs.len())
            .ok_or(BodyRefusal::DeclarationLayout)?;
        let mut variadic = rest.iter().copied();
        let vararg_name = vararg
            .is_some()
            .then(|| variadic.next().ok_or(BodyRefusal::DeclarationLayout))
            .transpose()?;
        let varkw_name = kwarg
            .is_some()
            .then(|| variadic.next().ok_or(BodyRefusal::DeclarationLayout))
            .transpose()?;
        let count = |length| u32::try_from(length).map_err(|_| BodyRefusal::DeclarationLayout);
        let (positional_or_keyword, keyword_parameters) = source_declaration
            .keywords
            .split_at_checked(args.len())
            .ok_or(BodyRefusal::DeclarationLayout)?;
        if !positional_or_keyword
            .iter()
            .map(|(name, _)| name.as_str())
            .eq(positional[posonlyargs.len()..].iter().copied())
            || !keyword_parameters
                .iter()
                .map(|(name, _)| name.as_str())
                .eq(keyword_only.iter().copied())
        {
            return Err(BodyRefusal::DeclarationLayout);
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
            return Err(BodyRefusal::DeclarationLayout);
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
        .map_err(|_| BodyRefusal::DeclarationLayout)?;
        let entry = ModuleCallableEntry::Body(plan.owner);
        let mut publication = CallablePublication {
            entry,
            symbol,
            signature: shape,
            vararg: vararg_name,
            varkw: varkw_name,
            declaration,
            location,
            python_body: false,
            execution,
        };
        let executable = match self.lower_declared_callable(
            source,
            input,
            &plan,
            &publication,
            frame_locals_exposed,
            declarations,
        ) {
            Ok(executable) => Some(executable),
            Err(_) if declarations.request_callable_bodies && plan.has_import_statement => {
                // The ordinary frontend resolves statement imports against the
                // program registry before publishing executable IR. An issued
                // body has to cross executable admission before that step.
                return Err(BodyRefusal::CallableImportIntegration);
            }
            Err(refusal)
                if declarations.request_callable_bodies
                    && self.class_namespace.is_some()
                    && layout.cellvars.is_empty()
                    && !source
                        .lexical_scopes()
                        .nested_scopes(plan.scope)
                        .iter()
                        .any(|scope| {
                            scope.kind != ScopeKind::Comprehension
                                || matches!(tree.node(scope.node), Node::GeneratorExp { .. })
                        }) =>
            {
                let owner = source_declaration.owner;
                let contract = CallableFrameContract::new(
                    &plan,
                    &publication,
                    source.target(),
                    frame_locals_exposed,
                )?;
                declarations.requested.insert(
                    owner,
                    RequestedCallableBody {
                        entry,
                        source: owner,
                        contract,
                        refusal,
                        qualname: plan.qualname.to_string(),
                        class_name: tree
                            .definition_name(source.lexical_scopes().scope(plan.enclosing).node)
                            .ok_or(BodyRefusal::DeclarationLayout)?
                            .to_owned(),
                        variables: layout
                            .variables
                            .iter()
                            .map(|name| (*name).to_owned())
                            .collect(),
                        cells: layout
                            .cellvars
                            .iter()
                            .map(|name| (*name).to_owned())
                            .collect(),
                        free: layout
                            .freevars
                            .iter()
                            .map(|name| (*name).to_owned())
                            .collect(),
                    },
                );
                publication.python_body = true;
                None
            }
            Err(refusal) => return Err(refusal),
        };

        // A pending plan is incapable of publication. The attachment step
        // fills this single reserved operand before a document can exist.
        let (body, line_table, task) = match executable {
            Some(executable) => {
                let task = if let Some(slots) = executable.task_locals {
                    let contract = CallableFrameContract::new(
                        &plan,
                        &publication,
                        source.target(),
                        frame_locals_exposed,
                    )?;
                    let variables = layout
                        .variables
                        .iter()
                        .map(|name| (*name).to_owned())
                        .collect::<Vec<_>>();
                    let free = layout
                        .freevars
                        .iter()
                        .map(|name| (*name).to_owned())
                        .collect::<Vec<_>>();
                    Some(TaskLayout::admit(
                        execution,
                        &contract.parameters,
                        &publication.signature,
                        &variables,
                        &free,
                        slots,
                        &executable.body.ops,
                    )?)
                } else {
                    None
                };
                (Some(executable.body), executable.line_table, task)
            }
            None => (None, Vec::new(), None),
        };

        let mut decorators = Vec::with_capacity(plan.decorators.len());
        for &decorator in plan.decorators {
            decorators.push((self.expression(decorator)?.name, tree.position(decorator)));
        }
        let none = self.value(OpIR::new(OpKind::ConstNone), None).name;
        // Defaults execute in the defining activation, in source order.
        // The signature only records which arguments can consume defaults.
        self.check_default_tuple_identity(defaults)?;
        let defaults = if defaults.is_empty() {
            none.clone()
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

        let mut function = self.publish_source_callable(
            publication,
            line_table,
            [defaults, keyword_defaults],
            class_cell,
            task,
            declarations,
        )?;
        let annotations = self.publish_function_annotations(
            source,
            input,
            plan.owner,
            symbol,
            qualname,
            &function,
            &annotations,
            location,
            frame_locals_exposed,
            declarations,
        )?;
        for (decorator, position) in decorators.into_iter().rev() {
            function = self.emit_value(OpKind::CallFunc, [decorator, function], position);
        }
        self.store_declaration(plan.binding, function, Some(location));

        Ok([body, annotations])
    }

    fn lower_declared_callable(
        &mut self,
        source: &ProgramSource,
        input: &ModuleInitializerInput<'_>,
        plan: &CallableStatementPlan<'_>,
        publication: &CallablePublication<'_>,
        frame_locals_exposed: bool,
        declarations: &mut super::class::NamespaceDeclarations,
    ) -> Lowered<CallableExecutable> {
        if publication.execution != CodeExecutionKind::Direct {
            let frame = CallableFrameContract::new(
                plan,
                publication,
                source.target(),
                frame_locals_exposed,
            )?;
            let context = ModuleCallableContext {
                scopes: source.lexical_scopes(),
                scope: plan.scope,
                module: input.module,
                global_layout: input.global_layout,
                class_free: !plan.code.freevars.is_empty(),
                imports: input.imports,
                reserved_code_symbols: self
                    .reserved_code_symbols
                    .ok_or(BodyRefusal::DeclarationLayout)?,
            };
            let (executable, imports) =
                Emitter::lower_stateful_callable(source, plan, &frame, context, input.filename)?;
            self.used_module_imports.extend(imports);
            return Ok(executable);
        }
        // The executable body fills an existing declaration's code slot. It
        // cannot derive a different Python signature or change lexical homes.
        let CallablePublication {
            symbol, signature, ..
        } = publication;
        if signature.var_positional || signature.var_keyword || !plan.code.cellvars.is_empty() {
            return Err(BodyRefusal::DeclarationLayout);
        }
        let class_free = !plan.code.freevars.is_empty();
        let enclosing_regions = std::mem::take(&mut declarations.regions);
        let body = Emitter::lower(
            source.tree(),
            plan.owner,
            source.target(),
            frame_locals_exposed,
            Some(ModuleCallableContext {
                scopes: source.lexical_scopes(),
                scope: plan.scope,
                module: input.module,
                global_layout: input.global_layout,
                class_free,
                imports: input.imports,
                reserved_code_symbols: self
                    .reserved_code_symbols
                    .ok_or(BodyRefusal::DeclarationLayout)?,
            }),
            |emitter, statement| {
                emitter.emit_namespace_statement(
                    source,
                    input,
                    statement,
                    frame_locals_exposed,
                    declarations,
                )
            },
        );
        let regions = std::mem::replace(&mut declarations.regions, enclosing_regions);
        let mut body = body?;
        if !signature
            .positional
            .iter()
            .chain(&signature.keyword_only)
            .eq(body.parameters.iter())
            || !plan.code.variables.iter().copied().eq(body
                .parameters
                .iter()
                .chain(&body.locals)
                .map(String::as_str))
        {
            return Err(BodyRefusal::DeclarationLayout);
        }
        self.used_global_slots.append(&mut body.used_global_slots);
        self.used_module_imports
            .append(&mut body.used_module_imports);
        body.ops[0].op.s_value = Some((*symbol).to_owned());
        let (ops, line_table) =
            super::class::publish_locations(body.ops, regions, None, i64::from(plan.first_line));
        let mut params = body.parameters;
        let mut parameter_custody = vec![ParameterCustody::Transferred; params.len()];
        if class_free {
            params.insert(0, molt_ir::MOLT_CLOSURE_PARAM_NAME.to_owned());
            parameter_custody.insert(0, ParameterCustody::Borrowed);
        }
        let function_body = FunctionIR {
            name: (*symbol).to_owned(),
            module: Some(input.module.to_owned()),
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

    fn publish_source_callable(
        &mut self,
        publication: CallablePublication<'_>,
        locations: Vec<u8>,
        defaults: [String; 2],
        class_cell: Option<String>,
        task: Option<TaskLayout>,
        declarations: &mut super::class::NamespaceDeclarations,
    ) -> Lowered<String> {
        let CallablePublication {
            entry,
            symbol,
            signature,
            vararg,
            varkw,
            declaration,
            location,
            python_body,
            execution,
        } = publication;
        let position = Some(location);
        let [defaults, keyword_defaults] = defaults;
        let mut make = if let Some(cell) = class_cell {
            let closure = self.emit_value(OpKind::TupleNew, [cell], position);
            let mut make = OpIR::new(OpKind::FuncNewClosure);
            make.args = Some(vec![closure]);
            make
        } else {
            let mut make = OpIR::new(OpKind::FuncNew);
            make.direct_shape = signature.direct_shape();
            make
        };
        make.s_value = Some(symbol.to_owned());
        make.value = Some(
            i64::try_from(signature.parameter_count())
                .map_err(|_| BodyRefusal::DeclarationLayout)?,
        );
        if execution == CodeExecutionKind::Direct {
            make.cold_mut().python_signature = Some(signature.clone());
        }
        if let Some(task) = task.as_ref() {
            task.stamp_constructor(&mut make);
        }
        if declarations
            .published
            .0
            .insert(
                entry,
                ModuleCallableDeclaration {
                    symbol: symbol.to_owned(),
                    signature,
                    vararg: vararg.map(str::to_owned),
                    varkw: varkw.map(str::to_owned),
                    class_cell: make.kind == OpKind::FuncNewClosure,
                    python_body,
                    execution_kind: execution,
                },
            )
            .is_some()
        {
            return Err(BodyRefusal::DeclarationLayout);
        }
        let function = self.value(make, position).name;
        self.check(self.exception_label);
        let globals = self.runtime_call(RuntimeFn::GlobalsBuiltin, [], position);
        let name = self.string("__name__");
        let none = self.value(OpIR::new(OpKind::ConstNone), None).name;
        let runtime_name =
            self.emit_value(OpKind::DictGet, [globals.clone(), name, none], position);
        let declaration = self.bytes(declaration);
        let locations = self.bytes(locations);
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
        Ok(function)
    }

    #[allow(
        clippy::too_many_arguments,
        reason = "ordered annotation ownership and frame custody"
    )]
    fn publish_function_annotations(
        &mut self,
        source: &ProgramSource,
        input: &ModuleInitializerInput<'_>,
        syntax_owner: NodeId,
        symbol: &str,
        qualname: &str,
        function: &str,
        items: &[(&str, &str)],
        location: Position,
        frame_locals_exposed: bool,
        declarations: &mut super::class::NamespaceDeclarations,
    ) -> Lowered<Option<FunctionIR>> {
        if items.is_empty() {
            return Ok(None);
        }
        let pos = Some(location);
        let mut set = OpIR::new(OpKind::SetAttrGenericObj);
        if source.target().minor() < 14 {
            let metadata = self.annotation_mapping(items, pos);
            set.s_value = Some("__annotations__".into());
            set.args = Some(vec![function.to_owned(), metadata.name]);
            self.effect(set, pos);
            return Ok(None);
        }
        let symbol = format!("{symbol}__annotate__");
        if self
            .reserved_code_symbols
            .is_some_and(|symbols| symbols.contains(symbol.as_str()))
        {
            return Err(BodyRefusal::DeclarationLayout);
        }
        let qualified_annotation = format!("{qualname}.__annotate__");
        let declaration = CompiledDeclaration {
            first_line: location.line,
            posonly: 0,
            positional: 1,
            keyword_only: 0,
            execution: CodeExecutionKind::Direct,
            vararg: false,
            varkw: false,
            future_annotations: true,
            module_scope: false,
            method: false,
            has_docstring: false,
            name: "__annotate__",
            qualname: &qualified_annotation,
            filename: input.filename,
            doc: None,
            varnames: &["format"],
            code_names: &[],
            freevars: &[],
            cellvars: &[],
        }
        .encode()
        .map_err(|_| BodyRefusal::DeclarationLayout)?;
        let mut evaluator = Emitter::new(
            source.tree(),
            [("format".to_owned(), 0)].into_iter().collect(),
        );
        let mut enter = OpIR::new(OpKind::TraceEnterSlot);
        enter.s_value = Some(symbol.clone());
        enter.value = Some(
            FrameShape {
                homes: 1,
                descending: true,
            }
            .entry_value(),
        );
        evaluator.push(enter, None);
        evaluator.check(2);
        let mut parameter = OpIR::new(OpKind::FrameHomeStore);
        parameter.value = Some(0);
        parameter.args = Some(vec!["format".into()]);
        evaluator.value(parameter, None);
        let mut load = OpIR::new(OpKind::FrameHomeLoad);
        load.value = Some(0);
        let format = evaluator.value(load, pos).name;
        let limit = evaluator.int(2);
        let ordering = evaluator.emit_value(OpKind::Gt, [format, limit], pos);
        let no = evaluator.literal(&Constant::False, None)?.name;
        let supported = evaluator.emit_value(OpKind::Is, [ordering, no], pos);
        let unsupported = evaluator.emit_value(OpKind::Not, [supported], pos);
        let mut branch = OpIR::new(OpKind::If);
        branch.args = Some(vec![unsupported]);
        branch.type_hint = Some("bool".into());
        evaluator.push(branch, pos);
        let mut error = OpIR::new(OpKind::ExceptionNewBuiltinEmpty);
        let kind = BuiltinExc::NotImplementedError;
        error.value = Some(i64::from(kind as u16));
        error.args = Some(Vec::new());
        let error = evaluator.value(error, pos).name;
        evaluator.runtime_call(RuntimeFn::ExceptionTracePrepend, [error.clone()], pos);
        let mut raise = OpIR::new(OpKind::Raise);
        raise.args = Some(vec![error]);
        evaluator.push(raise, pos);
        // RAISE already carries an exception with its recorded source frame.
        // Carry that pending exception through the function's cleanup edge.
        let mut check = OpIR::new(OpKind::CheckException);
        check.value = Some(evaluator.exception_label);
        check.exception_edge = Some(ExceptionEdgeKind::Unwind);
        evaluator.push(check, pos);
        let mut leave = OpIR::new(OpKind::Jump);
        leave.value = Some(evaluator.exception_label);
        evaluator.push(leave, pos);
        evaluator.push(OpIR::new(OpKind::EndIf), pos);
        let result = evaluator.annotation_mapping(items, pos);
        evaluator.exit(result, pos);
        evaluator.append_callable_unwind();
        let mut locations = FrameLocations::from_body(&evaluator.ops);
        let table = locations.code_table(i64::from(location.line));
        let ops = located_operations(evaluator.ops, &mut locations);
        let none = self.value(OpIR::new(OpKind::ConstNone), None).name;
        let signature = PythonSignature {
            positional: vec!["format".into()],
            positional_only: 0,
            keyword_only: Vec::new(),
            positional_defaults: 0,
            keyword_only_defaults: Vec::new(),
            var_positional: false,
            var_keyword: false,
        };
        let annotate = self.publish_source_callable(
            CallablePublication {
                entry: ModuleCallableEntry::Annotation(syntax_owner),
                symbol: &symbol,
                signature,
                vararg: None,
                varkw: None,
                declaration,
                location,
                python_body: false,
                execution: CodeExecutionKind::Direct,
            },
            table,
            [none.clone(), none],
            None,
            None,
            declarations,
        )?;
        set.s_value = Some("__annotate__".into());
        set.args = Some(vec![function.to_owned(), annotate]);
        self.effect(set, pos);
        Ok(Some(FunctionIR {
            name: symbol,
            module: Some(input.module.to_owned()),
            source_file: Some(input.filename.to_owned()),
            return_abi: FunctionReturnAbi::Value,
            execution_context: ExecutionContextPolicy::Local,
            frame_locals_exposed,
            parameter_custody: vec![ParameterCustody::Transferred],
            param_types: Some(vec!["i64".into()]),
            params: vec!["format".into()],
            ops,
            ..FunctionIR::default()
        }))
    }

    fn annotation_mapping(&mut self, items: &[(&str, &str)], pos: Option<Position>) -> Operand {
        let args = items
            .iter()
            .flat_map(|&(key, value)| [self.string(key), self.string(value)])
            .collect();
        let mut dict = OpIR::new(OpKind::DictNew);
        dict.args = Some(args);
        self.value(dict, pos)
    }
}
