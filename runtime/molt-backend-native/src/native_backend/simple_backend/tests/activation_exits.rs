//! Native consumers of the activation exits that terminal drop insertion makes
//! explicit. The poll frame parameter carries every scheduler call, the pending
//! test is the exact sentinel word, and a Return transfers the one poll owner
//! that TIR placed.

use super::*;
use molt_ir::OpKind;

const FUTURE_OFFSET: i64 = 16;
const POLLED_OFFSET: i64 = 24;
const RESUME_STATE: i64 = 7;
const RESUME_LABEL: i64 = 42;
const WAIT_LABEL: i64 = 8;
const RUNNING_STATE: i64 = 9;

fn simple_op(kind: OpKind, args: Option<&[&str]>, out: Option<&str>, value: Option<i64>) -> OpIR {
    OpIR {
        args: args.map(|args| args.iter().map(|arg| arg.to_string()).collect()),
        out: out.map(str::to_string),
        value,
        ..OpIR::new(kind)
    }
}

/// A drop-inserted poll function over its frame, a borrowed future and a
/// borrowed poll result. State 7 resumes the labelled poll block, which is
/// also the first activation's entry, as `lower_to_simple` projects it.
fn poll_function(name: &str, body: Vec<OpIR>) -> FunctionIR {
    let mut ops = vec![
        simple_op(OpKind::DropInserted, None, None, None),
        OpIR {
            ..simple_op(OpKind::StateSwitch, None, None, Some(64))
        }
        .with_cold(|cold| {
            cold.state_targets = Some(vec![(RESUME_STATE, RESUME_LABEL)]);
            cold.task_closure_size = Some(64);
        }),
        simple_op(OpKind::Jump, None, None, Some(RESUME_LABEL)),
        simple_op(OpKind::StateLabel, None, None, Some(RESUME_LABEL)),
        simple_op(
            OpKind::ClosureLoad,
            Some(&["self"]),
            Some("polled"),
            Some(POLLED_OFFSET),
        ),
    ];
    ops.extend(body);
    FunctionIR {
        module: None,
        return_abi: molt_ir::FunctionReturnAbi::Value,
        name: name.to_string(),
        params: vec!["self".into()],
        ops,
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
    }
}

/// The normalized wait: save the resume state, test the poll result, then a
/// pending exit that registers the wait and returns the result and a ready
/// exit that saves the running state, which nothing dispatches to, and returns
/// the result.
fn normalized_wait() -> FunctionIR {
    poll_function(
        "activation_exits",
        vec![
            simple_op(OpKind::StateSet, Some(&[]), None, Some(RESUME_STATE)),
            simple_op(OpKind::IsPending, Some(&["polled"]), Some("waiting"), None),
            simple_op(OpKind::BrIf, Some(&["waiting"]), None, Some(WAIT_LABEL)),
            simple_op(OpKind::StateSet, Some(&[]), None, Some(RUNNING_STATE)),
            simple_op(OpKind::Ret, Some(&["polled"]), None, None),
            simple_op(OpKind::Label, None, None, Some(WAIT_LABEL)),
            simple_op(
                OpKind::ClosureLoad,
                Some(&["self"]),
                Some("future"),
                Some(FUTURE_OFFSET),
            ),
            simple_op(OpKind::TaskWait, Some(&["future"]), None, None),
            simple_op(OpKind::DecRef, Some(&["future"]), None, None),
            simple_op(OpKind::Ret, Some(&["polled"]), None, None),
        ],
    )
}

/// The instructions and root parameters `value` is computed from, through
/// aliases and block transport.
fn provenance(function: &Function, value: Value) -> (BTreeSet<Inst>, BTreeSet<Value>) {
    let (mut insts, mut roots) = (BTreeSet::new(), BTreeSet::new());
    let mut stack = vec![value];
    let mut seen = BTreeSet::new();
    while let Some(value) = stack.pop() {
        for source in canonical_value_sources(function, value) {
            if !seen.insert(source) {
                continue;
            }
            match function.dfg.value_def(source) {
                ValueDef::Result(inst, _) => {
                    insts.insert(inst);
                    stack.extend(function.dfg.inst_args(inst).iter().copied());
                }
                _ => {
                    roots.insert(source);
                }
            }
        }
    }
    (insts, roots)
}

