#![no_main]
use libfuzzer_sys::fuzz_target;

#[path = "../../../molt-passes/src/tir/semantics/abi/concrete.rs"]
mod concrete;
#[path = "../../../molt-passes/src/tir/semantics/abi/immutable.rs"]
mod immutable;
#[path = "../../../molt-passes/src/tir/semantics/abi/word.rs"]
mod word;

use molt_passes::tir::{ConstVal, check_translation};

use molt_backend::tir::blocks::{BlockId, LoopRole, Terminator, TirBlock};
use molt_backend::tir::function::TirFunction;
use molt_backend::tir::op_kinds_generated::{
    FUZZ_TIR_OPCODE_SHAPES, FuzzTirAttrPayloadRule, opcode_fixed_result_count_table,
};
use molt_backend::tir::ops::{OpPayload, TirOp};
use molt_backend::tir::serialize::{parse_function_text, print_function_text};
use molt_backend::tir::target_info::TargetInfo;
use molt_backend::tir::types::TirType;
use molt_backend::tir::values::TirValue;
use molt_backend::tir::verify::verify_function;
use molt_backend::tir::verify_exception_regions;

// --------------------------------------------------------------------------
// Fuzz target: build random TIR functions from structured fuzz data and run
// the full TIR optimization pipeline.  The goal is to find panics, infinite
// loops, or memory corruption in passes like DCE, SCCP, unboxing, escape
// analysis, strength reduction, and BCE.
// --------------------------------------------------------------------------

const TYPES: &[TirType] = &[
    TirType::I64,
    TirType::F64,
    TirType::Bool,
    TirType::None,
    TirType::DynBox,
];

/// Consume one byte from the front of `data`, advancing the slice.
fn eat(data: &mut &[u8]) -> Option<u8> {
    if data.is_empty() {
        None
    } else {
        let b = data[0];
        *data = &data[1..];
        Some(b)
    }
}

fn populate_fuzz_payload(rule: FuzzTirAttrPayloadRule, data: &mut &[u8]) -> OpPayload {
    match rule {
        FuzzTirAttrPayloadRule::None => OpPayload::None,
        FuzzTirAttrPayloadRule::I64Value => {
            let val = eat(data).unwrap_or(0) as i64 - 128;
            OpPayload::Int(val)
        }
        FuzzTirAttrPayloadRule::F64Value => {
            let byte = eat(data).unwrap_or(0);
            OpPayload::float(f64::from(byte) / 10.0)
        }
        FuzzTirAttrPayloadRule::BoolValue => {
            let b = (eat(data).unwrap_or(0) & 1) != 0;
            OpPayload::Bool(b)
        }
    }
}

/// Build a TirFunction from raw fuzz bytes.  The function will have a
/// configurable number of blocks with random ops and terminators.
fn build_function(data: &mut &[u8]) -> Option<TirFunction> {
    // Number of params: 0..=3
    let num_params = (eat(data)? & 0x03) as usize;
    let mut param_types = Vec::with_capacity(num_params);
    for _ in 0..num_params {
        let ty_idx = (eat(data)? as usize) % TYPES.len();
        param_types.push(TYPES[ty_idx].clone());
    }
    let ret_idx = (eat(data)? as usize) % TYPES.len();
    let return_type = TYPES[ret_idx].clone();

    let mut func = TirFunction::new(
        "fuzz_fn".to_string(),
        param_types,
        return_type.clone(),
        molt_backend::ir::FunctionReturnAbi::Value,
    );

    // Number of extra blocks: 0..=7
    let num_extra_blocks = (eat(data)? & 0x07) as u32;
    let mut block_ids: Vec<BlockId> = vec![func.entry_block];

    for _ in 0..num_extra_blocks {
        let bid = func.fresh_block();

        // 0-2 block args
        let num_args = (eat(data).unwrap_or(0) & 0x03) as usize;
        let mut args = Vec::with_capacity(num_args);
        for _ in 0..num_args {
            let ty_idx = (eat(data).unwrap_or(0) as usize) % TYPES.len();
            let vid = func.fresh_value();
            args.push(TirValue {
                id: vid,
                ty: TYPES[ty_idx].clone(),
            });
        }

        let block = TirBlock {
            id: bid,
            args,
            ops: Vec::new(),
            terminator: Terminator::Unreachable,
        };
        func.insert_block(block);
        block_ids.push(bid);
    }

    // Only block arguments and earlier definitions dominate every local
    // use. Carry other values through the destination's parallel bindings.
    let mut available = Vec::with_capacity(block_ids.len());
    for &bid in &block_ids {
        let mut values: Vec<_> = func.block(bid).args.iter().map(|arg| arg.id).collect();
        let num_ops = (eat(data).unwrap_or(0) & 0x0F) as usize; // 0..=15
        let mut ops = Vec::with_capacity(num_ops);

        for _ in 0..num_ops {
            let op_idx = (eat(data).unwrap_or(0) as usize) % FUZZ_TIR_OPCODE_SHAPES.len();
            let shape = FUZZ_TIR_OPCODE_SHAPES[op_idx];
            let opcode = shape.opcode;
            let num_operands = shape.operands;

            if num_operands != 0 && values.is_empty() {
                continue;
            }
            let mut operands = Vec::with_capacity(num_operands);
            for _ in 0..num_operands {
                let idx = (eat(data).unwrap_or(0) as usize) % values.len();
                operands.push(values[idx]);
            }

            let result_count = opcode_fixed_result_count_table(opcode)
                .expect("fuzz TIR opcode palette must contain fixed-result opcodes");
            let mut results = Vec::with_capacity(result_count);
            for _ in 0..result_count {
                let vid = func.fresh_value();
                values.push(vid);
                results.push(vid);
            }

            let payload = populate_fuzz_payload(shape.attr_payload, data);

            ops.push(TirOp::new(opcode, operands, results).with_payload(payload));
        }

        func.block_mut(bid).ops = ops;
        available.push(values);
    }

    // In the structured variant, entry reaches a header with a real exit
    // and a latch. Never label unrelated random blocks as loop boundaries.
    let structured = block_ids.len() >= 4 && eat(data).unwrap_or(0) & 1 != 0;
    if structured {
        func.loop_roles.insert(block_ids[1], LoopRole::LoopHeader);
        func.loop_roles.insert(block_ids[3], LoopRole::LoopEnd);
    }
    for (i, &bid) in block_ids.iter().enumerate() {
        let values = &available[i];
        let bits = eat(data).unwrap_or(0) as usize;
        let mut edge = |target: BlockId| {
            func.block(target)
                .args
                .iter()
                .map(|_| {
                    let choice = usize::from(eat(data).unwrap_or(0));
                    values.get(choice.checked_rem(values.len())?).copied()
                })
                .collect::<Option<Vec<_>>>()
        };
        let terminator = if structured && (i == 0 || i == 2) {
            let target = block_ids[1];
            Terminator::Branch {
                target,
                args: edge(target)?,
            }
        } else if structured && i == 1 {
            let then_block = block_ids[2];
            let else_block = block_ids[3];
            Terminator::CondBranch {
                cond: *values.get((bits >> 2).checked_rem(values.len())?)?,
                then_block,
                then_args: edge(then_block)?,
                else_block,
                else_args: edge(else_block)?,
            }
        } else if i == 0 && block_ids.len() > 1 && bits & 1 != 0 {
            let target = block_ids[1 + (bits >> 1) % (block_ids.len() - 1)];
            Terminator::Branch {
                target,
                args: edge(target)?,
            }
        } else if !structured && i > 0 && bits & 2 != 0 && !values.is_empty() {
            let then_block = block_ids[(bits >> 4) % block_ids.len()];
            let else_block = block_ids[0];
            Terminator::CondBranch {
                cond: values[(bits >> 2) % values.len()],
                then_block,
                then_args: edge(then_block)?,
                else_block,
                else_args: edge(else_block)?,
            }
        } else {
            // Keep the computed value live across the optimization pipeline.
            let result = if values.is_empty() {
                let result = func.fresh_value();
                func.block_mut(bid).ops.push(TirOp::const_int(0, result));
                result
            } else {
                values[(bits >> 2) % values.len()]
            };
            Terminator::Return {
                values: vec![result],
            }
        };
        func.block_mut(bid).terminator = terminator;
    }

    Some(func)
}

