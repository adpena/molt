use super::*;
use crate::tir::blocks::Terminator;
use crate::tir::op_kinds_generated::ProofKind;
use crate::tir::ops::{AttrDict, Dialect};

fn op(opcode: OpCode, operands: Vec<ValueId>, results: Vec<ValueId>) -> TirOp {
    TirOp {
        origin: None,
        runtime: None,
        callee: None,
        dialect: Dialect::Molt,
        opcode,
        operands,
        results,
        attrs: AttrDict::default(),
        source_span: None,
    }
}

const POINT: &str = "class:m:Point";
const OTHER: &str = "class:m:Other";

fn push(func: &mut TirFunction, operation: TirOp) {
    let entry = func.entry_block;
    func.blocks.get_mut(&entry).unwrap().ops.push(operation);
}

fn planned(func: &mut TirFunction, definition: &str) -> ValueId {
    let class = func.fresh_value();
    let object = func.fresh_value();
    let mut allocation = op(OpCode::ObjectAllocPlanned, vec![class], vec![object]);
    allocation
        .attrs
        .insert("class_definition".into(), AttrValue::Str(definition.into()));
    allocation.attrs.insert("value".into(), AttrValue::Int(24));
    push(func, allocation);
    object
}

fn module_with(build: impl FnOnce(&mut TirFunction)) -> TirModule {
    let mut func = TirFunction::new(
        "f".into(),
        vec![],
        TirType::None,
        molt_ir::FunctionReturnAbi::Void,
    );
    build(&mut func);
    let entry = func.entry_block;
    func.blocks.get_mut(&entry).unwrap().terminator = Terminator::Return { values: vec![] };
    TirModule::with_own_table("m", vec![func])
}

fn runtime_call(func: &mut TirFunction, runtime: RuntimeFn, operands: Vec<ValueId>) {
    let result = func.fresh_value();
    let mut call = op(OpCode::CallRuntime, operands, vec![result]);
    call.runtime = Some(runtime);
    push(func, call);
}

fn fields(entries: &[(&str, Result<Vec<Option<TirType>>, String>)]) -> ClassFields {
    entries
        .iter()
        .map(|(definition, fields)| (ClassId::of_definition(definition), fields.clone()))
        .collect()
}

fn quiet(module: &TirModule, class_fields: &ClassFields, definition: &str) -> bool {
    let facts = analyze(module, None);
    quiet_classes(&facts, class_fields)
        .get(&ClassId::of_definition(definition))
        .is_some_and(Result::is_ok)
}

fn class(definition: &str) -> TirType {
    TirType::Class(ClassId::of_definition(definition))
}

#[test]
fn quiet_fields_hold_builtin_scalars_or_quiet_instances() {
    let module = module_with(|_| {});
    let class_fields = fields(&[
        (POINT, Ok(vec![Some(TirType::I64), None])),
        ("class:m:Line", Ok(vec![Some(class(POINT))])),
        ("class:m:Node", Ok(vec![Some(class("class:m:Node"))])),
        (
            "class:m:Opaque",
            Err("a writer stores a value of no exact type".into()),
        ),
        ("class:m:Holder", Ok(vec![Some(class("class:m:Opaque"))])),
        ("class:m:Boxed", Ok(vec![Some(TirType::DynBox)])),
    ]);
    assert!(quiet(&module, &class_fields, POINT));
    assert!(quiet(&module, &class_fields, "class:m:Line"));
    assert!(
        quiet(&module, &class_fields, "class:m:Node"),
        "a class may hold itself"
    );
    assert!(!quiet(&module, &class_fields, "class:m:Opaque"));
    assert!(!quiet(&module, &class_fields, "class:m:Holder"));
    assert!(!quiet(&module, &class_fields, "class:m:Boxed"));
}

#[test]
fn a_global_lifetime_observer_makes_every_class_observable() {
    let module = module_with(|func| {
        let value = func.fresh_value();
        runtime_call(func, RuntimeFn::SysGetrefcount, vec![value]);
    });
    let class_fields = fields(&[(POINT, Ok(vec![]))]);
    assert!(!quiet(&module, &class_fields, POINT));
}

