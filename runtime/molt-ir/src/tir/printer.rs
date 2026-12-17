//! Human-readable TIR dump in MLIR-like syntax.
//!
//! Enable with `TIR_DUMP=1` environment variable. This is a diagnostic tool —
//! correctness and readability matter more than performance.

use super::blocks::{BlockId, Terminator, TirBlock};
use super::function::{TirFunction, TirModule};
use super::names::TirNameInterner;
use super::ops::{Dialect, TirOp};
use super::types::{FuncSignature, TirType};

// ---------------------------------------------------------------------------
// Public API
// ---------------------------------------------------------------------------

/// Print a TirModule in MLIR-like syntax.
pub fn print_module(module: &TirModule) -> String {
    let mut out = String::new();
    out.push_str(&format!("module @{} {{\n", module.name));
    for func in &module.functions {
        let func_str = print_function(func);
        // Indent each line of the function by 2 spaces.
        for line in func_str.lines() {
            out.push_str("  ");
            out.push_str(line);
            out.push('\n');
        }
    }
    out.push('}');
    out
}

/// Print a TirFunction in MLIR-like syntax.
pub fn print_function(func: &TirFunction) -> String {
    let mut out = String::new();

    // Build param list from entry block arguments.
    let entry = func.blocks.get(&func.entry_block);
    let params = if let Some(entry_block) = entry {
        entry_block
            .args
            .iter()
            .map(|arg| format!("{}: {}", arg.id, print_type(&arg.ty)))
            .collect::<Vec<_>>()
            .join(", ")
    } else {
        // Fall back to param_types if no entry block (shouldn't happen in valid IR).
        func.param_types
            .iter()
            .enumerate()
            .map(|(i, ty)| format!("%{i}: {}", print_type(ty)))
            .collect::<Vec<_>>()
            .join(", ")
    };

    let ret = print_type(&func.return_type);
    out.push_str(&format!("func @{}({}) -> {} {{\n", func.name, params, ret));

    // Print blocks in a deterministic order: entry first, then by BlockId.
    let mut block_ids: Vec<BlockId> = func.blocks.keys().copied().collect();
    block_ids.sort_by_key(|b| {
        if *b == func.entry_block {
            u32::MIN
        } else {
            b.0
        }
    });

    for bid in block_ids {
        if let Some(block) = func.blocks.get(&bid) {
            out.push_str(&print_block(block, func.names()));
        }
    }
    for decline in func.declines.as_slice() {
        out.push_str(&format!("  {}\n", print_decline(decline)));
    }

    out.push('}');
    out
}

/// Print a single basic block.
/// One decline line: `decline <reader> @<site> [callee] <reason>`.
fn print_decline(decline: &super::decline::Decline) -> String {
    use super::decline::Decline;
    let site = |site: super::decline::DeclineSite| match site {
        super::decline::DeclineSite::Source(key) => {
            let part = |field: Option<u32>| {
                field.map_or_else(|| "?".to_owned(), |value| value.to_string())
            };
            format!(
                "{}:{}-{}:{}{}",
                key.line,
                part(key.col),
                part(key.end_line),
                part(key.end_col),
                key.kind.map_or_else(String::new, |kind| format!(" {kind}"))
            )
        }
        super::decline::DeclineSite::FunctionDeclaration => "function".to_owned(),
    };
    match decline {
        Decline::Bind(bind) => format!(
            "decline bind @{} callee={} {:?}",
            site(bind.site),
            bind.callee.name(),
            bind.reason
        ),
        Decline::CheckedIntLoop {
            site: origin,
            header,
            reason,
        } => {
            format!(
                "decline checked_int_loop ^{header} @{} {reason:?}",
                site(*origin)
            )
        }
        Decline::RangeLoop(range) => {
            format!(
                "decline range_loop @{} {:?}",
                site(range.site),
                range.reason
            )
        }
    }
}

fn print_block(block: &TirBlock, names: &TirNameInterner) -> String {
    let mut out = String::new();

    // Block header: ^bb<id>(<args>):
    if block.args.is_empty() {
        out.push_str(&format!("  ^{}:\n", block.id));
    } else {
        let args = block
            .args
            .iter()
            .map(|arg| format!("{}: {}", arg.id, print_type(&arg.ty)))
            .collect::<Vec<_>>()
            .join(", ");
        out.push_str(&format!("  ^{}({}):\n", block.id, args));
    }

    // Ops.
    for op in &block.ops {
        out.push_str(&format!("    {}\n", print_op(op, names)));
    }

    // Terminator.
    out.push_str(&format!("    {}\n", print_terminator(&block.terminator)));

    out
}

