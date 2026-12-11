use super::*;
use crate::tir::simple_def_use::{simple_ir_return_has_value, visit_simple_ir_defined_names};

fn split_for_test(
    func: FunctionIR,
    max_ops: usize,
) -> Result<(FunctionIR, Vec<FunctionIR>), Box<FunctionIR>> {
    let mut occupied = std::collections::BTreeSet::from([func.name.clone()]);
    split_large_function(func, max_ops, &mut occupied)
}

fn adversarial_named_large_function(name: &str) -> FunctionIR {
    FunctionIR {
        return_abi: molt_ir::FunctionReturnAbi::Void,
        name: name.to_string(),
        execution_context: ExecutionContextPolicy::Inherited,
        ops: vec![
            OpIR {
                kind: molt_ir::OpKind::Line,
                value: Some(1),
                ..OpIR::new(molt_ir::OpKind::Line)
            },
            make_const_int("first", 1),
            OpIR {
                kind: molt_ir::OpKind::Line,
                value: Some(2),
                ..OpIR::new(molt_ir::OpKind::Line)
            },
            make_const_int("second", 2),
            make_op(molt_ir::OpKind::RetVoid),
        ],
        ..FunctionIR::default()
    }
}

#[test]
fn split_chunk_names_are_injective_and_reserved_against_the_full_module_namespace() {
    let first = adversarial_named_large_function("a-b");
    let second = adversarial_named_large_function("a_b");
    let mut occupied = BTreeSet::from([first.name.clone(), second.name.clone()]);
    let (_, first_chunks) = split_large_function(first, 2, &mut occupied).unwrap();
    let (_, second_chunks) = split_large_function(second, 2, &mut occupied).unwrap();
    let first_names = first_chunks
        .iter()
        .map(|chunk| chunk.name.as_str())
        .collect::<BTreeSet<_>>();
    let second_names = second_chunks
        .iter()
        .map(|chunk| chunk.name.as_str())
        .collect::<BTreeSet<_>>();
    assert!(first_names.is_disjoint(&second_names));

    let colliding_source = "user";
    let reserved = split_chunk_name(colliding_source, 0);
    let mut occupied = BTreeSet::from([colliding_source.to_string(), reserved.clone()]);
    let result = split_large_function(
        adversarial_named_large_function(colliding_source),
        2,
        &mut occupied,
    );
    assert!(
        result.is_err(),
        "an existing exact chunk symbol must fail the split closed"
    );
    assert!(occupied.contains(&reserved));
}

#[test]
fn a_new_exact_source_name_invalidates_an_earlier_split() {
    use crate::passes::prepare_source_split;
    let source = "stdlib_callable";
    let candidate = split_chunk_name(source, 0);
    let original = BTreeSet::from([source.to_owned()]);
    let first = prepare_source_split(
        adversarial_named_large_function(source),
        None,
        2,
        &mut original.clone(),
        1,
    );
    assert!(!first.chunks.is_empty());
    assert!(first.names.matches(&original));

    let blocked = BTreeSet::from([source.to_owned(), candidate]);
    assert!(!first.names.matches(&blocked));
    let second = prepare_source_split(
        adversarial_named_large_function(source),
        None,
        2,
        &mut blocked.clone(),
        2,
    );
    assert!(second.chunks.is_empty());
    assert!(second.names.matches(&blocked));
    assert!(!second.names.matches(&original));
}

#[test]
fn source_split_only_retains_rejections_that_survive_partitioning() {
    use crate::passes::{SourceSplitOutcome, split_megafunctions_with_custody};
    use molt_ir::runtime_callable_abi_generated::CompiledExecutionEntry;
    let colliding = adversarial_named_large_function("app");
    let protected = adversarial_named_large_function("local_import_body");
    let blocker = FunctionIR {
        name: split_chunk_name("app", 0),
        return_abi: molt_ir::FunctionReturnAbi::Void,
        ..FunctionIR::default()
    };
    let mut ir = SimpleIR {
        functions: vec![colliding, protected, blocker],
        profile: None,
    };
    let mut refused = BTreeSet::new();
    let entries = [None, Some(CompiledExecutionEntry::MoltIsolateImport), None];
    assert!(
        split_megafunctions_with_custody(
            &mut ir,
            2,
            Some(&entries),
            |_, _| true,
            |id, outcome| {
                assert!(outcome == SourceSplitOutcome::RefusedBody);
                refused.insert(id);
            }
        )
        .is_empty()
    );
    assert_eq!(
        refused,
        BTreeSet::from([molt_ir::FunctionId::from_index(1)])
    );

    // The app no longer contains the symbol that blocked its first split.
    ir.functions.pop();
    let splits = split_megafunctions_with_custody(
        &mut ir,
        2,
        Some(&entries[..2]),
        |id, _| !refused.contains(&id),
        |id, outcome| {
            assert_eq!(id, molt_ir::FunctionId::from_index(0));
            assert!(outcome == SourceSplitOutcome::Replaced);
        },
    );
    assert!(!splits.is_empty());
    assert!(splits.values().all(|id| id.index() == 0));
}

#[test]
fn split_large_function_preserves_protected_runtime_import_entrypoint() {
    let func = FunctionIR {
        module: None,
        return_abi: molt_ir::FunctionReturnAbi::Value,
        name: "molt_isolate_import".to_string(),
        params: vec!["p0".to_string()],
        param_types: None,
        source_file: None,
        is_extern: false,
        codegen_partition: false,
        frame_locals_exposed: false,
        entries_resolved: false,
        code_temperature: Default::default(),
        execution_kind: Default::default(),
        parameter_custody: Vec::new(),
        execution_context: Default::default(),
        ops: vec![
            make_const_int("v0", 1),
            make_const_int("v1", 2),
            make_arith(molt_ir::OpKind::Add, &["p0", "v0"], "v2"),
            make_arith(molt_ir::OpKind::Add, &["v2", "v1"], "v3"),
            OpIR {
                kind: molt_ir::OpKind::Ret,
                args: Some(vec!["v3".to_string()]),
                ..OpIR::new(molt_ir::OpKind::Ret)
            },
        ],
    };

    let result = split_for_test(func, 2);

    let original = result.expect_err("protected import entrypoint must not split");
    assert_eq!(original.name, "molt_isolate_import");
    assert_eq!(original.params, vec!["p0".to_string()]);
    assert_eq!(original.ops.len(), 5);
}

#[test]
fn split_large_function_preserves_protected_runtime_bootstrap_entrypoint() {
    let func = FunctionIR {
        module: None,
        return_abi: molt_ir::FunctionReturnAbi::Void,
        name: "molt_isolate_bootstrap".to_string(),
        params: vec![],
        param_types: None,
        source_file: None,
        is_extern: false,
        codegen_partition: false,
        frame_locals_exposed: false,
        entries_resolved: false,
        code_temperature: Default::default(),
        execution_kind: Default::default(),
        parameter_custody: Vec::new(),
        execution_context: Default::default(),
        ops: vec![
            make_op(molt_ir::OpKind::ConstNone),
            make_op(molt_ir::OpKind::ConstNone),
            make_op(molt_ir::OpKind::ConstNone),
            make_op(molt_ir::OpKind::ConstNone),
            make_op(molt_ir::OpKind::RetVoid),
        ],
    };

    let result = split_for_test(func, 2);

    let original = result.expect_err("protected bootstrap entrypoint must not split");
    assert_eq!(original.name, "molt_isolate_bootstrap");
    assert!(original.params.is_empty());
    assert_eq!(original.ops.len(), 5);
}

