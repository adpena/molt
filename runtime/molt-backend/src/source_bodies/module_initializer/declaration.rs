//! Emit one synchronous declaration and its code body from the same source.

use super::{
    BodyRefusal, Emitter, FrameLocations, Lowered, ModuleInitializerInput, located_operations,
};
use molt_discovery::closed_world::program::ProgramSource;
use molt_discovery::{Constant, Node, NodeId};
use molt_ir::call_binding::PythonSignature;
use molt_ir::compiled_declaration::{CodeExecutionKind, CompiledDeclaration};
use molt_ir::runtime_fn_generated::RuntimeFn;
use molt_ir::{
    ExecutionContextPolicy, FunctionIR, FunctionReturnAbi, OpIR, OpKind, ParameterCustody,
};

impl Emitter<'_> {
    pub(super) fn emit_function_definition(
        &mut self,
        source: &ProgramSource,
        input: &ModuleInitializerInput<'_>,
        id: NodeId,
        frame_locals_exposed: bool,
    ) -> Lowered<FunctionIR> {
        let tree = self.tree;
        let Node::FunctionDef {
            name,
            args,
            body: statements,
            is_async: false,
            decorator_list,
            returns: None,
            type_params,
        } = tree.node(id)
        else {
            return Err(BodyRefusal::DeclarationLayout);
        };
        if !decorator_list.is_empty() || !type_params.is_empty() {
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
        if !kwonlyargs.is_empty()
            || !kw_defaults.is_empty()
            || !defaults.is_empty()
            || posonlyargs.iter().chain(args).any(|&arg| {
                !matches!(
                    tree.node(arg),
                    Node::Arg {
                        annotation: None,
                        ..
                    }
                )
            })
        {
            return Err(BodyRefusal::DeclarationLayout);
        }
        let symbol = *input
            .function_symbols
            .get(&tree.source_key(id))
            .filter(|symbol| !symbol.is_empty() && **symbol != input.symbol)
            .ok_or(BodyRefusal::DeclarationLayout)?;
        let location = tree.position(id).ok_or(BodyRefusal::DeclarationLayout)?;
        let mut body = Emitter::lower(tree, id, source.target(), frame_locals_exposed)?;
        let layout = source
            .code_name_layout(id)
            .ok_or(BodyRefusal::DeclarationLayout)?;
        if !body.locals.is_empty()
            || !layout
                .variables
                .iter()
                .copied()
                .eq(body.parameters.iter().map(String::as_str))
        {
            return Err(BodyRefusal::DeclarationLayout);
        }
        let doc = statements.first().and_then(|&stmt| match tree.node(stmt) {
            Node::Expr { value } => match tree.node(*value) {
                Node::Constant {
                    value: Constant::Str(text),
                } => Some(text.as_ref()),
                _ => None,
            },
            _ => None,
        });
        let positional =
            u32::try_from(body.parameters.len()).map_err(|_| BodyRefusal::DeclarationLayout)?;
        let posonly =
            u32::try_from(posonlyargs.len()).map_err(|_| BodyRefusal::DeclarationLayout)?;
        let declaration = CompiledDeclaration {
            first_line: location.line,
            posonly,
            positional,
            keyword_only: 0,
            execution: CodeExecutionKind::Direct,
            vararg: false,
            varkw: false,
            name,
            qualname: name,
            filename: input.filename,
            doc,
            varnames: &layout.variables,
            code_names: &layout.names,
            freevars: &[],
            cellvars: &[],
        }
        .encode()
        .map_err(|_| BodyRefusal::DeclarationLayout)?;
        let mut locations = FrameLocations::from_body(&body.ops);
        let table = locations.code_table(i64::from(location.line));
        body.ops[0].op.s_value = Some(symbol.to_owned());
        let ops = located_operations(body.ops, &mut locations);

        let shape = PythonSignature {
            positional: body.parameters.clone(),
            positional_only: posonly,
            keyword_only: Vec::new(),
            positional_defaults: 0,
            keyword_only_defaults: Vec::new(),
            var_positional: false,
            var_keyword: false,
        };
        let mut make = OpIR::new(OpKind::FuncNew);
        make.s_value = Some(symbol.to_owned());
        make.value = Some(i64::from(positional));
        make.direct_shape = true;
        make.cold_mut().python_signature = Some(shape);
        let function = self.value(make, Some(location)).name;
        self.check(self.exception_label);
        let defaults = self.value(OpIR::new(OpKind::ConstNone), None).name;
        let globals = self.runtime_call(RuntimeFn::GlobalsBuiltin, [], Some(location));
        let name_key = self.string("__name__");
        let runtime_name = self.emit_value(
            OpKind::DictGet,
            [globals.clone(), name_key, defaults.clone()],
            Some(location),
        );
        let declaration = self.bytes(declaration);
        let table = self.bytes(table);
        let mut publish = OpIR::new(OpKind::FunctionInitCompiled);
        publish.s_value = Some(symbol.to_owned());
        publish.args = Some(vec![
            function.clone(),
            runtime_name,
            defaults.clone(),
            defaults,
            declaration,
            table,
        ]);
        let code = self.value(publish, Some(location)).name;
        let mut bind = OpIR::new(OpKind::CodeSlotSet);
        bind.s_value = Some(symbol.to_owned());
        bind.args = Some(vec![code, globals]);
        self.effect(bind, Some(location));
        self.check(self.exception_label);
        let module = self.module.clone().expect("module definition");
        self.store_module_attribute(&module, name, function, Some(location));

        Ok(FunctionIR {
            name: symbol.to_owned(),
            module: Some(input.module.to_owned()),
            source_file: Some(input.filename.to_owned()),
            return_abi: FunctionReturnAbi::Value,
            execution_context: ExecutionContextPolicy::Local,
            frame_locals_exposed,
            parameter_custody: vec![ParameterCustody::Transferred; body.parameters.len()],
            params: body.parameters,
            ops,
            ..FunctionIR::default()
        })
    }
}
