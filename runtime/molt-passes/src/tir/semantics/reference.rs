//! Execution exists only in the libtest image. A refusal is never an outcome:
//! two unsupported executions, even identical ones, cannot validate a rewrite.

use super::{ConstVal as Value, evaluate_builtin_call, evaluate_op, literal, truth};
use crate::BuiltinExc;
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

/// Outcomes are disjoint from inability to execute. An unhandled Python
/// exception is observable even where no numeric result is produced.
#[derive(Debug, PartialEq)]
enum Outcome {
    Return(Vec<Value>),
    Raised(BuiltinExc),
}

fn numeric_fault(code: OpCode, args: &[Value]) -> Option<Outcome> {
    use crate::tir::op_kinds_generated::{
        opcode_requires_i64_shift_count_guard_table, opcode_requires_i64_zero_divisor_guard_table,
    };
    use Value::{Bool, Float, Int};
    match args {
        [
            Int(_) | Float(_) | Bool(_),
            rhs @ (Int(_) | Float(_) | Bool(_)),
        ] if opcode_requires_i64_zero_divisor_guard_table(code) && !truth(rhs)? => {
            Some(Outcome::Raised(BuiltinExc::ZeroDivisionError))
        }
        [Int(_) | Bool(_), Int(n)]
            if opcode_requires_i64_shift_count_guard_table(code) && *n < 0 =>
        {
            Some(Outcome::Raised(BuiltinExc::ValueError))
        }
        _ => None,
    }
}

/// Only verified bodies may enter the stepper. The borrow freezes the body
/// for every case in this execution batch, and expires at the next mutation.
struct Verified<'a>(&'a TirFunction);

impl<'a> Verified<'a> {
    fn new(body: &'a TirFunction) -> Result<Self, String> {
        crate::tir::verify::verify_function(body).map_err(|e| format!("{e:?}"))?;
        crate::tir::verify_exception_regions(body).map_err(|e| format!("{e:?}"))?;
        Ok(Self(body))
    }

    fn run(&self, inputs: &[Value], fuel: usize) -> Result<Outcome, String> {
        self.run_observed(inputs, fuel, |_| {})
    }

    fn run_observed(
        &self,
        inputs: &[Value],
        mut fuel: usize,
        mut observe: impl FnMut(OpCode),
    ) -> Result<Outcome, String> {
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
                let code = if op.opcode == OpCode::CallRuntime {
                    op.runtime.and_then(numeric_entry).ok_or_else(|| {
                        format!("unsupported runtime {:?} at {next:?}/{index}", op.runtime)
                    })?
                } else {
                    op.opcode
                };
                if let Some(fault) = numeric_fault(code, &args) {
                    if body.has_exception_handling || body.has_exception_handlers() {
                        return Err(format!(
                            "unsupported exception continuation at {next:?}/{index}"
                        ));
                    }
                    observe(op.opcode);
                    return Ok(fault);
                }
                let results = step(body, op, code, &args).ok_or_else(|| {
                    format!(
                        "unsupported {:?} {:?} at {next:?}/{index} {:?}, operands {args:?}",
                        op.opcode, op.runtime, op.source_span
                    )
                })?;
                observe(op.opcode);
                if results.len() != op.results.len() {
                    return Err(format!("invalid result count at {next:?}/{index}"));
                }
                values.extend(op.results.iter().copied().zip(results));
            }
            let (target, args) = match &block.terminator {
                Terminator::Return { values: ids } => {
                    return read(&values, ids).map(Outcome::Return);
                }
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
    use std::sync::OnceLock;
    static ENTRIES: OnceLock<HashMap<RuntimeFn, OpCode>> = OnceLock::new();
    ENTRIES
        .get_or_init(|| {
            let mut entries = HashMap::default();
            for &code in ALL_OPCODES {
                if let Some(callee) = opcode_canonical_kind_table(code).and_then(numeric_runtime_fn)
                {
                    assert!(
                        entries.insert(callee, code).is_none(),
                        "ambiguous numeric entry {callee:?}"
                    );
                }
            }
            entries
        })
        .get(&runtime)
        .copied()
}

fn step(body: &TirFunction, op: &TirOp, code: OpCode, args: &[Value]) -> Option<Vec<Value>> {
    use OpCode::*;
    use Value::{Bool as Bit, Float, Int};
    let seed = opcode_sccp_constant_seed_rule_table(op.opcode);
    if seed != SccpConstantSeedRule::None {
        return literal(op, seed).map(|value| vec![value]);
    }
    if let Some(checked) = op.opcode.checked_binary() {
        let [Int(a), Int(b)] = args else { return None };
        let (low, overflow) = crate::tir::op_semantics::Arithmetic::from(checked).checked(*a, *b);
        return Some(vec![Int(low), Bit(overflow)]);
    }

    let result = match (code, args) {
        // Execute the actual runtime's integer correction on a slow arm.
        // A drift in the IR folder is observable on the other side.
        (FloorDiv | Mod, [Int(a), Int(b)]) if op.opcode == CallRuntime => {
            let (q, r) = crate::numeric_error_policy_generated::python_integer_divmod(
                (*a).into(),
                (*b).into(),
            )?;
            Int(i64::try_from(if code == FloorDiv { q } else { r }).ok()?)
        }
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
                | OpCode::FloorDiv
                | OpCode::Mod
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
                    if code.arithmetic().is_none() && !super::ops::exactly_representable_i64(*n) {
                        return None;
                    }
                    *v = Float(*n as f64);
                }
            }
        }
        // SCCP intentionally declines host float divmod. For concrete
        // observations run the runtime's correction including signed zero.
        if matches!(code, OpCode::Mod | OpCode::FloorDiv)
            && let [Float(a), Float(b)] = pair
        {
            let (q, r) = crate::numeric_error_policy_generated::python_float_divmod(a, b)?;
            let value = if code == OpCode::Mod { r } else { q };
            return (!value.is_nan()).then_some(Float(value));
        }
        return evaluate_op(code, &[Some(&pair[0]), Some(&pair[1])]);
    }
    evaluate_op(code, &args.iter().map(Some).collect::<Vec<_>>())
}

