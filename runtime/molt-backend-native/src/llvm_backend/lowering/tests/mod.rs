use super::*;
use crate::llvm_backend::LlvmBackend;
use crate::tir::blocks::{BlockId, Terminator, TirBlock};
use crate::tir::function::TirFunction;
use crate::tir::ops::{AttrDict, AttrValue, Dialect, OpCode, TirOp};
use crate::tir::types::TirType;
use crate::tir::values::{TirValue, ValueId};
use inkwell::attributes::Attribute;
use inkwell::context::Context;
use inkwell::values::AnyValue;
use molt_ir::OpKind;
use molt_ir::deterministic_hash::HashMap;
use molt_ir::runtime_fn_generated::RuntimeFn;

/// Admit the runtime entry a test fixture names into the selected runtime
/// set. Fixtures spell entries; the backend admits only typed identities.
pub(super) fn admit_runtime_entry(backend: &mut LlvmBackend<'_>, symbol: &str) {
    if let Some(&function) = RuntimeFn::ALL
        .iter()
        .find(|function| function.symbol() == symbol)
    {
        backend.runtime_callable_symbols.insert(function);
    }
}

/// Fixtures author TIR directly, past the SimpleIR ingest that types runtime
/// call targets (HF-821 B1); give them the same decode before lowering. A
/// `call_internal` target is always a compiled function.
fn with_typed_runtime_targets(func: &TirFunction) -> TirFunction {
    let mut func = func.clone();
    for block in func.blocks.values_mut() {
        for op in &mut block.ops {
            if op.runtime.is_some() || op.origin == Some(OpKind::CallInternal) {
                continue;
            }
            let names_target = crate::tir::call_targets::runtime_call_symbol(op).is_some()
                || matches!(op.origin, Some(OpKind::BuiltinFunc | OpKind::CallAsync));
            if let (true, Some(AttrValue::Str(symbol))) = (names_target, op.attrs.get("s_value")) {
                op.runtime = RuntimeFn::ALL
                    .iter()
                    .copied()
                    .find(|function| function.symbol() == symbol);
            }
        }
    }
    func
}

/// The production lowering entry points, over fixtures given their ingest
/// decode. They shadow the glob-imported originals for every test module.
fn lower_tir_to_llvm<'ctx>(
    func: &TirFunction,
    backend: &LlvmBackend<'ctx>,
) -> inkwell::values::FunctionValue<'ctx> {
    super::lower_tir_to_llvm(&with_typed_runtime_targets(func), backend)
}

fn try_lower_tir_to_llvm<'ctx>(
    func: &TirFunction,
    backend: &LlvmBackend<'ctx>,
) -> Result<inkwell::values::FunctionValue<'ctx>, LlvmLoweringError> {
    super::try_lower_tir_to_llvm(&with_typed_runtime_targets(func), backend)
}

/// Withdraw the runtime entry a test fixture names from the selected set.
pub(super) fn retire_runtime_entry(backend: &mut LlvmBackend<'_>, symbol: &str) {
    if let Some(&function) = RuntimeFn::ALL
        .iter()
        .find(|function| function.symbol() == symbol)
    {
        backend.runtime_callable_symbols.remove(function);
    }
}

/// The physical symbol an expected-IR fixture's logical name projects to:
/// a runtime entry's generated linker symbol, else a compiled function's.
pub(super) fn test_execution_symbol(name: &str) -> String {
    molt_ir::runtime_callable_abi_generated::runtime_execution_abi(name)
        .map(|abi| abi.physical_symbol.to_owned())
        .unwrap_or_else(|| molt_ir::runtime_callable_abi_generated::compiled_execution_symbol(name))
}

