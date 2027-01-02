//! Source-owned unsplit generators, coroutines, and async generators.

use super::declaration::{CallableExecutable, CallableFrameContract};
use super::task::{TaskLayout, TaskLocal, TaskLocals};
use super::{BodyRefusal, Emitter, Lowered, NamespaceEmission, Operand, StatementExit};
use crate::source_bodies::ModuleCallableContext;
use molt_codegen_abi::{
    GEN_SEND_OFFSET, GEN_THROW_OFFSET, GENERATOR_RESUME_RETURNED, GeneratorEdgeSlot,
    SEQUENCE_STORAGE_WORD_BYTES,
};
use molt_discovery::closed_world::program::{CallableDefinitionPlan, ProgramSource};
use molt_discovery::{Constant, Node, NodeId, Position};
use molt_ir::compiled_declaration::CodeExecutionKind;
use molt_ir::frame_entry::FRAME_ENTRY_STATEFUL;
use molt_ir::runtime_fn_generated::RuntimeFn;
use molt_ir::tir::op_kinds_generated::ExceptionEdgeKind;
use molt_ir::{ExecutionContextPolicy, FunctionIR, FunctionReturnAbi, OpIR, OpKind};

pub(in crate::source_bodies) struct StatefulFrame {
    closure: Option<i64>,
    free_cells: Vec<molt_discovery::symtable::BindingId>,
    local_cells: Vec<molt_discovery::symtable::BindingId>,
    pub(in crate::source_bodies) lexical_offsets: Vec<i64>,
    kind: CodeExecutionKind,
    next_offset: i64,
}

impl StatefulFrame {
    fn allows_await(&self) -> bool {
        matches!(
            self.kind,
            CodeExecutionKind::Coroutine | CodeExecutionKind::AsyncGenerator
        )
    }

    fn yields(&self) -> bool {
        matches!(
            self.kind,
            CodeExecutionKind::Generator | CodeExecutionKind::AsyncGenerator
        )
    }

    fn reserve_word(&mut self) -> Lowered<u32> {
        let slot = u32::try_from(self.next_offset).map_err(|_| BodyRefusal::IndexOverflow)?;
        self.next_offset += 8;
        Ok(slot)
    }
}