#[test]
fn split_large_function_still_splits_regular_large_functions() {
    let func = FunctionIR {
        module: None,
        return_abi: molt_ir::FunctionReturnAbi::Value,
        name: "user_large".to_string(),
        params: vec!["p0".to_string()],
        param_types: None,
        source_file: None,
        is_extern: false,
        codegen_partition: false,
        frame_locals_exposed: false,
        entries_resolved: false,
        code_temperature: Default::default(),
        execution_kind: Default::default(),
        parameter_custody: Vec::new(),
        execution_context: ExecutionContextPolicy::Inherited,
        ops: vec![
            OpIR {
                kind: molt_ir::OpKind::Line,
                value: Some(1),
                ..OpIR::new(molt_ir::OpKind::Line)
            },
            make_const_int("v0", 1),
            OpIR {
                kind: molt_ir::OpKind::Line,
                value: Some(2),
                ..OpIR::new(molt_ir::OpKind::Line)
            },
            make_const_int("v1", 2),
            OpIR {
                kind: molt_ir::OpKind::Line,
                value: Some(3),
                ..OpIR::new(molt_ir::OpKind::Line)
            },
            make_arith(molt_ir::OpKind::Add, &["p0", "v0"], "v2"),
            OpIR {
                kind: molt_ir::OpKind::Line,
                value: Some(4),
                ..OpIR::new(molt_ir::OpKind::Line)
            },
            make_arith(molt_ir::OpKind::Add, &["v2", "v1"], "v3"),
            OpIR {
                kind: molt_ir::OpKind::Ret,
                args: Some(vec!["v3".to_string()]),
                ..OpIR::new(molt_ir::OpKind::Ret)
            },
        ],
    };

    let (stub, chunks) = split_for_test(func, 2).expect("expected split");

    assert_eq!(stub.name, "user_large");
    assert!(!chunks.is_empty());
    let stub_chunk_calls: Vec<&OpIR> = stub
        .ops
        .iter()
        .filter(|op| op.kind == molt_ir::OpKind::CallInternal)
        .collect();
    assert_eq!(stub_chunk_calls.len(), chunks.len());
    for (call, chunk) in stub_chunk_calls.iter().zip(chunks.iter()) {
        assert_eq!(
            call.s_value.as_deref(),
            Some(chunk.name.as_str()),
            "stub call must target the matching private chunk",
        );
        assert_eq!(
            call.args.as_ref(),
            Some(&chunk.params),
            "stub call must forward the live-in chunk ABI, not just original params",
        );
    }
    assert!(
        chunks.iter().skip(1).any(|chunk| chunk
            .ops
            .iter()
            .any(|op| op.kind == molt_ir::OpKind::Index && op.out.as_deref() == Some("v0"))),
        "later chunks must load values defined by earlier chunks from the split frame"
    );
    assert!(
        stub.ops.iter().any(|op| {
            op.kind == molt_ir::OpKind::ListNew
                && op
                    .out
                    .as_deref()
                    .is_some_and(|out| out.starts_with("__molt_split_frame"))
        }),
        "stub must allocate the split frame used for cross-chunk live values"
    );
    let call_results = stub_chunk_calls
        .iter()
        .filter_map(|op| op.out.as_deref())
        .collect::<BTreeSet<_>>();
    assert!(
        stub.ops.iter().any(|op| {
            op.kind == molt_ir::OpKind::Ret
                && op
                    .args
                    .as_ref()
                    .and_then(|args| args.first())
                    .is_some_and(|name| call_results.contains(name.as_str()))
        }),
        "split stub must return the exact collision-free chunk-call result"
    );
    assert!(
        chunks
            .iter()
            .all(|chunk| chunk.name.starts_with("__molt_chunk_v1_"))
    );
    assert!(
        chunks.iter().any(|chunk| chunk.ops.iter().any(|op| {
            op.kind == molt_ir::OpKind::StoreIndex
                && op
                    .args
                    .as_ref()
                    .is_some_and(|args| args.iter().any(|arg| arg == "v0"))
        })),
        "split chunks must store cross-chunk live values into the split frame"
    );
}

#[test]
fn split_statement_budgets_include_terminal_work_and_transport_prefixes() {
    for budget in [3usize, 8] {
        for prefix_padding in 0..4 {
            for terminal_work in 1..=budget + 1 {
                let mut ops = vec![
                    OpIR {
                        kind: molt_ir::OpKind::Jump,
                        value: Some(42),
                        ..OpIR::new(molt_ir::OpKind::Jump)
                    },
                    OpIR {
                        kind: molt_ir::OpKind::Label,
                        value: Some(42),
                        ..OpIR::new(molt_ir::OpKind::Label)
                    },
                ];
                for index in 0..prefix_padding {
                    ops.push(make_const_int(&format!("prefix_{index}"), 0));
                }
                for line in 1..=6 {
                    ops.push(OpIR {
                        kind: molt_ir::OpKind::Line,
                        value: Some(line),
                        ..OpIR::new(molt_ir::OpKind::Line)
                    });
                    ops.push(make_const_int(&format!("statement_{line}"), line));
                }
                ops.push(OpIR {
                    kind: molt_ir::OpKind::Line,
                    value: Some(7),
                    ..OpIR::new(molt_ir::OpKind::Line)
                });
                for index in 0..terminal_work {
                    ops.push(make_const_int(&format!("terminal_{index}"), 0));
                }
                for (index, op) in ops.iter_mut().enumerate() {
                    op.source_op_idx = Some(index as i64);
                }
                let source_count = ops.len();
                ops.push(make_op(molt_ir::OpKind::RetVoid));
                let source = FunctionIR {
                    name: "statement_budget".into(),
                    return_abi: molt_ir::FunctionReturnAbi::Void,
                    execution_context: ExecutionContextPolicy::Inherited,
                    ops,
                    ..FunctionIR::default()
                };
                let (_, chunks) = split_for_test(source, budget).unwrap_or_else(|_| {
                    panic!(
                        "legal complete statements must split: budget={budget} prefix={prefix_padding} terminal={terminal_work}"
                    )
                });
                let observed: Vec<i64> = chunks
                    .iter()
                    .flat_map(|chunk| chunk.ops.iter().filter_map(|op| op.source_op_idx))
                    .collect();
                assert_eq!(observed, (0..source_count as i64).collect::<Vec<_>>());
                for chunk in &chunks {
                    let source_ops: Vec<_> = chunk
                        .ops
                        .iter()
                        .filter(|op| op.source_op_idx.is_some())
                        .collect();
                    assert!(source_ops.len() <= budget * 2);
                    if source_ops.first().unwrap().source_op_idx != Some(0) {
                        assert_eq!(source_ops[0].kind, molt_ir::OpKind::Line);
                    }
                }
                let terminal_chunk = chunks
                    .iter()
                    .find(|chunk| {
                        chunk
                            .ops
                            .iter()
                            .any(|op| op.kind == molt_ir::OpKind::Line && op.value == Some(7))
                    })
                    .unwrap();
                assert_eq!(
                    terminal_chunk
                        .ops
                        .iter()
                        .filter(|op| {
                            op.out
                                .as_deref()
                                .is_some_and(|name| name.starts_with("terminal_"))
                        })
                        .count(),
                    terminal_work,
                    "a budget must not sever the final statement"
                );
            }
        }
    }
}

#[test]
fn split_isolates_an_oversized_terminal_statement_without_fragmenting_it() {
    let mut source = adversarial_named_large_function("indivisible_terminal");
    source.ops.pop();
    for index in 0..6 {
        source
            .ops
            .push(make_const_int(&format!("terminal_{index}"), 0));
    }
    source.ops.push(make_op(molt_ir::OpKind::RetVoid));
    let mut occupied = BTreeSet::from([source.name.clone()]);
    // The statement at line 2 holds eight ops against a hard budget of six.
    // It has no legal internal cut, so it becomes one chunk; the statement
    // before it still splits off instead of keeping the whole body.
    let (_, chunks) = split_large_function(source, 3, &mut occupied)
        .expect("the bounded prefix still splits from the oversized statement");
    let defined = |chunk: &FunctionIR| -> Vec<String> {
        chunk
            .ops
            .iter()
            .filter(|op| op.kind == molt_ir::OpKind::Const)
            .filter_map(|op| op.out.clone())
            .filter(|name| name == "first" || name == "second" || name.starts_with("terminal_"))
            .collect()
    };
    assert_eq!(chunks.len(), 2);
    assert_eq!(defined(&chunks[0]), ["first"]);
    let mut statement = vec!["second".to_string()];
    statement.extend((0..6).map(|index| format!("terminal_{index}")));
    assert_eq!(defined(&chunks[1]), statement, "the statement stays whole");
}

#[test]
fn split_refuses_when_one_statement_is_the_whole_body() {
    let mut source = adversarial_named_large_function("one_statement");
    // Remove the second line marker: the body is one statement.
    source.ops.remove(2);
    for index in 0..6 {
        source
            .ops
            .insert(3, make_const_int(&format!("only_{index}"), 0));
    }
    let mut occupied = BTreeSet::from([source.name.clone()]);
    let before_names = occupied.clone();
    let mut before = Vec::new();
    crate::write_function_ir_contract(&source, &molt_ir::FunctionTable::default(), &mut before)
        .unwrap();
    let rejected = split_large_function(source, 3, &mut occupied)
        .expect_err("a single statement has no legal internal cut");
    let mut after = Vec::new();
    crate::write_function_ir_contract(&rejected, &molt_ir::FunctionTable::default(), &mut after)
        .unwrap();
    assert_eq!(after, before);
    assert_eq!(occupied, before_names);
}

