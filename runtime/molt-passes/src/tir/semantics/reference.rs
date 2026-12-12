//! Execution exists only in the libtest image. A refusal is never an outcome:
//! two unsupported executions, even identical ones, cannot validate a rewrite.

use super::{ConstVal as Value, evaluate_builtin_call, evaluate_op, literal, truth};
use crate::tir::op_kinds_generated::{
    ALL_OPCODES, SccpConstantSeedRule, opcode_canonical_kind_table,
    opcode_sccp_constant_seed_rule_table,
};
use crate::tir::pass_manager::{build_default_pipeline, lower_observed};
use crate::tir::passes::fast_path_expansion::guarded_targets;
use crate::tir::serialize::{parse_function_text, print_function_text};
use crate::tir::{IntRange, OpCode, TargetInfo, Terminator, TirFunction, TirOp, TirType, ValueId};
use molt_ir::deterministic_hash::HashMap;
use molt_ir::runtime_fn_generated::{RuntimeFn, numeric_runtime_fn};

/// Only verified bodies may enter the stepper. The borrow freezes the body
/// for every case in this execution batch, and expires at the next mutation.
struct Verified<'a>(&'a TirFunction);

impl<'a> Verified<'a> {
    fn new(body: &'a TirFunction) -> Result<Self, String> {
        crate::tir::verify::verify_function(body).map_err(|e| format!("{e:?}"))?;
        crate::tir::verify_exception_regions(body).map_err(|e| format!("{e:?}"))?;
        Ok(Self(body))
    }

    fn run(&self, inputs: &[Value], mut fuel: usize) -> Result<Vec<Value>, String> {
        let body = self.0;
        let mut values = HashMap::default();
        let mut next = body.entry_block;
        let mut incoming = inputs.to_vec();
        loop {
            let block = body.block(next);
            fuel = fuel
                .checked_sub(1 + block.ops.len())
                .ok_or_else(|| format!("fuel exhausted at {next:?}"))?;
            if incoming.len() != block.args.len() {
                return Err(format!("argument count at {next:?}"));
            }
            for (arg, value) in block.args.iter().zip(incoming) {
                values.insert(arg.id, value);
            }
            for (index, op) in block.ops.iter().enumerate() {
                let args = read(&values, &op.operands)?;
                let results = step(body, op, &args).ok_or_else(|| {
                    format!(
                        "unsupported {:?} {:?} at {next:?}/{index} {:?}, operands {args:?}",
                        op.opcode, op.runtime, op.source_span
                    )
                })?;
                if results.len() != op.results.len() {
                    return Err(format!("invalid result count at {next:?}/{index}"));
                }
                values.extend(op.results.iter().copied().zip(results));
            }
            let (target, args) = match &block.terminator {
                Terminator::Return { values: ids } => return read(&values, ids),
                Terminator::Branch { target, args } => (*target, args),
                Terminator::CondBranch {
                    cond,
                    then_block,
                    then_args,
                    else_block,
                    else_args,
                } => {
                    if values
                        .get(cond)
                        .and_then(truth)
                        .ok_or("indeterminate predicate")?
                    {
                        (*then_block, then_args)
                    } else {
                        (*else_block, else_args)
                    }
                }
                Terminator::Switch {
                    value,
                    cases,
                    default,
                    default_args,
                } => {
                    let Some(Value::Int(key)) = values.get(value) else {
                        return Err(format!("non-integer switch at {next:?}"));
                    };
                    cases
                        .iter()
                        .find(|(k, _, _)| k == key)
                        .map_or((*default, default_args), |(_, dest, args)| (*dest, args))
                }
                Terminator::StateDispatch { .. } | Terminator::Unwind | Terminator::Unreachable => {
                    return Err(format!(
                        "unsupported exit at {next:?}: {:?}",
                        block.terminator
                    ));
                }
            };
            // Read the whole tuple before rebinding any loop argument.
            incoming = read(&values, args)?;
            next = target;
        }
    }
}

