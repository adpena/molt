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

/// Scaffolding: explain the BCE refusals. Removed in the next commit.
#[test]
fn dump_bce_refusals() {
    use super::memory_ssa::MemorySSA;
    use super::value_range::ValueRange;
    use crate::tir::analysis::AnalysisManager;
    use crate::tir::ops::OpCode;
    let cases: Vec<Value> = serde_json::from_str(CASES).expect("fixture JSON");
    for case in &cases {
        let name = case["case"].as_str().unwrap();
        if !name.starts_with("bce_while") {
            continue;
        }
        let func = parse_function_text(&case["function"].to_string(), &|_| None).unwrap();
        let mut am = AnalysisManager::new();
        let vr = am.get::<ValueRange>(&func).clone();
        let memory = am.get::<MemorySSA>(&func).clone();
        for (bid, block) in func.block_entries() {
            for (op_idx, op) in block.ops.iter().enumerate() {
                let role = (
                    memory.def_at(bid, op_idx),
                    memory.reaching_def_for_use(bid, op_idx),
                );
                let witness = if matches!(op.opcode, OpCode::Index | OpCode::StoreIndex) {
                    format!(
                        "{:?}",
                        vr.index_bound_witness(bid, op.operands[0], op.operands[1])
                    )
                } else {
                    String::new()
                };
                let access = role
                    .0
                    .or(role.1)
                    .and_then(|v| memory.access(v))
                    .map(|a| format!("{a:?}"));
                println!(
                    "BCEDUMP\t{name}\t{bid:?}.{op_idx}\t{:?}\t{role:?}\t{witness}\t{access:?}",
                    op.opcode
                );
            }
        }
    }
}
