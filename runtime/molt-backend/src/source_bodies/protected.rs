//! Synchronous protected regions. Loads precede entry and the target store
//! is part of the protected body. The loaded exit belongs to the region.
use super::{BodyRefusal, Emitter, Home, HomeJoin, Lowered, RuntimeFn, StatementExit};
use molt_codegen_abi::method_site::SpecialMethod;
use molt_discovery::closed_world::scope::FinallyExit;
use molt_discovery::{Constant, Node, NodeId, Position};
use molt_ir::tir::lowering_model::{
    Exit, Form, NodeKind, Protocol, RegionAction, RegionKind, Shape, Step, nodes, regions,
};
use molt_ir::tir::op_kinds_generated::ExceptionEdgeKind;
use molt_ir::{OpIR, OpKind};

#[derive(Clone)]
pub(super) enum HandlerName<'t> {
    Home(usize),
    Task(i64),
    Global(&'t str),
    Namespace(String, &'t str),
    Cell(super::BindingId),
}

/// A resume reasserts the lexical label without acquiring a second level.
#[derive(Clone, Copy)]
pub(super) enum HandlerLevel {
    Lazy,
    Pushed,
}

#[derive(Clone)]
pub(super) enum Region<'t> {
    Finally {
        handler: i64,
        outer: i64,
        owner: NodeId,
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
        level: HandlerLevel,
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
        /// The emitter's structured loop depth inside this loop.
        depth: usize,
        /// The back edge for a `continue` that a nested structured loop
        /// separates from this loop's own `LoopContinue`.
        continue_label: Option<i64>,
    },
}

#[derive(Clone)]
pub(super) struct Manager {
    handler: i64,
    outer: i64,
    exit: ManagerExit,
    is_async: bool,
}

#[derive(Clone)]
enum ManagerExit {
    Pair([String; 2]),
    Suspended(super::PreparedCall),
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

    fn mark_try(&mut self, handler: i64, level: HandlerLevel, pos: Option<Position>) {
        match level {
            HandlerLevel::Lazy => self.start_protected(handler, pos),
            HandlerLevel::Pushed => self.emit_label(OpKind::TryStart, handler, pos),
        }
    }

    fn enter_try(&mut self, handler: i64, level: HandlerLevel, pos: Option<Position>) -> i64 {
        let outer = std::mem::replace(&mut self.exception_label, handler);
        if matches!(level, HandlerLevel::Pushed) {
            self.push(OpIR::new(OpKind::ExceptionPush), pos);
        }
        self.mark_try(handler, level, pos);
        self.regions.push(Region::Try {
            level,
            handler,
            outer,
        });
        outer
    }

    pub(super) fn enter_lazy_try(&mut self, handler: i64, pos: Option<Position>) -> i64 {
        self.enter_try(handler, HandlerLevel::Lazy, pos)
    }

    // State dispatch bypasses the lexical entries. Reconstruct the original
    // handler levels from the outermost active region to the innermost.
    pub(super) fn resume_regions(&mut self, pos: Option<Position>) {
        for index in 0..self.regions.len() {
            let handler = match &self.regions[index] {
                Region::Loop { .. } => continue,
                Region::With(manager) => manager.handler,
                Region::Try { handler, level, .. } => {
                    self.mark_try(*handler, *level, pos);
                    continue;
                }
                Region::Finally { handler, .. }
                | Region::PendingReturn { handler, .. }
                | Region::Handler { handler, .. } => *handler,
            };
            self.start_protected(handler, pos);
        }
    }

