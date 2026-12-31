//! The unique function object stored in a cell whose initializer dominates a
//! load. The slot carries the closed namespace and code-rebinding obligations.
//! Individual reads are stamped before independent object documents split.

use crate::call_binding::PythonSignature;
use crate::deterministic_hash::HashMap;
use crate::ir::GlobalSlotRef;
use crate::tir::cfg::CFG;
use crate::tir::dominators::{SimpleExecutionDominance, SimpleProgramPoint};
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
enum Written<'a> {
    #[default]
    Unwritten,
    Function(FunctionId, &'a PythonSignature),
    Ambiguous,
}

#[derive(Debug, PartialEq)]
pub(crate) struct FunctionCellPublications {
    reads: Vec<(usize, GlobalSlotRef)>,
    writes: Vec<(GlobalSlotRef, Option<Creation>)>,
}

/// The one `func_new` whose result a store publishes.
#[derive(Debug, PartialEq)]
struct Creation {
    operation: usize,
    provider: PublicationProvider,
    signature: PythonSignature,
}

impl Creation {
    fn at(function: &FunctionIR, operation: usize) -> Option<Self> {
        let op = function.ops.get(operation)?;
        if op.kind != OpKind::FuncNew || op.cold().task_kind.is_some() {
            return None;
        }
        Some(Self {
            operation,
            provider: match op.callee {
                Some(id) => PublicationProvider::Bound(id),
                None => PublicationProvider::Symbol(op.s_value.clone()?),
            },
            signature: op.cold().python_signature.clone()?,
        })
    }
}

#[derive(Debug, PartialEq)]
enum PublicationProvider {
    Bound(FunctionId),
    Symbol(String),
}

impl FunctionCellPublications {
    pub(crate) fn of(function: &FunctionIR, dominance: Option<&SimpleExecutionDominance>) -> Self {
        let definitions = OnceCell::new();
        let execution = OnceCell::new();
        Self::with(function, |name, store| {
            let definitions = definitions
                .get_or_init(|| SimpleDefinitionFacts::compute(&function.params, &function.ops));
            let definition = definitions.unique_definition(name)?;
            let SimpleDefinitionSite::Operation(index) = definition else {
                return None;
            };
            let creation = Creation::at(function, index)?;
            let points = dominance.unwrap_or_else(|| {
                execution.get_or_init(|| CFG::build(&function.ops).execution_points(&function.ops))
            });
            points
                .definition_available(definition, SimpleProgramPoint::Before(store))
                .then_some(creation)
        })
    }

    /// The facts of a body whose stores were proven before: the `func_new` of
    /// each one, in the order of the stores, as [`Self::creations`] gives them.
    pub(crate) fn proven(
        function: &FunctionIR,
        mut creations: impl Iterator<Item = Option<usize>>,
    ) -> Self {
        Self::with(function, |_, _| Creation::at(function, creations.next()??))
    }

    pub(crate) fn creations(&self) -> impl Iterator<Item = Option<usize>> + '_ {
        (self.writes.iter()).map(|(_, creation)| Some(creation.as_ref()?.operation))
    }

    fn with(
        function: &FunctionIR,
        mut creation: impl FnMut(&str, usize) -> Option<Creation>,
    ) -> Self {
        let mut facts = Self {
            reads: Vec::new(),
            writes: Vec::new(),
        };
        for (index, op) in function.ops.iter().enumerate() {
            if let Some(slot) = dominated_cell(op) {
                facts.reads.push((index, slot.clone()));
            }
            if let Some((slot, value)) = stored_cell(op) {
                facts.writes.push((slot.clone(), creation(value, index)));
            }
        }
        facts
    }

    pub(crate) fn retained_bytes(&self) -> usize {
        use std::mem::size_of;
        self.reads.capacity() * size_of::<(usize, GlobalSlotRef)>()
            + self
                .reads
                .iter()
                .map(|(_, slot)| slot.module.capacity())
                .sum::<usize>()
            + self.writes.capacity() * size_of::<(GlobalSlotRef, Option<Creation>)>()
            + self
                .writes
                .iter()
                .map(|(slot, value)| {
                    slot.module.capacity()
                        + value.as_ref().map_or(0, |creation| {
                            let Creation {
                                provider,
                                signature,
                                ..
                            } = creation;
                            let symbol = match provider {
                                PublicationProvider::Bound(_) => 0,
                                PublicationProvider::Symbol(symbol) => symbol.capacity(),
                            };
                            symbol
                                + [
                                    &signature.positional,
                                    &signature.keyword_only,
                                    &signature.keyword_only_defaults,
                                ]
                                .into_iter()
                                .map(|names| {
                                    names.capacity() * size_of::<String>()
                                        + names.iter().map(String::capacity).sum::<usize>()
                                })
                                .sum::<usize>()
                        })
                })
                .sum::<usize>()
    }
}

pub(crate) struct PublishedRead<'a> {
    pub(crate) index: usize,
    pub(crate) callee: FunctionId,
    pub(crate) signature: &'a PythonSignature,
}

pub(crate) fn resolve_publications<'a>(
    facts: &[&'a FunctionCellPublications],
    resolve: impl Fn(&str) -> Option<FunctionId>,
) -> Vec<Vec<PublishedRead<'a>>> {
    let mut cells: HashMap<&str, HashMap<u32, Written<'a>>> = HashMap::default();
    for row in facts {
        for (_, slot) in &row.reads {
            cells
                .entry(&slot.module)
                .or_default()
                .entry(slot.index)
                .or_default();
        }
    }
    for row in facts {
        for (slot, creation) in &row.writes {
            let Some(written) = cells
                .get_mut(slot.module.as_str())
                .and_then(|indices| indices.get_mut(&slot.index))
            else {
                continue;
            };
            *written = match written {
                Written::Unwritten => creation
                    .as_ref()
                    .and_then(|creation| {
                        match &creation.provider {
                            PublicationProvider::Bound(id) => Some(*id),
                            PublicationProvider::Symbol(symbol) => resolve(symbol),
                        }
                        .map(|id| Written::Function(id, &creation.signature))
                    })
                    .unwrap_or(Written::Ambiguous),
                _ => Written::Ambiguous,
            };
        }
    }
    facts
        .iter()
        .map(|row| {
            row.reads
                .iter()
                .filter_map(|(index, slot)| {
                    let Written::Function(callee, signature) =
                        cells.get(slot.module.as_str())?.get(&slot.index)?
                    else {
                        return None;
                    };
                    Some(PublishedRead {
                        index: *index,
                        callee: *callee,
                        signature,
                    })
                })
                .collect()
        })
        .collect()
}

pub(super) fn link_reads(functions: &mut [FunctionIR]) -> usize {
    let facts: Vec<_> = functions
        .iter()
        .map(|function| FunctionCellPublications::of(function, None))
        .collect();
    let by_symbol = super::function_ids_by_symbol(functions);
    let publications = resolve_publications(&facts.iter().collect::<Vec<_>>(), |symbol| {
        by_symbol.get(symbol).copied()
    });
    let mut count = 0;
    for (function, reads) in functions.iter_mut().zip(publications) {
        for read in reads {
            let op = &mut function.ops[read.index];
            op.callee = Some(read.callee);
            op.set_cold(|cold| cold.python_signature = Some(read.signature.clone()));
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
        assert!(matches!(
            resolve_function_references(&mut rows).unwrap_err(),
            crate::function_table::FunctionReferenceError::UnresolvedTarget { symbol, .. }
                if symbol == "missing"
        ));
    }
}
