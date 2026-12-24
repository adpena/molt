use super::*;
use crate::NativeProgramScope;
use crate::runtime_import_abi::NATIVE_RUNTIME_HELPER_IMPORTS;
use cranelift_codegen::flowgraph::ControlFlowGraph;
use cranelift_codegen::ir::InstructionData;
use molt_ir::OpKind;
use molt_ir::runtime_callable_abi_generated::runtime_execution_abi;
use molt_ir::runtime_fn_generated::RuntimeFn;

/// The admission diagnostic of a checked compile; a decode refusal fails the test.
fn admission_refusal(
    error: crate::NativeApplicationError,
) -> molt_ir::ir_schema::FunctionOpShapeDiagnostic {
    match error {
        crate::NativeApplicationError::Admission(diagnostic) => diagnostic,
        other => panic!("expected an admission refusal, got {other}"),
    }
}

pub(super) fn cfg_reaches(
    cfg: &ControlFlowGraph,
    source: cranelift_codegen::ir::Block,
    target: cranelift_codegen::ir::Block,
) -> bool {
    let mut pending = vec![target];
    let mut seen = BTreeSet::new();
    while let Some(block) = pending.pop() {
        if !seen.insert(block) {
            continue;
        }
        if block == source {
            return true;
        }
        pending.extend(cfg.pred_iter(block).map(|predecessor| predecessor.block));
    }
    false
}

#[test]
fn closed_refcount_cfg_emits_identical_object_bytes() {
    let operand = |kind, name: &str| OpIR {
        args: Some(vec![name.into()]),
        ..OpIR::new(kind)
    };
    let function = FunctionIR {
        name: "closed_refcount_cfg".into(),
        return_abi: molt_ir::FunctionReturnAbi::Value,
        params: vec!["value".into(), "condition".into()],
        ops: vec![
            // A front body: drop insertion places the releases on both arms.
            OpIR {
                out: Some("alias".into()),
                ..operand(OpKind::BindingAlias, "value")
            },
            operand(OpKind::If, "condition"),
            OpIR::new(OpKind::Else),
            OpIR {
                out: Some("singleton".into()),
                ..OpIR::new(OpKind::ConstNone)
            },
            OpIR::new(OpKind::EndIf),
            operand(OpKind::Ret, "alias"),
        ],
        ..FunctionIR::default()
    };
    let mut first = None;
    for attempt in 0..8 {
        let mut backend = SimpleBackend::new(None, Default::default());
        // Reusable stdlib workers consume an already-owned body through this
        // path. Fresh backend/fact maps must not change its object identity.
        backend.program_scope = NativeProgramScope::ObjectConstituent;
        let bytes = backend
            .compile(SimpleIR {
                functions: vec![function.clone()],
                profile: None,
            })
            .bytes;
        if let Some(previous) = &first {
            assert_eq!(
                previous, &bytes,
                "closed RC object differs on attempt {attempt}"
            );
        } else {
            first = Some(bytes);
        }
    }
}

#[test]
fn iterator_lowering_preserves_materialized_values_and_unpack_consumers() {
    for unboxed in [false, true] {
        let mut ops = if unboxed {
            vec![OpIR {
                args: Some(vec!["iterator".into()]),
                var: Some("next_value".into()),
                out: Some("done".into()),
                ..OpIR::new(OpKind::IterNextUnboxed)
            }]
        } else {
            vec![
                OpIR {
                    args: Some(vec!["iterator".into()]),
                    out: Some("pair".into()),
                    ..OpIR::new(OpKind::IterNext)
                },
                OpIR {
                    value: Some(1),
                    out: Some("one".into()),
                    ..OpIR::new(OpKind::Const)
                },
                OpIR {
                    args: Some(vec!["pair".into(), "one".into()]),
                    out: Some("done".into()),
                    ..OpIR::new(OpKind::Index)
                },
                OpIR {
                    value: Some(0),
                    out: Some("zero".into()),
                    ..OpIR::new(OpKind::Const)
                },
                OpIR {
                    args: Some(vec!["pair".into(), "zero".into()]),
                    out: Some("next_value".into()),
                    ..OpIR::new(OpKind::Index)
                },
            ]
        };
        ops.extend([
            OpIR {
                args: Some(vec!["next_value".into(), "left".into(), "right".into()]),
                value: Some(2),
                ..OpIR::new(OpKind::UnpackSequence)
            },
            OpIR {
                args: Some(vec![if unboxed { "next_value" } else { "pair" }.into()]),
                ..OpIR::new(OpKind::Ret)
            },
        ]);
        let compiled = compile_function_to_clif_with_imports(
            vec![FunctionIR {
                return_abi: molt_ir::FunctionReturnAbi::Value,
                name: "observable_iterator_value".into(),
                params: vec!["iterator".into()],
                ops,
                ..FunctionIR::default()
            }],
            "observable_iterator_value",
        );
        let next = if unboxed {
            "molt_iter_next_unboxed"
        } else {
            "molt_iter_next"
        };
        for helper in [next, "molt_unpack_sequence"] {
            let id = compiled.import_ids.get(helper).unwrap_or_else(|| {
                panic!("missing {helper}: native lowering replaced an observable value")
            });
            assert_eq!(
                call_sites_for_import(&compiled.function, *id).len(),
                1,
                "{helper}"
            );
        }
        assert!(
            !compiled.import_ids.contains_key("molt_iter_next_unpack2"),
            "native lowering never fuses: an unpack that is not the item's sole use keeps the tuple"
        );
    }
}

