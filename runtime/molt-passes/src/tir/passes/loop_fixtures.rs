//! Loop-pass fixtures. Each case is a canonical TIR text (HF-1069), the pass
//! that runs on it, and whether that pass fires. The pass runs as its default
//! pipeline slot runs it, and the result must verify. A fired case records
//! the slot's output text as `after`; an unfired case must leave its input
//! unchanged except for the `declines` it names. `open` marks a recorded bit that is a known defect; the fix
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
        // An unfired case leaves its input unchanged except for the
        // declines it records (`molt_ir::tir::decline`), which it names.
        let expected = if fired {
            case.get("after").cloned()
        } else {
            let mut unchanged = case["function"].clone();
            if let Some(declines) = case.get("declines") {
                unchanged["declines"] = declines.clone();
            }
            Some(unchanged)
        };
        if expected.as_ref() != Some(&printed) {
            wrong.push(format!("{name}: {pass} output is now {printed}"));
        }
    }
    assert!(wrong.is_empty(), "fixtures disagree: {wrong:?}");
}
