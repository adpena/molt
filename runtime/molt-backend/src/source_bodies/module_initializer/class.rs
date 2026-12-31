//! Ordered class statements using the live namespace and existing frame protocol.

use super::{
    BodyRefusal, CodeSite, Emitter, FrameLocations, Lowered, ModuleCallableDeclarations,
    ModuleCallableEntry, ModuleInitializerInput, Operand, SourceOp, location_marker,
};
use crate::source_bodies::ClassBinding;
use crate::source_bodies::ClassNamespace;
use molt_discovery::closed_world::program::{ClassStatementPlan, ProgramSource};
use molt_discovery::closed_world::scope::{ScopeId, Storage};
use molt_discovery::pinned_class::{MemberSource, PinnedClass};
use molt_discovery::symtable::ImplicitName;
use molt_discovery::{Node, NodeId, Position};
use molt_ir::compiled_declaration::{CodeExecutionKind, CompiledDeclaration};
use molt_ir::function_table::FunctionId;
use molt_ir::runtime_fn_generated::RuntimeFn;
use molt_ir::tir::op_kinds_generated::ExceptionEdgeKind;
use molt_ir::{FunctionIR, OpIR, OpKind};
use std::collections::BTreeMap;
use std::ops::Range;

#[derive(Default)]
pub(in crate::source_bodies) struct NamespaceDeclarations {
    pub(in crate::source_bodies) entered: crate::source_bodies::recovery::Entered,
    pub(in crate::source_bodies) refusals: Vec<crate::source_bodies::RefusalSite>,
    pub(in crate::source_bodies) declines: Vec<crate::source_bodies::DeclinedClassFact>,
    pub(super) functions: Vec<FunctionIR>,
    pub(super) regions: Vec<ClassRegion>,
    pub(super) published: ModuleCallableDeclarations,
    pub(super) issued: BTreeMap<ModuleCallableEntry, IssuedBody>,
    pub(super) entry: Option<super::EntryOrigins>,
}

/// What a creation site needs of a body that an earlier site issued. A
/// `finally` suite is emitted once for each way out of its `try`, so one
/// definition in it has several creation sites and one body.
#[derive(Clone)]
pub(super) struct IssuedBody {
    pub function: FunctionId,
    pub line_table: Vec<u8>,
    pub task: Option<super::task::TaskLayout>,
}

pub(super) struct ClassRegion {
    body: Range<usize>,
    table_op: usize,
    first_line: i64,
}

impl NamespaceDeclarations {
    /// Record the body of `entry` once. Later sites name the same function.
    pub(super) fn issue(
        &mut self,
        entry: ModuleCallableEntry,
        body: Option<FunctionIR>,
        line_table: Vec<u8>,
        task: Option<super::task::TaskLayout>,
    ) -> FunctionId {
        if let Some(issued) = self.issued.get(&entry) {
            return issued.function;
        }
        self.functions
            .push(body.expect("the first site lowers the body"));
        // The initializer is function zero.
        let function = FunctionId::from_index(self.functions.len());
        self.issued.insert(
            entry,
            IssuedBody {
                function,
                line_table,
                task,
            },
        );
        function
    }
}

/// The statements that the Python class body supplies. The runtime class
/// already has every other member.
fn pinned_statements(class: &PinnedClass) -> Vec<NodeId> {
    class
        .members
        .iter()
        .filter(|(_, source)| *source == MemberSource::Pinned)
        .map(|(statement, _)| *statement)
        .collect()
}

