//! Human-readable TIR dump in MLIR-like syntax.
//!
//! Enable with `TIR_DUMP=1` environment variable. This is a diagnostic tool —
//! correctness and readability matter more than performance.

use super::blocks::{BlockId, Terminator, TirBlock};
use super::function::{TirFunction, TirModule};
use super::names::TirNameInterner;
use super::ops::{AttrValue, Dialect, OpCode, TirOp};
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

    out.push('}');
    out
}

/// Print a single basic block.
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
    let opcode_name = print_opcode(&op.opcode);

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

    // Attributes.
    let attrs_str = if op.attrs.is_empty() {
        String::new()
    } else {
        let mut pairs: Vec<(&String, &AttrValue)> = op.attrs.iter().collect();
        pairs.sort_by_key(|(k, _)| k.as_str());
        let inner = pairs
            .iter()
            .map(|(k, v)| format!("{}: {}", k, print_attr_value(v)))
            .collect::<Vec<_>>()
            .join(", ");
        format!(" {{{}}}", inner)
    };

    let attrs_str = if op.flags().is_empty() {
        attrs_str
    } else {
        format!(" flags={:?}{attrs_str}", op.flags())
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
    let attrs_str = match &op.payload {
        super::ops::OpPayload::None => attrs_str,
        super::ops::OpPayload::Int(value)
        | super::ops::OpPayload::ExceptionLabel(value)
        | super::ops::OpPayload::FieldOffset(value)
        | super::ops::OpPayload::FrameEntry(value)
        | super::ops::OpPayload::FrameHome(value)
        | super::ops::OpPayload::PublishLocation(value)
        | super::ops::OpPayload::ActivationSlot(value)
        | super::ops::OpPayload::ResumeState(value) => {
            format!(" value={value}{attrs_str}")
        }
        super::ops::OpPayload::Bool(value) => format!(" value={value}{attrs_str}"),
        super::ops::OpPayload::Star(shape) => format!(" star={}{attrs_str}", shape.before),
        super::ops::OpPayload::FloatBits(bits) => {
            format!(" float={:?}{attrs_str}", f64::from_bits(*bits))
        }
        super::ops::OpPayload::OwnedLiteral(value) => format!(" literal={value:?}{attrs_str}"),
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
        TirType::Tuple(elems) => {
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

/// Return the lowercase TIR opcode name.
pub fn print_opcode(op: &OpCode) -> &'static str {
    match op {
        OpCode::FrameSetLocation => "frame_set_location",
        OpCode::SplicedFrameSlot => "spliced_frame_slot",
        OpCode::SplicedFrameObserved => "spliced_frame_observed",
        OpCode::Add => "add",
        OpCode::CheckedAdd => "checked_add",
        OpCode::Sub => "sub",
        OpCode::Mul => "mul",
        OpCode::CheckedMul => "checked_mul",
        OpCode::InplaceAdd => "inplace_add",
        OpCode::InplaceSub => "inplace_sub",
        OpCode::InplaceMul => "inplace_mul",
        OpCode::Div => "div",
        // Canonical wire spelling (op_kinds.toml); matches lower_to_simple.
        OpCode::FloorDiv => "floordiv",
        OpCode::Mod => "mod",
        OpCode::Pow => "pow",
        OpCode::Neg => "neg",
        OpCode::Pos => "pos",
        OpCode::Eq => "eq",
        OpCode::Ne => "ne",
        OpCode::Lt => "lt",
        OpCode::Le => "le",
        OpCode::Gt => "gt",
        OpCode::Ge => "ge",
        OpCode::Is => "is",
        OpCode::IsNot => "is_not",
        OpCode::In => "in",
        OpCode::NotIn => "not_in",
        OpCode::BitAnd => "bit_and",
        OpCode::BitOr => "bit_or",
        OpCode::BitXor => "bit_xor",
        OpCode::BitNot => "bit_not",
        OpCode::Shl => "shl",
        OpCode::Shr => "shr",
        OpCode::And => "and",
        OpCode::Or => "or",
        OpCode::Not => "not",
        OpCode::Bool => "bool",
        OpCode::Alloc => "alloc",
        OpCode::StackAlloc => "stack_alloc",
        OpCode::ObjectNewBound => "object_new_bound",
        OpCode::ObjectAllocPlanned => "object_alloc_planned",
        OpCode::Free => "free",
        OpCode::LoadAttr => "load_attr",
        OpCode::LoadMethod => "load_method",
        OpCode::LoadSpecialMethod => "load_special_method",
        OpCode::LoadSuperMethod => "load_super_method",
        OpCode::StoreAttr => "store_attr",
        OpCode::DelAttr => "del_attr",
        OpCode::Index => "index",
        OpCode::StoreIndex => "store_index",
        OpCode::DelIndex => "del_index",
        OpCode::DeleteVar => "delete_var",
        OpCode::Call => "call",
        OpCode::CallClassCandidate => "call_class_candidate",
        OpCode::CallMethod => "call_method",
        OpCode::CallLoadedMethod => "call_loaded_method",
        OpCode::CallargsPushMethodReceiver => "callargs_push_method_receiver",
        OpCode::CallBuiltin => "call_builtin",
        OpCode::OrdAt => "ord_at",
        OpCode::BoxVal => "box_val",
        OpCode::UnboxVal => "unbox_val",
        OpCode::TryBuffer2dLoadI64 => "try_buffer2d_load_i64",
        OpCode::TryBuffer2dStoreI64 => "try_buffer2d_store_i64",
        OpCode::TryAcquirePackedBuffer2d => "try_acquire_packed_buffer2d",
        OpCode::LoadPackedBuffer2d => "load_packed_buffer2d",
        OpCode::StorePackedBuffer2d => "store_packed_buffer2d",
        OpCode::ProbeInlineField => "probe_inline_field",
        OpCode::FrameEntryAdmits => "frame_entry_admits",
        OpCode::FrameRegionAdmits => "frame_region_admits",
        OpCode::StringLiteralCellReady => "string_literal_cell_ready",
        OpCode::IsInlineInt => "is_inline_int",
        OpCode::UnboxInlineInt => "unbox_inline_int",
        OpCode::IsBoolWord => "is_bool_word",
        OpCode::IsFloatWord => "is_float_word",
        OpCode::UnboxFloatWord => "unbox_float_word",
        OpCode::IntToFloat => "int_to_float",
        OpCode::FloatSqrt => "float_sqrt",
        OpCode::UnboxBoolWord => "unbox_bool_word",
        OpCode::BoxInlineInt => "box_inline_int",
        OpCode::CodeIs => "code_is",
        OpCode::DirectCall => "direct_call",
        OpCode::FunctionClosure => "function_closure",
        OpCode::RecursionAdmits => "recursion_admits",
        OpCode::RecursionCount => "recursion_count",
        OpCode::RecursionRelease => "recursion_release",
        OpCode::CallRuntime => "call_runtime",
        OpCode::NativeSymbolAddr => "native_symbol_addr",
        OpCode::CallNative => "call_native",
        OpCode::IncRef => "inc_ref",
        OpCode::DecRef => "dec_ref",
        OpCode::DelBoundary => "del_boundary",
        OpCode::BuildList => "build_list",
        OpCode::BuildDict => "build_dict",
        OpCode::BuildTuple => "build_tuple",
        OpCode::BuildSet => "build_set",
        OpCode::BuildSlice => "build_slice",
        OpCode::GetIter => "get_iter",
        OpCode::IterNext => "iter_next",
        OpCode::IterNextUnboxed => "iter_next_unboxed",
        OpCode::IterNextUnpack2 => "iter_next_unpack2",
        OpCode::StringSplitFieldSpan => "string_split_field_span",
        OpCode::StringSplitFieldOrdAtBounds => "string_split_field_ord_at_bounds",
        OpCode::StringSplitFieldEqAtBounds => "string_split_field_eq_at_bounds",
        OpCode::UnpackSequence => "unpack_sequence",
        OpCode::UnpackStar => "unpack_star",
        OpCode::ForIter => "for_iter",
        OpCode::AllocTask => "alloc_task",
        OpCode::StateSwitch => "state_switch",
        OpCode::StateTransition => "state_transition",
        OpCode::StateYield => "state_yield",
        OpCode::StateSet | OpCode::IsPending | OpCode::TaskWait => {
            super::op_kinds_generated::opcode_canonical_kind_table(*op)
                .expect("state operations have canonical wire kinds")
                .as_str()
        }
        OpCode::ClosureLoad => "closure_load",
        OpCode::ClosureStore => "closure_store",
        OpCode::FrameContextSet => "frame_context_set",
        OpCode::Yield => "yield",
        OpCode::YieldFrom => "yield_from",
        OpCode::Raise => "raise",
        OpCode::CheckException => "check_exception",
        OpCode::ExceptionPending => "exception_pending",
        OpCode::AsyncWorkPending => "async_work_pending",
        OpCode::FunctionDefaultsVersion => "function_defaults_version",
        OpCode::TryStart => "try_start",
        OpCode::TryEnd => "try_end",
        OpCode::StateBlockStart => "state_block_start",
        OpCode::StateBlockEnd => "state_block_end",
        OpCode::ModuleSlot => "module_slot",
        OpCode::GlobalSlotBase => "global_slot_base",
        OpCode::GlobalSlotGet => "global_slot_get",
        OpCode::StaticCellBase => "static_cell_base",
        OpCode::StaticCellLoad => "static_cell_load",
        OpCode::StaticCellSet => "static_cell_set",
        OpCode::ConstInt => "const_int",
        OpCode::ConstBigInt => "const_bigint",
        OpCode::ConstFloat => "const_float",
        OpCode::ConstStr => "const_str",
        OpCode::ConstBool => "const_bool",
        OpCode::ConstNone => "const_none",
        OpCode::ConstBytes => "const_bytes",
        OpCode::Copy => "copy",
        OpCode::ModuleImportClosed => "module_import_closed",
        OpCode::ImportFrom => "import_from",
        OpCode::ModuleCacheGet => "module_cache_get",
        OpCode::ModuleCacheSet => "module_cache_set",
        OpCode::ModuleCacheDel => "module_cache_del",
        OpCode::ModuleGetAttr => "module_get_attr",
        OpCode::ModuleImportFrom => "module_import_from",
        OpCode::ModuleGetGlobal => "module_get_global",
        OpCode::ModuleGetName => "module_get_name",
        OpCode::ModuleSetAttr => "module_set_attr",
        OpCode::ModuleDelGlobal => "module_del_global",
        OpCode::ModuleDelGlobalIfPresent => "module_del_global_if_present",
        OpCode::ScfIf => "if",
        OpCode::ScfFor => "for",
        OpCode::ScfWhile => "while",
        OpCode::ScfYield => "yield",
        OpCode::WarnStderr => "warn_stderr",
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

pub fn print_attr_value(val: &AttrValue) -> String {
    match val {
        AttrValue::Int(i) => i.to_string(),
        AttrValue::Str(s) => format!("{:?}", s),
        AttrValue::Bool(b) => b.to_string(),
        AttrValue::Bytes(bytes) => format!("bytes<{}>", bytes.len()),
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
            Some(crate::OpKind::Iter);
        let iteration = print_function(&function);
        assert!(length.contains("origin=len"));
        assert!(iteration.contains("origin=iter"));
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
        assert_eq!(print_opcode(&OpCode::Add), "add");
        assert_eq!(print_opcode(&OpCode::ConstInt), "const_int");
        assert_eq!(print_opcode(&OpCode::BuildList), "build_list");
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
