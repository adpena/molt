//! Source-owned unsplit generators, coroutines, and async generators.

use super::declaration::{CallableExecutable, CallableFrameContract};
use super::task::{TaskLayout, TaskLocal};
use super::{
    BodyRefusal, Emitter, FrameLocations, Lowered, Operand, StatementExit, located_operations,
};
use crate::source_bodies::ModuleCallableContext;
use molt_codegen_abi::exception_layout::BuiltinExc;
use molt_codegen_abi::{
    GEN_SEND_OFFSET, GEN_THROW_OFFSET, GENERATOR_CONTROL_BYTES, GENERATOR_RESUME_RETURNED,
};
use molt_discovery::closed_world::program::{CallableStatementPlan, ProgramSource};
use molt_discovery::{Constant, NodeId, Position};
use molt_ir::compiled_declaration::CodeExecutionKind;
use molt_ir::frame_entry::FRAME_ENTRY_STATEFUL;
use molt_ir::runtime_fn_generated::RuntimeFn;
use molt_ir::tir::op_kinds_generated::ExceptionEdgeKind;
use molt_ir::{ExecutionContextPolicy, FunctionIR, FunctionReturnAbi, OpIR, OpKind};

pub(in crate::source_bodies) struct StatefulFrame<'t> {
    closure: Option<i64>,
    free_cells: Vec<&'t str>,
    pub(in crate::source_bodies) lexical_offsets: Vec<i64>,
    kind: CodeExecutionKind,
    exception_stack: String,
    exception_depth: String,
    protected: Vec<i64>,
    in_cleanup: bool,
    next_offset: i64,
    next_label: i64,
}

impl StatefulFrame<'_> {
    pub(in crate::source_bodies) fn protected(&self) -> bool {
        !self.protected.is_empty()
    }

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

    fn label(&mut self) -> i64 {
        let label = self.next_label;
        self.next_label += 1;
        label
    }

    fn await_site(&mut self) -> Lowered<(u32, i64, i64, i64)> {
        let slot = u32::try_from(self.next_offset).map_err(|_| BodyRefusal::DeclarationLayout)?;
        self.next_offset += 8;
        Ok((slot, self.label(), self.label(), self.label()))
    }
}