#[test]
fn proven_pair_step_lowers_to_one_call_with_two_out_words() {
    // TIR pass pair_unpack emits this op only for a sole-use two-target unpack;
    // native lowering selects its one call and reads both words.
    let ops = vec![
        OpIR {
            args: Some(vec![
                "iterator".into(),
                "left".into(),
                "right".into(),
                "done".into(),
            ]),
            ..OpIR::new(OpKind::IterNextUnpack2)
        },
        OpIR {
            args: Some(vec!["left".into(), "right".into()]),
            out: Some("pair".into()),
            ..OpIR::new(OpKind::TupleNew)
        },
        OpIR {
            args: Some(vec!["pair".into()]),
            ..OpIR::new(OpKind::Ret)
        },
    ];
    let compiled = compile_function_to_clif_with_imports(
        vec![FunctionIR {
            return_abi: molt_ir::FunctionReturnAbi::Value,
            name: "proven_pair_step".into(),
            params: vec!["iterator".into()],
            ops,
            ..FunctionIR::default()
        }],
        "proven_pair_step",
    );
    let id = compiled
        .import_ids
        .get("molt_iter_next_unpack2")
        .expect("the fused step imports its entry");
    assert_eq!(call_sites_for_import(&compiled.function, *id).len(), 1);
    for helper in ["molt_iter_next_unboxed", "molt_unpack_sequence"] {
        assert!(
            !compiled.import_ids.contains_key(helper),
            "{helper}: the fused step makes no item"
        );
    }
}
#[test]
fn direct_and_dynamic_calls_release_only_discarded_owned_results() {
    for (kind, argc, target, runtime_symbol, owns_result, returns_value) in [
        (
            OpKind::Call,
            1,
            Some("molt_classmethod_new"),
            None,
            true,
            true,
        ),
        (
            OpKind::Call,
            1,
            Some("molt_trace_set_line"),
            None,
            false,
            true,
        ),
        (
            OpKind::Call,
            0,
            Some("molt_runtime_init"),
            None,
            false,
            true,
        ),
        (
            OpKind::Call,
            0,
            Some("molt_print_newline"),
            None,
            false,
            false,
        ),
        (OpKind::Call, 1, Some("owned_call_target"), None, true, true),
        (
            OpKind::CallInternal,
            1,
            Some("owned_call_target"),
            None,
            true,
            true,
        ),
        (
            OpKind::Call,
            1,
            Some("external_owned_target"),
            None,
            true,
            true,
        ),
        (
            OpKind::CallInternal,
            1,
            Some("external_owned_target"),
            None,
            true,
            true,
        ),
        (
            OpKind::CallInternal,
            0,
            Some("external_void_target"),
            None,
            false,
            false,
        ),
        (
            OpKind::CallFunc,
            1,
            None,
            Some("molt_call_func_fast0"),
            true,
            true,
        ),
        (
            OpKind::CallFunc,
            5,
            None,
            Some("molt_call_bind"),
            true,
            true,
        ),
        (
            OpKind::CallBind,
            2,
            None,
            Some("molt_call_bind_ic"),
            true,
            true,
        ),
        (
            OpKind::CallIndirect,
            2,
            None,
            Some("molt_call_indirect_ic"),
            true,
            true,
        ),
        (
            OpKind::CallGuarded,
            2,
            Some("owned_call_target"),
            Some("molt_call_func_fast1"),
            true,
            true,
        ),
        (
            OpKind::CallGuarded,
            1,
            Some("owned_call_target"),
            Some("molt_call_func_fast0"),
            true,
            true,
        ),
        (
            OpKind::CallMethod,
            1,
            None,
            Some("molt_call_bind_ic"),
            true,
            true,
        ),
        (
            OpKind::CallMethod,
            1,
            Some("BoundMethod:str:upper"),
            Some("molt_fast_str_upper"),
            true,
            true,
        ),
        (
            OpKind::CallLoadedMethod,
            2,
            None,
            Some("molt_call_loaded_method0"),
            true,
            true,
        ),
        (
            OpKind::InvokeFfi,
            1,
            None,
            Some("molt_invoke_ffi_ic"),
            true,
            true,
        ),
        (
            OpKind::InvokeFfi,
            1,
            Some("molt.object_call_v1"),
            None,
            true,
            true,
        ),
        (
            OpKind::InvokeFfi,
            3,
            Some("molt.pyinit_module_v1"),
            Some("molt_cpython_abi_run_static_extension_init"),
            true,
            true,
        ),
    ] {
        for bound in [false, true] {
            if target == Some("molt_print_newline") && bound {
                continue;
            }
            let native_abi = (kind == OpKind::InvokeFfi).then_some(target).flatten();
            let mut external_owned = FunctionIR {
                return_abi: molt_ir::FunctionReturnAbi::Value,
                name: "external_owned_target".into(),
                params: vec!["arg".into()],
                ops: vec![OpIR {
                    args: Some(vec!["arg".into()]),
                    ..OpIR::new(OpKind::Ret)
                }],
                ..FunctionIR::default()
            };
            let mut external_void = FunctionIR {
                return_abi: molt_ir::FunctionReturnAbi::Void,
                name: "external_void_target".into(),
                ops: vec![OpIR {
                    ..OpIR::new(OpKind::RetVoid)
                }],
                ..FunctionIR::default()
            };
            let context = SimpleBackend::prepare_module_context(
                &Default::default(),
                &Default::default(),
                &Default::default(),
                &mut vec![external_owned.clone(), external_void.clone()],
            );
            external_owned.externalize_with_signature().unwrap();
            external_void.externalize_with_signature().unwrap();
            let functions = vec![
                FunctionIR {
                    return_abi: molt_ir::FunctionReturnAbi::Value,
                    name: "call_ownership_probe".into(),
                    params: vec!["value".into()],
                    // CALL after a method load is a source call: it adopts
                    // every operand, so the final IR is drop-inserted and
                    // retains the borrowed parameter per adopting position.
                    ops: if kind == OpKind::CallLoadedMethod {
                        std::iter::once(OpIR {
                            ..OpIR::new(OpKind::DropInserted)
                        })
                        .chain((0..argc).map(|_| OpIR {
                            args: Some(vec!["value".into()]),
                            ..OpIR::new(OpKind::IncRef)
                        }))
                        .collect::<Vec<_>>()
                    } else {
                        Vec::new()
                    }
                    .into_iter()
                    .chain([
                        OpIR {
                            args: Some(vec!["value".into(); argc]),
                            out: bound.then(|| "result".into()),
                            s_value: target.map(str::to_string),
                            ..OpIR::new(kind)
                        }
                        .with_cold(|cold| {
                            cold.argument_custody = (kind == OpKind::CallLoadedMethod)
                                .then(|| vec![molt_ir::ParameterCustody::Transferred; argc]);
                            cold.native_callable_export = native_abi.map(|_| "native.probe".into());
                            cold.native_callable_binding = native_abi.map(|_| {
                                molt_ir::tir::op_routing::NativeCallableBinding::DirectSymbol
                            });
                            cold.native_callable_symbol = native_abi.map(|_| "native_probe".into());
                            cold.native_callable_abi = native_abi.map(|abi| {
                                molt_ir::native_callable_abi::parse_native_callable_abi(abi)
                                    .expect("fixture names a declared ABI")
                            });
                        }),
                        OpIR {
                            args: Some(vec![if bound { "result" } else { "value" }.into()]),
                            ..OpIR::new(OpKind::Ret)
                        },
                    ])
                    .collect(),
                    ..FunctionIR::default()
                },
                FunctionIR {
                    return_abi: molt_ir::FunctionReturnAbi::Value,
                    name: "owned_call_target".into(),
                    params: vec!["arg".into()],
                    ops: vec![OpIR {
                        args: Some(vec!["arg".into()]),
                        ..OpIR::new(OpKind::Ret)
                    }],
                    ..FunctionIR::default()
                },
                external_owned,
                external_void,
            ];
            let backend = if native_abi.is_some() {
                compile_final_functions(
                    finalize_through_tir(functions),
                    &["call_ownership_probe"],
                    Some(context),
                )
            } else {
                compile_selected_with_context(functions, &["call_ownership_probe"], Some(context))
            };
            let compiled = compiled_clif(backend, "call_ownership_probe");
            let function = &compiled.function;
            // All imports come from the object module's declarations. Select
            // the direct target or dynamic helper, excluding bookkeeping calls
            // without relying on instruction order.
            let mut calls = Vec::new();
            for block in function.layout.blocks() {
                for inst in function.layout.block_insts(block) {
                    if kind == OpKind::CallFunc
                        && matches!(
                            function.dfg.insts[inst],
                            InstructionData::CallIndirect { .. }
                        )
                    {
                        let context = function
                            .dfg
                            .block_params(function.layout.entry_block().expect("compiled entry"))
                            [0];
                        assert_eq!(
                            function.dfg.inst_args(inst)[1],
                            context,
                            "indirect Python calls forward the exact leading context"
                        );
                        calls.push(inst);
                        continue;
                    }
                    let InstructionData::Call { func_ref, .. } = function.dfg.insts[inst] else {
                        continue;
                    };
                    let ExternalName::User(name) = function.dfg.ext_funcs[func_ref].name else {
                        continue;
                    };
                    let name = &function.params.user_named_funcs()[name];
                    let registered = compiled
                        .import_ids
                        .values()
                        .any(|id| name.namespace == 0 && name.index == id.as_u32());
                    let selected_runtime = runtime_symbol
                        .or(native_abi.map(|_| "native_probe"))
                        .or(target)
                        .and_then(|symbol| compiled.import_ids.get(symbol))
                        .is_some_and(|id| name.namespace == 0 && name.index == id.as_u32());
                    if !registered || selected_runtime {
                        calls.push(inst);
                    }
                }
            }
            assert!(
                !calls.is_empty(),
                "{kind} {target:?}: {}",
                function.display()
            );
            let owners: Vec<_> = calls
                .iter()
                .flat_map(|&inst| function.dfg.inst_results(inst))
                .copied()
                .collect();
            assert_eq!(!owners.is_empty(), returns_value, "{kind} {target:?}");
            for symbol in ["molt_dec_ref_obj", "molt_inc_ref_obj"] {
                let sites = if symbol == "molt_dec_ref_obj" {
                    release_call_sites(function, &compiled.import_ids)
                } else {
                    compiled
                        .import_ids
                        .get(symbol)
                        .map_or_else(Vec::new, |&import| call_sites_for_import(function, import))
                };
                let matching = sites
                    .into_iter()
                    .filter(|(_, inst)| {
                        let args = attached_arguments(function, *inst);
                        args.len() == 1
                            && owners.iter().any(|owner| {
                                canonical_value_sources(function, args[0]).contains(owner)
                            })
                    })
                    .collect::<Vec<_>>();
                if native_abi.is_some() && symbol == "molt_dec_ref_obj" {
                    let cfg = ControlFlowGraph::with_function(function);
                    let mut returns_owner = false;
                    for block in function.layout.blocks() {
                        for inst in function.layout.block_insts(block) {
                            if function.dfg.insts[inst].opcode() == Opcode::Return
                                && function.dfg.inst_args(inst).iter().any(|value| {
                                    owners.iter().any(|owner| {
                                        canonical_value_sources(function, *value).contains(owner)
                                    })
                                })
                            {
                                returns_owner = true;
                                assert!(
                                    matching
                                        .iter()
                                        .all(|(release, _)| !cfg_reaches(&cfg, *release, block)),
                                    "return transfers its live owner: {}",
                                    function.display()
                                );
                            }
                        }
                    }
                    assert_eq!(returns_owner, bound, "{kind} {target:?}");
                    if !bound {
                        assert!(
                            !matching.is_empty(),
                            "discarded native result must be released"
                        );
                    }
                    for &(release, inst) in &matching {
                        assert!(
                            matching
                                .iter()
                                .all(|&(other, next)| inst == next
                                    || !cfg_reaches(&cfg, release, other)),
                            "one path releases the same native result twice: {}",
                            function.display()
                        );
                    }
                    continue;
                }
                let expected = usize::from(match symbol {
                    "molt_dec_ref_obj" => owns_result && !bound,
                    "molt_inc_ref_obj" => bound && target == Some("molt_trace_set_line"),
                    _ => unreachable!(),
                });
                assert_eq!(
                    matching.len(),
                    expected,
                    "{kind} {target:?}, bound={bound}, {symbol}: {}",
                    function.display()
                );
            }
        }
    }
}

#[test]
fn direct_calls_reject_void_outputs_helper_only_entries_and_internal_runtime_targets() {
    for (kind, target, argc) in [
        (OpKind::Call, "molt_print_newline", 0),
        (OpKind::Call, "molt_function_closure_bits", 1),
        (OpKind::Call, "molt_is_truthy", 1),
        (OpKind::CallInternal, "molt_classmethod_new", 1),
    ] {
        let outcome = std::panic::catch_unwind(|| {
            compile_function_to_clif_with_imports(
                vec![FunctionIR {
                    return_abi: molt_ir::FunctionReturnAbi::Value,
                    name: "invalid_call_probe".into(),
                    params: vec!["arg".into()],
                    ops: vec![
                        OpIR {
                            s_value: Some(target.into()),
                            args: Some(vec!["arg".into(); argc]),
                            out: Some("result".into()),
                            ..OpIR::new(kind)
                        },
                        OpIR {
                            args: Some(vec!["result".into()]),
                            ..OpIR::new(OpKind::Ret)
                        },
                    ],
                    ..FunctionIR::default()
                }],
                "invalid_call_probe",
            );
        });
        assert!(
            outcome.is_err(),
            "{kind} {target} must reject the invalid result ABI"
        );
    }
}

#[test]
fn callable_constructors_release_only_discarded_owned_results() {
    for (kind, argc) in [
        (OpKind::FuncNew, 0),
        (OpKind::FuncNewClosure, 1),
        (OpKind::BuiltinFunc, 0),
        (OpKind::CodeNew, 9),
        (OpKind::CallargsNew, 0),
        (OpKind::ClassmethodNew, 1),
        (OpKind::StaticmethodNew, 1),
        (OpKind::PropertyNew, 3),
        (OpKind::BoundMethodNew, 2),
        (OpKind::AsyncgenNew, 1),
    ] {
        for bound in [false, true] {
            let mut constructor = OpIR {
                args: Some(vec!["value".into(); argc]),
                out: bound.then(|| "created".into()),
                ..OpIR::new(kind)
            };
            if matches!(
                kind,
                OpKind::FuncNew | OpKind::FuncNewClosure | OpKind::BuiltinFunc
            ) {
                constructor.s_value = Some(
                    if kind == OpKind::BuiltinFunc {
                        "molt_sys_version"
                    } else {
                        "callable_result_target"
                    }
                    .into(),
                );
                constructor.value = Some(0);
            }
            let compiled = compile_function_to_clif_with_imports(
                vec![
                    FunctionIR {
                        return_abi: molt_ir::FunctionReturnAbi::Value,
                        name: "callable_result_probe".into(),
                        params: vec!["value".into()],
                        ops: vec![
                            constructor,
                            OpIR {
                                args: Some(vec![if bound { "created" } else { "value" }.into()]),
                                ..OpIR::new(OpKind::Ret)
                            },
                        ],
                        ..FunctionIR::default()
                    },
                    FunctionIR {
                        return_abi: molt_ir::FunctionReturnAbi::Value,
                        name: "callable_result_target".into(),
                        params: if kind == OpKind::FuncNewClosure {
                            vec![molt_ir::MOLT_CLOSURE_PARAM_NAME.into()]
                        } else {
                            vec![]
                        },
                        ops: vec![
                            OpIR {
                                out: Some("none_value".into()),
                                ..OpIR::new(OpKind::ConstNone)
                            },
                            OpIR {
                                args: Some(vec!["none_value".into()]),
                                ..OpIR::new(OpKind::Ret)
                            },
                        ],
                        ..FunctionIR::default()
                    },
                ],
                "callable_result_probe",
            );
            let function = &compiled.function;
            let symbol = if kind == OpKind::BuiltinFunc {
                "molt_func_new_builtin".into()
            } else {
                format!("molt_{kind}")
            };
            let calls = call_sites_for_import(function, compiled.import_ids[symbol.as_str()]);
            assert_eq!(calls.len(), 1, "{kind}: {}", function.display());
            let owner = function.dfg.first_result(calls[0].1);
            let releases = release_call_sites(function, &compiled.import_ids)
                .into_iter()
                .filter(|(_, inst)| {
                    let args = attached_arguments(function, *inst);
                    args.len() == 1 && value_originates_only_from(function, args[0], owner)
                })
                .count();
            assert_eq!(
                releases,
                usize::from(!bound),
                "{kind}, bound={bound}: {}",
                function.display()
            );
        }
    }
}

