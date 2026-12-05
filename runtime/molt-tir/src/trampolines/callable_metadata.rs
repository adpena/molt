//! Source callable facts captured before physical function partitioning.
//! Symbol names in these maps are referenced callable identities, not names
//! inferred from generated partition spelling.

use super::TrampolineKind;
use crate::FunctionIR;
use molt_ir::task_kind::TaskKind;
use std::collections::{BTreeMap, BTreeSet};

#[derive(Clone, Default)]
pub struct CallableMetadata {
    pub escaped_callable_targets: BTreeSet<String>,
    pub trampoline_specs: BTreeMap<String, (usize, bool)>,
    pub task_kinds: BTreeMap<String, TrampolineKind>,
    pub task_closure_sizes: BTreeMap<String, i64>,
}

fn insert_consistent<T: std::fmt::Debug + PartialEq>(
    facts: &mut BTreeMap<String, T>,
    name: String,
    value: T,
    fact: &str,
) {
    if let Some(previous) = facts.get(&name) {
        assert_eq!(previous, &value, "conflicting {fact} for {name}");
    } else {
        facts.insert(name, value);
    }
}

/// Merge immutable callable facts from source and partition custody. Conflicts
/// indicate stale or inconsistent compiler inputs, never an override order.
pub fn merge_callable_facts<T: std::fmt::Debug + PartialEq>(
    retained: &mut BTreeMap<String, T>,
    incoming: BTreeMap<String, T>,
    fact: &str,
) {
    for (name, value) in incoming {
        insert_consistent(retained, name, value, fact);
    }
}

impl CallableMetadata {
    pub fn from_functions(functions: &[FunctionIR]) -> Self {
        let mut metadata = Self::default();
        let table = molt_ir::FunctionTable::of(functions);
        for function in functions.iter().filter(|function| !function.is_extern) {
            metadata.extend_function(function, &table);
        }
        metadata
    }

    /// Collect source transport facts, including whether GPU operations require
    /// materialized source for native diagnostics.
    pub fn extend_function(
        &mut self,
        function: &FunctionIR,
        table: &molt_ir::FunctionTable,
    ) -> bool {
        let mut has_gpu_operations = false;
        for (op_index, op) in function.ops.iter().enumerate() {
            match op.kind {
                molt_ir::OpKind::FuncNew | molt_ir::OpKind::FuncNewClosure => {
                    let name = op
                        .reference_symbol(table)
                        .map(str::to_owned)
                        .unwrap_or_else(|| {
                            panic!(
                                "{} in {} at op {op_index} requires a callable target",
                                op.kind, function.name
                            )
                        });
                    let name = &name;
                    let arity = usize::try_from(op.value.unwrap_or(0))
                        .unwrap_or_else(|_| panic!("negative callable arity for {name}"));
                    self.escaped_callable_targets.insert(name.clone());
                    insert_consistent(
                        &mut self.trampoline_specs,
                        name.clone(),
                        (arity, op.kind == molt_ir::OpKind::FuncNewClosure),
                        "callable trampoline specification",
                    );
                    match (op.cold().task_kind.as_deref(), op.cold().task_closure_size) {
                        (None, None) => {
                            insert_consistent(
                                &mut self.task_kinds,
                                name.clone(),
                                TrampolineKind::Plain,
                                "callable task kind",
                            );
                        }
                        (Some(kind), Some(size)) => {
                            assert!(
                                size >= 0,
                                "negative callable task_closure_size for {name} in {} at op {op_index}",
                                function.name
                            );
                            let kind = TaskKind::parse(kind).and_then(TrampolineKind::for_task)
                                    .unwrap_or_else(|| {
                                        panic!(
                                            "unknown callable task_kind `{kind}` for {name} in {} at op {op_index}",
                                            function.name
                                        )
                                    });
                            insert_consistent(
                                &mut self.task_kinds,
                                name.clone(),
                                kind,
                                "callable task kind",
                            );
                            insert_consistent(
                                &mut self.task_closure_sizes,
                                name.clone(),
                                size,
                                "callable closure size",
                            );
                        }
                        _ => panic!(
                            "partial callable task metadata for {name} in {} at op {op_index}: task_kind and task_closure_size must be present together",
                            function.name
                        ),
                    }
                }
                molt_ir::OpKind::BuiltinFunc => {
                    if let Some(name) = molt_ir::addressed_program::builtin_callable_symbol(op) {
                        self.escaped_callable_targets.insert(name.to_owned());
                    }
                }
                molt_ir::OpKind::GpuThreadId
                | molt_ir::OpKind::GpuBlockId
                | molt_ir::OpKind::GpuBlockDim
                | molt_ir::OpKind::GpuGridDim
                | molt_ir::OpKind::GpuBarrier => has_gpu_operations = true,
                _ => {}
            }
        }
        has_gpu_operations
    }