#[test]
fn split_large_function_uses_generated_return_family_and_collision_free_synthetics() {
    let reserved_names = vec![
        "__molt_split_frame",
        "__molt_split_frame_init",
        "__molt_split_frame_index",
        "__molt_split_frame_store_index",
        "__molt_split_chunk_return",
        "__molt_split_chunk_discard",
        "__molt_split_chunk_continue",
    ]
    .into_iter()
    .map(str::to_string)
    .collect::<Vec<_>>();
    let func = FunctionIR {
        return_abi: molt_ir::FunctionReturnAbi::Value,
        name: "generated_return_family".to_string(),
        params: reserved_names.clone(),
        execution_context: ExecutionContextPolicy::Inherited,
        ops: vec![
            OpIR {
                kind: molt_ir::OpKind::Label,
                value: Some(0),
                ..OpIR::new(molt_ir::OpKind::Label)
            },
            OpIR {
                kind: molt_ir::OpKind::Line,
                value: Some(1),
                ..OpIR::new(molt_ir::OpKind::Line)
            },
            make_const_int("value", 1),
            OpIR {
                kind: molt_ir::OpKind::Line,
                value: Some(2),
                ..OpIR::new(molt_ir::OpKind::Line)
            },
            make_arith(molt_ir::OpKind::Add, &["value", "value"], "result"),
            OpIR {
                kind: molt_ir::OpKind::Ret,
                args: Some(vec!["result".to_string()]),
                ..OpIR::new(molt_ir::OpKind::Ret)
            },
        ],
        ..FunctionIR::default()
    };

    let (stub, chunks) = split_for_test(func, 2).expect("generated return must split");

    assert!(chunks.iter().any(|chunk| {
        chunk.ops.iter().any(|op| {
            op.kind == molt_ir::OpKind::Ret
                && op
                    .args
                    .as_ref()
                    .is_some_and(|args| args == &["result".to_string()])
        })
    }));
    let generated_stub_names = stub
        .ops
        .iter()
        .flat_map(|op| {
            let mut names = Vec::new();
            visit_simple_ir_defined_names(op, |name| names.push(name.to_string()));
            names
        })
        .collect::<Vec<_>>();
    assert!(
        generated_stub_names
            .iter()
            .all(|name| !reserved_names.contains(name))
    );
    let stub_labels = stub
        .ops
        .iter()
        .filter(|op| {
            matches!(
                op.kind,
                molt_ir::OpKind::Label | molt_ir::OpKind::StateLabel
            )
        })
        .filter_map(|op| op.value)
        .collect::<BTreeSet<_>>();
    assert!(!stub_labels.contains(&0));
    assert_eq!(
        stub_labels.len(),
        stub.ops
            .iter()
            .filter(|op| matches!(
                op.kind,
                molt_ir::OpKind::Label | molt_ir::OpKind::StateLabel
            ))
            .count()
    );
    verify_split_function_def_use(&stub).expect("collision-free stub def-use must verify");
    for chunk in &chunks {
        verify_split_function_def_use(chunk).expect("return-family chunk def-use must verify");
    }
}

#[test]
fn split_large_function_refuses_completed_ownership_without_mutation() {
    for marker in [
        molt_ir::OpKind::DropInserted,
        molt_ir::OpKind::ExceptionRegionDropsInserted,
    ] {
        for has_payload in [false, true] {
            let mut original = checked_local_split_fixture(has_payload);
            original.ops.insert(0, make_op(marker));
            let preserved = original.clone();
            let mut names = std::collections::BTreeSet::from([original.name.clone()]);
            let preserved_names = names.clone();
            let rejected = split_large_function(original, 3, &mut names)
                .expect_err("new transport cannot inherit completed ownership");
            assert_eq!(
                serde_json::to_value(&*rejected).unwrap(),
                serde_json::to_value(&preserved).unwrap()
            );
            assert_eq!(names, preserved_names);
        }
    }
}

#[test]
fn split_large_function_threads_cross_chunk_builtin_type_tag() {
    let func = FunctionIR {
        module: None,
        return_abi: molt_ir::FunctionReturnAbi::Void,
        name: "threading__molt_module_chunk_3".to_string(),
        params: vec!["__molt_module_obj__".to_string()],
        param_types: None,
        source_file: None,
        is_extern: false,
        codegen_partition: false,
        frame_locals_exposed: false,
        entries_resolved: false,
        code_temperature: Default::default(),
        execution_kind: Default::default(),
        parameter_custody: Vec::new(),
        execution_context: ExecutionContextPolicy::Inherited,
        ops: vec![
            OpIR {
                kind: molt_ir::OpKind::Line,
                value: Some(1),
                ..OpIR::new(molt_ir::OpKind::Line)
            },
            make_const_int("object_type_tag", 100),
            OpIR {
                kind: molt_ir::OpKind::Line,
                value: Some(2),
                ..OpIR::new(molt_ir::OpKind::Line)
            },
            OpIR {
                kind: molt_ir::OpKind::BuiltinType,
                args: Some(vec!["object_type_tag".to_string()]),
                out: Some("object_type".to_string()),
                ..OpIR::new(molt_ir::OpKind::BuiltinType)
            },
            OpIR {
                kind: molt_ir::OpKind::RetVoid,
                ..OpIR::new(molt_ir::OpKind::RetVoid)
            },
        ],
    };

    let (stub, chunks) = split_for_test(func, 2).expect("expected split");

    assert!(
        chunks
            .iter()
            .skip(1)
            .any(|chunk| chunk.ops.iter().any(|op| {
                op.kind == molt_ir::OpKind::Index && op.out.as_deref() == Some("object_type_tag")
            })),
        "the builtin_type chunk must load the tag value from the split frame"
    );
    assert!(
        chunks.iter().any(|chunk| {
            chunk.ops.iter().any(|op| {
                op.kind == molt_ir::OpKind::StoreIndex
                    && op
                        .args
                        .as_ref()
                        .is_some_and(|args| args.iter().any(|arg| arg == "object_type_tag"))
            })
        }),
        "the defining chunk must store the tag into the split frame"
    );
    assert!(
        stub.ops.iter().any(|op| {
            op.kind == molt_ir::OpKind::ListNew
                && op
                    .out
                    .as_deref()
                    .is_some_and(|out| out.starts_with("__molt_split_frame"))
        }),
        "the stub must allocate frame storage for the transported tag"
    );
    for chunk in &chunks {
        verify_split_function_def_use(chunk).expect("generated chunk def-use must verify");
    }
    verify_split_function_def_use(&stub).expect("generated stub def-use must verify");
}