#[test]
fn closure_extraction_retains_only_bound_borrowed_results() {
    for bound in [false, true] {
        let compiled = compile_function_to_clif_with_imports(
            vec![FunctionIR {
                return_abi: molt_ir::FunctionReturnAbi::Value,
                name: "closure_result_ownership".into(),
                params: vec!["callee".into()],
                ops: vec![
                    OpIR {
                        args: Some(vec!["callee".into()]),
                        out: bound.then(|| "closure".into()),
                        ..OpIR::new(OpKind::FunctionClosureBits)
                    },
                    OpIR {
                        kind: if bound { OpKind::Ret } else { OpKind::RetVoid },
                        args: bound.then(|| vec!["closure".into()]),
                        ..OpIR::new(if bound { OpKind::Ret } else { OpKind::RetVoid })
                    },
                ],
                ..FunctionIR::default()
            }],
            "closure_result_ownership",
        );
        let function = &compiled.function;
        let extract = compiled.import_ids["molt_function_closure_bits"];
        let calls = call_sites_for_import(function, extract);
        assert_eq!(calls.len(), 1, "{}", function.display());
        let borrowed = function.dfg.first_result(calls[0].1);
        for (symbol, expected) in [
            ("molt_inc_ref_obj", usize::from(bound)),
            ("molt_dec_ref_obj", 0),
            ("molt_dec_ref", 0),
        ] {
            let matching = compiled.import_ids.get(symbol).map_or(0, |&import| {
                call_sites_for_import(function, import)
                    .into_iter()
                    .filter(|(_, inst)| {
                        let args = attached_arguments(function, *inst);
                        args.len() == 1 && value_originates_only_from(function, args[0], borrowed)
                    })
                    .count()
            });
            assert_eq!(
                matching,
                expected,
                "bound={bound}: {symbol} must respect the borrowed result: {}",
                function.display()
            );
        }
    }
}

/// A release is inline only where it pays: `FastPathBlocks` is the rule, and
/// each backend has a test that it reads the rule (HF-1480). The body releases
/// once, then in a loop if it has one, and in a handler outside the loop.
#[test]
fn a_release_is_one_call_in_run_once_code_and_on_an_exception_path() {
    let release = || OpIR {
        args: Some(vec!["owned".into()]),
        ..OpIR::new(OpKind::DecRef)
    };
    let return_none = || {
        [
            OpIR {
                out: Some("none".into()),
                ..OpIR::new(OpKind::ConstNone)
            },
            OpIR {
                args: Some(vec!["none".into()]),
                ..OpIR::new(OpKind::Ret)
            },
        ]
    };
    use molt_ir::ir::CodeTemperature::{Cold, Hot};
    for (code_temperature, repeats, inline) in [
        (Hot, false, 1),
        (Hot, true, 3),
        (Cold, false, 0),
        (Cold, true, 1),
    ] {
        let sites = 2 + usize::from(repeats);
        let mut ops = vec![
            OpIR::new(OpKind::DropInserted),
            OpIR {
                value: Some(7),
                ..OpIR::new(OpKind::CheckException)
            },
            release(),
        ];
        if repeats {
            ops.extend([
                OpIR {
                    value: Some(8),
                    ..OpIR::new(OpKind::Label)
                },
                release(),
                OpIR {
                    args: Some(vec!["again".into()]),
                    value: Some(8),
                    ..OpIR::new(OpKind::BrIf)
                },
            ]);
        }
        ops.extend(return_none());
        ops.push(OpIR {
            value: Some(7),
            ..OpIR::new(OpKind::Label)
        });
        ops.push(release());
        ops.extend(return_none());
        let compiled = compile_function_to_clif_with_imports(
            vec![FunctionIR {
                return_abi: molt_ir::FunctionReturnAbi::Value,
                name: "release_placement".into(),
                params: vec!["owned".into(), "again".into()],
                code_temperature,
                ops,
                ..FunctionIR::default()
            }],
            "release_placement",
        );
        // The inline form begins with one test of the pointer tag, whatever
        // storage this build uses. The call has none.
        let function = &compiled.function;
        let pointer_tag = molt_codegen_abi::QNAN | molt_codegen_abi::boxed_word::BoxTag::Ptr.bits();
        let tag_tests = function
            .layout
            .blocks()
            .flat_map(|block| function.layout.block_insts(block))
            .filter(|&inst| {
                matches!(function.dfg.insts[inst], InstructionData::UnaryImm { imm, .. }
                    if imm.bits() as u64 == pointer_tag)
            })
            .count();
        assert_eq!(
            tag_tests,
            inline,
            "{code_temperature:?}, repeats={repeats}: {}",
            function.display()
        );
        let entry = compiled.import_ids[RuntimeFn::DecRefObj.symbol()];
        assert!(
            call_sites_for_import(function, entry).len() >= sites - inline,
            "{code_temperature:?}, repeats={repeats}: {}",
            function.display()
        );
    }
}

#[test]
fn ordinary_task_initialization_is_guarded_before_payload_or_cancellation() {
    for (op_kind, task_kind) in [
        (OpKind::AllocTask, "generator"),
        (OpKind::AllocTask, "future"),
        (OpKind::AllocTask, "coroutine"),
        (OpKind::CallAsync, "future"),
    ] {
        let compiled = compile_function_to_clif_with_imports(
            vec![
                FunctionIR {
                    return_abi: molt_ir::FunctionReturnAbi::Value,
                    name: "task_allocation_probe".into(),
                    params: vec!["arg".into()],
                    ops: vec![
                        // The task's function word: None, no Python frame.
                        OpIR {
                            out: Some("task_function".into()),
                            ..OpIR::new(OpKind::ConstNone)
                        },
                        OpIR {
                            out: Some("task".into()), // alloc_task_operands: the function, then the payload.
                            args: Some(if op_kind == OpKind::AllocTask {
                                vec!["task_function".into(), "arg".into()]
                            } else {
                                vec!["arg".into()]
                            }),
                            value: Some(64),
                            s_value: Some("task_allocation_poll".into()),
                            ..OpIR::new(op_kind)
                        }
                        .with_cold(|cold| {
                            cold.task_kind =
                                (op_kind == OpKind::AllocTask).then(|| task_kind.into());
                        }),
                        OpIR {
                            args: Some(vec!["task".into()]),
                            ..OpIR::new(OpKind::Ret)
                        },
                    ],
                    ..FunctionIR::default()
                },
                FunctionIR {
                    return_abi: molt_ir::FunctionReturnAbi::Value,
                    name: "task_allocation_poll".into(),
                    params: vec!["task".into()],
                    ops: vec![OpIR {
                        args: Some(vec!["task".into()]),
                        ..OpIR::new(OpKind::Ret)
                    }],
                    ..FunctionIR::default()
                },
            ],
            "task_allocation_probe",
        );
        let function = &compiled.function;
        let (_, success, _) = assert_task_allocation_admission(&compiled);
        let admission = assert_refcount_word_access_is_admitted(&compiled);
        let cfg = ControlFlowGraph::with_function(function);
        let dominators =
            cranelift_codegen::dominator_tree::DominatorTree::with_function(function, &cfg);
        let allocator =
            call_sites_for_import(function, compiled.import_ids[RuntimeFn::TaskNew.symbol()])[0].1;
        // The allocation's own inputs (the frame size a compiled poll
        // publishes in its `stateful_frame_size` symbol) precede admission.
        let mut allocation_inputs = std::collections::BTreeSet::new();
        let mut pending: Vec<_> = function.dfg.inst_args(allocator).to_vec();
        while let Some(value) = pending.pop() {
            if let cranelift_codegen::ir::ValueDef::Result(inst, _) = function.dfg.value_def(value)
                && allocation_inputs.insert(inst)
            {
                pending.extend_from_slice(function.dfg.inst_args(inst));
            }
        }
        let mut stores = 0;
        for block in function.layout.blocks() {
            for inst in function.layout.block_insts(block) {
                let opcode = function.dfg.insts[inst].opcode();
                // Payload words remain I64; the shared inline transition
                // stores only its I32 header count.
                stores += usize::from(
                    opcode.can_store()
                        && function.dfg.inst_args(inst).first().is_some_and(|&v| {
                            function.dfg.value_type(v) == cranelift_codegen::ir::types::I64
                        }),
                );
                let is_invocation_admission = admission.iter().any(|(_, call)| *call == inst);
                if inst != allocator
                    && !allocation_inputs.contains(&inst)
                    && !is_invocation_admission
                    && (opcode.can_load() || opcode.can_store() || opcode.is_call())
                {
                    assert!(
                        dominators.dominates(success, inst, &function.layout),
                        "{op_kind}/{task_kind} payload, RC or cancellation bypasses allocation admission:\n{}",
                        function.display()
                    );
                }
            }
        }
        assert_eq!(stores, 1, "{}", function.display());
    }
}

#[test]
fn native_task_producers_emit_runtime_keys_and_compiled_code_addresses() {
    // These two stable ABI values are independent of the lowering helper.
    for (symbol, expected_key) in [
        (
            "molt_async_sleep_poll",
            Some(molt_codegen_abi::runtime_callable_key(
                "molt_async_sleep_poll",
            )),
        ),
        (
            "molt_promise_poll",
            Some(molt_codegen_abi::runtime_callable_key("molt_promise_poll")),
        ),
        ("ordinary_poll", None),
    ] {
        for kind in [OpKind::AllocTask, OpKind::CallAsync] {
            let mut functions = vec![FunctionIR {
                return_abi: molt_ir::FunctionReturnAbi::Value,
                name: "task_identity_probe".into(),
                ops: vec![
                    // The task's function word: None, a runtime-native poll.
                    OpIR {
                        out: Some("task_function".into()),
                        ..OpIR::new(OpKind::ConstNone)
                    },
                    OpIR {
                        out: Some("task".into()),
                        args: (kind == OpKind::AllocTask).then(|| vec!["task_function".into()]),
                        s_value: Some(symbol.into()),
                        value: Some(16),
                        ..OpIR::new(kind)
                    }
                    .with_cold(|cold| {
                        cold.task_kind = (kind == OpKind::AllocTask).then(|| "future".into());
                    }),
                    OpIR {
                        args: Some(vec!["task".into()]),
                        ..OpIR::new(OpKind::Ret)
                    },
                ],
                ..FunctionIR::default()
            }];
            if expected_key.is_none() {
                functions.push(FunctionIR {
                    return_abi: molt_ir::FunctionReturnAbi::Value,
                    name: symbol.into(),
                    params: vec!["task".into()],
                    ops: vec![OpIR {
                        args: Some(vec!["task".into()]),
                        ..OpIR::new(OpKind::Ret)
                    }],
                    ..FunctionIR::default()
                });
            }
            let compiled = compile_function_to_clif_with_imports(functions, "task_identity_probe");
            let function = &compiled.function;
            let calls =
                call_sites_for_import(function, compiled.import_ids[RuntimeFn::TaskNew.symbol()]);
            assert_eq!(calls.len(), 1);
            let poll = attached_arguments(function, calls[0].1)[0];
            assert_eq!(
                constant(function, poll).map(|key| key as u64),
                expected_key,
                "{kind}/{symbol}: {}",
                function.display()
            );
            if expected_key.is_none() {
                assert_eq!(
                    function.dfg.insts[definition(function, poll).unwrap()].opcode(),
                    Opcode::FuncAddr,
                    "{}",
                    function.display()
                );
            }
        }
    }
}

