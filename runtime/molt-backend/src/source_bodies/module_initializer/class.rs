//! Ordered class statements, and the scopes that run inside an enclosing
//! activation under a frame of their own: class bodies and type parameters.

use super::declaration::{PublishedBody, RefusedBody};
use super::{
    BodyRefusal, CodeSite, Emitter, FrameLocations, Lowered, ModuleCallableDeclarations,
    ModuleCallableEntry, ModuleInitializerInput, Operand, SourceOp, TypeBinding, location_marker,
};
use crate::source_bodies::ClassBinding;
use crate::source_bodies::ClassNamespace;
use molt_discovery::closed_world::program::{ClassStatementPlan, ProgramSource};
use molt_discovery::closed_world::scope::{CodeNameLayout, ScopeId, Storage};
use molt_discovery::pinned_class::{MemberSource, PinnedClass};
use molt_discovery::symtable::{BindingId, FrameHome, FrameId, ImplicitName, SymbolTable};
use molt_discovery::{Node, NodeId, Position};
use molt_ir::compiled_declaration::{CodeExecutionKind, CompiledDeclaration};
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
    pub(super) bodies: BTreeMap<ModuleCallableEntry, Result<PublishedBody, RefusedBody>>,
    pub(super) regions: Vec<FrameRegion>,
    pub(super) published: ModuleCallableDeclarations,
    pub(super) entry: Option<super::EntryOrigins>,
}

/// The operations that run in one inline frame, and where its code object
/// takes its location table.
pub(super) struct FrameRegion {
    body: Range<usize>,
    table_op: usize,
    first_line: i64,
}

/// What a statement evaluates in the scope of its type parameters. A statement
/// without them has no such scope, and nothing here.
#[derive(Default)]
pub(super) struct TypeScope {
    pub(super) parameters: Vec<TypeBinding>,
    generic: Option<GenericClass>,
}

/// What the frame of a type parameter scope holds: one value for each code
/// slot, and the tuple that published them.
pub(in crate::source_bodies) struct TypeSlots {
    frame: FrameId,
    variables: Vec<Option<FrameHome>>,
    values: Vec<String>,
    published: String,
}

/// The scope's slots before an inlined comprehension took some of them.
pub(in crate::source_bodies) struct ShadowedTypeSlots {
    prior: TypeSlots,
    failed: i64,
    outer: i64,
}

impl TypeSlots {
    fn slot(&self, symbols: &SymbolTable, key: BindingId) -> Option<usize> {
        let home = symbols.home(self.frame, key)?;
        self.variables
            .iter()
            .position(|variable| *variable == Some(home))
    }

    pub(in crate::source_bodies) fn cell(
        &self,
        symbols: &SymbolTable,
        key: BindingId,
    ) -> Option<String> {
        self.slot(symbols, key)
            .map(|slot| self.values[slot].clone())
    }
}