#[test]
fn split_large_function_clones_shared_suffix_exception_handler() {
    let mut ops = Vec::new();
    for i in 0..40 {
        ops.push(OpIR {
            kind: molt_ir::OpKind::Line,
            value: Some(i),
            ..OpIR::new(molt_ir::OpKind::Line)
        });
        ops.push(make_const_int(&format!("v{i}"), i));
        ops.push(OpIR {
            kind: molt_ir::OpKind::CheckException,
            value: Some(32),
            ..OpIR::new(molt_ir::OpKind::CheckException)
        });
    }
    ops.push(OpIR {
        kind: molt_ir::OpKind::Line,
        value: Some(99),
        ..OpIR::new(molt_ir::OpKind::Line)
    });
    ops.push(OpIR {
        kind: molt_ir::OpKind::ModuleGetAttr,
        args: Some(vec!["__molt_module_obj__".to_string(), "v0".to_string()]),
        out: Some("loaded_v0".to_string()),
        ..OpIR::new(molt_ir::OpKind::ModuleGetAttr)
    });
    ops.push(OpIR {
        kind: molt_ir::OpKind::Jump,
        value: Some(32),
        ..OpIR::new(molt_ir::OpKind::Jump)
    });
    ops.push(OpIR {
        kind: molt_ir::OpKind::Label,
        value: Some(32),
        ..OpIR::new(molt_ir::OpKind::Label)
    });
    ops.push(OpIR {
        kind: molt_ir::OpKind::ExceptionLast,
        out: Some("exc".to_string()),
        ..OpIR::new(molt_ir::OpKind::ExceptionLast)
    });
    ops.push(OpIR {
        kind: molt_ir::OpKind::ConstNone,
        out: Some("none_exc".to_string()),
        ..OpIR::new(molt_ir::OpKind::ConstNone)
    });
    ops.push(OpIR {
        kind: molt_ir::OpKind::Is,
        args: Some(vec!["exc".to_string(), "none_exc".to_string()]),
        out: Some("exc_is_none".to_string()),
        ..OpIR::new(molt_ir::OpKind::Is)
    });
    ops.push(OpIR {
        kind: molt_ir::OpKind::Not,
        args: Some(vec!["exc_is_none".to_string()]),
        out: Some("exc_pending".to_string()),
        ..OpIR::new(molt_ir::OpKind::Not)
    });
    ops.push(OpIR {
        kind: molt_ir::OpKind::Jump,
        value: Some(430),
        ..OpIR::new(molt_ir::OpKind::Jump)
    });
    ops.push(OpIR {
        kind: molt_ir::OpKind::Label,
        value: Some(430),
        ..OpIR::new(molt_ir::OpKind::Label)
    });
    ops.push(OpIR {
        kind: molt_ir::OpKind::BrIf,
        args: Some(vec!["exc_pending".to_string()]),
        value: Some(523),
        ..OpIR::new(molt_ir::OpKind::BrIf)
    });
    ops.push(OpIR {
        kind: molt_ir::OpKind::Jump,
        value: Some(352),
        ..OpIR::new(molt_ir::OpKind::Jump)
    });
    ops.push(OpIR {
        kind: molt_ir::OpKind::Label,
        value: Some(523),
        ..OpIR::new(molt_ir::OpKind::Label)
    });
    ops.push(OpIR {
        kind: molt_ir::OpKind::ConstStr,
        s_value: Some("builtins".to_string()),
        out: Some("module_name".to_string()),
        ..OpIR::new(molt_ir::OpKind::ConstStr)
    });
    ops.push(OpIR {
        kind: molt_ir::OpKind::ModuleCacheDel,
        args: Some(vec!["module_name".to_string()]),
        ..OpIR::new(molt_ir::OpKind::ModuleCacheDel)
    });
    ops.push(OpIR {
        kind: molt_ir::OpKind::Jump,
        value: Some(352),
        ..OpIR::new(molt_ir::OpKind::Jump)
    });
    ops.push(OpIR {
        kind: molt_ir::OpKind::Label,
        value: Some(352),
        ..OpIR::new(molt_ir::OpKind::Label)
    });
    ops.push(make_op(molt_ir::OpKind::RetVoid));

    let func = FunctionIR {
        module: None,
        return_abi: molt_ir::FunctionReturnAbi::Value,
        name: "builtins__molt_module_chunk_2".to_string(),
        params: vec!["__molt_module_obj__".to_string()],
        param_types: None,
        source_file: None,
        is_extern: false,
        codegen_partition: false,
        frame_locals_exposed: false,
        entries_resolved: false,
        code_temperature: Default::default(),
        execution_kind: Default::default(),
        parameter_custody: Vec::new(),
        execution_context: ExecutionContextPolicy::Inherited,
        ops,
    };

    let (stub, chunks) = split_for_test(func, 40)
        .expect("shared suffix exception handler should not block splitting");

    assert_eq!(stub.name, "builtins__molt_module_chunk_2");
    assert!(chunks.len() >= 2);
    let control_outs: std::collections::BTreeSet<String> = stub
        .ops
        .iter()
        .filter(|op| op.kind == molt_ir::OpKind::CallInternal)
        .filter_map(|op| op.out.clone())
        .filter(|out| out.starts_with("__molt_split_chunk_continue"))
        .collect();
    assert_eq!(
        control_outs.len(),
        chunks.len(),
        "void split chunks must return an explicit continuation status"
    );
    for out in &control_outs {
        assert!(
            stub.ops.iter().any(|op| {
                op.kind == molt_ir::OpKind::BrIf
                    && op
                        .args
                        .as_ref()
                        .is_some_and(|args| args.iter().any(|arg| arg == out))
            }),
            "stub must branch on chunk continuation status `{out}`"
        );
    }
    let mut observed_live_out_store_before_cloned_suffix = false;
    let mut observed_cloned_suffix_stop_return = false;
    for chunk in &chunks {
        assert!(
            chunk.ops.len() <= 80,
            "cloned shared suffix must not recreate an oversized chunk: {} ops",
            chunk.ops.len()
        );
        let labels: std::collections::BTreeSet<i64> = chunk
            .ops
            .iter()
            .filter(|op| {
                matches!(
                    op.kind,
                    molt_ir::OpKind::Label | molt_ir::OpKind::StateLabel
                )
            })
            .filter_map(|op| op.value)
            .collect();
        let source_labels = BTreeSet::from([32, 352, 430, 523]);
        let cloned_skip_labels: Vec<i64> = labels.difference(&source_labels).copied().collect();
        let cloned_handler = chunk
            .ops
            .iter()
            .position(|op| op.kind == molt_ir::OpKind::Label && op.value == Some(32));
        if !cloned_skip_labels.is_empty() {
            let handler_idx = cloned_handler.expect("cloned chunk must include handler label 32");
            assert!(handler_idx > 0);
            let guard = &chunk.ops[handler_idx - 1];
            assert_eq!(
                guard.kind,
                molt_ir::OpKind::Jump,
                "normal chunk fallthrough must skip the cloned exception tail"
            );
            assert_ne!(guard.value, Some(32));
            observed_cloned_suffix_stop_return |=
                chunk.ops[handler_idx..].windows(2).any(|window| {
                    window[0].kind == molt_ir::OpKind::ConstNone
                        && window[0].out.as_ref().is_some_and(|out| {
                            window[1]
                                .args
                                .as_ref()
                                .is_some_and(|args| args == std::slice::from_ref(out))
                        })
                        && window[1].kind == molt_ir::OpKind::Ret
                });
            for (idx, op) in chunk.ops.iter().enumerate() {
                if op.kind == molt_ir::OpKind::StoreIndex
                    && op
                        .args
                        .as_ref()
                        .is_some_and(|args| args.iter().any(|arg| arg == "v0"))
                {
                    assert!(
                        idx < handler_idx - 1,
                        "split-frame live-out stores must execute before skipping cloned tails"
                    );
                    observed_live_out_store_before_cloned_suffix = true;
                }
            }
        }
        for op in &chunk.ops {
            if matches!(
                op.kind,
                molt_ir::OpKind::CheckException | molt_ir::OpKind::Jump | molt_ir::OpKind::BrIf
            ) && let Some(target) = op.value
            {
                assert!(
                    labels.contains(&target),
                    "chunk `{}` retains external control-flow target {}",
                    chunk.name,
                    target
                );
            }
        }
    }
    assert!(
        observed_live_out_store_before_cloned_suffix,
        "test must cover a live-out split-frame store in a suffix-cloned chunk"
    );
    assert!(
        observed_cloned_suffix_stop_return,
        "cloned terminal suffixes must tell the stub not to run later chunks"
    );
}

#[test]
fn split_large_function_delays_suffix_clone_until_cleanup_reads_are_available() {
    let mut ops = vec![
        OpIR {
            kind: molt_ir::OpKind::Line,
            value: Some(1),
            ..OpIR::new(molt_ir::OpKind::Line)
        },
        make_const_int("early", 1),
        OpIR {
            kind: molt_ir::OpKind::CheckException,
            value: Some(90),
            ..OpIR::new(molt_ir::OpKind::CheckException)
        },
    ];
    for i in 0..5 {
        ops.push(make_const_int(&format!("filler_{i}"), i));
    }
    ops.push(OpIR {
        kind: molt_ir::OpKind::Line,
        value: Some(2),
        ..OpIR::new(molt_ir::OpKind::Line)
    });
    ops.push(make_const_int("cleanup_owned", 99));
    ops.push(OpIR {
        kind: molt_ir::OpKind::Line,
        value: Some(3),
        ..OpIR::new(molt_ir::OpKind::Line)
    });
    ops.push(OpIR {
        kind: molt_ir::OpKind::Label,
        value: Some(90),
        ..OpIR::new(molt_ir::OpKind::Label)
    });
    ops.push(make_ref_op(molt_ir::OpKind::DecRef, "cleanup_owned"));
    ops.push(make_op(molt_ir::OpKind::RetVoid));

    let func = FunctionIR {
        module: None,
        return_abi: molt_ir::FunctionReturnAbi::Value,
        name: "cleanup_suffix".to_string(),
        params: vec![],
        param_types: None,
        source_file: None,
        is_extern: false,
        codegen_partition: false,
        frame_locals_exposed: false,
        entries_resolved: false,
        code_temperature: Default::default(),
        execution_kind: Default::default(),
        parameter_custody: Vec::new(),
        execution_context: ExecutionContextPolicy::Inherited,
        ops,
    };

    let (stub, chunks) =
        split_for_test(func, 8).expect("later safe split point should carry cleanup suffix inputs");

    assert_eq!(stub.name, "cleanup_suffix");
    assert_eq!(
        chunks.len(),
        2,
        "the first eligible line boundary is unsafe, so splitting must wait for the cleanup input definition"
    );
    for chunk in &chunks {
        verify_split_function_def_use(chunk).expect("chunk def-use must verify");
    }
    verify_split_function_def_use(&stub).expect("stub def-use must verify");

    let first = &chunks[0];
    let cleanup_def = first
        .ops
        .iter()
        .position(|op| op.out.as_deref() == Some("cleanup_owned"))
        .expect("safe chunk must include the cleanup-owned definition");
    let cleanup_drop = first
        .ops
        .iter()
        .position(|op| {
            op.kind == molt_ir::OpKind::DecRef
                && op
                    .args
                    .as_ref()
                    .is_some_and(|args| args.iter().any(|arg| arg == "cleanup_owned"))
        })
        .expect("safe chunk must clone the cleanup drop");
    assert!(
        cleanup_def < cleanup_drop,
        "cloned cleanup suffix must not read a value before the extracted chunk defines it"
    );
}