#[test]
fn task_guard_carries_non_entry_owned_cleanup_to_its_merge() {
    for guarded_kind in [OpKind::AllocTask, OpKind::CallAsync] {
        let guarded_is_alloc = guarded_kind == OpKind::AllocTask;
        let compiled = compile_terminal_fixture(
            vec![
                FunctionIR {
                    return_abi: molt_ir::FunctionReturnAbi::Value,
                    name: "task_guard_cleanup_probe".into(),
                    ops: vec![
                        OpIR {
                            value: Some(1),
                            ..OpIR::new(OpKind::Jump)
                        },
                        OpIR {
                            value: Some(1),
                            ..OpIR::new(OpKind::Label)
                        },
                        OpIR {
                            out: Some("task_function".into()),
                            ..OpIR::new(OpKind::ConstNone)
                        },
                        OpIR {
                            out: Some("prior_task".into()),
                            args: Some(vec!["task_function".into()]),
                            value: Some(i64::from(GENERATOR_CONTROL_BYTES)),
                            s_value: Some("task_guard_cleanup_poll".into()),
                            ..OpIR::new(OpKind::AllocTask)
                        }
                        .with_cold(|cold| {
                            cold.task_kind = Some("generator".into());
                        }),
                        OpIR {
                            out: Some("result_task".into()),
                            args: Some(if guarded_is_alloc {
                                vec!["task_function".into(), "prior_task".into()]
                            } else {
                                vec!["prior_task".into()]
                            }),
                            value: guarded_is_alloc
                                .then_some(i64::from(GENERATOR_CONTROL_BYTES) + 8),
                            s_value: Some("task_guard_cleanup_poll".into()),
                            ..OpIR::new(guarded_kind)
                        }
                        .with_cold(|cold| {
                            cold.task_kind = guarded_is_alloc.then(|| "generator".into());
                        }),
                        OpIR {
                            args: Some(vec!["result_task".into()]),
                            ..OpIR::new(OpKind::Ret)
                        },
                    ],
                    ..FunctionIR::default()
                },
                FunctionIR {
                    return_abi: molt_ir::FunctionReturnAbi::Value,
                    name: "task_guard_cleanup_poll".into(),
                    params: vec!["task".into()],
                    ops: vec![OpIR {
                        args: Some(vec!["task".into()]),
                        ..OpIR::new(OpKind::Ret)
                    }],
                    ..FunctionIR::default()
                },
            ],
            "task_guard_cleanup_probe",
        );
        let function = &compiled.function;
        let task_new = compiled.import_ids[RuntimeFn::TaskNew.symbol()];
        let task_calls = call_sites_for_import(function, task_new);
        assert_eq!(
            task_calls.len(),
            2,
            "{guarded_kind} probe must allocate the prior and result tasks:\n{}",
            function.display()
        );
        let prior_task = function.dfg.first_result(task_calls[0].1);
        let releases: Vec<_> = release_call_sites(function, &compiled.import_ids)
            .into_iter()
            .filter(|(_, inst)| {
                let args = attached_arguments(function, *inst);
                args.len() == 1 && value_originates_only_from(function, args[0], prior_task)
            })
            .collect();
        assert_eq!(
            releases.len(),
            1,
            "{guarded_kind} must release the exact prior-task owner once:\n{}",
            function.display()
        );
        let release_block = releases[0].0;
        let cfg = ControlFlowGraph::with_function(function);
        let (_, success, failure) = assert_task_allocation_admission_for(&compiled, task_calls[1]);
        assert!(
            cfg_reaches(&cfg, success, release_block) && cfg_reaches(&cfg, failure, release_block),
            "{guarded_kind} both allocation outcomes must reach the prior owner's checked release: {}",
            function.display()
        );
    }
}

#[test]
fn dynamic_br_if_releases_non_entry_owner_on_both_successors() {
    let compiled = compile_terminal_fixture(
        vec![
            FunctionIR {
                return_abi: molt_ir::FunctionReturnAbi::Void,
                name: "dynamic_br_if_cleanup_probe".into(),
                params: vec!["condition".into()],
                ops: vec![
                    OpIR {
                        value: Some(1),
                        ..OpIR::new(OpKind::Jump)
                    },
                    OpIR {
                        value: Some(1),
                        ..OpIR::new(OpKind::Label)
                    },
                    OpIR {
                        out: Some("task_function".into()),
                        ..OpIR::new(OpKind::ConstNone)
                    },
                    OpIR {
                        out: Some("owned_task".into()),
                        args: Some(vec!["task_function".into()]),
                        value: Some(i64::from(GENERATOR_CONTROL_BYTES)),
                        s_value: Some("dynamic_br_if_cleanup_poll".into()),
                        ..OpIR::new(OpKind::AllocTask)
                    }
                    .with_cold(|cold| {
                        cold.task_kind = Some("generator".into());
                    }),
                    OpIR {
                        args: Some(vec!["condition".into()]),
                        value: Some(2),
                        ..OpIR::new(OpKind::BrIf)
                    },
                    OpIR {
                        ..OpIR::new(OpKind::RetVoid)
                    },
                    OpIR {
                        value: Some(2),
                        ..OpIR::new(OpKind::Label)
                    },
                    // Give this successor an observable use. A dead identity
                    // comparison would let the optimizer retire the task before the branch.
                    OpIR {
                        args: Some(vec!["owned_task".into()]),
                        s_value: Some("molt_classmethod_new".into()),
                        ..OpIR::new(OpKind::Call)
                    },
                    OpIR {
                        ..OpIR::new(OpKind::RetVoid)
                    },
                ],
                param_types: Some(vec!["dyn".into()]),
                ..FunctionIR::default()
            },
            FunctionIR {
                return_abi: molt_ir::FunctionReturnAbi::Value,
                name: "dynamic_br_if_cleanup_poll".into(),
                params: vec!["task".into()],
                ops: vec![OpIR {
                    args: Some(vec!["task".into()]),
                    ..OpIR::new(OpKind::Ret)
                }],
                ..FunctionIR::default()
            },
        ],
        "dynamic_br_if_cleanup_probe",
    );
    let function = &compiled.function;
    let task_new = compiled.import_ids[RuntimeFn::TaskNew.symbol()];
    let task_calls = call_sites_for_import(function, task_new);
    assert_eq!(task_calls.len(), 1, "{}", function.display());
    let owned_task = function.dfg.first_result(task_calls[0].1);
    let release_blocks: BTreeSet<_> = release_call_sites(function, &compiled.import_ids)
        .into_iter()
        .filter(|(_, inst)| {
            let args = attached_arguments(function, *inst);
            args.len() == 1 && value_originates_only_from(function, args[0], owned_task)
        })
        .map(|(block, _)| block)
        .collect();
    let cfg = ControlFlowGraph::with_function(function);
    for &release in &release_blocks {
        for &other in &release_blocks {
            assert!(
                release == other || !cfg_reaches(&cfg, release, other),
                "a normal or exceptional path can release the same task twice: {}",
                function.display()
            );
        }
    }
    let branches_to_both_releases = function.layout.blocks().any(|block| {
        function.layout.block_insts(block).any(|inst| {
            let InstructionData::Brif { blocks, .. } = &function.dfg.insts[inst] else {
                return false;
            };
            let cfg = ControlFlowGraph::with_function(function);
            let successors = [
                blocks[0].block(&function.dfg.value_lists),
                blocks[1].block(&function.dfg.value_lists),
            ];
            let releases: Vec<_> = release_blocks.iter().copied().collect();
            // The semantic successors each own one checked release. Neither
            // successor may reach its sibling's cold transition.
            releases.iter().any(|&left| {
                releases.iter().any(|&right| {
                    left != right
                        && cfg_reaches(&cfg, successors[0], left)
                        && !cfg_reaches(&cfg, successors[0], right)
                        && cfg_reaches(&cfg, successors[1], right)
                        && !cfg_reaches(&cfg, successors[1], left)
                })
            })
        })
    });
    assert!(
        branches_to_both_releases,
        "the semantic DynBox br_if must route directly to both exact-release blocks:\n{}",
        function.display()
    );
}

#[test]
fn native_compiles_canonical_bare_get_attr() {
    let func = FunctionIR {
        module: None,
        return_abi: molt_ir::FunctionReturnAbi::Void,
        name: "bare_get_attr_repr".to_string(),
        params: vec!["self".to_string()],
        ops: vec![
            OpIR {
                args: Some(vec!["self".to_string()]),
                s_value: Some("optional".to_string()),
                out: Some("v0".to_string()),
                ..OpIR::new(OpKind::GetAttr)
            },
            OpIR {
                ..OpIR::new(OpKind::RetVoid)
            },
        ],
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
    };
    // Must not panic at the dispatch's no-codegen catch-all; the canonical
    // `get_attr` lowers to the generic-by-name runtime attribute fetch.
    let clif = compile_function_to_clif_text(vec![func], "bare_get_attr_repr");
    assert!(
        clif.contains("call"),
        "canonical bare `get_attr` must lower to a runtime attribute-get call; \
         got CLIF:\n{clif}",
    );
}

#[test]
fn leading_frame_exception_edge_precedes_heap_literal_materialization() {
    let marker_prefixes: [&[OpKind]; 4] = [
        &[],
        &[OpKind::DropInserted],
        &[OpKind::ExceptionRegionDropsInserted],
        &[OpKind::DropInserted, OpKind::ExceptionRegionDropsInserted],
    ];

    for (case, marker_prefix) in marker_prefixes.into_iter().enumerate() {
        let name = format!("leading_frame_literal_guard_{case}");
        let mut ops = marker_prefix
            .iter()
            .map(|kind| OpIR {
                kind: *kind,
                ..OpIR::new(*kind)
            })
            .collect::<Vec<_>>();
        ops.extend([
            OpIR {
                s_value: Some(name.clone()),
                ..OpIR::new(OpKind::TraceEnterSlot)
            },
            OpIR {
                value: Some(1),
                ..OpIR::new(OpKind::CheckException)
            },
            OpIR {
                out: Some("text".into()),
                s_value: Some("guarded text".into()),
                ..OpIR::new(OpKind::ConstStr)
            },
            OpIR {
                out: Some("bytes".into()),
                bytes: Some(vec![0, 255, 128]),
                ..OpIR::new(OpKind::ConstBytes)
            },
            OpIR {
                out: Some("bigint".into()),
                bytes: Some(molt_ir::literal_payload::integer_literal_bytes(i128::from(
                    i64::MAX,
                ))),
                ..OpIR::new(OpKind::ConstBigint)
            },
            OpIR {
                ..OpIR::new(OpKind::TraceExit)
            },
            OpIR {
                ..OpIR::new(OpKind::RetVoid)
            },
            OpIR {
                value: Some(1),
                ..OpIR::new(OpKind::Label)
            },
            OpIR {
                ..OpIR::new(OpKind::TraceExit)
            },
            OpIR {
                ..OpIR::new(OpKind::RetVoid)
            },
        ]);
        let compiled = compile_function_to_clif_with_imports(
            vec![FunctionIR {
                return_abi: molt_ir::FunctionReturnAbi::Value,
                name: name.clone(),
                ops,
                execution_context: crate::ir::ExecutionContextPolicy::Local,
                ..FunctionIR::default()
            }],
            &name,
        );
        let function = &compiled.function;
        let cfg = ControlFlowGraph::with_function(function);
        let dominators =
            cranelift_codegen::dominator_tree::DominatorTree::with_function(function, &cfg);

        let enter_calls =
            call_sites_for_import(function, compiled.import_ids["molt_frame_record_enter"]);
        assert_eq!(enter_calls.len(), 1, "{}", function.display());
        let (enter_block, _) = enter_calls[0];
        let (failure, success) = exception_guard_edges(function, enter_block);
        let fills = call_sites_for_import(function, compiled.import_ids["molt_literal_cell_fill"]);
        assert_eq!(fills.len(), 3, "{}", function.display());
        for (block, _) in fills {
            assert!(dominators.dominates(success, block, &function.layout));
            assert!(!cfg_reaches(&cfg, failure, block));
        }
        let exits = call_sites_for_import(function, compiled.import_ids["molt_frame_record_exit"]);
        for arm in [failure, success] {
            assert_eq!(
                exits
                    .iter()
                    .filter(|(block, _)| cfg_reaches(&cfg, arm, *block))
                    .count(),
                1,
                "each linked frame exits once on either edge: {}",
                function.display()
            );
        }
        assert!(
            compiled
                .import_ids
                .get(RuntimeFn::DecRefObj.symbol())
                .is_none_or(|&id| call_sites_for_import(function, id).is_empty()),
            "immortal literals carry no frame-local owner: {}",
            function.display()
        );
    }
}

