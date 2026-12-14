//! Loop-pass fixtures. Each case is a canonical TIR text (HF-1069), the pass
//! that runs on it, and whether that pass fires. The pass runs as its default
//! pipeline slot runs it, and the result must verify. A fired case records
//! the slot's output text as `after`; an unfired case must leave its input
//! unchanged. `open` marks a recorded bit that is a known defect; the fix
//! flips the bit and removes the mark. See "What the fired check found on day
//! zero" in docs/design/foundation/25_op_kind_registry.md.

use crate::tir::PassId;
use crate::tir::pass_manager::run_slot;
use crate::tir::serialize::{parse_function_text, print_function_text};
use serde_json::Value;

const CASES: &str = include_str!("loop_fixtures.json");

#[test]
fn loop_passes_fire_as_recorded() {
    let cases: Vec<Value> = serde_json::from_str(CASES).expect("fixture JSON");
    assert!(!cases.is_empty());
    let mut wrong = Vec::new();
    for case in &cases {
        let name = case["case"].as_str().expect("case name");
        let spelling = case["pass"].as_str().expect("pass");
        let pass = *PassId::ALL
            .iter()
            .find(|pass| pass.as_str() == spelling)
            .unwrap_or_else(|| panic!("{name}: {spelling} is not a registered pass"));
        let mut func = parse_function_text(&case["function"].to_string(), &|_| None)
            .unwrap_or_else(|error| panic!("{name}: {error}"));
        let fired = run_slot(pass, &mut func).total_changes() > 0;
        crate::tir::verify::verify_function(&func)
            .unwrap_or_else(|errors| panic!("{name}: {errors:?}"));
        if fired != case["fired"].as_bool().expect("fired") {
            wrong.push(format!("{name}: {pass} fired={fired}"));
        }
        if case.get("open").is_some() {
            continue;
        }
        let printed: Value = serde_json::from_str(
            &print_function_text(&func, &Default::default()).expect("print the result"),
        )
        .expect("printed TIR is JSON");
        let expected = if fired {
            case.get("after")
        } else {
            Some(&case["function"])
        };
        if expected != Some(&printed) {
            wrong.push(format!("{name}: {pass} output is now {printed}"));
        }
    }
    assert!(wrong.is_empty(), "fixtures disagree: {wrong:?}");
}

/// Scaffolding: print the BCE guard case with an exceptional edge after the
/// guard index, in each edge kind. Removed in the next commit.
#[test]
fn dump_exception_edge_case() {
    use crate::tir::blocks::{Terminator, TirBlock};
    use crate::tir::op_kinds_generated::ExceptionEdgeKind;
    use crate::tir::ops::{OpCode, TirOp};
    let cases: Vec<Value> = serde_json::from_str(CASES).expect("fixture JSON");
    let base = cases
        .iter()
        .find(|case| {
            case["case"] == "bce_guard_index_keeps_bounds_check_while_success_body_elides_it"
        })
        .expect("guard case");
    for (label, kind) in [
        ("origin", ExceptionEdgeKind::Origin),
        ("unwind", ExceptionEdgeKind::Unwind),
    ] {
        for handling in [false, true] {
            let name = format!("bce_guard_exception_edge_{label}_{handling}");
            let mut func = parse_function_text(&base["function"].to_string(), &|_| None).unwrap();
            let handler = func.fresh_block();
            func.label_id_map.insert(handler.0, 7);
            func.has_exception_handling = handling;
            func.insert_block(TirBlock {
                id: handler,
                args: vec![],
                ops: vec![],
                terminator: Terminator::Return { values: vec![] },
            });
            let header = crate::tir::blocks::BlockId(1);
            let check = TirOp::new(OpCode::CheckException, vec![], vec![])
                .with_exception_label(7)
                .with_exception_edge_kind(kind);
            func.block_mut(header).ops.insert(1, check);
            let before = print_function_text(&func, &Default::default()).unwrap();
            let one_line = |text: &str| serde_json::from_str::<Value>(text).unwrap().to_string();
            let parsed = parse_function_text(&before, &|_| None);
            let regions = crate::tir::exception_regions::verify_exception_regions(&func);
            match (parsed, regions) {
                (Ok(mut copy), Ok(())) => {
                    let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                        run_slot(PassId::Bce, &mut copy).total_changes() > 0
                    }));
                    match result {
                        Ok(fired) => {
                            let after = print_function_text(&copy, &Default::default()).unwrap();
                            println!(
                                "FIXTURE\t{name}\tbce\t{fired}\t{fired}\ttrue\t{}\t{}",
                                one_line(&before),
                                one_line(&after)
                            );
                        }
                        Err(_) => println!("INVALID\t{name}\tbce\tslot panicked"),
                    }
                }
                (parsed, regions) => println!(
                    "INVALID\t{name}\tbce\tparse={:?} regions={:?}",
                    parsed.err(),
                    regions.err()
                ),
            }
        }
    }
}
