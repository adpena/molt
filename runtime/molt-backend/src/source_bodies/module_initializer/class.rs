//! Ordered class statements using the live namespace and existing frame protocol.

use super::{
    BodyRefusal, Emitter, FrameLocations, Lowered, ModuleInitializerInput, NO_FRAME_FAILURE,
    Operand, SourceOp,
};
use crate::source_bodies::ClassNamespace;
use molt_discovery::closed_world::program::ProgramSource;
use molt_discovery::{Node, NodeId, Position};
use molt_ir::compiled_declaration::{CodeExecutionKind, CompiledDeclaration};
use molt_ir::runtime_fn_generated::RuntimeFn;
use molt_ir::tir::op_kinds_generated::ExceptionEdgeKind;
use molt_ir::{FunctionIR, OpIR, OpKind};
use std::collections::BTreeSet;
use std::ops::Range;

pub(super) struct ClassBody {
    pub(super) methods: Vec<FunctionIR>,
    pub(super) locations: ClassRegion,
}

pub(super) struct ClassRegion {
    body: Range<usize>,
    table_op: usize,
    first_line: i64,
}

impl<'t> Emitter<'t> {
    pub(super) fn emit_class_definition(
        &mut self,
        source: &ProgramSource,
        input: &ModuleInitializerInput<'_>,
        id: NodeId,
        frame_locals_exposed: bool,
    ) -> Lowered<ClassBody> {
        let tree = self.tree;
        let Node::ClassDef {
            name,
            bases,
            keywords,
            body,
            decorator_list,
            type_params,
        } = tree.node(id)
        else {
            return Err(BodyRefusal::DeclarationLayout);
        };
        let layout = source
            .code_name_layout(id)
            .ok_or(BodyRefusal::DeclarationLayout)?;
        if !type_params.is_empty()
            || !layout.variables.is_empty()
            || layout.class_cells.conditional_annotations
        {
            return Err(BodyRefusal::DeclarationLayout);
        }
        let symbol = input
            .code_symbols
            .get(&tree.source_key(id))
            .filter(|symbol| !symbol.is_empty() && **symbol != input.symbol)
            .ok_or(BodyRefusal::DeclarationLayout)?;
        let position = self.statement_line(id)?;
        let first_line = decorator_list
            .first()
            .and_then(|&decorator| tree.position(decorator))
            .map_or(position.line, |position| position.line);
        let cells: &[&str] = match (layout.class_cells.class, layout.class_cells.namespace) {
            (true, true) => &["__class__", "__classdict__"],
            (true, false) => &["__class__"],
            (false, true) => &["__classdict__"],
            (false, false) => &[],
        };
        let declaration = CompiledDeclaration {
            first_line,
            posonly: 0,
            positional: 0,
            keyword_only: 0,
            execution: CodeExecutionKind::Direct,
            vararg: false,
            varkw: false,
            future_annotations: source.future_annotations(),
            module_scope: false,
            method: false,
            has_docstring: false,
            name,
            qualname: name,
            filename: input.filename,
            doc: None,
            varnames: &[],
            code_names: &layout.names,
            freevars: &[],
            cellvars: cells,
        }
        .encode()
        .map_err(|_| BodyRefusal::DeclarationLayout)?;
        let mut decorators = Vec::with_capacity(decorator_list.len());
        for &decorator in decorator_list {
            decorators.push((self.expression(decorator)?.name, tree.position(decorator)));
        }
        self.runtime_call(RuntimeFn::ClassBuilderCheck, [], Some(position));
        let globals = self.runtime_call(RuntimeFn::GlobalsBuiltin, [], Some(position));
        // MAKE_FUNCTION captures builtins before any base or metaclass expression.
        let builtins = self.runtime_call(
            RuntimeFn::ClassBodyBuiltins,
            [globals.clone()],
            Some(position),
        );
        let mut base_values = Vec::with_capacity(bases.len());
        for &base in bases {
            base_values.push(self.expression(base)?.name);
        }
        let bases = self.emit_value(OpKind::TupleNew, base_values, Some(position));
        let keywords = if keywords.is_empty() {
            self.value(OpIR::new(OpKind::ConstNone), None).name
        } else {
            let mut values = Vec::with_capacity(keywords.len() * 2);
            for &keyword in keywords {
                let Node::Keyword {
                    arg: Some(name),
                    value,
                } = tree.node(keyword)
                else {
                    return Err(BodyRefusal::CallBinding);
                };
                values.push(self.string(name));
                values.push(self.expression(*value)?.name);
            }
            self.emit_value(OpKind::DictNew, values, Some(position))
        };
        let (code, table_op) = self.namespace_code(symbol, declaration, Some(position));
        let mut bind = OpIR::new(OpKind::CodeSlotSet);
        bind.args = Some(vec![code.clone(), globals.clone()]);
        bind.s_value = Some((*symbol).to_owned());
        self.effect(bind, Some(position));
        let name_value = self.string(name);
        let prepared = self.runtime_call(
            RuntimeFn::ClassPrepareStatement,
            [name_value.clone(), bases.clone(), keywords],
            Some(position),
        );
        let zero = self.int(0);
        let namespace = self.emit_value(OpKind::Index, [prepared.clone(), zero], Some(position));

        // One landing per inline class. It exits only this class if the entry
        // actually linked a frame, then continues in the outer initializer.
        let cleanup = NO_FRAME_FAILURE + 1 + 2 * i64::from(id.0);
        let done = cleanup + 1;
        let outer_failure = std::mem::replace(&mut self.exception_label, cleanup);
        self.runtime_call(
            RuntimeFn::ClassFrameEnter,
            [code.clone(), globals, builtins],
            Some(position),
        );
        let start = self.ops.len();
        self.runtime_call(
            RuntimeFn::FrameClassLocalsSet,
            [namespace.clone()],
            Some(position),
        );
        let module = self.module.clone().ok_or(BodyRefusal::DeclarationLayout)?;
        let class_cell = layout.class_cells.class.then(|| {
            let missing = self.value(OpIR::new(OpKind::Missing), None).name;
            self.runtime_call(RuntimeFn::CellNew, [missing], Some(position))
        });
        self.class_namespace = Some(ClassNamespace {
            mapping: namespace.clone(),
            name,
            cell: class_cell.clone(),
            static_attributes: BTreeSet::new(),
        });
        let module_name = self.load_class_name(module.clone(), "__name__", Some(position))?;
        self.store_source_name(&module, "__module__", module_name.name, Some(position));
        let qualname = self.string(name);
        self.store_source_name(&module, "__qualname__", qualname, Some(position));
        let source_keys = source.target().minor() >= 13;
        if source_keys {
            let first_line = self.int(i64::from(first_line));
            self.store_source_name(&module, "__firstlineno__", first_line, Some(position));
        }
        if source.future_annotations() && layout.setup_annotations {
            self.setup_string_annotations(namespace.clone(), Some(position));
        }
        let mut statements = body.as_slice();
        if let Some((&first, rest)) = statements.split_first()
            && let Some(doc) = tree.statement_docstring(first)
        {
            let doc_position = self.statement_line(first)?;
            let doc = self.literal(doc, Some(doc_position))?;
            self.store_source_name(&module, "__doc__", doc.name, Some(doc_position));
            statements = rest;
        }
        let mut methods = Vec::new();
        for &statement in statements {
            methods.extend(
                self.emit_namespace_statement(source, input, statement, frame_locals_exposed)?
                    .into_iter()
                    .flatten(),
            );
        }
        if source_keys {
            let class = self
                .class_namespace
                .as_mut()
                .expect("active class namespace");
            let attributes = std::mem::take(&mut class.static_attributes);
            let names: Vec<_> = attributes.iter().map(|name| self.string(name)).collect();
            let static_attributes = self.emit_value(OpKind::TupleNew, names, Some(position));
            self.store_source_name(
                &module,
                "__static_attributes__",
                static_attributes,
                Some(position),
            );
        }
        if layout.class_cells.namespace {
            let cell = self.runtime_call(RuntimeFn::CellNew, [namespace], Some(position));
            self.store_source_name(&module, "__classdictcell__", cell, Some(position));
        }
        if let Some(cell) = class_cell.as_ref() {
            self.store_source_name(&module, "__classcell__", cell.clone(), Some(position));
        }
        self.class_namespace = None;
        let end = self.ops.len();
        self.current_line = Some(position.line);
        self.exception_label = outer_failure;
        self.exit_class_frame(&code);
        self.class_label(OpKind::Jump, done, false);
        self.class_label(OpKind::Label, cleanup, true);
        self.exit_class_frame(&code);
        self.class_label(OpKind::Jump, outer_failure, true);
        self.class_label(OpKind::Label, done, false);

        let mut class = self.runtime_call(
            RuntimeFn::ClassFinishStatement,
            [name_value.clone(), bases, prepared],
            Some(position),
        );
        if let Some(cell) = class_cell {
            self.runtime_call(
                RuntimeFn::ClassVerifyCell,
                [name_value, cell, class.clone()],
                Some(position),
            );
        }
        for (decorator, position) in decorators.into_iter().rev() {
            class = self.emit_value(OpKind::CallFunc, [decorator, class], position);
        }
        self.store_module_attribute(&module, name, class, Some(position));
        Ok(ClassBody {
            methods,
            locations: ClassRegion {
                body: start..end,
                table_op,
                first_line: i64::from(first_line),
            },
        })
    }