#[test]
fn nonleading_module_frame_materializes_only_the_literal_used_on_each_edge() {
    let name = "nonleading_module_literal_guard";
    let compiled = compile_function_to_clif_with_imports(
        vec![FunctionIR {
            return_abi: molt_ir::FunctionReturnAbi::Void,
            name: name.into(),
            ops: vec![
                OpIR {
                    out: Some("setup".into()),
                    ..OpIR::new(OpKind::ConstNone)
                },
                OpIR {
                    s_value: Some(name.into()),
                    ..OpIR::new(OpKind::TraceEnterSlot)
                },
                OpIR {
                    value: Some(3),
                    ..OpIR::new(OpKind::CheckException)
                },
                OpIR {
                    out: Some("body_text".into()),
                    s_value: Some("body".into()),
                    ..OpIR::new(OpKind::ConstStr)
                },
                OpIR {
                    ..OpIR::new(OpKind::TraceExit)
                },
                OpIR {
                    ..OpIR::new(OpKind::RetVoid)
                },
                OpIR {
                    value: Some(3),
                    ..OpIR::new(OpKind::Label)
                },
                OpIR {
                    out: Some("module_name".into()),
                    s_value: Some("guarded_module".into()),
                    ..OpIR::new(OpKind::ConstStr)
                },
                OpIR {
                    args: Some(vec!["module_name".into()]),
                    ..OpIR::new(OpKind::ModuleCacheDel)
                },
                OpIR {
                    ..OpIR::new(OpKind::TraceExit)
                },
                OpIR {
                    ..OpIR::new(OpKind::RetVoid)
                },
            ],
            execution_context: crate::ir::ExecutionContextPolicy::Local,
            ..FunctionIR::default()
        }],
        name,
    );
    let function = &compiled.function;
    let cfg = ControlFlowGraph::with_function(function);
    let dominators =
        cranelift_codegen::dominator_tree::DominatorTree::with_function(function, &cfg);
    let enter_calls =
        call_sites_for_import(function, compiled.import_ids["molt_frame_record_enter"]);
    assert_eq!(enter_calls.len(), 1, "{}", function.display());
    let (enter_block, enter_call) = enter_calls[0];
    let (failure, success) = exception_guard_edges(function, enter_block);
    let fills = call_sites_for_import(function, compiled.import_ids["molt_literal_cell_fill"]);
    assert_eq!(fills.len(), 2);
    for arm in [failure, success] {
        assert_eq!(
            fills
                .iter()
                .filter(|(block, _)| cfg_reaches(&cfg, arm, *block))
                .count(),
            1
        );
    }
    for (_, fill) in fills {
        assert!(dominators.dominates(enter_call, fill, &function.layout));
    }
    let rollback = call_sites_for_import(function, compiled.import_ids["molt_module_cache_del"]);
    assert_eq!(rollback.len(), 1, "{}", function.display());
    assert!(
        cfg_reaches(&cfg, failure, rollback[0].0),
        "module entry failure must reach cache rollback:\n{}",
        function.display()
    );
    assert!(
        !cfg_reaches(&cfg, success, rollback[0].0),
        "module success must not enter cache rollback:\n{}",
        function.display()
    );
}

#[test]
fn native_backend_preserves_semantic_frames_without_optional_tracing() {
    let bytes = compile_trace_probe_object(crate::ir::ExecutionContextPolicy::Local);
    for symbol in [
        b"molt_frame_record_enter".as_slice(),
        b"molt_frame_record_exit".as_slice(),
    ] {
        assert!(bytes.windows(symbol.len()).any(|window| window == symbol));
    }
}

#[test]
fn static_calls_preserve_void_abi_and_callee_owned_frames() {
    let environment = super::full_runtime_fixture();
    let target = FunctionIR {
        return_abi: molt_ir::FunctionReturnAbi::Void,
        name: "void_target".into(),
        execution_context: crate::ir::ExecutionContextPolicy::Local,
        ops: vec![
            OpIR {
                s_value: Some("void_target".into()),
                ..OpIR::new(OpKind::TraceEnterSlot)
            },
            OpIR {
                value: Some(1),
                ..OpIR::new(OpKind::CheckException)
            },
            OpIR {
                s_value: Some("molt_print_newline".into()),
                ..OpIR::new(OpKind::Call)
            },
            OpIR {
                ..OpIR::new(OpKind::TraceExit)
            },
            OpIR {
                ..OpIR::new(OpKind::RetVoid)
            },
            OpIR {
                value: Some(1),
                ..OpIR::new(OpKind::Label)
            },
            OpIR {
                ..OpIR::new(OpKind::TraceExit)
            },
            OpIR {
                ..OpIR::new(OpKind::RetVoid)
            },
        ],
        ..FunctionIR::default()
    };
    let caller = FunctionIR {
        return_abi: molt_ir::FunctionReturnAbi::Void,
        name: "molt_main".into(),
        ops: vec![
            OpIR {
                s_value: Some(target.name.clone()),
                ..OpIR::new(OpKind::Call)
            },
            OpIR {
                ..OpIR::new(OpKind::RetVoid)
            },
        ],
        ..FunctionIR::default()
    };
    let bytes = SimpleBackend::with_compiler_resources(
        None,
        std::sync::Arc::clone(&environment),
        Default::default(),
        Default::default(),
    )
    .compile(SimpleIR {
        functions: vec![caller, target],
        profile: None,
    })
    .bytes;
    for symbol in [
        "molt_print_newline",
        "molt_frame_record_enter",
        "molt_frame_record_exit",
    ] {
        assert!(
            bytes
                .windows(symbol.len())
                .any(|window| window == symbol.as_bytes()),
            "missing {symbol}"
        );
    }
    let erased_dispatch = b"molt_guarded_call";
    assert!(
        !bytes
            .windows(erased_dispatch.len())
            .any(|window| window == erased_dispatch)
    );
}

#[test]
fn static_calls_reject_argument_abi_mismatch_before_dispatch() {
    for kind in [OpKind::Call, OpKind::CallInternal] {
        let failure = std::panic::catch_unwind(|| {
            compile_function_to_clif(
                vec![
                    FunctionIR {
                        return_abi: molt_ir::FunctionReturnAbi::Void,
                        name: "caller".into(),
                        ops: vec![
                            OpIR {
                                s_value: Some("callee".into()),
                                ..OpIR::new(kind)
                            },
                            OpIR {
                                ..OpIR::new(OpKind::RetVoid)
                            },
                        ],
                        ..FunctionIR::default()
                    },
                    FunctionIR {
                        return_abi: molt_ir::FunctionReturnAbi::Void,
                        name: "callee".into(),
                        params: vec!["argument".into()],
                        ops: vec![OpIR {
                            ..OpIR::new(OpKind::RetVoid)
                        }],
                        ..FunctionIR::default()
                    },
                ],
                "caller",
            )
        })
        .expect_err("static call must reject incompatible argument count");
        let message = failure
            .downcast_ref::<String>()
            .map(String::as_str)
            .or_else(|| failure.downcast_ref::<&str>().copied())
            .unwrap_or("");
        assert!(
            message.contains("static call argument ABI mismatch for function #1 in caller"),
            "{message}"
        );
    }
}

#[test]
fn static_calls_transport_closure_arguments_with_the_declared_abi() {
    for kind in [OpKind::Call, OpKind::CallInternal] {
        for returns_value in [false, true] {
            let compiled = compile_function_to_clif_with_imports(
                vec![
                    FunctionIR {
                        return_abi: molt_ir::FunctionReturnAbi::Value,
                        name: "closure_caller".into(),
                        params: vec!["capture".into(), "argument".into()],
                        ops: vec![
                            OpIR {
                                s_value: Some("closure_target".into()),
                                args: Some(vec!["capture".into()]),
                                out: Some("callable".into()),
                                value: Some(1),
                                ..OpIR::new(OpKind::FuncNewClosure)
                            },
                            OpIR {
                                s_value: Some("closure_target".into()),
                                args: Some(vec!["argument".into()]),
                                ..OpIR::new(kind)
                            },
                            OpIR {
                                args: Some(vec!["callable".into()]),
                                ..OpIR::new(OpKind::Ret)
                            },
                        ],
                        ..FunctionIR::default()
                    },
                    FunctionIR {
                        return_abi: if returns_value {
                            molt_ir::FunctionReturnAbi::Value
                        } else {
                            molt_ir::FunctionReturnAbi::Void
                        },
                        name: "closure_target".into(),
                        params: vec![molt_ir::MOLT_CLOSURE_PARAM_NAME.into(), "value".into()],
                        ops: vec![OpIR {
                            kind: if returns_value {
                                OpKind::Ret
                            } else {
                                OpKind::RetVoid
                            },
                            args: returns_value.then(|| vec!["value".into()]),
                            ..OpIR::new(if returns_value {
                                OpKind::Ret
                            } else {
                                OpKind::RetVoid
                            })
                        }],
                        ..FunctionIR::default()
                    },
                ],
                "closure_caller",
            );
            assert!(!compiled.import_ids.contains_key("molt_guarded_call"));
            let function = &compiled.function;
            let entry = function.layout.entry_block().unwrap();
            let capture = function.dfg.block_params(entry)[1];
            let argument = function.dfg.block_params(entry)[2];
            let calls: Vec<_> = function
                .layout
                .blocks()
                .flat_map(|block| function.layout.block_insts(block))
                .filter(|&inst| {
                    matches!(function.dfg.insts[inst], InstructionData::Call { .. })
                        && matches!(attached_arguments(function, inst), [env, value]
                            if value_originates_only_from(function, *env, capture)
                                && value_originates_only_from(function, *value, argument))
                })
                .collect();
            assert_eq!(calls.len(), 1, "{}", compiled.function.display());
            assert_eq!(attached_arguments(&compiled.function, calls[0]).len(), 2);
            assert_eq!(
                compiled.function.dfg.inst_results(calls[0]).len(),
                usize::from(returns_value)
            );
        }
    }
}

#[test]
fn native_backend_does_not_mint_frames_for_frameless_or_inherited_bodies() {
    for policy in [
        crate::ir::ExecutionContextPolicy::None,
        crate::ir::ExecutionContextPolicy::Inherited,
    ] {
        let bytes = compile_trace_probe_object(policy);
        for symbol in [
            b"molt_frame_record_enter".as_slice(),
            b"molt_frame_record_exit".as_slice(),
        ] {
            assert!(!bytes.windows(symbol.len()).any(|window| window == symbol));
        }
    }
}

#[test]
fn native_backend_reuses_each_runtime_entry_declaration() {
    let mut backend = SimpleBackend::new(None, Default::default());

    let first = backend
        .import_ids
        .func_id(&mut backend.module, RuntimeFn::DecRefObj);
    let second = backend
        .import_ids
        .func_id(&mut backend.module, RuntimeFn::DecRefObj);

    assert_eq!(first, second);
    assert_eq!(backend.import_ids.declared().count(), 1);
}

