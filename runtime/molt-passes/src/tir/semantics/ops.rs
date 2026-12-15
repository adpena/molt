use super::{ConstVal, MAX_COMPOUND_ELEMENTS};
use crate::repr::ScalarKind;
use crate::tir::numeric_facts::{py_i64_floordiv, py_i64_mod, python_range_is_non_empty};
use crate::tir::op_kinds_generated::{
    SccpConstantEvalRule, opcode_accepts_shape, opcode_canonical_kind_table,
    opcode_sccp_constant_eval_rule_table,
};
use crate::tir::ops::OpCode;

/// The result carrier is part of the primitive definition. Builders supply
/// integer instructions. Float conversion and reinterpretation are distinct.
pub enum WordResult<W, P> {
    Predicate(P),
    Integer(W),
    Boxed(W),
    FloatBits(W),
    IntToFloat(W),
}

#[inline]
pub fn generate_word<B: molt_codegen_abi::word::WordBuilder>(
    b: &mut B,
    action: crate::tir::op_kinds_generated::WordOperation,
    input: B::Word,
) -> WordResult<B::Word, B::Predicate> {
    use crate::tir::op_kinds_generated::WordOperation as Op;
    use WordResult::*;
    use molt_codegen_abi::boxed_word::{self as word, BoxTag};
    match action {
        Op::TestInt => Predicate(word::generate_has_tag(b, input, BoxTag::Int)),
        Op::TestBool => Predicate(word::generate_has_tag(b, input, BoxTag::Bool)),
        Op::TestFloat => Predicate(word::generate_is_float(b, input)),
        Op::ReadInt => Integer(word::generate_unbox_inline_int(b, input)),
        Op::ReadBool => Predicate(word::generate_unbox_bool(b, input)),
        Op::ReadFloat => FloatBits(input),
        Op::IntToFloat => IntToFloat(input),
        Op::BoxInt => Boxed(word::generate_box_inline_int(b, input)),
        Op::None => unreachable!("missing word operation"),
    }
}

/// Execute the generator with concrete words. Reject a payload read on
/// the wrong arm of a guard before any bits can be mistaken for an object.
#[cfg(any(test, feature = "reference"))]
pub fn evaluate_word(
    action: crate::tir::op_kinds_generated::WordOperation,
    input: u64,
) -> Option<u64> {
    use crate::tir::op_kinds_generated::WordOperation as Op;
    use molt_codegen_abi as abi;
    match action {
        Op::ReadInt if !abi::is_int_bits(input) => return None,
        Op::ReadBool if !abi::is_bool_bits(input) => return None,
        Op::ReadFloat if !abi::is_float_bits(input) => return None,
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
        },
    )
}

/// The exact builtin class of a constant; compound constants have none here.
fn constant_class(value: &ConstVal) -> Option<ScalarKind> {
    match value {
        ConstVal::Int(_) => Some(ScalarKind::Int),
        ConstVal::Float(_) => Some(ScalarKind::Float),
        ConstVal::Bool(_) => Some(ScalarKind::Bool),
        ConstVal::Str(_) => Some(ScalarKind::Str),
        ConstVal::None => Some(ScalarKind::NoneValue),
        ConstVal::Tuple(_) | ConstVal::Range { .. } => None,
    }
}

/// The families whose builtin `==` can return True across classes:
/// `1 == 1.0 == True`. Across families both reflected methods return
/// NotImplemented and `==` falls back to identity.
#[derive(PartialEq, Eq)]
enum EqualityFamily {
    Numeric,
    Str,
    NoneValue,
}

fn equality_family(kind: ScalarKind) -> EqualityFamily {
    match kind {
        ScalarKind::Int | ScalarKind::Bool | ScalarKind::Float => EqualityFamily::Numeric,
        ScalarKind::Str => EqualityFamily::Str,
        ScalarKind::NoneValue => EqualityFamily::NoneValue,
    }
}