/// Print a single TirOp.
fn print_op(op: &TirOp, names: &TirNameInterner) -> String {
    let dialect_prefix = print_dialect(op.dialect);
    let opcode_name = op.opcode.definition().mnemonic;

    // Results.
    let results_str = if op.results.is_empty() {
        String::new()
    } else {
        let r = op
            .results
            .iter()
            .map(|v| format!("{v}"))
            .collect::<Vec<_>>()
            .join(", ");
        format!("{r} = ")
    };

    // Operands.
    let operands_str = op
        .operands
        .iter()
        .map(|v| format!("{v}"))
        .collect::<Vec<_>>()
        .join(", ");

    let attrs_str = if op.flags().is_empty() {
        String::new()
    } else {
        format!(" flags={:?}", op.flags())
    };
    let attrs_str = match op.argument_custody() {
        Some(custody) => format!(" argument_custody={custody:?}{attrs_str}"),
        None => attrs_str,
    };
    let attrs_str = match &op.exact_result {
        Some(proof) => format!(" exact_result={proof:?}{attrs_str}"),
        None => attrs_str,
    };
    let attrs_str = match &op.routing {
        Some(routing) => format!(" routing={routing:?}{attrs_str}"),
        None => attrs_str,
    };
    let attrs_str = match &op.exception_frame {
        Some(metadata) => format!(" exception_frame={metadata:?}{attrs_str}"),
        None => attrs_str,
    };
    let attrs_str = match op.simple_ir_out_spelling(names) {
        Some(out) => format!(" wire_out={out:?}{attrs_str}"),
        None => attrs_str,
    };
    let attrs_str = if op.simple_ir_result_names().is_empty() {
        attrs_str
    } else {
        let results: Vec<_> = op
            .simple_ir_result_names()
            .iter()
            .map(|name| name.map(|name| names.resolve(name)))
            .collect();
        format!(" wire_results={results:?}{attrs_str}")
    };
    let attrs_str = match op.name(names) {
        Some(name) => format!(" name={name:?}{attrs_str}"),
        None => attrs_str,
    };
    let attrs_str = match &op.definition_facts {
        Some(facts) => format!(" definition_facts={facts:?}{attrs_str}"),
        None => attrs_str,
    };
    let attrs_str = match op.origin {
        Some(origin) => format!(" origin={origin}{attrs_str}"),
        None => attrs_str,
    };
    let attrs_str = match op.runtime {
        Some(runtime) => format!(" runtime={}{attrs_str}", runtime.symbol()),
        None => attrs_str,
    };
    let attrs_str = if op.payload.is_none() {
        attrs_str
    } else {
        format!(" {}{attrs_str}", op.payload)
    };

    // Source span.
    let span_str = if let Some((lo, hi)) = op.source_span {
        format!(" // span:{lo}..{hi}")
    } else {
        String::new()
    };

    if operands_str.is_empty() {
        format!(
            "{}{}.{}{}{}",
            results_str, dialect_prefix, opcode_name, attrs_str, span_str
        )
    } else {
        format!(
            "{}{}.{} {}{}{}",
            results_str, dialect_prefix, opcode_name, operands_str, attrs_str, span_str
        )
    }
}

// ---------------------------------------------------------------------------
// Formatting helpers
// ---------------------------------------------------------------------------

/// Format a TirType as a string.
pub fn print_type(ty: &TirType) -> String {
    match ty {
        TirType::I64 => "i64".to_string(),
        TirType::F64 => "f64".to_string(),
        TirType::Bool => "bool".to_string(),
        TirType::None => "none".to_string(),
        TirType::Str => "str".to_string(),
        TirType::Bytes => "bytes".to_string(),
        TirType::List(inner) => format!("list<{}>", print_type(inner)),
        TirType::Dict(k, v) => format!("dict<{}, {}>", print_type(k), print_type(v)),
        TirType::Set(inner) => format!("set<{}>", print_type(inner)),
        TirType::Tuple(None) => "tuple<...>".to_string(),
        TirType::Tuple(Some(elems)) => {
            let inner = elems.iter().map(print_type).collect::<Vec<_>>().join(", ");
            format!("tuple<{}>", inner)
        }
        TirType::Iterator(inner) => format!("iterator<{}>", print_type(inner)),
        TirType::Box(inner) => format!("box<{}>", print_type(inner)),
        TirType::DynBox => "dynbox".to_string(),
        TirType::Class(class) => format!("class<{:016x}>", class.0),
        TirType::Func(sig) => print_func_signature(sig),
        TirType::BigInt => "bigint".to_string(),
        TirType::Ptr(inner) => format!("ptr<{}>", print_type(inner)),
        TirType::Union(members) => {
            let inner = members
                .iter()
                .map(print_type)
                .collect::<Vec<_>>()
                .join(" | ");
            format!("({})", inner)
        }
        TirType::Never => "never".to_string(),
    }
}