#[test]
fn marked_finally_observer_imports_both_edges_of_the_inline_work_gate() {
    let ir = SimpleIR {
        functions: vec![FunctionIR {
            return_abi: molt_ir::FunctionReturnAbi::Value,
            name: "marked_finally_observer".to_string(),
            params: vec![],
            ops: vec![
                OpIR {
                    out: Some("pending".to_string()),
                    async_work_poll: true,
                    ..OpIR::new(OpKind::ExceptionFinallyPendingObserver)
                },
                OpIR {
                    args: Some(vec!["pending".to_string()]),
                    ..OpIR::new(OpKind::Ret)
                },
            ],
            ..FunctionIR::default()
        }],
        profile: None,
    };

    let output = SimpleBackend::new(None, Default::default()).compile(ir);
    let undefined = crate::test_support::native_object_symbols(&output.bytes).undefined;

    assert!(
        undefined.contains(
            molt_ir::runtime_callable_abi_generated::runtime_execution_abi(
                "molt_async_work_poll_and_exception_last_pending"
            )
            .unwrap()
            .physical_symbol
        ),
        "marked observer must import the fused pending-call/exception primitive: {undefined:?}"
    );
    assert!(
        undefined.contains(
            molt_ir::runtime_callable_abi_generated::runtime_execution_abi(
                "molt_exception_last_pending"
            )
            .unwrap()
            .physical_symbol
        ),
        "empty work must use the passive exception-only import: {undefined:?}"
    );
}

#[test]
fn native_runtime_helper_import_descriptors_are_unique() {
    let names: BTreeSet<&str> = NATIVE_RUNTIME_HELPER_IMPORTS
        .iter()
        .map(|function| function.symbol())
        .collect();

    assert_eq!(names.len(), NATIVE_RUNTIME_HELPER_IMPORTS.len());
    assert!(names.contains("molt_inc_ref_obj"));
    assert!(names.contains("molt_dec_ref_obj"));
    assert!(names.contains("molt_task_new"));
    assert!(names.contains("molt_cancel_token_get_current"));
    assert!(names.contains("molt_task_register_execution"));
    assert!(names.contains("molt_asyncgen_new"));
}

#[test]
fn native_backend_skips_profile_store_imports_when_function_has_no_store_ops() {
    let ir = SimpleIR {
        functions: vec![FunctionIR {
            module: None,
            return_abi: molt_ir::FunctionReturnAbi::Value,
            name: "molt_main".to_string(),
            params: vec![],
            ops: vec![OpIR {
                ..OpIR::new(OpKind::Ret)
            }],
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
        }],
        profile: None,
    };

    let output = SimpleBackend::new(None, Default::default()).compile(ir);

    assert!(
        !output
            .bytes
            .windows(b"molt_profile_struct_field_store".len())
            .any(|window| window == b"molt_profile_struct_field_store")
    );
    assert!(
        !output
            .bytes
            .windows(b"molt_profile_enabled".len())
            .any(|window| window == b"molt_profile_enabled")
    );
}

fn compile_check_exception_target_shape(name: &str, target: Option<i64>) {
    compile_function_to_clif_text(
        vec![FunctionIR {
            module: None,
            return_abi: molt_ir::FunctionReturnAbi::Void,
            name: name.to_string(),
            params: Vec::new(),
            ops: vec![
                OpIR {
                    out: Some("sentinel".to_string()),
                    ..OpIR::new(OpKind::ConstNone)
                },
                OpIR {
                    value: target,
                    ..OpIR::new(OpKind::CheckException)
                },
                OpIR {
                    ..OpIR::new(OpKind::RetVoid)
                },
            ],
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
        }],
        name,
    );
}

#[test]
#[should_panic(
    expected = "native_check_exception_missing_target: check_exception requires an explicit exceptional successor label"
)]
fn check_exception_missing_target_fails_closed_at_codegen() {
    compile_check_exception_target_shape("native_check_exception_missing_target", None);
}

#[test]
#[should_panic(
    expected = "native_check_exception_orphan_target: check_exception target label 7 has no unique block in the label map"
)]
fn check_exception_orphan_target_fails_closed_at_codegen() {
    compile_check_exception_target_shape("native_check_exception_orphan_target", Some(7));
}

#[test]
fn native_backend_compiles_exception_label_guard_if_without_else() {
    let environment = super::full_runtime_fixture();
    let ir = SimpleIR {
        functions: vec![FunctionIR {
            module: None,
            return_abi: molt_ir::FunctionReturnAbi::Value,
            name: "hello_regress____molt_globals_builtin__".to_string(),
            params: vec![],
            ops: vec![
                OpIR {
                    out: Some("v74".to_string()),
                    ..OpIR::new(OpKind::ExceptionStackEnter)
                },
                OpIR {
                    out: Some("v75".to_string()),
                    ..OpIR::new(OpKind::ExceptionStackDepth)
                },
                OpIR {
                    out: Some("v76".to_string()),
                    s_value: Some("hello_regress".to_string()),
                    ..OpIR::new(OpKind::ConstStr)
                },
                OpIR {
                    value: Some(2),
                    ..OpIR::new(OpKind::CheckException)
                },
                OpIR {
                    out: Some("v77".to_string()),
                    args: Some(vec!["v76".to_string()]),
                    ..OpIR::new(OpKind::ModuleCacheGet)
                },
                OpIR {
                    value: Some(2),
                    ..OpIR::new(OpKind::CheckException)
                },
                OpIR {
                    out: Some("v78".to_string()),
                    s_value: Some("__dict__".to_string()),
                    ..OpIR::new(OpKind::ConstStr)
                },
                OpIR {
                    value: Some(2),
                    ..OpIR::new(OpKind::CheckException)
                },
                OpIR {
                    out: Some("v79".to_string()),
                    args: Some(vec!["v77".to_string(), "v78".to_string()]),
                    ..OpIR::new(OpKind::ModuleGetAttr)
                },
                OpIR {
                    value: Some(2),
                    ..OpIR::new(OpKind::CheckException)
                },
                OpIR {
                    args: Some(vec!["v79".to_string()]),
                    ..OpIR::new(OpKind::Ret)
                },
                OpIR {
                    value: Some(2),
                    ..OpIR::new(OpKind::Label)
                },
                OpIR {
                    args: Some(vec!["v75".to_string()]),
                    ..OpIR::new(OpKind::ExceptionStackSetDepth)
                },
                OpIR {
                    args: Some(vec!["v74".to_string()]),
                    ..OpIR::new(OpKind::ExceptionStackExit)
                },
                OpIR {
                    out: Some("v80".to_string()),
                    ..OpIR::new(OpKind::ExceptionLast)
                },
                OpIR {
                    out: Some("v81".to_string()),
                    ..OpIR::new(OpKind::ConstNone)
                },
                OpIR {
                    out: Some("v82".to_string()),
                    args: Some(vec!["v80".to_string(), "v81".to_string()]),
                    ..OpIR::new(OpKind::Is)
                },
                OpIR {
                    out: Some("v83".to_string()),
                    args: Some(vec!["v82".to_string()]),
                    ..OpIR::new(OpKind::Not)
                },
                OpIR {
                    args: Some(vec!["v83".to_string()]),
                    ..OpIR::new(OpKind::If)
                },
                OpIR {
                    args: Some(vec!["v80".to_string()]),
                    ..OpIR::new(OpKind::Raise)
                },
                OpIR {
                    out: Some("v84".to_string()),
                    ..OpIR::new(OpKind::ConstNone)
                },
                OpIR {
                    args: Some(vec!["v84".to_string()]),
                    ..OpIR::new(OpKind::Ret)
                },
                OpIR {
                    ..OpIR::new(OpKind::EndIf)
                },
                OpIR {
                    ..OpIR::new(OpKind::RetVoid)
                },
            ],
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
        }],
        profile: None,
    };

    let output = SimpleBackend::with_compiler_resources(
        None,
        std::sync::Arc::clone(&environment),
        Default::default(),
        Default::default(),
    )
    .compile(ir);

    assert!(!output.bytes.is_empty());
}

#[test]
fn native_backend_compiles_tir_roundtripped_exception_label_guard_if_without_else() {
    let func = FunctionIR {
        module: None,
        return_abi: molt_ir::FunctionReturnAbi::Value,
        name: "hello_regress____molt_globals_builtin__".to_string(),
        params: vec![],
        ops: vec![
            OpIR {
                out: Some("v74".to_string()),
                ..OpIR::new(OpKind::ExceptionStackEnter)
            },
            OpIR {
                out: Some("v75".to_string()),
                ..OpIR::new(OpKind::ExceptionStackDepth)
            },
            OpIR {
                out: Some("v76".to_string()),
                s_value: Some("hello_regress".to_string()),
                ..OpIR::new(OpKind::ConstStr)
            },
            OpIR {
                value: Some(2),
                ..OpIR::new(OpKind::CheckException)
            },
            OpIR {
                out: Some("v77".to_string()),
                args: Some(vec!["v76".to_string()]),
                ..OpIR::new(OpKind::ModuleCacheGet)
            },
            OpIR {
                value: Some(2),
                ..OpIR::new(OpKind::CheckException)
            },
            OpIR {
                out: Some("v78".to_string()),
                s_value: Some("__dict__".to_string()),
                ..OpIR::new(OpKind::ConstStr)
            },
            OpIR {
                value: Some(2),
                ..OpIR::new(OpKind::CheckException)
            },
            OpIR {
                out: Some("v79".to_string()),
                args: Some(vec!["v77".to_string(), "v78".to_string()]),
                ..OpIR::new(OpKind::ModuleGetAttr)
            },
            OpIR {
                value: Some(2),
                ..OpIR::new(OpKind::CheckException)
            },
            OpIR {
                args: Some(vec!["v79".to_string()]),
                ..OpIR::new(OpKind::Ret)
            },
            OpIR {
                value: Some(2),
                ..OpIR::new(OpKind::Label)
            },
            OpIR {
                args: Some(vec!["v75".to_string()]),
                ..OpIR::new(OpKind::ExceptionStackSetDepth)
            },
            OpIR {
                args: Some(vec!["v74".to_string()]),
                ..OpIR::new(OpKind::ExceptionStackExit)
            },
            OpIR {
                out: Some("v80".to_string()),
                ..OpIR::new(OpKind::ExceptionLast)
            },
            OpIR {
                out: Some("v81".to_string()),
                ..OpIR::new(OpKind::ConstNone)
            },
            OpIR {
                out: Some("v82".to_string()),
                args: Some(vec!["v80".to_string(), "v81".to_string()]),
                ..OpIR::new(OpKind::Is)
            },
            OpIR {
                out: Some("v83".to_string()),
                args: Some(vec!["v82".to_string()]),
                ..OpIR::new(OpKind::Not)
            },
            OpIR {
                args: Some(vec!["v83".to_string()]),
                ..OpIR::new(OpKind::If)
            },
            OpIR {
                args: Some(vec!["v80".to_string()]),
                ..OpIR::new(OpKind::Raise)
            },
            OpIR {
                out: Some("v84".to_string()),
                ..OpIR::new(OpKind::ConstNone)
            },
            OpIR {
                args: Some(vec!["v84".to_string()]),
                ..OpIR::new(OpKind::Ret)
            },
            OpIR {
                ..OpIR::new(OpKind::EndIf)
            },
            OpIR {
                ..OpIR::new(OpKind::RetVoid)
            },
        ],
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
    };

    let clif = compile_final_to_clif_text(&func);

    assert!(
        clif.contains("return"),
        "TIR-roundtripped exception function must compile to CLIF:\n{clif}"
    );
}