#[test]
fn split_large_function_void_only_stub_returns_none() {
    let func = FunctionIR {
        module: None,
        return_abi: molt_ir::FunctionReturnAbi::Void,
        name: "void_only".to_string(),
        params: vec!["p0".to_string()],
        param_types: None,
        source_file: None,
        is_extern: false,
        codegen_partition: false,
        frame_locals_exposed: false,
        entries_resolved: false,
        code_temperature: Default::default(),
        execution_kind: Default::default(),
        parameter_custody: Vec::new(),
        execution_context: ExecutionContextPolicy::Inherited,
        ops: vec![
            OpIR {
                kind: molt_ir::OpKind::Line,
                value: Some(1),
                ..OpIR::new(molt_ir::OpKind::Line)
            },
            OpIR {
                kind: molt_ir::OpKind::Line,
                value: Some(2),
                ..OpIR::new(molt_ir::OpKind::Line)
            },
            OpIR {
                kind: molt_ir::OpKind::Line,
                value: Some(3),
                ..OpIR::new(molt_ir::OpKind::Line)
            },
            make_op(molt_ir::OpKind::RetVoid),
        ],
    };

    let (stub, chunks) = split_for_test(func, 2).expect("expected split");

    assert!(!chunks.is_empty());
    assert_eq!(
        stub.ops.last().map(|op| op.kind),
        Some(molt_ir::OpKind::RetVoid),
        "void-only split stubs must terminate explicitly with ret_void",
    );
}

fn checked_local_split_fixture(returns_value: bool) -> FunctionIR {
    let mut ops = vec![
        OpIR {
            kind: molt_ir::OpKind::TraceEnterSlot,
            s_value: Some("framed_large".into()),
            ..OpIR::new(molt_ir::OpKind::TraceEnterSlot)
        },
        OpIR {
            kind: molt_ir::OpKind::CheckException,
            // Deliberately collide with the first synthetic-label candidate.
            value: Some(0),
            ..OpIR::new(molt_ir::OpKind::CheckException)
        },
        OpIR {
            kind: molt_ir::OpKind::FrameLocalsSet,
            args: Some(vec!["locals".to_string()]),
            ..OpIR::new(molt_ir::OpKind::FrameLocalsSet)
        },
    ];
    for line in 1..=6 {
        ops.push(OpIR {
            kind: molt_ir::OpKind::Line,
            value: Some(line),
            ..OpIR::new(molt_ir::OpKind::Line)
        });
        ops.push(OpIR {
            kind: molt_ir::OpKind::ConstNone,
            out: Some(format!("value_{line}")),
            ..OpIR::new(molt_ir::OpKind::ConstNone)
        });
    }
    ops.extend([
        OpIR {
            kind: molt_ir::OpKind::TraceExit,
            ..OpIR::new(molt_ir::OpKind::TraceExit)
        },
        OpIR {
            kind: if returns_value {
                molt_ir::OpKind::Ret
            } else {
                molt_ir::OpKind::RetVoid
            },
            // A value from the first chunk exercises heap-frame transport and
            // proves the entry guard precedes synthetic frame allocation.
            args: returns_value.then(|| vec!["value_1".to_string()]),
            ..OpIR::new(if returns_value {
                molt_ir::OpKind::Ret
            } else {
                molt_ir::OpKind::RetVoid
            })
        },
        OpIR {
            kind: molt_ir::OpKind::Label,
            value: Some(0),
            ..OpIR::new(molt_ir::OpKind::Label)
        },
        make_op(molt_ir::OpKind::TraceExit),
        make_op(molt_ir::OpKind::RetVoid),
    ]);
    FunctionIR {
        return_abi: if returns_value {
            molt_ir::FunctionReturnAbi::Value
        } else {
            molt_ir::FunctionReturnAbi::Void
        },
        name: "framed_large".to_string(),
        params: vec!["locals".to_string()],
        ops,
        source_file: Some("framed_large.py".to_string()),
        execution_context: ExecutionContextPolicy::Local,
        ..FunctionIR::default()
    }
}

#[test]
fn split_local_execution_frame_keeps_lifecycle_in_stub_and_threads_inherited_chunks() {
    let original = checked_local_split_fixture(false);
    let original_entry = original.ops[..2].to_vec();
    let original_failure_tail = original.ops[original.ops.len() - 3..].to_vec();
    let (stub, chunks) = split_for_test(original, 3).expect("expected framed split");
    assert_eq!(stub.execution_context, ExecutionContextPolicy::Local);
    assert_eq!(stub.ops[..2], original_entry);
    assert_eq!(stub.ops[stub.ops.len() - 3..], original_failure_tail);
    assert_eq!(
        stub.ops
            .iter()
            .filter(|op| op.kind == molt_ir::OpKind::TraceEnterSlot)
            .count(),
        1
    );
    for (index, op) in stub.ops.iter().enumerate() {
        if op.kind.is_return_terminator() {
            assert_eq!(stub.ops[index - 1].kind, molt_ir::OpKind::TraceExit);
        }
    }
    let calls = stub
        .ops
        .iter()
        .filter(|op| op.kind == molt_ir::OpKind::CallInternal)
        .collect::<Vec<_>>();
    assert_eq!(calls.len(), chunks.len());
    assert!(calls.iter().all(|op| op.passes_execution_context));
    assert!(chunks.iter().all(|chunk| {
        chunk.execution_context == ExecutionContextPolicy::Inherited
            && chunk.ops.iter().all(|op| {
                !matches!(
                    op.kind,
                    molt_ir::OpKind::TraceEnterSlot | molt_ir::OpKind::TraceExit
                )
            })
            && chunk
                .ops
                .iter()
                .all(|op| !(op.kind).uses_function_label_id() || op.value != Some(0))
    }));
    let stub_labels = stub
        .ops
        .iter()
        .filter(|op| op.kind.is_verifier_label_definition())
        .filter_map(|op| op.value)
        .collect::<Vec<_>>();
    assert_eq!(
        stub_labels.len(),
        stub_labels.iter().copied().collect::<BTreeSet<_>>().len(),
        "synthetic labels must not reuse the retained entry-failure label"
    );
    assert!(
        chunks
            .iter()
            .flat_map(|chunk| &chunk.ops)
            .any(|op| matches!(
                op.kind,
                molt_ir::OpKind::Line | molt_ir::OpKind::FrameLocalsSet
            ))
    );
    crate::validate_simple_ir(&{
        let mut ir = SimpleIR {
            functions: std::iter::once(stub).chain(chunks).collect(),
            profile: None,
        };
        ir.resolve_function_references().unwrap();
        ir
    })
    .expect("the transformed SimpleIR execution-context ABI must validate");
}

#[test]
fn split_checked_entry_preserves_value_return_before_ownership_lowering() {
    let mut original = checked_local_split_fixture(true);
    let typed = crate::tir::lower_from_simple::lower_to_tir(&Default::default(), &original);
    original.ops = crate::tir::lower_to_simple::lower_to_simple_ir(&Default::default(), &typed);
    assert_eq!(typed.return_abi, original.return_abi);
    let original_entry = original.ops[..2].to_vec();
    let entry_failure_label = original_entry[1].value.expect("checked entry target");
    let original_failure_tail = original.ops[original.ops.len() - 3..].to_vec();
    let (stub, chunks) = split_for_test(original, 3).expect("expected checked value-return split");
    assert_eq!(stub.return_abi, molt_ir::FunctionReturnAbi::Value);
    assert_eq!(stub.ops[..2], original_entry);
    assert_eq!(stub.ops[stub.ops.len() - 3..], original_failure_tail);
    let frame_allocation = stub
        .ops
        .iter()
        .position(|op| op.kind == molt_ir::OpKind::ListNew)
        .expect("cross-chunk return value requires a split heap frame");
    let allocation_guard = &stub.ops[frame_allocation + 1];
    assert_eq!(allocation_guard.kind, molt_ir::OpKind::CheckException);
    let allocation_failure_label = allocation_guard.value.expect("targeted allocation guard");
    assert_ne!(allocation_failure_label, 0);
    assert!(
        stub.ops
            .iter()
            .position(|op| op.kind == molt_ir::OpKind::CallInternal)
            .is_some_and(|index| index > frame_allocation + 1),
        "allocation failure must be observed before any chunk executes"
    );
    let allocation_cleanup = stub
        .ops
        .iter()
        .position(|op| {
            op.kind == molt_ir::OpKind::Label && op.value == Some(allocation_failure_label)
        })
        .expect("allocation failure belongs to the owner's exception return");
    assert_eq!(
        stub.ops[allocation_cleanup..stub.ops.len() - 3]
            .iter()
            .map(|op| op.kind)
            .collect::<Vec<_>>(),
        [
            molt_ir::OpKind::Label,
            molt_ir::OpKind::TraceExit,
            molt_ir::OpKind::RetVoid
        ]
    );
    assert!(chunks.iter().all(|chunk| {
        chunk.ops.iter().all(|op| {
            !(op.kind).uses_function_label_id() || op.value != Some(allocation_failure_label)
        })
    }));
    assert!(
        stub.ops
            .iter()
            .any(crate::tir::simple_def_use::simple_ir_return_has_value)
    );
    assert!(!stub.ops.iter().any(is_drop_fact_marker_op));
    assert!(chunks.iter().all(|chunk| {
        !chunk.ops.iter().any(is_drop_fact_marker_op)
            && chunk.ops.iter().all(|op| {
                !matches!(
                    op.kind,
                    molt_ir::OpKind::TraceEnterSlot | molt_ir::OpKind::TraceExit
                ) && (!(op.kind).uses_function_label_id() || op.value != Some(entry_failure_label))
            })
    }));
    for (index, op) in stub.ops.iter().enumerate() {
        if op.kind.is_return_terminator() {
            assert_eq!(stub.ops[index - 1].kind, molt_ir::OpKind::TraceExit);
            assert_ne!(stub.ops[index - 2].kind, molt_ir::OpKind::TraceExit);
        }
    }
    crate::validate_simple_ir(&{
        let mut ir = SimpleIR {
            functions: std::iter::once(stub).chain(chunks).collect(),
            profile: None,
        };
        ir.resolve_function_references().unwrap();
        ir
    })
    .expect("value-returning owner must retain its original void entry-failure return");
}

