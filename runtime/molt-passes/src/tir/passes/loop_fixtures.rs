//! Loop-pass fixtures. Each case is a canonical TIR text (HF-1069), the pass
//! that runs on it, and whether that pass fires. The pass runs as its default
//! pipeline slot runs it, and the result must verify. `after_has` names
//! opcodes the result must contain. `open` marks a recorded bit that is a
//! known defect; the fix flips the bit and removes the mark. See "What the
//! fired check found on day zero" in docs/design/foundation/25_op_kind_registry.md.

use crate::tir::PassId;
use crate::tir::ops::OpCode;
use crate::tir::pass_manager::run_slot;
use crate::tir::serialize::parse_function_text;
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
        let wanted = case
            .get("after_has")
            .cloned()
            .unwrap_or(Value::Array(Vec::new()));
        for opcode in serde_json::from_value::<Vec<OpCode>>(wanted).expect("after_has") {
            if !func
                .blocks()
                .any(|block| block.ops.iter().any(|op| op.opcode == opcode))
            {
                wrong.push(format!("{name}: no {opcode:?} after {pass}"));
            }
        }
    }
    assert!(wrong.is_empty(), "fixtures disagree: {wrong:?}");
}