impl<'t> Emitter<'t> {
    pub(super) fn lower_stateful_callable(
        source: &'t ProgramSource,
        plan: &CallableStatementPlan<'t>,
        contract: &CallableFrameContract,
        context: ModuleCallableContext<'t>,
        filename: &str,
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
        if !plan.code.cellvars.is_empty() {
            return Err(BodyRefusal::StatefulCells);
        }
        let constructor = TaskLayout::constructor(contract.execution)?;
        let first = i64::from(constructor.payload_base_offset(GENERATOR_CONTROL_BYTES));
        let lexical_start = first + i64::from(context.class_free) * 8;
        let local_names = contract
            .parameters
            .iter()
            .map(String::as_str)
            .chain(plan.code.variables.iter().copied().filter(|name| {
                !contract
                    .parameters
                    .iter()
                    .any(|parameter| parameter.as_str() == *name)
            }))
            .collect::<Vec<_>>();
        let next_offset = constructor.required_closure_size(
            local_names.len(),
            context.class_free,
            GENERATOR_CONTROL_BYTES,
        );
        let lexical_offsets: Vec<i64> = (lexical_start..next_offset).step_by(8).collect();
        let task_locals = local_names
            .iter()
            .zip(&lexical_offsets)
            .map(|(&name, &offset)| TaskLocal {
                name: name.to_owned(),
                offset: offset as u64,
                cell: None,
            })
            .collect();
        let slots = local_names
            .into_iter()
            .enumerate()
            .map(|(index, name)| (name.to_owned(), index))
            .collect();
        let mut emit = Self::new(tree, slots);
        emit.callable_scope = Some((context.scopes, context.scope));
        emit.module_imports = Some(context.imports);
        // Task expressions read the globals captured by this activation.
        let mut enter = OpIR::new(OpKind::TraceEnterSlot);
        enter.s_value = Some(contract.symbol.clone());
        enter.value = Some(FRAME_ENTRY_STATEFUL);
        emit.push(enter, None);
        emit.check(super::NO_FRAME_FAILURE);
        let mut own_context = |kind| {
            let name = emit.temp();
            let mut operation = OpIR::new(kind);
            operation.out = Some(name.clone());
            emit.push(operation, None);
            name
        };
        let exception_stack = own_context(OpKind::ExceptionStackEnter);
        let exception_depth = own_context(OpKind::ExceptionStackDepth);
        emit.stateful = Some(StatefulFrame {
            closure: context.class_free.then_some(first),
            free_cells: plan.code.freevars.clone(),
            lexical_offsets,
            kind: contract.execution,
            exception_stack,
            exception_depth,
            protected: Vec::new(),
            in_cleanup: false,
            next_offset,
            next_label: 3,
        });
        let dispatch = emit.ops.len();
        emit.effect(OpIR::new(OpKind::StateSwitch), None);
        emit.runtime_call(RuntimeFn::FrameLocalsBegin, [], None);
        let len = statements.len();
        let mut exit = StatementExit::Normal;
        for (index, &statement) in statements.iter().enumerate() {
            exit = emit.statement(statement)?;
            if exit != StatementExit::Normal {
                if index != len - 1 {
                    // An unreachable suffix still contributes code metadata.
                    return Err(BodyRefusal::Statement);
                }
                break;
            }
        }
        if exit == StatementExit::Normal {
            let pos = plan.statements.last().and_then(|&id| tree.position(id));
            let none = emit.literal(&Constant::None, pos)?;
            emit.exit(none, pos);
        }
        let frame = emit.stateful.take().expect("stateful lexical frame");
        emit.ops[dispatch].op.value = Some(frame.next_offset);
        for label in [super::SOURCE_FAILURE, super::NO_FRAME_FAILURE] {
            let mut landing = OpIR::new(OpKind::Label);
            landing.value = Some(label);
            landing.cold_mut().exception_source = Some(ExceptionEdgeKind::Unwind);
            emit.push(landing, None);
            if label == super::SOURCE_FAILURE {
                emit.restore_task_exceptions(&frame.exception_stack, &frame.exception_depth, true);
            }
            let mut leave = OpIR::new(OpKind::TraceExit);
            leave.cold_mut().exception_source = Some(ExceptionEdgeKind::Unwind);
            emit.push(leave, None);
            let mut failed = OpIR::new(OpKind::RetVoid);
            failed.unwind = true;
            failed.cold_mut().exception_source = Some(ExceptionEdgeKind::Unwind);
            emit.push(failed, None);
        }
        let mut locations = FrameLocations::from_body(&emit.ops);
        let line_table = locations.code_table(i64::from(contract.first_line));
        let ops = located_operations(emit.ops, &mut locations);
        let body = FunctionIR {
            name: contract.symbol.clone(),
            module: Some(context.module.to_owned()),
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
            task_locals: Some(task_locals),
        };
        contract.bind(&executable, context.module, filename)?;
        Ok((executable, emit.used_module_imports))
    }

    pub(in crate::source_bodies) fn prepare_stateful_return(&mut self) {
        let Some(frame) = &self.stateful else { return };
        let (stack, depth, yields) = (
            frame.exception_stack.clone(),
            frame.exception_depth.clone(),
            frame.yields(),
        );
        self.restore_task_exceptions(&stack, &depth, false);
        if yields {
            let mut complete = OpIR::new(OpKind::StateSet);
            complete.value = Some(GENERATOR_RESUME_RETURNED);
            self.push(complete, None);
        }
    }