#[test]
fn a_direct_weak_reference_to_a_known_class_refuses_only_that_class() {
    let module = module_with(|func| {
        let point = planned(func, POINT);
        let weakref = func.fresh_value();
        let callback = func.fresh_value();
        runtime_call(
            func,
            RuntimeFn::WeakrefRegister,
            vec![weakref, point, callback],
        );
    });
    let class_fields = fields(&[(POINT, Ok(vec![])), (OTHER, Ok(vec![]))]);
    assert!(!quiet(&module, &class_fields, POINT));
    assert!(quiet(&module, &class_fields, OTHER));
}

#[test]
fn an_unknown_referent_or_a_published_reference_type_refuses_every_class() {
    for publish_type in [false, true] {
        let module = module_with(|func| {
            if publish_type {
                runtime_call(func, RuntimeFn::WeakrefReferenceType, vec![]);
            } else {
                let unknown = func.fresh_value();
                let weakref = func.fresh_value();
                let callback = func.fresh_value();
                runtime_call(
                    func,
                    RuntimeFn::WeakrefRegister,
                    vec![weakref, unknown, callback],
                );
            }
        });
        let class_fields = fields(&[(OTHER, Ok(vec![]))]);
        assert!(!quiet(&module, &class_fields, OTHER), "{publish_type}");
    }
}

#[test]
fn run_marks_planned_allocations_of_quiet_classes_and_their_views() {
    let mut module = module_with(|func| {
        let point = planned(func, POINT);
        let view = func.fresh_value();
        push(func, op(OpCode::Copy, vec![point], vec![view]));
        planned(func, OTHER);
    });
    let class_fields = fields(&[
        (POINT, Ok(vec![Some(TirType::I64)])),
        (OTHER, Ok(vec![Some(TirType::DynBox)])),
    ]);
    let outcome = run(&mut module, None, &class_fields);
    assert_eq!(outcome.marked, 1);
    assert_eq!(outcome.refusals.len(), 1);
    let func = &module.functions[0];
    let quiet = release_unobservable_instances(func);
    let ops = &func.blocks[&func.entry_block].ops;
    assert!(ops[0].has_proof(ProofKind::ReleaseUnobservable));
    assert!(quiet.contains(&ops[0].results[0]));
    assert!(
        quiet.contains(&ops[1].results[0]),
        "a copy names the same instance"
    );
    assert!(!ops[2].has_proof(ProofKind::ReleaseUnobservable));
}

#[test]
fn an_exact_class_alone_does_not_prove_a_release_runs_no_code() {
    let (int, union, instance, quiet_instance) = (ValueId(1), ValueId(2), ValueId(3), ValueId(4));
    let types: HashMap<ValueId, TirType> = [
        (int, TirType::I64),
        (union, TirType::Union(vec![TirType::I64, TirType::None])),
        (instance, class(POINT)),
        (quiet_instance, class(POINT)),
    ]
    .into_iter()
    .collect();
    let quiet: HashSet<ValueId> = [quiet_instance].into_iter().collect();
    assert!(release_runs_no_code(&types, &quiet, int));
    assert!(release_runs_no_code(&types, &quiet, union));
    assert!(
        !release_runs_no_code(&types, &quiet, instance),
        "its fields may finalize"
    );
    assert!(release_runs_no_code(&types, &quiet, quiet_instance));
    assert!(!release_runs_no_code(&types, &quiet, ValueId(9)));
}

#[test]
fn a_release_of_an_exact_class_may_run_code_until_proven_quiet() {
    let mut module = module_with(|func| {
        let point = planned(func, POINT);
        let other = planned(func, OTHER);
        push(func, op(OpCode::DecRef, vec![point], vec![]));
        push(func, op(OpCode::DecRef, vec![other], vec![]));
    });
    let class_fields = fields(&[
        (POINT, Ok(vec![Some(TirType::I64)])),
        (OTHER, Ok(vec![Some(TirType::DynBox)])),
    ]);
    run(&mut module, None, &class_fields);
    let func = &mut module.functions[0];
    let types = crate::tir::type_refine::extract_exact_scalar_map(func);
    let entry = func.entry_block;
    for index in [2, 3] {
        let release = &func.blocks[&entry].ops[index];
        assert!(
            super::super::effects::op_effects_with_types(release, &types).may_call_python,
            "an exact class type alone proves no quiet release"
        );
    }
    let stats = prove_quiet_releases(func);
    assert_eq!(stats.attrs_changed, 1);
    let ops = &func.blocks[&entry].ops;
    assert!(ops[2].has_proof(ProofKind::CallbackFree));
    assert!(!super::super::effects::op_effects_with_types(&ops[2], &types).may_call_python);
    assert!(
        !ops[3].has_proof(ProofKind::CallbackFree),
        "its field may finalize"
    );
}