impl<'t> Emitter<'t> {
    pub(super) fn lower_stateful_callable(
        source: &'t ProgramSource,
        plan: &CallableDefinitionPlan<'t>,
        contract: &CallableFrameContract,
        context: ModuleCallableContext<'t>,
        namespace: NamespaceEmission<'t>,
    ) -> Lowered<(CallableExecutable, Vec<super::ImportDependency>)> {
        let tree = source.tree();
        let statements = plan.statements;
        let statements = if statements
            .first()
            .is_some_and(|&id| tree.statement_docstring(id).is_some())
        {
            &statements[1..]
        } else {
            statements
        };
        let filename = namespace.input.filename;
        let constructor = TaskLayout::constructor(contract.execution)?;
        let has_closure = !context.captures.is_empty();
        let first = i64::from(constructor.payload_base_offset());
        let word = SEQUENCE_STORAGE_WORD_BYTES as i64;
        let lexical_start = constructor.required_closure_size(0, has_closure);
        let frame = &plan.code.frame;
        let mut homes: Vec<_> = frame
            .variables
            .iter()
            .copied()
            .zip(plan.code.variables.iter().copied())
            .collect();
        // Task entry takes *args before keyword-only arguments. co_varnames
        // puts it after them. Apply that permutation to identity and display together.
        if let Some(Node::Arguments {
            posonlyargs,
            args,
            vararg: Some(_),
            kwonlyargs,
            ..
        }) = plan.arguments.map(|id| tree.node(id))
        {
            let start = posonlyargs.len() + args.len();
            homes
                .get_mut(start..=start + kwonlyargs.len())
                .ok_or(BodyRefusal::ParameterLayout)?
                .rotate_right(1);
        }
        if !homes
            .iter()
            .take(contract.parameters.len())
            .map(|(_, name)| *name)
            .eq(contract.parameters.iter().map(String::as_str))
        {
            return Err(BodyRefusal::ParameterLayout);
        }
        homes.extend(
            frame
                .cells
                .iter()
                .copied()
                .zip(plan.code.cellvars.iter().copied())
                .filter(|(key, _)| !frame.variables.contains(key)),
        );
        let prepared_iterator = (matches!(tree.node(plan.owner), Node::GeneratorExp { .. })
            && source.target().minor() >= 15)
            .then_some(lexical_start + word);
        let next_offset = constructor.required_closure_size(
            homes.len() + usize::from(prepared_iterator.is_some()),
            has_closure,
        );
        let lexical_offsets: Vec<i64> = (lexical_start..next_offset)
            .step_by(SEQUENCE_STORAGE_WORD_BYTES)
            .filter(|&offset| Some(offset) != prepared_iterator)
            .collect();
        let task_locals = homes
            .iter()
            .zip(&lexical_offsets)
            .map(|(&(key, name), &offset)| TaskLocal {
                name: name.to_owned(),
                offset: offset as u64,
                cell: frame
                    .cells
                    .iter()
                    .position(|&cell| cell == key)
                    .map(|i| i as u32),
            })
            .collect();
        let slots = homes
            .iter()
            .enumerate()
            .map(|(index, &(key, _))| {
                source
                    .lexical_scopes()
                    .symbols()
                    .home(frame.id(), key)
                    .map(|home| (home, index))
            })
            .collect::<Option<_>>()
            .ok_or(BodyRefusal::TaskSlot)?;
        let mut emit = Self::new(
            source,
            context.module,
            context.global_layout,
            slots,
            context.imports,
        );
        emit.frame = Some(frame.id());
        emit.mapping = crate::source_bodies::MappingFact::Absent;
        emit.namespace = Some(namespace);
        emit.reserved_code_symbols = Some(context.reserved_code_symbols);
        emit.callable_scope = Some((context.scopes, context.scope));
        // Task expressions read the globals captured by this activation.
        let mut enter = OpIR::new(OpKind::TraceEnterSlot);
        enter.s_value = Some(contract.symbol.clone());
        enter.value = Some(FRAME_ENTRY_STATEFUL);
        emit.push(enter, None);
        emit.check(super::NO_FRAME_FAILURE);
        // ActivationExceptionScope owns the baseline for the entire activation.
        // Re-entering it at every poll would pin any suspended except level.
        emit.stateful = Some(StatefulFrame {
            closure: has_closure.then_some(first),
            free_cells: plan.code.captures.iter().map(|(key, _)| *key).collect(),
            local_cells: frame.cells.clone(),
            lexical_offsets,
            kind: contract.execution,
            next_offset,
        });
        let dispatch = emit.ops.len();
        emit.effect(OpIR::new(OpKind::StateSwitch), None);
        emit.runtime_call(RuntimeFn::FrameLocalsBegin, [], None);
        // A pre-start locals proxy can already have written a body binding.
        // Publish in the order the frame descriptor records, after loading
        // that current value. Resumptions jump over this prologue.
        for key in &frame.cells {
            let slot = *emit
                .slots
                .get(&emit.home(*key).ok_or(BodyRefusal::TaskSlot)?)
                .ok_or(BodyRefusal::TaskSlot)?;
            let offset = emit
                .stateful
                .as_ref()
                .expect("stateful frame")
                .lexical_offsets[slot];
            let initial = emit.task_value(offset, None).name;
            let cell = emit.runtime_call(RuntimeFn::CellNew, [initial], None);
            let address = emit.int(offset);
            emit.runtime_call(RuntimeFn::FrameCellPublish, [address, cell], None);
            emit.mark_cell(slot);
        }
        for (index, &(key, _)) in plan.code.captures.iter().enumerate() {
            if let Some(shadow) = frame.shadowed_capture(key) {
                emit.rebound_cells.push((
                    key,
                    shadow,
                    crate::source_bodies::ReboundCell::Task {
                        closure: first,
                        index,
                        arity: plan.code.captures.len(),
                    },
                ));
            }
        }
        if let Node::GeneratorExp { elt, generators } = tree.node(plan.owner) {
            emit.generate_expression(
                generators,
                *elt,
                plan.position,
                prepared_iterator.unwrap_or(lexical_start),
            )?;
        }
        let checkpoint = emit.refusal_count();
        let exit = emit.callable_suite(statements)?;
        if let Node::Lambda { body, .. } = tree.node(plan.owner) {
            let result = emit.expression(*body)?;
            emit.exit(result, tree.position(*body))?;
        } else if exit == StatementExit::Normal {
            let pos = plan.statements.last().and_then(|&id| tree.position(id));
            let none = emit.literal(&Constant::None, pos);
            emit.exit(none, pos)?;
        }
        if emit.failure_since(checkpoint).is_some() {
            return Err(BodyRefusal::ActivationDependency);
        }
        let frame = emit.stateful.take().expect("stateful lexical frame");
        emit.ops[dispatch].op.value = Some(frame.next_offset);
        for label in [super::SOURCE_FAILURE, super::NO_FRAME_FAILURE] {
            let mut landing = OpIR::new(OpKind::Label);
            landing.value = Some(label);
            landing.cold_mut().exception_source = Some(ExceptionEdgeKind::Unwind);
            emit.push(landing, None);
            let mut leave = OpIR::new(OpKind::TraceExit);
            leave.cold_mut().exception_source = Some(ExceptionEdgeKind::Unwind);
            emit.push(leave, None);
            let mut failed = OpIR::new(OpKind::RetVoid);
            failed.unwind = true;
            failed.cold_mut().exception_source = Some(ExceptionEdgeKind::Unwind);
            emit.push(failed, None);
        }
        let regions = std::mem::take(
            &mut emit
                .namespace
                .take()
                .expect("stateful body namespace")
                .declarations
                .regions,
        );
        let (ops, line_table) =
            super::class::publish_locations(emit.ops, regions, |_, locations| {
                locations.code_table(i64::from(contract.first_line))
            });
        let body = FunctionIR {
            name: contract.symbol.clone(),
            module: context.module.map(str::to_owned),
            source_file: Some(filename.to_owned()),
            return_abi: FunctionReturnAbi::Value,
            execution_context: ExecutionContextPolicy::Local,
            frame_locals_exposed: contract.frame_locals_exposed,
            param_types: Some(vec!["i64".into()]),
            params: vec!["self".into()],
            ops,
            ..FunctionIR::default()
        };
        let executable = CallableExecutable {
            body,
            line_table,
            task_locals: Some(TaskLocals {
                slots: task_locals,
                prepared_iterator,
            }),
        };
        Ok((executable, emit.used_module_imports))
    }