/// Identity and equality of two constants that their classes decide.
///
/// Objects of different exact classes are never one object. `None`, `True`
/// and `False` are singletons. Builtin `==` across equality families is
/// False, and `!=` is its negation. Two equal ints or strs may or may not be
/// one object (small-int cache, interning), so their identity is undecided.
fn evaluate_constants_by_class(opcode: OpCode, operands: &[Option<&ConstVal>]) -> Option<ConstVal> {
    let left = operands.first().copied().flatten()?;
    let right = operands.get(1).copied().flatten()?;
    let (left_class, right_class) = (constant_class(left)?, constant_class(right)?);
    let rule = opcode_sccp_constant_eval_rule_table(opcode);
    let decided = match rule {
        SccpConstantEvalRule::Is | SccpConstantEvalRule::IsNot => {
            let same = if left_class != right_class {
                false
            } else if left_class == ScalarKind::NoneValue {
                true
            } else if let (ConstVal::Bool(a), ConstVal::Bool(b)) = (left, right) {
                a == b
            } else {
                return None;
            };
            same != crate::tir::passes::value_identity::canonical_predicate(opcode).1
        }
        SccpConstantEvalRule::Eq | SccpConstantEvalRule::Ne => {
            let equal = if equality_family(left_class) != equality_family(right_class) {
                false
            } else if left_class == ScalarKind::NoneValue {
                true
            } else {
                return None;
            };
            equal == (rule == SccpConstantEvalRule::Eq)
        }
        _ => return None,
    };
    Some(ConstVal::Bool(decided))
}

/// Try to evaluate a binary/unary op on constant operands.
pub(in crate::tir) fn evaluate_op(
    opcode: OpCode,
    operands: &[Option<&ConstVal>],
) -> Option<ConstVal> {
    if !opcode_accepts_shape(opcode, operands.len(), 1) {
        return None;
    }
    match opcode_sccp_constant_eval_rule_table(opcode) {
        SccpConstantEvalRule::Add | SccpConstantEvalRule::Sub | SccpConstantEvalRule::Mul => {
            let arithmetic = opcode.arithmetic()?;
            match arithmetic {
                crate::tir::op_semantics::Arithmetic::Add => {
                    eval_str_concat(operands).or_else(|| eval_tuple_concat(operands))
                }
                crate::tir::op_semantics::Arithmetic::Mul => {
                    eval_str_repeat(operands).or_else(|| eval_tuple_repeat(operands))
                }
                crate::tir::op_semantics::Arithmetic::Sub => None,
            }
            .or_else(|| eval_binary(operands, arithmetic))
        }
        SccpConstantEvalRule::Div => eval_binary_div(operands),
        SccpConstantEvalRule::FloorDiv => eval_binary_floordiv(operands),
        SccpConstantEvalRule::Mod => eval_binary_mod(operands),
        SccpConstantEvalRule::Pow => eval_binary_pow(operands),

        SccpConstantEvalRule::Is | SccpConstantEvalRule::IsNot => {
            evaluate_constants_by_class(opcode, operands)
        }
        SccpConstantEvalRule::Eq
        | SccpConstantEvalRule::Ne
        | SccpConstantEvalRule::Lt
        | SccpConstantEvalRule::Le
        | SccpConstantEvalRule::Gt
        | SccpConstantEvalRule::Ge => {
            let comparison = opcode_canonical_kind_table(opcode)?.rich_comparison()?;
            eval_cmp(operands, comparison).or_else(|| evaluate_constants_by_class(opcode, operands))
        }

        // Unary
        SccpConstantEvalRule::Neg => {
            let a = operands.first().copied().flatten()?;
            match a {
                ConstVal::Int(v) => v.checked_neg().map(ConstVal::Int),
                ConstVal::Float(v) => Some(ConstVal::Float(-v)),
                _ => None,
            }
        }
        SccpConstantEvalRule::Not => {
            let a = operands.first().copied().flatten()?;
            truth(a).map(|value| ConstVal::Bool(!value))
        }
        SccpConstantEvalRule::Bool => {
            truth(operands.first().copied().flatten()?).map(ConstVal::Bool)
        }

        // Only recursively immutable containers belong to the value lattice.
        SccpConstantEvalRule::BuildTuple => eval_build_tuple(operands),

        SccpConstantEvalRule::None => None,
    }
}

/// Truthiness of exact immutable values. This belongs to Bool/Not operations,
/// not a generic callable whose lookup name happens to be "bool".
pub(in crate::tir) fn truth(value: &ConstVal) -> Option<bool> {
    Some(match value {
        ConstVal::Int(value) => *value != 0,
        ConstVal::Float(value) => *value != 0.0,
        ConstVal::Bool(value) => *value,
        ConstVal::Str(value) => !value.is_empty(),
        ConstVal::None => false,
        ConstVal::Tuple(elements) => !elements.is_empty(),
        ConstVal::Range { start, stop, step } => python_range_is_non_empty(*start, *stop, *step)?,
    })
}