/// `return a <op> b` over two parameters of the given types.
pub(in crate::tir) fn binary(opcode: OpCode, params: [TirType; 2]) -> (TirFunction, ValueId) {
    let mut func = TirFunction::new(
        "f".into(),
        params.to_vec(),
        TirType::DynBox,
        molt_ir::FunctionReturnAbi::Value,
    );
    let result = func.fresh_value();
    func.value_types.insert(result, TirType::DynBox);
    let entry = func.entry_block;
    let block = func.block_mut(entry);
    block.ops.push(TirOp::new(
        opcode,
        vec![ValueId(0), ValueId(1)],
        vec![result],
    ));
    block.terminator = Terminator::Return {
        values: vec![result],
    };
    (func, result)
}

/// Compare a single transformation or a whole pipeline against the
/// original answers. Retain only the baseline. Check one case at a time.
pub(in crate::tir) struct Observations<'a> {
    inputs: &'a [Vec<Value>],
    expected: Vec<Outcome>,
    expression: &'a str,
}

impl<'a> Observations<'a> {
    pub(in crate::tir) fn new(
        body: &TirFunction,
        inputs: &'a [Vec<Value>],
        expression: &'a str,
    ) -> Self {
        assert!(!inputs.is_empty());
        let verified = Verified::new(body).unwrap_or_else(|e| panic!("input {expression}: {e}"));
        let expected = inputs
            .iter()
            .map(|args| {
                verified
                    .run(args, 4096)
                    .unwrap_or_else(|e| panic!("input {expression} {args:?}: {e}"))
            })
            .collect();
        Self {
            inputs,
            expected,
            expression,
        }
    }

    pub(in crate::tir) fn check(&self, phase: &str, body: &TirFunction) {
        let expr = self.expression;
        let verified = Verified::new(body).unwrap_or_else(|e| panic!("{phase} {expr}: {e}"));
        for (args, expected) in self.inputs.iter().zip(&self.expected) {
            let observed = verified
                .run(args, 4096)
                .unwrap_or_else(|e| panic!("{phase} {expr} {args:?}: {e}"));
            assert_eq!(
                *expected, observed,
                "{phase} {expr} {args:?} in {}",
                body.name
            );
        }
    }
}

