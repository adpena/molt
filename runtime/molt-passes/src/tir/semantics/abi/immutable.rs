use super::ConstVal as Value;
use molt_ir::tir::ops::OpCode;

pub fn immutable_word(code: OpCode, value: &Value) -> Option<Value> {
    use molt_codegen_abi as abi;
    let action = code.word_operation();
    let bits = match value {
        Value::Int(n) if action.takes_integer() => *n as u64,
        _ if action.takes_integer() => return None,
        Value::Int(n) if abi::fits_inline_int(*n) => abi::box_int_bits(*n) as u64,
        Value::Bool(b) => abi::box_bool_bits(i64::from(*b)) as u64,
        Value::Float(x) => abi::box_float_bits(*x) as u64,
        Value::None => abi::box_none_bits() as u64,
        // A non-immediate has no payload the immutable host can read.
        _ => return action.tests_immediate().then_some(Value::Bool(false)),
    };
    let result = super::concrete::evaluate_word(action, bits)?;
    if abi::is_int_bits(result) {
        Some(Value::Int(abi::unbox_inline_int_bits(result)))
    } else if abi::is_bool_bits(result) {
        Some(Value::Bool(abi::unbox_bool_bits(result) != 0))
    } else {
        abi::is_float_bits(result).then(|| Value::Float(f64::from_bits(result)))
    }
}
