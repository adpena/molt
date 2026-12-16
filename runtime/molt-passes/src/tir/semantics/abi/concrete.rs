use super::word::{WordResult, generate_word};

/// Execute the generator with concrete words. Reject a payload read on
/// the wrong arm of a guard before any bits can be mistaken for an object.
pub fn evaluate_word(
    action: molt_ir::tir::op_kinds_generated::WordOperation,
    input: u64,
) -> Option<u64> {
    use molt_codegen_abi as abi;
    use molt_ir::tir::op_kinds_generated::WordOperation as Op;
    match action {
        Op::ReadInt if !abi::is_int_bits(input) => return None,
        Op::ReadBool if !abi::is_bool_bits(input) => return None,
        Op::ReadFloat | Op::FloatSqrt if !abi::is_float_bits(input) => return None,
        Op::BoxInt if !abi::fits_inline_int(input as i64) => return None,
        Op::None => return None,
        _ => {}
    }
    Some(
        match generate_word(&mut abi::boxed_word::Evaluate, action, input) {
            WordResult::Predicate(bit) => abi::box_bool_bits(i64::from(bit)) as u64,
            WordResult::Integer(raw) => abi::box_int_bits(raw as i64) as u64,
            WordResult::Boxed(bits) | WordResult::FloatBits(bits) => bits,
            WordResult::IntToFloat(raw) => abi::box_float_bits((raw as i64) as f64) as u64,
            WordResult::FloatSqrt(bits) => abi::box_float_bits(f64::from_bits(bits).sqrt()) as u64,
        },
    )
}