/// Find the actual read from this poll's payload, independent of block and
/// value numbering. The caller compares the scheduler and return operands with
/// that read, so swapping two slots changes the oracle.
fn payload_word(function: &Function, frame: Value, offset: i64) -> Value {
    let matches: Vec<_> = instructions(function)
        .filter_map(|inst| {
            if function.dfg.insts[inst].opcode() != Opcode::Load {
                return None;
            }
            let &[address] = function.dfg.inst_args(inst) else {
                return None;
            };
            let (insts, roots) = provenance(function, address);
            if !roots.contains(&frame) {
                return None;
            }
            // A payload slot address is frame arithmetic. An address computed
            // from a loaded word (the inline incref reads the loaded object's
            // header) reads that object, not the payload.
            if insts
                .iter()
                .any(|&source| function.dfg.insts[source].opcode() == Opcode::Load)
            {
                return None;
            }
            let uses_offset = insts.iter().any(|&source| {
                function
                    .dfg
                    .inst_results(source)
                    .first()
                    .is_some_and(|&v| constant(function, v) == Some(offset))
            });
            uses_offset.then(|| function.dfg.inst_results(inst)[0])
        })
        .collect();
    let &[word] = matches.as_slice() else {
        panic!("expected one read of slot {offset}: {}", function.display())
    };
    word
}

fn instructions(function: &Function) -> impl Iterator<Item = Inst> + '_ {
    function
        .layout
        .blocks()
        .flat_map(|block| function.layout.block_insts(block))
}

#[test]
fn activation_exits_use_the_frame_the_exact_sentinel_and_one_return_owner() {
    let compiled =
        compile_function_to_clif_with_imports(vec![normalized_wait()], "activation_exits");
    let function = &compiled.function;
    let entry = function.layout.entry_block().expect("entry block");
    let &[_, frame] = function.dfg.block_params(entry) else {
        panic!("a poll takes a single frame")
    };
    let polled = payload_word(function, frame, POLLED_OFFSET);
    let future = payload_word(function, frame, FUTURE_OFFSET);
    let calls = |symbol: &str| {
        compiled
            .import_ids
            .get(symbol)
            .map(|&id| call_sites_for_import(function, id))
            .unwrap_or_default()
    };

    // StateSet saves each constant state through the frame parameter,
    // including a running state that no resume dispatches to.
    let mut saved = Vec::new();
    for (_, save) in calls("molt_obj_set_state") {
        let save_args = attached_arguments(function, save);
        assert!(
            value_originates_only_from(function, save_args[0], frame),
            "{}",
            function.display()
        );
        saved.push(constant(function, save_args[1]));
    }
    saved.sort();
    assert_eq!(
        saved,
        [Some(RESUME_STATE), Some(RUNNING_STATE)],
        "{}",
        function.display()
    );

    // TaskWait registers the frame and the future's object address, not its
    // boxed word.
    let &[(wait_block, register)] = calls("molt_sleep_register").as_slice() else {
        panic!("one wait registration:\n{}", function.display());
    };
    let register_args = attached_arguments(function, register);
    assert!(
        value_originates_only_from(function, register_args[0], frame),
        "{}",
        function.display()
    );
    let address = masked_operand(
        function,
        register_args[1],
        molt_codegen_abi::POINTER_MASK as i64,
    )
    .expect("the wait address retains the full unsigned pointer payload");
    assert!(
        value_originates_only_from(function, address, future),
        "{}",
        function.display()
    );

    // IsPending is one exact comparison of the poll word with the sentinel,
    // and the branch taken into the wait tests it without any call.
    let comparisons: Vec<Inst> = instructions(function)
        .filter(|&inst| {
            function
                .dfg
                .inst_results(inst)
                .first()
                .is_some_and(|&result| {
                    comparison_operand(
                        function,
                        result,
                        IntCC::Equal,
                        molt_codegen_abi::pending_bits(),
                    )
                    .is_some_and(|word| value_originates_only_from(function, word, polled))
                })
        })
        .collect();
    let &[comparison] = comparisons.as_slice() else {
        panic!("one exact pending comparison:\n{}", function.display());
    };
    let cfg = cranelift_codegen::flowgraph::ControlFlowGraph::with_function(function);
    let branches: Vec<Inst> = instructions(function)
        .filter(|&inst| {
            matches!(
                &function.dfg.insts[inst],
                InstructionData::Brif { blocks, .. }
                    if super::compile_pipeline::cfg_reaches(&cfg, blocks[0].block(&function.dfg.value_lists), wait_block)
                        && !super::compile_pipeline::cfg_reaches(&cfg, blocks[1].block(&function.dfg.value_lists), wait_block)
            )
        })
        .collect();
    let &[branch] = branches.as_slice() else {
        panic!(
            "the wait is the taken edge of one branch:\n{}",
            function.display()
        );
    };
    let (condition_insts, _) = provenance(function, function.dfg.inst_args(branch)[0]);
    assert!(
        condition_insts.contains(&comparison),
        "{}",
        function.display()
    );
    assert!(
        condition_insts
            .iter()
            .all(|&inst| !function.dfg.insts[inst].opcode().is_call()),
        "the pending condition needs no runtime call:\n{}",
        function.display()
    );
    assert!(calls("molt_is_truthy").is_empty(), "{}", function.display());

    // Loading a slot acquired its word. Each exit transfers the exact
    // poll word. The pending arm releases the separately loaded future.
    let releases = release_call_sites(function, &compiled.import_ids);
    assert!(
        releases.iter().any(|&(_, site)| value_originates_only_from(
            function,
            attached_arguments(function, site)[0],
            future
        )),
        "{}",
        function.display()
    );
    assert!(
        releases
            .iter()
            .all(|&(_, site)| !value_originates_only_from(
                function,
                attached_arguments(function, site)[0],
                polled
            )),
        "{}",
        function.display()
    );
    let returns: Vec<_> = instructions(function)
        .filter(|&inst| function.dfg.insts[inst].opcode() == Opcode::Return)
        .collect();
    assert!(!returns.is_empty());
    assert!(
        returns.iter().all(|&ret| value_originates_only_from(
            function,
            function.dfg.inst_args(ret)[0],
            polled
        )),
        "{}",
        function.display()
    );
}