/// Expected IR spells logical names; project those expectations through the
/// generated execution ABI. The emitted IR is inspected without rewriting it.
/// Naming the hidden formal preserves LLVM's existing logical `%0` numbering.
fn execution_ir_pattern(pattern: &str) -> String {
    use molt_ir::runtime_callable_abi_generated::{RuntimeExecutionContext, runtime_execution_abi};
    let mut result = String::with_capacity(pattern.len());
    let bytes = pattern.as_bytes();
    let mut cursor = 0;
    while cursor < bytes.len() {
        let start = cursor;
        if bytes[cursor] == b'@' {
            result.push('@');
            cursor += 1;
        }
        let identifier = cursor;
        while cursor < bytes.len()
            && (bytes[cursor].is_ascii_alphanumeric() || bytes[cursor] == b'_')
        {
            cursor += 1;
        }
        let name = &pattern[identifier..cursor];
        let callable = cursor < bytes.len()
            && bytes[cursor] == b'('
            && (identifier != start || name.starts_with("molt_") || name.starts_with("__molt_"));
        if callable {
            let abi = runtime_execution_abi(name);
            let attached = abi.is_none_or(|abi| abi.context == RuntimeExecutionContext::Attached);
            result.push_str(&test_execution_symbol(name));
            result.push('(');
            cursor += 1;
            if attached {
                result.push_str("i64 %execution_context");
                if cursor < bytes.len() && bytes[cursor] != b')' {
                    result.push_str(", ");
                }
            }
        } else {
            result.push_str(name);
        }
        if (cursor == start || cursor == identifier) && cursor < bytes.len() {
            let character = pattern[cursor..].chars().next().unwrap();
            result.push(character);
            cursor += character.len_utf8();
        }
    }
    result
}

trait ExecutionIrAssertions {
    fn contains_execution(&self, pattern: &str) -> bool;
    fn matches_execution(&self, pattern: &str) -> std::vec::IntoIter<&str>;
    fn find_execution(&self, pattern: &str) -> Option<usize>;
    fn match_indices_execution(&self, pattern: &str) -> std::vec::IntoIter<(usize, &str)>;
}

impl ExecutionIrAssertions for str {
    fn contains_execution(&self, pattern: &str) -> bool {
        self.contains(&execution_ir_pattern(pattern))
    }
    fn matches_execution(&self, pattern: &str) -> std::vec::IntoIter<&str> {
        self.matches(&execution_ir_pattern(pattern))
            .collect::<Vec<_>>()
            .into_iter()
    }
    fn find_execution(&self, pattern: &str) -> Option<usize> {
        self.find(&execution_ir_pattern(pattern))
    }
    fn match_indices_execution(&self, pattern: &str) -> std::vec::IntoIter<(usize, &str)> {
        let expanded = execution_ir_pattern(pattern);
        self.match_indices(&expanded)
            .map(|(index, matched)| (index, &self[index..index + matched.len()]))
            .collect::<Vec<_>>()
            .into_iter()
    }
}

/// The SSA name of the value the first instruction matching `call` defines
/// (an execution pattern, as [`ExecutionIrAssertions`] expands it).
fn execution_result_of(ir: &str, call: &str) -> String {
    let expanded = execution_ir_pattern(call);
    ir.lines()
        .find(|line| line.contains(&expanded))
        .and_then(|line| line.trim().split_once(" = "))
        .map(|(name, _)| name.to_string())
        .unwrap_or_else(|| panic!("{call} defines a value: {ir}"))
}

fn make_backend(ctx: &Context) -> LlvmBackend<'_> {
    LlvmBackend::new_for_target(
        ctx,
        "test",
        crate::CodegenTarget::Host,
        crate::llvm_backend::MoltOptLevel::O0,
    )
}

fn test_native_linkage_abi(
    param_types: Vec<TirType>,
    return_type: Option<TirType>,
) -> molt_ir::linkage_abi::NativeFunctionLinkageAbi {
    molt_ir::linkage_abi::NativeFunctionLinkageAbi {
        source_signature: crate::ir::ExternFunctionSignature {
            arity: param_types.len(),
            has_closure: false,
            returns_value: return_type.is_some(),
            execution_context: crate::ir::ExecutionContextPolicy::None,
        },
        parameter_custody: Vec::new(),
        param_types,
        return_type,
        return_availability: Default::default(),
    }
}

fn has_fn_attr(func: FunctionValue<'_>, attr_name: &str) -> bool {
    let kind_id = Attribute::get_named_enum_kind_id(attr_name);
    kind_id == 0
        || func
            .get_enum_attribute(AttributeLoc::Function, kind_id)
            .is_some()
}

fn lacks_fn_attr(func: FunctionValue<'_>, attr_name: &str) -> bool {
    let kind_id = Attribute::get_named_enum_kind_id(attr_name);
    kind_id == 0
        || func
            .get_enum_attribute(AttributeLoc::Function, kind_id)
            .is_none()
}

