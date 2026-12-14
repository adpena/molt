//! The source loop owns the iterator, frame slots and continuation. Kernels
//! can only consume a callback-free prefix or decline before the first effect.
use super::{
    CmpOp, Constant, ContainerMethod, Emitter, Home, Lowered, Node, NodeId, OpIR, OpKind, Operator,
    Position, StatementExit,
};

use molt_codegen_abi::BuiltinTypeTag;
use molt_python_identity::{PythonIdentity, builtin_identity};

pub(super) struct Counted {
    index: NodeId,
    bound: i64,
    fill: Option<(NodeId, i64)>,
}

pub(super) struct Reduction {
    item: NodeId,
    accumulator: NodeId,
    kind: OpKind,
}

pub(super) struct SplitCount {
    line: NodeId,
    separator: Option<NodeId>,
    dictionary: NodeId,
    delta: NodeId,
}

impl Emitter<'_> {
    fn small_int(&self, id: NodeId) -> Option<i64> {
        let Node::Constant {
            value: Constant::Int(n),
        } = self.tree.node(id)
        else {
            return None;
        };
        let range = super::IntRange::INLINE;
        n.as_i64().filter(|n| (range.lo..=range.hi).contains(n))
    }

    pub(super) fn counted_loop(&self, test: NodeId, body: &[NodeId]) -> Option<Counted> {
        if self.writable_frame {
            return None;
        }
        let Node::Compare {
            left,
            ops,
            comparators,
        } = self.tree.node(test)
        else {
            return None;
        };
        let ([CmpOp::Lt], [limit]) = (ops.as_slice(), comparators.as_slice()) else {
            return None;
        };
        let index = self.stable_slot(*left)?;
        let bound = self.small_int(self.reaching_value(*limit))?;
        let (&increment, prefix) = body.split_last()?;
        let (target, step) = match self.tree.node(increment) {
            Node::AugAssign {
                target,
                op: Operator::Add,
                value,
            } => (*target, *value),
            Node::Assign { targets, value, .. } => {
                let [target] = targets.as_slice() else {
                    return None;
                };
                let Node::BinOp {
                    left,
                    op: Operator::Add,
                    right,
                } = self.tree.node(*value)
                else {
                    return None;
                };
                if self.fast_slot(*left)? != index {
                    return None;
                }
                (*target, *right)
            }
            _ => return None,
        };
        if self.fast_slot(target)? != index
            || self.small_int(step)? != 1
            || self.fast_slot(*limit) == Some(index)
        {
            return None;
        }
        let fill = self.byte_fill(prefix, index, bound);
        // The two arms may duplicate a straight-line body only. No local
        // assignment in the prefix may replace the induction or its bound.
        if fill.is_none() {
            for &statement in prefix {
                if !matches!(
                    self.tree.node(statement),
                    Node::Expr { .. } | Node::Assign { .. } | Node::AugAssign { .. } | Node::Pass
                ) || !self.counted_body_safe(statement, index, self.fast_slot(*limit))
                {
                    return None;
                }
            }
        }
        Some(Counted {
            index: *left,
            bound,
            fill,
        })
    }

    fn counted_body_safe(&self, site: NodeId, index: usize, limit: Option<usize>) -> bool {
        if molt_discovery::lexical::is_definition(self.tree, site) {
            return false;
        }
        let node = self.tree.node(site);
        if matches!(
            node,
            Node::NamedExpr { .. }
                | Node::Yield { .. }
                | Node::YieldFrom { .. }
                | Node::Await { .. }
        ) {
            return false;
        }
        if let Node::Name {
            ctx: super::Ctx::Store,
            ..
        } = node
        {
            return self
                .fast_slot(site)
                .is_some_and(|slot| slot != index && Some(slot) != limit);
        }
        let mut safe = true;
        node.for_each_child(|child| safe = safe && self.counted_body_safe(child, index, limit));
        safe
    }

    fn byte_fill(&self, body: &[NodeId], index: usize, bound: i64) -> Option<(NodeId, i64)> {
        let [statement] = body else { return None };
        let Node::Assign { targets, value, .. } = self.tree.node(*statement) else {
            return None;
        };
        let [target] = targets.as_slice() else {
            return None;
        };
        let Node::Subscript {
            value: data, slice, ..
        } = self.tree.node(*target)
        else {
            return None;
        };
        if self.fast_slot(*slice)? != index || self.stable_slot(*data)? == index {
            return None;
        }
        let Node::Call {
            func,
            args,
            keywords,
        } = self.tree.node(self.reaching_value(*data))
        else {
            return None;
        };
        let Node::Name { id, .. } = self.tree.node(*func) else {
            return None;
        };
        let [size] = args.as_slice() else { return None };
        if !keywords.is_empty()
            || builtin_identity(id)?.0 != PythonIdentity::BUILTIN_BYTEARRAY
            || !self.guardable_builtin(id)
            || self.small_int(self.reaching_value(*size))? < bound
        {
            return None;
        }
        let byte = self.small_int(*value)?;
        u8::try_from(byte).ok()?;
        Some((*data, byte))
    }

    fn exact_type(&mut self, value: &str, tag: BuiltinTypeTag, pos: Position) -> String {
        let actual = self.emit_value(OpKind::TypeOf, [value.to_owned()], Some(pos));
        let tag = self.int(tag as i64);
        let expected = self.emit_value(OpKind::BuiltinType, [tag], Some(pos));
        self.emit_value(OpKind::Is, [actual, expected], Some(pos))
    }

    fn require_iteration(&mut self, condition: String, pos: Position) {
        let mut done = OpIR::new(OpKind::LoopBreakIfFalse);
        done.args = Some(vec![condition]);
        self.push(done, Some(pos));
    }

    pub(super) fn emit_counted_loop(
        &mut self,
        plan: Counted,
        test: NodeId,
        body: &[NodeId],
        pos: Position,
    ) -> Lowered<StatementExit> {
        let Node::Name { id, .. } = self.tree.node(plan.index) else {
            unreachable!()
        };
        let limit = self.int(plan.bound);
        if let Some((data, byte)) = plan.fill {
            // Bound the interval between pending-work observations. Exact
            // length and class are properties of the live values on each
            // pass, even when an earlier constructor selected this shape.
            let entry = self.begin_loop(pos);
            let buffer = self.speculative_home(data, pos);
            let start = self.speculative_home(plan.index, pos);
            for (value, tag) in [(&buffer, BuiltinTypeTag::ByteArray), (&start, BuiltinTypeTag::Int)] {
                let exact = self.exact_type(value, tag, pos);
                self.require_iteration(exact, pos);
            }
            let zero = self.int(0);
            let length = self.emit_value(OpKind::Len, [buffer.clone()], Some(pos));
            for (kind, a, b) in [
                (OpKind::Le, zero, start.clone()),
                (OpKind::Lt, start.clone(), limit.clone()),
                (OpKind::Le, limit.clone(), length),
            ] {
                let valid = self.emit_value(kind, [a, b], Some(pos));
                self.require_iteration(valid, pos);
            }
            let chunk = self.int(1 << 20);
            let end = self.emit_value(OpKind::Add, [start.clone(), chunk], Some(pos));
            let short = self.emit_value(OpKind::Lt, [end.clone(), limit.clone()], Some(pos));
            self.begin_if(short.clone(), Some(pos));
            self.push(OpIR::new(OpKind::Else), Some(pos));
            self.push(OpIR::new(OpKind::EndIf), Some(pos));
            let stop = self.emit_value(OpKind::Phi, [end, limit], None);
            let byte = self.int(byte);
            self.emit_effect(
                OpKind::BytearrayFillRange,
                [buffer, start, stop.clone(), byte],
                Some(pos),
            );
            self.store_fast_name(id, stop, Some(pos));
            self.require_iteration(short, pos);
            self.push(OpIR::new(OpKind::LoopContinue), Some(pos));
            self.push(OpIR::new(OpKind::LoopEnd), Some(pos));
            self.join_homes(&entry);
            return self.ordinary_while(test, body, &[], pos);
        }

        let start = self.expression(plan.index)?.name;
        let exact = self.exact_type(&start, BuiltinTypeTag::Int, pos);
        self.begin_if(exact, Some(pos));
        let before = self.homes.clone();
        let one = self.int(1);
        let entry = self.begin_loop(pos);
        let index = self.emit_value(OpKind::LoopIndexStart, [start], Some(pos));
        let runs = self.emit_value(OpKind::Lt, [index.clone(), limit], Some(pos));
        self.require_iteration(runs, pos);
        let (&increment, prefix) = body.split_last().expect("unit increment");
        self.branch(prefix, pos)?;
        let site = self.statement_line(increment)?;
        let next = self.emit_value(OpKind::Add, [index.clone(), one], Some(site));
        self.store_fast_name(id, next.clone(), Some(site));
        let mut advance = OpIR::new(OpKind::LoopIndexNext);
        advance.args = Some(vec![next]);
        advance.out = Some(index);
        self.push(advance, Some(site));
        self.push(OpIR::new(OpKind::LoopContinue), Some(pos));
        self.push(OpIR::new(OpKind::LoopEnd), Some(pos));
        self.join_homes(&entry);
        self.push(OpIR::new(OpKind::Else), Some(pos));
        let counted = std::mem::replace(&mut self.homes, before);
        self.ordinary_while(test, body, &[], pos)?;
        self.push(OpIR::new(OpKind::EndIf), Some(pos));
        self.join_homes(&counted);
        Ok(StatementExit::Normal)
    }

    pub(super) fn reduction(
        &self,
        item: NodeId,
        iter: NodeId,
        body: &[NodeId],
    ) -> Option<Reduction> {
        let [statement] = body else { return None };
        let item_slot = self.fast_slot(item)?;
        // These iterators cannot enter the numeric kernel. A stale hint
        // can only forgo the prefix, never select an unchecked operation.
        if matches!(
            self.tree.node(self.reaching_value(iter)),
            Node::Set { .. } | Node::Dict { .. } | Node::Constant { .. }
        ) {
            return None;
        }
        let arithmetic = |op: &Operator| match op {
            Operator::Add => Some(OpKind::VecSum),
            Operator::Mult => Some(OpKind::VecProd),
            _ => None,
        };
        let (accumulator, kind) = match self.tree.node(*statement) {
            Node::AugAssign { target, op, value } if self.fast_slot(*value) == Some(item_slot) => {
                (*target, arithmetic(op)?)
            }
            Node::Assign { targets, value, .. } => {
                let [target] = targets.as_slice() else {
                    return None;
                };
                let Node::BinOp { left, op, right } = self.tree.node(*value) else {
                    return None;
                };
                let acc = self.fast_slot(*target)?;
                let operands = (self.fast_slot(*left)?, self.fast_slot(*right)?);
                if operands != (acc, item_slot) && operands != (item_slot, acc) {
                    return None;
                }
                (*target, arithmetic(op)?)
            }
            Node::If { test, body, orelse } if orelse.is_empty() => {
                let [assignment] = body.as_slice() else {
                    return None;
                };
                let Node::Assign { targets, value, .. } = self.tree.node(*assignment) else {
                    return None;
                };
                let [target] = targets.as_slice() else {
                    return None;
                };
                let Node::Compare {
                    left,
                    ops,
                    comparators,
                } = self.tree.node(*test)
                else {
                    return None;
                };
                let ([op], [right]) = (ops.as_slice(), comparators.as_slice()) else {
                    return None;
                };
                let acc = self.fast_slot(*target)?;
                if self.fast_slot(*value)? != item_slot {
                    return None;
                }
                let operands = (self.fast_slot(*left)?, self.fast_slot(*right)?);
                let smaller = match op {
                    CmpOp::Lt => operands,
                    CmpOp::Gt => (operands.1, operands.0),
                    _ => return None,
                };
                (
                    *target,
                    if smaller == (item_slot, acc) {
                        OpKind::VecMin
                    } else if smaller == (acc, item_slot) {
                        OpKind::VecMax
                    } else {
                        return None;
                    },
                )
            }
            _ => return None,
        };
        (self.fast_slot(accumulator)? != item_slot).then_some(Reduction {
            item,
            accumulator,
            kind,
        })
    }

    // The kernel admits the missing sentinel for a never-bound target.
    // Reading a possibly missing accumulator here must not raise on an
    // empty iterator. Only the ordinary body reports an unbound read.
    fn speculative_home(&mut self, target: NodeId, pos: Position) -> String {
        let slot = self.fast_slot(target).expect("kernel fast local");
        let mut read = OpIR::new(OpKind::FrameHomeLoad);
        read.value = Some(slot as i64);
        self.value(read, Some(pos)).name
    }

    fn kernel_result(&mut self, outcome: &str, item: i64, pos: Position) -> String {
        let index = self.int(item);
        self.iteration_result(outcome, index, Some(pos))
    }

    pub(super) fn reduce_chunks(&mut self, plan: Reduction, iterator: &str, pos: Position) {
        let entry = self.begin_loop(pos);
        let target = self.speculative_home(plan.item, pos);
        let acc_slot = self
            .fast_slot(plan.accumulator)
            .expect("reduction accumulator");
        let name = self
            .assignment_name(plan.accumulator)
            .expect("fast accumulator");
        let accumulator = if self.homes[acc_slot] == Home::MaybeUnbound || self.writable_frame {
            self.speculative_home(plan.accumulator, pos)
        } else {
            self.load_local(acc_slot, name, Some(pos)).name
        };
        let result = self.emit_value(
            plan.kind,
            [iterator.to_owned(), accumulator, target],
            Some(pos),
        );
        let count = self.kernel_result(&result, 2, pos);
        let zero = self.int(0);
        let consumed = self.emit_value(OpKind::Ne, [count, zero], Some(pos));
        self.begin_if(consumed, Some(pos));
        let last = self.kernel_result(&result, 1, pos);
        self.store_fast_name(
            self.assignment_name(plan.item).expect("fast target"),
            last,
            Some(pos),
        );
        let reduced = self.kernel_result(&result, 0, pos);
        self.store_fast_name(name, reduced, Some(pos));
        self.push(OpIR::new(OpKind::EndIf), Some(pos));
        self.join_homes(&entry);
        let more = self.kernel_result(&result, 3, pos);
        let mut done = OpIR::new(OpKind::LoopBreakIfFalse);
        done.args = Some(vec![more]);
        self.push(done, Some(pos));
        self.push(OpIR::new(OpKind::LoopContinue), Some(pos));
        self.push(OpIR::new(OpKind::LoopEnd), Some(pos));
    }

    pub(super) fn split_count(
        &self,
        item: NodeId,
        iter: NodeId,
        body: &[NodeId],
    ) -> Option<SplitCount> {
        let [statement] = body else { return None };
        let Node::Call {
            func,
            args,
            keywords,
        } = self.tree.node(iter)
        else {
            return None;
        };
        let Node::Attribute {
            value: line, attr, ..
        } = self.tree.node(*func)
        else {
            return None;
        };
        if !keywords.is_empty()
            || ContainerMethod::from_source(attr) != Some(ContainerMethod::Split)
        {
            return None;
        }
        self.stable_slot(*line)?;
        let separator = match args.as_slice() {
            [] => None,
            [sep]
                if matches!(
                    self.tree.node(*sep),
                    Node::Constant {
                        value: Constant::Str(_)
                    }
                ) =>
            {
                Some(*sep)
            }
            _ => return None,
        };
        let Node::Assign { targets, value, .. } = self.tree.node(*statement) else {
            return None;
        };
        let [dictionary, _, delta] =
            self.increment_operands(targets, *value, Some(self.fast_slot(item)?))?;
        Some(SplitCount {
            line: *line,
            separator,
            dictionary,
            delta,
        })
    }

    pub(super) fn emit_split_count(
        &mut self,
        plan: SplitCount,
        item: NodeId,
        iter: NodeId,
        body: &[NodeId],
        pos: Position,
    ) -> Lowered<StatementExit> {
        let old = self.speculative_home(item, pos);
        let line = self.expression(plan.line)?.name;
        let dict = self.expression(plan.dictionary)?.name;
        let delta = self.expression(plan.delta)?.name;
        let result = if let Some(id) = plan.separator {
            let separator = self.expression(id)?.name;
            self.emit_value(
                OpKind::StringSplitSepDictInc,
                [line, separator, dict, delta, old],
                Some(pos),
            )
        } else {
            self.emit_value(
                OpKind::StringSplitWsDictInc,
                [line, dict, delta, old],
                Some(pos),
            )
        };
        let accepted = self.kernel_result(&result, 1, pos);
        self.begin_if(accepted, Some(pos));
        let prior = self.homes.clone();
        let last = self.kernel_result(&result, 0, pos);
        self.assign_target(item, last, pos)?;
        self.push(OpIR::new(OpKind::Else), Some(pos));
        let taken = std::mem::replace(&mut self.homes, prior);
        let iterator = self.acquire_iterator(iter, false, pos)?;
        let entry = self.begin_iteration(item, &iterator, false, pos)?;
        self.finish_loop(body, &[], entry, Some(iterator), pos)?;
        self.push(OpIR::new(OpKind::EndIf), Some(pos));
        self.join_homes(&taken);
        Ok(StatementExit::Normal)
    }
}