fn print_func_signature(sig: &FuncSignature) -> String {
    let params = sig
        .params
        .iter()
        .map(print_type)
        .collect::<Vec<_>>()
        .join(", ");
    format!("func({}) -> {}", params, print_type(&sig.return_type))
}

/// Return the dialect namespace prefix for an op (e.g. "molt", "scf").
pub fn print_dialect(dialect: Dialect) -> &'static str {
    match dialect {
        Dialect::Molt => "molt",
        Dialect::Scf => "scf",
        Dialect::Gpu => "gpu",
        Dialect::Par => "par",
        Dialect::Simd => "simd",
    }
}

/// Format a block terminator.
pub fn print_terminator(term: &Terminator) -> String {
    match term {
        Terminator::Return { values } => {
            if values.is_empty() {
                "return".to_string()
            } else {
                let vals = values
                    .iter()
                    .map(|v| format!("{v}"))
                    .collect::<Vec<_>>()
                    .join(", ");
                format!("return {}", vals)
            }
        }
        Terminator::Branch { target, args } => {
            if args.is_empty() {
                format!("br ^{}", target)
            } else {
                let arg_str = args
                    .iter()
                    .map(|v| format!("{v}"))
                    .collect::<Vec<_>>()
                    .join(", ");
                format!("br ^{}({})", target, arg_str)
            }
        }
        Terminator::CondBranch {
            cond,
            then_block,
            then_args,
            else_block,
            else_args,
        } => {
            let then_arg_str = if then_args.is_empty() {
                String::new()
            } else {
                let s = then_args
                    .iter()
                    .map(|v| format!("{v}"))
                    .collect::<Vec<_>>()
                    .join(", ");
                format!("({})", s)
            };
            let else_arg_str = if else_args.is_empty() {
                String::new()
            } else {
                let s = else_args
                    .iter()
                    .map(|v| format!("{v}"))
                    .collect::<Vec<_>>()
                    .join(", ");
                format!("({})", s)
            };
            format!(
                "cond_br {}, ^{}{}, ^{}{}",
                cond, then_block, then_arg_str, else_block, else_arg_str
            )
        }
        Terminator::Switch {
            value,
            cases,
            default,
            default_args,
        } => {
            let mut parts = vec![format!("switch {}", value)];
            for (case_val, target, args) in cases {
                let arg_str = if args.is_empty() {
                    String::new()
                } else {
                    let s = args
                        .iter()
                        .map(|v| format!("{v}"))
                        .collect::<Vec<_>>()
                        .join(", ");
                    format!("({})", s)
                };
                parts.push(format!("  case {}: ^{}{}", case_val, target, arg_str));
            }
            let default_arg_str = if default_args.is_empty() {
                String::new()
            } else {
                let s = default_args
                    .iter()
                    .map(|v| format!("{v}"))
                    .collect::<Vec<_>>()
                    .join(", ");
                format!("({})", s)
            };
            parts.push(format!("  default: ^{}{}", default, default_arg_str));
            parts.join("\n")
        }
        Terminator::StateDispatch {
            cases,
            default,
            default_args,
        } => {
            let mut parts = vec!["state_dispatch".to_string()];
            for (state_id, target, args) in cases {
                let arg_str = if args.is_empty() {
                    String::new()
                } else {
                    let s = args
                        .iter()
                        .map(|v| format!("{v}"))
                        .collect::<Vec<_>>()
                        .join(", ");
                    format!("({})", s)
                };
                parts.push(format!("  state {}: ^{}{}", state_id, target, arg_str));
            }
            let default_arg_str = if default_args.is_empty() {
                String::new()
            } else {
                let s = default_args
                    .iter()
                    .map(|v| format!("{v}"))
                    .collect::<Vec<_>>()
                    .join(", ");
                format!("({})", s)
            };
            parts.push(format!("  default: ^{}{}", default, default_arg_str));
            parts.join("\n")
        }
        Terminator::Unwind => "unwind".to_string(),
        Terminator::Unreachable => "unreachable".to_string(),
    }
}

// ---------------------------------------------------------------------------
// Tests
// ---------------------------------------------------------------------------

#[cfg(test)]
mod tests {
    use super::*;
    use crate::tir::blocks::{BlockId, Terminator};
    use crate::tir::function::{TirFunction, TirModule};
    use crate::tir::ops::{OpCode, TirOp};
    use crate::tir::types::TirType;
    use crate::tir::values::ValueId;

    #[test]
    fn printed_ir_distinguishes_preserved_origins() {
        let mut function = make_add_function();
        let op = &mut function.blocks.get_mut(&function.entry_block).unwrap().ops[0];
        op.opcode = OpCode::Copy;
        op.operands.truncate(1);
        op.origin = Some(crate::OpKind::Len);
        let length = print_function(&function);
        function.blocks.get_mut(&function.entry_block).unwrap().ops[0].origin =
            Some(crate::OpKind::Aiter);
        let iteration = print_function(&function);
        assert!(length.contains("origin=len"));
        assert!(iteration.contains("origin=aiter"));
        assert_ne!(length, iteration);
    }