#[test]
fn split_chunk_protocol_owns_abi_independently_of_owner_payload_and_roundtrip() {
    use molt_ir::FunctionReturnAbi::{Value, Void};

    for (owner_abi, has_payload) in [(Void, false), (Value, false), (Value, true)] {
        for (context, roundtrip) in [
            (ExecutionContextPolicy::Local, false),
            (ExecutionContextPolicy::Local, true),
            (ExecutionContextPolicy::Inherited, false),
            (ExecutionContextPolicy::Inherited, true),
        ] {
            let mut original = checked_local_split_fixture(has_payload);
            // Every return protocol must exercise a real later-chunk read,
            // including payload-free owners that otherwise need no split frame.
            let body_exit = original.ops.len() - 5;
            original.ops.insert(
                body_exit,
                make_arith(
                    molt_ir::OpKind::Eq,
                    &["value_1", "value_1"],
                    "later_comparison",
                ),
            );
            original.return_abi = owner_abi;
            original.execution_context = context;
            if context == ExecutionContextPolicy::Inherited {
                original.ops.truncate(original.ops.len() - 3);
                original.ops.drain(..2);
                original
                    .ops
                    .retain(|op| op.kind != molt_ir::OpKind::TraceExit);
            }
            if roundtrip {
                let typed =
                    crate::tir::lower_from_simple::lower_to_tir(&Default::default(), &original);
                original.ops =
                    crate::tir::lower_to_simple::lower_to_simple_ir(&Default::default(), &typed);
            }
            let (stub, chunks) = split_for_test(original, 3)
                .expect("checked entry must survive both source and SSA roundtrip");
            assert_eq!(stub.return_abi, owner_abi);
            assert!(
                chunks.len() > 1,
                "exercise intermediate and terminal chunks"
            );
            assert!(!stub.ops.iter().any(is_drop_fact_marker_op));
            assert!(
                chunks
                    .iter()
                    .any(|chunk| chunk.ops.iter().any(|op| op.kind == molt_ir::OpKind::Index)),
                "every protocol/context case must exercise frame-load placement"
            );
            assert_eq!(stub.ops.last().unwrap().kind, molt_ir::OpKind::RetVoid);
            assert_eq!(
                stub.ops
                    .iter()
                    .filter(|op| simple_ir_return_has_value(op))
                    .count(),
                usize::from(has_payload),
                "only the original payload may return a value; no synthetic None exits"
            );
            let calls = stub
                .ops
                .iter()
                .filter(|op| op.kind == molt_ir::OpKind::CallInternal)
                .collect::<Vec<_>>();
            assert_eq!(calls.len(), chunks.len());
            for (index, (chunk, call)) in chunks.iter().zip(calls).enumerate() {
                assert!(
                    !chunk.ops.iter().any(is_drop_fact_marker_op),
                    "new transports must be planned by their own ownership phase"
                );
                assert_eq!(call.s_value.as_deref(), Some(chunk.name.as_str()));
                let result = call.out.as_ref().expect("chunk call result");
                let expected_abi = if has_payload && index + 1 != chunks.len() {
                    Void
                } else {
                    Value
                };
                assert_eq!(chunk.return_abi, expected_abi);
                if !has_payload && index + 1 != chunks.len() {
                    let tail = &chunk.ops[chunk.ops.len() - 2..];
                    assert_eq!(tail[0].kind, molt_ir::OpKind::ConstBool);
                    assert_eq!(tail[0].value, Some(1), "normal fallthrough must continue");
                    assert_eq!(tail[1].kind, molt_ir::OpKind::Ret);
                    assert_eq!(
                        tail[1].args.as_deref(),
                        Some(std::slice::from_ref(tail[0].out.as_ref().unwrap()))
                    );
                }
                assert_eq!(
                    chunk.function_signature().unwrap().returns_value,
                    expected_abi == Value
                );
                let consumers = stub
                    .ops
                    .iter()
                    .filter(|op| op.args.as_ref().is_some_and(|args| args.contains(result)))
                    .map(|op| op.kind)
                    .collect::<Vec<_>>();
                assert_eq!(
                    consumers,
                    if !has_payload {
                        vec![molt_ir::OpKind::BrIf]
                    } else if expected_abi == Value {
                        vec![molt_ir::OpKind::Ret]
                    } else {
                        vec![]
                    },
                    "chunk signature and caller must agree on the result protocol"
                );
            }
            crate::validate_simple_ir(&{
                let mut ir = SimpleIR {
                    functions: std::iter::once(stub).chain(chunks).collect(),
                    profile: None,
                };
                ir.resolve_function_references().unwrap();
                ir
            })
            .expect("owner ABI and private chunk protocol must validate together");
        }
    }
}

#[test]
fn split_continuation_protocol_avoids_reserved_transport_names() {
    let reserved = [
        "__molt_split_frame",
        "__molt_split_frame_init",
        "__molt_split_frame_index",
        "__molt_split_frame_store_index",
        "__molt_split_chunk_continue",
        "__molt_split_chunk_discard",
        "__molt_split_continue_true",
        "__molt_split_continue_false",
    ]
    .map(str::to_string)
    .to_vec();
    let mut source = adversarial_named_large_function("continuation_collisions");
    source.params = reserved.clone();
    source.ops[3] = make_arith(
        molt_ir::OpKind::Add,
        &["first", "__molt_split_frame_index"],
        "second",
    );
    let (stub, chunks) = split_for_test(source, 2).expect("status transport must split");
    for function in std::iter::once(&stub).chain(&chunks) {
        for op in &function.ops {
            visit_simple_ir_defined_names(op, |name| {
                assert!(!reserved.iter().any(|reserved| reserved == name));
            });
        }
        verify_split_function_def_use(function).expect("transport remains collision-free");
    }
    crate::validate_simple_ir(&{
        let mut ir = SimpleIR {
            functions: std::iter::once(stub).chain(chunks).collect(),
            profile: None,
        };
        ir.resolve_function_references().unwrap();
        ir
    })
    .expect("collision-free status transport must preserve its ABI");
}