#[test]
#[should_panic(expected = "StateYield must lower to explicit activation exits")]
fn drop_inserted_codegen_rejects_a_hidden_suspension() {
    let function = poll_function(
        "hidden_suspension",
        vec![
            simple_op(
                OpKind::StateYield,
                Some(&["polled"]),
                None,
                Some(RESUME_STATE),
            ),
            simple_op(OpKind::StateLabel, None, None, Some(WAIT_LABEL)),
            simple_op(OpKind::Ret, Some(&["polled"]), None, None),
        ],
    );
    molt_ir::ir_schema::validate_state_dispatch(&function.ops)
        .expect("hidden suspension fixture must have valid state dispatch");
    compile_function_to_clif_with_imports(vec![function], "hidden_suspension");
}

#[test]
fn runtime_poll_uses_canonical_abi_without_a_second_python_recursion_boundary() {
    let mut function = normalized_wait();
    function.name = "runtime_poll_boundary".into();
    function.params = vec!["future".into()];
    function.ops = vec![
        simple_op(OpKind::DropInserted, None, None, None),
        OpIR {
            s_value: Some("molt_future_poll".into()),
            ..simple_op(OpKind::Call, Some(&["future"]), Some("value"), None)
        },
        simple_op(OpKind::Ret, Some(&["value"]), None, None),
    ];
    let compiled = compile_function_to_clif_with_imports(vec![function], "runtime_poll_boundary");
    let poll = compiled.import_ids["molt_future_poll"];
    assert_eq!(call_sites_for_import(&compiled.function, poll).len(), 1);
    assert!(
        compiled
            .import_ids
            .get("molt_raise_recursion_error")
            .is_none_or(|&id| call_sites_for_import(&compiled.function, id).is_empty()),
        "runtime polling invented a Python activation: {}",
        compiled.function.display()
    );
    // Nor does it charge the recursion depth inline.
    let charges_depth = compiled.function.layout.blocks().any(|block| {
        compiled.function.layout.block_insts(block).any(|inst| {
            matches!(
                compiled.function.dfg.insts[inst],
                cranelift_codegen::ir::InstructionData::Store { offset, .. }
                    if i32::from(offset) == molt_codegen_abi::THREAD_RECORD_RECURSION_DEPTH_OFFSET
            )
        })
    });
    assert!(
        !charges_depth,
        "runtime polling invented a Python activation: {}",
        compiled.function.display()
    );
}