/// Check every pass in order against one immutable observation. Stops at the
/// first bad intermediate even when a later pass would repair it.
fn validate(
    body: &mut TirFunction,
    inputs: &[Vec<Value>],
    target: TargetInfo,
    expression: &str,
) -> Vec<Outcome> {
    let baseline = Observations::new(body, inputs, expression);
    let check = |phase: &'static str, func: &TirFunction| baseline.check(phase, func);
    let env = Default::default();
    build_default_pipeline(target.clone()).run_inner_with_options(&env, body, false, false, check);
    let targets = guarded_targets(body, None, &Default::default());
    lower_observed(&env, body, &target, &targets, check);
    check("late exit", body);
    baseline.expected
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
    let before = validate(&mut body, &input, TargetInfo::native_release_fast(), "-0.0");
    assert_eq!(before, [Outcome::Return(vec![Value::Float(-0.0)])]);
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
    // A stale counter would let the next transformation reuse a live id.
    for counter in [r#""next_value":2"#, r#""next_block":1"#] {
        let stale = text.replace(counter, &format!("{}0", &counter[..counter.len() - 1]));
        assert!(parse_function_text(&stale, &|_| None).is_err());
    }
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

/// Each generated function is one expression. Exhaust the finite grammar
/// in increasing source size. At a given pass and operator the first wrong
/// answer has no shorter operand pair in this domain.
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
    let floats = [Float(0.0), Float(-0.0), Float(0.5), Float(-1.5), Float(0.1)];
    let mut total = 0;
    let mut late = 0;
    let mut reached = molt_ir::deterministic_hash::HashSet::default();
    let table = molt_ir::FunctionTable::default();
    for (index, (code, symbol)) in [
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
    ]
    .into_iter()
    .enumerate()
    {
        let mut domain = small.to_vec();
        if !matches!(code, Mul | Shl) {
            domain.extend_from_slice(&full);
        }
        if matches!(
            code,
            Add | Sub | Mul | Div | FloorDiv | Mod | Eq | Ne | Lt | Le | Gt | Ge
        ) {
            domain.extend_from_slice(&floats);
            domain.extend([Value::Bool(false), Value::Bool(true)]);
        }
        let mut inputs = Vec::new();
        for a in &domain {
            for b in &domain {
                inputs.push(vec![a.clone(), b.clone()]);
            }
        }
        inputs.sort_by_cached_key(|pair| {
            python_literal(&pair[0]).len() + python_literal(&pair[1]).len()
        });
        let (mut original, _) = binary(code, [TirType::DynBox, TirType::DynBox]);
        let text = print_function_text(&original, &table).unwrap();
        let mut body = parse_function_text(&text, &|_| None).unwrap();
        assert_eq!(print_function_text(&body, &table).unwrap(), text);
        // Project and lift before late expansion. The transport has its own
        // vocabulary (including shift aliases). Compare its actual operands,
        // result order and call identity by execution, never by printed names.
        let env = Default::default();
        let simple = crate::FunctionIR {
            module: None,
            return_abi: original.return_abi,
            name: original.name.clone(),
            params: original.param_names.clone(),
            ops: crate::tir::lower_to_simple::lower_to_simple_ir(&env, &original),
            param_types: None,
            source_file: None,
            is_extern: false,
            codegen_partition: false,
            frame_locals_exposed: false,
            entries_resolved: false,
            code_temperature: original.code_temperature,
            execution_kind: original.execution_kind,
            parameter_custody: Vec::new(),
            execution_context: original.execution_context,
        };
        let lifted = crate::tir::lower_from_simple::lower_to_tir(&env, &simple);
        let transport = Verified::new(&lifted).unwrap();
        let expected = validate(
            &mut body,
            &inputs,
            TargetInfo::native_release_fast(),
            symbol,
        );
        let llvm = validate(
            &mut original,
            &inputs,
            TargetInfo::llvm_release_fast(),
            symbol,
        );
        assert_eq!(llvm, expected);
        assert!(
            original.block_count() > 1,
            "{code:?} did not expand on LLVM"
        );
        assert!(body.block_count() > 1, "{code:?} did not expand");
        let text = print_function_text(&body, &table).unwrap();
        let replay = parse_function_text(&text, &|_| None).unwrap();
        assert_eq!(print_function_text(&replay, &table).unwrap(), text);
        let verified = Verified::new(&replay).unwrap();
        late += body.blocks().map(|block| block.ops.len()).sum::<usize>();
        // Execute the same parameterized Python function in CPython and the
        // product. Printing keeps erasure of the assertion observable.
        println!("PY> def binary_{index}(x, y): return x {symbol} y");
        println!("PY> for x, y, want in (");
        for (args, answer) in inputs.iter().zip(expected) {
            assert_eq!(
                verified
                    .run_observed(args, 4096, |code| {
                        reached.insert(code);
                    })
                    .unwrap(),
                answer
            );
            assert_eq!(
                transport.run(args, 4096).unwrap(),
                answer,
                "SimpleIR transport {code:?} {args:?}"
            );
            let left = python_literal(&args[0]);
            let right = python_literal(&args[1]);
            let expected = match answer {
                Outcome::Return(values) => {
                    let [value] = &values[..] else {
                        panic!("expected one result")
                    };
                    python_literal(value)
                }
                Outcome::Raised(kind) => format!("'{}'", kind.name()),
            };
            println!("PY>     ({left}, {right}, {expected}),");
            total += 1;
        }
        println!("PY> ):");
        println!("PY>     try:");
        println!("PY>         result = binary_{index}(x, y)");
        for kind in [BuiltinExc::ZeroDivisionError, BuiltinExc::ValueError] {
            println!("PY>     except {}:", kind.name());
            println!("PY>         result = '{}'", kind.name());
        }
        println!("PY>     print({index}, repr(x), repr(y), repr(result))");
        println!("PY>     assert repr(result) == repr(want), (x, '{symbol}', y, result, want)");
    }
    let exercised = ALL_OPCODES
        .iter()
        .copied()
        .filter(|code| reached.contains(code))
        .collect::<Vec<_>>();
    eprintln!(
        "executed {}/{} distinct late opcodes {exercised:?}",
        exercised.len(),
        ALL_OPCODES.len()
    );
    eprintln!(
        "translated {total} scalar cases, {late} late operations in {:?}",
        start.elapsed()
    );
}