    pub(in crate::source_bodies) fn prepare_stateful_return(&mut self) {
        let Some(frame) = &self.stateful else { return };
        if frame.yields() {
            let mut complete = OpIR::new(OpKind::StateSet);
            complete.value = Some(GENERATOR_RESUME_RETURNED);
            self.push(complete, None);
        }
    }

    pub(in crate::source_bodies) fn task_value(
        &mut self,
        offset: i64,
        pos: Option<Position>,
    ) -> Operand {
        let mut load = OpIR::new(OpKind::ClosureLoad);
        load.value = Some(offset);
        load.args = Some(vec!["self".into()]);
        self.value(load, pos)
    }

    pub(in crate::source_bodies) fn load_task_local(
        &mut self,
        name: &str,
        offset: i64,
        pos: Option<Position>,
    ) -> Operand {
        let value = self.task_value(offset, pos);
        // A suspended body does not use the binding facts of its homes, so
        // each read checks. A fresh body-local slot begins as the missing value.
        self.check_local(&value, name, pos);
        value
    }

    pub(in crate::source_bodies) fn task_cell(
        &mut self,
        key: molt_discovery::symtable::BindingId,
        pos: Option<Position>,
    ) -> Option<String> {
        let frame = self.stateful.as_ref()?;
        if frame.local_cells.contains(&key) {
            let offset = frame.lexical_offsets[*self.slots.get(&self.home(key)?)?];
            return Some(self.task_value(offset, pos).name);
        }
        let offset = frame.closure?;
        let index = frame.free_cells.iter().position(|&cell| cell == key)?;
        let closure = self.task_value(offset, pos).name;
        let index = self.int(index as i64);
        let cell = self.runtime_call(RuntimeFn::ClosureCell, [closure, index], pos);
        Some(cell)
    }