/// The cells of the locals that CPython binds in the type parameter scope of
/// a class, `.generic_base` and `.type_params`.
struct GenericClass {
    base: String,
    parameters: String,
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
            enclosing,
            name,
            binding,
            binding_storage,
            keywords,
            decorators: decorator_list,
            parameters,
            first_line,
            ..
        } = plan;
        let layout = &plan.code;
        if !self.declaration_binding_valid(enclosing, binding_storage) {
            return Err(BodyRefusal::BindingStorage);
        }
        // A runtime class has its type already. Its bases are evaluated as in
        // each class statement; the header digest covers them.
        if pinned.is_some()
            && !(keywords.is_empty() && decorator_list.is_empty() && parameters.is_empty())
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
            type_parameters: false,
            nested: false,
            method: false,
            has_docstring: false,
            name,
            qualname: &plan.qualname,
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
        let mut class = self.in_type_scope(id, parameters, &[], position, |emit, scope| {
            emit.class_value(source, pinned, plan, symbol, declaration, scope, position)
        })?;
        for (decorator, position) in decorators.into_iter().rev() {
            class = self.emit_value(OpKind::CallFunc, [decorator, class], position);
        }
        self.store_declaration(id, binding, class, position)
    }

    /// Build the class: its bases and keywords, its body in the prepared
    /// namespace, and the metaclass call. All of it runs in the scope of the
    /// class's type parameters when it has any.
    #[allow(clippy::too_many_arguments, reason = "one statement's settled plan")]
    fn class_value(
        &mut self,
        source: &'t ProgramSource,
        pinned: Option<&PinnedClass>,
        plan: ClassStatementPlan<'t>,
        symbol: &str,
        declaration: Vec<u8>,
        type_scope: &TypeScope,
        position: Position,
    ) -> Lowered<String> {
        let tree = self.tree;
        let ClassStatementPlan {
            owner,
            scope,
            name,
            bases,
            keywords,
            statements: body,
            first_line,
            static_attributes,
            qualname,
            code: mut layout,
            ..
        } = plan;
        let qualname = qualname.as_ref();
        let scope_start = self.type_names.len();
        self.type_names.extend_from_slice(&type_scope.parameters);
        let generic = type_scope.generic.as_ref();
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
                generic.map(|generic| generic.base.clone()),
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
        bind.s_value = Some(symbol.to_owned());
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
                generic.map(|generic| generic.parameters.clone())
            } else if let Some(parameter) = type_scope.parameters.iter().find(|p| p.key == key) {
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
        let enclosing_slots = self.type_slots.take();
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
            conditional_annotations: layout.frame.conditional_annotations,
        });
        let plan = std::mem::take(&mut layout.deferred_annotations);
        let enclosing_annotations = self.annotations.replace(super::AnnotationSuite::new(plan));
        // A refused suite must not leak its lexical owner to the next statement.
        let suite = (|| -> Lowered<()> {
            let module_name = self.load_module_name(owner, module.clone(), Some(position))?;
            self.store_implicit_name(
                owner,
                ImplicitName::Module,
                module_name.name,
                Some(position),
            )?;
            let qualified_name = self.string(qualname);
            self.store_implicit_name(
                owner,
                ImplicitName::Qualname,
                qualified_name,
                Some(position),
            )?;
            let source_keys = source.target().minor() >= 13;
            if source_keys {
                let first_line = self.int(i64::from(first_line));
                self.store_implicit_name(
                    owner,
                    ImplicitName::FirstLine,
                    first_line,
                    Some(position),
                )?;
            }
            if let Some(generic) = generic {
                let parameters = self.runtime_call(
                    RuntimeFn::CellGet,
                    [generic.parameters.clone()],
                    Some(position),
                );
                self.store_implicit_name(
                    owner,
                    ImplicitName::TypeParameters,
                    parameters,
                    Some(position),
                )?;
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
                self.store_implicit_name(owner, ImplicitName::Doc, doc.name, Some(doc_position))?;
                statements = rest;
            }
            for &statement in statements {
                self.statement(statement)?;
            }
            // The suite is complete, so its evaluator can own the plan.
            if let Some(suite) = self.annotations.take() {
                layout.deferred_annotations = suite.plan;
            }
            if !layout.deferred_annotations.is_empty() {
                let evaluator =
                    self.namespace_annotation_function(owner, Some(qualname), &layout)?;
                self.store_implicit_name(owner, ImplicitName::Annotate, evaluator, Some(position))?;
            }
            if source_keys {
                let names: Vec<_> = static_attributes
                    .iter()
                    .map(|name| self.string(name))
                    .collect();
                let static_attributes = self.emit_value(OpKind::TupleNew, names, Some(position));
                self.store_implicit_name(
                    owner,
                    ImplicitName::StaticAttributes,
                    static_attributes,
                    Some(position),
                )?;
            }
            if let Some(cell) = namespace_cell {
                self.store_implicit_name(owner, ImplicitName::ClassDictCell, cell, Some(position))?;
            }
            if let Some(cell) = class_cell.as_ref() {
                self.store_implicit_name(
                    owner,
                    ImplicitName::ClassCell,
                    cell.clone(),
                    Some(position),
                )?;
            }
            Ok(())
        })();
        self.class_namespace = enclosing_class;
        self.annotations = enclosing_annotations;
        self.mapping = prior_mapping;
        self.module = enclosing_module;
        self.callable_scope = enclosing_callable;
        self.stateful = enclosing_task;
        self.type_slots = enclosing_slots;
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

        let class = if let Some(pinned) = pinned {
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
        self.namespace
            .as_mut()
            .ok_or(BodyRefusal::MissingActivation)?
            .declarations
            .regions
            .push(FrameRegion {
                body: start..end,
                table_op,
                first_line: i64::from(first_line),
            });
        Ok(class)
    }

    /// Run `emit` in the scope that CPython compiles around a statement with
    /// type parameters. `passed` are the default values that a function hands
    /// to it. The scope is an inline region with its own frame, as a class
    /// body is. That frame's homes share the cells of its locals.
    pub(super) fn in_type_scope<T>(
        &mut self,
        owner: NodeId,
        parameters: &[NodeId],
        passed: &[String],
        position: Position,
        emit: impl FnOnce(&mut Self, &TypeScope) -> Lowered<T>,
    ) -> Lowered<T> {
        if parameters.is_empty() {
            return emit(self, &TypeScope::default());
        }
        let source = self.source;
        let pos = Some(position);
        let plan = source
            .type_parameter_scope(owner)
            .ok_or(BodyRefusal::TypeParameterLayout)?;
        let (input, own) = {
            let context = self
                .namespace
                .as_ref()
                .ok_or(BodyRefusal::MissingActivation)?;
            (context.input, context.input.symbol)
        };
        let symbol = *input
            .code_symbols
            .get(&CodeSite::TypeParameters(self.tree.source_key(owner)))
            .filter(|symbol| !symbol.is_empty() && **symbol != own)
            .ok_or(BodyRefusal::MissingSymbol)?;
        let layout = &plan.code;
        let name = format!("<generic parameters of {}>", plan.name);
        let declaration = CompiledDeclaration {
            first_line: plan.first_line,
            posonly: 0,
            positional: u32::try_from(passed.len()).map_err(|_| BodyRefusal::ParameterLayout)?,
            keyword_only: 0,
            execution: CodeExecutionKind::Direct,
            vararg: false,
            varkw: false,
            future_annotations: source.future_annotations(),
            module_scope: false,
            type_parameters: true,
            nested: source
                .lexical_scopes()
                .symbols()
                .nested_code(layout.frame.id()),
            method: false,
            has_docstring: false,
            name: &name,
            qualname: &self.type_qualname(&name)?,
            filename: input.filename,
            doc: None,
            varnames: &layout.variables,
            code_names: &layout.names,
            freevars: &layout.freevars,
            cellvars: &layout.cellvars,
        }
        .encode()
        .map_err(|_| BodyRefusal::CodeEncoding)?;
        let globals = self.runtime_call(RuntimeFn::GlobalsBuiltin, [], pos);
        let builtins = self.runtime_call(RuntimeFn::ClassBodyBuiltins, [globals.clone()], pos);
        let (code, table_op) = self.namespace_code(symbol, declaration, pos);
        let mut bind = OpIR::new(OpKind::CodeSlotSet);
        bind.args = Some(vec![code.clone(), globals.clone()]);
        bind.s_value = Some(symbol.to_owned());
        self.effect(bind, pos);
        // One landing, as for a class body: it exits only this scope.
        let cleanup = self.label();
        let done = self.label();
        let outer_failure = std::mem::replace(&mut self.exception_label, cleanup);
        self.runtime_call(
            RuntimeFn::ClassFrameEnter,
            [code.clone(), globals, builtins],
            pos,
        );
        let start = self.ops.len();
        let enclosing = self.type_slots.take();
        let result = self
            .bind_type_scope(owner, parameters, passed, layout, position)
            .and_then(|scope| emit(self, &scope));
        self.type_slots = enclosing;
        let end = self.ops.len();
        self.current_line = Some(position.line);
        self.exception_label = outer_failure;
        let result = result?;
        self.exit_class_frame(&code);
        self.class_label(OpKind::Jump, done, false);
        self.class_label(OpKind::Label, cleanup, true);
        self.exit_class_frame(&code);
        self.class_label(OpKind::Jump, outer_failure, true);
        self.class_label(OpKind::Label, done, false);
        self.namespace
            .as_mut()
            .ok_or(BodyRefusal::MissingActivation)?
            .declarations
            .regions
            .push(FrameRegion {
                body: start..end,
                table_op,
                first_line: i64::from(plan.first_line),
            });
        Ok(result)
    }

    /// Create the parameters, and give the entered frame its locals before
    /// any expression of the statement can observe them.
    fn bind_type_scope(
        &mut self,
        owner: NodeId,
        parameters: &[NodeId],
        passed: &[String],
        layout: &CodeNameLayout<'_>,
        position: Position,
    ) -> Lowered<TypeScope> {
        let pos = Some(position);
        let parameters = self.type_parameters(parameters, position)?;
        let generic = if matches!(self.tree.node(owner), Node::ClassDef { .. }) {
            let entries = parameters
                .iter()
                .map(|p| p.value.clone())
                .collect::<Vec<_>>();
            let tuple = self.emit_value(OpKind::TupleNew, entries, pos);
            let parameters = self.runtime_call(RuntimeFn::CellNew, [tuple.clone()], pos);
            let base = self.runtime_call(RuntimeFn::GenericBase, [tuple], pos);
            let base = self.runtime_call(RuntimeFn::CellNew, [base], pos);
            Some(GenericClass { base, parameters })
        } else {
            None
        };
        // One value for each code slot: the locals, the cells that no local
        // shares, and the free variables. A local that the statement reads
        // again passes its cell. An iteration target is unbound.
        let missing = self.value(OpIR::new(OpKind::Missing), None).name;
        let find = |key| parameters.iter().find(|p| p.key == key);
        let mut values = Vec::new();
        for (index, (&key, &name)) in layout
            .frame
            .variables
            .iter()
            .zip(&layout.variables)
            .enumerate()
        {
            values.push(match (passed.get(index), &generic, find(key)) {
                (Some(value), ..) => value.clone(),
                (None, _, Some(parameter)) => parameter.cell.clone(),
                (None, Some(generic), None) if name == molt_discovery::symtable::GENERIC_BASE => {
                    generic.base.clone()
                }
                _ => missing.clone(),
            });
        }
        for (&key, name) in layout.frame.cells.iter().zip(&layout.cellvars) {
            if layout.variables.contains(name) {
                continue;
            }
            values.push(match (&generic, find(key)) {
                (_, Some(parameter)) => parameter.cell.clone(),
                (Some(generic), None) if Some(key) == layout.frame.type_tuple => {
                    generic.parameters.clone()
                }
                _ => return Err(BodyRefusal::MissingCell),
            });
        }
        for &(key, _) in &layout.captures {
            values.push(
                self.capture_cell(key, pos)
                    .ok_or(BodyRefusal::MissingCell)?,
            );
        }
        let published = self.emit_value(OpKind::TupleNew, values.clone(), pos);
        self.runtime_call(RuntimeFn::FrameClassLocalsSet, [published.clone()], pos);
        let symbols = self.source.lexical_scopes().symbols();
        let frame = layout.frame.id();
        self.type_slots = Some(TypeSlots {
            frame,
            variables: layout
                .frame
                .variables
                .iter()
                .map(|&key| symbols.home(frame, key))
                .collect(),
            values,
            published,
        });
        Ok(TypeScope {
            parameters,
            generic,
        })
    }

    /// PEP 709 in a type parameter scope: the iteration targets take their
    /// slots in the scope's frame, each in a fresh cell for this evaluation.
    pub(in crate::source_bodies) fn shadow_type_slots(
        &mut self,
        targets: impl Iterator<Item = BindingId>,
        position: Position,
    ) -> Option<ShadowedTypeSlots> {
        let pos = Some(position);
        let symbols = self.source.lexical_scopes().symbols();
        let current = self.type_slots.as_ref()?;
        let targets: Vec<usize> = targets
            .filter_map(|key| current.slot(symbols, key))
            .collect();
        if targets.is_empty() {
            return None;
        }
        let frame = current.frame;
        let variables = current.variables.clone();
        let mut values = current.values.clone();
        for slot in targets {
            let missing = self.value(OpIR::new(OpKind::Missing), None).name;
            values[slot] = self.runtime_call(RuntimeFn::CellNew, [missing], pos);
        }
        let published = self.emit_value(OpKind::TupleNew, values.clone(), pos);
        let failed = self.label();
        let outer = std::mem::replace(&mut self.exception_label, failed);
        self.runtime_call(RuntimeFn::FrameClassLocalsSet, [published.clone()], pos);
        let prior = self.type_slots.replace(TypeSlots {
            frame,
            variables,
            values,
            published,
        })?;
        Some(ShadowedTypeSlots {
            prior,
            failed,
            outer,
        })
    }

    /// Give the slots back on the normal path and on the unwind path.
    pub(in crate::source_bodies) fn restore_type_slots(
        &mut self,
        shadowed: ShadowedTypeSlots,
        position: Position,
    ) {
        let ShadowedTypeSlots {
            prior,
            failed,
            outer,
        } = shadowed;
        let pos = Some(position);
        self.exception_label = outer;
        let done = self.label();
        self.runtime_call(
            RuntimeFn::FrameClassLocalsSet,
            [prior.published.clone()],
            pos,
        );
        self.class_label(OpKind::Jump, done, false);
        self.class_label(OpKind::Label, failed, true);
        self.unwind_call(RuntimeFn::FrameClassLocalsSet, &prior.published);
        self.class_label(OpKind::Jump, outer, true);
        self.class_label(OpKind::Label, done, false);
        self.type_slots = Some(prior);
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
        self.unwind_call(RuntimeFn::ClassFrameExit, code);
    }

    /// A call that keeps a pending exception, and has no edge of its own.
    fn unwind_call(&mut self, entry: RuntimeFn, argument: &str) {
        let mut call = OpIR::new(OpKind::Call);
        call.s_value = Some(entry.symbol().to_owned());
        call.args = Some(vec![argument.to_owned()]);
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
fn frame_spans(regions: &[FrameRegion], count: usize) -> Vec<(usize, Range<usize>)> {
    let mut incoming = regions.iter().enumerate().peekable();
    let mut active: Vec<(usize, &FrameRegion)> = Vec::new();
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
    mut regions: Vec<FrameRegion>,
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
        let region = |body, table_op| FrameRegion {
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