impl<'t> Emitter<'t> {
    pub(super) fn emit_class_definition(
        &mut self,
        source: &'t ProgramSource,
        input: &ModuleInitializerInput<'_>,
        id: NodeId,
    ) -> Lowered<()> {
        let tree = self.tree;
        let plan = source.class_statement(id).ok_or(BodyRefusal::ClassPlan)?;
        let pinned = input
            .pinned_classes
            .iter()
            .find_map(|(statement, class)| (*statement == id).then_some(class));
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
        } = plan;
        if !self.declaration_binding_valid(enclosing, binding_storage) {
            return Err(BodyRefusal::BindingStorage);
        }
        // A runtime class has its bases and its type already.
        if pinned.is_some()
            && !(bases.is_empty()
                && keywords.is_empty()
                && decorator_list.is_empty()
                && parameters.is_empty())
        {
            return Err(BodyRefusal::ClassPlan);
        }
        let symbol = input
            .code_symbols
            .get(&CodeSite::Definition(class_key))
            .filter(|symbol| !symbol.is_empty() && **symbol != input.symbol)
            .ok_or(BodyRefusal::MissingSymbol)?;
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
            varnames: &layout.variables,
            code_names: &layout.names,
            freevars: &layout.freevars,
            cellvars: &layout.cellvars,
        }
        .encode()
        .map_err(|_| BodyRefusal::CodeEncoding)?;
        let mut decorators = Vec::with_capacity(decorator_list.len());
        for &decorator in decorator_list {
            decorators.push((self.expression(decorator)?.name, tree.position(decorator)));
        }
        let params = self.type_parameters(parameters, position)?;
        let scope_start = self.type_names.len();
        self.type_names.extend_from_slice(&params);
        let generic = if params.is_empty() {
            None
        } else {
            // The class cell carries the original parameters. Generic receives
            // an Unpack subscription for each variadic one (typevarobject.c).
            let entries = params.iter().map(|p| p.value.clone()).collect::<Vec<_>>();
            let tuple = self.emit_value(OpKind::TupleNew, entries, Some(position));
            let generic = self.syntax_member(
                molt_discovery::catalog_generated::SyntaxMember::Generic,
                Some(position),
            );
            let arguments = if params.iter().any(|param| param.variadic) {
                let unpack = self.syntax_member(
                    molt_discovery::catalog_generated::SyntaxMember::Unpack,
                    Some(position),
                );
                let entries = params
                    .iter()
                    .map(|param| {
                        if param.variadic {
                            self.emit_value(
                                OpKind::Index,
                                [unpack.clone(), param.value.clone()],
                                Some(position),
                            )
                        } else {
                            param.value.clone()
                        }
                    })
                    .collect::<Vec<_>>();
                self.emit_value(OpKind::TupleNew, entries, Some(position))
            } else {
                tuple.clone()
            };
            let base = self.emit_value(OpKind::Index, [generic, arguments], Some(position));
            let cell = self.runtime_call(RuntimeFn::CellNew, [tuple.clone()], Some(position));
            Some((base, tuple, cell))
        };
        self.runtime_call(RuntimeFn::ClassBuilderCheck, [], Some(position));
        let globals = self.runtime_call(RuntimeFn::GlobalsBuiltin, [], Some(position));
        // MAKE_FUNCTION captures builtins before any base or metaclass expression.
        let builtins = self.runtime_call(
            RuntimeFn::ClassBodyBuiltins,
            [globals.clone()],
            Some(position),
        );
        // The implicit body and class name precede all user bases.
        // Even a sole *bases therefore expands before keyword evaluation.
        let bases = self
            .sequence_display(
                OpKind::TupleNew,
                bases,
                generic.as_ref().map(|(base, _, _)| base.clone()),
                Some(position),
            )?
            .name;
        let keywords = if keywords.is_empty() {
            self.value(OpIR::new(OpKind::ConstNone), None).name
        } else if keywords
            .iter()
            .any(|&id| matches!(tree.node(id), Node::Keyword { arg: None, .. }))
        {
            // Reuse the call binder for mapping expansion, preserving
            // duplicate-key failures and the order of explicit keywords.
            let tag = self.int(molt_codegen_abi::BuiltinTypeTag::Dict as i64);
            let constructor = self.emit_value(OpKind::BuiltinType, [tag], Some(position));
            self.builder_call(
                crate::source_bodies::BuilderTarget::Expanded(constructor),
                &[],
                keywords,
                Some(position),
            )?
            .name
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
        self.type_names.truncate(scope_start);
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
        let mut inherited = Vec::with_capacity(layout.freevars.len());
        for &(key, _) in &layout.captures {
            let cell = if Some(key) == layout.frame.type_tuple {
                generic.as_ref().map(|(_, _, cell)| cell.clone())
            } else if let Some(parameter) = params.iter().find(|p| p.key == key) {
                Some(parameter.cell.clone())
            } else {
                self.capture_cell(key, Some(position))
            }
            .ok_or_else(|| {
                self.exception_label = outer_failure;
                BodyRefusal::MissingCell
            })?;
            inherited.push((key, cell));
        }
        let class_cell = layout.class_cells.class.then(|| {
            let missing = self.value(OpIR::new(OpKind::Missing), None).name;
            self.runtime_call(RuntimeFn::CellNew, [missing], Some(position))
        });
        let namespace_cell = layout
            .class_cells
            .namespace
            .then(|| self.runtime_call(RuntimeFn::CellNew, [namespace.clone()], Some(position)));
        let annotation_cell = layout.class_cells.conditional_annotations.then(|| {
            let executed = self.emit_value(OpKind::SetNew, [], Some(position));
            self.runtime_call(RuntimeFn::CellNew, [executed], Some(position))
        });
        for (key, cell) in [
            (layout.frame.class_object, &class_cell),
            (layout.frame.class_mapping, &namespace_cell),
            (layout.frame.conditional_annotations, &annotation_cell),
        ] {
            if let Some(cell) = cell {
                let key = key.ok_or_else(|| {
                    self.exception_label = outer_failure;
                    BodyRefusal::MissingCell
                })?;
                inherited.push((key, cell.clone()));
            }
        }
        let enclosing_callable = self.callable_scope.take();
        let enclosing_task = self.stateful.take();
        let enclosing_regions = std::mem::take(&mut self.regions);
        let enclosing_module = self.module.replace(module.clone());
        let prior_mapping = std::mem::replace(
            &mut self.mapping,
            crate::source_bodies::MappingFact::Present(crate::source_bodies::MappingSource::Suite),
        );
        let enclosing_class = self.class_namespace.replace(ClassNamespace {
            scope,
            mapping: namespace.clone(),
            inherited,
            conditional_annotations: layout
                .deferred_annotations
                .iter()
                .filter_map(|(&site, annotation)| Some((site, annotation.ordinal?)))
                .collect(),
            executed_annotations: annotation_cell,
        });
        // A refused suite must not leak its lexical owner to the next statement.
        let suite = (|| -> Lowered<()> {
            let module_name = self.load_module_name(id, module.clone(), Some(position))?;
            self.store_implicit_name(id, ImplicitName::Module, module_name.name, Some(position))?;
            let qualified_name = self.string(&qualname);
            self.store_implicit_name(id, ImplicitName::Qualname, qualified_name, Some(position))?;
            let source_keys = source.target().minor() >= 13;
            if source_keys {
                let first_line = self.int(i64::from(first_line));
                self.store_implicit_name(id, ImplicitName::FirstLine, first_line, Some(position))?;
            }
            if let Some((_, tuple, _)) = generic {
                self.store_implicit_name(id, ImplicitName::TypeParameters, tuple, Some(position))?;
            }
            if layout.setup_annotations {
                self.setup_annotation_mapping(namespace.clone(), Some(position));
            }
            let supplied: Vec<NodeId>;
            let mut statements = match pinned {
                Some(class) => {
                    supplied = pinned_statements(class);
                    &supplied
                }
                None => body,
            };
            if let Some((&first, rest)) = statements.split_first()
                && let Some(doc) = tree.statement_docstring(first)
            {
                let doc_position = self.statement_line(first)?;
                let doc = self.literal(doc, Some(doc_position));
                self.store_implicit_name(id, ImplicitName::Doc, doc.name, Some(doc_position))?;
                statements = rest;
            }
            for &statement in statements {
                self.statement(statement)?;
            }
            if !layout.deferred_annotations.is_empty() {
                let evaluator =
                    self.namespace_annotation_function(owner, Some(&qualname), &layout)?;
                self.store_implicit_name(id, ImplicitName::Annotate, evaluator, Some(position))?;
            }
            if source_keys {
                let names: Vec<_> = static_attributes
                    .iter()
                    .map(|name| self.string(name))
                    .collect();
                let static_attributes = self.emit_value(OpKind::TupleNew, names, Some(position));
                self.store_implicit_name(
                    id,
                    ImplicitName::StaticAttributes,
                    static_attributes,
                    Some(position),
                )?;
            }
            if let Some(cell) = namespace_cell {
                self.store_implicit_name(id, ImplicitName::ClassDictCell, cell, Some(position))?;
            }
            if let Some(cell) = class_cell.as_ref() {
                self.store_implicit_name(
                    id,
                    ImplicitName::ClassCell,
                    cell.clone(),
                    Some(position),
                )?;
            }
            Ok(())
        })();
        self.class_namespace = enclosing_class;
        self.mapping = prior_mapping;
        self.module = enclosing_module;
        self.callable_scope = enclosing_callable;
        self.stateful = enclosing_task;
        self.regions = enclosing_regions;
        let end = self.ops.len();
        self.current_line = Some(position.line);
        self.exception_label = outer_failure;
        suite?;
        self.exit_class_frame(&code);
        self.class_label(OpKind::Jump, done, false);
        self.class_label(OpKind::Label, cleanup, true);
        self.exit_class_frame(&code);
        self.class_label(OpKind::Jump, outer_failure, true);
        self.class_label(OpKind::Label, done, false);

        let mut class = if let Some(pinned) = pinned {
            let entry =
                RuntimeFn::from_callable_key(pinned.class.key()).ok_or(BodyRefusal::CallBinding)?;
            let class = self.runtime_call(entry, [], Some(position));
            self.runtime_call(
                RuntimeFn::ClassPublishStatement,
                [class, namespace],
                Some(position),
            )
        } else {
            self.runtime_call(
                RuntimeFn::ClassFinishStatement,
                [name_value.clone(), bases, prepared],
                Some(position),
            )
        };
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
        self.store_declaration(id, binding, class, position)?;
        self.namespace
            .as_mut()
            .ok_or(BodyRefusal::MissingActivation)?
            .declarations
            .regions
            .push(ClassRegion {
                body: start..end,
                table_op,
                first_line: i64::from(first_line),
            });
        Ok(())
    }

    pub(super) fn declaration_binding_valid(&self, enclosing: ScopeId, storage: Storage) -> bool {
        if let Some(class) = &self.class_namespace {
            return enclosing == class.scope
                && matches!(
                    storage,
                    Storage::ClassNamespace | Storage::Global | Storage::Cell(_)
                );
        }
        if let Some((_, scope)) = self.callable_scope {
            return enclosing == scope
                && matches!(storage, Storage::Fast | Storage::Cell(_) | Storage::Global);
        }
        enclosing == ScopeId::MODULE && self.module.is_some() && storage == Storage::Global
    }

    pub(super) fn store_declaration(
        &mut self,
        site: NodeId,
        name: &str,
        value: String,
        pos: Position,
    ) -> Lowered<()> {
        if self.class_namespace.is_none()
            && self.callable_scope.is_none()
            && let Some(origins) = self
                .namespace
                .as_mut()
                .and_then(|ns| ns.declarations.entry.as_mut())
            && matches!(self.tree.node(site), Node::Alias { .. })
        {
            origins.insert(value.clone(), super::EntryOrigin::Import);
        }
        self.write_place(super::super::Place::Name(name, site), value, pos)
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

    pub(in crate::source_bodies) fn lookup_class_mapping(
        &mut self,
        namespace: String,
        module: String,
        name: &str,
        free: Option<String>,
        pos: Option<Position>,
    ) -> Lowered<Operand> {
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
        branch.type_hint =
            crate::source_bodies::kind_hint(molt_discovery::facts::result::Kind::Bool);
        self.push(branch, pos);
        // LOAD_FROM_DICT_OR_DEREF consults the prepared mapping first.
        let fallback = if let Some(cell) = free {
            self.load_free_cell(name, cell, pos)
        } else {
            self.load_module_global(module, name, pos)?
        };
        self.push(OpIR::new(OpKind::Else), pos);
        self.push(OpIR::new(OpKind::EndIf), pos);
        Ok(Operand::owned(self.emit_value(
            OpKind::Phi,
            [fallback.name, value],
            None,
        )))
    }

    /// `__name__` of a class prologue, by the rules of a source read.
    fn load_module_name(
        &mut self,
        class: NodeId,
        module: String,
        pos: Option<Position>,
    ) -> Lowered<Operand> {
        use crate::source_bodies::NameOperation;
        let name = ImplicitName::Name;
        let namespace = self
            .class_namespace
            .as_ref()
            .ok_or(BodyRefusal::MissingActivation)?;
        let mapping = namespace.mapping.clone();
        let symbols = self.source.lexical_scopes().symbols();
        let (operation, id) = match symbols.implicit(class, name) {
            Some((access, id)) => (NameOperation::lower(access, molt_discovery::Ctx::Load), id),
            None => (NameOperation::Name, None),
        };
        match operation {
            NameOperation::Name => {
                self.lookup_class_mapping(mapping, module, name.text(), None, pos)
            }
            NameOperation::Global => self.load_module_global(module, name.text(), pos),
            NameOperation::FromDictOrDeref => {
                let cell = namespace
                    .inherited_cell(id.ok_or(BodyRefusal::UnresolvedOwner)?)
                    .ok_or(BodyRefusal::MissingCell)?;
                self.lookup_class_mapping(mapping, module, name.text(), Some(cell), pos)
            }
            NameOperation::Unresolved => Err(BodyRefusal::UnresolvedOwner),
            NameOperation::Fast | NameOperation::Deref | NameOperation::FromDictOrGlobals => {
                Err(BodyRefusal::BindingStorage)
            }
        }
    }

    /// Store what the compiler itself puts in a class body. The body can
    /// declare the name `global` or `nonlocal`, and the value goes there.
    fn store_implicit_name(
        &mut self,
        class: NodeId,
        name: ImplicitName,
        value: String,
        pos: Option<Position>,
    ) -> Lowered<()> {
        let namespace = self
            .class_namespace
            .as_ref()
            .ok_or(BodyRefusal::MissingActivation)?;
        let symbols = self.source.lexical_scopes().symbols();
        let binding = match symbols.implicit(class, name) {
            Some((access, id)) => namespace.binding(access, id)?,
            None => ClassBinding::Namespace,
        };
        self.store_class_binding(binding, name.text(), value, pos)
    }

    fn store_class_binding(
        &mut self,
        binding: ClassBinding,
        name: &str,
        value: String,
        pos: Option<Position>,
    ) -> Lowered<()> {
        match binding {
            ClassBinding::Global => self.store_global(name, value, pos),
            ClassBinding::Cell(cell) => {
                self.runtime_call(RuntimeFn::CellSet, [cell, value], pos);
            }
            ClassBinding::Namespace => {
                let mapping = self
                    .class_namespace
                    .as_ref()
                    .ok_or(BodyRefusal::MissingActivation)?
                    .mapping
                    .clone();
                self.store_mapping_entry(mapping, name, value, pos);
            }
        }
        Ok(())
    }

    fn store_mapping_entry(
        &mut self,
        mapping: String,
        name: &str,
        value: String,
        pos: Option<Position>,
    ) {
        let key = self.string(name);
        self.emit_effect(OpKind::StoreIndex, [mapping, key, value], pos);
    }

    pub(in crate::source_bodies) fn store_source_name(
        &mut self,
        site: NodeId,
        module: &str,
        name: &str,
        value: String,
        pos: Option<Position>,
    ) -> Lowered<()> {
        if let Some(namespace) = &self.class_namespace {
            let binding = namespace.resolve_place(self.source.lexical_scopes(), site)?;
            self.store_class_binding(binding, name, value, pos)?;
        } else {
            use crate::source_bodies::NameOperation;
            match NameOperation::lower(
                self.source.lexical_scopes().symbols().resolve(site),
                molt_discovery::Ctx::Store,
            ) {
                NameOperation::Name => self.store_module_attribute(module, name, value, pos),
                NameOperation::Global => self.store_global(name, value, pos),
                NameOperation::Unresolved => return Err(BodyRefusal::UnresolvedOwner),
                _ => return Err(BodyRefusal::BindingStorage),
            }
        }
        Ok(())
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

pub(super) fn publish_locations<T>(
    mut rows: Vec<SourceOp>,
    mut regions: Vec<ClassRegion>,
    publish: impl FnOnce(&mut [SourceOp], &FrameLocations) -> T,
) -> (Vec<OpIR>, T) {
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
    let line_table = publish(&mut rows, &locations[0]);
    for (class, table) in regions.iter().zip(&locations[1..]) {
        rows[class.table_op].op.bytes = Some(table.code_table(class.first_line));
    }
    // Find the markers first: the body then owns exactly the operations it
    // publishes. A class frame needs two operations for each location.
    let mut due = Vec::new();
    let mut inserted = 0;
    for (owner, span) in &spans {
        let table = &mut locations[*owner];
        table.reset();
        for index in span.clone() {
            if let Some(location) = table.locate(&rows[index]) {
                due.push((index, location));
                inserted += if *owner == 0 { 1 } else { 2 };
            }
        }
    }
    let mut due = due.into_iter().peekable();
    let mut ops = Vec::with_capacity(rows.len() + inserted);
    let mut rows = rows.into_iter().enumerate();
    for (owner, span) in spans {
        for (index, row) in rows.by_ref().take(span.len()) {
            if let Some((_, location)) = due.next_if(|(at, _)| *at == index) {
                let marker = location_marker(&row, location);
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
    debug_assert!(due.next().is_none());
    (ops, line_table)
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
