//! Structural patterns are branches in the containing activation. A failed
//! test abandons the tentative operands. A failed guard keeps the bindings.
use super::{BodyRefusal, Emitter, Lowered, Place, StatementExit};
use molt_discovery::{CmpOp, Node, NodeId, Position};
use molt_ir::runtime_fn_generated::RuntimeFn;
use molt_ir::{OpIR, OpKind};

type Captures<'t> = Vec<(&'t str, NodeId, String)>;

impl<'t> Emitter<'t> {
    pub(super) fn match_statement(
        &mut self,
        subject: NodeId,
        cases: &[NodeId],
        pos: Position,
    ) -> Lowered<StatementExit> {
        let value = self.expression(subject)?;
        let value = if matches!(value.backing, super::Backing::Home) || value.borrows {
            self.emit_value(OpKind::BindingAlias, [value.name], Some(pos))
        } else {
            value.name
        };
        let done = self.label();
        let mut exits = Vec::new();
        for &case in cases {
            let Node::MatchCase {
                pattern,
                guard,
                body,
            } = self.tree.node(case)
            else {
                return Err(BodyRefusal::syntax(self.tree, case));
            };
            let next = self.label();
            let before = self.homes.clone();
            let mut captures = Vec::new();
            self.pattern(*pattern, &value, next, &mut captures)?;
            let pattern_pos = self.tree.position(*pattern).unwrap_or(pos);
            for (name, site, binding) in captures {
                self.write_place(Place::Name(name, site), binding, pattern_pos)?;
            }
            if let Some(test) = guard {
                let truth = self.condition(*test)?.name;
                self.pattern_check(truth, next, self.tree.position(*test));
            }
            // The next case may see either the state before the first
            // comparison, or the completed bindings after a false guard.
            let failed = guard.is_some().then(|| self.homes.clone());
            if self.branch(body, pattern_pos)? == StatementExit::Normal {
                exits.push(self.homes.clone());
                self.emit_label(OpKind::Jump, done, Some(pattern_pos));
            }
            self.emit_label(OpKind::Label, next, Some(pattern_pos));
            self.homes = before;
            if let Some(failed) = failed {
                self.join_homes(&failed);
            }
        }
        self.emit_label(OpKind::Label, done, Some(pos));
        for exit in exits {
            self.join_homes(&exit);
        }
        Ok(StatementExit::Normal)
    }

    fn pattern_check(&mut self, truth: String, fail: i64, pos: Option<Position>) {
        let failed = self.emit_value(OpKind::Not, [truth], pos);
        self.begin_if(failed, pos);
        self.emit_label(OpKind::Jump, fail, pos);
        self.push(OpIR::new(OpKind::EndIf), pos);
    }