fn assert_lowering_error_contains(err: &LlvmLoweringError, needle: &str) {
    let joined = err.diagnostics().join("\n");
    assert!(
        joined.contains(needle),
        "expected lowering diagnostic containing {needle:?}, got:\n{joined}"
    );
}

fn const_none_def(result: ValueId) -> TirOp {
    TirOp {
        origin: None,
        runtime: None,
        callee: None,
        dialect: Dialect::Molt,
        opcode: OpCode::ConstNone,
        operands: vec![],
        results: vec![result],
        attrs: AttrDict::default(),
        source_span: None,
    }
}

fn lowering_error_for_single_op(
    name: &str,
    dialect: Dialect,
    opcode: OpCode,
    operand_count: usize,
) -> (LlvmLoweringError, LlvmBackend<'static>) {
    let ctx = Box::leak(Box::new(Context::create()));
    let backend = make_backend(ctx);
    let mut func = TirFunction::new(
        name.into(),
        vec![],
        TirType::DynBox,
        molt_ir::FunctionReturnAbi::Value,
    );
    let operands: Vec<ValueId> = (0..operand_count).map(|_| func.fresh_value()).collect();
    let result = func.fresh_value();
    {
        let entry = func.blocks.get_mut(&func.entry_block).unwrap();
        for &value in &operands {
            entry.ops.push(const_none_def(value));
        }
        entry.ops.push(TirOp {
            origin: None,
            runtime: None,
            callee: None,
            dialect,
            opcode,
            operands,
            results: vec![result],
            attrs: AttrDict::default(),
            source_span: None,
        });
        entry.terminator = Terminator::Return {
            values: vec![result],
        };
    }

    (
        try_lower_tir_to_llvm(&func, &backend)
            .expect_err("removed runtime delegate must fail LLVM lowering"),
        backend,
    )
}

fn const_int_def(result: ValueId, value: i64) -> TirOp {
    let mut attrs = AttrDict::default();
    attrs.insert("value".into(), AttrValue::Int(value));
    TirOp {
        origin: None,
        runtime: None,
        callee: None,
        dialect: Dialect::Molt,
        opcode: OpCode::ConstInt,
        operands: vec![],
        results: vec![result],
        attrs,
        source_span: None,
    }
}

/// A fixture for isolated builder operations with explicit carrier facts.
struct OpLoweringFixture<'ctx, 'func> {
    backend: &'func LlvmBackend<'ctx>,
    func: &'func TirFunction,
    values: crate::codegen_ssa::value_table::ValueTable<BasicValueEnum<'ctx>>,
    block_params: codegen_builder::BlockParams<'ctx>,
    call_sites: std::cell::Cell<usize>,
    diagnostics: RefCell<Vec<String>>,
    repr_facts: crate::representation_plan::ProducerCarrierPlan,
    state: codegen_builder::LlvmFunctionState<'ctx>,
}

impl<'ctx> OpLoweringFixture<'ctx, '_> {
    fn codegen(&self) -> LlvmCodegen<'_, 'ctx> {
        LlvmCodegen {
            words: LlvmWords {
                context: self.backend.context,
                builder: &self.backend.builder,
            },
            backend: self.backend,
            params: &self.block_params,
            state: &self.state,
        }
    }

    fn walker_op<'a>(
        &'a mut self,
        lower: impl FnOnce(
            &mut crate::codegen_ssa::function::FunctionCx<'a, LlvmCodegen<'a, 'ctx>>,
            &mut LlvmCodegen<'a, 'ctx>,
        ),
    ) {
        let backend = self.backend;
        let mut builder = LlvmCodegen {
            words: LlvmWords {
                context: backend.context,
                builder: &backend.builder,
            },
            backend,
            params: &self.block_params,
            state: &self.state,
        };
        let mut context = crate::codegen_ssa::function::FunctionCx {
            func: self.func,
            plan: &self.repr_facts,
            values: &mut self.values,
            diagnostics: &self.diagnostics,
            runtime: &backend.runtime_callable_symbols,
            linkage: &backend.function_linkage_abis,
            functions: &backend.function_table,
            call_sites: &self.call_sites,
        };
        lower(&mut context, &mut builder);
    }

    fn lower_op(&mut self, source: crate::tir::blocks::BlockId, op: &TirOp) {
        let at = crate::codegen_ssa::walk::Position {
            exception_level: None,
            source,
            op_index: 0,
            frame: crate::codegen_ssa::frame::ActiveFrame::Absent,
            unowned_homes: &Default::default(),
            poll_frame: None,
            blocks: &HashMap::default(),
            exception_targets: &HashMap::default(),
        };
        self.walker_op(|context, builder| context.lower_op(builder, &at, op));
    }

    fn ensure_i64(&self, value: BasicValueEnum<'ctx>) -> inkwell::values::IntValue<'ctx> {
        crate::codegen_ssa::scalar::word_of(&mut self.codegen(), value)
    }
}

