//! The unique function object stored in a cell whose initializer dominates a
//! load. The slot carries the closed namespace and code-rebinding obligations.
//! Individual reads are stamped before independent object documents split.

use crate::call_binding::PythonSignature;
use crate::deterministic_hash::HashMap;
use crate::ir::GlobalSlotRef;
use crate::tir::cfg::CFG;
use crate::tir::dominators::SimpleProgramPoint;
use crate::tir::simple_def_use::{SimpleDefinitionFacts, SimpleDefinitionSite};
use crate::{FunctionIR, FunctionId, OpIR, OpKind};
use std::cell::OnceCell;

fn dominated_cell(op: &OpIR) -> Option<&GlobalSlotRef> {
    if !matches!(op.kind, OpKind::ModuleGetGlobal | OpKind::StaticCellLoad) || op.callee.is_some() {
        return None;
    }
    op.cold()
        .global_slot
        .as_ref()
        .filter(|slot| slot.cell && slot.init_once)
}

fn stored_cell(op: &OpIR) -> Option<(&GlobalSlotRef, &str)> {
    let value_position = match op.kind {
        OpKind::ModuleSetAttr | OpKind::DictSet => 2,
        OpKind::StaticCellSet => 1,
        _ => return None,
    };
    Some((
        op.cold().global_slot.as_ref().filter(|slot| slot.cell)?,
        op.args.as_ref()?.get(value_position)?,
    ))
}

#[derive(Default)]
enum Written {
    #[default]
    Unwritten,
    Function(FunctionId, PythonSignature),
    Ambiguous,
}

pub(super) fn link_reads(functions: &mut [FunctionIR]) -> usize {
    let mut cells: HashMap<String, HashMap<u32, Written>> = HashMap::default();
    for slot in functions
        .iter()
        .flat_map(|function| &function.ops)
        .filter_map(dominated_cell)
    {
        if let Some(indices) = cells.get_mut(&slot.module) {
            indices.entry(slot.index).or_default();
        } else {
            cells
                .entry(slot.module.clone())
                .or_default()
                .entry(slot.index)
                .or_default();
        }
    }
    if cells.is_empty() {
        return 0;
    }
    for function in functions.iter() {
        // Definition availability is needed only for a cell read elsewhere
        // in the program. Build the point graph only for an actual creator.
        let definitions = OnceCell::new();
        let execution = OnceCell::new();
        let creation = |name: &str, store: usize| -> Option<(FunctionId, &PythonSignature)> {
            let definitions = definitions
                .get_or_init(|| SimpleDefinitionFacts::compute(&function.params, &function.ops));
            let definition = definitions.unique_definition(name)?;
            let SimpleDefinitionSite::Operation(index) = definition else {
                return None;
            };
            let op = &function.ops[index];
            if op.kind != OpKind::FuncNew || op.cold().task_kind.is_some() {
                return None;
            }
            let id = op.callee?;
            let signature = op.cold().python_signature.as_ref()?;
            let points =
                execution.get_or_init(|| CFG::build(&function.ops).execution_points(&function.ops));
            points
                .definition_available(definition, SimpleProgramPoint::Before(store))
                .then_some((id, signature))
        };
        for (index, op) in function.ops.iter().enumerate() {
            let Some((slot, value)) = stored_cell(op) else {
                continue;
            };
            let Some(written) = cells
                .get_mut(&slot.module)
                .and_then(|indices| indices.get_mut(&slot.index))
            else {
                continue;
            };
            *written = match written {
                Written::Unwritten => creation(value, index)
                    .map_or(Written::Ambiguous, |(id, signature)| {
                        Written::Function(id, signature.clone())
                    }),
                _ => Written::Ambiguous,
            };
        }
    }
    let mut count = 0;
    for op in functions.iter_mut().flat_map(|function| &mut function.ops) {
        let Some(slot) = dominated_cell(op) else {
            continue;
        };
        if let Some(Written::Function(id, shape)) = cells
            .get(&slot.module)
            .and_then(|indices| indices.get(&slot.index))
        {
            op.callee = Some(*id);
            op.set_cold(|cold| cold.python_signature = Some(shape.clone()));
            count += 1;
        }
    }
    count
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn call_publication_requires_one_available_definition_and_store() {
        let slot = GlobalSlotRef {
            module: "provider".into(),
            index: 2,
            cell: true,
            init_once: false,
        };
        let mut create = OpIR::new(OpKind::FuncNew);
        create.callee = Some(FunctionId(1));
        create.out = Some("captured".into());
        create.set_cold(|cold| {
            cold.python_signature = Some(PythonSignature {
                positional: vec!["value".into()],
                positional_only: 0,
                keyword_only: vec![],
                positional_defaults: 1,
                keyword_only_defaults: vec![],
                var_positional: false,
                var_keyword: false,
            })
        });
        let mut store = OpIR::new(OpKind::ModuleSetAttr);
        store.args = Some(vec!["module".into(), "name".into(), "captured".into()]);
        store.set_cold(|cold| cold.global_slot = Some(slot.clone()));
        let mut read = OpIR::new(OpKind::ModuleGetGlobal);
        read.set_cold(|cold| {
            cold.global_slot = Some(GlobalSlotRef {
                init_once: true,
                ..slot.clone()
            })
        });

        let stamps = |params, ops| {
            let mut rows = [
                FunctionIR {
                    params,
                    ops,
                    ..FunctionIR::default()
                },
                FunctionIR::default(),
                FunctionIR {
                    ops: vec![read.clone()],
                    ..FunctionIR::default()
                },
            ];
            let count = link_reads(&mut rows);
            assert_eq!(count > 0, rows[2].ops[0].callee == Some(FunctionId(1)));
            assert_eq!(count > 0, rows[2].ops[0].cold().python_signature.is_some());
            count
        };
        assert_eq!(stamps(vec![], vec![create.clone(), store.clone()]), 1);
        let mut overwrite = OpIR::new(OpKind::StoreVar);
        overwrite.var = Some("captured".into());
        overwrite.args = Some(vec!["other".into()]);
        assert_eq!(
            stamps(vec![], vec![create.clone(), overwrite, store.clone()]),
            0
        );
        assert_eq!(
            stamps(vec!["captured".into()], vec![create.clone(), store.clone()]),
            0
        );
        assert_eq!(
            stamps(vec![], vec![create.clone(), store.clone(), store.clone()]),
            0
        );
        let mut observe = OpIR::new(OpKind::CheckException);
        observe.value = Some(9);
        let mut handler = OpIR::new(OpKind::Label);
        handler.value = Some(9);
        assert_eq!(stamps(vec![], vec![observe, create, handler, store]), 0);
    }
}