    pub(super) fn with_items(
        &mut self,
        items: &[NodeId],
        body: &[NodeId],
        is_async: bool,
        position: Position,
    ) -> Lowered<StatementExit> {
        let Some((&item, rest)) = items.split_first() else {
            return self.branch(body, position);
        };
        let Node::WithItem {
            context_expr,
            optional_vars,
        } = *self.tree.node(item)
        else {
            return Err(BodyRefusal::syntax(self.tree, item));
        };
        let pos = Some(position);
        let manager = self.captured_expression(context_expr)?;
        let rule = nodes::rules(NodeKind::WithItem)
            .iter()
            .find(|rule| {
                rule.key.form == (if is_async { Form::Async } else { Form::Any })
                    && rule.key.minors.contains(self.target.minor())
                    && rule
                        .shape
                        .iter()
                        .all(|s| matches!(s, Shape::NoOptionalVars) && optional_vars.is_none())
            })
            .expect("context manager rule");
        let mut enter = None;
        let mut exit = None;
        for step in rule.steps {
            let (slot, special) = match step {
                Step::LoadSpecial(Protocol::AEnter) => (&mut enter, SpecialMethod::AEnter),
                Step::LoadSpecial(Protocol::AExit) => (&mut exit, SpecialMethod::AExit),
                Step::LoadSpecial(Protocol::Enter) => (&mut enter, SpecialMethod::Enter),
                Step::LoadSpecial(Protocol::Exit) => (&mut exit, SpecialMethod::Exit),
                _ => continue,
            };
            *slot = Some(self.load_method(
                OpKind::LoadSpecialMethod,
                vec![manager.name.clone()],
                special.name(),
                pos,
            ));
        }
        let pair = exit.expect("exit method");
        // Only object words may be spilled across a suspension. Capture
        // the optional receiver while the null sentinel is still local.
        let exit = if self.stateful.is_some() {
            ManagerExit::Suspended(self.prepare_method(pair, pos))
        } else {
            ManagerExit::Pair(pair)
        };
        let entered = self.call_loaded(Vec::from(enter.expect("entry method")), None, pos);
        let entered = if is_async {
            self.await_operand(entered, pos)?
        } else {
            entered
        };
        let handler = self.label();
        let done = self.label();
        let outer = std::mem::replace(&mut self.exception_label, handler);
        self.start_protected(handler, pos);
        self.protected_homes.push(HomeJoin::default());
        self.regions.push(Region::With(Manager {
            handler,
            outer,
            exit,
            is_async,
        }));
        if let Some(target) = optional_vars {
            self.assign_target(target, entered.name, position)?;
        }
        let exit = self.with_items(rest, body, is_async, position)?;
        let Some(Region::With(manager)) = self.regions.pop() else {
            unreachable!("open manager")
        };
        let mut resume = self.protected_homes.pop().expect("manager predecessors");
        self.exception_label = outer;
        if exit == StatementExit::Normal {
            resume.include(&self.homes);
            self.close_manager(&manager, Exit::Normal, pos)?;
            self.emit_label(OpKind::Jump, done, pos);
        }
        self.emit_label(OpKind::Label, handler, pos);
        self.close_manager(&manager, Exit::Raise, pos)?;
        self.emit_label(OpKind::Label, done, pos);
        // Suppression resumes with the stores committed at the throwing
        // edge. The target store itself does not raise for a fast local.
        resume.resume(&mut self.homes);
        self.current_line = None;
        Ok(StatementExit::Normal)
    }

    // The result has already been captured. An exit failure belongs to
    // the enclosing scope, never to the manager whose exit was invoked.
    // `site` is the transfer statement, if a namespace suite can hold it.
    pub(super) fn leave_regions(
        &mut self,
        exit: Exit,
        site: Option<NodeId>,
        result: Option<&str>,
        pos: Option<Position>,
    ) -> Lowered<bool> {
        if self.regions.is_empty() {
            return self.unwind_regions(exit, site, result, pos);
        }
        self.scoped(|emitter| emitter.unwind_regions(exit, site, result, pos))
    }