fn make_op_fixture<'ctx, 'func>(
    backend: &'func LlvmBackend<'ctx>,
    func: &'func TirFunction,
) -> OpLoweringFixture<'ctx, 'func> {
    OpLoweringFixture {
        backend,
        func,
        // Fixture functions name values directly instead of numbering them.
        values: crate::codegen_ssa::value_table::ValueTable::with_capacity(
            func.next_value.max(256),
        ),
        block_params: RefCell::new(HashMap::default()),
        call_sites: std::cell::Cell::new(0),
        diagnostics: RefCell::new(Vec::new()),
        repr_facts: crate::representation_plan::ProducerCarrierPlan::default(),
        state: codegen_builder::LlvmFunctionState::new(func.code_temperature.inline_fast_paths()),
    }
}

/// Build the trivial `fn add(a: i64, b: i64) -> i64 { return a + b }` TIR
/// used by the overflow-safety gating tests below.
fn build_i64_add_func() -> (TirFunction, ValueId) {
    let mut func = TirFunction::new(
        "add_i64".into(),
        vec![TirType::I64, TirType::I64],
        TirType::I64,
        molt_ir::FunctionReturnAbi::Value,
    );
    let v_sum = func.fresh_value();
    let entry = func.blocks.get_mut(&func.entry_block).unwrap();
    entry.ops.push(TirOp {
        origin: None,
        runtime: None,
        callee: None,
        dialect: Dialect::Molt,
        opcode: OpCode::Add,
        operands: vec![ValueId(0), ValueId(1)],
        results: vec![v_sum],
        attrs: AttrDict::default(),
        source_span: None,
    });
    entry.terminator = Terminator::Return {
        values: vec![v_sum],
    };
    (func, v_sum)
}

/// Build a single-block function whose only op is a preserved `Copy`
/// carrying `origin = kind` with `n_operands` ConstNone operands and
/// (optionally) a result, then lower it and return the printed IR. Shared by
/// the preserved-op passthrough-class regressions below.
#[cfg(feature = "llvm")]
fn lower_preserved_kind_ir(
    backend: &LlvmBackend<'_>,
    kind: OpKind,
    n_operands: usize,
    with_result: bool,
    s_value: Option<&str>,
) -> Result<String, LlvmLoweringError> {
    let mut func = TirFunction::new(
        format!("preserved_{kind}"),
        vec![],
        TirType::DynBox,
        molt_ir::FunctionReturnAbi::Value,
    );
    let operands: Vec<ValueId> = (0..n_operands).map(|_| func.fresh_value()).collect();
    let result = with_result.then(|| func.fresh_value());
    let entry = func.blocks.get_mut(&func.entry_block).unwrap();
    for &o in &operands {
        entry.ops.push(const_none_def(o));
    }
    let mut attrs = AttrDict::default();
    let origin = Some(kind);
    if let Some(s) = s_value {
        attrs.insert("s_value".into(), AttrValue::Str(s.to_string()));
    }
    entry.ops.push(TirOp {
        origin,
        runtime: None,
        callee: None,
        dialect: Dialect::Molt,
        opcode: OpCode::Copy,
        operands,
        results: result.into_iter().collect(),
        attrs,
        source_span: None,
    });
    entry.terminator = Terminator::Return {
        values: result.into_iter().collect(),
    };
    try_lower_tir_to_llvm(&func, backend).map(|f| f.print_to_string().to_string())
}

mod activation_exits;
mod arithmetic;
mod calls_and_containers;
mod constructor_operands;
mod control_flow;
mod dynamic_attrs;
mod native_calls;
mod preserved_ops;
mod runtime_declarations;
mod scalar_ops;
mod task_trampoline;
