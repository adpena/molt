//! PEP 709 uses the enclosing execution frame. Acquire the outer iterator
//! before shadowing any targets. Move each previous binding out of its
//! physical home and restore it even when a later move fails.
use super::{BodyRefusal, Emitter, Home, InlineTarget, Lowered, Operand, RuntimeFn};
use molt_discovery::{Node, NodeId, Position};
use molt_ir::{OpIR, OpKind};

#[derive(Clone, Copy)]
enum Insert {
    Single(OpKind, NodeId),
    Pair(NodeId, NodeId),
}

#[derive(Clone, Copy)]
enum Destination<'a> {
    Collection(&'a str, Insert),
    Yield(NodeId),
}

impl Emitter<'_> {
    pub(super) fn comprehension(&mut self, id: NodeId) -> Lowered<Operand> {
        let tree = self.tree;
        let pos = tree
            .position(id)
            .ok_or_else(|| BodyRefusal::syntax(tree, id))?;
        let (kind, insert, generators) = match tree.node(id) {
            Node::ListComp { elt, generators } | Node::SetComp { elt, generators } => {
                let list = matches!(tree.node(id), Node::ListComp { .. });
                let (kind, add, extend) = if list {
                    (OpKind::ListNew, OpKind::ListAppend, OpKind::ListExtend)
                } else {
                    (OpKind::SetNew, OpKind::SetAdd, OpKind::SetUpdate)
                };
                let insert = if let Node::Starred { value, .. } = tree.node(*elt) {
                    Insert::Single(extend, *value)
                } else {
                    Insert::Single(add, *elt)
                };
                (kind, insert, generators)
            }
            Node::DictComp {
                key,
                value,
                generators,
            } => {
                let insert = match value {
                    Some(value) => Insert::Pair(*key, *value),
                    None => Insert::Single(OpKind::DictUnpack, *key),
                };
                (OpKind::DictNew, insert, generators)
            }
            Node::Module { .. }
            | statements!()
            | Node::BoolOp { .. }
            | Node::NamedExpr { .. }
            | Node::BinOp { .. }
            | Node::UnaryOp { .. }
            | Node::Lambda { .. }
            | Node::IfExp { .. }
            | Node::Dict { .. }
            | Node::Set { .. }
            | Node::GeneratorExp { .. }
            | Node::Await { .. }
            | Node::Yield { .. }
            | Node::YieldFrom { .. }
            | Node::Compare { .. }
            | Node::Call { .. }
            | Node::FormattedValue { .. }
            | Node::Interpolation { .. }
            | Node::JoinedStr { .. }
            | Node::TemplateStr { .. }
            | Node::Constant { .. }
            | Node::Attribute { .. }
            | Node::Subscript { .. }
            | Node::Starred { .. }
            | Node::Name { .. }
            | Node::List { .. }
            | Node::Tuple { .. }
            | Node::Slice { .. }
            | auxiliary!()
            | patterns!()
            | type_parameters!() => unreachable!("materialized comprehension"),
        };
        let scopes = self.source.lexical_scopes();
        let scope = scopes.scope(scopes.scope_of(id).ok_or(BodyRefusal::DeclarationLayout)?);
        let bindings = &scope
            .regions
            .as_ref()
            .ok_or(BodyRefusal::DeclarationLayout)?
            .parameters;
        let Node::Comprehension { iter, is_async, .. } = tree.node(generators[0]) else {
            unreachable!("generator")
        };
        let iterator = self.acquire_iterator(*iter, *is_async, pos)?;
        let mut restore = Vec::with_capacity(bindings.len());
        let mark = self.inline_slots.len();
        for name in bindings {
            let captured = scope.cells.contains(name);
            // Namespace frames keep their ordinary bindings in a mapping.
            // The inlined target has a private slot, never a mapping entry.
            if self.module.is_some() {
                let target = if captured {
                    let missing = self.value(OpIR::new(OpKind::Missing), None).name;
                    InlineTarget::Cell(self.runtime_call(RuntimeFn::CellNew, [missing], Some(pos)))
                } else {
                    InlineTarget::Local(self.temp())
                };
                self.inline_slots.push((name, target));
                continue;
            }
            let slot = self.local_slot(name);
            let prior = if let Some(frame) = &self.stateful {
                let offset = *frame
                    .lexical_offsets
                    .get(slot)
                    .ok_or(BodyRefusal::DeclarationLayout)?;
                let saved = self.task_value(offset, Some(pos)).name;
                let missing = self.value(OpIR::new(OpKind::Missing), None).name;
                self.store_task_word(offset, missing, Some(pos));
                saved
            } else {
                let mut take = OpIR::new(OpKind::FrameHomeTake);
                take.value = Some(slot as i64);
                self.value(take, Some(pos)).name
            };
            let home = std::mem::replace(&mut self.homes[slot], Home::MaybeUnbound);
            let handler = self.label();
            let outer = std::mem::replace(&mut self.exception_label, handler);
            let restore_kind = match self.inline_target(name) {
                Some(InlineTarget::Cell(_)) => OpKind::FrameHomeCell,
                None if self.callable_scope.is_some_and(|(scopes, host)| {
                    scopes.storage(host, name) == super::Storage::Cell(host)
                }) =>
                {
                    OpKind::FrameHomeCell
                }
                _ => OpKind::FrameHomeStore,
            };
            restore.push((slot, prior, home, outer, restore_kind));
            let target = if captured && let Some(address) = self.rebound_cell(name) {
                let prior_cell = self.load_rebound_cell(address, Some(pos));
                let cell = self.runtime_call(RuntimeFn::CellNew, [prior_cell], Some(pos));
                match address {
                    super::ReboundCell::Frame(index) => {
                        let mut publish = OpIR::new(OpKind::FrameHomeCell);
                        publish.args = Some(vec![cell]);
                        publish.value = Some(index as i64);
                        let view = self.value(publish, Some(pos)).name;
                        self.transport_view(index, view.clone(), Some(pos));
                        InlineTarget::Cell(view)
                    }
                    super::ReboundCell::Task(offset) => {
                        self.store_task_word(offset, cell.clone(), Some(pos));
                        InlineTarget::Cell(cell)
                    }
                }
            } else if captured {
                // A distinct cell per evaluation, shared across iterations.
                let missing = self.value(OpIR::new(OpKind::Missing), None).name;
                let cell = self.runtime_call(RuntimeFn::CellNew, [missing], Some(pos));
                if let Some(frame) = &self.stateful {
                    self.store_task_word(frame.lexical_offsets[slot], cell.clone(), Some(pos));
                    InlineTarget::Cell(cell)
                } else {
                    let mut publish = OpIR::new(OpKind::FrameHomeCell);
                    publish.args = Some(vec![cell]);
                    publish.value = Some(slot as i64);
                    InlineTarget::Cell(self.value(publish, Some(pos)).name)
                }
            } else {
                InlineTarget::Home
            };
            self.inline_slots.push((name, target));
        }
        let result = self.collection(kind, Vec::new(), Some(pos));
        self.generate_items(
            generators,
            iterator,
            Destination::Collection(&result.name, insert),
            pos,
        )?;
        self.inline_slots.truncate(mark);
        for (slot, prior, home, outer, restore_kind) in restore.into_iter().rev() {
            self.homes[slot] = home;
            let failed = std::mem::replace(&mut self.exception_label, outer);
            let done = self.label();
            self.restore_home(slot, prior.clone(), restore_kind, pos, false);
            self.emit_label(OpKind::Jump, done, Some(pos));
            self.emit_label(OpKind::Label, failed, Some(pos));
            self.restore_home(slot, prior, restore_kind, pos, true);
            self.emit_label(OpKind::Jump, outer, Some(pos));
            self.emit_label(OpKind::Label, done, Some(pos));
        }
        Ok(result)
    }

    fn restore_home(
        &mut self,
        slot: usize,
        value: String,
        kind: OpKind,
        pos: Position,
        unwind: bool,
    ) {
        // The saved word already owns its reference. Restoration must
        // preserve any pending exception while releasing the shadow.
        let mut store = if let Some(frame) = &self.stateful {
            let mut store = OpIR::new(OpKind::ClosureStore);
            store.value = Some(frame.lexical_offsets[slot]);
            store.args = Some(vec!["self".into(), value]);
            store
        } else {
            let mut store = OpIR::new(kind);
            store.value = Some(slot as i64);
            store.args = Some(vec![value]);
            store.out = Some(self.temp());
            store
        };
        if unwind {
            store.cold_mut().exception_source = Some(super::ExceptionEdgeKind::Unwind);
        }
        let view = store.out.clone();
        self.push(store, Some(pos));
        if let Some(view) = view {
            self.transport_view(slot, view, Some(pos));
        }
    }

    pub(super) fn generate_expression(
        &mut self,
        generators: &[NodeId],
        elt: NodeId,
        pos: Position,
        offset: i64,
    ) -> Lowered<()> {
        let iterator = self.task_value(offset, Some(pos)).name;
        self.generate_items(generators, iterator, Destination::Yield(elt), pos)
    }

    fn generate_items(
        &mut self,
        generators: &[NodeId],
        iterator: String,
        destination: Destination<'_>,
        pos: Position,
    ) -> Lowered<()> {
        let tree = self.tree;
        let Node::Comprehension {
            target,
            ifs,
            is_async,
            ..
        } = tree.node(generators[0])
        else {
            return Err(BodyRefusal::syntax(tree, generators[0]));
        };
        let entry = self.begin_iteration(*target, &iterator, *is_async, pos)?;
        for &test in ifs {
            let condition = self.condition(test)?;
            self.begin_if(condition.name, Some(pos));
        }
        if let Some(&nested) = generators.get(1) {
            let Node::Comprehension { iter, is_async, .. } = tree.node(nested) else {
                unreachable!("generator")
            };
            let next = self.acquire_iterator(*iter, *is_async, pos)?;
            self.generate_items(&generators[1..], next, destination, pos)?;
        } else {
            match destination {
                Destination::Yield(id) => {
                    self.yield_task(Some(id), tree.position(id))?;
                }
                Destination::Collection(result, Insert::Single(kind, id)) => {
                    let item = self.captured_expression(id)?;
                    self.emit_effect(kind, [result.to_owned(), item.name], Some(pos));
                }
                Destination::Collection(result, Insert::Pair(key, value)) => {
                    let key = self.captured_expression(key)?;
                    let value = self.captured_expression(value)?;
                    self.emit_effect(
                        OpKind::DictSet,
                        [result.to_owned(), key.name, value.name],
                        Some(pos),
                    );
                }
            }
        }
        for _ in ifs {
            self.push(OpIR::new(OpKind::EndIf), Some(pos));
        }
        self.finish_loop(&[], &[], entry, Some(iterator), pos)?;
        Ok(())
    }
}