    fn pattern(
        &mut self,
        id: NodeId,
        value: &str,
        fail: i64,
        bindings: &mut Captures<'t>,
    ) -> Lowered<()> {
        let pos = self.tree.position(id);
        match self.tree.node(id) {
            Node::MatchAs { pattern, name } => {
                if let Some(child) = pattern {
                    self.pattern(*child, value, fail, bindings)?;
                }
                if let Some(name) = name {
                    bindings.push((name, id, value.to_owned()));
                }
            }
            Node::MatchStar { name } => {
                if let Some(name) = name {
                    bindings.push((name, id, value.to_owned()));
                }
            }
            Node::MatchSingleton { value: constant } => {
                let rhs = self.literal(constant, pos);
                let same = self.emit_value(OpKind::Is, [value.to_owned(), rhs.name], pos);
                self.pattern_check(same, fail, pos);
            }
            Node::MatchValue { value: expression } => {
                let rhs = self.expression(*expression)?;
                let result = self.compare_pair(CmpOp::Eq, value.to_owned(), rhs.name, pos);
                let same = self.emit_value(OpKind::Bool, [result.name], pos);
                self.pattern_check(same, fail, pos);
            }
            Node::MatchOr { patterns } => {
                let join = self.label();
                let mut slots: Captures<'t> = Vec::new();
                for (index, &alternative) in patterns.iter().enumerate() {
                    let last = index + 1 == patterns.len();
                    let next = if last { fail } else { self.label() };
                    let mut values = Vec::new();
                    self.pattern(alternative, value, next, &mut values)?;
                    // The symbol table requires equal capture sets. Join
                    // values by the first alternative's order before publishing.
                    if index == 0 {
                        slots.extend(
                            values
                                .iter()
                                .map(|(name, site, _)| (*name, *site, self.temp())),
                        );
                    }
                    for &(_, site, ref slot) in &slots {
                        let key = self.binding(site)?;
                        let offset = values
                            .iter()
                            .position(|&(_, candidate, _)| {
                                self.source.lexical_scopes().symbols().binding_id(candidate)
                                    == Some(key)
                            })
                            .ok_or_else(|| BodyRefusal::syntax(self.tree, id))?;
                        let mut store = OpIR::new(OpKind::StoreVar);
                        store.var = Some(slot.clone());
                        store.args = Some(vec![values.swap_remove(offset).2]);
                        self.push(store, pos);
                    }
                    if !values.is_empty() {
                        return Err(BodyRefusal::syntax(self.tree, id));
                    }
                    if !last {
                        self.emit_label(OpKind::Jump, join, pos);
                        self.emit_label(OpKind::Label, next, pos);
                    }
                }
                self.emit_label(OpKind::Label, join, pos);
                for (name, site, slot) in slots {
                    let mut load = OpIR::new(OpKind::LoadVar);
                    load.var = Some(slot);
                    bindings.push((name, site, self.value(load, pos).name));
                }
            }
            Node::MatchSequence { patterns } => {
                let valid = self.runtime_call(RuntimeFn::MatchSequence, [value.to_owned()], pos);
                self.pattern_check(valid, fail, pos);
                let star = patterns
                    .iter()
                    .position(|&child| matches!(self.tree.node(child), Node::MatchStar { .. }));
                let minimum = patterns.len() - usize::from(star.is_some());
                if star.is_none() || minimum != 0 {
                    self.pattern_length(value, minimum, star.is_some(), fail, pos);
                }
                let tree = self.tree;
                let wildcard = |id| {
                    matches!(
                        tree.node(id),
                        Node::MatchStar { name: None }
                            | Node::MatchAs {
                                pattern: None,
                                name: None
                            }
                    )
                };
                if patterns.iter().all(|&p| wildcard(p)) {
                    return Ok(());
                }
                if let Some(at) = star
                    && wildcard(patterns[at])
                {
                    // An anonymous star needs no list. Fetch just the
                    // observed items and re-read length for each tail index.
                    for (index, &child) in patterns.iter().enumerate() {
                        if wildcard(child) {
                            continue;
                        }
                        let offset = if index < at {
                            self.int(index as i64)
                        } else {
                            let length = self.emit_value(OpKind::Len, [value.to_owned()], pos);
                            let trailing = self.int((patterns.len() - index) as i64);
                            self.emit_value(OpKind::Sub, [length, trailing], pos)
                        };
                        let item = self.emit_value(OpKind::Index, [value.to_owned(), offset], pos);
                        self.pattern(child, &item, fail, bindings)?;
                    }
                } else {
                    let items = self.unpack_items(value.to_owned(), patterns.len(), star, pos);
                    for (&child, item) in patterns.iter().zip(items) {
                        self.pattern(child, &item, fail, bindings)?;
                    }
                }
            }
            Node::MatchMapping {
                keys,
                patterns,
                rest,
            } => {
                let valid = self.runtime_call(RuntimeFn::MatchMapping, [value.to_owned()], pos);
                self.pattern_check(valid, fail, pos);
                if !keys.is_empty() {
                    self.pattern_length(value, keys.len(), true, fail, pos);
                }
                let keys = keys
                    .iter()
                    .map(|&key| self.captured_expression(key).map(|op| op.name))
                    .collect::<Lowered<Vec<_>>>()?;
                if !keys.is_empty() {
                    let tuple = self.collection(OpKind::TupleNew, keys.clone(), pos);
                    let items = self.runtime_call(
                        RuntimeFn::MatchKeys,
                        [value.to_owned(), tuple.name],
                        pos,
                    );
                    self.pattern_items(items, patterns.iter().copied(), fail, bindings, pos)?;
                }
                if let Some(name) = rest {
                    let copy = self.collection(OpKind::DictNew, Vec::new(), pos).name;
                    self.emit_effect(OpKind::DictUnpack, [copy.clone(), value.to_owned()], pos);
                    for key in keys {
                        self.emit_value(OpKind::DelIndex, [copy.clone(), key], pos);
                    }
                    bindings.push((name, id, copy));
                }
            }
            Node::MatchClass {
                cls,
                patterns,
                kwd_attrs,
                kwd_patterns,
            } => {
                let class = self.expression(*cls)?;
                let count = self.int(patterns.len() as i64);
                let names = kwd_attrs.iter().map(|name| self.string(name)).collect();
                let names = self.collection(OpKind::TupleNew, names, pos);
                let items = self.runtime_call(
                    RuntimeFn::MatchClass,
                    [value.to_owned(), class.name, count, names.name],
                    pos,
                );
                self.pattern_items(
                    items,
                    patterns.iter().chain(kwd_patterns).copied(),
                    fail,
                    bindings,
                    pos,
                )?;
            }
            Node::Module { .. }
            | statements!()
            | expressions!()
            | auxiliary!()
            | type_parameters!() => return Err(BodyRefusal::syntax(self.tree, id)),
        }
        Ok(())
    }

    fn pattern_length(
        &mut self,
        value: &str,
        minimum: usize,
        at_least: bool,
        fail: i64,
        pos: Option<Position>,
    ) {
        let length = self.emit_value(OpKind::Len, [value.to_owned()], pos);
        let size = self.int(minimum as i64);
        let test = self.emit_value(
            if at_least { OpKind::Ge } else { OpKind::Eq },
            [length, size],
            pos,
        );
        self.pattern_check(test, fail, pos);
    }

    fn pattern_items(
        &mut self,
        items: String,
        patterns: impl Iterator<Item = NodeId>,
        fail: i64,
        bindings: &mut Captures<'t>,
        pos: Option<Position>,
    ) -> Lowered<()> {
        let none = self.value(OpIR::new(OpKind::ConstNone), pos).name;
        let missing = self.emit_value(OpKind::Is, [items.clone(), none], pos);
        self.begin_if(missing, pos);
        self.emit_label(OpKind::Jump, fail, pos);
        self.push(OpIR::new(OpKind::EndIf), pos);
        for (index, child) in patterns.enumerate() {
            let key = self.int(index as i64);
            let item = self.emit_value(OpKind::Index, [items.clone(), key], pos);
            self.pattern(child, &item, fail, bindings)?;
        }
        Ok(())
    }
}
