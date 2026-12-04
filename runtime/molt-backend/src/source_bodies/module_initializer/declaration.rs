//! Emit one synchronous declaration and its code body from the same source.

use super::{
    BodyRefusal, Emitter, FrameLocations, Lowered, ModuleInitializerInput, Operand,
    located_operations,
};
use crate::source_bodies::ModuleCallableContext;
use molt_codegen_abi::exception_layout::BuiltinExc;
use molt_discovery::closed_world::program::ProgramSource;
use molt_discovery::closed_world::scan::FunctionKind;
use molt_discovery::{Constant, Node, NodeId, Position};
use molt_ir::call_binding::PythonSignature;
use molt_ir::compiled_declaration::{CodeExecutionKind, CompiledDeclaration};
use molt_ir::frame_entry::FrameShape;
use molt_ir::runtime_fn_generated::RuntimeFn;
use molt_ir::tir::op_kinds_generated::ExceptionEdgeKind;
use molt_ir::{
    ExecutionContextPolicy, FunctionIR, FunctionReturnAbi, OpIR, OpKind, ParameterCustody,
};

struct CallablePublication {
    signature: PythonSignature,
    declaration: Vec<u8>,
    locations: Vec<u8>,
}

impl Emitter<'_> {
    pub(super) fn emit_function_definition(
        &mut self,
        source: &ProgramSource,
        input: &ModuleInitializerInput<'_>,
        id: NodeId,
        frame_locals_exposed: bool,
    ) -> Lowered<[Option<FunctionIR>; 2]> {
        let tree = self.tree;
        let Node::FunctionDef {
            name,
            args,
            body: statements,
            is_async: false,
            decorator_list,
            returns,
            type_params,
        } = tree.node(id)
        else {
            return Err(BodyRefusal::DeclarationLayout);
        };
        let source_declaration = source
            .callable_declaration(id)
            .filter(|declaration| declaration.kind == FunctionKind::Sync)
            .ok_or(BodyRefusal::DeclarationLayout)?;
        if !type_params.is_empty() {
            return Err(BodyRefusal::DeclarationLayout);
        }
        let Node::Arguments {
            posonlyargs,
            args,
            vararg: None,
            kwonlyargs,
            kw_defaults,
            kwarg: None,
            defaults,
        } = tree.node(*args)
        else {
            return Err(BodyRefusal::DeclarationLayout);
        };
        if kwonlyargs.len() != kw_defaults.len() {
            return Err(BodyRefusal::DeclarationLayout);
        }
        let mut annotations = Vec::new();
        for &parameter in posonlyargs.iter().chain(args).chain(kwonlyargs) {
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
        if let Some(returns) = returns {
            let text = tree
                .annotation_text(*returns)
                .ok_or(BodyRefusal::DeclarationLayout)?;
            annotations.push(("return", text));
        }
        let symbol = *input
            .code_symbols
            .get(&tree.source_key(id))
            .filter(|symbol| !symbol.is_empty() && **symbol != input.symbol)
            .ok_or(BodyRefusal::DeclarationLayout)?;
        let location = tree.position(id).ok_or(BodyRefusal::DeclarationLayout)?;
        let layout = source
            .code_name_layout(id)
            .ok_or(BodyRefusal::DeclarationLayout)?;
        let class_cell = match layout.freevars.as_slice() {
            [] => None,
            ["__class__"] => Some(
                self.class_namespace
                    .as_ref()
                    .and_then(|class| class.cell.clone())
                    .ok_or(BodyRefusal::DeclarationLayout)?,
            ),
            _ => return Err(BodyRefusal::DeclarationLayout),
        };
        let scopes = &source.table().scopes;
        let scope = scopes.scope_of(id).ok_or(BodyRefusal::DeclarationLayout)?;
        let mut body = Emitter::lower(
            tree,
            id,
            source.target(),
            frame_locals_exposed,
            Some(ModuleCallableContext {
                scopes,
                scope,
                module: input.module,
                global_layout: input.global_layout,
                class_free: class_cell.is_some(),
            }),
        )?;
        self.used_global_slots.append(&mut body.used_global_slots);
        if let Some(class) = &mut self.class_namespace {
            class.static_attributes.append(&mut body.static_attributes);
        }
        if !layout.variables.iter().copied().eq(body
            .parameters
            .iter()
            .chain(&body.locals)
            .map(String::as_str))
        {
            return Err(BodyRefusal::DeclarationLayout);
        }
        let doc = statements
            .first()
            .and_then(|&stmt| tree.statement_docstring(stmt))
            .and_then(|value| match value {
                Constant::Str(text) => Some(text.as_ref()),
                _ => None,
            });
        let positional_count = source_declaration.positional.len();
        let (positional, keyword_only) = body
            .parameters
            .split_at_checked(positional_count)
            .ok_or(BodyRefusal::DeclarationLayout)?;
        let count = |length| u32::try_from(length).map_err(|_| BodyRefusal::DeclarationLayout);
        let (positional_or_keyword, keyword_parameters) = source_declaration
            .keywords
            .split_at_checked(args.len())
            .ok_or(BodyRefusal::DeclarationLayout)?;
        if !positional_or_keyword
            .iter()
            .map(|(name, _)| name)
            .eq(&positional[posonlyargs.len()..])
            || !keyword_parameters
                .iter()
                .map(|(name, _)| name)
                .eq(keyword_only)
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
            positional: positional.to_vec(),
            positional_only: count(posonlyargs.len())?,
            keyword_only: keyword_only.to_vec(),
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
            var_positional: false,
            var_keyword: false,
        };
        if !shape.is_well_formed() {
            return Err(BodyRefusal::DeclarationLayout);
        }
        let first_line = decorator_list
            .first()
            .and_then(|&decorator| tree.position(decorator))
            .map_or(location.line, |position| position.line);
        let code_name = tree
            .definition_name(id)
            .ok_or(BodyRefusal::DeclarationLayout)?;
        let qualname = self
            .class_namespace
            .as_ref()
            .map(|class| format!("{}.{code_name}", class.name));
        let qualname = qualname.as_deref().unwrap_or(code_name);
        let declaration = CompiledDeclaration {
            first_line,
            posonly: shape.positional_only,
            positional: count(positional.len())?,
            keyword_only: count(keyword_only.len())?,
            execution: CodeExecutionKind::Direct,
            vararg: false,
            varkw: false,
            future_annotations: source.future_annotations(),
            module_scope: false,
            method: source.target().minor() >= 14 && self.class_namespace.is_some(),
            has_docstring: source.target().minor() >= 14 && doc.is_some(),
            name: code_name,
            qualname,
            filename: input.filename,
            doc,
            varnames: &layout.variables,
            code_names: &layout.names,
            freevars: &layout.freevars,
            cellvars: &[],
        }
        .encode()
        .map_err(|_| BodyRefusal::DeclarationLayout)?;
        let mut locations = FrameLocations::from_body(&body.ops);
        let table = locations.code_table(i64::from(first_line));
        body.ops[0].op.s_value = Some(symbol.to_owned());
        let ops = located_operations(body.ops, &mut locations);

        let mut decorators = Vec::with_capacity(decorator_list.len());
        for &decorator in decorator_list {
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
            symbol,
            CallablePublication {
                signature: shape,
                declaration,
                locations: table,
            },
            [defaults, keyword_defaults],
            class_cell,
            location,
        )?;
        let annotations = self.publish_function_annotations(
            source,
            input,
            symbol,
            qualname,
            &function,
            &annotations,
            location,
            frame_locals_exposed,
        )?;
        for (decorator, position) in decorators.into_iter().rev() {
            function = self.emit_value(OpKind::CallFunc, [decorator, function], position);
        }
        let module = self.module.clone().expect("module definition");
        self.store_source_name(&module, name, function, Some(location));

        let mut params = body.parameters;
        let mut parameter_custody = vec![ParameterCustody::Transferred; params.len()];
        if !layout.freevars.is_empty() {
            params.insert(0, molt_ir::MOLT_CLOSURE_PARAM_NAME.to_owned());
            parameter_custody.insert(0, ParameterCustody::Borrowed);
        }
        let function_body = FunctionIR {
            name: symbol.to_owned(),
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
        Ok([Some(function_body), annotations])
    }

    fn publish_source_callable(
        &mut self,
        symbol: &str,
        publication: CallablePublication,
        defaults: [String; 2],
        class_cell: Option<String>,
        location: Position,
    ) -> Lowered<String> {
        let position = Some(location);
        let CallablePublication {
            signature,
            declaration,
            locations,
        } = publication;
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
        make.cold_mut().python_signature = Some(signature);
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
        symbol: &str,
        qualname: &str,
        function: &str,
        items: &[(&str, &str)],
        location: Position,
        frame_locals_exposed: bool,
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
        if self.reserved_code_symbols.contains(symbol.as_str()) {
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
        error.s_value = Some(kind.name().to_owned());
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
            &symbol,
            CallablePublication {
                signature,
                declaration,
                locations: table,
            },
            [none.clone(), none],
            None,
            location,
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
