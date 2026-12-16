//! Ordered class statements using the live namespace and existing frame protocol.

use super::{
    BodyRefusal, Emitter, FrameLocations, Lowered, ModuleCallableDeclarations,
    ModuleInitializerInput, Operand, RequestedCallableBody, SourceOp,
};
use crate::source_bodies::ClassNamespace;
use molt_discovery::closed_world::program::{ClassStatementPlan, ProgramSource};
use molt_discovery::closed_world::scope::{ScopeId, Storage};
use molt_discovery::{Node, NodeId, Position, SourceKey};
use molt_ir::compiled_declaration::{CodeExecutionKind, CompiledDeclaration};
use molt_ir::runtime_fn_generated::RuntimeFn;
use molt_ir::tir::op_kinds_generated::ExceptionEdgeKind;
use molt_ir::{FunctionIR, OpIR, OpKind};
use std::collections::BTreeMap;
use std::ops::Range;

#[derive(Default)]
pub(super) struct NamespaceDeclarations {
    pub(super) functions: Vec<FunctionIR>,
    pub(super) regions: Vec<ClassRegion>,
    pub(super) published: ModuleCallableDeclarations,
    pub(super) request_callable_bodies: bool,
    pub(super) requested: BTreeMap<SourceKey, RequestedCallableBody>,
}

pub(super) struct ClassRegion {
    body: Range<usize>,
    table_op: usize,
    first_line: i64,
}

