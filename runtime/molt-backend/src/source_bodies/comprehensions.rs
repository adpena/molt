//! PEP 709 uses the enclosing execution frame. Acquire the outer iterator
//! before shadowing any targets. Move each previous binding out of its
//! physical home and restore it even when a later move fails.
use super::{
    BodyRefusal, Emitter, Home, InlineCell, InlineTarget, Lowered, Operand, RuntimeFn,
    SavedInlineHome,
};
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
        let lexical = scopes.scope_of(id).ok_or(BodyRefusal::MissingScope)?;
        let bindings = scopes
            .symbols()
            .inline_bindings(id)
            .ok_or(BodyRefusal::UnresolvedOwner)?;
        let Node::Comprehension { iter, is_async, .. } = tree.node(generators[0]) else {
            unreachable!("generator")
        };
        let iterator = self.acquire_iterator(*iter, *is_async, pos)?;
        let mark = self.inline_slots.len();
        let shadowed = self.shadow_type_slots(bindings.iter().map(|(key, ..)| *key), pos);
        for (key, _, captured) in bindings {
            if let Some(cell) = self
                .type_slots
                .as_ref()
                .filter(|_| shadowed.is_some())
                .and_then(|slots| slots.cell(scopes.symbols(), key))
            {
                let cell = if captured {
                    InlineCell::Fixed(cell)
                } else {
                    InlineCell::Borrowed(cell)
                };
                self.inline_slots
                    .push((key, None, InlineTarget::Cell(cell)));
                continue;
            }
            // A mapping or a separately owned activation cannot lend us
            // one of the emitting function's physical slots.
            let Some(host_key) = self.home(key) else {
                let missing = self.value(OpIR::new(OpKind::Missing), None).name;
                let target = if captured {
                    InlineTarget::Cell(InlineCell::Fixed(self.runtime_call(
                        RuntimeFn::CellNew,
                        [missing],
                        Some(pos),
                    )))
                } else {
                    // Initialize once per evaluation. An inner iterator can read its
                    // target before assignment, including on a later outer iteration.
                    let slot = self.temp();
                    let mut store = OpIR::new(OpKind::StoreVar);
                    store.var = Some(slot.clone());
                    store.args = Some(vec![missing]);
                    self.push(store, Some(pos));
                    InlineTarget::Local { slot, bound: false }
                };
                self.inline_slots.push((key, None, target));
                continue;
            };
            // No slot may grow past the published frame or into its free suffix.
            let slot = *self
                .slots
                .get(&host_key)
                .ok_or(BodyRefusal::MissingCodeLayout)?;
            let offset = self
                .stateful
                .as_ref()
                .map(|frame| {
                    frame
                        .lexical_offsets
                        .get(slot)
                        .copied()
                        .ok_or(BodyRefusal::TaskSlot)
                })
                .transpose()?;
            let kind = self.take_slot_value(slot);
            let published_cell = offset.is_some() && kind == super::SlotValue::Cell;
            let prior = if let Some(offset) = offset {
                let saved = self.task_value(offset, Some(pos)).name;
                // A task publishes each cell once in its prologue. Its slot
                // must contain a cell at every observable point thereafter.
                if !published_cell {
                    let missing = self.value(OpIR::new(OpKind::Missing), None).name;
                    self.store_task_word(offset, missing, Some(pos));
                }
                saved
            } else {
                let mut take = OpIR::new(OpKind::FrameHomeTake);
                take.value = Some(slot as i64);
                self.value(take, Some(pos)).name
            };
            let home = std::mem::replace(&mut self.homes[slot], Home::MaybeUnbound);
            let handler = self.label();
            let outer = std::mem::replace(&mut self.exception_label, handler);
            let saved = SavedInlineHome {
                slot,
                prior,
                home,
                outer,
                kind,
            };
            let target = if captured
                && let Some(address) = self
                    .rebound_cells
                    .iter()
                    .find_map(|&(_, shadow, cell)| shadow.occupies(host_key).then_some(cell))
            {
                let prior_cell = self.load_rebound_cell(address, Some(pos));
                let cell = self.runtime_call(RuntimeFn::CellNew, [prior_cell], Some(pos));
                match address {
                    super::ReboundCell::Frame(index) => {
                        let mut publish = OpIR::new(OpKind::FrameHomeCell);
                        publish.args = Some(vec![cell]);
                        publish.value = Some(index as i64);
                        let view = self.value(publish, Some(pos)).name;
                        self.transport_view(index, view, Some(pos));
                    }
                    super::ReboundCell::Task {
                        closure,
                        index,
                        arity,
                    } => {
                        // Both locals() and the resumed body read this
                        // activation's tuple. Replace the tuple in this
                        // activation, preserving every other cell identity.
                        let tuple = self.task_value(closure, Some(pos)).name;
                        let mut cells = Vec::with_capacity(arity);
                        for i in 0..arity {
                            cells.push(if i == index {
                                cell.clone()
                            } else {
                                let ordinal = self.int(i as i64);
                                self.runtime_call(
                                    RuntimeFn::ClosureCell,
                                    [tuple.clone(), ordinal],
                                    Some(pos),
                                )
                            });
                        }
                        let replacement = self.emit_value(OpKind::TupleNew, cells, Some(pos));
                        self.store_task_word(closure, replacement, Some(pos));
                        if published_cell {
                            self.mark_cell(slot);
                        }
                    }
                }
                // A nested MAKE_CELL can replace this activation’s free cell.
                // Read the address again even for a subsequent capture.
                InlineTarget::Cell(InlineCell::Rebound(address))
            } else if captured || published_cell {
                // A distinct cell per evaluation, shared across iterations.
                let missing = self.value(OpIR::new(OpKind::Missing), None).name;
                let cell = self.runtime_call(RuntimeFn::CellNew, [missing], Some(pos));
                if let Some(frame) = &self.stateful {
                    self.store_task_word(frame.lexical_offsets[slot], cell.clone(), Some(pos));
                    self.mark_cell(slot);
                    if captured {
                        InlineTarget::Cell(InlineCell::Fixed(cell))
                    } else {
                        InlineTarget::Cell(InlineCell::Borrowed(cell))
                    }
                } else {
                    let mut publish = OpIR::new(OpKind::FrameHomeCell);
                    publish.args = Some(vec![cell]);
                    publish.value = Some(slot as i64);
                    self.mark_cell(slot);
                    InlineTarget::Cell(InlineCell::Fixed(self.value(publish, Some(pos)).name))
                }
            } else {
                InlineTarget::Home
            };
            self.inline_slots.push((key, Some(saved), target));
        }
        let result = self.collection(kind, Vec::new(), Some(pos));
        // A deferred evaluator has an entered frame but no source function.
        // Its inlined body still has a lexical scope. Use it for destinations
        // outside the private iteration slots, after evaluating the iterable.
        let host = self.callable_scope;
        if self.evaluating_type && host.is_none() {
            self.callable_scope = Some((scopes, lexical));
        }
        let generated = self.generate_items(
            generators,
            iterator,
            Destination::Collection(&result.name, insert),
            pos,
        );
        self.callable_scope = host;
        generated?;
        while self.inline_slots.len() > mark {
            let Some(SavedInlineHome {
                slot,
                prior,
                home,
                outer,
                kind: restore_kind,
            }) = self.pop_inline_home()
            else {
                continue;
            };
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
        if let Some(shadowed) = shadowed {
            self.restore_type_slots(shadowed, pos);
        }
        Ok(result)
    }

    // Normal exit and refusal unwind the same stack of borrowed slots.
    pub(super) fn pop_inline_home(&mut self) -> Option<SavedInlineHome> {
        let (_, saved, _) = self.inline_slots.pop()?;
        if let Some(home) = &saved {
            self.slot_values[home.slot] = home.kind;
        }
        saved
    }

    fn restore_home(
        &mut self,
        slot: usize,
        value: String,
        kind: super::SlotValue,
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
            let mut store = OpIR::new(match kind {
                super::SlotValue::Cell => OpKind::FrameHomeCell,
                super::SlotValue::Plain => OpKind::FrameHomeStore,
            });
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