    fn restore_task_exceptions(&mut self, stack: &str, depth: &str, unwind: bool) {
        let mut restore = OpIR::new(OpKind::ExceptionStackSetDepth);
        restore.args = Some(vec![depth.to_owned()]);
        if unwind {
            restore.cold_mut().exception_source = Some(ExceptionEdgeKind::Unwind);
            self.push(restore, None);
        } else {
            self.push(restore, None);
            self.check(self.exception_label);
        }
        let mut leave = OpIR::new(OpKind::ExceptionStackExit);
        leave.args = Some(vec![stack.to_owned()]);
        self.push(leave, None);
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
        // A callback with a frame proxy can unbind even a parameter that was
        // live at entry. A fresh body-local slot begins as the missing value.
        self.check_task_binding(
            &value,
            BuiltinExc::UnboundLocalError,
            &format!(
                "cannot access local variable '{name}' where it is not associated with a value"
            ),
            pos,
        );
        value
    }

    pub(in crate::source_bodies) fn load_task_free(
        &mut self,
        name: &str,
        pos: Option<Position>,
    ) -> Option<Operand> {
        let frame = self.stateful.as_ref()?;
        let offset = frame.closure?;
        let index = frame.free_cells.iter().position(|&cell| cell == name)?;
        let closure = self.task_value(offset, pos).name;
        let index = self.int(index as i64);
        let cell = self.runtime_call(RuntimeFn::ClosureCell, [closure, index], pos);
        let value = Operand {
            name: self.runtime_call(RuntimeFn::CellGet, [cell], pos),
            home: None,
        };
        self.check_task_binding(
            &value,
            BuiltinExc::NameError,
            &format!(
                "cannot access free variable '{name}' where it is not associated with a value in enclosing scope"
            ),
            pos,
        );
        Some(value)
    }

    fn check_task_binding(
        &mut self,
        value: &Operand,
        kind: BuiltinExc,
        message: &str,
        pos: Option<Position>,
    ) {
        let missing = self.value(OpIR::new(OpKind::Missing), pos).name;
        let is_missing = self.emit_value(OpKind::Is, [value.name.clone(), missing], pos);
        self.emit_task_if(is_missing, pos);
        self.raise_task_builtin(kind, message, pos);
        self.push(OpIR::new(OpKind::EndIf), pos);
    }