    pub(in crate::source_bodies) fn store_task_word(
        &mut self,
        offset: i64,
        value: String,
        pos: Option<Position>,
    ) {
        let mut store = OpIR::new(OpKind::ClosureStore);
        store.value = Some(offset);
        store.args = Some(vec!["self".into(), value]);
        self.effect(store, pos);
    }

    pub(in crate::source_bodies) fn yield_task(
        &mut self,
        value: Option<NodeId>,
        pos: Option<Position>,
    ) -> Lowered<Operand> {
        if !self.stateful.as_ref().is_some_and(StatefulFrame::yields) {
            return Err(BodyRefusal::ExecutionKind);
        }
        let value = match value {
            Some(value) => self.expression(value)?,
            None => self.literal(&Constant::None, pos),
        };
        self.suspend_yield(value.name, pos);
        // Throw takes precedence over send. The transport load owns its
        // result while clearing the persistent producer slot.
        let throw_offset = GEN_THROW_OFFSET as i64;
        let thrown = self.task_value(throw_offset, pos).name;
        let none = self.literal(&Constant::None, pos).name;
        let has_throw = self.emit_value(OpKind::IsNot, [thrown.clone(), none.clone()], pos);
        let mut branch = OpIR::new(OpKind::If);
        branch.args = Some(vec![has_throw]);
        branch.type_hint =
            crate::source_bodies::kind_hint(molt_discovery::facts::result::Kind::Bool);
        self.push(branch, pos);
        self.store_task_word(throw_offset, none.clone(), pos);
        self.raise_origin(thrown, pos);
        self.push(OpIR::new(OpKind::EndIf), pos);

        let send_offset = GEN_SEND_OFFSET as i64;
        let sent = self.task_value(send_offset, pos);
        self.store_task_word(send_offset, none, pos);
        Ok(sent)
    }

    fn suspend_yield(&mut self, value: String, pos: Option<Position>) {
        let resume = self.label();
        let mut suspend = OpIR::new(OpKind::StateYield);
        suspend.args = Some(vec![value]);
        suspend.value = Some(resume);
        self.push(suspend, pos);
        let mut entry = OpIR::new(OpKind::StateLabel);
        entry.value = Some(resume);
        self.push(entry, pos);
        self.resume_regions(pos);
    }