#[test]
fn split_nonisolated_local_entry_refuses_without_mutating_source_or_names() {
    let mut cases = Vec::new();
    let mut missing_guard = checked_local_split_fixture(false);
    missing_guard.ops.remove(1);
    cases.push(("missing guard", missing_guard, 3));
    let mut delayed_guard = checked_local_split_fixture(false);
    delayed_guard
        .ops
        .insert(1, make_const_int("before_guard", 9));
    cases.push(("delayed guard", delayed_guard, 3));
    let mut untargeted_guard = checked_local_split_fixture(false);
    untargeted_guard.ops[1].value = None;
    cases.push(("untargeted guard", untargeted_guard, 3));
    let mut fallthrough = checked_local_split_fixture(false);
    let tail_start = fallthrough.ops.len() - 3;
    fallthrough.ops.drain(tail_start - 2..tail_start);
    cases.push(("body falls through to entry cleanup", fallthrough, 3));
    let mut nonterminal_tail = checked_local_split_fixture(false);
    nonterminal_tail.ops.push(make_const_int("after_tail", 1));
    cases.push(("nonterminal entry cleanup", nonterminal_tail, 3));
    let mut early_return = checked_local_split_fixture(false);
    early_return.ops.splice(
        3..3,
        [
            make_op(molt_ir::OpKind::TraceExit),
            make_op(molt_ir::OpKind::RetVoid),
        ],
    );
    cases.push(("ordinary early return remains ineligible", early_return, 3));

    let mut staged_module = checked_local_split_fixture(false);
    staged_module.name = "molt_init_staged".to_string();
    staged_module.ops.splice(
        0..0,
        [
            make_const_int("module_setup", 1),
            OpIR {
                kind: molt_ir::OpKind::CheckException,
                value: Some(42),
                ..OpIR::new(molt_ir::OpKind::CheckException)
            },
        ],
    );
    let tail_start = staged_module.ops.len() - 3;
    staged_module.ops.splice(
        tail_start..tail_start,
        [
            OpIR {
                kind: molt_ir::OpKind::Label,
                value: Some(42),
                ..OpIR::new(molt_ir::OpKind::Label)
            },
            make_op(molt_ir::OpKind::RetVoid),
        ],
    );
    cases.push(("pre-entry module setup and cleanup", staged_module, 3));
    let mut shared_rollback = checked_local_split_fixture(false);
    let exit_index = shared_rollback.ops.len() - 2;
    shared_rollback.ops.insert(
        exit_index,
        OpIR {
            kind: molt_ir::OpKind::ModuleCacheDel,
            args: Some(vec!["locals".to_string()]),
            ..OpIR::new(molt_ir::OpKind::ModuleCacheDel)
        },
    );
    cases.push((
        "entry cleanup also owns module rollback",
        shared_rollback,
        3,
    ));

    for kind in [
        molt_ir::OpKind::CheckException,
        molt_ir::OpKind::AsyncWorkPoll,
        molt_ir::OpKind::Jump,
        molt_ir::OpKind::Goto,
        molt_ir::OpKind::BrIf,
        molt_ir::OpKind::TryStart,
        molt_ir::OpKind::TryEnd,
        molt_ir::OpKind::StateTransition,
        molt_ir::OpKind::StateYield,
        molt_ir::OpKind::Label,
        molt_ir::OpKind::StateLabel,
    ] {
        let mut shared_label = checked_local_split_fixture(false);
        shared_label.ops.insert(
            3,
            OpIR {
                kind,
                value: Some(0),
                ..OpIR::new(kind)
            },
        );
        cases.push((kind.as_str(), shared_label, 3));
    }
    cases.push(("late size refusal", checked_local_split_fixture(false), 0));
    cases.push((
        "initial size refusal",
        checked_local_split_fixture(false),
        usize::MAX,
    ));
    for (reason, function, max_ops) in cases {
        let mut occupied = BTreeSet::from([function.name.clone(), "untouched".to_string()]);
        let before_names = occupied.clone();
        let mut before = Vec::new();
        crate::write_function_ir_contract(
            &function,
            &molt_ir::FunctionTable::default(),
            &mut before,
        )
        .unwrap();
        let rejected = split_large_function(function, max_ops, &mut occupied).expect_err(reason);
        let mut after = Vec::new();
        crate::write_function_ir_contract(
            &rejected,
            &molt_ir::FunctionTable::default(),
            &mut after,
        )
        .unwrap();
        assert_eq!(after, before, "{reason}");
        assert_eq!(occupied, before_names, "{reason}");
    }
}

#[test]
fn splitting_preserves_existing_document_callees_and_binds_new_chunk_rows() {
    let provider = FunctionIR {
        name: "before_owner".into(),
        return_abi: molt_ir::FunctionReturnAbi::Void,
        ops: vec![make_op(molt_ir::OpKind::RetVoid)],
        ..FunctionIR::default()
    };
    let provider_id = molt_ir::FunctionId::from_index(0);
    let mut owner = adversarial_named_large_function("caller");
    owner.ops[3] = OpIR {
        callee: Some(provider_id),
        args: Some(vec![]),
        ..OpIR::new(molt_ir::OpKind::CallInternal)
    };
    let mut ir = SimpleIR {
        functions: vec![provider, owner],
        profile: None,
    };
    crate::validate_simple_ir(&ir).unwrap();
    let chunks =
        super::super::megafunction_split::split_megafunctions_at_limit(&mut ir, 2, None, |_| true);
    assert!(!chunks.is_empty());
    crate::validate_simple_ir(&ir).unwrap();
    let targets = |body: &FunctionIR| {
        body.ops
            .iter()
            .filter(|op| op.kind == molt_ir::OpKind::CallInternal)
            .map(|op| {
                op.callee
                    .expect("every outlined call has a document target")
            })
            .collect::<Vec<_>>()
    };
    let stub_targets: BTreeSet<_> = targets(&ir.functions[1]).into_iter().collect();
    assert_eq!(stub_targets, chunks.keys().copied().collect());
    assert!(
        chunks
            .values()
            .all(|owner| *owner == molt_ir::FunctionId::from_index(1))
    );
    let outlined_calls: Vec<_> = ir.functions[2..].iter().flat_map(targets).collect();
    assert_eq!(outlined_calls, [provider_id]);
}

#[test]
fn split_megafunctions_splits_module_chunks_at_native_default_threshold() {
    let mut ops = Vec::new();
    for i in 0..1401 {
        ops.push(OpIR {
            kind: molt_ir::OpKind::Line,
            value: Some(i),
            ..OpIR::new(molt_ir::OpKind::Line)
        });
        ops.push(make_const_int(&format!("v{i}"), i));
    }
    ops.push(make_op(molt_ir::OpKind::RetVoid));

    let mut ir = SimpleIR {
        functions: vec![FunctionIR {
            module: None,
            return_abi: molt_ir::FunctionReturnAbi::Value,
            name: "builtins__molt_module_chunk_2".to_string(),
            params: vec!["__molt_module_obj__".to_string()],
            param_types: None,
            source_file: None,
            is_extern: false,
            codegen_partition: false,
            frame_locals_exposed: false,
            entries_resolved: false,
            code_temperature: Default::default(),
            execution_kind: Default::default(),
            parameter_custody: Vec::new(),
            execution_context: ExecutionContextPolicy::Inherited,
            ops,
        }],
        profile: None,
    };

    let sources =
        super::super::megafunction_split::split_megafunctions_at_limit(&mut ir, 2000, None, |_| {
            true
        });
    assert!(
        ir.functions
            .iter()
            .all(|function| function.codegen_partition)
    );
    for (chunk, source) in &sources {
        assert_eq!(source.index(), 0);
        assert!(
            ir.functions[chunk.index()]
                .name
                .starts_with("__molt_chunk_v1_")
        );
    }
    assert_eq!(sources.len() + 1, ir.functions.len());

    let names: BTreeSet<&str> = ir.functions.iter().map(|func| func.name.as_str()).collect();
    assert!(
        names.contains("builtins__molt_module_chunk_2"),
        "stub must keep the original module chunk symbol"
    );
    assert!(
        names
            .iter()
            .any(|name| name.starts_with("__molt_chunk_v1_")),
        "module chunk should be split into backend private chunks at the native default threshold"
    );
}

// Rejection must return the exact input and must not reserve any names,
// including when failure happens after planning rather than at the size gate.
#[test]
fn split_refusal_preserves_contract_and_namespace() {
    for max_ops in [0, usize::MAX] {
        let function = adversarial_named_large_function("unchanged");
        let mut occupied = BTreeSet::from([function.name.clone()]);
        let before_names = occupied.clone();
        let mut before = Vec::new();
        crate::write_function_ir_contract(
            &function,
            &molt_ir::FunctionTable::default(),
            &mut before,
        )
        .unwrap();
        let rejected = split_large_function(function, max_ops, &mut occupied).unwrap_err();
        let mut after = Vec::new();
        crate::write_function_ir_contract(
            &rejected,
            &molt_ir::FunctionTable::default(),
            &mut after,
        )
        .unwrap();
        assert_eq!(after, before);
        assert_eq!(occupied, before_names);
    }
}

