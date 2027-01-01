//! The body of a text that `eval` or `exec` runs, and the table that finds it.
//!
//! A body is a module activation over globals that its caller passes. It owns
//! no module, no global slot and no source constant, so one body serves every
//! mapping. The runtime makes a function of its code and those globals.

use super::super::{BodyRefusal, CodeSite, Emitter, NO_FRAME_FAILURE};
use super::{
    CompiledDeclaration, ImportHook, ModuleEntry, ModuleImportPolicy, ModuleInitializerInput,
    ModuleInitializerRefusal, NamespaceEmission, class,
};
use molt_discovery::closed_world::evaluated_text::TextMode;
use molt_discovery::closed_world::program::ProgramSource;
use molt_discovery::{Constant, Node, PythonString, SourceKey, Tree};
use molt_ir::call_binding::PythonSignature;
use molt_ir::compiled_declaration::CodeExecutionKind;
use molt_ir::runtime_fn_generated::RuntimeFn;
use molt_ir::{ExecutionContextPolicy, FunctionIR, FunctionReturnAbi, OpIR, OpKind};
use std::collections::{BTreeMap, BTreeSet};

/// The file name CPython gives the code of a text.
const TEXT_FILE: &str = "<string>";

pub struct TextInput<'a> {
    pub symbol: &'a str,
    /// The symbols of the functions and classes that the text defines.
    pub code_symbols: &'a BTreeMap<CodeSite, &'a str>,
    pub frame_locals_may_be_written: bool,
}

/// One compiled text: its own body first, then the bodies it declares.
pub struct TextBody {
    pub functions: Vec<FunctionIR>,
    /// The sites of these bodies that lost a fact.
    pub declines: Vec<crate::source_bodies::DeclinedClassFact>,
    declaration: Vec<u8>,
    locations: Vec<u8>,
}

impl TextBody {
    fn symbol(&self) -> &str {
        &self.functions[0].name
    }
}

/// One text at one call, and the position of its body in the table's list.
pub struct TextRow<'a> {
    pub file: &'a str,
    pub site: SourceKey,
    pub mode: TextMode,
    pub text: &'a PythonString,
    pub body: usize,
}