    fn unwind_regions(
        &mut self,
        exit: Exit,
        site: Option<NodeId>,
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
                    owner,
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
                    let transfer = site.map(FinallyExit::Transfer);
                    let cleanup = self.finally_copy(owner, transfer, |emitter| match result {
                        Some(value) => emitter.finally_over_return(value, body, position, pos),
                        None => emitter.branch(body, position),
                    })?;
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
                    self.emit_effect(OpKind::CustodyEnd, [value], pos);
                }
                Region::Try {
                    handler,
                    level,
                    outer,
                } => {
                    self.exception_label = outer;
                    self.emit_label(OpKind::TryEnd, handler, pos);
                    if matches!(level, HandlerLevel::Pushed) {
                        self.push(OpIR::new(OpKind::ExceptionPop), pos);
                    }
                }
                Region::Handler {
                    handler,
                    outer,
                    bound,
                } => {
                    self.exception_label = outer;
                    self.end_handler(handler, bound, exit, pos)?;
                }
                Region::With(manager) => {
                    self.exception_label = manager.outer;
                    let suspended = self.regions.split_off(index);
                    self.close_manager(&manager, exit, pos)?;
                    self.regions.extend(suspended);
                }
                Region::Loop {
                    iterator,
                    after_else,
                    depth,
                    continue_label,
                } => {
                    let kind = if iterator.is_some() {
                        RegionKind::ForLoop
                    } else {
                        RegionKind::WhileLoop
                    };
                    for action in regions::region_exit(kind, exit).actions {
                        match action {
                            A::ReleaseIterator => self.emit_effect(
                                OpKind::CustodyEnd,
                                [iterator.clone().expect("for iterator")],
                                pos,
                            ),
                            // LoopContinue binds to the innermost structured
                            // loop. A finally suite inlined for a transfer out
                            // of a nested loop is still inside that loop.
                            A::GotoLoopHead if depth == self.loop_depth => {
                                self.push(OpIR::new(OpKind::LoopContinue), pos);
                                break 'unwind;
                            }
                            A::GotoLoopHead => {
                                let label = continue_label.unwrap_or_else(|| self.label());
                                self.regions[index] = Region::Loop {
                                    iterator,
                                    after_else,
                                    depth,
                                    continue_label: Some(label),
                                };
                                self.emit_label(OpKind::Jump, label, pos);
                                break 'unwind;
                            }
                            A::GotoLoopExit => {
                                let label = after_else.unwrap_or_else(|| self.label());
                                self.regions[index] = Region::Loop {
                                    iterator,
                                    after_else: Some(label),
                                    depth,
                                    continue_label,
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
        let cleanup = self.branch(body, position)?;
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
        let mut release = OpIR::new(OpKind::CustodyEnd);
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

    /// Lower one copy of the `finally` suite of `owner`. The annotations of a
    /// namespace tell its copies apart.
    pub(super) fn finally_copy<T>(
        &mut self,
        owner: NodeId,
        exit: Option<FinallyExit>,
        emit: impl FnOnce(&mut Self) -> Lowered<T>,
    ) -> Lowered<T> {
        let from = self.annotations.as_ref().and_then(|suite| suite.copy);
        if let Some(suite) = &mut self.annotations {
            suite.copy = from
                .zip(exit)
                .and_then(|(from, exit)| suite.plan.copy(from, owner, exit));
        }
        let result = emit(self);
        if let Some(suite) = &mut self.annotations {
            suite.copy = from;
        }
        result
    }

    pub(super) fn try_statement(
        &mut self,
        owner: NodeId,
        body: &[NodeId],
        handlers: &[NodeId],
        orelse: &[NodeId],
        finalbody: &'t [NodeId],
        star: bool,
        position: Position,
    ) -> Lowered<StatementExit> {
        if finalbody.is_empty() {
            return self.try_except(body, handlers, orelse, star, position);
        }
        let pos = Some(position);
        let handler = self.label();
        let outer = std::mem::replace(&mut self.exception_label, handler);
        self.start_protected(handler, pos);
        self.regions.push(Region::Finally {
            handler,
            outer,
            owner,
            body: finalbody,
            position,
        });
        let exit = if handlers.is_empty() {
            self.branch(body, position)?
        } else {
            self.try_except(body, handlers, orelse, star, position)?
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
        let cleanup = self.finally_copy(owner, Some(FinallyExit::Exception), |emitter| {
            emitter.branch(finalbody, position)
        })?;
        self.regions.pop();
        self.exception_label = outer;
        if cleanup == StatementExit::Normal {
            self.end_handler(failed, None, Exit::Normal, pos)?;
            self.raise_prepared(original, pos);
        }
        self.failed_handler(failed, None, pos)?;
        if exit != StatementExit::Normal {
            return Ok(exit);
        }
        self.emit_label(OpKind::Label, normal, pos);
        self.homes = normal_homes;
        self.homes.resize(self.slots.len(), Home::MaybeUnbound);
        self.current_line = None;
        self.finally_copy(owner, Some(FinallyExit::Normal), |emitter| {
            emitter.branch(finalbody, position)
        })
    }

    fn failed_handler(
        &mut self,
        cleanup: i64,
        bound: Option<HandlerName<'t>>,
        pos: Option<Position>,
    ) -> Lowered<()> {
        self.emit_label(OpKind::Label, cleanup, pos);
        self.end_handler(cleanup, bound, Exit::Raise, pos)?;
        Ok(())
    }

    fn bind_handler(
        &mut self,
        site: NodeId,
        name: Option<&'t str>,
        error: String,
        at: Position,
    ) -> Lowered<Option<HandlerName<'t>>> {
        Ok(if let Some(name) = name {
            // A handler binds through the same lexical place as assignment.
            // Remember its owner for every exceptional and nonlocal exit.
            self.write_place(super::Place::Name(name, site), error, at)?;
            if let Some(class) = &self.class_namespace {
                let target = match class.resolve_place(self.source.lexical_scopes(), site)? {
                    super::ClassBinding::Global => HandlerName::Global(name),
                    super::ClassBinding::Cell(_) => HandlerName::Cell(self.binding(site)?),
                    super::ClassBinding::Namespace => {
                        HandlerName::Namespace(class.mapping.clone(), name)
                    }
                };
                return Ok(Some(target));
            }
            if self.module.is_some() {
                return Ok(Some(HandlerName::Global(name)));
            }
            Some(match self.source.lexical_scopes().resolve(site) {
                super::Storage::Global => HandlerName::Global(name),
                super::Storage::Cell(_) | super::Storage::TypeParameterCell(_) => {
                    HandlerName::Cell(self.binding(site)?)
                }
                super::Storage::UnresolvedOwner => return Err(BodyRefusal::UnresolvedOwner),
                super::Storage::ClassNamespace => return Err(BodyRefusal::BindingStorage),
                super::Storage::Fast => {
                    let slot = *self
                        .slots
                        .get(
                            &self
                                .home(self.binding(site)?)
                                .ok_or(BodyRefusal::BindingStorage)?,
                        )
                        .ok_or(BodyRefusal::BindingStorage)?;
                    match &self.stateful {
                        Some(frame) => HandlerName::Task(frame.lexical_offsets[slot]),
                        None => HandlerName::Home(slot),
                    }
                }
            })
        } else {
            None
        })
    }
    fn clear_handler_name(
        &mut self,
        bound: Option<HandlerName<'t>>,
        pos: Option<Position>,
    ) -> Lowered<()> {
        match bound {
            // Publish None before releasing the old value. Its finalizer
            // can read the same activation in either storage layout.
            Some(HandlerName::Task(offset)) => {
                let none = self.value(OpIR::new(OpKind::ConstNone), None).name;
                self.store_task_word(offset, none, pos);
                self.clear_task_local(offset, pos);
            }
            Some(HandlerName::Home(slot)) => {
                let none = self.value(OpIR::new(OpKind::ConstNone), None).name;
                let mut store = OpIR::new(OpKind::FrameHomeStore);
                store.value = Some(slot as i64);
                store.args = Some(vec![none]);
                self.value(store, pos);
                self.clear_local(slot, pos);
            }
            Some(HandlerName::Cell(key)) => {
                // An inline capture can replace this activation's cell
                // after binding and before any of the handler exits.
                let cell = self
                    .binding_cell(key, pos)
                    .ok_or(BodyRefusal::MissingCell)?;
                let none = self.value(OpIR::new(OpKind::ConstNone), None).name;
                self.runtime_call(RuntimeFn::CellSet, [cell.clone(), none], pos);
                let missing = self.value(OpIR::new(OpKind::Missing), None).name;
                self.runtime_call(RuntimeFn::CellSet, [cell, missing], pos);
            }
            Some(HandlerName::Namespace(mapping, name)) => {
                let key = self.string(name);
                let none = self.value(OpIR::new(OpKind::ConstNone), None).name;
                self.emit_effect(
                    OpKind::StoreIndex,
                    [mapping.clone(), key.clone(), none],
                    pos,
                );
                self.runtime_call(RuntimeFn::NamespaceDel, [mapping, key], pos);
            }
            Some(HandlerName::Global(name)) => {
                // CPython first replaces the exception, then deletes
                // the binding even if the handler deleted it already.
                let none = self.value(OpIR::new(OpKind::ConstNone), None).name;
                if let Some(module) = self.module.clone() {
                    self.store_module_attribute(&module, name, none, pos);
                } else {
                    self.store_global(name, none, pos);
                }
                self.delete_global(name, pos);
            }
            None => {}
        }
        Ok(())
    }

    fn try_except(
        &mut self,
        body: &[NodeId],
        handlers: &[NodeId],
        orelse: &[NodeId],
        star: bool,
        position: Position,
    ) -> Lowered<StatementExit> {
        let pos = Some(position);
        let handler = self.label();
        let done = self.label();
        let outer = self.enter_lazy_try(handler, pos);
        self.protected_homes.push(HomeJoin::default());
        let body_exit = self.branch(body, position)?;
        let exceptional = self.protected_homes.pop().expect("try predecessors");
        let mut resume = HomeJoin::default();
        self.regions.pop();
        self.exception_label = outer;
        let mut reaches_done = false;
        if body_exit == StatementExit::Normal {
            self.emit_label(OpKind::TryEnd, handler, pos);
            if self.branch(orelse, position)? == StatementExit::Normal {
                resume.include(&self.homes);
                reaches_done = true;
                self.emit_label(OpKind::Jump, done, pos);
            }
        }

        self.emit_label(OpKind::Label, handler, pos);
        self.emit_label(OpKind::TryEnd, handler, pos);
        let error = self.take_pending(pos);
        self.emit_effect(OpKind::ExceptionContextSet, [error.clone()], pos);
        exceptional.resume(&mut self.homes);
        self.current_line = None;
        let failed = self.label();
        self.exception_label = failed;
        self.start_protected(failed, pos);
        if star {
            self.star_clauses(handlers, error, position)?;
            self.emit_label(OpKind::TryEnd, failed, pos);
            self.push(OpIR::new(OpKind::ExceptionPop), pos);
            self.exception_label = outer;
            self.forward_exception(outer, pos);
            self.emit_label(OpKind::Jump, done, pos);
            self.failed_handler(failed, None, pos)?;
            self.emit_label(OpKind::Label, done, pos);
            self.homes.fill(Home::MaybeUnbound);
            return Ok(StatementExit::Normal);
        }
        for &clause in handlers {
            let Node::ExceptHandler { type_, name, body } = self.tree.node(clause) else {
                return Err(BodyRefusal::syntax(self.tree, clause));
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
            let next = self.homes.clone();
            // Binding can raise through the dispatch guard. Only a completed
            // store gives the suite responsibility for clearing the name.
            let bound = self.bind_handler(clause, name.as_deref(), error.clone(), at)?;
            self.emit_label(OpKind::TryEnd, failed, pos);
            let cleanup = self.label();
            self.start_protected(cleanup, pos);
            self.exception_label = cleanup;
            self.regions.push(Region::Handler {
                handler: cleanup,
                outer,
                bound: bound.clone(),
            });
            let matched = self.branch(body, at)?;
            self.regions.pop();
            self.exception_label = outer;
            if matched == StatementExit::Normal {
                reaches_done = true;
                self.end_handler(cleanup, bound.clone(), Exit::Normal, pos)?;
                resume.include(&self.homes);
                self.emit_label(OpKind::Jump, done, pos);
            }
            self.failed_handler(cleanup, bound, pos)?;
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
        self.failed_handler(failed, None, pos)?;
        if !reaches_done {
            return Ok(StatementExit::Return);
        }
        self.emit_label(OpKind::Label, done, pos);
        resume.resume(&mut self.homes);
        Ok(StatementExit::Normal)
    }

    /// One handled level spans the entire dispatch. Each selected
    /// clause isolates its own raised result from the remainder.
    fn star_clauses(
        &mut self,
        handlers: &[NodeId],
        original: String,
        position: Position,
    ) -> Lowered<()> {
        let pos = Some(position);
        let raised = self.collection(OpKind::ListNew, Vec::new(), pos).name;
        let mut rest = original.clone();
        let failed = self.exception_label;
        let none = self.literal(&Constant::None, pos).name;
        for &clause in handlers {
            let Node::ExceptHandler {
                type_: Some(kind),
                name,
                body,
            } = self.tree.node(clause)
            else {
                return Err(BodyRefusal::syntax(self.tree, clause));
            };
            let at = self.tree.position(clause).unwrap_or(position);
            let here = Some(at);
            let classes = self.captured_expression(*kind)?;
            let pair = self.emit_value(OpKind::ExceptiongroupMatch, [rest, classes.name], here);
            let zero = self.int(0);
            let one = self.int(1);
            let matched = self.emit_value(OpKind::Index, [pair.clone(), zero], here);
            rest = self.emit_value(OpKind::Index, [pair, one], here);
            let missing = self.emit_value(OpKind::Is, [matched.clone(), none.clone()], here);
            let hit = self.emit_value(OpKind::Not, [missing], here);
            self.begin_if(hit, here);
            self.emit_effect(OpKind::ExceptionContextSet, [matched.clone()], here);
            let bound = self.bind_handler(clause, name.as_deref(), matched, at)?;
            let cleanup = self.label();
            let next = self.label();
            self.start_protected(cleanup, here);
            self.exception_label = cleanup;
            let completed = self.branch(body, at)?;
            self.exception_label = failed;
            if completed == StatementExit::Normal {
                self.emit_label(OpKind::TryEnd, cleanup, here);
                self.end_star_handler(Exit::Normal, bound.clone(), None, &raised, here)?;
                self.emit_label(OpKind::Jump, next, here);
            }
            self.emit_label(OpKind::Label, cleanup, here);
            self.emit_label(OpKind::TryEnd, cleanup, here);
            let thrown = self.take_pending(here);
            self.push(OpIR::new(OpKind::ExceptionPop), here);
            self.end_star_handler(Exit::Raise, bound, Some(thrown), &raised, here)?;
            self.emit_label(OpKind::Label, next, here);
            self.push(OpIR::new(OpKind::EndIf), here);
            self.homes.fill(Home::MaybeUnbound);
            self.current_line = None;
        }
        self.emit_effect(OpKind::ListAppend, [raised.clone(), rest], pos);
        let combined = self.emit_value(OpKind::ExceptiongroupCombine, [original, raised], pos);
        // Publish the merged pending value without a fresh traceback site.
        let mut install = OpIR::new(OpKind::ExceptionSetLast);
        install.args = Some(vec![combined]);
        self.push(install, pos);
        Ok(())
    }

    fn end_star_handler(
        &mut self,
        exit: Exit,
        bound: Option<HandlerName<'t>>,
        thrown: Option<String>,
        raised: &str,
        pos: Option<Position>,
    ) -> Lowered<()> {
        let mut thrown = thrown;
        for action in regions::region_exit(RegionKind::StarHandler, exit).actions {
            match action {
                RegionAction::ClearHandlerName => self.clear_handler_name(bound.clone(), pos)?,
                RegionAction::CollectRaised => self.emit_effect(
                    OpKind::ListAppend,
                    [raised.to_owned(), thrown.take().expect("raised clause")],
                    pos,
                ),
                RegionAction::NextStarClause => {}
                _ => unreachable!("star clause exit"),
            }
        }
        Ok(())
    }

    pub(super) fn finally_pending(&mut self, pos: Option<Position>) -> String {
        let mut observer = OpIR::new(OpKind::ExceptionFinallyPendingObserver);
        observer.cold_mut().exception_source = Some(ExceptionEdgeKind::Unwind);
        self.value(observer, pos).name
    }

    fn take_pending(&mut self, pos: Option<Position>) -> String {
        self.push(OpIR::new(OpKind::ExceptionPush), pos);
        let pending = self.value(OpIR::new(OpKind::ExceptionLastPending), pos);
        // The region owns the observer's MatchRef. Acquire the independent
        // root and clear pending as one transfer at the observer's site.
        // Neither synthetic step begins a new observable source location.
        let error = self.emit_value(OpKind::BindingAlias, [pending.name], None);
        self.push(OpIR::new(OpKind::ExceptionClear), None);
        error
    }

    fn end_handler(
        &mut self,
        handler: i64,
        bound: Option<HandlerName<'t>>,
        exit: Exit,
        pos: Option<Position>,
    ) -> Lowered<()> {
        self.emit_label(OpKind::TryEnd, handler, pos);
        if exit == Exit::Raise {
            // The dispatch or suite guard opens a level only on failure.
            // Release that level before restoring the enclosing caught one.
            self.push(OpIR::new(OpKind::ExceptionPush), pos);
            self.push(OpIR::new(OpKind::ExceptionPop), pos);
        }
        // A task word uses a checked closure store, even when the lexical
        // binding is local. Only ordinary frame homes can be cleared with
        // the original exception still pending.
        let checked = match bound {
            None | Some(HandlerName::Home(_)) => false,
            Some(
                HandlerName::Task(_)
                | HandlerName::Cell(_)
                | HandlerName::Global(_)
                | HandlerName::Namespace(..),
            ) => true,
        };
        let pending = (exit == Exit::Raise && checked).then(|| {
            let error = self.finally_pending(pos);
            self.push(OpIR::new(OpKind::ExceptionClear), pos);
            error
        });
        for action in regions::region_exit(RegionKind::Handler, exit).actions {
            match action {
                RegionAction::ClearHandlerName => self.clear_handler_name(bound.clone(), pos)?,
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
        Ok(())
    }

    fn call_manager_exit(
        &mut self,
        manager: &Manager,
        args: [String; 3],
        pos: Option<Position>,
    ) -> super::Operand {
        match &manager.exit {
            ManagerExit::Pair(pair) => {
                let mut operands = Vec::from(pair.clone());
                operands.extend(args);
                self.call_loaded(operands, None, pos)
            }
            ManagerExit::Suspended(prepared) => {
                for arg in args {
                    self.emit_value(
                        OpKind::CallargsPushPos,
                        [prepared.builder.name.clone(), arg],
                        pos,
                    );
                }
                self.finish_call(prepared.clone(), pos)
            }
        }
    }

    fn close_manager(
        &mut self,
        manager: &Manager,
        exit: Exit,
        pos: Option<Position>,
    ) -> Lowered<()> {
        use RegionAction as A;
        let mut callback = None;
        let mut normal = None;
        let kind = if manager.is_async {
            RegionKind::AsyncWith
        } else {
            RegionKind::With
        };
        for action in regions::region_exit(kind, exit).actions {
            match action {
                A::CloseProtected => self.emit_label(OpKind::TryEnd, manager.handler, pos),
                // The continuation and its owned value remain in the caller.
                A::ParkCompletion | A::ResumeCompletion => {}
                A::CallExitNormal => {
                    let nil = self.literal(&Constant::None, pos).name;
                    normal =
                        Some(self.call_manager_exit(manager, [nil.clone(), nil.clone(), nil], pos));
                }
                A::CallExitException => {
                    let cleanup = self.label();
                    let error = self.take_pending(pos);
                    self.push(OpIR::new(OpKind::ExceptionPop), pos);

                    self.enter_try(cleanup, HandlerLevel::Pushed, pos);
                    self.emit_effect(OpKind::ExceptionContextSet, [error.clone()], pos);
                    let class = self.emit_value(OpKind::TypeOf, [error.clone()], pos);
                    let traceback =
                        self.runtime_call(RuntimeFn::ExceptionTraceback, [error.clone()], pos);
                    let result =
                        self.call_manager_exit(manager, [class, error.clone(), traceback], pos);
                    callback = Some((cleanup, error, result.name));
                }
                A::AwaitExit => {
                    if let Some((cleanup, error, future)) = callback.take() {
                        let result = self.await_operand(super::Operand::owned(future), pos)?;
                        callback = Some((cleanup, error, result.name));
                    } else {
                        self.await_operand(normal.take().expect("normal async exit"), pos)?;
                    }
                }
                A::TestSuppress => {
                    let (cleanup, error, result) =
                        callback.take().expect("exceptional exit result");
                    let propagate = self.emit_value(OpKind::Not, [result], pos);
                    self.regions.pop();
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
                _ => unreachable!("manager exit action"),
            }
        }
        Ok(())
    }
}
