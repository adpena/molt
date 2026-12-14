//! Admission of the physical payload supplied for a compiler-issued poll body.

use super::{BodyRefusal, Lowered};
use molt_codegen_abi::SEQUENCE_STORAGE_WORD_BYTES;
use molt_codegen_abi::task_site::TaskConstructorLayout;
use molt_ir::call_binding::PythonSignature;
use molt_ir::compiled_declaration::CodeExecutionKind;
use molt_ir::tir::op_kinds_generated::{ExceptionEdgeKind, kind_defers_source_exception_check};
use molt_ir::{OpIR, OpKind};
use std::collections::BTreeSet;

pub struct TaskLocal {
    pub name: String,
    pub offset: u64,
    pub cell: Option<u32>,
}

pub(super) struct TaskLocals {
    pub slots: Vec<TaskLocal>,
    // In 3.15 .0 retains the iterable. A hidden word immediately
    // following it owns the iterator already obtained by the caller.
    pub prepared_iterator: Option<i64>,
}

pub(super) struct TaskLayout {
    pub prepared_iterator: Option<i64>,
    pub kind: CodeExecutionKind,
    pub size: i64,
    pub parameters: usize,
    pub vararg_slot: Option<u32>,
    pub slots: Vec<TaskLocal>,
    pub free: Vec<String>,
    pub closure_offset: Option<u64>,
}

impl TaskLayout {
    pub(super) fn constructor(kind: CodeExecutionKind) -> Lowered<TaskConstructorLayout> {
        match kind {
            CodeExecutionKind::Generator => Ok(TaskConstructorLayout::generator()),
            CodeExecutionKind::Coroutine => Ok(TaskConstructorLayout::coroutine()),
            CodeExecutionKind::AsyncGenerator => Ok(TaskConstructorLayout::async_generator()),
            CodeExecutionKind::Direct => Err(BodyRefusal::ExecutionKind),
        }
    }

    pub fn admit(
        kind: CodeExecutionKind,
        parameters: &[String],
        signature: &PythonSignature,
        variables: &[String],
        free: &[String],
        locals: TaskLocals,
        ops: &[OpIR],
    ) -> Lowered<Self> {
        let TaskLocals {
            slots,
            prepared_iterator,
        } = locals;
        let mut switches = ops.iter().filter(|op| op.kind == OpKind::StateSwitch);
        let size = switches
            .next()
            .and_then(|op| op.value)
            .filter(|size| {
                *size >= 0
                    && size % SEQUENCE_STORAGE_WORD_BYTES as i64 == 0
                    && switches.next().is_none()
            })
            .ok_or(BodyRefusal::DeclarationLayout)?;
        let constructor = Self::constructor(kind)?;
        let has_closure = !free.is_empty();
        let control = constructor.payload_base_offset() as u64;
        let closure_offset = has_closure.then_some(control);
        let base = constructor.required_closure_size(0, has_closure) as u64;
        let minimum = constructor.required_closure_size(parameters.len(), has_closure) as u64;
        let extent = u64::try_from(size).map_err(|_| BodyRefusal::DeclarationLayout)?;
        if extent < minimum
            || !slots
                .get(..parameters.len())
                .is_some_and(|prefix| prefix.iter().map(|slot| &slot.name).eq(parameters))
        {
            return Err(BodyRefusal::DeclarationLayout);
        }
        if let Some(offset) = prepared_iterator
            && (parameters.len() != 1
                || offset != (base + 8) as i64
                || offset as u64 >= extent
                || slots.iter().any(|slot| slot.offset == offset as u64))
        {
            return Err(BodyRefusal::DeclarationLayout);
        }
        let known: BTreeSet<_> = variables.iter().map(String::as_str).collect();
        let mut names = BTreeSet::new();
        let mut cells = Vec::new();
        let mut previous = None;
        for (index, slot) in slots.iter().enumerate() {
            if !known.contains(slot.name.as_str())
                || !names.insert(slot.name.as_str())
                || slot.offset < base
                || slot.offset >= extent
                || slot.offset % SEQUENCE_STORAGE_WORD_BYTES as u64 != 0
                || previous.is_some_and(|offset| offset >= slot.offset)
                || (index < parameters.len()
                    && slot.offset != base + index as u64 * SEQUENCE_STORAGE_WORD_BYTES as u64)
            {
                return Err(BodyRefusal::DeclarationLayout);
            }
            previous = Some(slot.offset);
            cells.extend(slot.cell);
        }
        cells.sort_unstable();
        if cells
            .iter()
            .copied()
            .map(u64::from)
            .ne(0..cells.len() as u64)
        {
            return Err(BodyRefusal::DeclarationLayout);
        }
        Ok(Self {
            prepared_iterator,
            kind,
            size,
            parameters: parameters.len(),
            vararg_slot: if free.is_empty()
                && signature.keyword_only.is_empty()
                && !signature.var_keyword
                && signature.var_positional
            {
                Some(
                    u32::try_from(signature.positional.len())
                        .map_err(|_| BodyRefusal::DeclarationLayout)?,
                )
            } else {
                None
            },
            slots,
            free: free.to_vec(),
            closure_offset,
        })
    }