    pub fn retained_bytes(&self) -> usize {
        use std::mem::size_of;
        let map_keys = self
            .trampoline_specs
            .keys()
            .chain(self.task_kinds.keys())
            .chain(self.task_closure_sizes.keys());
        self.escaped_callable_targets
            .iter()
            .chain(map_keys)
            .map(|name| name.capacity() + size_of::<String>() + 5 * size_of::<usize>())
            .sum()
    }

    /// Retain original constructor facts across transformations that can move
    /// or erase the producer in physical partitions. Conflicting facts are a
    /// compiler invariant violation, never last-writer-wins.
    pub fn merge(&mut self, other: Self) {
        self.escaped_callable_targets
            .extend(other.escaped_callable_targets);
        merge_callable_facts(
            &mut self.trampoline_specs,
            other.trampoline_specs,
            "callable trampoline specification",
        );
        merge_callable_facts(&mut self.task_kinds, other.task_kinds, "callable task kind");
        merge_callable_facts(
            &mut self.task_closure_sizes,
            other.task_closure_sizes,
            "callable closure size",
        );
    }
}

// These tests use transport metadata only; no runtime or target compiler.
#[cfg(test)]
mod tests {
    use super::*;
    use crate::OpIR;

    fn task_constructor(kind: &str, size: i64) -> OpIR {
        OpIR {
            kind: molt_ir::OpKind::FuncNewClosure,
            s_value: Some("worker_poll".into()),
            value: Some(0),
            out: Some("callable".into()),
            ..OpIR::new(molt_ir::OpKind::FuncNewClosure)
        }
        .with_cold(|cold| {
            cold.task_kind = Some(kind.into());
            cold.task_closure_size = Some(size);
        })
    }

    fn fixture() -> FunctionIR {
        FunctionIR {
            return_abi: molt_ir::FunctionReturnAbi::Void,
            name: "source".into(),
            ops: vec![task_constructor("coroutine", 3)],
            ..FunctionIR::default()
        }
    }

    #[test]
    fn constructor_metadata_survives_physical_partition_separation() {
        let source = fixture();
        let mut retained = CallableMetadata::from_functions(std::slice::from_ref(&source));
        let physical = FunctionIR {
            return_abi: molt_ir::FunctionReturnAbi::Void,
            name: "physical_suffix".into(),
            ops: vec![OpIR {
                kind: molt_ir::OpKind::RetVoid,
                ..OpIR::new(molt_ir::OpKind::RetVoid)
            }],
            codegen_partition: true,
            frame_locals_exposed: false,
            entries_resolved: false,
            parameter_custody: Vec::new(),
            ..FunctionIR::default()
        };
        retained.merge(CallableMetadata::from_functions(&[physical]));
        assert_eq!(
            retained.task_kinds["worker_poll"],
            TrampolineKind::Coroutine
        );
        assert_eq!(retained.task_closure_sizes["worker_poll"], 3);
        assert_eq!(retained.trampoline_specs["worker_poll"], (0, true));
    }