#[test]
fn a_parameter_every_edge_of_which_passes_a_quiet_instance_or_none_is_quiet() {
    let mut module = module_with(|_| {});
    let func = &mut module.functions[0];
    let point = planned(func, POINT);
    let none = func.fresh_value();
    push(func, op(OpCode::ConstNone, vec![], vec![none]));
    let unknown = func.fresh_value();
    let (joined, mixed) = (func.fresh_value(), func.fresh_value());
    let target = func.fresh_block();
    let entry = func.entry_block;
    func.blocks.get_mut(&entry).unwrap().terminator = Terminator::Branch {
        target,
        args: vec![point, point],
    };
    let other = func.fresh_block();
    func.blocks.insert(
        other,
        crate::tir::blocks::TirBlock {
            id: other,
            args: vec![],
            ops: vec![],
            terminator: Terminator::Branch {
                target,
                args: vec![none, unknown],
            },
        },
    );
    func.blocks.insert(
        target,
        crate::tir::blocks::TirBlock {
            id: target,
            args: vec![
                crate::tir::values::TirValue {
                    id: joined,
                    ty: TirType::DynBox,
                },
                crate::tir::values::TirValue {
                    id: mixed,
                    ty: TirType::DynBox,
                },
            ],
            ops: vec![],
            terminator: Terminator::Return { values: vec![] },
        },
    );
    let class_fields = fields(&[(POINT, Ok(vec![Some(TirType::I64)]))]);
    run(&mut module, None, &class_fields);
    let quiet = release_unobservable_instances(&module.functions[0]);
    assert!(quiet.contains(&joined));
    assert!(!quiet.contains(&mixed), "one edge passes an unknown value");
}

/// Body `f`, then extern rows named `externs`.
fn rows(externs: [&str; 2]) -> Vec<FunctionIR> {
    let row = |name: &str, is_extern| FunctionIR {
        name: name.into(),
        is_extern,
        ..FunctionIR::default()
    };
    vec![
        row("f", false),
        row(externs[0], true),
        row(externs[1], true),
    ]
}

/// `f`'s module with extern rows `py.stdlib.join` and `ext.provider`; the
/// scan covers the rows in `covered`.
fn partitioned(
    covered: &[usize],
    observers: PartitionReleaseObservers,
) -> (TirModule, ModuleRegistryIR) {
    let mut module = module_with(|_| {});
    let rows = rows(["py.stdlib.join", "ext.provider"]);
    module.table = molt_ir::FunctionTable::of(&rows);
    let mut set = molt_ir::FunctionSet::default();
    for &index in covered {
        set.insert(molt_ir::FunctionId::from_index(index));
    }
    let registry = ModuleRegistryIR {
        partition_release_scan: Some(PartitionReleaseScan::new(observers, set, &rows)),
        ..ModuleRegistryIR::default()
    };
    (module, registry)
}

#[test]
fn the_partition_scan_covers_only_the_extern_rows_that_declare_its_bodies() {
    let refusal = |covered: &[usize], observers| {
        let (module, registry) = partitioned(covered, observers);
        analyze(&module, Some(&registry)).every_class
    };
    assert_eq!(
        refusal(&[1, 2], PartitionReleaseObservers::Unobserved),
        None
    );
    assert_eq!(
        refusal(&[1], PartitionReleaseObservers::Unobserved),
        Some(ReleaseRefusal::ExternFunction {
            symbol: "ext.provider".into()
        })
    );
    let observer = || PartitionReleaseObservers::Named {
        function: "py.weakref.finalize".into(),
        runtime: RuntimeFn::SysGetrefcount,
    };
    assert_eq!(
        refusal(&[1, 2], observer()),
        Some(ReleaseRefusal::Observer {
            function: "py.weakref.finalize".into(),
            runtime: RuntimeFn::SysGetrefcount,
        })
    );
}

#[test]
#[should_panic(expected = "covered rows moved since the split")]
fn a_table_reordered_after_the_split_fails_loud() {
    let (mut module, registry) = partitioned(&[1], PartitionReleaseObservers::Unobserved);
    module.table = molt_ir::FunctionTable::of(&rows(["ext.provider", "py.stdlib.join"]));
    analyze(&module, Some(&registry));
}
