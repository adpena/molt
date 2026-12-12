//! Synchronous protected regions. Loads precede entry and the target store
//! is part of the protected body. The loaded exit belongs to the region.
use super::{BodyRefusal, Emitter, Home, Lowered, RuntimeFn, StatementExit};
use molt_codegen_abi::method_site::SpecialMethod;
use molt_discovery::{Constant, Node, NodeId, Position};
use molt_ir::tir::lowering_model::{
    Exit, Form, NodeKind, Protocol, RegionAction, RegionKind, Shape, Step, nodes, regions,
};
use molt_ir::tir::op_kinds_generated::ExceptionEdgeKind;
use molt_ir::{OpIR, OpKind};

#[derive(Clone, Copy)]
pub(super) enum HandlerName<'t> {
    Home(usize),
    Global(&'t str),
}

#[derive(Clone)]
pub(super) enum Region<'t> {
    Finally {
        handler: i64,
        outer: i64,
        body: &'t [NodeId],
        position: Position,
    },
    With(Manager),
    // CPython's POP_VALUE block. An overriding transfer discards the
    // previous result only after evaluating its own operand.
    PendingReturn {
        value: String,
        handler: i64,
        outer: i64,
    },
    Try {
        handler: i64,
        outer: i64,
    },
    Handler {
        handler: i64,
        outer: i64,
        bound: Option<HandlerName<'t>>,
    },
    Loop {
        iterator: Option<String>,
        after_else: Option<i64>,
    },
}

#[derive(Clone)]
pub(super) struct Manager {
    handler: i64,
    outer: i64,
    exit: [String; 2],
}

impl<'t> Emitter<'t> {
    pub(super) fn enter_exception_stack(&mut self) {
        let baseline = [OpKind::ExceptionStackEnter, OpKind::ExceptionStackDepth].map(|kind| {
            let name = self.temp();
            let mut operation = OpIR::new(kind);
            operation.out = Some(name.clone());
            self.push(operation, None);
            name
        });
        self.exception_baseline = Some(baseline);
    }

    pub(super) fn restore_exception_stack(&mut self, unwind: bool) {
        let Some([stack, depth]) = self.exception_baseline.clone() else {
            return;
        };
        let mut restore = OpIR::new(OpKind::ExceptionStackSetDepth);
        restore.args = Some(vec![depth]);
        if unwind {
            restore.cold_mut().exception_source = Some(ExceptionEdgeKind::Unwind);
            self.push(restore, None);
        } else {
            self.push(restore, None);
            self.check(super::SOURCE_FAILURE);
        }
        let mut leave = OpIR::new(OpKind::ExceptionStackExit);
        leave.args = Some(vec![stack]);
        self.push(leave, None);
    }

    pub(super) fn label(&mut self) -> i64 {
        let label = self.next_label;
        self.next_label += 1;
        label
    }

    pub(super) fn start_protected(&mut self, handler: i64, pos: Option<Position>) {
        let mut start = OpIR::new(OpKind::TryStart);
        start.value = Some(handler);
        start.cold_mut().lazy_handler_level = Some(true);
        self.push(start, pos);
    }

    pub(super) fn with_items(
        &mut self,
        items: &[NodeId],
        body: &[NodeId],
        position: Position,
    ) -> Lowered<StatementExit> {
        let Some((&item, rest)) = items.split_first() else {
            return self.branch(body, position, &mut Self::statement);
        };
        let Node::WithItem {
            context_expr,
            optional_vars,
        } = *self.tree.node(item)
        else {
            return Err(BodyRefusal::Statement);
        };
        let pos = Some(position);
        let manager = self.captured_expression(context_expr)?;
        let rule = nodes::rules(NodeKind::WithItem)
            .iter()
            .find(|rule| {
                rule.key.form == Form::Any
                    && rule.key.minors.contains(self.target.minor())
                    && rule
                        .shape
                        .iter()
                        .all(|s| matches!(s, Shape::NoOptionalVars) && optional_vars.is_none())
            })
            .expect("synchronous context manager rule");
        let mut enter = None;
        let mut exit = None;
        for step in rule.steps {
            let (slot, special) = match step {
                Step::LoadSpecial(Protocol::Enter) => (&mut enter, SpecialMethod::Enter),
                Step::LoadSpecial(Protocol::Exit) => (&mut exit, SpecialMethod::Exit),
                _ => continue,
            };
            *slot = Some(self.load_method(
                OpKind::LoadSpecialMethod,
                manager.name.clone(),
                special.name(),
                pos,
            ));
        }
        let entered = self.call_loaded(Vec::from(enter.expect("entry method")), None, pos);
        let handler = self.label();
        let done = self.label();
        let outer = std::mem::replace(&mut self.exception_label, handler);
        self.start_protected(handler, pos);
        self.regions.push(Region::With(Manager {
            handler,
            outer,
            exit: exit.expect("exit method"),
        }));
        if let Some(target) = optional_vars {
            self.assign_target(target, entered.name, position)?;
        }
        let exit = self.with_items(rest, body, position)?;
        let Some(Region::With(manager)) = self.regions.pop() else {
            unreachable!("open manager")
        };
        self.exception_label = outer;
        if exit == StatementExit::Normal {
            self.close_manager(&manager, Exit::Normal, pos);
            self.emit_label(OpKind::Jump, done, pos);
        }
        self.emit_label(OpKind::Label, handler, pos);
        self.close_manager(&manager, Exit::Raise, pos);
        self.emit_label(OpKind::Label, done, pos);
        // A suppressed exception can arrive before any store in this item.
        self.homes.fill(Home::MaybeUnbound);
        self.current_line = None;
        Ok(StatementExit::Normal)
    }