    fn exit_class_frame(&mut self, code: &str) {
        let mut call = OpIR::new(OpKind::Call);
        call.s_value = Some(RuntimeFn::ClassFrameExit.symbol().to_owned());
        call.args = Some(vec![code.to_owned()]);
        call.cold_mut().exception_source = Some(ExceptionEdgeKind::Unwind);
        self.push(call, None);
    }

    fn class_label(&mut self, kind: OpKind, label: i64, unwind: bool) {
        let mut op = OpIR::new(kind);
        op.value = Some(label);
        if unwind {
            op.cold_mut().exception_source = Some(ExceptionEdgeKind::Unwind);
        }
        self.push(op, None);
    }

    pub(in crate::source_bodies) fn load_source_name(
        &mut self,
        module: String,
        name: &str,
        pos: Option<Position>,
    ) -> Lowered<Operand> {
        if self.class_namespace.is_some() {
            self.load_class_name(module, name, pos)
        } else {
            self.load_module_global(module, name, pos)
        }
    }

    fn load_class_name(
        &mut self,
        module: String,
        name: &str,
        pos: Option<Position>,
    ) -> Lowered<Operand> {
        let namespace = self
            .class_namespace
            .as_ref()
            .ok_or(BodyRefusal::Statement)?
            .mapping
            .clone();
        let key = self.string(name);
        let missing = self.value(OpIR::new(OpKind::Missing), None).name;
        let value = self.runtime_call(
            RuntimeFn::NamespaceGet,
            [namespace, key, missing.clone()],
            pos,
        );
        let absent = self.emit_value(OpKind::Is, [value.clone(), missing], pos);
        let mut branch = OpIR::new(OpKind::If);
        branch.args = Some(vec![absent]);
        branch.type_hint = Some("bool".into());
        self.push(branch, pos);
        let fallback = self.load_module_global(module, name, pos)?;
        self.push(OpIR::new(OpKind::Else), pos);
        self.push(OpIR::new(OpKind::EndIf), pos);
        Ok(Operand {
            name: self.emit_value(OpKind::Phi, [fallback.name, value], None),
            home: None,
        })
    }