#[cfg(test)]
mod transport_tests {
    use super::*;

    #[test]
    fn cell_spelling_requires_the_published_function_shape() {
        use crate::function_table::{FunctionTable, resolve_function_references};
        let mut read = OpIR::new(OpKind::ModuleGetGlobal);
        read.s_value = Some("provider.f".into());
        let entry = FunctionIR {
            ops: vec![read.clone()],
            ..FunctionIR::default()
        };
        let target = FunctionIR {
            name: "provider.f".into(),
            ..FunctionIR::default()
        };
        let mut rows = [entry.clone(), target.clone()];
        resolve_function_references(&mut rows).unwrap();
        let plain = &rows[0].ops[0];
        assert_eq!(plain.callee, None);
        assert!(plain.reference_symbol(&FunctionTable::of(&rows)).is_none());
        assert_eq!(plain.s_value.as_deref(), Some("provider.f"));

        read.set_cold(|cold| {
            cold.global_slot = Some(GlobalSlotRef {
                module: "provider".into(),
                index: 0,
                cell: true,
                init_once: true,
            });
            cold.python_signature = Some(PythonSignature {
                positional: vec![],
                positional_only: 0,
                keyword_only: vec![],
                positional_defaults: 0,
                keyword_only_defaults: vec![],
                var_positional: false,
                var_keyword: false,
            });
        });
        let mut rows = [
            FunctionIR {
                ops: vec![read.clone()],
                ..entry.clone()
            },
            target,
        ];
        resolve_function_references(&mut rows).unwrap();
        assert_eq!(rows[0].ops[0].callee, Some(FunctionId(1)));
        assert_eq!(rows[0].ops[0].s_value, None);
        assert_eq!(
            rows[0].ops[0].reference_symbol(&FunctionTable::of(&rows)),
            Some("provider.f")
        );

        read.s_value = Some("missing".into());
        let mut rows = [FunctionIR {
            ops: vec![read],
            ..entry
        }];
        assert!(
            resolve_function_references(&mut rows)
                .unwrap_err()
                .contains("missing")
        );
    }
}