fn read(values: &HashMap<ValueId, Value>, ids: &[ValueId]) -> Result<Vec<Value>, String> {
    ids.iter()
        .map(|id| {
            values
                .get(id)
                .cloned()
                .ok_or_else(|| format!("unbound {id}"))
        })
        .collect()
}

fn inline(value: &Value) -> bool {
    matches!(value, Value::Int(x) if (IntRange::INLINE.lo..=IntRange::INLINE.hi).contains(x))
}

/// Runtime calls retain the *actual* callee. Never use the opcode that the
/// expansion was supposed to lower as evidence for the emitted call.
fn numeric_entry(runtime: RuntimeFn) -> Option<OpCode> {
    ALL_OPCODES.iter().copied().find(|&code| {
        opcode_canonical_kind_table(code).and_then(numeric_runtime_fn) == Some(runtime)
    })
}

fn step(body: &TirFunction, op: &TirOp, args: &[Value]) -> Option<Vec<Value>> {
    use OpCode::*;
    use Value::{Bool as Bit, Float, Int};
    let seed = opcode_sccp_constant_seed_rule_table(op.opcode);
    if seed != SccpConstantSeedRule::None {
        return literal(op, seed).map(|value| vec![value]);
    }
    if let Some(plain) = op.opcode.checked_operation() {
        let [Int(a), Int(b)] = args else { return None };
        let (low, overflow) = plain.arithmetic()?.checked(*a, *b);
        return Some(vec![Int(low), Bit(overflow)]);
    }

    let code = if op.opcode == CallRuntime {
        numeric_entry(op.runtime?)?
    } else {
        op.opcode
    };
    let result = match (code, args) {
        (Copy, [value]) if op.is_plain_value_copy() => value.clone(),
        (BoxVal, [value]) => value.clone(),
        (IsInlineInt, [v]) => Bit(inline(v)),
        (IsBoolWord, [v]) => Bit(matches!(v, Bit(_))),
        (IsFloatWord, [v]) => Bit(matches!(v, Float(_))),
        (BoxInlineInt | UnboxInlineInt, [v]) if inline(v) => v.clone(),
        (UnboxFloatWord, [v @ Float(_)]) | (UnboxBoolWord, [v @ Bit(_)]) => v.clone(),
        (IntToFloat, [Int(n)]) => Float(*n as f64),
        (FloatSqrt, [Float(n)]) if *n >= 0.0 => Float(n.sqrt()),
        (Pos, [v @ (Int(_) | Float(_))]) => v.clone(),
        (BitNot, [Int(n)]) => Int(!n),
        (BitAnd, [Int(a), Int(b)]) => Int(a & b),
        (BitOr, [Int(a), Int(b)]) => Int(a | b),
        (BitXor, [Int(a), Int(b)]) => Int(a ^ b),
        (Shr, [Int(n), Int(count)]) if *count >= 0 => Int(n >> (*count).min(63)),
        (Shl, [Int(n), Int(count)]) if (0..64).contains(count) => {
            Int(i64::try_from(i128::from(*n) << count).ok()?)
        }
        (CallBuiltin, _) => {
            evaluate_builtin_call(op, body.names(), &args.iter().map(Some).collect::<Vec<_>>())?
        }
        _ => scalar(code, args)?,
    };
    Some(vec![result])
}

fn scalar(code: OpCode, args: &[Value]) -> Option<Value> {
    use Value::{Bool, Float, Int};
    let code = code.arithmetic().map_or(code, OpCode::from);
    // Numeric promotion is valid for arithmetic, never for identity or
    // bitwise boolean operations. A mixed comparison beyond the exact window
    // needs the runtime's integer/float comparison protocol.
    let numeric = code.arithmetic().is_some()
        || matches!(
            code,
            OpCode::Div
                | OpCode::Eq
                | OpCode::Ne
                | OpCode::Lt
                | OpCode::Le
                | OpCode::Gt
                | OpCode::Ge
        );
    if numeric && let [left, right] = args {
        let promote = |v: &Value| match v {
            Bool(b) => Int(i64::from(*b)),
            _ => v.clone(),
        };
        let mut pair = [promote(left), promote(right)];
        if pair.iter().any(|v| matches!(v, Float(_))) {
            for v in &mut pair {
                if let Int(n) = v {
                    if code.arithmetic().is_none() && (*n as f64) as i128 != i128::from(*n) {
                        return None;
                    }
                    *v = Float(*n as f64);
                }
            }
        }
        return evaluate_op(code, &[Some(&pair[0]), Some(&pair[1])]);
    }
    evaluate_op(code, &args.iter().map(Some).collect::<Vec<_>>())
}