pub fn lower_text(
    source: &ProgramSource,
    mode: TextMode,
    text: TextInput<'_>,
) -> Result<TextBody, ModuleInitializerRefusal> {
    let tree = source.tree();
    let unopened = |reason| ModuleInitializerRefusal::unopened(source, reason);
    let refused = |id, reason| ModuleInitializerRefusal {
        source: tree.source_key(id),
        line: tree.line(id),
        reason,
        remaining: Vec::new(),
    };
    let mut reserved = BTreeSet::from([text.symbol]);
    if text
        .code_symbols
        .values()
        .any(|&symbol| symbol.is_empty() || !reserved.insert(symbol))
    {
        return Err(unopened(BodyRefusal::SymbolReservation));
    }
    let Node::Module { body } = tree.node(Tree::ROOT) else {
        return Err(unopened(BodyRefusal::syntax(tree, Tree::ROOT)));
    };
    let mut layout = source
        .code_name_layout(Tree::ROOT)
        .ok_or_else(|| unopened(BodyRefusal::MissingCodeLayout))?;
    let declaration = CompiledDeclaration {
        first_line: 1,
        posonly: 0,
        positional: 0,
        keyword_only: 0,
        execution: CodeExecutionKind::Direct,
        vararg: false,
        varkw: false,
        future_annotations: source.future_annotations(),
        module_scope: true,
        type_parameters: false,
        nested: false,
        method: false,
        has_docstring: false,
        name: "<module>",
        qualname: "<module>",
        filename: TEXT_FILE,
        doc: None,
        varnames: &layout.variables,
        code_names: &layout.names,
        freevars: &layout.freevars,
        cellvars: &layout.cellvars,
    }
    .encode()
    .map_err(|_| unopened(BodyRefusal::CodeEncoding))?;

    // No registry row is fixed for a caller's globals. The import machinery
    // reads them, so every import of a text goes through the live hook.
    let no_rows = BTreeMap::new();
    let input = ModuleInitializerInput {
        target_sys_platform: None,
        module: "",
        symbol: text.symbol,
        filename: TEXT_FILE,
        entry: ModuleEntry::Text,
        code_symbols: text.code_symbols,
        imports: ModuleImportPolicy {
            fixed_rows: &no_rows,
            hook: ImportHook::ObserveFrame,
        },
        global_layout: &[],
        frame_locals_may_be_written: text.frame_locals_may_be_written,
        own_namespace_deletes: &[],
        pinned_classes: &[],
    };
    let mut declarations = class::NamespaceDeclarations::default();
    let mut emit = Emitter::new(
        source,
        input.owner(),
        input.global_layout,
        Default::default(),
        input.imports,
    );
    emit.reserved_code_symbols = Some(&reserved);
    // The code slot of a body names no globals. The runtime links the frame
    // with the function that carries them.
    let mut enter = OpIR::new(OpKind::TraceEnterSlot);
    enter.s_value = Some(input.symbol.to_owned());
    emit.push(enter, None);
    emit.check(NO_FRAME_FAILURE);
    if source
        .lexical_scopes()
        .scope_of(Tree::ROOT)
        .is_some_and(|scope| {
            source
                .lexical_scopes()
                .scope(scope)
                .declarations
                .has_handlers
        })
    {
        emit.enter_exception_stack();
    }
    let namespace = emit.value(OpIR::new(OpKind::ConstNone), None).name;
    emit.module = Some(namespace.clone());
    emit.namespace = Some(NamespaceEmission {
        source,
        input: &input,
        frame_locals_exposed: source.target().minor() >= 13 && input.frame_locals_may_be_written,
        declarations: &mut declarations,
    });
    let result = match (mode, body.as_ref()) {
        (TextMode::Eval, &[statement]) if let Node::Expr { value } = tree.node(statement) => {
            let value = *value;
            let result = emit
                .expression(value)
                .map_err(|reason| refused(statement, reason))?;
            emit.exit(result, tree.position(value))
        }
        (TextMode::Eval, _) => return Err(unopened(BodyRefusal::syntax(tree, Tree::ROOT))),
        (TextMode::Exec, statements) => {
            let globals = emit.runtime_call(RuntimeFn::GlobalsBuiltin, [], None);
            emit.open_annotations(&namespace, globals, &mut layout);
            let mut statements = statements;
            if let Some((&first, rest)) = statements.split_first()
                && let Some(doc) = tree.statement_docstring(first)
            {
                let doc = emit.literal(doc, tree.position(first)).name;
                let name = molt_codegen_abi::NameId::DunderDoc.as_str();
                emit.store_module_attribute(&namespace, name, doc, tree.position(first));
                statements = rest;
            }
            let mut live = true;
            for &statement in statements {
                let exit = emit
                    .statement(statement)
                    .map_err(|reason| refused(statement, reason))?;
                live = exit != super::super::StatementExit::Return;
            }
            if live {
                let none = emit.literal(&Constant::None, None);
                emit.exit(none, body.last().and_then(|&id| tree.position(id)))
            } else {
                Ok(())
            }
        }
    };
    result.map_err(|reason| refused(Tree::ROOT, reason))?;
    if let Some(failures) = emit.take_refusals() {
        let mut failures = failures.into_iter();
        let first = failures.next().expect("nonempty refusal set");
        return Err(ModuleInitializerRefusal {
            remaining: failures.collect(),
            ..refused(first.node, first.cause)
        });
    }
    emit.append_callable_unwind();
    let ops = emit.ops;
    let class::NamespaceDeclarations {
        functions: declared,
        regions,
        declines,
        ..
    } = declarations;
    let (ops, locations) =
        class::publish_locations(ops, regions, |_, locations| locations.code_table(1));
    let mut functions = Vec::with_capacity(1 + declared.len());
    functions.push(FunctionIR {
        name: input.symbol.to_owned(),
        source_file: Some(TEXT_FILE.to_owned()),
        return_abi: FunctionReturnAbi::Value,
        execution_context: ExecutionContextPolicy::Local,
        ops,
        ..FunctionIR::default()
    });
    functions.extend(declared);
    Ok(TextBody {
        functions,
        declines,
        declaration,
        locations,
    })
}