    // The result has already been captured. An exit failure belongs to
    // the enclosing scope, never to the manager whose exit was invoked.
    pub(super) fn leave_regions(
        &mut self,
        exit: Exit,
        result: Option<&str>,
        pos: Option<Position>,
    ) -> Lowered<bool> {
        use RegionAction as A;
        let saved = self.exception_label;
        'unwind: for index in (0..self.regions.len()).rev() {
            match self.regions[index].clone() {
                Region::Finally {
                    handler,
                    outer,
                    body,
                    position,
                } => {
                    self.exception_label = outer;
                    self.emit_label(OpKind::TryEnd, handler, pos);
                    // As in CPython's unwind_fblock, the continuation owns
                    // the evaluated result. A transfer inside cleanup can
                    // only see regions outside the one it is replacing.
                    let suspended = self.regions.split_off(index);
                    self.current_line = None;
                    let cleanup = if let Some(value) = result {
                        self.finally_over_return(value, body, position, pos)?
                    } else {
                        self.branch(body, position, &mut Self::statement)?
                    };
                    self.regions.extend(suspended);
                    if cleanup != StatementExit::Normal {
                        self.exception_label = saved;
                        return Ok(false);
                    }
                }
                Region::PendingReturn {
                    value,
                    handler,
                    outer,
                } => {
                    self.exception_label = outer;
                    self.emit_label(OpKind::TryEnd, handler, pos);
                    self.emit_effect(OpKind::DecRef, [value], pos);
                }
                Region::Try { handler, outer } => {
                    self.exception_label = outer;
                    self.emit_label(OpKind::TryEnd, handler, pos);
                }
                Region::Handler {
                    handler,
                    outer,
                    bound,
                } => {
                    self.exception_label = outer;
                    self.end_handler(handler, bound, exit, pos);
                }
                Region::With(manager) => {
                    self.exception_label = manager.outer;
                    self.close_manager(&manager, exit, pos);
                }
                Region::Loop {
                    iterator,
                    after_else,
                } => {
                    let kind = if iterator.is_some() {
                        RegionKind::ForLoop
                    } else {
                        RegionKind::WhileLoop
                    };
                    for action in regions::region_exit(kind, exit).actions {
                        match action {
                            A::ReleaseIterator => self.emit_effect(
                                OpKind::DecRef,
                                [iterator.clone().expect("for iterator")],
                                pos,
                            ),
                            A::GotoLoopHead => {
                                self.push(OpIR::new(OpKind::LoopContinue), pos);
                                break 'unwind;
                            }
                            A::GotoLoopExit => {
                                let label = after_else.unwrap_or_else(|| self.label());
                                self.regions[index] = Region::Loop {
                                    iterator,
                                    after_else: Some(label),
                                };
                                self.emit_label(OpKind::Jump, label, pos);
                                break 'unwind;
                            }
                            A::PassOutward => {}
                            _ => unreachable!("synchronous loop transfer"),
                        }
                    }
                }
            }
        }
        self.exception_label = saved;
        Ok(true)
    }

    fn finally_over_return(
        &mut self,
        value: &str,
        body: &'t [NodeId],
        position: Position,
        pos: Option<Position>,
    ) -> Lowered<StatementExit> {
        let handler = self.label();
        let outer = std::mem::replace(&mut self.exception_label, handler);
        self.start_protected(handler, pos);
        self.regions.push(Region::PendingReturn {
            value: value.to_owned(),
            handler,
            outer,
        });
        let cleanup = self.branch(body, position, &mut Self::statement)?;
        self.regions.pop();
        self.exception_label = outer;
        let resume = (cleanup == StatementExit::Normal).then(|| self.label());
        if let Some(resume) = resume {
            self.emit_label(OpKind::TryEnd, handler, pos);
            self.emit_label(OpKind::Jump, resume, pos);
        }
        // Failure of the final suite supersedes the original completion
        // too. Keep the raised exception pending across the release.
        self.emit_label(OpKind::Label, handler, pos);
        self.emit_label(OpKind::TryEnd, handler, pos);
        self.push(OpIR::new(OpKind::ExceptionPush), pos);
        self.push(OpIR::new(OpKind::ExceptionPop), pos);
        let mut release = OpIR::new(OpKind::DecRef);
        release.args = Some(vec![value.to_owned()]);
        release.cold_mut().exception_source = Some(ExceptionEdgeKind::Unwind);
        self.push(release, pos);
        self.forward_exception(outer, pos);
        self.emit_label(OpKind::Jump, outer, pos);
        if let Some(resume) = resume {
            self.emit_label(OpKind::Label, resume, pos);
        }
        Ok(cleanup)
    }

    pub(super) fn try_statement(
        &mut self,
        body: &[NodeId],
        handlers: &[NodeId],
        orelse: &[NodeId],
        finalbody: &'t [NodeId],
        position: Position,
    ) -> Lowered<StatementExit> {
        if finalbody.is_empty() {
            return self.try_except(body, handlers, orelse, position);
        }
        let pos = Some(position);
        let handler = self.label();
        let outer = std::mem::replace(&mut self.exception_label, handler);
        self.start_protected(handler, pos);
        self.regions.push(Region::Finally {
            handler,
            outer,
            body: finalbody,
            position,
        });
        let exit = if handlers.is_empty() {
            self.branch(body, position, &mut Self::statement)?
        } else {
            self.try_except(body, handlers, orelse, position)?
        };
        self.regions.pop();
        self.exception_label = outer;
        let normal = self.label();
        if exit == StatementExit::Normal {
            self.emit_label(OpKind::TryEnd, handler, pos);
            self.emit_label(OpKind::Jump, normal, pos);
        }
        let normal_homes = self.homes.clone();
        self.emit_label(OpKind::Label, handler, pos);
        self.emit_label(OpKind::TryEnd, handler, pos);
        self.push(OpIR::new(OpKind::ExceptionPush), pos);
        let original = self.finally_pending(pos);
        self.emit_effect(OpKind::ExceptionContextSet, [original.clone()], pos);
        self.push(OpIR::new(OpKind::ExceptionClear), pos);
        self.homes.fill(Home::MaybeUnbound);
        self.current_line = None;
        // A pending exception makes this cleanup a handler. Its caught
        // context must be restored on every exit, including replacement.
        let failed = self.label();
        self.exception_label = failed;
        self.start_protected(failed, pos);
        self.regions.push(Region::Handler {
            handler: failed,
            outer,
            bound: None,
        });
        let cleanup = self.branch(finalbody, position, &mut Self::statement)?;
        self.regions.pop();
        self.exception_label = outer;
        if cleanup == StatementExit::Normal {
            self.end_handler(failed, None, Exit::Normal, pos);
            self.raise_prepared(original, pos);
        }
        self.failed_handler(failed, None, pos);
        if exit != StatementExit::Normal {
            return Ok(exit);
        }
        self.emit_label(OpKind::Label, normal, pos);
        self.homes = normal_homes;
        self.homes.resize(self.slots.len(), Home::MaybeUnbound);
        self.current_line = None;
        self.branch(finalbody, position, &mut Self::statement)
    }

    fn failed_handler(
        &mut self,
        cleanup: i64,
        bound: Option<HandlerName<'t>>,
        pos: Option<Position>,
    ) {
        self.emit_label(OpKind::Label, cleanup, pos);
        self.end_handler(cleanup, bound, Exit::Raise, pos);
    }

    fn try_except(
        &mut self,
        body: &[NodeId],
        handlers: &[NodeId],
        orelse: &[NodeId],
        position: Position,
    ) -> Lowered<StatementExit> {
        let pos = Some(position);
        let handler = self.label();
        let done = self.label();
        let outer = std::mem::replace(&mut self.exception_label, handler);
        self.start_protected(handler, pos);
        self.regions.push(Region::Try { handler, outer });
        let body_exit = self.branch(body, position, &mut Self::statement)?;
        self.regions.pop();
        self.exception_label = outer;
        if body_exit == StatementExit::Normal {
            self.emit_label(OpKind::TryEnd, handler, pos);
            if self.branch(orelse, position, &mut Self::statement)? == StatementExit::Normal {
                self.emit_label(OpKind::Jump, done, pos);
            }
        }

        self.emit_label(OpKind::Label, handler, pos);
        self.emit_label(OpKind::TryEnd, handler, pos);
        let error = self.take_pending(pos);
        self.emit_effect(OpKind::ExceptionContextSet, [error.clone()], pos);
        // A handler can be reached before, during or after any store, even
        // on an edge whose suite has no normal successor.
        self.homes.fill(Home::MaybeUnbound);
        self.current_line = None;
        let failed = self.label();
        self.exception_label = failed;
        self.start_protected(failed, pos);
        for &clause in handlers {
            let Node::ExceptHandler { type_, name, body } = self.tree.node(clause) else {
                return Err(BodyRefusal::Statement);
            };
            let at = self.tree.position(clause).unwrap_or(position);
            if let Some(kind) = type_ {
                let classes = self.captured_expression(*kind)?;
                let matches = self.runtime_call(
                    RuntimeFn::ExceptionMatchHandler,
                    [error.clone(), classes.name],
                    Some(at),
                );
                self.begin_if(matches, Some(at));
            }
            self.emit_label(OpKind::TryEnd, failed, pos);
            let next = self.homes.clone();
            let bound = if let Some(name) = name {
                self.store_callable_name(name, error.clone(), at)?;
                Some(
                    if self.callable_scope.is_some_and(|(scopes, owner)| {
                        scopes.storage(owner, name) == super::Storage::Global
                    }) {
                        HandlerName::Global(name)
                    } else {
                        HandlerName::Home(self.slots[name.as_ref()])
                    },
                )
            } else {
                None
            };
            let cleanup = self.label();
            self.start_protected(cleanup, pos);
            self.exception_label = cleanup;
            self.regions.push(Region::Handler {
                handler: cleanup,
                outer,
                bound,
            });
            let matched = self.branch(body, at, &mut Self::statement)?;
            self.regions.pop();
            self.exception_label = outer;
            if matched == StatementExit::Normal {
                self.end_handler(cleanup, bound, Exit::Normal, pos);
                self.emit_label(OpKind::Jump, done, pos);
            }
            self.failed_handler(cleanup, bound, pos);
            self.exception_label = failed;
            if type_.is_some() {
                self.push(OpIR::new(OpKind::EndIf), pos);
            }
            self.homes = next;
            self.homes.resize(self.slots.len(), Home::MaybeUnbound);
            self.current_line = None;
        }
        self.exception_label = outer;
        if handlers.last().is_some_and(|&h| {
            matches!(
                self.tree.node(h),
                Node::ExceptHandler { type_: Some(_), .. }
            )
        }) {
            self.emit_label(OpKind::TryEnd, failed, pos);
            self.push(OpIR::new(OpKind::ExceptionPop), pos);
            self.raise_prepared(error, pos);
        }
        self.failed_handler(failed, None, pos);
        self.emit_label(OpKind::Label, done, pos);
        self.homes.fill(Home::MaybeUnbound);
        Ok(StatementExit::Normal)
    }

    pub(super) fn finally_pending(&mut self, pos: Option<Position>) -> String {
        let mut observer = OpIR::new(OpKind::ExceptionFinallyPendingObserver);
        observer.cold_mut().exception_source = Some(ExceptionEdgeKind::Unwind);
        self.value(observer, pos).name
    }

    fn take_pending(&mut self, pos: Option<Position>) -> String {
        self.push(OpIR::new(OpKind::ExceptionPush), pos);
        let pending = self.value(OpIR::new(OpKind::ExceptionLastPending), pos);
        let error = self.emit_value(OpKind::BindingAlias, [pending.name], pos);
        self.push(OpIR::new(OpKind::ExceptionClear), pos);
        error
    }

    fn end_handler(
        &mut self,
        handler: i64,
        bound: Option<HandlerName<'t>>,
        exit: Exit,
        pos: Option<Position>,
    ) {
        self.emit_label(OpKind::TryEnd, handler, pos);
        if exit == Exit::Raise {
            // The dispatch or suite guard opens a level only on failure.
            // Release that level before restoring the enclosing caught one.
            self.push(OpIR::new(OpKind::ExceptionPush), pos);
            self.push(OpIR::new(OpKind::ExceptionPop), pos);
        }
        // Clearing a global binding runs checked namespace operations.
        // Separate the incoming unwind from a new failure during cleanup.
        let pending =
            (exit == Exit::Raise && matches!(bound, Some(HandlerName::Global(_)))).then(|| {
                let error = self.finally_pending(pos);
                self.push(OpIR::new(OpKind::ExceptionClear), pos);
                error
            });
        for action in regions::region_exit(RegionKind::Handler, exit).actions {
            match action {
                RegionAction::ClearHandlerName => {
                    match bound {
                        Some(HandlerName::Home(slot)) => {
                            // Publish None before releasing the old value.
                            // Its finalizer can read this same frame.
                            let none = self.value(OpIR::new(OpKind::ConstNone), None).name;
                            let mut store = OpIR::new(OpKind::FrameHomeStore);
                            store.value = Some(slot as i64);
                            store.args = Some(vec![none]);
                            self.value(store, pos);
                            self.clear_local(slot, pos);
                        }
                        Some(HandlerName::Global(name)) => {
                            // CPython first replaces the exception, then deletes
                            // the binding even if the handler deleted it already.
                            let none = self.value(OpIR::new(OpKind::ConstNone), None).name;
                            self.store_global(name, none, pos);
                            self.delete_global(name, pos);
                        }
                        None => {}
                    }
                }
                RegionAction::RestoreCaught => self.push(OpIR::new(OpKind::ExceptionPop), pos),
                RegionAction::PassOutward => {}
                _ => unreachable!("synchronous handler exit"),
            }
        }
        if let Some(error) = pending {
            self.raise_prepared(error, pos);
        } else if exit == Exit::Raise {
            self.forward_exception(self.exception_label, pos);
            self.emit_label(OpKind::Jump, self.exception_label, pos);
        }
    }

    fn close_manager(&mut self, manager: &Manager, exit: Exit, pos: Option<Position>) {
        use RegionAction as A;
        let mut callback = None;
        for action in regions::region_exit(RegionKind::With, exit).actions {
            match action {
                A::CloseProtected => self.emit_label(OpKind::TryEnd, manager.handler, pos),
                // The continuation and its owned value remain in the caller.
                A::ParkCompletion | A::ResumeCompletion => {}
                A::CallExitNormal => {
                    let nil = self.literal(&Constant::None, pos).name;
                    let mut operands = Vec::from(manager.exit.clone());
                    operands.extend([nil.clone(), nil.clone(), nil]);
                    self.call_loaded(operands, None, pos);
                }
                A::CallExitException => {
                    let cleanup = self.label();
                    let error = self.take_pending(pos);
                    self.push(OpIR::new(OpKind::ExceptionPop), pos);

                    self.exception_label = cleanup;
                    self.push(OpIR::new(OpKind::ExceptionPush), pos);
                    self.emit_label(OpKind::TryStart, cleanup, pos);
                    self.emit_effect(OpKind::ExceptionContextSet, [error.clone()], pos);
                    let class = self.emit_value(OpKind::TypeOf, [error.clone()], pos);
                    let traceback =
                        self.runtime_call(RuntimeFn::ExceptionTraceback, [error.clone()], pos);
                    let mut operands = Vec::from(manager.exit.clone());
                    operands.extend([class, error.clone(), traceback]);
                    let result = self.call_loaded(operands, None, pos);
                    callback = Some((cleanup, error, result.name));
                }
                A::TestSuppress => {
                    let (cleanup, error, result) =
                        callback.take().expect("exceptional exit result");
                    let propagate = self.emit_value(OpKind::Not, [result], pos);
                    self.exception_label = manager.outer;
                    self.emit_label(OpKind::TryEnd, cleanup, pos);
                    self.push(OpIR::new(OpKind::ExceptionPop), pos);
                    self.begin_if(propagate, pos);
                    self.raise_prepared(error, pos);
                    self.push(OpIR::new(OpKind::EndIf), pos);
                    let done = self.label();
                    self.emit_label(OpKind::Jump, done, pos);
                    self.emit_label(OpKind::Label, cleanup, pos);
                    self.emit_label(OpKind::TryEnd, cleanup, pos);
                    self.push(OpIR::new(OpKind::ExceptionPop), pos);
                    self.forward_exception(manager.outer, pos);
                    self.emit_label(OpKind::Jump, manager.outer, pos);
                    self.emit_label(OpKind::Label, done, pos);
                }
                _ => unreachable!("synchronous manager exit action"),
            }
        }
    }
}