#[cfg(feature = "llvm")]
#[test]
fn native_backend_compiles_tir_roundtripped_nested_loops() {
    let func = FunctionIR {
        module: None,
        return_abi: molt_ir::FunctionReturnAbi::Value,
        name: "nested_loops".to_string(),
        params: vec![],
        ops: vec![
            OpIR {
                value: Some(0),
                out: Some("total".into()),
                ..OpIR::new(OpKind::Const)
            },
            OpIR {
                value: Some(0),
                out: Some("i".into()),
                ..OpIR::new(OpKind::Const)
            },
            OpIR {
                value: Some(2),
                out: Some("outer_limit".into()),
                ..OpIR::new(OpKind::Const)
            },
            OpIR {
                value: Some(2),
                out: Some("inner_limit".into()),
                ..OpIR::new(OpKind::Const)
            },
            OpIR {
                value: Some(1),
                out: Some("one".into()),
                ..OpIR::new(OpKind::Const)
            },
            OpIR {
                ..OpIR::new(OpKind::LoopStart)
            },
            OpIR {
                args: Some(vec!["i".into(), "outer_limit".into()]),
                out: Some("outer_cond".into()),
                ..OpIR::new(OpKind::Lt)
            },
            OpIR {
                args: Some(vec!["outer_cond".into()]),
                ..OpIR::new(OpKind::LoopBreakIfFalse)
            },
            OpIR {
                value: Some(0),
                out: Some("j".into()),
                ..OpIR::new(OpKind::Const)
            },
            OpIR {
                ..OpIR::new(OpKind::LoopStart)
            },
            OpIR {
                args: Some(vec!["j".into(), "inner_limit".into()]),
                out: Some("inner_cond".into()),
                ..OpIR::new(OpKind::Lt)
            },
            OpIR {
                args: Some(vec!["inner_cond".into()]),
                ..OpIR::new(OpKind::LoopBreakIfFalse)
            },
            OpIR {
                args: Some(vec!["total".into(), "j".into()]),
                out: Some("total".into()),
                ..OpIR::new(OpKind::Add)
            },
            OpIR {
                args: Some(vec!["j".into(), "one".into()]),
                out: Some("j".into()),
                ..OpIR::new(OpKind::Add)
            },
            OpIR {
                ..OpIR::new(OpKind::LoopContinue)
            },
            OpIR {
                ..OpIR::new(OpKind::LoopEnd)
            },
            OpIR {
                args: Some(vec!["i".into(), "one".into()]),
                out: Some("i".into()),
                ..OpIR::new(OpKind::Add)
            },
            OpIR {
                ..OpIR::new(OpKind::LoopContinue)
            },
            OpIR {
                ..OpIR::new(OpKind::LoopEnd)
            },
            OpIR {
                args: Some(vec!["total".into()]),
                ..OpIR::new(OpKind::Ret)
            },
        ],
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
    };

    let clif = compile_final_to_clif_text(&func);

    assert!(
        clif.contains("return"),
        "TIR-roundtripped nested-loop function must compile to CLIF:\n{clif}"
    );
}

#[test]
fn runtime_builtin_callable_admits_exact_manifest_contracts() {
    for (symbol, arity, admitted) in [
        ("molt_importlib_import_transaction", 5, true),
        ("molt_abs_builtin", 1, true),
        ("molt_sys_version", 0, true),
        ("molt_socket_drop", 1, true),
        ("molt_cpython_abi_cext_call_trampoline_admitted", 3, true),
        ("molt_cpython_abi_cext_call_trampoline", 3, false),
        ("molt_importlib_import_transaction", 4, false),
        ("molt_abs_builtin", -1, false),
        ("molt_int_from_i64", 1, false),
        ("molt_dict_getitem_borrowed", 2, false),
        ("molt_unregistered_callable", 1, false),
    ] {
        let outcome = std::panic::catch_unwind(|| {
            compile_function_to_clif_with_imports(
                vec![FunctionIR {
                    name: "builtin_callable_probe".into(),
                    return_abi: molt_ir::FunctionReturnAbi::Value,
                    ops: vec![
                        OpIR {
                            s_value: Some(symbol.into()),
                            value: Some(arity),
                            out: Some("callable".into()),
                            ..OpIR::new(OpKind::BuiltinFunc)
                        },
                        OpIR {
                            args: Some(vec!["callable".into()]),
                            ..OpIR::new(OpKind::Ret)
                        },
                    ],
                    ..FunctionIR::default()
                }],
                "builtin_callable_probe",
            )
        });
        assert_eq!(outcome.is_ok(), admitted, "{symbol}, arity={arity}");
        if let Ok(compiled) = outcome {
            let constructor = compiled.import_ids["molt_func_new_builtin"];
            let calls = call_sites_for_import(&compiled.function, constructor);
            assert_eq!(calls.len(), 1);
            if symbol == "molt_cpython_abi_cext_call_trampoline_admitted" {
                let function = &compiled.function;
                let args = attached_arguments(function, calls[0].1);
                let expected = compiled.import_ids[symbol];
                // A call-frame entry consumes (closure, argv, argc) directly.
                // The constructor must receive its address for both call routes.
                for &argument in &args[1..=2] {
                    let inst = definition(function, argument).expect("relocated entry address");
                    let InstructionData::FuncAddr { func_ref, .. } = function.dfg.insts[inst]
                    else {
                        panic!(
                            "expected the call-frame entry address: {}",
                            function.display()
                        );
                    };
                    let ExternalName::User(name) = function.dfg.ext_funcs[func_ref].name else {
                        panic!("expected the declared runtime entry");
                    };
                    let name = &function.params.user_named_funcs()[name];
                    assert_eq!((name.namespace, name.index), (0, expected.as_u32()));
                }
            }
        }
    }
}

/// HF-220: a class stamp and every layout guard name their class statement
/// through the program's code-slot bindings. A complete program rejects an
/// unbound statement; a reusable object imports the statement's stable binding
/// symbol and passes the runtime a slot, never a class object.
#[test]
fn class_statement_identity_imports_its_stable_slot_binding() {
    use molt_ir::code_slots::{CodeSlotBindings, ProgramSlotKind, program_slot_symbol};
    use molt_ir::ir_schema::OpShapeViolation;
    use object::{BinaryFormat, Object, ObjectSection, ObjectSymbol, RelocationTarget};

    let compile = |backend: SimpleBackend, ir: SimpleIR, kind: NativeCodegenBackend| {
        match kind {
            NativeCodegenBackend::Cranelift => backend.compile_checked(ir),
            #[cfg(feature = "llvm")]
            NativeCodegenBackend::Llvm => backend.compile_llvm_checked(ir),
        }
        .map_err(admission_refusal)
    };
    const STATEMENT: &str = "class:m:P";
    let layout_ops = || {
        let named = |kind: OpKind, args: &[&str], out: &str| {
            OpIR {
                args: Some(args.iter().map(|arg| (*arg).into()).collect()),
                out: Some(out.into()),
                ..OpIR::new(kind)
            }
            .with_cold(|cold| {
                cold.class_definition = Some(STATEMENT.into());
            })
        };
        let field = |mut op: OpIR| {
            op.s_value = Some("x".into());
            op.value = Some(0);
            op
        };
        vec![
            named(OpKind::ClassSetDefinition, &["class"], "none"),
            named(OpKind::GuardLayout, &["object", "version"], "guard"),
            field(named(
                OpKind::GuardedFieldGet,
                &["object", "version"],
                "read",
            )),
            field(named(
                OpKind::GuardedFieldSet,
                &["object", "version", "value"],
                "none",
            )),
            OpIR {
                args: Some(vec!["read".into()]),
                ..OpIR::new(OpKind::Ret)
            },
        ]
    };
    let program = || {
        let mut ir = trace_probe_ir(crate::ir::ExecutionContextPolicy::None);
        ir.functions[0].params = ["class", "object", "version", "value"]
            .into_iter()
            .map(String::from)
            .collect();
        ir.functions[0].ops = layout_ops();
        ir
    };
    let symbol = program_slot_symbol(ProgramSlotKind::Code, STATEMENT);
    for kind in [
        NativeCodegenBackend::Cranelift,
        #[cfg(feature = "llvm")]
        NativeCodegenBackend::Llvm,
    ] {
        let mut application = SimpleBackend::new(None, Default::default());
        application.code_slots = Some(CodeSlotBindings::default());
        let Err(error) = compile(application, program(), kind) else {
            panic!("{kind:?}: an unbound class statement emitted an object");
        };
        assert_eq!(error.op_index, 0);
        assert_eq!(error.shape.kind, OpKind::ClassSetDefinition.as_str());
        assert_eq!(
            error.shape.violation,
            OpShapeViolation::UnboundClassDefinition
        );

        let mut common_backend = SimpleBackend::new(None, Default::default());
        common_backend.emit_app_callable_resolver = false;
        let bytes = compile(common_backend, program(), kind)
            .expect("reusable objects import class statement bindings")
            .bytes;
        let common = object::File::parse(bytes.as_slice()).unwrap();
        let linker_name = |name: &str| {
            if common.format() == BinaryFormat::MachO {
                format!("_{name}")
            } else {
                name.to_string()
            }
        };
        let imported = common
            .symbols()
            .find(|entry| entry.name().ok() == Some(linker_name(&symbol).as_str()))
            .expect("layout ops import the statement's stable binding symbol");
        assert!(imported.is_undefined() && !imported.is_weak());
        assert!(common.sections().any(|section| {
            section.relocations().any(|(_, relocation)| {
                matches!(relocation.target(), RelocationTarget::Symbol(index) if index == imported.index())
            })
        }));
        for runtime in [
            "molt_class_set_definition",
            "molt_guard_layout",
            "molt_guarded_field_get",
            "molt_guarded_field_set",
        ] {
            assert!(
                common.symbols().any(|entry| entry.is_undefined()
                    && entry.name().ok()
                        == Some(
                            linker_name(runtime_execution_abi(runtime).unwrap().physical_symbol)
                                .as_str()
                        )),
                "{kind:?}: {runtime} must be called"
            );
        }
    }
}