impl<'t> Emitter<'t> {
    pub(super) fn emit_class_definition(
        &mut self,
        source: &'t ProgramSource,
        input: &ModuleInitializerInput<'_>,
        id: NodeId,
        frame_locals_exposed: bool,
        declarations: &mut NamespaceDeclarations,
    ) -> Lowered<()> {
        let tree = self.tree;
        let plan = source
            .class_statement(id)
            .ok_or(BodyRefusal::DeclarationLayout)?;
        let ClassStatementPlan {
            source: class_key,
            owner,
            scope,
            enclosing,
            name,
            qualname,
            binding,
            binding_storage,
            bases,
            keywords,
            statements: body,
            decorators: decorator_list,
            parameters,
            first_line,
            code: layout,
            static_attributes,
            globals: global_names,
        } = plan;
        if !self.declaration_binding_valid(enclosing, binding_storage)
            || !parameters.is_empty()
            || !layout.freevars.is_empty()
            || !layout.variables.is_empty()
            || layout.class_cells.conditional_annotations
        {
            return Err(BodyRefusal::DeclarationLayout);
        }
        let symbol = input
            .code_symbols
            .get(&class_key)
            .filter(|symbol| !symbol.is_empty() && **symbol != input.symbol)
            .ok_or(BodyRefusal::DeclarationLayout)?;
        let position = self.statement_line(owner)?;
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
            qualname: &qualname,
            filename: input.filename,
            doc: None,
            varnames: &[],
            code_names: &layout.names,
            freevars: &[],
            cellvars: &layout.cellvars,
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
        let cleanup = self.label();
        let done = self.label();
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
        // A callable supplies its current globals through its active frame.
        // A module initializer can also use its explicit module operand.
        let module = self
            .module
            .clone()
            .unwrap_or_else(|| self.value(OpIR::new(OpKind::ConstNone), None).name);
        // A class suite executes in its prepared mapping. In particular the
        // enclosing function's fast homes, annotations, handler targets and
        // loop exits are not available inside this frame.
        let enclosing_callable = self.callable_scope.take();
        let enclosing_module = self.module.replace(module.clone());
        let class_cell = layout.class_cells.class.then(|| {
            let missing = self.value(OpIR::new(OpKind::Missing), None).name;
            self.runtime_call(RuntimeFn::CellNew, [missing], Some(position))
        });
        let enclosing_class = self.class_namespace.replace(ClassNamespace {
            scope,
            mapping: namespace.clone(),
            cell: class_cell.clone(),
            globals: global_names,
        });
        let module_name = self.load_class_name(module.clone(), "__name__", Some(position))?;
        self.store_source_name(&module, "__module__", module_name.name, Some(position));
        let qualified_name = self.string(&qualname);
        self.store_source_name(&module, "__qualname__", qualified_name, Some(position));
        let source_keys = source.target().minor() >= 13;
        if source_keys {
            let first_line = self.int(i64::from(first_line));
            self.store_source_name(&module, "__firstlineno__", first_line, Some(position));
        }
        if source.future_annotations() && layout.setup_annotations {
            self.setup_string_annotations(namespace.clone(), Some(position));
        }
        let mut statements = body;
        if let Some((&first, rest)) = statements.split_first()
            && let Some(doc) = tree.statement_docstring(first)
        {
            let doc_position = self.statement_line(first)?;
            let doc = self.literal(doc, Some(doc_position));
            self.store_source_name(&module, "__doc__", doc.name, Some(doc_position));
            statements = rest;
        }
        for &statement in statements {
            self.emit_namespace_statement(
                source,
                input,
                statement,
                frame_locals_exposed,
                declarations,
            )?;
        }
        if source_keys {
            let names: Vec<_> = static_attributes
                .iter()
                .map(|name| self.string(name))
                .collect();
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
        self.class_namespace = enclosing_class;
        self.module = enclosing_module;
        self.callable_scope = enclosing_callable;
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
        self.store_declaration(binding, class, Some(position));
        declarations.regions.push(ClassRegion {
            body: start..end,
            table_op,
            first_line: i64::from(first_line),
        });
        Ok(())
    }

    pub(super) fn declaration_binding_valid(&self, enclosing: ScopeId, storage: Storage) -> bool {
        if let Some(class) = &self.class_namespace {
            return enclosing == class.scope
                && matches!(storage, Storage::ClassNamespace | Storage::Global);
        }
        if let Some((_, scope)) = self.callable_scope {
            return enclosing == scope && storage == Storage::Fast;
        }
        enclosing == ScopeId::MODULE && self.module.is_some() && storage == Storage::Global
    }

    pub(super) fn store_declaration(&mut self, name: &str, value: String, pos: Option<Position>) {
        if let Some(module) = self.module.clone() {
            self.store_source_name(&module, name, value, pos);
        } else {
            self.store_fast_name(name, value, pos);
        }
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
        let class = self
            .class_namespace
            .as_ref()
            .ok_or(BodyRefusal::Statement)?;
        if class.globals.contains(name) {
            return self.load_module_global(module, name, pos);
        }
        let namespace = class.mapping.clone();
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
        Ok(Operand::owned(self.emit_value(
            OpKind::Phi,
            [fallback.name, value],
            None,
        )))
    }

    pub(in crate::source_bodies) fn store_source_name(
        &mut self,
        module: &str,
        name: &str,
        value: String,
        pos: Option<Position>,
    ) {
        if let Some(namespace) = &self.class_namespace {
            if namespace.globals.contains(name) {
                let globals = self.runtime_call(RuntimeFn::GlobalsBuiltin, [], pos);
                let key = self.string(name);
                self.emit_effect(OpKind::DictSet, [globals, key, value], pos);
                return;
            }
            let mapping = namespace.mapping.clone();
            let key = self.string(name);
            self.emit_effect(OpKind::StoreIndex, [mapping, key, value], pos);
        } else {
            self.store_module_attribute(module, name, value, pos);
        }
    }
}

/// Inline class sites partition one activation's operations into contiguous
/// visible frame spans. A child frame contributes no positions to its parent.
fn frame_spans(regions: &[ClassRegion], count: usize) -> Vec<(usize, Range<usize>)> {
    let mut incoming = regions.iter().enumerate().peekable();
    let mut active: Vec<(usize, &ClassRegion)> = Vec::new();
    let mut spans = Vec::with_capacity(regions.len() * 2 + 1);
    let mut start = 0;
    while start < count {
        while active
            .last()
            .is_some_and(|(_, frame)| start == frame.body.end)
        {
            active.pop();
        }
        while incoming
            .peek()
            .is_some_and(|(_, frame)| start == frame.body.start)
        {
            let (owner, frame) = incoming.next().expect("checked class region");
            assert!(frame.body.end > start);
            assert!(frame.body.end <= active.last().map_or(count, |(_, parent)| parent.body.end));
            active.push((owner, frame));
        }
        let (owner, end) = active
            .last()
            .map_or((0, count), |(owner, frame)| (*owner + 1, frame.body.end));
        let end = end.min(incoming.peek().map_or(count, |(_, next)| next.body.start));
        spans.push((owner, start..end));
        start = end;
    }
    debug_assert!(incoming.next().is_none());
    spans
}

pub(super) fn publish_locations(
    mut rows: Vec<SourceOp>,
    mut regions: Vec<ClassRegion>,
    enclosing_table: Option<usize>,
    first_line: i64,
) -> (Vec<OpIR>, Vec<u8>) {
    if regions.is_empty() {
        let mut locations = FrameLocations::from_body(&rows);
        let line_table = enclosing_locations(&mut rows, enclosing_table, &locations, first_line);
        return (super::located_operations(rows, &mut locations), line_table);
    }
    regions.sort_unstable_by_key(|class| (class.body.start, std::cmp::Reverse(class.body.end)));
    let spans = frame_spans(&regions, rows.len());
    let mut frame_rows = vec![Vec::new(); regions.len() + 1];
    for (owner, span) in &spans {
        frame_rows[*owner].push(span.clone());
    }
    let mut locations: Vec<_> = frame_rows
        .into_iter()
        .map(|spans| FrameLocations::from_rows(spans.into_iter().flat_map(|span| &rows[span])))
        .collect();
    let line_table = enclosing_locations(&mut rows, enclosing_table, &locations[0], first_line);
    for (class, table) in regions.iter().zip(&locations[1..]) {
        rows[class.table_op].op.bytes = Some(table.code_table(class.first_line));
    }
    let mut rows = rows.into_iter().enumerate();
    let mut ops = Vec::with_capacity(rows.len());
    for (owner, span) in spans {
        let table = &mut locations[owner];
        table.reset();
        for (index, row) in rows.by_ref().take(span.len()) {
            if let Some(marker) = table.marker(&row) {
                if owner == 0 {
                    ops.push(marker);
                } else {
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
            }
            ops.push(row.op);
        }
    }
    (ops, line_table)
}

fn enclosing_locations(
    rows: &mut [SourceOp],
    table_op: Option<usize>,
    locations: &FrameLocations,
    first_line: i64,
) -> Vec<u8> {
    let table = locations.code_table(first_line);
    if let Some(op) = table_op {
        rows[op].op.bytes = Some(table);
        Vec::new()
    } else {
        table
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn nested_regions_keep_each_class_code_table_local_to_its_own_body() {
        let region = |body, table_op| ClassRegion {
            body,
            table_op,
            first_line: i64::try_from(table_op).unwrap(),
        };
        let regions = vec![
            region(2..9, 1),
            region(4..5, 3),
            region(6..9, 5),
            region(10..11, 9),
        ];
        assert_eq!(
            frame_spans(&regions, 12),
            [
                (0, 0..2),
                (1, 2..4),
                (2, 4..5),
                (1, 5..6),
                (3, 6..9),
                (0, 9..10),
                (4, 10..11),
                (0, 11..12)
            ]
        );
    }
}