// The fuzz engine counts every byte buffer, including ones the verifier
// rejects. Report the semantic denominator separately. Each process stops
// on its first counterexample; reproductions are not new disagreements.
struct Progress {
    started: Option<std::time::Instant>,
    inputs: u64,
    admitted: u64,
    compared: u64,
}

thread_local! {
    static PROGRESS: std::cell::RefCell<Progress> = const {
        std::cell::RefCell::new(Progress {started:None,inputs:0,admitted:0,compared:0})
    };
}

impl Progress {
    fn begin(&mut self) {
        self.started.get_or_insert_with(std::time::Instant::now);
        self.inputs += 1;
    }

    fn record(&mut self, compared: bool, difference: bool) {
        self.admitted += 1;
        self.compared += u64::from(compared);
        if difference || self.admitted.is_power_of_two() {
            let elapsed = self.started.unwrap().elapsed().as_secs_f64();
            if elapsed > 0.0 {
                let per_hour = 3600.0 / elapsed;
                let distinct = u64::from(difference);
                eprintln!(
                    "TIR {} inputs, {} admitted, {} compared in {elapsed:.6}s ({:.2} comparisons/hour), {distinct} unique disagreements ({:.2}/hour)",
                    self.inputs,
                    self.admitted,
                    self.compared,
                    self.compared as f64 * per_hour,
                    distinct as f64 * per_hour
                );
            }
        }
    }
}

fuzz_target!(|data: &[u8]| {
    PROGRESS.with_borrow_mut(Progress::begin);
    // The same target accepts a saved text witness for direct replay.
    // Other bytes generate a graph and exercise its editable representation.
    let table = molt_ir::FunctionTable::default();
    let original = if let Ok(text) = std::str::from_utf8(data)
        && text.trim_start().starts_with('{')
    {
        let Ok(func) = parse_function_text(text, &|_| None) else {
            return;
        };
        func
    } else {
        let mut cursor = data;
        let Some(func) = build_function(&mut cursor) else {
            return;
        };
        if verify_function(&func).is_err() {
            return;
        }
        func
    };
    if verify_exception_regions(&original).is_err() {
        return;
    }
    let text = print_function_text(&original, &table).unwrap();
    let mut decoded = parse_function_text(&text, &|_| None)
        .unwrap_or_else(|err| panic!("TIR text round trip failed: {err}\n{text}"));
    assert_eq!(print_function_text(&decoded, &table).unwrap(), text);
    verify_exception_regions(&decoded).expect("TIR text changed exception regions");
    let result = check_translation(
        &original,
        &mut decoded,
        &TargetInfo::native_release_fast(),
        data,
        immutable::immutable_word,
        || PROGRESS.with_borrow_mut(|progress| progress.record(true, true)),
    );
    PROGRESS.with_borrow_mut(|progress| progress.record(result.is_ok(), false));
});