    pub(in crate::source_bodies) fn delegate_task(
        &mut self,
        value: NodeId,
        position: Position,
    ) -> Lowered<Operand> {
        if !self
            .stateful
            .as_ref()
            .is_some_and(|f| f.kind == CodeExecutionKind::Generator)
        {
            return Err(BodyRefusal::ExecutionKind);
        }
        let iterator = self.acquire_iterator(value, false, position)?;
        let pos = Some(position);
        let generator = self.emit_value(OpKind::IsGenerator, [iterator.clone()], pos);
        let cursor = self.temp();
        let first = self.emit_value(OpKind::IterNext, [iterator.clone()], pos);
        self.store_task_cursor(&cursor, first);
        self.push(OpIR::new(OpKind::LoopStart), pos);
        let mut read = OpIR::new(OpKind::LoadVar);
        read.var = Some(cursor.clone());
        let pair = self.value(read, pos).name;
        let one = self.int(1);
        let done = self.iteration_result(&pair, one, pos);
        let mut stop = OpIR::new(OpKind::LoopBreakIfTrue);
        stop.args = Some(vec![done]);
        stop.type_hint = crate::source_bodies::kind_hint(molt_discovery::facts::result::Kind::Bool);
        self.push(stop, pos);
        let zero = self.int(0);
        let item = self.iteration_result(&pair, zero, pos);

        // gi_yieldfrom exposes the delegate only while the activation is
        // suspended. Clear it before any resumed callback or exceptional edge.
        self.store_task_word(
            GeneratorEdgeSlot::YieldFrom.byte_offset() as i64,
            iterator.clone(),
            pos,
        );
        self.suspend_yield(item, pos);
        let none = self.literal(&Constant::None, pos).name;
        self.store_task_word(
            GeneratorEdgeSlot::YieldFrom.byte_offset() as i64,
            none.clone(),
            pos,
        );
        let thrown = self.task_value(GEN_THROW_OFFSET as i64, pos).name;
        let pending = self.emit_value(OpKind::IsNot, [thrown.clone(), none.clone()], pos);
        self.begin_if(pending, pos);
        self.store_task_word(GEN_THROW_OFFSET as i64, none.clone(), pos);
        let step = self.runtime_call(RuntimeFn::IteratorThrow, [iterator.clone(), thrown], pos);
        self.store_task_cursor(&cursor, step);
        self.push(OpIR::new(OpKind::Else), pos);
        let sent = self.task_value(GEN_SEND_OFFSET as i64, pos).name;
        self.store_task_word(GEN_SEND_OFFSET as i64, none.clone(), pos);
        let advance = self.emit_value(OpKind::Is, [sent.clone(), none], pos);
        self.begin_if(advance, pos);
        let step = self.emit_value(OpKind::IterNext, [iterator.clone()], pos);
        self.store_task_cursor(&cursor, step);
        self.push(OpIR::new(OpKind::Else), pos);
        self.begin_if(generator, pos);
        let step = self.emit_value(OpKind::GenSend, [iterator.clone(), sent.clone()], pos);
        self.store_task_cursor(&cursor, step);
        self.push(OpIR::new(OpKind::Else), pos);
        let step = self.runtime_call(RuntimeFn::IteratorSend, [iterator, sent], pos);
        self.store_task_cursor(&cursor, step);
        for _ in 0..3 {
            self.push(OpIR::new(OpKind::EndIf), pos);
        }
        self.push(OpIR::new(OpKind::LoopContinue), pos);
        self.push(OpIR::new(OpKind::LoopEnd), pos);
        let mut read = OpIR::new(OpKind::LoadVar);
        read.var = Some(cursor);
        let exhausted = self.value(read, pos).name;
        let zero = self.int(0);
        Ok(Operand::owned(self.iteration_result(&exhausted, zero, pos)))
    }

    pub(in crate::source_bodies) fn await_task(
        &mut self,
        value: NodeId,
        pos: Option<Position>,
    ) -> Lowered<Operand> {
        let inner = self.expression(value)?;
        self.await_operand(inner, pos)
    }

    // StopAsyncIteration is local to acquiring and polling __anext__. A
    // target store, filter or user suite throwing it must still propagate.
    pub(in crate::source_bodies) fn await_iteration(
        &mut self,
        iterator: &str,
        position: Position,
    ) -> Lowered<String> {
        use molt_codegen_abi::exception_layout::BuiltinExc;
        let pos = Some(position);
        let (failed, ready) = (self.label(), self.label());
        let outer = self.enter_lazy_try(failed, pos);
        let next = self.emit_value(OpKind::Anext, [iterator.to_owned()], pos);
        let value = self.await_operand(Operand::owned(next), pos)?;
        self.regions.pop();
        self.exception_label = outer;
        self.emit_label(OpKind::TryEnd, failed, pos);
        self.emit_label(OpKind::Jump, ready, pos);
        self.emit_label(OpKind::Label, failed, pos);
        self.emit_label(OpKind::TryEnd, failed, pos);
        self.push(OpIR::new(OpKind::ExceptionPush), pos);
        let error = self.value(OpIR::new(OpKind::ExceptionLastPending), pos);
        let mut check = OpIR::new(OpKind::ExceptionMatchBuiltin);
        check.args = Some(vec![error.name]);
        check.value = Some(i64::from(BuiltinExc::StopAsyncIteration as u16));
        let done = self.temp();
        check.out = Some(done.clone());
        self.push(check, pos);
        self.begin_if(done.clone(), pos);
        self.push(OpIR::new(OpKind::ExceptionClear), pos);
        self.push(OpIR::new(OpKind::EndIf), pos);
        self.push(OpIR::new(OpKind::ExceptionPop), pos);
        self.forward_exception(outer, pos);
        let mut exhausted = OpIR::new(OpKind::LoopBreakIfTrue);
        exhausted.args = Some(vec![done]);
        exhausted.type_hint =
            crate::source_bodies::kind_hint(molt_discovery::facts::result::Kind::Bool);
        self.push(exhausted, pos);
        self.emit_label(OpKind::Jump, outer, pos);
        self.emit_label(OpKind::Label, ready, pos);
        Ok(value.name)
    }