    #[test]
    fn all_constructor_task_tokens_map_without_symbol_inference() {
        for (token, expected) in [
            ("generator", TrampolineKind::Generator),
            ("coroutine", TrampolineKind::Coroutine),
            ("async_generator", TrampolineKind::AsyncGen),
        ] {
            let function = FunctionIR {
                return_abi: molt_ir::FunctionReturnAbi::Void,
                ops: vec![task_constructor(token, 8)],
                ..FunctionIR::default()
            };
            let facts = CallableMetadata::from_functions(&[function]);
            assert_eq!(facts.task_kinds["worker_poll"], expected);
            assert_eq!(facts.task_closure_sizes["worker_poll"], 8);
        }
    }

    #[test]
    fn direct_constructor_authors_no_task_facts() {
        let function = FunctionIR {
            return_abi: molt_ir::FunctionReturnAbi::Void,
            ops: vec![OpIR {
                kind: molt_ir::OpKind::FuncNew,
                s_value: Some("ordinary_callable".into()),
                value: Some(2),
                ..OpIR::new(molt_ir::OpKind::FuncNew)
            }],
            ..FunctionIR::default()
        };
        let facts = CallableMetadata::from_functions(&[function]);
        assert_eq!(facts.task_kinds["ordinary_callable"], TrampolineKind::Plain);
        assert!(facts.task_closure_sizes.is_empty());
        assert_eq!(facts.trampoline_specs["ordinary_callable"], (2, false));
    }

    #[test]
    fn metadata_is_deterministic_across_function_order_and_ignores_extern_ops() {
        let source = fixture();
        let mut declaration = source.clone();
        declaration.name = "external".into();
        declaration.is_extern = true;
        declaration.ops[0].cold_mut().task_closure_size = Some(99);
        for functions in [
            vec![source.clone(), declaration.clone()],
            vec![declaration, source],
        ] {
            let facts = CallableMetadata::from_functions(&functions);
            assert_eq!(facts.trampoline_specs["worker_poll"], (0, true));
            assert_eq!(facts.task_kinds.len(), 1);
            assert_eq!(facts.task_closure_sizes.len(), 1);
        }
    }

    #[test]
    #[should_panic(expected = "conflicting callable closure size")]
    fn metadata_merge_rejects_conflicting_sizes() {
        let source = fixture();
        let mut changed = source.clone();
        changed.ops[0].cold_mut().task_closure_size = Some(4);
        let mut facts = CallableMetadata::from_functions(&[source]);
        facts.merge(CallableMetadata::from_functions(&[changed]));
    }

    #[test]
    #[should_panic(expected = "conflicting callable task kind")]
    fn direct_and_task_constructors_cannot_disagree_across_partitions() {
        let source = fixture();
        let mut direct = source.clone();
        direct.ops[0].cold_mut().task_kind = None;
        direct.ops[0].cold_mut().task_closure_size = None;
        let mut facts = CallableMetadata::from_functions(&[source]);
        facts.merge(CallableMetadata::from_functions(&[direct]));
    }

    #[test]
    #[should_panic(expected = "partial callable task metadata")]
    fn partial_constructor_task_metadata_is_rejected() {
        let mut source = fixture();
        source.ops[0].cold_mut().task_closure_size = None;
        CallableMetadata::from_functions(&[source]);
    }

    #[test]
    #[should_panic(expected = "unknown callable task_kind")]
    fn unknown_constructor_task_kind_is_rejected() {
        let mut source = fixture();
        source.ops[0].cold_mut().task_kind = Some("future".into());
        CallableMetadata::from_functions(&[source]);
    }

    #[test]
    #[should_panic(expected = "negative callable task_closure_size")]
    fn negative_constructor_task_closure_size_is_rejected() {
        let mut source = fixture();
        source.ops[0].cold_mut().task_closure_size = Some(-1);
        CallableMetadata::from_functions(&[source]);
    }
}