/// Check every pass in order against one immutable observation. Stops at the
/// first bad intermediate even when a later pass would repair it.
fn validate(body: &mut TirFunction, inputs: &[Vec<Value>], target: TargetInfo) -> Vec<Vec<Value>> {
    assert!(!inputs.is_empty());
    let execute = |func: &TirFunction, phase: &str| {
        let verified = Verified::new(func).unwrap_or_else(|e| panic!("{phase}: {e}"));
        inputs
            .iter()
            .map(|args| {
                verified
                    .run(args, 4096)
                    .unwrap_or_else(|e| panic!("{phase} {args:?}: {e}"))
            })
            .collect::<Vec<_>>()
    };
    let baseline = execute(body, "input");
    let check = |phase: &'static str, func: &TirFunction| {
        let observed = execute(func, phase);
        for ((expected, actual), args) in baseline.iter().zip(observed).zip(inputs) {
            assert_eq!(*expected, actual, "{phase} {args:?} in {}", func.name);
        }
    };
    let env = Default::default();
    build_default_pipeline(target.clone()).run_inner_with_options(&env, body, false, false, check);
    let targets = guarded_targets(body, None, &Default::default());
    lower_observed(&env, body, &target, &targets, check);
    check("late exit", body);
    baseline
}

/// An editable pass regression: deleting the sign of zero is invisible to
/// numeric equality, but changes the result's IEEE representation.
#[test]
fn text_sccp_preserves_negative_zero() {
    let text = r#"{
      "name":"negative_zero","callee_symbols":[],"return_abi":"value",
      "execution_context":"none","param_names":[],"param_types":[],"exact_param_types":[],
      "return_type":"F64","entry_block":0,"next_value":2,"next_block":1,
      "blocks":[[0,{"id":0,"args":[],"ops":[
        {"dialect":"Molt","opcode":"ConstFloat","payload":{"FloatBits":0},
         "operands":[],"results":[0]},
        {"dialect":"Molt","opcode":"Neg","operands":[0],"results":[1]}
      ],"terminator":{"Return":{"values":[1]}}}]],
      "value_types":[[0,"F64"],[1,"F64"]],"has_exception_handling":false,
      "label_id_map":[],"loop_roles":[],"loop_pairs":[],"loop_break_kinds":[],"loop_cond_blocks":[]
    }"#;
    let mut body = parse_function_text(text, &|_| None).unwrap();
    let input = [vec![]];
    let before = validate(&mut body, &input, TargetInfo::native_release_fast());
    assert_eq!(before, [vec![Value::Float(-0.0)]]);
    assert!(
        !body
            .blocks()
            .flat_map(|b| &b.ops)
            .any(|op| op.opcode == OpCode::Neg)
    );
    let block = body.block_mut(body.entry_block);
    let Terminator::Return { values } = &block.terminator else {
        panic!("lost return")
    };
    let producer = block
        .ops
        .iter_mut()
        .find(|op| op.results.contains(&values[0]))
        .unwrap();
    producer.payload = crate::tir::ops::OpPayload::float(0.0);
    let bad = Verified::new(&body).unwrap().run(&[], 100).unwrap();
    assert_ne!(bad, before[0], "wrong sign survived the oracle");
    assert!(
        parse_function_text(
            &text.replace("[0],\"results\":[1]", "[2],\"results\":[1]"),
            &|_| None
        )
        .is_err()
    );
    assert!(Verified::new(&body).unwrap().run(&[], 0).is_err());
}