/// Fold string concatenation: "a" + "b" → "ab".
fn eval_str_concat(operands: &[Option<&ConstVal>]) -> Option<ConstVal> {
    let a = operands.first().copied().flatten()?;
    let b = operands.get(1).copied().flatten()?;
    match (a, b) {
        (ConstVal::Str(x), ConstVal::Str(y)) => {
            if x.len().checked_add(y.len())? <= MAX_COMPOUND_ELEMENTS {
                Some(ConstVal::Str(format!("{}{}", x, y)))
            } else {
                None
            }
        }
        _ => None,
    }
}

/// Fold immutable tuple concatenation: (1, 2) + (3, 4) → (1, 2, 3, 4).
fn eval_tuple_concat(operands: &[Option<&ConstVal>]) -> Option<ConstVal> {
    let a = operands.first().copied().flatten()?;
    let b = operands.get(1).copied().flatten()?;
    match (a, b) {
        (ConstVal::Tuple(x), ConstVal::Tuple(y)) => {
            let cost = a
                .materialization_cost()?
                .checked_add(b.materialization_cost()?)?
                - 1;
            if cost <= MAX_COMPOUND_ELEMENTS {
                let mut result = x.to_vec();
                result.extend(y.iter().cloned());
                Some(ConstVal::Tuple(result.into()))
            } else {
                None
            }
        }
        _ => None,
    }
}

/// Fold string repeat: "ab" * 3 → "ababab".
fn eval_str_repeat(operands: &[Option<&ConstVal>]) -> Option<ConstVal> {
    let a = operands.first().copied().flatten()?;
    let b = operands.get(1).copied().flatten()?;
    match (a, b) {
        (ConstVal::Str(s), ConstVal::Int(n)) | (ConstVal::Int(n), ConstVal::Str(s)) => {
            if *n <= 0 || s.is_empty() {
                Some(ConstVal::Str(String::new()))
            } else {
                let count = usize::try_from(*n).ok()?;
                let result_len = s.len().checked_mul(count)?;
                if result_len <= MAX_COMPOUND_ELEMENTS {
                    Some(ConstVal::Str(s.repeat(count)))
                } else {
                    None
                }
            }
        }
        _ => None,
    }
}

/// Fold immutable tuple repetition: (1, 2) * 3 → (1, 2, 1, 2, 1, 2).
fn eval_tuple_repeat(operands: &[Option<&ConstVal>]) -> Option<ConstVal> {
    let a = operands.first().copied().flatten()?;
    let b = operands.get(1).copied().flatten()?;
    let (value, tuple, n) = match (a, b) {
        (ConstVal::Tuple(t), ConstVal::Int(n)) => (a, t, *n),
        (ConstVal::Int(n), ConstVal::Tuple(t)) => (b, t, *n),
        _ => return None,
    };
    if n <= 0 || tuple.is_empty() {
        return Some(ConstVal::Tuple(Vec::new().into()));
    }
    let count = usize::try_from(n).ok()?;
    let cost = (value.materialization_cost()? - 1)
        .checked_mul(count)?
        .checked_add(1)?;
    let total = tuple.len().checked_mul(count)?;
    if cost > MAX_COMPOUND_ELEMENTS {
        return None;
    }
    let mut result = Vec::with_capacity(total);
    for _ in 0..count {
        result.extend(tuple.iter().cloned());
    }
    Some(ConstVal::Tuple(result.into()))
}

/// Fold BuildTuple with recursively immutable operands to ConstVal::Tuple.
fn eval_build_tuple(operands: &[Option<&ConstVal>]) -> Option<ConstVal> {
    operands.iter().try_fold(1usize, |cost, operand| {
        let cost = cost.checked_add((*operand)?.materialization_cost()?)?;
        (cost <= MAX_COMPOUND_ELEMENTS).then_some(cost)
    })?;
    let elements: Vec<ConstVal> = operands
        .iter()
        .map(|o| o.map(|v| (*v).clone()))
        .collect::<Option<Vec<_>>>()?;
    Some(ConstVal::Tuple(elements.into()))
}

/// Evaluate a binary arithmetic op on int or float operands.
/// Int operations use checked arithmetic — returns None on overflow
/// (matching Python's BigInt promotion behavior: we can't fold it, so leave it unfoldable).
fn eval_binary(
    operands: &[Option<&ConstVal>],
    arithmetic: crate::tir::op_semantics::Arithmetic,
) -> Option<ConstVal> {
    let a = operands.first().copied().flatten()?;
    let b = operands.get(1).copied().flatten()?;
    match (a, b) {
        (ConstVal::Int(x), ConstVal::Int(y)) => i64::try_from(arithmetic.integer(*x, *y))
            .ok()
            .map(ConstVal::Int),
        (ConstVal::Float(x), ConstVal::Float(y)) => {
            float_arithmetic_result(arithmetic.apply(*x, *y))
        }
        _ => None,
    }
}