    pub(in crate::source_bodies) fn store_source_name(
        &mut self,
        module: &str,
        name: &str,
        value: String,
        pos: Option<Position>,
    ) {
        if let Some(namespace) = &self.class_namespace {
            let mapping = namespace.mapping.clone();
            let key = self.string(name);
            self.emit_effect(OpKind::StoreIndex, [mapping, key, value], pos);
        } else {
            self.store_module_attribute(module, name, value, pos);
        }
    }
}

pub(super) fn publish_locations(
    mut rows: Vec<SourceOp>,
    regions: Vec<ClassRegion>,
    module_table: usize,
    first_line: i64,
) -> Vec<OpIR> {
    if regions.is_empty() {
        let mut locations = FrameLocations::from_body(&rows);
        rows[module_table].op.bytes = Some(locations.code_table(first_line));
        return super::located_operations(rows, &mut locations);
    }
    let mut tables: Vec<_> = regions
        .iter()
        .map(|class| FrameLocations::from_body(&rows[class.body.clone()]))
        .collect();
    for (class, table) in regions.iter().zip(&tables) {
        rows[class.table_op].op.bytes = Some(table.code_table(class.first_line));
    }
    let mut outside = Vec::with_capacity(regions.len() + 1);
    let mut start = 0;
    for region in &regions {
        outside.push(&rows[start..region.body.start]);
        start = region.body.end;
    }
    outside.push(&rows[start..]);
    let mut module_locations = FrameLocations::from_rows(outside.into_iter().flatten());
    rows[module_table].op.bytes = Some(module_locations.code_table(first_line));
    let mut classes = regions.into_iter().zip(&mut tables).peekable();
    let mut ops = Vec::with_capacity(rows.len());
    for (index, row) in rows.into_iter().enumerate() {
        if classes
            .peek()
            .is_some_and(|(class, _)| index == class.body.end)
        {
            classes.next();
            module_locations.reset();
        }
        if let Some((class, locations)) = classes.peek_mut()
            && class.body.contains(&index)
        {
            if let Some(marker) = locations.marker(&row) {
                let value = format!("__molt_class_location_{index}");
                let mut location = OpIR::new(OpKind::Const);
                location.out = Some(value.clone());
                location.value = marker.value;
                let mut update = OpIR::new(OpKind::Call);
                update.s_value = Some(RuntimeFn::ClassFrameSetLocation.symbol().to_owned());
                update.args = Some(vec![value]);
                update.cold_mut().exception_source = Some(ExceptionEdgeKind::Unwind);
                ops.extend([location, update]);
            }
        } else if let Some(marker) = module_locations.marker(&row) {
            ops.push(marker);
        }
        ops.push(row.op);
    }
    ops
}