    fn raise_task_builtin(&mut self, kind: BuiltinExc, message: &str, pos: Option<Position>) {
        let message = self.string(message);
        let mut error = OpIR::new(OpKind::ExceptionNewBuiltinOne);
        error.value = Some(i64::from(kind as u16));
        error.s_value = Some(kind.name().to_owned());
        error.args = Some(vec![message]);
        let error = self.value(error, pos).name;
        self.check(self.exception_label);
        self.raise_in_task(error, pos);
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

    pub(in crate::source_bodies) fn raise_in_task(&mut self, value: String, pos: Option<Position>) {
        self.runtime_call(RuntimeFn::ExceptionTracePrepend, [value.clone()], pos);
        let mut raise = OpIR::new(OpKind::Raise);
        raise.args = Some(vec![value]);
        self.push(raise, pos);
        self.forward_task_exception(self.exception_label, pos);
        self.emit_task_label(OpKind::Jump, self.exception_label, pos);
    }

    pub(in crate::source_bodies) fn yield_task(
        &mut self,
        value: Option<NodeId>,
        pos: Option<Position>,
    ) -> Lowered<Operand> {
        if !self.stateful.as_ref().is_some_and(StatefulFrame::yields) {
            return Err(BodyRefusal::ExecutionKind);
        }
        self.check_task_suspension()?;
        let value = match value {
            Some(value) => self.expression(value)?,
            None => self.literal(&Constant::None, pos)?,
        };
        let resume = self.stateful.as_mut().expect("yield frame").label();
        let mut suspend = OpIR::new(OpKind::StateYield);
        suspend.args = Some(vec![value.name]);
        suspend.value = Some(resume);
        self.push(suspend, pos);
        let mut entry = OpIR::new(OpKind::StateLabel);
        entry.value = Some(resume);
        self.push(entry, pos);
        let open = self
            .stateful
            .as_ref()
            .expect("yield frame")
            .protected
            .clone();
        for handler in open {
            self.emit_lazy_task_region(handler, pos);
        }

        // Throw takes precedence over send. The transport load owns its
        // result while clearing the persistent producer slot.
        let throw_offset = GEN_THROW_OFFSET as i64;
        let thrown = self.task_value(throw_offset, pos).name;
        let none = self.literal(&Constant::None, pos)?.name;
        let has_throw = self.emit_value(OpKind::IsNot, [thrown.clone(), none.clone()], pos);
        let mut branch = OpIR::new(OpKind::If);
        branch.args = Some(vec![has_throw]);
        branch.type_hint = Some("bool".into());
        self.push(branch, pos);
        self.store_task_word(throw_offset, none.clone(), pos);
        self.raise_in_task(thrown, pos);
        self.push(OpIR::new(OpKind::EndIf), pos);

        let send_offset = GEN_SEND_OFFSET as i64;
        let sent = self.task_value(send_offset, pos);
        self.store_task_word(send_offset, none, pos);
        Ok(sent)
    }

    pub(in crate::source_bodies) fn task_for(
        &mut self,
        target: NodeId,
        iter: NodeId,
        body: &[NodeId],
        orelse: &[NodeId],
        pos: Position,
    ) -> Lowered<StatementExit> {
        let name = self.assignment_name(target)?;
        let iterable = self.expression(iter)?;
        let iterator = self.emit_value(OpKind::Iter, [iterable.name], Some(pos));
        let none = self.literal(&Constant::None, Some(pos))?.name;
        let no_iterator = self.emit_value(OpKind::Is, [iterator.clone(), none], Some(pos));
        let mut branch = OpIR::new(OpKind::If);
        branch.args = Some(vec![no_iterator]);
        branch.type_hint = Some("bool".into());
        self.push(branch, Some(pos));
        self.raise_task_builtin(BuiltinExc::TypeError, "object is not iterable", Some(pos));
        self.push(OpIR::new(OpKind::EndIf), Some(pos));

        let item = self.int(0);
        let done = self.int(1);
        self.push(OpIR::new(OpKind::LoopStart), Some(pos));
        let pair = self.emit_value(OpKind::IterNext, [iterator], Some(pos));
        let done = self.task_iteration_result(&pair, done, Some(pos));
        let mut exhausted = OpIR::new(OpKind::LoopBreakIfTrue);
        exhausted.args = Some(vec![done]);
        exhausted.type_hint = Some("bool".into());
        self.push(exhausted, Some(pos));
        let value = self.task_iteration_result(&pair, item, Some(pos));
        self.store_callable_local(name, value, self.tree.position(target).unwrap_or(pos))?;
        self.finish_task_loop(body, orelse, pos)
    }

    fn task_iteration_result(
        &mut self,
        pair: &str,
        index: String,
        pos: Option<Position>,
    ) -> String {
        let mut op = OpIR::new(OpKind::Index);
        op.args = Some(vec![pair.to_owned(), index]);
        op.cold_mut().container_type = Some("tuple".into());
        self.value(op, pos).name
    }

    pub(in crate::source_bodies) fn task_while(
        &mut self,
        test: NodeId,
        body: &[NodeId],
        orelse: &[NodeId],
        pos: Position,
    ) -> Lowered<StatementExit> {
        self.push(OpIR::new(OpKind::LoopStart), Some(pos));
        let keep_going = self.condition(test)?;
        let mut done = OpIR::new(OpKind::LoopBreakIfFalse);
        done.args = Some(vec![keep_going.name]);
        done.type_hint = Some("bool".into());
        self.push(done, Some(pos));
        self.finish_task_loop(body, orelse, pos)
    }

    fn finish_task_loop(
        &mut self,
        body: &[NodeId],
        orelse: &[NodeId],
        pos: Position,
    ) -> Lowered<StatementExit> {
        if self.branch(body, pos, &mut Self::statement)? == StatementExit::Normal {
            self.push(OpIR::new(OpKind::LoopContinue), Some(pos));
        }
        self.push(OpIR::new(OpKind::LoopEnd), Some(pos));
        self.branch(orelse, pos, &mut Self::statement)
    }

    pub(in crate::source_bodies) fn task_try_finally(
        &mut self,
        body: &[NodeId],
        cleanup: &[NodeId],
        pos: Position,
    ) -> Lowered<StatementExit> {
        let frame = self.stateful.as_mut().expect("protected task frame");
        let (unwind, normal) = (frame.label(), frame.label());
        let outer = self.exception_label;
        let body_exit = self.protected_task_body(unwind, body, pos)?;
        if body_exit == StatementExit::Normal {
            self.emit_task_label(OpKind::TryEnd, unwind, Some(pos));
            self.emit_task_label(OpKind::Jump, normal, Some(pos));
        }

        self.emit_task_label(OpKind::Label, unwind, Some(pos));
        self.emit_task_label(OpKind::TryEnd, unwind, Some(pos));
        self.push(OpIR::new(OpKind::ExceptionPush), Some(pos));
        let original = self.task_finally_pending(Some(pos));
        let mut context = OpIR::new(OpKind::ExceptionContextSet);
        context.args = Some(vec![original.clone()]);
        context.cold_mut().exception_source = Some(ExceptionEdgeKind::Unwind);
        self.push(context, Some(pos));
        self.push(OpIR::new(OpKind::ExceptionClear), Some(pos));
        self.current_line = None;
        self.task_cleanup_body(cleanup, pos)?;
        let replacement = self.task_finally_pending(Some(pos));
        let none = self.literal(&Constant::None, Some(pos))?.name;
        let has_replacement =
            self.emit_value(OpKind::IsNot, [replacement.clone(), none], Some(pos));
        self.emit_task_if(has_replacement, Some(pos));
        let distinct = self.emit_value(
            OpKind::IsNot,
            [replacement.clone(), original.clone()],
            Some(pos),
        );
        self.emit_task_if(distinct, Some(pos));
        let mut chain = OpIR::new(OpKind::SetAttrGenericObj);
        chain.args = Some(vec![replacement.clone(), original.clone()]);
        chain.s_value = Some("__context__".to_owned());
        // The failing cleanup exception is already pending. The lexical
        // cleanup below owns its forwarding and handler-level release.
        self.push(chain, Some(pos));
        self.push(OpIR::new(OpKind::EndIf), Some(pos));
        self.set_task_pending(replacement, Some(pos));
        self.push(OpIR::new(OpKind::Else), Some(pos));
        self.set_task_pending(original, Some(pos));
        self.push(OpIR::new(OpKind::EndIf), Some(pos));
        self.push(OpIR::new(OpKind::ExceptionPop), Some(pos));
        self.forward_task_exception(outer, Some(pos));
        self.emit_task_label(OpKind::Jump, outer, Some(pos));

        self.emit_task_label(OpKind::Label, normal, Some(pos));
        self.current_line = None;
        self.task_cleanup_body(cleanup, pos)?;
        self.forward_task_exception(outer, Some(pos));
        self.current_line = None;
        Ok(StatementExit::Normal)
    }

    fn task_cleanup_body(&mut self, cleanup: &[NodeId], pos: Position) -> Lowered<()> {
        let frame = self.stateful.as_mut().expect("task cleanup frame");
        let (unwind, join) = (frame.label(), frame.label());
        let enclosing_cleanup = std::mem::replace(&mut frame.in_cleanup, true);
        let exit = self.protected_task_body(unwind, cleanup, pos);
        self.stateful
            .as_mut()
            .expect("task cleanup frame")
            .in_cleanup = enclosing_cleanup;
        let exit = exit?;
        if exit == StatementExit::Normal {
            self.emit_task_label(OpKind::TryEnd, unwind, Some(pos));
            self.emit_task_label(OpKind::Jump, join, Some(pos));
        }
        self.emit_task_label(OpKind::Label, unwind, Some(pos));
        self.emit_task_label(OpKind::TryEnd, unwind, Some(pos));
        self.push(OpIR::new(OpKind::ExceptionPush), Some(pos));
        self.push(OpIR::new(OpKind::ExceptionPop), Some(pos));
        self.emit_task_label(OpKind::Label, join, Some(pos));
        Ok(())
    }

    fn protected_task_body(
        &mut self,
        handler: i64,
        body: &[NodeId],
        pos: Position,
    ) -> Lowered<StatementExit> {
        let outer = std::mem::replace(&mut self.exception_label, handler);
        self.stateful
            .as_mut()
            .expect("protected task frame")
            .protected
            .push(handler);
        self.emit_lazy_task_region(handler, Some(pos));
        let exit = self.branch(body, pos, &mut Self::statement);
        self.stateful
            .as_mut()
            .expect("protected task frame")
            .protected
            .pop();
        self.exception_label = outer;
        exit
    }

    fn emit_lazy_task_region(&mut self, handler: i64, pos: Option<Position>) {
        let mut start = OpIR::new(OpKind::TryStart);
        start.value = Some(handler);
        start.cold_mut().lazy_handler_level = Some(true);
        self.push(start, pos);
    }

    fn emit_task_if(&mut self, truth: String, pos: Option<Position>) {
        let mut op = OpIR::new(OpKind::If);
        op.args = Some(vec![truth]);
        op.type_hint = Some("bool".into());
        self.push(op, pos);
    }

    fn emit_task_label(&mut self, kind: OpKind, target: i64, pos: Option<Position>) {
        let mut op = OpIR::new(kind);
        op.value = Some(target);
        self.push(op, pos);
    }

    fn set_task_pending(&mut self, value: String, pos: Option<Position>) {
        let mut op = OpIR::new(OpKind::ExceptionSetLast);
        op.args = Some(vec![value]);
        op.cold_mut().exception_source = Some(ExceptionEdgeKind::Unwind);
        self.push(op, pos);
    }

    fn task_finally_pending(&mut self, pos: Option<Position>) -> String {
        let mut observer = OpIR::new(OpKind::ExceptionFinallyPendingObserver);
        observer.cold_mut().exception_source = Some(ExceptionEdgeKind::Unwind);
        self.value(observer, pos).name
    }

    fn forward_task_exception(&mut self, label: i64, pos: Option<Position>) {
        let mut check = OpIR::new(OpKind::CheckException);
        check.value = Some(label);
        check.exception_edge = Some(ExceptionEdgeKind::Unwind);
        self.push(check, pos);
    }

    fn check_task_suspension(&self) -> Lowered<()> {
        if self.stateful.as_ref().is_some_and(|frame| frame.in_cleanup) {
            // The poll prologue re-enters the exception stack on resume.
            // An exceptional finally can still own a handler level then.
            return Err(BodyRefusal::StatefulCleanupSuspension);
        }
        Ok(())
    }

    pub(in crate::source_bodies) fn await_task(
        &mut self,
        value: NodeId,
        pos: Option<Position>,
    ) -> Lowered<Operand> {
        if !self
            .stateful
            .as_ref()
            .is_some_and(StatefulFrame::allows_await)
        {
            return Err(BodyRefusal::ExecutionKind);
        }
        self.check_task_suspension()?;
        let inner = self.expression(value)?;
        let awaited = self.runtime_call(RuntimeFn::GetAwaitable, [inner.name], pos);
        let (slot, pending, poll, ready) = self
            .stateful
            .as_mut()
            .ok_or(BodyRefusal::ExecutionKind)?
            .await_site()?;
        let cursor = self.temp();
        self.store_await_cursor(&cursor, awaited);
        let mut jump = OpIR::new(OpKind::Jump);
        jump.value = Some(poll);
        self.push(jump, None);
        let mut resume = OpIR::new(OpKind::StateLabel);
        resume.value = Some(pending);
        self.push(resume, None);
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
        self.store_await_cursor(&cursor, saved);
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
        let mut drop_awaiter = OpIR::new(OpKind::DecRef);
        drop_awaiter.args = Some(vec![awaiter]);
        self.push(drop_awaiter, pos);
        self.check(self.exception_label);
        Ok(result)
    }

    fn store_await_cursor(&mut self, cursor: &str, value: String) {
        let mut store = OpIR::new(OpKind::StoreVar);
        store.var = Some(cursor.to_owned());
        store.args = Some(vec![value]);
        self.push(store, None);
    }
}
