//! The source loop owns the iterator, frame slots and continuation. Kernels
//! can only consume a callback-free prefix or decline before the first effect.
use super::{
    CmpOp, Constant, ContainerMethod, Emitter, Home, Lowered, Node, NodeId, OpIR, OpKind, Operator,
    Position, StatementExit,
};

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