    pub(in crate::source_bodies) fn await_operand(
        &mut self,
        inner: Operand,
        pos: Option<Position>,
    ) -> Lowered<Operand> {
        if !self
            .stateful
            .as_ref()
            .is_some_and(StatefulFrame::allows_await)
        {
            return Err(BodyRefusal::ExecutionKind);
        }
        let awaited = self.runtime_call(RuntimeFn::GetAwaitable, [inner.name], pos);
        let slot = self
            .stateful
            .as_mut()
            .ok_or(BodyRefusal::ExecutionKind)?
            .reserve_word()?;
        let (pending, poll, ready) = (self.label(), self.label(), self.label());
        let cursor = self.temp();
        self.store_task_cursor(&cursor, awaited);
        let mut jump = OpIR::new(OpKind::Jump);
        jump.value = Some(poll);
        self.push(jump, None);
        let mut resume = OpIR::new(OpKind::StateLabel);
        resume.value = Some(pending);
        self.push(resume, None);
        self.resume_regions(pos);
        // This slot belongs to the state above. Retain its word before
        // clearing the persistent owner, without starting an exception edge
        // before this resumed invocation reaches the await transition.
        let saved = self.temp();
        let mut load = OpIR::new(OpKind::ClosureLoad);
        load.value = Some(i64::from(slot));
        load.args = Some(vec!["self".into()]);
        load.out = Some(saved.clone());
        self.push(load, None);
        let none = self.value(OpIR::new(OpKind::ConstNone), None).name;
        let mut clear = OpIR::new(OpKind::ClosureStore);
        clear.value = Some(i64::from(slot));
        clear.args = Some(vec!["self".into(), none]);
        self.push(clear, None);
        self.store_task_cursor(&cursor, saved);
        let mut entry = OpIR::new(OpKind::Label);
        entry.value = Some(poll);
        self.push(entry, None);
        let awaiter = self.temp();
        let mut reload = OpIR::new(OpKind::LoadVar);
        reload.var = Some(cursor);
        reload.out = Some(awaiter.clone());
        self.push(reload, pos);
        let state = self.int(pending);
        let mut transition = OpIR::new(OpKind::StateTransition);
        transition.value = Some(ready);
        transition.args = Some(vec![awaiter.clone(), state]);
        transition.cold_mut().await_slot = Some(slot);
        transition.cold_mut().exception_source = Some(ExceptionEdgeKind::Origin);
        let result = self.value(transition, pos);
        // The error edge captures the await origin before cleanup can run.
        // The ready path releases the invocation's acquired awaiter here.
        self.check(self.exception_label);
        let mut drop_awaiter = OpIR::new(OpKind::CustodyEnd);
        drop_awaiter.args = Some(vec![awaiter]);
        self.push(drop_awaiter, pos);
        self.check(self.exception_label);
        Ok(result)
    }

    fn store_task_cursor(&mut self, cursor: &str, value: String) {
        let mut store = OpIR::new(OpKind::StoreVar);
        store.var = Some(cursor.to_owned());
        store.args = Some(vec![value]);
        self.push(store, None);
    }
}