/// Create the code of every body once and install the table that maps a call
/// and its whole text to that code. `source` is any source of the program:
/// the operations read no syntax.
pub fn emit_text_table(
    source: &ProgramSource,
    bodies: &[TextBody],
    rows: &[TextRow<'_>],
    next: &mut usize,
    into: &mut Vec<OpIR>,
) {
    if rows.is_empty() {
        return;
    }
    let no_rows = BTreeMap::new();
    let mut emit = Emitter::new(
        source,
        None,
        &[],
        Default::default(),
        ModuleImportPolicy {
            fixed_rows: &no_rows,
            hook: ImportHook::ObserveFrame,
        },
    );
    emit.next_temp = *next;
    let none = emit.value(OpIR::new(OpKind::ConstNone), None).name;
    // No activation reads the globals of a slot whose frame has a function.
    let globals = emit.emit_value(OpKind::DictNew, [], None);
    let codes: Vec<String> = bodies
        .iter()
        .map(|body| {
            let signature = PythonSignature {
                positional: Vec::new(),
                positional_only: 0,
                keyword_only: Vec::new(),
                positional_defaults: 0,
                keyword_only_defaults: Vec::new(),
                var_positional: false,
                var_keyword: false,
            };
            let mut make = OpIR::new(OpKind::FuncNew);
            make.direct_shape = signature.direct_shape();
            make.s_value = Some(body.symbol().to_owned());
            make.value = Some(0);
            make.cold_mut().python_signature = Some(signature);
            let function = emit.value(make, None).name;
            let declaration = emit.bytes(body.declaration.clone());
            let locations = emit.bytes(body.locations.clone());
            let mut initialize = OpIR::new(OpKind::FunctionInitCompiled);
            initialize.s_value = Some(body.symbol().to_owned());
            initialize.args = Some(vec![
                function,
                none.clone(),
                none.clone(),
                none.clone(),
                declaration,
                locations,
            ]);
            let code = emit.value(initialize, None).name;
            let mut bind = OpIR::new(OpKind::CodeSlotSet);
            bind.s_value = Some(body.symbol().to_owned());
            bind.args = Some(vec![code.clone(), globals.clone()]);
            emit.effect(bind, None);
            code
        })
        .collect();
    let mut entries = Vec::with_capacity(2 * rows.len());
    for row in rows {
        let SourceKey {
            line,
            col,
            end_line,
            end_col,
            ..
        } = row.site;
        let file = emit.string(row.file);
        let place = [line, end_line, col, end_col].map(|word| emit.int(i64::from(word)));
        let mode = emit.string(row.mode.name());
        let text = emit.literal(&Constant::Str(row.text.clone()), None).name;
        let key = std::iter::once(file)
            .chain(place)
            .chain([mode, text])
            .collect::<Vec<_>>();
        entries.push(emit.emit_value(OpKind::TupleNew, key, None));
        entries.push(codes[row.body].clone());
    }
    let table = emit.emit_value(OpKind::DictNew, entries, None);
    emit.runtime_call(RuntimeFn::TextTableInstall, [table], None);
    *next = emit.next_temp;
    into.extend(
        emit.ops
            .into_iter()
            .map(|row| row.op)
            .filter(|op| !op.kind.is_exception_check()),
    );
}