// The stub is the callable entry: it keeps the source's parameter custody, and
// every chunk is a transport that borrows its parameters. The stub moves a
// transferred argument into the split frame and every chunk that reads it
// takes it out, so the chunk that deletes or rebinds it holds its only
// reference there.
#[test]
fn split_keeps_entry_custody_on_the_stub_and_moves_transferred_bindings() {
    use molt_ir::ParameterCustody::{Borrowed, Transferred};
    let mut ops = Vec::new();
    for line in 1..=3 {
        ops.push(OpIR {
            kind: molt_ir::OpKind::Line,
            value: Some(line),
            ..OpIR::new(molt_ir::OpKind::Line)
        });
        ops.push(make_arith(
            molt_ir::OpKind::Add,
            &["borrowed", "owned"],
            &format!("sum_{line}"),
        ));
    }
    ops.push(OpIR {
        kind: molt_ir::OpKind::Line,
        value: Some(4),
        ..OpIR::new(molt_ir::OpKind::Line)
    });
    ops.push(make_ref_op(molt_ir::OpKind::DelBoundary, "owned"));
    ops.push(make_op(molt_ir::OpKind::RetVoid));
    let func = FunctionIR {
        return_abi: molt_ir::FunctionReturnAbi::Void,
        name: "owns_argument".to_string(),
        params: vec!["borrowed".to_string(), "owned".to_string()],
        parameter_custody: vec![Borrowed, Transferred],
        execution_context: ExecutionContextPolicy::Inherited,
        ops,
        ..FunctionIR::default()
    };
    let (stub, chunks) = split_for_test(func, 3).expect("expected split");
    assert_eq!(stub.parameter_custody, [Borrowed, Transferred]);
    assert!(chunks.len() > 1, "exercise more than one transport");
    assert!(
        stub.ops
            .iter()
            .filter(|op| op.kind == molt_ir::OpKind::CallInternal)
            .all(|call| call.cold().argument_custody.is_none()),
        "a chunk call adopts nothing"
    );
    for chunk in &chunks {
        assert!(chunk.parameter_custody.is_empty(), "{}", chunk.name);
        assert!(chunk.params.iter().any(|param| param == "borrowed"));
        assert!(
            !chunk.params.iter().any(|param| param == "owned"),
            "{}: the transferred argument travels in the frame",
            chunk.name
        );
    }
    let takes = chunks
        .iter()
        .flat_map(|chunk| chunk.ops.windows(2))
        .filter(|pair| {
            pair[0].kind == molt_ir::OpKind::Index
                && pair[0].out.as_deref() == Some("owned")
                && pair[1].kind == molt_ir::OpKind::StoreIndex
                && pair[1].args.as_deref().map(|args| &args[..2]) == pair[0].args.as_deref()
        })
        .count();
    assert_eq!(
        takes,
        chunks.len(),
        "each chunk takes the argument it reads"
    );
    let allocation = stub
        .ops
        .iter()
        .position(|op| op.kind == molt_ir::OpKind::ListNew)
        .expect("the split frame carries the transferred argument");
    assert!(
        stub.ops[allocation]
            .args
            .as_ref()
            .is_some_and(|args| args.iter().any(|arg| arg == "owned"))
    );
    assert_eq!(
        stub.ops[allocation + 1].kind,
        molt_ir::OpKind::CheckException
    );
    assert_eq!(stub.ops[allocation + 2].kind, molt_ir::OpKind::DelBoundary);
    assert_eq!(
        stub.ops[allocation + 2].args.as_deref(),
        Some(&["owned".to_string()][..]),
        "the stub gives up its own reference once the frame holds one"
    );
    crate::validate_simple_ir(&{
        let mut ir = SimpleIR {
            functions: std::iter::once(stub).chain(chunks).collect(),
            profile: None,
        };
        ir.resolve_function_references().unwrap();
        ir
    })
    .expect("split custody validates");
}

fn void_owner_with_conditional_early_return(context: ExecutionContextPolicy) -> FunctionIR {
    let line = |value| OpIR {
        kind: molt_ir::OpKind::Line,
        value: Some(value),
        ..OpIR::new(molt_ir::OpKind::Line)
    };
    let label = |value| OpIR {
        kind: molt_ir::OpKind::Label,
        value: Some(value),
        ..OpIR::new(molt_ir::OpKind::Label)
    };
    let mut ops = vec![line(1), make_const_int("stop", 0)];
    // `if stop: return` inside the first statement, as a module chunk lowers it.
    ops.push(OpIR {
        kind: molt_ir::OpKind::BrIf,
        args: Some(vec!["stop".to_string()]),
        value: Some(7),
        ..OpIR::new(molt_ir::OpKind::BrIf)
    });
    ops.push(OpIR {
        kind: molt_ir::OpKind::Jump,
        value: Some(8),
        ..OpIR::new(molt_ir::OpKind::Jump)
    });
    ops.push(label(7));
    ops.push(make_op(molt_ir::OpKind::RetVoid));
    ops.push(label(8));
    for value in 2..=5 {
        ops.push(line(value));
        ops.push(make_const_int(&format!("after_{value}"), value));
    }
    ops.push(make_op(molt_ir::OpKind::RetVoid));
    FunctionIR {
        return_abi: molt_ir::FunctionReturnAbi::Void,
        name: "early_return_owner".to_string(),
        execution_context: context,
        ops,
        ..FunctionIR::default()
    }
}

#[test]
fn split_carries_an_interior_empty_return_through_the_status_protocol() {
    let source = void_owner_with_conditional_early_return(ExecutionContextPolicy::Inherited);
    let (stub, chunks) =
        split_for_test(source, 3).expect("an empty early return rides the status protocol");
    assert!(chunks.len() >= 2);
    // Every chunk reports whether the owner continues; the stub returns as
    // soon as one says stop, so no later statement runs after the return.
    for chunk in &chunks {
        assert_eq!(chunk.return_abi, molt_ir::FunctionReturnAbi::Value);
        assert!(
            !chunk
                .ops
                .iter()
                .any(|op| op.kind.is_return_terminator() && !simple_ir_return_has_value(op)),
            "{} keeps an empty return",
            chunk.name
        );
    }
    let calls = stub
        .ops
        .iter()
        .filter(|op| op.kind == molt_ir::OpKind::CallInternal)
        .count();
    let dispatches = stub
        .ops
        .iter()
        .filter(|op| op.kind == molt_ir::OpKind::BrIf)
        .count();
    assert_eq!(calls, chunks.len());
    assert_eq!(dispatches, chunks.len(), "every chunk result is dispatched");
    crate::validate_simple_ir(&{
        let mut ir = SimpleIR {
            functions: std::iter::once(stub).chain(chunks).collect(),
            profile: None,
        };
        ir.resolve_function_references().unwrap();
        ir
    })
    .expect("the status transport preserves the owner ABI");
}

#[test]
fn checked_frame_owners_keep_the_single_exit_rule() {
    let source = void_owner_with_conditional_early_return(ExecutionContextPolicy::Local);
    assert!(split_for_test(source, 3).is_err());
}

#[test]
fn status_chunks_freeze_a_boxed_return_so_they_may_unwind() {
    // A chunk can raise; an unchecked raw scalar return cannot carry an unwind.
    let source = void_owner_with_conditional_early_return(ExecutionContextPolicy::Inherited);
    let (_, chunks) = split_for_test(source, 3).expect("split");
    // A chunk with a stop path returns the boxed empty value there, the value
    // an unwinding exit also carries. A chunk without one returns only its
    // continue status and may keep a raw carrier.
    let stops = |chunk: &FunctionIR| {
        chunk
            .ops
            .iter()
            .any(|op| op.kind == molt_ir::OpKind::ConstNone)
    };
    assert!(chunks.iter().any(stops), "the early return is a stop path");
    for chunk in chunks.iter().filter(|chunk| stops(chunk)) {
        let tir = crate::tir::lower_from_simple::lower_to_tir(&Default::default(), chunk);
        let (_, return_type) = crate::representation_plan::native_linkage_types(&tir);
        assert!(
            !return_type.is_numeric() && return_type != crate::tir::types::TirType::Bool,
            "{}: {return_type:?}",
            chunk.name
        );
    }
}

#[test]
fn a_statement_marker_before_a_pending_check_is_never_a_cut() {
    // Line 2 is followed by the check of line 1's last producer. Cutting there
    // would make the check consume the next chunk's transport failures.
    let line = |value| OpIR {
        kind: molt_ir::OpKind::Line,
        value: Some(value),
        ..OpIR::new(molt_ir::OpKind::Line)
    };
    let check = || OpIR {
        kind: molt_ir::OpKind::CheckException,
        value: Some(9),
        ..OpIR::new(molt_ir::OpKind::CheckException)
    };
    let mut ops = vec![line(1), make_const_int("a", 1), make_const_int("b", 2)];
    ops.push(line(2));
    ops.push(check());
    ops.push(make_const_int("c", 3));
    ops.push(line(3));
    ops.push(make_const_int("d", 4));
    ops.push(make_const_int("e", 5));
    ops.push(OpIR {
        kind: molt_ir::OpKind::Label,
        value: Some(9),
        ..OpIR::new(molt_ir::OpKind::Label)
    });
    ops.push(make_op(molt_ir::OpKind::RetVoid));
    let source = FunctionIR {
        return_abi: molt_ir::FunctionReturnAbi::Void,
        name: "pending_check_owner".to_string(),
        execution_context: ExecutionContextPolicy::Inherited,
        ops,
        ..FunctionIR::default()
    };
    // A budget of five admits line 3 with the cloned exception tail; under the
    // old rule the planner cut at line 2 instead.
    let (_, chunks) = split_for_test(source, 5).expect("line 3 is still a legal cut");
    assert!(chunks.len() >= 2);
    for chunk in &chunks {
        let first_source_op = chunk.ops.iter().find(|op| {
            !matches!(
                op.kind,
                molt_ir::OpKind::Index
                    | molt_ir::OpKind::StoreIndex
                    | molt_ir::OpKind::Const
                    | molt_ir::OpKind::ConstNone
            )
        });
        if let Some(first) = first_source_op
            && first.kind == molt_ir::OpKind::Line
        {
            let at = chunk
                .ops
                .iter()
                .position(|op| std::ptr::eq(op, first))
                .unwrap();
            assert_ne!(
                chunk.ops.get(at + 1).map(|op| op.kind),
                Some(molt_ir::OpKind::CheckException),
                "{} begins with a check that belongs to the previous statement",
                chunk.name
            );
        }
    }
}