#[test]
fn program_slot_objects_import_stable_symbols_and_bind_program_owned_dense_values() {
    use molt_ir::code_slots::{CodeSlotBindings, ProgramSlotKind, program_slot_symbol};
    use molt_ir::ir_schema::OpShapeViolation;
    use object::{BinaryFormat, Object, ObjectSection, ObjectSymbol, RelocationTarget};

    let compile = |backend: SimpleBackend, ir: SimpleIR, kind: NativeCodegenBackend| {
        match kind {
            NativeCodegenBackend::Cranelift => backend.compile_checked(ir),
            #[cfg(feature = "llvm")]
            NativeCodegenBackend::Llvm => backend.compile_llvm_checked(ir),
        }
        .map_err(admission_refusal)
    };
    let symbol = program_slot_symbol(ProgramSlotKind::Code, "molt_main");
    let module_symbol = program_slot_symbol(ProgramSlotKind::Module, "molt_main");
    for kind in [
        NativeCodegenBackend::Cranelift,
        #[cfg(feature = "llvm")]
        NativeCodegenBackend::Llvm,
    ] {
        let mut registration = trace_probe_ir(crate::ir::ExecutionContextPolicy::None);
        registration.functions[0].params = vec!["code".into(), "globals".into()];
        registration.functions[0].ops.insert(
            0,
            OpIR {
                s_value: Some("molt_main".into()),
                args: Some(vec!["code".into(), "globals".into()]),
                ..OpIR::new(OpKind::CodeSlotSet)
            },
        );
        let mut initialization = trace_probe_ir(crate::ir::ExecutionContextPolicy::None);
        initialization.functions[0].ops.insert(
            0,
            OpIR {
                value: Some(1),
                ..OpIR::new(OpKind::CodeSlotsInit)
            },
        );
        // Some(empty) is a complete program with no bindings. It must reject
        // either reference and a nonzero count through the direct public API.
        for (ir, op_kind, violation) in [
            (
                trace_probe_ir(crate::ir::ExecutionContextPolicy::Local),
                OpKind::TraceEnterSlot,
                OpShapeViolation::UnboundCodeSlot,
            ),
            (
                registration,
                OpKind::CodeSlotSet,
                OpShapeViolation::UnboundCodeSlot,
            ),
            (
                initialization,
                OpKind::CodeSlotsInit,
                OpShapeViolation::CodeSlotCount {
                    expected: 0,
                    actual: Some(1),
                },
            ),
        ] {
            let mut application = super::trace_probe_backend();
            application.code_slots = Some(CodeSlotBindings::default());
            let Err(error) = compile(application, ir, kind) else {
                panic!("{kind:?}: invalid {op_kind} bindings emitted an object");
            };
            assert_eq!(error.function, "molt_main");
            assert_eq!(error.op_index, 0);
            assert_eq!(error.shape.kind, op_kind.as_str());
            assert_eq!(error.shape.violation, violation);
        }

        let mut module_ir = trace_probe_ir(crate::ir::ExecutionContextPolicy::None);
        module_ir.functions[0].return_abi = molt_ir::FunctionReturnAbi::Value;
        module_ir.functions[0].ops = vec![
            OpIR {
                s_value: Some("molt_main".into()),
                out: Some("slot".into()),
                ..OpIR::new(OpKind::ModuleSlot)
            },
            OpIR {
                args: Some(vec!["slot".into()]),
                out: Some("boxed".into()),
                ..OpIR::new(OpKind::Box)
            },
            OpIR {
                args: Some(vec!["boxed".into()]),
                ..OpIR::new(OpKind::Ret)
            },
        ];
        // An ordinary direct application API never treats missing registry
        // metadata as permission to leave a module binding unresolved.
        let Err(error) = compile(super::trace_probe_backend(), module_ir.clone(), kind) else {
            panic!("a final application requires module bindings");
        };
        assert_eq!(error.shape.violation, OpShapeViolation::UnboundModuleSlot);

        // This reusable object has no final program binding values.
        let mut common_backend = super::trace_probe_backend();
        common_backend.emit_app_callable_resolver = false;
        assert!(common_backend.code_slots.is_none());
        let mut common_ir = trace_probe_ir(crate::ir::ExecutionContextPolicy::Local);
        common_ir.functions[0].return_abi = molt_ir::FunctionReturnAbi::Value;
        // The frame entry, then on the normal path a guarded field read and
        // the module slot read, then the frame exit and the return of the
        // boxed slot; the exception exit pops the frame. The field read may
        // raise AttributeError, whose traceback reads the frame record, so
        // frame elision keeps the entry whose stable binding import this test
        // checks.
        common_ir.functions[0].params = vec!["object".into(), "version".into()];
        let probe = common_ir.functions[0].ops.clone();
        let (entry, exits) = probe.split_at(2);
        let mut ops = entry.to_vec();
        ops.extend([
            OpIR {
                args: Some(vec!["object".into(), "version".into()]),
                s_value: Some("x".into()),
                value: Some(0),
                out: Some("field".into()),
                ..OpIR::new(OpKind::GuardedFieldGet)
            }
            .with_cold(|cold| {
                cold.class_definition = Some("class:m:P".into());
            }),
            OpIR {
                value: Some(1),
                ..OpIR::new(OpKind::CheckException)
            },
        ]);
        let (module_ops, module_ret) = module_ir.functions[0].ops.split_at(2);
        ops.extend(module_ops.iter().cloned());
        ops.push(OpIR::new(OpKind::TraceExit));
        ops.extend(module_ret.iter().cloned());
        // `exits` is [exit, ret_void, label 1, exit, ret_void]: keep the
        // exception exit.
        ops.extend(exits[2..].iter().cloned());
        common_ir.functions[0].ops = ops;
        let common_bytes = compile(common_backend, common_ir, kind)
            .expect("reusable objects import their program-owned bindings")
            .bytes;
        let common = object::File::parse(common_bytes.as_slice()).unwrap();
        assert!(
            !common.symbols().any(|entry| entry.is_undefined()
                && entry
                    .name()
                    .is_ok_and(|name| name.trim_start_matches('_') == "molt_int_from_i64")),
            "{kind:?}: a proven u32 module slot must not require heap integer boxing"
        );
        let linker_symbol = if common.format() == BinaryFormat::MachO {
            format!("_{symbol}")
        } else {
            symbol.clone()
        };
        let imported = common
            .symbols()
            .find(|entry| entry.name().ok() == Some(linker_symbol.as_str()))
            .expect("frame entry imports its stable binding symbol");
        assert!(imported.is_undefined() && !imported.is_weak());
        assert!(common.sections().any(|section| {
            section.relocations().any(|(_, relocation)| {
                matches!(relocation.target(), RelocationTarget::Symbol(index) if index == imported.index())
            })
        }), "frame entry must reference the imported binding");
        let module_linker_symbol = if common.format() == BinaryFormat::MachO {
            format!("_{module_symbol}")
        } else {
            module_symbol.clone()
        };
        let imported_module = common
            .symbols()
            .find(|entry| entry.name().ok() == Some(module_linker_symbol.as_str()))
            .expect("module access imports its distinct stable binding symbol");
        assert!(imported_module.is_undefined() && !imported_module.is_weak());
        assert!(common.sections().any(|section| section.relocations().any(|(_, relocation)| {
            matches!(relocation.target(), RelocationTarget::Symbol(index) if index == imported_module.index())
        })));

        // Independent object decoding observes a changed dense assignment in
        // the application metadata while the common object remains reusable.
        for slot in [0, 1] {
            let bindings = CodeSlotBindings::try_from(BTreeMap::from([
                ("molt_main".into(), slot),
                ("added_module".into(), 1 - slot),
            ]))
            .unwrap();
            let mut application = super::trace_probe_backend();
            application.code_slots = Some(bindings);
            let mut names = vec!["molt_main", if slot == 0 { "z_added" } else { "a_added" }];
            names.sort();
            application.module_registry = Some(molt_ir::ModuleRegistryIR {
                blob: vec![0],
                rows: names
                    .into_iter()
                    .map(|name| molt_ir::ModuleRegistryRowIR {
                        name: name.into(),
                        extension: false,
                        init_symbol: None,
                        static_cells: None,
                        builtins: [0; 4],
                    })
                    .collect(),
                ..Default::default()
            });
            let bytes = compile(
                application,
                trace_probe_ir(crate::ir::ExecutionContextPolicy::default()),
                kind,
            )
            .expect("complete program bindings emit their immutable data")
            .bytes;
            let object = object::File::parse(bytes.as_slice()).unwrap();
            for binding_symbol in [&linker_symbol, &module_linker_symbol] {
                let definitions: Vec<_> = object
                    .symbols()
                    .filter(|entry| entry.name().ok() == Some(binding_symbol.as_str()))
                    .collect();
                assert_eq!(
                    definitions.len(),
                    1,
                    "one binding definition per application"
                );
                let defined = &definitions[0];
                assert!(defined.is_definition() && defined.is_global() && !defined.is_weak());
                let section = object
                    .section_by_index(defined.section_index().unwrap())
                    .unwrap();
                assert_eq!(section.kind(), object::SectionKind::ReadOnlyData);
                let data: [u8; 8] = section
                    .data_range(defined.address(), 8)
                    .unwrap()
                    .unwrap()
                    .try_into()
                    .unwrap();
                let decoded = if object.is_little_endian() {
                    u64::from_le_bytes(data)
                } else {
                    u64::from_be_bytes(data)
                };
                assert_eq!(decoded, slot);
            }
        }
    }
}

#[test]
fn proven_none_aliases_and_explicit_rc_need_no_transition_or_admission() {
    let compiled = compile_function_to_clif_with_imports(
        vec![FunctionIR {
            name: "proven_immortal_rc".into(),
            return_abi: molt_ir::FunctionReturnAbi::Value,
            ops: vec![
                // Explicit RC on a drop-complete body: placed, not stated.
                OpIR::new(OpKind::DropInserted),
                OpIR {
                    out: Some("immortal".into()),
                    ..OpIR::new(OpKind::ConstNone)
                },
                OpIR {
                    out: Some("alias".into()),
                    args: Some(vec!["immortal".into()]),
                    ..OpIR::new(OpKind::BindingAlias)
                },
                OpIR {
                    args: Some(vec!["alias".into()]),
                    ..OpIR::new(OpKind::Borrow)
                },
                OpIR {
                    out: Some("boxed".into()),
                    args: Some(vec!["alias".into()]),
                    ..OpIR::new(OpKind::Box)
                },
                OpIR {
                    args: Some(vec!["boxed".into()]),
                    ..OpIR::new(OpKind::DecRef)
                },
                OpIR {
                    args: Some(vec!["boxed".into()]),
                    ..OpIR::new(OpKind::Ret)
                },
            ],
            ..Default::default()
        }],
        "proven_immortal_rc",
    );
    for name in [
        "molt_inc_ref_obj",
        "molt_dec_ref_obj",
        "molt_refcount_admission",
    ] {
        let count = compiled
            .import_ids
            .get(name)
            .map_or(0, |&id| call_sites_for_import(&compiled.function, id).len());
        assert_eq!(
            count,
            0,
            "proven None has no reference-count work, including invocation admission: {}",
            compiled.function.display()
        );
    }
}

/// HF-840: a leading frame entry with an inline shape pushes its record
/// through the shared frame generator, which seals its own blocks and leaves
/// the builder in the last of them. The prologue then seals its current block
/// as the body entry; before the generator reported its seals, that sealed the
/// push continuation twice and Cranelift panicked ("Attempting to seal block3
/// which is already sealed") on every such method in the full stdlib profile.
#[test]
fn leading_inline_frame_push_continuation_is_sealed_once() {
    let name = "leading_inline_frame_method";
    let compiled = compile_function_to_clif_with_imports(
        vec![FunctionIR {
            return_abi: molt_ir::FunctionReturnAbi::Void,
            name: name.into(),
            ops: vec![
                OpIR {
                    value: Some(1),
                    s_value: Some(name.into()),
                    ..OpIR::new(OpKind::TraceEnterSlot)
                },
                OpIR {
                    value: Some(3),
                    ..OpIR::new(OpKind::CheckException)
                },
                OpIR {
                    ..OpIR::new(OpKind::TraceExit)
                },
                OpIR {
                    ..OpIR::new(OpKind::RetVoid)
                },
                OpIR {
                    value: Some(3),
                    ..OpIR::new(OpKind::Label)
                },
                OpIR {
                    ..OpIR::new(OpKind::TraceExit)
                },
                OpIR {
                    ..OpIR::new(OpKind::RetVoid)
                },
            ],
            execution_context: crate::ir::ExecutionContextPolicy::Local,
            ..FunctionIR::default()
        }],
        name,
    );
    let function = &compiled.function;
    // The shaped entry pushes inline: the runtime is called only off the
    // fast path, and the push's own blocks precede the body.
    assert!(
        function.layout.blocks().count() > 3,
        "an inline frame push emits its own blocks:\n{}",
        function.display()
    );
    cranelift_codegen::verifier::verify_function(
        function,
        &cranelift_codegen::settings::Flags::new(cranelift_codegen::settings::builder()),
    )
    .unwrap_or_else(|errors| panic!("{errors}\n{}", function.display()));
}