    fn make_add_function() -> TirFunction {
        // func @add(%0: i64, %1: i64) -> i64 {
        //   ^bb0(%0: i64, %1: i64):
        //     %2 = molt.add %0, %1
        //     return %2
        // }
        let mut func = TirFunction::new(
            "add".into(),
            vec![TirType::I64, TirType::I64],
            TirType::I64,
            crate::FunctionReturnAbi::Value,
        );

        let result = ValueId(func.next_value);
        func.next_value += 1;

        let entry = func.blocks.get_mut(&func.entry_block).unwrap();
        entry.ops.push(TirOp::new(
            OpCode::Add,
            vec![ValueId(0), ValueId(1)],
            vec![result],
        ));
        entry.terminator = Terminator::Return {
            values: vec![result],
        };

        func
    }

    #[test]
    fn print_function_contains_func_name() {
        let func = make_add_function();
        let s = print_function(&func);
        assert!(s.contains("func @add"), "expected 'func @add' in:\n{}", s);
    }

    #[test]
    fn print_function_contains_opcode() {
        let func = make_add_function();
        let s = print_function(&func);
        assert!(s.contains("molt.add"), "expected 'molt.add' in:\n{}", s);
    }

    #[test]
    fn print_function_contains_return() {
        let func = make_add_function();
        let s = print_function(&func);
        assert!(s.contains("return"), "expected 'return' in:\n{}", s);
    }

    #[test]
    fn print_type_variants() {
        assert_eq!(print_type(&TirType::I64), "i64");
        assert_eq!(print_type(&TirType::F64), "f64");
        assert_eq!(print_type(&TirType::Bool), "bool");
        assert_eq!(print_type(&TirType::None), "none");
        assert_eq!(print_type(&TirType::Str), "str");
        assert_eq!(print_type(&TirType::DynBox), "dynbox");
        assert_eq!(print_type(&TirType::Never), "never");
        assert_eq!(
            print_type(&TirType::Class(crate::ClassId::of_definition(
                "class:m:Point"
            ))),
            format!(
                "class<{:016x}>",
                crate::ClassId::of_definition("class:m:Point").0
            ),
            "a class prints as its typed id"
        );
        assert_eq!(
            print_type(&TirType::List(Box::new(TirType::I64))),
            "list<i64>"
        );
        assert_eq!(
            print_type(&TirType::Iterator(Box::new(TirType::Str))),
            "iterator<str>"
        );
        assert_eq!(
            print_type(&TirType::Dict(
                Box::new(TirType::Str),
                Box::new(TirType::I64)
            )),
            "dict<str, i64>"
        );
    }

    #[test]
    fn print_opcode_spot_checks() {
        assert_eq!(OpCode::Add.definition().mnemonic, "add");
        assert_eq!(OpCode::ConstInt.definition().mnemonic, "const_int");
        assert_eq!(OpCode::BuildList.definition().mnemonic, "build_list");
    }

    #[test]
    fn print_terminator_variants() {
        let ret = Terminator::Return {
            values: vec![ValueId(5)],
        };
        assert_eq!(print_terminator(&ret), "return %5");

        let br = Terminator::Branch {
            target: BlockId(1),
            args: vec![ValueId(3)],
        };
        let br_str = print_terminator(&br);
        assert!(br_str.contains("br"), "{}", br_str);
        assert!(br_str.contains("bb1"), "{}", br_str);

        let cond = Terminator::CondBranch {
            cond: ValueId(0),
            then_block: BlockId(1),
            then_args: vec![],
            else_block: BlockId(2),
            else_args: vec![],
        };
        let cond_str = print_terminator(&cond);
        assert!(cond_str.contains("cond_br"), "{}", cond_str);
        assert!(cond_str.contains("bb1"), "{}", cond_str);
        assert!(cond_str.contains("bb2"), "{}", cond_str);

        assert_eq!(print_terminator(&Terminator::Unreachable), "unreachable");
    }

    #[test]
    fn print_module_wraps_functions() {
        let func = make_add_function();
        let module = TirModule::with_own_table("test_mod", vec![func]);
        let s = print_module(&module);
        assert!(s.contains("module @test_mod"), "{}", s);
        assert!(s.contains("func @add"), "{}", s);
    }

    #[test]
    fn print_op_with_immediate() {
        let op = TirOp::const_int(42, ValueId(3));
        let s = print_op(&op, &TirNameInterner::default());
        assert!(s.contains("%3"), "{}", s);
        assert!(s.contains("const_int"), "{}", s);
        assert!(s.contains("42"), "{}", s);
    }
}