    pub fn kind_name(&self) -> &'static str {
        match self.kind {
            CodeExecutionKind::Generator => "generator",
            CodeExecutionKind::Coroutine => "coroutine",
            CodeExecutionKind::AsyncGenerator => "async_generator",
            CodeExecutionKind::Direct => unreachable!("admitted task execution"),
        }
    }
    pub fn stamp_constructor(&self, constructor: &mut OpIR) {
        let cold = constructor.cold_mut();
        cold.task_kind = Some(self.kind_name().into());
        cold.task_closure_size = Some(self.size);
        cold.task_vararg_slot = self.vararg_slot;
    }

    /// Install this layout using the existing runtime registration ABI.
    /// Each tuple build has the same exceptional successor as registration.
    pub fn emit_registration(
        &self,
        mut register: OpIR,
        failure: i64,
        ops: &mut Vec<OpIR>,
    ) -> Lowered<()> {
        let Some([initial_names, initial_layout]) = register.args.as_deref() else {
            return Err(BodyRefusal::DeclarationLayout);
        };
        let name_base = format!("__task_locals_{initial_names}_{initial_layout}");
        let mut next = 0_usize;
        let mut emit = |mut op: OpIR| {
            // A failed tuple allocation must reach the class cleanup before
            // the registrations' runtime schema check can replace its error.
            let checked =
                op.kind == OpKind::TupleNew || !kind_defers_source_exception_check(op.kind);
            let output = format!("{name_base}_{next}");
            next += 1;
            op.out = Some(output.clone());
            op.source_line = register.source_line;
            op.col_offset = register.col_offset;
            op.end_col_offset = register.end_col_offset;
            ops.push(op);
            if checked {
                let mut check = OpIR::new(OpKind::CheckException);
                check.value = Some(failure);
                check.exception_edge = Some(ExceptionEdgeKind::Origin);
                ops.push(check);
            }
            output
        };
        let number = |value| {
            let mut op = OpIR::new(OpKind::Const);
            op.value = Some(value);
            op
        };
        let tuple = |values| {
            let mut op = OpIR::new(OpKind::TupleNew);
            op.args = Some(values);
            op
        };
        let names = self
            .slots
            .iter()
            .map(|slot| slot.name.as_str())
            .chain(self.free.iter().map(String::as_str))
            .map(|name| {
                let mut op = OpIR::new(OpKind::ConstStr);
                op.s_value = Some(name.to_owned());
                emit(op)
            })
            .collect();
        let names = emit(tuple(names));
        let offsets = self
            .slots
            .iter()
            .map(|slot| emit(number(slot.offset as i64)))
            .collect();
        let offsets = emit(tuple(offsets));
        let cells = self
            .slots
            .iter()
            .map(|slot| emit(number(slot.cell.map_or(-1, i64::from))))
            .collect();
        let cells = emit(tuple(cells));
        let count = emit(number(self.parameters as i64));
        let closure = emit(self.closure_offset.map_or_else(
            || OpIR::new(OpKind::ConstNone),
            |offset| number(offset as i64),
        ));
        let iterator = emit(
            self.prepared_iterator
                .map_or_else(|| OpIR::new(OpKind::ConstNone), number),
        );
        let layout = emit(tuple(vec![count, offsets, cells, closure, iterator]));
        register.args = Some(vec![names, layout]);
        ops.push(register);
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn poll_extent_and_class_cell_bind_the_existing_runtime_layout() {
        let mut dispatch = OpIR::new(OpKind::StateSwitch);
        let control = molt_codegen_abi::GENERATOR_CONTROL_BYTES as u64;
        dispatch.value = Some((control + 24) as i64);
        let names = ["self".to_owned(), "item".to_owned()];
        let free = ["__class__".to_owned()];
        let signature = PythonSignature {
            positional: vec![names[0].clone()],
            positional_only: 1,
            keyword_only: Vec::new(),
            positional_defaults: 0,
            keyword_only_defaults: Vec::new(),
            var_positional: false,
            var_keyword: false,
        };
        let slots = |offset| {
            vec![
                TaskLocal {
                    name: names[0].clone(),
                    offset: control + 8,
                    cell: None,
                },
                TaskLocal {
                    name: names[1].clone(),
                    offset,
                    cell: Some(0),
                },
            ]
        };
        let admit = |offset| {
            TaskLayout::admit(
                CodeExecutionKind::AsyncGenerator,
                &names[..1],
                &signature,
                &names,
                &free,
                TaskLocals {
                    slots: slots(offset),
                    prepared_iterator: None,
                },
                std::slice::from_ref(&dispatch),
            )
        };
        assert!(admit(control + 16).is_ok());
        assert!(admit(control + 24).is_err(), "one-past payload");
        assert!(admit(control + 8).is_err(), "parameter alias");
        assert!(admit(control + 17).is_err(), "unaligned local");

        let admitted = admit(control + 16).unwrap_or_else(|_| panic!("valid class poll layout"));
        let mut constructor = OpIR::new(OpKind::FuncNewClosure);
        admitted.stamp_constructor(&mut constructor);
        assert_eq!(
            constructor.cold().task_kind.as_deref(),
            Some("async_generator")
        );
        assert_eq!(constructor.cold().task_closure_size, dispatch.value);
        assert!(!constructor.direct_shape);
        let mut register = OpIR::new(OpKind::StatefulLocalsRegister);
        register.s_value = Some("compiled_class_poll".into());
        register.args = Some(vec!["reserved_names".into(), "reserved_layout".into()]);
        let mut ops = Vec::new();
        admitted.emit_registration(register, 7, &mut ops).unwrap();
        assert_eq!(
            ops.last().unwrap().s_value.as_deref(),
            Some("compiled_class_poll")
        );
        let checked_tuples = ops.windows(2).filter(|pair| {
            pair[0].kind == OpKind::TupleNew
                && pair[1].kind == OpKind::CheckException
                && pair[1].value == Some(7)
        });
        assert_eq!(checked_tuples.count(), 4);
    }
}