fn float_arithmetic_result(value: f64) -> Option<ConstVal> {
    // IEEE arithmetic does not establish a cross-target NaN sign/payload.
    // Keep those computations executable; comparisons and bit-preserving
    // operand selections can still fold without inventing a new NaN value.
    (!value.is_nan()).then_some(ConstVal::Float(value))
}

fn eval_binary_div(operands: &[Option<&ConstVal>]) -> Option<ConstVal> {
    let a = operands.first().copied().flatten()?;
    let b = operands.get(1).copied().flatten()?;
    match (a, b) {
        (ConstVal::Int(x), ConstVal::Int(y))
            if *y != 0 && exactly_representable_i64(*x) && exactly_representable_i64(*y) =>
        {
            // Python rounds the exact integer ratio, not separately rounded
            // operands. Host division is admitted only when both casts are exact.
            Some(ConstVal::Float(*x as f64 / *y as f64))
        }
        (ConstVal::Float(x), ConstVal::Float(y)) if *y != 0.0 => float_arithmetic_result(*x / *y),
        _ => None,
    }
}

pub(super) fn exactly_representable_i64(value: i64) -> bool {
    // Widen the round-trip comparison: an i64 cast would saturate 2^63 back
    // to i64::MAX and incorrectly admit that rounded endpoint.
    (value as f64) as i128 == i128::from(value)
}

fn eval_binary_floordiv(operands: &[Option<&ConstVal>]) -> Option<ConstVal> {
    let a = operands.first().copied().flatten()?;
    let b = operands.get(1).copied().flatten()?;
    match (a, b) {
        (ConstVal::Int(x), ConstVal::Int(y)) => py_i64_floordiv(*x, *y).map(ConstVal::Int),
        // Python float divmod uses a shared quotient/remainder correction;
        // floor(x / y) is not equivalent (for example, 1.0 // 0.1 is 9.0).
        // Preserve float evaluation until a target-semantic primitive exists.
        _ => None,
    }
}

fn eval_binary_mod(operands: &[Option<&ConstVal>]) -> Option<ConstVal> {
    let a = operands.first().copied().flatten()?;
    let b = operands.get(1).copied().flatten()?;
    match (a, b) {
        (ConstVal::Int(x), ConstVal::Int(y)) => py_i64_mod(*x, *y).map(ConstVal::Int),
        // A host remainder plus sign adjustment is not Python float divmod:
        // signed zero and quotient correction require the shared primitive.
        _ => None,
    }
}

fn eval_binary_pow(operands: &[Option<&ConstVal>]) -> Option<ConstVal> {
    let a = operands.first().copied().flatten()?;
    let b = operands.get(1).copied().flatten()?;
    match (a, b) {
        (ConstVal::Int(base), ConstVal::Int(exp)) => {
            if *exp >= 0 && *exp <= 63 {
                // Safe small exponent — use checked pow to avoid overflow panic.
                // A negative exponent (`2 ** -1` → float `0.5`, `0 ** -1` →
                // ZeroDivisionError) is intentionally NOT folded here: it leaves
                // the int domain, so the runtime `Pow` op (which is float- and
                // exception-correct) handles it. `exp == 0` is `1` for any base.
                base.checked_pow(*exp as u32).map(ConstVal::Int)
            } else {
                None
            }
        }
        // Finite host powf output does not prove target rounding, Python's
        // exception behavior, or complex-result selection. Preserve float Pow
        // until a shared target semantic primitive establishes those facts.
        _ => None,
    }
}

/// Evaluate a comparison op.
fn eval_cmp(
    operands: &[Option<&ConstVal>],
    comparison: crate::tir::op_semantics::RichCompareOp,
) -> Option<ConstVal> {
    let [Some(left), Some(right)] = operands else {
        return None;
    };
    let order = match (left, right) {
        (ConstVal::Int(x), ConstVal::Int(y)) => x.partial_cmp(y),
        (ConstVal::Float(x), ConstVal::Float(y)) => x.partial_cmp(y),
        (ConstVal::Bool(x), ConstVal::Bool(y)) => x.partial_cmp(y),
        _ => return None,
    };
    Some(ConstVal::Bool(comparison.test_partial(order)))
}