fn python_literal(value: &Value) -> String {
    match value {
        Value::Int(x) => x.to_string(),
        Value::Float(x) if x.is_finite() => format!("{x:?}"),
        Value::Bool(true) => "True".into(),
        Value::Bool(false) => "False".into(),
        _ => panic!("generator left its scalar domain: {value:?}"),
    }
}

/// Each generated program is already one expression. Enumerate operands by
/// increasing complexity so the first failed assertion is the least witness
/// in this finite grammar. The CPython consumer executes the source directly.
#[test]
fn generated_scalar_translation() {
    use OpCode::*;
    use Value::{Float, Int};
    let start = std::time::Instant::now();
    let small = [Int(0), Int(1), Int(-1), Int(2), Int(-3), Int(7)];
    let full = [
        Int(IntRange::INLINE.hi),
        Int(IntRange::INLINE.lo),
        Int(IntRange::INLINE.hi + 1),
    ];
    let floats = [Float(0.0), Float(-0.0), Float(0.5), Float(-1.5)];
    let mut total = 0;
    let mut late = 0;
    let table = molt_ir::FunctionTable::default();
    for (code, symbol) in [
        (Add, "+"),
        (Sub, "-"),
        (Mul, "*"),
        (Div, "/"),
        (FloorDiv, "//"),
        (Mod, "%"),
        (Eq, "=="),
        (Ne, "!="),
        (Lt, "<"),
        (Le, "<="),
        (Gt, ">"),
        (Ge, ">="),
        (BitAnd, "&"),
        (BitOr, "|"),
        (BitXor, "^"),
        (Shl, "<<"),
        (Shr, ">>"),
    ] {
        let mut domain = small.to_vec();
        if !matches!(code, Mul | Shl) {
            domain.extend_from_slice(&full);
        }
        if matches!(code, Add | Sub | Mul | Div | Eq | Ne | Lt | Le | Gt | Ge) {
            domain.extend_from_slice(&floats);
        }
        let mut inputs = Vec::new();
        for a in &domain {
            for b in &domain {
                if matches!(code, Div | FloorDiv | Mod) && !truth(b).unwrap()
                    || matches!(code, Shl | Shr) && matches!(b, Int(n) if *n < 0)
                {
                    continue;
                }
                inputs.push(vec![a.clone(), b.clone()]);
            }
        }
        let mut original = TirFunction::new(
            "binary".into(),
            vec![TirType::DynBox; 2],
            TirType::DynBox,
            molt_ir::FunctionReturnAbi::Value,
        );
        let result = original.fresh_value();
        original.value_types.insert(result, TirType::DynBox);
        let entry = original.block_mut(original.entry_block);
        entry
            .ops
            .push(TirOp::new(code, vec![ValueId(0), ValueId(1)], vec![result]));
        entry.terminator = Terminator::Return {
            values: vec![result],
        };
        let text = print_function_text(&original, &table).unwrap();
        let mut body = parse_function_text(&text, &|_| None).unwrap();
        assert_eq!(print_function_text(&body, &table).unwrap(), text);
        let expected = validate(&mut body, &inputs, TargetInfo::native_release_fast());
        assert!(body.block_count() > 1, "{code:?} did not expand");
        let text = print_function_text(&body, &table).unwrap();
        let replay = parse_function_text(&text, &|_| None).unwrap();
        assert_eq!(print_function_text(&replay, &table).unwrap(), text);
        let verified = Verified::new(&replay).unwrap();
        late += body.blocks().map(|block| block.ops.len()).sum::<usize>();
        for (args, answer) in inputs.iter().zip(expected) {
            assert_eq!(verified.run(args, 4096).unwrap(), answer);
            let left = python_literal(&args[0]);
            let right = python_literal(&args[1]);
            let expected = python_literal(&answer[0]);
            println!(
                "PY> assert repr(({left}) {symbol} ({right})) == repr({expected}), '({left}) {symbol} ({right})'"
            );
            total += 1;
        }
    }
    eprintln!(
        "translated {total} scalar cases, {late} late operations in {:?}",
        start.elapsed()
    );
}
