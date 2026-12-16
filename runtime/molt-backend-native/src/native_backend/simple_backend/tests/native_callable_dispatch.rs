//! Executable-dispatch proof for `module_attr` native callable exports on the
//! native (Cranelift) backend.
//!
//! The five scipy.ndimage witness ops (`distance_transform_edt`,
//! `gaussian_filter`, `label`, `maximum_filter`, `minimum_filter`) lower to
//! `invoke_ffi` with a `module_attr` binding and either `molt.object_call_v1`
//! (positional payload) or `molt.object_callargs_v1` (a pre-built callargs
//! object). The native backend must route these through the runtime
//! `molt_invoke_ffi_ic` object-call inline cache — exactly as the WASM backend
//! does in `wasm/op_loop/call_ops/dynamic.rs` — instead of panicking. These
//! tests compile end-to-end via `SimpleBackend::new(None, Default::default()).compile(ir)` (real
//! Cranelift object bytes) and prove:
//!   1. module_attr object_call / object_callargs exports compile and emit a
//!      `molt_invoke_ffi_ic` relocation (the executable dispatch symbol);
//!   2. direct-symbol object and memory ABIs emit relocations to the
//!      manifest-owned symbols with the same ABI contracts as WASM, while
//!      PyInit passes the initializer address and boxed module name to the
//!      runtime extension-init transaction and receives one owned module;
//!   3. malformed arity and missing-symbol inputs still fail closed;
//!   4. structured-data parsers ignore stale raw-literal metadata, release raw
//!      input boxes, and consume every owned result.

use crate::native_backend::simple_backend::NativeBackendModuleContext;
use crate::native_backend::simple_backend::tests::{
    compile_final_functions, compile_selected_functions_direct, emit_direct_object,
    finalize_through_tir,
};
use crate::test_support::native_object_execution;
use crate::{FunctionIR, OpIR, SimpleBackend, SimpleIR};
use molt_ir::OpKind;
use molt_ir::tir::op_routing::NativeCallableBinding;
use native_object_execution::{link_and_run_native_object, rustc_path};

#[test]
fn inline_async_work_poll_enters_service_only_for_a_notified_word() {
    let function = FunctionIR {
        name: "inline_poll_probe".into(),
        return_abi: molt_ir::FunctionReturnAbi::Value,
        ops: vec![
            OpIR {
                value: Some(41),
                ..OpIR::new(OpKind::AsyncWorkPoll)
            },
            const_int("ok", 0),
            ret("ok"),
            OpIR {
                value: Some(41),
                ..OpIR::new(OpKind::Label)
            },
            const_int("failed", 1),
            ret("failed"),
        ],
        ..FunctionIR::default()
    };
    let payload = FunctionIR {
        name: "inline_payload_probe".into(),
        return_abi: molt_ir::FunctionReturnAbi::Value,
        ops: vec![
            OpIR {
                out: Some("payload".into()),
                async_work_poll: true,
                ..OpIR::new(OpKind::ExceptionFinallyPendingObserver)
            },
            ret("payload"),
        ],
        ..FunctionIR::default()
    };
    let output = emit_direct_object(compile_selected_functions_direct(
        vec![function, payload],
        &["inline_poll_probe", "inline_payload_probe"],
    ));
    let provider = format!(
        r#"#![no_std]
use core::sync::atomic::{{AtomicU32,AtomicU64,Ordering::SeqCst}};
// The thread record prefix compiled code addresses (molt_codegen_abi
// THREAD_RECORD_*): every word past `work` is zero, so refcount admission is
// the runtime's.
@THREAD_RECORD_STORAGE@
static mut RECORD: FixtureThreadRecord = FixtureThreadRecord::new();
static WORK:AtomicU32=AtomicU32::new(0);
static CALLS:AtomicU64=AtomicU64::new(0);
static PASSIVES:AtomicU64=AtomicU64::new(0);
static ERROR:AtomicU64=AtomicU64::new(0);
static ORIGINS:AtomicU64=AtomicU64::new(0);
#[no_mangle] pub static {abi}:u64=1;
fn fixture_thread_record() ->u64 {{
 unsafe {{*FixtureThreadRecord::work(core::ptr::addr_of_mut!(RECORD))=core::ptr::addr_of!(WORK) as u64;}} core::ptr::addr_of!(RECORD) as u64
}}
#[export_name = "molt_exception_pending@EXECUTION_SUFFIX@"]
pub extern "C" fn attached_molt_exception_pending(_context: u64) ->u64 {{
    assert_eq!(_context, fixed_execution_context(), "wrong attached context");
    molt_exception_pending()
}}
pub fn molt_exception_pending() ->u64 {{unsafe{{*FixtureThreadRecord::pending(core::ptr::addr_of_mut!(RECORD)) as u64}}}}
#[export_name = "molt_async_work_poll_and_exception_pending@EXECUTION_SUFFIX@"]
pub extern "C" fn attached_molt_async_work_poll_and_exception_pending(_context: u64) ->u64 {{
    assert_eq!(_context, fixed_execution_context(), "wrong attached context");
    molt_async_work_poll_and_exception_pending()
}}
pub fn molt_async_work_poll_and_exception_pending() ->u64 {{CALLS.fetch_add(1,SeqCst);ERROR.load(SeqCst)}}
#[export_name = "molt_async_work_poll_and_exception_last_pending@EXECUTION_SUFFIX@"]
pub extern "C" fn attached_molt_async_work_poll_and_exception_last_pending(_context: u64) ->u64 {{
    assert_eq!(_context, fixed_execution_context(), "wrong attached context");
    molt_async_work_poll_and_exception_last_pending()
}}
pub fn molt_async_work_poll_and_exception_last_pending() ->u64 {{CALLS.fetch_add(1,SeqCst);@BOX_NONE@}}
#[export_name = "molt_exception_last_pending@EXECUTION_SUFFIX@"]
pub extern "C" fn attached_molt_exception_last_pending(_context: u64) ->u64 {{
    assert_eq!(_context, fixed_execution_context(), "wrong attached context");
    molt_exception_last_pending()
}}
pub fn molt_exception_last_pending() ->u64 {{assert!(unsafe{{*FixtureThreadRecord::pending(core::ptr::addr_of_mut!(RECORD))!=0}},"empty exception state entered passive capture");PASSIVES.fetch_add(1,SeqCst);@BOX_INT_7@}}
// Lifecycle allocation and terminal free (object_lifecycle): the
// fixture has no allocator and no planned objects, so an allocation
// takes its runtime miss and no release frees inline.
#[export_name = "molt_heap_alloc@EXECUTION_SUFFIX@"]
pub extern "C" fn attached_molt_heap_alloc(_context: u64, _bytes: u64) -> u64 {{
    0
}}
#[export_name = "molt_heap_free@EXECUTION_SUFFIX@"]
pub extern "C" fn attached_molt_heap_free(_context: u64, _object: u64) {{
    unreachable!("a fixture object is never freed inline")
}}
#[export_name = "molt_dec_ref_obj@EXECUTION_SUFFIX@"]
pub extern "C" fn attached_molt_dec_ref_obj(_context: u64, _arg0: u64)  {{
    assert_eq!(_context, fixed_execution_context(), "wrong attached context");
    molt_dec_ref_obj(_arg0)
}}
pub fn molt_dec_ref_obj(_:u64)  {{}}
#[export_name = "molt_inc_ref_obj@EXECUTION_SUFFIX@"]
pub extern "C" fn attached_molt_inc_ref_obj(_context: u64, _arg0: u64)  {{
    assert_eq!(_context, fixed_execution_context(), "wrong attached context");
    molt_inc_ref_obj(_arg0)
}}
pub fn molt_inc_ref_obj(_:u64)  {{}}
#[export_name = "molt_exception_frame_origin@EXECUTION_SUFFIX@"]
pub extern "C" fn attached_molt_exception_frame_origin(_context: u64, _arg0: u64) ->u64 {{
    assert_eq!(_context, fixed_execution_context(), "wrong attached context");
    molt_exception_frame_origin(_arg0)
}}
pub fn molt_exception_frame_origin(homes:u64)->u64 {{assert_eq!(homes,0,"a frameless probe lends no homes");ORIGINS.fetch_add(1,SeqCst);0}}
#[no_mangle] pub extern "C" fn poll_config(word:u32,pending:u8,error:u64){{WORK.store(word,SeqCst);unsafe{{*FixtureThreadRecord::pending(core::ptr::addr_of_mut!(RECORD))=pending;}}ERROR.store(error,SeqCst);CALLS.store(0,SeqCst);PASSIVES.store(0,SeqCst);ORIGINS.store(0,SeqCst);}}
#[no_mangle] pub extern "C" fn origin_calls()->u64{{ORIGINS.load(SeqCst)}}
#[no_mangle] pub extern "C" fn poll_calls()->u64{{CALLS.load(SeqCst)}}
#[no_mangle] pub extern "C" fn passive_calls()->u64{{PASSIVES.load(SeqCst)}}
"#,
        abi = molt_codegen_abi::GENERATED_OBJECT_ABI_SYMBOL
    );
    let harness = r#"
extern "C" { fn fixed_execution_context() -> u64;#[link_name = "inline_poll_probe@EXECUTION_SUFFIX@"] fn inline_poll_probe(_context: u64)->u64;#[link_name = "inline_payload_probe@EXECUTION_SUFFIX@"] fn inline_payload_probe(_context: u64)->u64;fn poll_config(word:u32,pending:u8,error:u64);fn poll_calls()->u64;fn passive_calls()->u64;fn origin_calls()->u64;}
fn main(){unsafe{
 let int=@BOX_INT_0@u64;
 // Only a taken Origin edge captures: once per failing probe, never otherwise.
 poll_config(0,0,0);for _ in 0..1000{assert_eq!(inline_poll_probe(fixed_execution_context()),0);}assert_eq!(poll_calls(),0);assert_eq!(origin_calls(),0);
 poll_config(8,0,0);assert_eq!(inline_poll_probe(fixed_execution_context()),0);assert_eq!(poll_calls(),1);assert_eq!(origin_calls(),0);
 poll_config(8,0,1);assert_eq!(inline_poll_probe(fixed_execution_context()),1);assert_eq!(poll_calls(),1);assert_eq!(origin_calls(),1);
 poll_config(0,1,0);assert_eq!(inline_poll_probe(fixed_execution_context()),1);assert_eq!(poll_calls(),0);assert_eq!(origin_calls(),1);
 // Mutation control: callback work with its producer notification suppressed
 // cannot enter service. The real C-API producer is tested in molt-runtime.
 poll_config(0,0,1);assert_eq!(inline_poll_probe(fixed_execution_context()),0);assert_eq!(poll_calls(),0);
 poll_config(0,0,0);assert_eq!(inline_payload_probe(fixed_execution_context()),@BOX_NONE@);assert_eq!(poll_calls(),0);
 poll_config(0,1,0);assert_eq!(inline_payload_probe(fixed_execution_context()),int|7);assert_eq!(poll_calls(),0);assert_eq!(passive_calls(),1);
 poll_config(8,0,0);assert_eq!(inline_payload_probe(fixed_execution_context()),@BOX_NONE@);assert_eq!(poll_calls(),1);
}}
"#;
    link_and_run_native_object(
        &rustc_path(),
        "inline-async-work-poll",
        output,
        &format!(
            "{}{}",
            provider,
            native_object_execution::execution_context_fixture_source("fixture_thread_record()")
        ),
        harness,
        "inline async-work poll",
    );
}

/// The runtime object-call symbol every executable native callable dispatch
/// must reference. Its ASCII name appears in the emitted object symbol table
/// whenever the backend wires the `molt_invoke_ffi_ic` import.
const INVOKE_FFI_IC_SYMBOL: &[u8] = b"molt_invoke_ffi_ic";

fn const_int(out: &str, v: i64) -> OpIR {
    OpIR {
        out: Some(out.to_string()),
        value: Some(v),
        ..OpIR::new(OpKind::Const)
    }
}

fn ret(name: &str) -> OpIR {
    OpIR {
        args: Some(vec![name.to_string()]),
        ..OpIR::new(OpKind::Ret)
    }
}

/// Build a single-function program that invokes `export_name` through
/// `invoke_ffi` with the given `binding`/`abi` and positional/callargs args.
fn native_callable_program(
    export_name: &str,
    binding: NativeCallableBinding,
    abi: &str,
    symbol: Option<&str>,
    arg_names: &[&str],
) -> SimpleIR {
    let mut ops = Vec::new();
    for (idx, name) in arg_names.iter().enumerate() {
        ops.push(const_int(name, idx as i64 + 1));
    }
    ops.push(
        OpIR {
            out: Some("result".to_string()),
            args: Some(arg_names.iter().map(|s| s.to_string()).collect()),
            ..OpIR::new(OpKind::InvokeFfi)
        }
        .with_cold(|cold| {
            cold.native_callable_export = Some(export_name.to_string());
            cold.native_callable_binding = Some(binding);
            cold.native_callable_abi = Some(
                molt_ir::native_callable_abi::parse_native_callable_abi(abi)
                    .expect("fixture names a declared ABI"),
            );
            cold.native_callable_symbol = symbol.map(|s| s.to_string());
        }),
    );
    ops.push(ret("result"));
    SimpleIR {
        functions: vec![FunctionIR {
            module: None,
            return_abi: molt_ir::FunctionReturnAbi::Value,
            name: "native_callable_dispatch".to_string(),
            params: vec![],
            ops,
            param_types: None,
            source_file: None,
            is_extern: false,
            codegen_partition: false,
            frame_locals_exposed: false,
            entries_resolved: false,
            code_temperature: Default::default(),
            execution_kind: Default::default(),
            parameter_custody: Vec::new(),
            execution_context: Default::default(),
        }],
        profile: None,
    }
}

fn object_contains(bytes: &[u8], needle: &[u8]) -> bool {
    bytes.windows(needle.len()).any(|w| w == needle)
}

#[test]
fn native_module_attr_object_call_dispatches_through_runtime_ffi() {
    // `distance_transform_edt(mask)` form: object_call_v1, callable + one
    // positional arg. The dispatch materializes a callargs builder and invokes.
    let ir = native_callable_program(
        "scipy.ndimage.distance_transform_edt",
        NativeCallableBinding::ModuleAttr,
        "molt.object_call_v1",
        None,
        &["callable_obj", "mask"],
    );

    let output = SimpleBackend::new(None, Default::default()).compile(ir);

    assert!(
        !output.bytes.is_empty(),
        "module_attr object_call native callable dispatch must emit object bytes, not panic"
    );
    assert!(
        object_contains(&output.bytes, INVOKE_FFI_IC_SYMBOL),
        "module_attr object_call dispatch must reference the runtime {} object-call symbol",
        String::from_utf8_lossy(INVOKE_FFI_IC_SYMBOL)
    );
}

#[test]
fn native_module_attr_object_callargs_dispatches_through_runtime_ffi() {
    // `gaussian_filter(mask, sigma=1.5)` form: object_callargs_v1, callable +
    // one pre-built callargs payload object. The dispatch forwards args[1]
    // directly as the callargs pointer (fixed arity 1).
    let ir = native_callable_program(
        "scipy.ndimage.gaussian_filter",
        NativeCallableBinding::ModuleAttr,
        "molt.object_callargs_v1",
        None,
        &["callable_obj", "callargs_payload"],
    );

    let output = SimpleBackend::new(None, Default::default()).compile(ir);

    assert!(
        !output.bytes.is_empty(),
        "module_attr object_callargs native callable dispatch must emit object bytes, not panic"
    );
    assert!(
        object_contains(&output.bytes, INVOKE_FFI_IC_SYMBOL),
        "module_attr object_callargs dispatch must reference the runtime {} object-call symbol",
        String::from_utf8_lossy(INVOKE_FFI_IC_SYMBOL)
    );
}

#[test]
#[should_panic(expected = "molt.object_callargs_v1")]
fn native_module_attr_object_callargs_rejects_extra_payload() {
    // Fixed-arity guard: object_callargs must carry exactly one callargs
    // payload; an extra positional arg is a lowering contract violation. It
    // fails closed rather than silently building a wrong call — the shared TIR
    // verifier catches the arity drift before backend codegen (defense in
    // depth), and the backend's own `expects the callable handle plus exactly
    // one callargs payload` guard is the second line if the op ever bypasses
    // verification.
    let ir = native_callable_program(
        "scipy.ndimage.gaussian_filter",
        NativeCallableBinding::ModuleAttr,
        "molt.object_callargs_v1",
        None,
        &["callable_obj", "callargs_payload", "stray_extra"],
    );
    let _ = SimpleBackend::new(None, Default::default()).compile(ir);
}

#[test]
fn native_direct_symbol_object_call_emits_relocation() {
    let symbol = "molt_native_object_call_probe";
    let ir = native_callable_program(
        "scipy.ndimage.distance_transform_edt",
        NativeCallableBinding::DirectSymbol,
        "molt.object_call_v1",
        Some(symbol),
        &["payload"],
    );

    let output = SimpleBackend::new(None, Default::default()).compile(ir);
    assert!(object_contains(&output.bytes, symbol.as_bytes()));
}

#[test]
fn native_direct_symbol_object_call_links_provider_archive_and_executes() {
    const SYMBOL: &str = "molt_native_object_call_execution_probe";
    const SENTINEL: u64 = 0x45A1_7E57_D15C_A11E;
    let rustc = rustc_path();
    let ir = native_callable_program(
        "native_probe.execute",
        NativeCallableBinding::DirectSymbol,
        "molt.object_call_v1",
        Some(SYMBOL),
        &["payload"],
    );
    let output = SimpleBackend::new(None, Default::default()).compile(ir);
    let provider_source = format!(
        r#"#![no_std]
#[export_name = "{generated_object_abi_symbol}"]
pub static GENERATED_OBJECT_ABI: u8 = 0;
// The thread record prefix compiled code addresses (molt_codegen_abi
// THREAD_RECORD_*): every word past `work` is zero, so refcount admission is
// the runtime's.
@THREAD_RECORD_STORAGE@
static WORK_WORD: core::sync::atomic::AtomicU32 = core::sync::atomic::AtomicU32::new(0);
static mut EXCEPTION_PENDING_RECORD: FixtureThreadRecord = FixtureThreadRecord::new();
#[export_name = "molt_dec_ref@EXECUTION_SUFFIX@"]
pub extern "C" fn attached_molt_dec_ref(_context: u64, _arg0: u64)  {{
    assert_eq!(_context, fixed_execution_context(), "wrong attached context");
    molt_dec_ref(_arg0)
}}
pub fn molt_dec_ref(_: u64)  {{}}
// Lifecycle allocation and terminal free (object_lifecycle): the
// fixture has no allocator and no planned objects, so an allocation
// takes its runtime miss and no release frees inline.
#[export_name = "molt_heap_alloc@EXECUTION_SUFFIX@"]
pub extern "C" fn attached_molt_heap_alloc(_context: u64, _bytes: u64) -> u64 {{
    0
}}
#[export_name = "molt_heap_free@EXECUTION_SUFFIX@"]
pub extern "C" fn attached_molt_heap_free(_context: u64, _object: u64) {{
    unreachable!("a fixture object is never freed inline")
}}
#[export_name = "molt_dec_ref_obj@EXECUTION_SUFFIX@"]
pub extern "C" fn attached_molt_dec_ref_obj(_context: u64, _arg0: u64)  {{
    assert_eq!(_context, fixed_execution_context(), "wrong attached context");
    molt_dec_ref_obj(_arg0)
}}
pub fn molt_dec_ref_obj(_: u64)  {{}}
#[export_name = "molt_inc_ref_obj@EXECUTION_SUFFIX@"]
pub extern "C" fn attached_molt_inc_ref_obj(_context: u64, _arg0: u64)  {{
    assert_eq!(_context, fixed_execution_context(), "wrong attached context");
    molt_inc_ref_obj(_arg0)
}}
pub fn molt_inc_ref_obj(_: u64)  {{}}
#[export_name = "molt_exception_pending@EXECUTION_SUFFIX@"]
pub extern "C" fn attached_molt_exception_pending(_context: u64) -> u64 {{
    assert_eq!(_context, fixed_execution_context(), "wrong attached context");
    molt_exception_pending()
}}
pub fn molt_exception_pending() -> u64 {{ 0 }}
fn fixture_thread_record() -> u64 {{
    unsafe {{ *FixtureThreadRecord::work(core::ptr::addr_of_mut!(EXCEPTION_PENDING_RECORD)) = core::ptr::addr_of!(WORK_WORD) as u64; }} core::ptr::addr_of!(EXCEPTION_PENDING_RECORD) as u64
}}
#[export_name = "molt_int_from_i64@EXECUTION_SUFFIX@"]
pub extern "C" fn attached_molt_int_from_i64(_context: u64, _arg0: i64) -> u64 {{
    assert_eq!(_context, fixed_execution_context(), "wrong attached context");
    molt_int_from_i64(_arg0)
}}
pub fn molt_int_from_i64(value: i64) -> u64 {{ value as u64 }}
#[export_name = "molt_async_work_poll_and_exception_pending@EXECUTION_SUFFIX@"]
pub extern "C" fn attached_molt_async_work_poll_and_exception_pending(_context: u64) -> u64 {{
    assert_eq!(_context, fixed_execution_context(), "wrong attached context");
    molt_async_work_poll_and_exception_pending()
}}
pub fn molt_async_work_poll_and_exception_pending() -> u64 {{ 0 }}
#[export_name = "molt_exception_frame_origin@EXECUTION_SUFFIX@"]
pub extern "C" fn molt_exception_frame_origin(context: u64, _: u64) -> u64 {{
    assert_eq!(context, fixed_execution_context(), "wrong attached context");
    panic!("this provider never sets an error, so no Origin edge is taken")
}}
#[no_mangle]
pub extern "C" fn {SYMBOL}(_: u64) -> u64 {{ {SENTINEL}u64 }}

// This isolated provider has no runtime execution attachment or lease.
#[export_name = "molt_refcount_admission@EXECUTION_SUFFIX@"]
pub extern "C" fn attached_molt_refcount_admission(_context: u64) -> u64 {{
    assert_eq!(_context, fixed_execution_context(), "wrong attached context");
    molt_refcount_admission()
}}
pub fn molt_refcount_admission() -> u64 {{ 0 }}
"#,
        generated_object_abi_symbol = molt_codegen_abi::GENERATED_OBJECT_ABI_SYMBOL,
    );
    let harness_source = format!(
        "extern \"C\" {{ #[link_name = \"native_callable_dispatch@EXECUTION_SUFFIX@\"] fn native_callable_dispatch(_context: u64) -> u64; fn fixed_execution_context() -> u64; }}\n\
             fn main() {{ let actual = unsafe {{ native_callable_dispatch(fixed_execution_context()) }}; \
             assert_eq!(actual, {SENTINEL}u64, \"direct-symbol ABI returned {{actual:#x}}\"); }}\n"
    );
    link_and_run_native_object(
        &rustc,
        "native-callable-link",
        output.bytes,
        &format!(
            "{}{}",
            provider_source,
            native_object_execution::execution_context_fixture_source("fixture_thread_record()")
        ),
        &harness_source,
        "native callable",
    );
}

fn cleanup_oracle_function(
    name: &str,
    params: &[&str],
    param_types: Option<&[&str]>,
    ops: Vec<OpIR>,
) -> FunctionIR {
    FunctionIR {
        module: None,
        return_abi: molt_ir::FunctionReturnAbi::Value,
        name: name.to_string(),
        params: params.iter().map(|name| (*name).to_string()).collect(),
        ops,
        param_types: param_types.map(|types| {
            types
                .iter()
                .map(|type_name| (*type_name).to_string())
                .collect()
        }),
        source_file: None,
        is_extern: false,
        codegen_partition: false,
        frame_locals_exposed: false,
        entries_resolved: false,
        code_temperature: Default::default(),
        execution_kind: Default::default(),
        parameter_custody: Vec::new(),
        execution_context: Default::default(),
    }
}

fn cleanup_classmethod_new(input: &str, out: &str) -> OpIR {
    OpIR {
        args: Some(vec![input.into()]),
        out: Some(out.into()),
        ..OpIR::new(OpKind::ClassmethodNew)
    }
}

fn cleanup_ret_void() -> OpIR {
    OpIR {
        ..OpIR::new(OpKind::RetVoid)
    }
}

fn cleanup_jump(label: i64) -> OpIR {
    OpIR {
        value: Some(label),
        ..OpIR::new(OpKind::Jump)
    }
}

fn cleanup_label(label: i64) -> OpIR {
    OpIR {
        value: Some(label),
        ..OpIR::new(OpKind::Label)
    }
}

fn cleanup_br_if(condition: &str, label: i64) -> OpIR {
    OpIR {
        args: Some(vec![condition.into()]),
        value: Some(label),
        ..OpIR::new(OpKind::BrIf)
    }
}

fn cleanup_owned_alias_function(name: &str, alias_kind: OpKind) -> FunctionIR {
    cleanup_oracle_function(
        name,
        &[],
        None,
        vec![
            OpIR {
                out: Some("borrowed".into()),
                ..OpIR::new(OpKind::ConstNone)
            },
            cleanup_classmethod_new("borrowed", "owner"),
            OpIR {
                args: Some(vec!["owner".into()]),
                out: Some("alias".into()),
                ..OpIR::new(alias_kind)
            },
            OpIR {
                args: Some(vec!["alias".into(), "borrowed".into()]),
                out: Some("alias_is_none".into()),
                ..OpIR::new(OpKind::Is)
            },
            cleanup_ret_void(),
        ],
    )
}

fn cleanup_result_store_function(name: &str, first_owner: &str, second_owner: &str) -> FunctionIR {
    cleanup_oracle_function(
        name,
        &[],
        None,
        vec![
            OpIR {
                out: Some("borrowed".into()),
                ..OpIR::new(OpKind::ConstNone)
            },
            cleanup_classmethod_new("borrowed", first_owner),
            OpIR {
                var: Some("local".into()),
                out: Some("first_result".into()),
                args: Some(vec![first_owner.into()]),
                ..OpIR::new(OpKind::StoreVar)
            },
            OpIR {
                var: Some("local".into()),
                out: Some("snapshot".into()),
                ..OpIR::new(OpKind::LoadVar)
            },
            cleanup_classmethod_new("borrowed", second_owner),
            OpIR {
                var: Some("local".into()),
                out: Some("second_result".into()),
                args: Some(vec![second_owner.into()]),
                ..OpIR::new(OpKind::StoreVar)
            },
            ret("snapshot"),
        ],
    )
}

fn cleanup_binding_shape_function(
    name: &str,
    var: Option<&str>,
    out: Option<&str>,
    result_snapshot: bool,
    labelled: bool,
) -> FunctionIR {
    let mut function = cleanup_result_store_function(name, "first_owner", "second_owner");
    function.ops[2].var = var.map(str::to_string);
    function.ops[2].out = out.map(str::to_string);
    function.ops[5].out = Some("none".into());
    if result_snapshot {
        function.ops.pop();
        function.ops.push(ret("first_result"));
        function.ops.remove(3); // Return the store's actual result, not a later load.
    }
    if labelled {
        let boundary = if result_snapshot { 3 } else { 4 };
        function.ops.insert(boundary, cleanup_jump(130));
        function.ops.insert(boundary + 1, cleanup_label(130));
    }
    function
}

#[test]
#[should_panic(expected = "unhandled preserved SimpleIR op `store_fast`")]
fn native_unhandled_binding_without_out_fails_closed() {
    let function = cleanup_oracle_function(
        "unsupported_binding",
        &["source"],
        Some(&["dyn"]),
        vec![
            OpIR {
                var: Some("local".into()),
                args: Some(vec!["source".into()]),
                ..OpIR::new(OpKind::StoreFast)
            },
            cleanup_ret_void(),
        ],
    );
    compile_selected_functions_direct(vec![function], &["unsupported_binding"]);
}

fn cleanup_integer_binding_function(
    name: &str,
    boxed_destination: bool,
    boxed_snapshot: bool,
    identity_result: bool,
) -> FunctionIR {
    let snapshot = "snapshot";
    let mut ops = vec![
        OpIR {
            out: Some("lhs".into()),
            value: Some(1_i64 << 31),
            ..OpIR::new(OpKind::ConstInt)
        },
        OpIR {
            out: Some("rhs".into()),
            value: Some(1_i64 << 31),
            ..OpIR::new(OpKind::ConstInt)
        },
        OpIR {
            args: Some(vec!["lhs".into(), "rhs".into()]),
            var: Some("wide".into()),
            out: Some("overflow".into()),
            ..OpIR::new(OpKind::CheckedMul)
        },
        OpIR {
            out: Some("none_value".into()),
            ..OpIR::new(OpKind::ConstNone)
        },
    ];
    if boxed_destination {
        ops.push(OpIR {
            var: Some("local".into()),
            args: Some(vec!["none_value".into()]),
            ..OpIR::new(OpKind::StoreVar)
        });
    }
    ops.push(OpIR {
        var: Some("local".into()),
        out: Some(snapshot.into()),
        args: Some(vec!["wide".into()]),
        ..OpIR::new(OpKind::StoreVar)
    });
    if identity_result {
        ops.extend([
            OpIR {
                var: Some("local".into()),
                out: Some("loaded".into()),
                ..OpIR::new(OpKind::LoadVar)
            },
            OpIR {
                args: Some(vec!["loaded".into(), snapshot.into()]),
                out: Some("same_object".into()),
                ..OpIR::new(OpKind::Is)
            },
        ]);
    }
    if boxed_destination {
        ops.push(OpIR {
            var: Some("local".into()),
            args: Some(vec!["none_value".into()]),
            ..OpIR::new(OpKind::StoreVar)
        });
    }
    ops.push(ret(if identity_result {
        "same_object"
    } else {
        snapshot
    }));
    cleanup_oracle_function(
        name,
        &[if boxed_snapshot { snapshot } else { "unused" }],
        Some(&["dyn"]),
        ops,
    )
}

#[test]
fn native_binding_emission_rejects_empty_and_reserved_destinations() {
    for destination in ["", "none"] {
        let function = cleanup_oracle_function(
            "invalid_binding",
            &["source"],
            Some(&["dyn"]),
            vec![
                OpIR {
                    var: Some(destination.into()),
                    args: Some(vec!["source".into()]),
                    ..OpIR::new(OpKind::StoreVar)
                },
                cleanup_ret_void(),
            ],
        );
        let error = molt_ir::ir::validate_function_transport_contract(&function)
            .expect_err("reserved and empty names cannot enter a compiled program");
        assert!(
            error.contains("store_var requires a non-empty, non-reserved binding destination"),
            "{error}"
        );
    }
}

#[test]
fn terminal_drops_cleanup_matrix_links_and_executes_once() {
    let rustc = rustc_path();

    let mut functions = vec![
        cleanup_oracle_function(
            "cleanup_dynamic_successors",
            &["condition"],
            Some(&["dyn"]),
            vec![
                cleanup_jump(10),
                cleanup_label(10),
                cleanup_classmethod_new("condition", "owner"),
                cleanup_br_if("condition", 20),
                cleanup_ret_void(),
                cleanup_label(20),
                OpIR {
                    out: Some("none_value".into()),
                    ..OpIR::new(OpKind::ConstNone)
                },
                OpIR {
                    args: Some(vec!["owner".into(), "none_value".into()]),
                    out: Some("owner_is_none".into()),
                    ..OpIR::new(OpKind::Is)
                },
                cleanup_ret_void(),
            ],
        ),
        cleanup_oracle_function(
            "cleanup_explicit_or_sibling",
            &["condition"],
            Some(&["dyn"]),
            vec![
                cleanup_classmethod_new("condition", "owner"),
                cleanup_br_if("condition", 30),
                OpIR {
                    args: Some(vec!["owner".into()]),
                    ..OpIR::new(OpKind::CustodyEnd)
                },
                cleanup_jump(40),
                cleanup_label(30),
                cleanup_jump(40),
                cleanup_label(40),
                cleanup_ret_void(),
            ],
        ),
        cleanup_oracle_function(
            "cleanup_common_predecessor",
            &["condition"],
            Some(&["dyn"]),
            vec![
                cleanup_classmethod_new("condition", "owner"),
                cleanup_br_if("condition", 50),
                cleanup_ret_void(),
                cleanup_label(50),
                cleanup_ret_void(),
            ],
        ),
        cleanup_oracle_function(
            "cleanup_return_transfer",
            &["condition"],
            Some(&["dyn"]),
            vec![
                cleanup_classmethod_new("condition", "owner"),
                cleanup_br_if("condition", 60),
                cleanup_ret_void(),
                cleanup_label(60),
                ret("owner"),
            ],
        ),
        cleanup_owned_alias_function("cleanup_transparent_copy", OpKind::Copy),
        cleanup_owned_alias_function("cleanup_binding_alias", OpKind::BindingAlias),
        cleanup_owned_alias_function("cleanup_box_alias", OpKind::Box),
        cleanup_owned_alias_function("cleanup_unbox_alias", OpKind::Unbox),
        cleanup_oracle_function(
            "cleanup_loop_rearm",
            &[],
            None,
            vec![
                OpIR {
                    out: Some("borrowed".into()),
                    ..OpIR::new(OpKind::ConstNone)
                },
                const_int("index", 0),
                const_int("limit", 2),
                const_int("one", 1),
                OpIR {
                    ..OpIR::new(OpKind::LoopStart)
                },
                OpIR {
                    args: Some(vec!["index".into(), "limit".into()]),
                    out: Some("keep_going".into()),
                    ..OpIR::new(OpKind::Lt)
                },
                OpIR {
                    args: Some(vec!["keep_going".into()]),
                    ..OpIR::new(OpKind::LoopBreakIfFalse)
                },
                cleanup_classmethod_new("borrowed", "loop_owner"),
                OpIR {
                    args: Some(vec!["index".into(), "one".into()]),
                    out: Some("index".into()),
                    ..OpIR::new(OpKind::Add)
                },
                OpIR {
                    ..OpIR::new(OpKind::LoopContinue)
                },
                OpIR {
                    ..OpIR::new(OpKind::LoopEnd)
                },
                cleanup_ret_void(),
            ],
        ),
        cleanup_oracle_function(
            "cleanup_return_borrowed",
            &["borrowed"],
            Some(&["dyn"]),
            vec![ret("borrowed")],
        ),
        cleanup_oracle_function(
            "cleanup_rebind_parameter",
            &["owner", "condition"],
            Some(&["dyn", "dyn"]),
            vec![
                cleanup_classmethod_new("owner", "owner"),
                cleanup_br_if("condition", 70),
                cleanup_ret_void(),
                cleanup_label(70),
                ret("owner"),
            ],
        ),
        cleanup_oracle_function(
            "cleanup_slot_snapshot_rebind",
            &[],
            None,
            vec![
                OpIR {
                    out: Some("borrowed".into()),
                    ..OpIR::new(OpKind::ConstNone)
                },
                cleanup_classmethod_new("borrowed", "first_owner"),
                OpIR {
                    var: Some("_bb1_arg0".into()),
                    args: Some(vec!["first_owner".into()]),
                    ..OpIR::new(OpKind::StoreVar)
                },
                OpIR {
                    var: Some("_bb1_arg0".into()),
                    out: Some("snapshot".into()),
                    ..OpIR::new(OpKind::LoadVar)
                },
                cleanup_classmethod_new("borrowed", "second_owner"),
                OpIR {
                    var: Some("_bb1_arg0".into()),
                    args: Some(vec!["second_owner".into()]),
                    ..OpIR::new(OpKind::StoreVar)
                },
                ret("snapshot"),
            ],
        ),
        cleanup_oracle_function(
            "cleanup_optional_rebind_return",
            &["owner", "condition"],
            Some(&["dyn", "dyn"]),
            vec![
                cleanup_br_if("condition", 80),
                cleanup_jump(90),
                cleanup_label(80),
                cleanup_classmethod_new("owner", "owner"),
                cleanup_jump(90),
                cleanup_label(90),
                ret("owner"),
            ],
        ),
        cleanup_oracle_function(
            "cleanup_iterator_multi_results",
            &["iterator"],
            Some(&["dyn"]),
            vec![
                OpIR {
                    args: Some(vec!["iterator".into()]),
                    var: Some("pair".into()),
                    out: Some("done".into()),
                    ..OpIR::new(OpKind::IterNextUnboxed)
                },
                cleanup_br_if("done", 10),
                OpIR {
                    args: Some(vec!["pair".into(), "left".into(), "right".into()]),
                    value: Some(2),
                    ..OpIR::new(OpKind::UnpackSequence)
                },
                ret("pair"),
                cleanup_label(10),
                ret("done"),
            ],
        ),
        cleanup_result_store_function(
            "cleanup_local_result_store_snapshot",
            "first_owner",
            "second_owner",
        ),
        cleanup_oracle_function(
            "cleanup_parameter_snapshot_rebind",
            &["owner"],
            Some(&["dyn"]),
            vec![
                OpIR {
                    args: Some(vec!["owner".into()]),
                    out: Some("snapshot".into()),
                    ..OpIR::new(OpKind::Copy)
                },
                cleanup_classmethod_new("owner", "owner"),
                ret("snapshot"),
            ],
        ),
        cleanup_result_store_function(
            "cleanup_mutable_source_result_store_snapshot",
            "owner",
            "owner",
        ),
        cleanup_binding_shape_function(
            "cleanup_binding_result_direct",
            Some("local"),
            Some("first_result"),
            true,
            false,
        ),
        cleanup_binding_shape_function(
            "cleanup_binding_result_labelled",
            Some("local"),
            Some("first_result"),
            true,
            true,
        ),
        cleanup_binding_shape_function(
            "cleanup_binding_out_only_direct",
            None,
            Some("local"),
            false,
            false,
        ),
        cleanup_binding_shape_function(
            "cleanup_binding_out_only_labelled",
            None,
            Some("local"),
            false,
            true,
        ),
        cleanup_binding_shape_function(
            "cleanup_binding_same_name_direct",
            Some("local"),
            Some("local"),
            false,
            false,
        ),
        cleanup_binding_shape_function(
            "cleanup_binding_same_name_labelled",
            Some("local"),
            Some("local"),
            false,
            true,
        ),
        cleanup_binding_shape_function(
            "cleanup_binding_none_result_direct",
            Some("local"),
            Some("none"),
            false,
            false,
        ),
        cleanup_binding_shape_function(
            "cleanup_binding_none_result_labelled",
            Some("local"),
            Some("none"),
            false,
            true,
        ),
        cleanup_integer_binding_function("cleanup_binding_raw_raw", false, false, false),
        cleanup_integer_binding_function("cleanup_binding_boxed_raw", true, false, false),
        cleanup_integer_binding_function("cleanup_binding_raw_boxed", false, true, false),
        cleanup_integer_binding_function("cleanup_binding_boxed_boxed", true, true, false),
        cleanup_oracle_function(
            "cleanup_binding_source_result",
            &["owner"],
            Some(&["dyn"]),
            vec![
                OpIR {
                    var: Some("local".into()),
                    out: Some("owner".into()),
                    args: Some(vec!["owner".into()]),
                    ..OpIR::new(OpKind::StoreVar)
                },
                cleanup_classmethod_new("owner", "owner"),
                OpIR {
                    var: Some("local".into()),
                    out: Some("snapshot".into()),
                    ..OpIR::new(OpKind::LoadVar)
                },
                ret("snapshot"),
            ],
        ),
        cleanup_integer_binding_function("cleanup_binding_shared_identity", true, true, true),
        cleanup_oracle_function(
            "cleanup_load_argument_precedence",
            &["borrowed"],
            Some(&["dyn"]),
            vec![
                cleanup_classmethod_new("borrowed", "first_owner"),
                cleanup_classmethod_new("borrowed", "metadata_owner"),
                OpIR {
                    args: Some(vec!["first_owner".into()]),
                    var: Some("metadata_owner".into()),
                    out: Some("snapshot".into()),
                    ..OpIR::new(OpKind::LoadVar)
                },
                ret("snapshot"),
            ],
        ),
        cleanup_oracle_function(
            "cleanup_checked_add_discard_value",
            &["lhs", "rhs"],
            Some(&["dyn", "dyn"]),
            vec![
                OpIR {
                    args: Some(vec!["lhs".into(), "rhs".into()]),
                    var: Some("none".into()),
                    out: Some("overflow".into()),
                    ..OpIR::new(OpKind::CheckedAdd)
                },
                ret("overflow"),
            ],
        ),
        cleanup_oracle_function(
            "cleanup_checked_mul_discard_value",
            &["lhs", "rhs"],
            Some(&["dyn", "dyn"]),
            vec![
                OpIR {
                    args: Some(vec!["lhs".into(), "rhs".into()]),
                    var: None,
                    out: Some("overflow".into()),
                    ..OpIR::new(OpKind::CheckedMul)
                },
                ret("overflow"),
            ],
        ),
        cleanup_oracle_function(
            "cleanup_checked_raw_discard_positions",
            &[],
            None,
            vec![
                OpIR {
                    out: Some("limb".into()),
                    value: Some(1_i64 << 31),
                    ..OpIR::new(OpKind::ConstInt)
                },
                OpIR {
                    args: Some(vec!["limb".into(), "limb".into()]),
                    var: Some("wide".into()),
                    out: Some("none".into()),
                    ..OpIR::new(OpKind::CheckedMul)
                },
                OpIR {
                    args: Some(vec!["wide".into(), "wide".into()]),
                    var: Some("none".into()),
                    out: Some("overflow".into()),
                    ..OpIR::new(OpKind::CheckedAdd)
                },
                ret("overflow"),
            ],
        ),
        cleanup_oracle_function(
            "cleanup_reserved_none_binding",
            &[],
            None,
            vec![
                OpIR {
                    args: Some(vec!["none".into()]),
                    var: Some("local".into()),
                    out: Some("snapshot".into()),
                    ..OpIR::new(OpKind::StoreVar)
                },
                cleanup_classmethod_new("none", "owner"),
                OpIR {
                    args: Some(vec!["owner".into()]),
                    var: Some("local".into()),
                    ..OpIR::new(OpKind::StoreVar)
                },
                OpIR {
                    args: Some(vec!["none".into()]),
                    var: Some("local".into()),
                    out: Some("cleared".into()),
                    ..OpIR::new(OpKind::StoreVar)
                },
                OpIR {
                    args: Some(vec!["snapshot".into(), "cleared".into()]),
                    out: Some("both_none".into()),
                    ..OpIR::new(OpKind::Is)
                },
                ret("both_none"),
            ],
        ),
        cleanup_oracle_function(
            "cleanup_reserved_none_load",
            &[],
            None,
            vec![
                OpIR {
                    var: Some("none".into()),
                    out: Some("snapshot".into()),
                    ..OpIR::new(OpKind::LoadVar)
                },
                ret("snapshot"),
            ],
        ),
        cleanup_oracle_function("cleanup_reserved_none_return", &[], None, vec![ret("none")]),
        cleanup_oracle_function(
            "cleanup_iterator_pair_absent",
            &["iterator"],
            Some(&["dyn"]),
            vec![
                OpIR {
                    args: Some(vec!["iterator".into()]),
                    out: None,
                    ..OpIR::new(OpKind::IterNext)
                },
                cleanup_ret_void(),
            ],
        ),
        cleanup_oracle_function(
            "cleanup_iterator_pair_none",
            &["iterator"],
            Some(&["dyn"]),
            vec![
                OpIR {
                    args: Some(vec!["iterator".into()]),
                    out: Some("none".into()),
                    ..OpIR::new(OpKind::IterNext)
                },
                cleanup_ret_void(),
            ],
        ),
    ];
    for (name, output) in [
        ("cleanup_borrowed_call_bound", Some("result")),
        ("cleanup_borrowed_call_absent", None),
        ("cleanup_borrowed_call_none", Some("none")),
    ] {
        functions.push(cleanup_oracle_function(
            name,
            &["source"],
            Some(&["dyn"]),
            vec![
                OpIR {
                    args: Some(vec!["source".into(), "none".into(), "none".into()]),
                    out: output.map(str::to_string),
                    s_value: Some("molt_dict_set".into()),
                    ..OpIR::new(OpKind::Call)
                },
                if output == Some("result") {
                    ret("result")
                } else {
                    cleanup_ret_void()
                },
            ],
        ));
    }
    for (names, kind) in [
        (
            [
                "cleanup_dict_set_bound",
                "cleanup_dict_set_absent",
                "cleanup_dict_set_none",
            ],
            OpKind::DictSet,
        ),
        (
            [
                "cleanup_dict_update_missing_bound",
                "cleanup_dict_update_missing_absent",
                "cleanup_dict_update_missing_none",
            ],
            OpKind::DictUpdateMissing,
        ),
    ] {
        for (name, output) in names.into_iter().zip([Some("result"), None, Some("none")]) {
            functions.push(cleanup_oracle_function(
                name,
                &["source"],
                Some(&["dyn"]),
                vec![
                    OpIR {
                        args: Some(vec!["source".into(), "none".into(), "none".into()]),
                        out: output.map(str::to_string),
                        ..OpIR::new(kind)
                    },
                    if output == Some("result") {
                        ret("result")
                    } else {
                        cleanup_ret_void()
                    },
                ],
            ));
        }
    }
    functions.push(cleanup_oracle_function(
        "cleanup_store_index_metadata",
        &["source"],
        Some(&["dyn"]),
        vec![
            OpIR {
                args: Some(vec!["source".into(), "none".into(), "none".into()]),
                out: Some("not_a_result".into()),
                ..OpIR::new(OpKind::StoreIndex)
            },
            cleanup_ret_void(),
        ],
    ));
    functions.push(cleanup_oracle_function(
        "cleanup_dict_set_temporary",
        &[],
        None,
        vec![
            cleanup_classmethod_new("none", "source"),
            OpIR {
                args: Some(vec!["source".into(), "none".into(), "none".into()]),
                out: Some("result".into()),
                ..OpIR::new(OpKind::DictSet)
            },
            ret("result"),
        ],
    ));
    for (name, kind, source_type, symbol, args) in [
        (
            "cleanup_dict_store_metadata",
            OpKind::StoreIndex,
            "dict",
            None,
            3,
        ),
        (
            "cleanup_list_int_store_discard",
            OpKind::Call,
            "dyn",
            Some("molt_list_int_setitem"),
            3,
        ),
        (
            "cleanup_del_index_metadata",
            OpKind::DelIndex,
            "dyn",
            None,
            2,
        ),
    ] {
        functions.push(cleanup_oracle_function(
            name,
            &["source"],
            Some(&[source_type]),
            vec![
                OpIR {
                    args: Some(
                        std::iter::once("source".into())
                            .chain(std::iter::repeat_n("none".into(), args - 1))
                            .collect(),
                    ),
                    // Statement out metadata is not a semantic result. Direct
                    // runtime calls use the reserved no-result spelling.
                    out: Some(
                        if symbol.is_some() {
                            "none"
                        } else {
                            "not_a_result"
                        }
                        .into(),
                    ),
                    s_value: symbol.map(str::to_string),
                    ..OpIR::new(kind)
                },
                cleanup_ret_void(),
            ],
        ));
    }
    for (names, kind, width) in [
        (
            [
                "cleanup_hash_dict_bound",
                "cleanup_hash_dict_absent",
                "cleanup_hash_dict_none",
            ],
            OpKind::DictNew,
            2,
        ),
        (
            [
                "cleanup_hash_set_bound",
                "cleanup_hash_set_absent",
                "cleanup_hash_set_none",
            ],
            OpKind::SetNew,
            1,
        ),
        (
            [
                "cleanup_hash_frozenset_bound",
                "cleanup_hash_frozenset_absent",
                "cleanup_hash_frozenset_none",
            ],
            OpKind::FrozensetNew,
            1,
        ),
    ] {
        for (name, output) in names.into_iter().zip([Some("result"), None, Some("none")]) {
            let args = (0..3)
                .flat_map(|_| {
                    if width == 2 {
                        vec!["source".into(), "none".into()]
                    } else {
                        vec!["source".into()]
                    }
                })
                .collect();
            functions.push(cleanup_oracle_function(
                name,
                &[],
                None,
                vec![
                    cleanup_classmethod_new("none", "source"),
                    OpIR {
                        args: Some(args),
                        out: output.map(str::to_string),
                        ..OpIR::new(kind)
                    },
                    if output == Some("result") {
                        ret("result")
                    } else {
                        cleanup_ret_void()
                    },
                ],
            ));
        }
    }
    for (name, kind, width) in [
        ("cleanup_hash_dict_raw", OpKind::DictNew, 2),
        ("cleanup_hash_set_raw", OpKind::SetNew, 1),
        ("cleanup_hash_frozenset_raw", OpKind::FrozensetNew, 1),
    ] {
        // Sources repeat across entries; `wider` first appears in a later
        // entry, so it is boxed only after the inserts that precede it.
        let sources: &[&str] = if width == 2 {
            &["wide", "wide", "wide", "wider", "wider", "wide"]
        } else {
            &["wide", "wide", "wider"]
        };
        let function = cleanup_oracle_function(
            name,
            &[],
            None,
            vec![
                OpIR {
                    value: Some(1_i64 << 31),
                    out: Some("limb".into()),
                    ..OpIR::new(OpKind::ConstInt)
                },
                OpIR {
                    args: Some(vec!["limb".into(), "limb".into()]),
                    var: Some("wide".into()),
                    out: Some("none".into()),
                    ..OpIR::new(OpKind::CheckedMul)
                },
                OpIR {
                    args: Some(vec!["wide".into(), "limb".into()]),
                    var: Some("wider".into()),
                    out: Some("none".into()),
                    ..OpIR::new(OpKind::CheckedAdd)
                },
                OpIR {
                    args: Some(sources.iter().map(|name| name.to_string()).collect()),
                    out: Some("result".into()),
                    ..OpIR::new(kind)
                },
                ret("result"),
            ],
        );
        functions.push(function);
    }
    for (name, kind, empty_args) in [
        ("cleanup_copy_join_metadata_absent", OpKind::CopyVar, false),
        ("cleanup_copy_join_metadata_empty", OpKind::CopyVar, true),
        ("cleanup_load_join_metadata_absent", OpKind::LoadVar, false),
        ("cleanup_load_join_metadata_empty", OpKind::LoadVar, true),
    ] {
        functions.push(cleanup_oracle_function(
            name,
            &["_bb1_arg0", "source"],
            Some(&["dyn", "dyn"]),
            vec![
                OpIR {
                    value: Some(80),
                    ..OpIR::new(OpKind::TryStart)
                },
                OpIR {
                    var: Some("_bb1_arg0".into()),
                    args: Some(vec!["source".into()]),
                    out: Some("snapshot".into()),
                    ..OpIR::new(kind)
                },
                OpIR {
                    value: Some(80),
                    ..OpIR::new(OpKind::TryEnd)
                },
                OpIR {
                    ..OpIR::new(OpKind::ExceptionPop)
                },
                OpIR {
                    var: Some("_bb1_arg0".into()),
                    args: empty_args.then(Vec::new),
                    out: Some("result".into()),
                    ..OpIR::new(kind)
                },
                ret("result"),
                cleanup_label(80),
                ret("_bb1_arg0"),
            ],
        ));
    }
    functions.push(cleanup_oracle_function(
        "cleanup_phi_join_metadata",
        &["_bb1_arg0", "source"],
        Some(&["dyn", "dyn"]),
        vec![
            OpIR {
                args: Some(vec!["_bb1_arg0".into()]),
                ..OpIR::new(OpKind::If)
            },
            OpIR {
                ..OpIR::new(OpKind::Else)
            },
            OpIR {
                ..OpIR::new(OpKind::EndIf)
            },
            OpIR {
                args: Some(vec!["source".into(), "source".into()]),
                out: Some("merged".into()),
                ..OpIR::new(OpKind::Phi)
            },
            OpIR {
                var: Some("_bb1_arg0".into()),
                args: Some(vec!["source".into()]),
                out: Some("snapshot".into()),
                ..OpIR::new(OpKind::LoadVar)
            },
            ret("_bb1_arg0"),
        ],
    ));
    for (name, result) in [
        ("cleanup_iterator_discard", "done"),
        ("cleanup_iterator_take", "value"),
    ] {
        functions.push(cleanup_oracle_function(
            name,
            &["iterator"],
            Some(&["dyn"]),
            vec![
                const_int("one", 1),
                const_int("zero", 0),
                OpIR {
                    args: Some(vec!["iterator".into()]),
                    out: Some("pair".into()),
                    ..OpIR::new(OpKind::IterNext)
                },
                OpIR {
                    args: Some(vec!["pair".into(), "one".into()]),
                    out: Some("done".into()),
                    ..OpIR::new(OpKind::Index)
                },
                cleanup_br_if("done", 10),
                OpIR {
                    args: Some(vec!["pair".into(), "zero".into()]),
                    out: Some("value".into()),
                    ..OpIR::new(OpKind::Index)
                },
                ret(result),
                cleanup_label(10),
                ret("done"),
            ],
        ));
    }
    assert!(
        functions
            .iter()
            .flat_map(|function| &function.ops)
            .all(|op| op.kind != OpKind::DropInserted),
        "feed source operations to the terminal drop phase"
    );

    // The independently linked C harness passes and receives boxed Python
    // words. Freeze those external signatures even when a local body proves
    // a narrower machine carrier for its arguments or result.
    let mut context = NativeBackendModuleContext::default();
    for function in &functions {
        let source_signature = function.function_signature().unwrap();
        let word = crate::tir::types::TirType::DynBox;
        context.function_linkage_abis.insert(
            function.name.clone(),
            molt_ir::linkage_abi::NativeFunctionLinkageAbi {
                param_types: vec![word.clone(); source_signature.arity],
                return_type: source_signature.returns_value.then_some(word),
                return_availability: Default::default(),
                parameter_custody: function.parameter_custody.clone(),
                source_signature,
            },
        );
    }
    let names: Vec<_> = functions
        .iter()
        .map(|function| function.name.clone())
        .collect();
    let names: Vec<_> = names.iter().map(String::as_str).collect();
    let backend = compile_final_functions(finalize_through_tir(functions), &names, Some(context));
    let object_bytes = emit_direct_object(backend);
    assert!(!object_bytes.is_empty());
    assert!(
        object_contains(&object_bytes, b"molt_dec_ref_obj"),
        "cleanup oracle object must carry the executable release relocation"
    );

    let provider_source = r#"#![no_std]
use core::sync::atomic::{AtomicU64, Ordering};

const MAX_OWNERS: usize = 64;
const PTR_TAG: u64 = @PTR_TAG@;
const INT_TAG: u64 = @INT_TAG@;
const INT_MASK: u64 = @INT_MASK@;
const BOXED_FALSE: u64 = @BOXED_FALSE@;
const BOXED_TRUE: u64 = @BOXED_TRUE@;
const BOXED_NONE: u64 = @BOXED_NONE@;
static ALLOCATIONS: AtomicU64 = AtomicU64::new(0);
static INC_REFS: AtomicU64 = AtomicU64::new(0);
static DEC_REFS: AtomicU64 = AtomicU64::new(0);
static LIVE_REFS: AtomicU64 = AtomicU64::new(0);
// The thread record prefix compiled code addresses (molt_codegen_abi THREAD_RECORD_*).
@THREAD_RECORD_STORAGE@
static WORK_WORD: core::sync::atomic::AtomicU32 = core::sync::atomic::AtomicU32::new(0);
static LIMIT: AtomicU64 = AtomicU64::new(1000);
static mut EXCEPTION_PENDING_RECORD: FixtureThreadRecord = FixtureThreadRecord::new();
static HASH_FAIL_ALLOC: AtomicU64 = AtomicU64::new(0);
static HASH_FAIL_INSERT: AtomicU64 = AtomicU64::new(0);
static HASH_INSERTS: AtomicU64 = AtomicU64::new(0);
static HASH_ERROR: AtomicU64 = AtomicU64::new(0);
static HASH_BOXES: AtomicU64 = AtomicU64::new(0);
static mut TOKENS: [u64; MAX_OWNERS] = [0; MAX_OWNERS];
static mut REFS: [u64; MAX_OWNERS] = [0; MAX_OWNERS];
/// Bytes of zeroed header before each owner's address.
const OWNER_HEADER_BYTES: u64 = 32;
static mut OWNER_HEADERS: [[u64; 8]; MAX_OWNERS] = [[0; 8]; MAX_OWNERS];
static mut INTEGERS: [i64; MAX_OWNERS] = [0; MAX_OWNERS];

#[export_name = "@GENERATED_OBJECT_ABI_SYMBOL@"]
pub static GENERATED_OBJECT_ABI: u8 = 0;

fn owner_index(value: u64) -> Option<usize> {
    let allocated = ALLOCATIONS.load(Ordering::SeqCst) as usize;
    let mut index = 0;
    while index < allocated {
        if unsafe { TOKENS[index] } == value {
            return Some(index);
        }
        index += 1;
    }
    None
}

#[no_mangle]
pub extern "C" fn cleanup_oracle_reset() {
    assert_eq!(LIVE_REFS.load(Ordering::SeqCst), 0, "reset with leaked owner references");
    let mut index = 0;
    while index < MAX_OWNERS {
        unsafe {
            TOKENS[index] = 0;
            REFS[index] = 0;
        }
        index += 1;
    }
    ALLOCATIONS.store(0, Ordering::SeqCst);
    INC_REFS.store(0, Ordering::SeqCst);
    DEC_REFS.store(0, Ordering::SeqCst);
    HASH_FAIL_ALLOC.store(0, Ordering::SeqCst);
    HASH_FAIL_INSERT.store(0, Ordering::SeqCst);
    HASH_INSERTS.store(0, Ordering::SeqCst);
    HASH_ERROR.store(0, Ordering::SeqCst);
    HASH_BOXES.store(0, Ordering::SeqCst);
    unsafe { *FixtureThreadRecord::pending(core::ptr::addr_of_mut!(EXCEPTION_PENDING_RECORD)) = 0; }
}

#[no_mangle]
pub extern "C" fn cleanup_oracle_allocations() -> u64 { ALLOCATIONS.load(Ordering::SeqCst) }
#[no_mangle]
pub extern "C" fn cleanup_oracle_inc_refs() -> u64 { INC_REFS.load(Ordering::SeqCst) }
#[no_mangle]
pub extern "C" fn cleanup_oracle_dec_refs() -> u64 { DEC_REFS.load(Ordering::SeqCst) }
#[no_mangle]
pub extern "C" fn cleanup_oracle_live_refs() -> u64 { LIVE_REFS.load(Ordering::SeqCst) }
#[no_mangle]
pub extern "C" fn cleanup_oracle_owner(index: u64) -> u64 {
    assert!(index < ALLOCATIONS.load(Ordering::SeqCst));
    unsafe { TOKENS[index as usize] }
}

#[export_name = "molt_classmethod_new@EXECUTION_SUFFIX@"]
pub extern "C" fn attached_molt_classmethod_new(_context: u64, _arg0: u64) -> u64 {
    assert_eq!(_context, fixed_execution_context(), "wrong attached context");
    molt_classmethod_new(_arg0)
}
pub fn molt_classmethod_new(_: u64) -> u64 {
    let index = ALLOCATIONS.fetch_add(1, Ordering::SeqCst) as usize;
    assert!(index < MAX_OWNERS, "cleanup oracle owner table exhausted");
    // Each owner addresses zeroed memory, so a compiled header read (the
    // inline sequence iterator step reads the type id) sees type id 0, an
    // object no inline fast path admits, and takes the modeled runtime entry.
    let slot = unsafe { core::ptr::addr_of!(OWNER_HEADERS[index]) as u64 };
    let token = PTR_TAG | (slot + OWNER_HEADER_BYTES);
    unsafe {
        TOKENS[index] = token;
        REFS[index] = 1;
    }
    LIVE_REFS.fetch_add(1, Ordering::SeqCst);
    token
}

#[export_name = "molt_inc_ref_obj@EXECUTION_SUFFIX@"]
pub extern "C" fn attached_molt_inc_ref_obj(_context: u64, _arg0: u64)  {
    assert_eq!(_context, fixed_execution_context(), "wrong attached context");
    molt_inc_ref_obj(_arg0)
}
pub fn molt_inc_ref_obj(value: u64)  {
    let Some(index) = owner_index(value) else { return; };
    unsafe {
        assert_ne!(REFS[index], 0, "retain after final release");
        REFS[index] += 1;
    }
    INC_REFS.fetch_add(1, Ordering::SeqCst);
    LIVE_REFS.fetch_add(1, Ordering::SeqCst);
}

// Lifecycle allocation and terminal free (object_lifecycle): the
// fixture has no allocator and no planned objects, so an allocation
// takes its runtime miss and no release frees inline.
#[export_name = "molt_heap_alloc@EXECUTION_SUFFIX@"]
pub extern "C" fn attached_molt_heap_alloc(_context: u64, _bytes: u64) -> u64 {
    0
}
#[export_name = "molt_heap_free@EXECUTION_SUFFIX@"]
pub extern "C" fn attached_molt_heap_free(_context: u64, _object: u64) {
    unreachable!("a fixture object is never freed inline")
}
#[export_name = "molt_dec_ref_obj@EXECUTION_SUFFIX@"]
pub extern "C" fn attached_molt_dec_ref_obj(_context: u64, _arg0: u64)  {
    assert_eq!(_context, fixed_execution_context(), "wrong attached context");
    molt_dec_ref_obj(_arg0)
}
pub fn molt_dec_ref_obj(value: u64)  {
    let Some(index) = owner_index(value) else { return; };
    unsafe {
        assert_ne!(REFS[index], 0, "duplicate owner release");
        REFS[index] -= 1;
    }
    DEC_REFS.fetch_add(1, Ordering::SeqCst);
    LIVE_REFS.fetch_sub(1, Ordering::SeqCst);
}

#[export_name = "molt_dec_ref@EXECUTION_SUFFIX@"]
pub extern "C" fn attached_molt_dec_ref(_context: u64, _arg0: u64)  {
    assert_eq!(_context, fixed_execution_context(), "wrong attached context");
    molt_dec_ref(_arg0)
}
pub fn molt_dec_ref(value: u64)  { molt_dec_ref_obj(value); }
// Providers model ABI owner credits and failure boundaries, not hash semantics.
fn hash_failure(code: u64) -> u64 {
    assert_eq!(HASH_ERROR.swap(code, Ordering::SeqCst), 0, "original exception overwritten");
    unsafe { *FixtureThreadRecord::pending(core::ptr::addr_of_mut!(EXCEPTION_PENDING_RECORD)) = 1; }
    BOXED_NONE
}
fn hash_insert(value: u64, operands: &[u64]) -> u64 {
    assert_eq!(unsafe { *FixtureThreadRecord::pending(core::ptr::addr_of_mut!(EXCEPTION_PENDING_RECORD)) }, 0, "insert after failed predecessor");
    let index = owner_index(value).expect("insert requires allocated hash container");
    assert_ne!(unsafe { REFS[index] }, 0, "insert into released container");
    for &operand in operands {
        if let Some(index) = owner_index(operand) {
            assert_ne!(unsafe { REFS[index] }, 0, "insert borrowed a released operand");
        }
    }
    let insertion = HASH_INSERTS.fetch_add(1, Ordering::SeqCst) + 1;
    if HASH_FAIL_INSERT.load(Ordering::SeqCst) == insertion { hash_failure(100 + insertion) }
    else { value }
}
fn hash_new() -> u64 {
    if HASH_FAIL_ALLOC.load(Ordering::SeqCst) != 0 { hash_failure(71) }
    else { molt_classmethod_new(BOXED_NONE) }
}
#[no_mangle]
pub extern "C" fn cleanup_hash_mode(allocate: u64, insert: u64) {
    HASH_FAIL_ALLOC.store(allocate, Ordering::SeqCst);
    HASH_FAIL_INSERT.store(insert, Ordering::SeqCst);
}
#[no_mangle]
pub extern "C" fn cleanup_hash_inserts() -> u64 { HASH_INSERTS.load(Ordering::SeqCst) }
#[no_mangle]
pub extern "C" fn cleanup_hash_error() -> u64 { HASH_ERROR.load(Ordering::SeqCst) }
#[no_mangle]
pub extern "C" fn cleanup_hash_boxes() -> u64 { HASH_BOXES.load(Ordering::SeqCst) }
#[export_name = "molt_dict_set@EXECUTION_SUFFIX@"]
pub extern "C" fn attached_molt_dict_set(_context: u64, _arg0: u64, _arg1: u64, _arg2: u64) -> u64 {
    assert_eq!(_context, fixed_execution_context(), "wrong attached context");
    molt_dict_set(_arg0, _arg1, _arg2)
}
pub fn molt_dict_set(value: u64, key: u64, item: u64) -> u64 { hash_insert(value, &[key, item]) }
#[export_name = "molt_setitem_method@EXECUTION_SUFFIX@"]
pub extern "C" fn attached_molt_setitem_method(_context: u64, _arg0: u64, _arg1: u64, _arg2: u64) -> u64 {
    assert_eq!(_context, fixed_execution_context(), "wrong attached context");
    molt_setitem_method(_arg0, _arg1, _arg2)
}
pub fn molt_setitem_method(value: u64, _: u64, _: u64) -> u64 { value }
#[export_name = "molt_dict_setitem@EXECUTION_SUFFIX@"]
pub extern "C" fn attached_molt_dict_setitem(_context: u64, _arg0: u64, _arg1: u64, _arg2: u64) -> u64 {
    assert_eq!(_context, fixed_execution_context(), "wrong attached context");
    molt_dict_setitem(_arg0, _arg1, _arg2)
}
pub fn molt_dict_setitem(value: u64, _: u64, _: u64) -> u64 { value }
#[export_name = "molt_list_int_setitem@EXECUTION_SUFFIX@"]
pub extern "C" fn attached_molt_list_int_setitem(_context: u64, _arg0: u64, _arg1: u64, _arg2: u64) -> u64 {
    assert_eq!(_context, fixed_execution_context(), "wrong attached context");
    molt_list_int_setitem(_arg0, _arg1, _arg2)
}
pub fn molt_list_int_setitem(value: u64, _: u64, _: u64) -> u64 { value }
#[export_name = "molt_delitem_method@EXECUTION_SUFFIX@"]
pub extern "C" fn attached_molt_delitem_method(_context: u64, _arg0: u64, _arg1: u64) -> u64 {
    assert_eq!(_context, fixed_execution_context(), "wrong attached context");
    molt_delitem_method(_arg0, _arg1)
}
pub fn molt_delitem_method(value: u64, _: u64) -> u64 { value }
#[export_name = "molt_dict_update_missing@EXECUTION_SUFFIX@"]
pub extern "C" fn attached_molt_dict_update_missing(_context: u64, _arg0: u64, _arg1: u64, _arg2: u64) -> u64 {
    assert_eq!(_context, fixed_execution_context(), "wrong attached context");
    molt_dict_update_missing(_arg0, _arg1, _arg2)
}
pub fn molt_dict_update_missing(value: u64, _: u64, _: u64) -> u64 { value }
#[export_name = "molt_dict_literal@EXECUTION_SUFFIX@"]
pub unsafe extern "C" fn attached_molt_dict_literal(_context: u64, _arg0: *const u64, _arg1: *const u64, _arg2: u64) -> u64 {
    assert_eq!(_context, fixed_execution_context(), "wrong attached context");
    unsafe { molt_dict_literal(_arg0, _arg1, _arg2) }
}
pub unsafe fn molt_dict_literal(keys: *const u64, values: *const u64, len: u64) -> u64 {
    let result = hash_new();
    if *FixtureThreadRecord::pending(core::ptr::addr_of_mut!(EXCEPTION_PENDING_RECORD)) != 0 { return result; }
    for index in 0..len as usize {
        hash_insert(result, &[*keys.add(index), *values.add(index)]);
        if *FixtureThreadRecord::pending(core::ptr::addr_of_mut!(EXCEPTION_PENDING_RECORD)) != 0 {
            molt_dec_ref_obj(result);
            return BOXED_NONE;
        }
    }
    result
}
#[export_name = "molt_set_new@EXECUTION_SUFFIX@"]
pub extern "C" fn attached_molt_set_new(_context: u64, _arg0: u64) -> u64 {
    assert_eq!(_context, fixed_execution_context(), "wrong attached context");
    molt_set_new(_arg0)
}
pub fn molt_set_new(_: u64) -> u64 { hash_new() }
#[export_name = "molt_frozenset_new@EXECUTION_SUFFIX@"]
pub extern "C" fn attached_molt_frozenset_new(_context: u64, _arg0: u64) -> u64 {
    assert_eq!(_context, fixed_execution_context(), "wrong attached context");
    molt_frozenset_new(_arg0)
}
pub fn molt_frozenset_new(_: u64) -> u64 { hash_new() }
#[export_name = "molt_set_add@EXECUTION_SUFFIX@"]
pub extern "C" fn attached_molt_set_add(_context: u64, _arg0: u64, _arg1: u64) -> u64 {
    assert_eq!(_context, fixed_execution_context(), "wrong attached context");
    molt_set_add(_arg0, _arg1)
}
pub fn molt_set_add(value: u64, key: u64) -> u64 { hash_insert(value, &[key]); BOXED_NONE }
#[export_name = "molt_frozenset_add@EXECUTION_SUFFIX@"]
pub extern "C" fn attached_molt_frozenset_add(_context: u64, _arg0: u64, _arg1: u64) -> u64 {
    assert_eq!(_context, fixed_execution_context(), "wrong attached context");
    molt_frozenset_add(_arg0, _arg1)
}
pub fn molt_frozenset_add(value: u64, key: u64) -> u64 { hash_insert(value, &[key]); BOXED_NONE }
#[export_name = "molt_raise_recursion_error@EXECUTION_SUFFIX@"]
pub extern "C" fn attached_molt_raise_recursion_error(_context: u64) -> u64 {
    assert_eq!(_context, fixed_execution_context(), "wrong attached context");
    molt_raise_recursion_error()
}
pub fn molt_raise_recursion_error() -> u64 { panic!("unexpected recursion failure") }
// These providers model only the owned-result ABI, not iterator semantics.
// The input token represents the materialized pair and must retain its identity.
#[export_name = "molt_iter_next_unboxed@EXECUTION_SUFFIX@"]
pub unsafe extern "C" fn attached_molt_iter_next_unboxed(_context: u64, _arg0: u64, _arg1: u64) -> u64 {
    assert_eq!(_context, fixed_execution_context(), "wrong attached context");
    unsafe { molt_iter_next_unboxed(_arg0, _arg1) }
}
pub unsafe fn molt_iter_next_unboxed(pair: u64, output: u64) -> u64 {
    if pair == BOXED_NONE {
        *(output as *mut u64) = BOXED_NONE;
        return BOXED_TRUE;
    }
    molt_inc_ref_obj(pair);
    *(output as *mut u64) = pair;
    BOXED_FALSE
}
#[export_name = "molt_iter_next@EXECUTION_SUFFIX@"]
pub extern "C" fn attached_molt_iter_next(_context: u64, _arg0: u64) -> u64 {
    assert_eq!(_context, fixed_execution_context(), "wrong attached context");
    molt_iter_next(_arg0)
}
pub fn molt_iter_next(iterator: u64) -> u64 { molt_classmethod_new(iterator) }
#[export_name = "molt_unpack_sequence@EXECUTION_SUFFIX@"]
pub unsafe extern "C" fn attached_molt_unpack_sequence(_context: u64, _arg0: u64, _arg1: u64, _arg2: u64) -> u64 {
    assert_eq!(_context, fixed_execution_context(), "wrong attached context");
    unsafe { molt_unpack_sequence(_arg0, _arg1, _arg2) }
}
pub unsafe fn molt_unpack_sequence(pair: u64, count: u64, output: u64) -> u64 {
    let index = owner_index(pair).expect("unpack must observe the materialized pair");
    assert_ne!(REFS[index], 0, "unpack read a released pair");
    assert_eq!(count, 2);
    let output = output as *mut u64;
    *output = molt_classmethod_new(BOXED_NONE);
    *output.add(1) = molt_classmethod_new(BOXED_NONE);
    BOXED_NONE
}
#[export_name = "molt_exception_pending@EXECUTION_SUFFIX@"]
pub extern "C" fn attached_molt_exception_pending(_context: u64) -> u64 {
    assert_eq!(_context, fixed_execution_context(), "wrong attached context");
    molt_exception_pending()
}
pub fn molt_exception_pending() -> u64 { unsafe { *FixtureThreadRecord::pending(core::ptr::addr_of_mut!(EXCEPTION_PENDING_RECORD)) as u64 } }
#[export_name = "molt_exception_frame_origin@EXECUTION_SUFFIX@"]
pub extern "C" fn cleanup_exception_origin(context: u64, homes: u64) -> u64 {
    assert_eq!(context, fixed_execution_context());
    assert_eq!(homes, 0, "these inherited fixtures have no local frame homes");
    assert_ne!(molt_exception_pending(), 0);
    BOXED_NONE
}
fn fixture_thread_record() -> u64 {
    unsafe { *FixtureThreadRecord::work(core::ptr::addr_of_mut!(EXCEPTION_PENDING_RECORD)) = core::ptr::addr_of!(WORK_WORD) as u64; *FixtureThreadRecord::limit(core::ptr::addr_of_mut!(EXCEPTION_PENDING_RECORD)) = core::ptr::addr_of!(LIMIT) as u64; } core::ptr::addr_of!(EXCEPTION_PENDING_RECORD) as u64
}
#[export_name = "molt_async_work_poll_and_exception_pending@EXECUTION_SUFFIX@"]
pub extern "C" fn attached_molt_async_work_poll_and_exception_pending(_context: u64) -> u64 {
    assert_eq!(_context, fixed_execution_context(), "wrong attached context");
    molt_async_work_poll_and_exception_pending()
}
pub fn molt_async_work_poll_and_exception_pending() -> u64 { molt_exception_pending() }
#[export_name = "molt_exception_pop@EXECUTION_SUFFIX@"]
pub extern "C" fn attached_molt_exception_pop(_context: u64) -> u64 {
    assert_eq!(_context, fixed_execution_context(), "wrong attached context");
    molt_exception_pop()
}
pub fn molt_exception_pop() -> u64 { BOXED_NONE }
#[export_name = "molt_is@EXECUTION_SUFFIX@"]
pub extern "C" fn attached_molt_is(_context: u64, _arg0: u64, _arg1: u64) -> u64 {
    assert_eq!(_context, fixed_execution_context(), "wrong attached context");
    molt_is(_arg0, _arg1)
}
pub fn molt_is(lhs: u64, rhs: u64) -> u64 {
    for value in [lhs, rhs] {
        if let Some(index) = owner_index(value) {
            assert_ne!(unsafe { REFS[index] }, 0, "identity read after final release");
        }
    }
    // Runtime identity compares object bits, not equal integer payloads. It
    // borrows both operands and returns an immediate Boolean without credits.
    if lhs == rhs { BOXED_TRUE } else { BOXED_FALSE }
}
#[export_name = "molt_is_truthy@EXECUTION_SUFFIX@"]
pub extern "C" fn attached_molt_is_truthy(_context: u64, _arg0: u64) -> u64 {
    assert_eq!(_context, fixed_execution_context(), "wrong attached context");
    molt_is_truthy(_arg0)
}
pub fn molt_is_truthy(value: u64) -> u64 {
    u64::from(value != BOXED_FALSE)
}
#[export_name = "molt_int_from_i64@EXECUTION_SUFFIX@"]
pub extern "C" fn attached_molt_int_from_i64(_context: u64, _arg0: i64) -> u64 {
    assert_eq!(_context, fixed_execution_context(), "wrong attached context");
    molt_int_from_i64(_arg0)
}
pub fn molt_int_from_i64(value: i64) -> u64 {
    if (@BOX_INLINE_MIN@..=@BOX_INLINE_MAX@).contains(&value) {
        INT_TAG | ((value as u64) & INT_MASK)
    } else {
        // A mint is a fixed allocation: it never returns failure.
        HASH_BOXES.fetch_add(1, Ordering::SeqCst);
        let token = molt_classmethod_new(BOXED_NONE);
        unsafe { INTEGERS[owner_index(token).unwrap()] = value; }
        token
    }
}
#[no_mangle]
pub extern "C" fn cleanup_oracle_integer(token: u64) -> i64 {
    let index = owner_index(token).expect("full-width integer must be heap boxed");
    unsafe {
        assert_ne!(REFS[index], 0, "read after final release");
        INTEGERS[index]
    }
}
#[export_name = "molt_lt@EXECUTION_SUFFIX@"]
pub extern "C" fn attached_molt_lt(_context: u64, _arg0: u64, _arg1: u64) -> u64 {
    assert_eq!(_context, fixed_execution_context(), "wrong attached context");
    molt_lt(_arg0, _arg1)
}
pub fn molt_lt(lhs: u64, rhs: u64) -> u64 {
    if (lhs & INT_MASK) < (rhs & INT_MASK) { BOXED_TRUE } else { BOXED_FALSE }
}
#[export_name = "molt_add@EXECUTION_SUFFIX@"]
pub extern "C" fn attached_molt_add(_context: u64, _arg0: u64, _arg1: u64) -> u64 {
    assert_eq!(_context, fixed_execution_context(), "wrong attached context");
    molt_add(_arg0, _arg1)
}
pub fn molt_add(lhs: u64, rhs: u64) -> u64 {
    molt_int_from_i64(integer_value(lhs) + integer_value(rhs))
}
#[export_name = "molt_mul@EXECUTION_SUFFIX@"]
pub extern "C" fn attached_molt_mul(_context: u64, _arg0: u64, _arg1: u64) -> u64 {
    assert_eq!(_context, fixed_execution_context(), "wrong attached context");
    molt_mul(_arg0, _arg1)
}
pub fn molt_mul(lhs: u64, rhs: u64) -> u64 {
    molt_int_from_i64(integer_value(lhs) * integer_value(rhs))
}
fn integer_value(bits: u64) -> i64 {
    if let Some(index) = owner_index(bits) {
        unsafe { assert_ne!(REFS[index], 0); INTEGERS[index] }
    } else {
        let payload = bits & INT_MASK;
        if payload & ((INT_MASK + 1) >> 1) != 0 {
            (payload as i64) - ((INT_MASK + 1) as i64)
        } else {
            payload as i64
        }
    }
}

// This isolated provider has no runtime execution attachment or lease.
#[export_name = "molt_refcount_admission@EXECUTION_SUFFIX@"]
pub extern "C" fn attached_molt_refcount_admission(_context: u64) -> u64 {
    assert_eq!(_context, fixed_execution_context(), "wrong attached context");
    molt_refcount_admission()
}
pub fn molt_refcount_admission() -> u64 { 0 }
"#
    .replace(
        "@GENERATED_OBJECT_ABI_SYMBOL@",
        molt_codegen_abi::GENERATED_OBJECT_ABI_SYMBOL,
    )
    .replace(
        "@PTR_TAG@",
        &(molt_codegen_abi::box_ptr_bits(0) as u64).to_string(),
    )
    .replace(
        "@INT_TAG@",
        &(molt_codegen_abi::box_int_bits(0) as u64).to_string(),
    )
    .replace("@INT_MASK@", &molt_codegen_abi::INT_MASK.to_string())
    .replace(
        "@BOXED_NONE@",
        &(molt_codegen_abi::box_none_bits() as u64).to_string(),
    )
    .replace(
        "@BOXED_FALSE@",
        &(molt_codegen_abi::box_bool_bits(0) as u64).to_string(),
    )
    .replace(
        "@BOXED_TRUE@",
        &(molt_codegen_abi::box_bool_bits(1) as u64).to_string(),
    );
    let harness_source = r#"extern "C" { fn fixed_execution_context() -> u64;
    #[link_name = "cleanup_dynamic_successors@EXECUTION_SUFFIX@"] fn cleanup_dynamic_successors(_context: u64, condition: u64);
    #[link_name = "cleanup_explicit_or_sibling@EXECUTION_SUFFIX@"] fn cleanup_explicit_or_sibling(_context: u64, condition: u64);
    #[link_name = "cleanup_common_predecessor@EXECUTION_SUFFIX@"] fn cleanup_common_predecessor(_context: u64, condition: u64);
    #[link_name = "cleanup_return_transfer@EXECUTION_SUFFIX@"] fn cleanup_return_transfer(_context: u64, condition: u64) -> u64;
    #[link_name = "cleanup_transparent_copy@EXECUTION_SUFFIX@"] fn cleanup_transparent_copy(_context: u64);
    #[link_name = "cleanup_binding_alias@EXECUTION_SUFFIX@"] fn cleanup_binding_alias(_context: u64);
    #[link_name = "cleanup_box_alias@EXECUTION_SUFFIX@"] fn cleanup_box_alias(_context: u64);
    #[link_name = "cleanup_unbox_alias@EXECUTION_SUFFIX@"] fn cleanup_unbox_alias(_context: u64);
    #[link_name = "cleanup_loop_rearm@EXECUTION_SUFFIX@"] fn cleanup_loop_rearm(_context: u64);
    #[link_name = "cleanup_return_borrowed@EXECUTION_SUFFIX@"] fn cleanup_return_borrowed(_context: u64, borrowed: u64) -> u64;
    #[link_name = "cleanup_rebind_parameter@EXECUTION_SUFFIX@"] fn cleanup_rebind_parameter(_context: u64, owner: u64, condition: u64) -> u64;
    #[link_name = "cleanup_slot_snapshot_rebind@EXECUTION_SUFFIX@"] fn cleanup_slot_snapshot_rebind(_context: u64) -> u64;
    #[link_name = "cleanup_optional_rebind_return@EXECUTION_SUFFIX@"] fn cleanup_optional_rebind_return(_context: u64, owner: u64, condition: u64) -> u64;
    #[link_name = "cleanup_iterator_multi_results@EXECUTION_SUFFIX@"] fn cleanup_iterator_multi_results(_context: u64, iterator: u64) -> u64;
    #[link_name = "cleanup_local_result_store_snapshot@EXECUTION_SUFFIX@"] fn cleanup_local_result_store_snapshot(_context: u64) -> u64;
    #[link_name = "cleanup_parameter_snapshot_rebind@EXECUTION_SUFFIX@"] fn cleanup_parameter_snapshot_rebind(_context: u64, owner: u64) -> u64;
    #[link_name = "cleanup_mutable_source_result_store_snapshot@EXECUTION_SUFFIX@"] fn cleanup_mutable_source_result_store_snapshot(_context: u64) -> u64;
    #[link_name = "cleanup_binding_result_direct@EXECUTION_SUFFIX@"] fn cleanup_binding_result_direct(_context: u64) -> u64;
    #[link_name = "cleanup_binding_result_labelled@EXECUTION_SUFFIX@"] fn cleanup_binding_result_labelled(_context: u64) -> u64;
    #[link_name = "cleanup_binding_out_only_direct@EXECUTION_SUFFIX@"] fn cleanup_binding_out_only_direct(_context: u64) -> u64;
    #[link_name = "cleanup_binding_out_only_labelled@EXECUTION_SUFFIX@"] fn cleanup_binding_out_only_labelled(_context: u64) -> u64;
    #[link_name = "cleanup_binding_same_name_direct@EXECUTION_SUFFIX@"] fn cleanup_binding_same_name_direct(_context: u64) -> u64;
    #[link_name = "cleanup_binding_same_name_labelled@EXECUTION_SUFFIX@"] fn cleanup_binding_same_name_labelled(_context: u64) -> u64;
    #[link_name = "cleanup_binding_none_result_direct@EXECUTION_SUFFIX@"] fn cleanup_binding_none_result_direct(_context: u64) -> u64;
    #[link_name = "cleanup_binding_none_result_labelled@EXECUTION_SUFFIX@"] fn cleanup_binding_none_result_labelled(_context: u64) -> u64;
    #[link_name = "cleanup_binding_raw_raw@EXECUTION_SUFFIX@"] fn cleanup_binding_raw_raw(_context: u64, unused: u64) -> u64;
    #[link_name = "cleanup_binding_boxed_raw@EXECUTION_SUFFIX@"] fn cleanup_binding_boxed_raw(_context: u64, unused: u64) -> u64;
    #[link_name = "cleanup_binding_raw_boxed@EXECUTION_SUFFIX@"] fn cleanup_binding_raw_boxed(_context: u64, snapshot: u64) -> u64;
    #[link_name = "cleanup_binding_boxed_boxed@EXECUTION_SUFFIX@"] fn cleanup_binding_boxed_boxed(_context: u64, snapshot: u64) -> u64;
    #[link_name = "cleanup_binding_source_result@EXECUTION_SUFFIX@"] fn cleanup_binding_source_result(_context: u64, unused: u64) -> u64;
    #[link_name = "cleanup_binding_shared_identity@EXECUTION_SUFFIX@"] fn cleanup_binding_shared_identity(_context: u64, snapshot: u64) -> u64;
    #[link_name = "cleanup_load_argument_precedence@EXECUTION_SUFFIX@"] fn cleanup_load_argument_precedence(_context: u64, borrowed: u64) -> u64;
    #[link_name = "cleanup_copy_join_metadata_absent@EXECUTION_SUFFIX@"] fn cleanup_copy_join_metadata_absent(_context: u64, original: u64, source: u64) -> u64;
    #[link_name = "cleanup_copy_join_metadata_empty@EXECUTION_SUFFIX@"] fn cleanup_copy_join_metadata_empty(_context: u64, original: u64, source: u64) -> u64;
    #[link_name = "cleanup_load_join_metadata_absent@EXECUTION_SUFFIX@"] fn cleanup_load_join_metadata_absent(_context: u64, original: u64, source: u64) -> u64;
    #[link_name = "cleanup_load_join_metadata_empty@EXECUTION_SUFFIX@"] fn cleanup_load_join_metadata_empty(_context: u64, original: u64, source: u64) -> u64;
    #[link_name = "cleanup_phi_join_metadata@EXECUTION_SUFFIX@"] fn cleanup_phi_join_metadata(_context: u64, original: u64, source: u64) -> u64;
    #[link_name = "cleanup_iterator_discard@EXECUTION_SUFFIX@"] fn cleanup_iterator_discard(_context: u64, iterator: u64) -> u64;
    #[link_name = "cleanup_iterator_take@EXECUTION_SUFFIX@"] fn cleanup_iterator_take(_context: u64, iterator: u64) -> u64;
    #[link_name = "cleanup_checked_add_discard_value@EXECUTION_SUFFIX@"] fn cleanup_checked_add_discard_value(_context: u64, lhs: u64, rhs: u64) -> u64;
    #[link_name = "cleanup_checked_mul_discard_value@EXECUTION_SUFFIX@"] fn cleanup_checked_mul_discard_value(_context: u64, lhs: u64, rhs: u64) -> u64;
    #[link_name = "cleanup_checked_raw_discard_positions@EXECUTION_SUFFIX@"] fn cleanup_checked_raw_discard_positions(_context: u64) -> u64;
    #[link_name = "cleanup_reserved_none_binding@EXECUTION_SUFFIX@"] fn cleanup_reserved_none_binding(_context: u64) -> u64;
    #[link_name = "cleanup_reserved_none_load@EXECUTION_SUFFIX@"] fn cleanup_reserved_none_load(_context: u64) -> u64;
    #[link_name = "cleanup_reserved_none_return@EXECUTION_SUFFIX@"] fn cleanup_reserved_none_return(_context: u64) -> u64;
    #[link_name = "cleanup_iterator_pair_absent@EXECUTION_SUFFIX@"] fn cleanup_iterator_pair_absent(_context: u64, iterator: u64);
    #[link_name = "cleanup_iterator_pair_none@EXECUTION_SUFFIX@"] fn cleanup_iterator_pair_none(_context: u64, iterator: u64);
    #[link_name = "cleanup_borrowed_call_bound@EXECUTION_SUFFIX@"] fn cleanup_borrowed_call_bound(_context: u64, source: u64) -> u64;
    #[link_name = "cleanup_borrowed_call_absent@EXECUTION_SUFFIX@"] fn cleanup_borrowed_call_absent(_context: u64, source: u64);
    #[link_name = "cleanup_borrowed_call_none@EXECUTION_SUFFIX@"] fn cleanup_borrowed_call_none(_context: u64, source: u64);
    #[link_name = "cleanup_dict_set_bound@EXECUTION_SUFFIX@"] fn cleanup_dict_set_bound(_context: u64, source: u64) -> u64;
    #[link_name = "cleanup_dict_set_absent@EXECUTION_SUFFIX@"] fn cleanup_dict_set_absent(_context: u64, source: u64);
    #[link_name = "cleanup_dict_set_none@EXECUTION_SUFFIX@"] fn cleanup_dict_set_none(_context: u64, source: u64);
    #[link_name = "cleanup_dict_update_missing_bound@EXECUTION_SUFFIX@"] fn cleanup_dict_update_missing_bound(_context: u64, source: u64) -> u64;
    #[link_name = "cleanup_dict_update_missing_absent@EXECUTION_SUFFIX@"] fn cleanup_dict_update_missing_absent(_context: u64, source: u64);
    #[link_name = "cleanup_dict_update_missing_none@EXECUTION_SUFFIX@"] fn cleanup_dict_update_missing_none(_context: u64, source: u64);
    #[link_name = "cleanup_store_index_metadata@EXECUTION_SUFFIX@"] fn cleanup_store_index_metadata(_context: u64, source: u64);
    #[link_name = "cleanup_dict_store_metadata@EXECUTION_SUFFIX@"] fn cleanup_dict_store_metadata(_context: u64, source: u64);
    #[link_name = "cleanup_list_int_store_discard@EXECUTION_SUFFIX@"] fn cleanup_list_int_store_discard(_context: u64, source: u64);
    #[link_name = "cleanup_del_index_metadata@EXECUTION_SUFFIX@"] fn cleanup_del_index_metadata(_context: u64, source: u64);
    #[link_name = "cleanup_dict_set_temporary@EXECUTION_SUFFIX@"] fn cleanup_dict_set_temporary(_context: u64) -> u64;
    #[link_name = "cleanup_hash_dict_bound@EXECUTION_SUFFIX@"] fn cleanup_hash_dict_bound(_context: u64) -> u64;
    #[link_name = "cleanup_hash_dict_absent@EXECUTION_SUFFIX@"] fn cleanup_hash_dict_absent(_context: u64);
    #[link_name = "cleanup_hash_dict_none@EXECUTION_SUFFIX@"] fn cleanup_hash_dict_none(_context: u64);
    #[link_name = "cleanup_hash_set_bound@EXECUTION_SUFFIX@"] fn cleanup_hash_set_bound(_context: u64) -> u64;
    #[link_name = "cleanup_hash_set_absent@EXECUTION_SUFFIX@"] fn cleanup_hash_set_absent(_context: u64);
    #[link_name = "cleanup_hash_set_none@EXECUTION_SUFFIX@"] fn cleanup_hash_set_none(_context: u64);
    #[link_name = "cleanup_hash_frozenset_bound@EXECUTION_SUFFIX@"] fn cleanup_hash_frozenset_bound(_context: u64) -> u64;
    #[link_name = "cleanup_hash_frozenset_absent@EXECUTION_SUFFIX@"] fn cleanup_hash_frozenset_absent(_context: u64);
    #[link_name = "cleanup_hash_frozenset_none@EXECUTION_SUFFIX@"] fn cleanup_hash_frozenset_none(_context: u64);
    #[link_name = "cleanup_hash_dict_raw@EXECUTION_SUFFIX@"] fn cleanup_hash_dict_raw(_context: u64) -> u64;
    #[link_name = "cleanup_hash_set_raw@EXECUTION_SUFFIX@"] fn cleanup_hash_set_raw(_context: u64) -> u64;
    #[link_name = "cleanup_hash_frozenset_raw@EXECUTION_SUFFIX@"] fn cleanup_hash_frozenset_raw(_context: u64) -> u64;
    fn cleanup_hash_mode(allocate: u64, insert: u64);
    fn cleanup_hash_inserts() -> u64;
    fn cleanup_hash_error() -> u64;
    fn cleanup_hash_boxes() -> u64;
    #[link_name = "molt_exception_pending@EXECUTION_SUFFIX@"] fn molt_exception_pending(_context: u64) -> u64;
    fn cleanup_oracle_reset();
    fn cleanup_oracle_allocations() -> u64;
    fn cleanup_oracle_inc_refs() -> u64;
    fn cleanup_oracle_dec_refs() -> u64;
    fn cleanup_oracle_live_refs() -> u64;
    fn cleanup_oracle_owner(index: u64) -> u64;
    fn cleanup_oracle_integer(token: u64) -> i64;
    #[link_name = "molt_classmethod_new@EXECUTION_SUFFIX@"] fn molt_classmethod_new(_context: u64, borrowed: u64) -> u64;
    #[link_name = "molt_int_from_i64@EXECUTION_SUFFIX@"] fn molt_int_from_i64(_context: u64, value: i64) -> u64;
    #[link_name = "molt_dec_ref_obj@EXECUTION_SUFFIX@"] fn molt_dec_ref_obj(_context: u64, value: u64);
}

const BOXED_FALSE: u64 = @BOXED_FALSE@;
const BOXED_TRUE: u64 = @BOXED_TRUE@;
const BOXED_NONE: u64 = @BOXED_NONE@;

unsafe fn assert_counts(label: &str, allocations: u64, incs: u64, decs: u64, live: u64) {
    assert_eq!(cleanup_oracle_allocations(), allocations, "{label}: allocations");
    assert_eq!(cleanup_oracle_inc_refs(), incs, "{label}: retains");
    assert_eq!(cleanup_oracle_dec_refs(), decs, "{label}: releases");
    assert_eq!(cleanup_oracle_live_refs(), live, "{label}: live references");
}

unsafe fn reset() { cleanup_oracle_reset(); }

fn main() {
    unsafe {
        reset();
        cleanup_dynamic_successors(fixed_execution_context(), BOXED_FALSE);
        assert_counts("dynamic false successor", 1, 0, 1, 0);
        reset();
        cleanup_dynamic_successors(fixed_execution_context(), BOXED_TRUE);
        assert_counts("dynamic true successor", 1, 0, 1, 0);

        reset();
        cleanup_explicit_or_sibling(fixed_execution_context(), BOXED_FALSE);
        assert_counts("explicit release branch", 1, 0, 1, 0);
        reset();
        cleanup_explicit_or_sibling(fixed_execution_context(), BOXED_TRUE);
        assert_counts("sibling cleanup branch", 1, 0, 1, 0);

        reset();
        cleanup_common_predecessor(fixed_execution_context(), BOXED_FALSE);
        assert_counts("common predecessor false", 1, 0, 1, 0);
        reset();
        cleanup_common_predecessor(fixed_execution_context(), BOXED_TRUE);
        assert_counts("common predecessor true", 1, 0, 1, 0);

        reset();
        let none = cleanup_return_transfer(fixed_execution_context(), BOXED_FALSE);
        assert_eq!(none, @BOXED_NONE@, "drop branch must return None");
        assert_counts("return sibling drop", 1, 0, 1, 0);
        reset();
        let transferred = cleanup_return_transfer(fixed_execution_context(), BOXED_TRUE);
        assert_counts("returned owner before caller release", 1, 0, 0, 1);
        molt_dec_ref_obj(fixed_execution_context(), transferred);
        assert_counts("returned owner after caller release", 1, 0, 1, 0);

        reset();
        cleanup_transparent_copy(fixed_execution_context());
        assert_counts("transparent copy", 1, 0, 1, 0);
        reset();
        cleanup_binding_alias(fixed_execution_context());
        assert_counts("binding alias", 1, 1, 2, 0);
        reset();
        cleanup_box_alias(fixed_execution_context());
        // Boxing is a fixed allocation: pure and nothrow like unboxing, so an
        // alias nothing reads is dead and takes no reference.
        assert_counts("box alias", 1, 0, 1, 0);
        reset();
        cleanup_unbox_alias(fixed_execution_context());
        assert_counts("unbox alias", 1, 0, 1, 0);

        reset();
        cleanup_loop_rearm(fixed_execution_context());
        assert_counts("two loop allocations", 2, 0, 2, 0);

        reset();
        let borrowed = molt_classmethod_new(fixed_execution_context(), BOXED_FALSE);
        let returned_borrow = cleanup_return_borrowed(fixed_execution_context(), borrowed);
        assert_eq!(returned_borrow, borrowed, "borrowed return must preserve object identity");
        assert_counts("borrowed return credit", 1, 1, 0, 2);
        molt_dec_ref_obj(fixed_execution_context(), returned_borrow);
        molt_dec_ref_obj(fixed_execution_context(), borrowed);
        assert_counts("borrowed return caller cleanup", 1, 1, 2, 0);

        reset();
        let original = molt_classmethod_new(fixed_execution_context(), BOXED_FALSE);
        let none = cleanup_rebind_parameter(fixed_execution_context(), original, BOXED_FALSE);
        assert_eq!(none, @BOXED_NONE@, "rebound drop path must return None");
        assert_counts("rebound parameter drop", 2, 0, 1, 1);
        molt_dec_ref_obj(fixed_execution_context(), original);
        assert_counts("rebound parameter drop caller cleanup", 2, 0, 2, 0);

        reset();
        let original = molt_classmethod_new(fixed_execution_context(), BOXED_FALSE);
        let returned_owner = cleanup_rebind_parameter(fixed_execution_context(), original, BOXED_TRUE);
        assert_ne!(returned_owner, original, "rebound return must transfer the fresh owner");
        assert_counts("rebound parameter return", 2, 0, 0, 2);
        molt_dec_ref_obj(fixed_execution_context(), returned_owner);
        molt_dec_ref_obj(fixed_execution_context(), original);
        assert_counts("rebound parameter return caller cleanup", 2, 0, 2, 0);

        reset();
        let snapshot = cleanup_slot_snapshot_rebind(fixed_execution_context());
        assert_counts("slot snapshot before rebind", 2, 0, 1, 1);
        molt_dec_ref_obj(fixed_execution_context(), snapshot);
        assert_counts("slot snapshot caller cleanup", 2, 0, 2, 0);

        reset();
        let original = molt_classmethod_new(fixed_execution_context(), BOXED_FALSE);
        let returned_borrow = cleanup_optional_rebind_return(fixed_execution_context(), original, BOXED_FALSE);
        assert_eq!(returned_borrow, original, "non-rebound merge path must return the borrow");
        assert_counts("optional rebind borrowed merge", 1, 1, 0, 2);
        molt_dec_ref_obj(fixed_execution_context(), returned_borrow);
        molt_dec_ref_obj(fixed_execution_context(), original);
        assert_counts("optional rebind borrowed caller cleanup", 1, 1, 2, 0);

        reset();
        let original = molt_classmethod_new(fixed_execution_context(), BOXED_FALSE);
        let returned_owner = cleanup_optional_rebind_return(fixed_execution_context(), original, BOXED_TRUE);
        assert_ne!(returned_owner, original, "rebound merge path must transfer the fresh owner");
        assert_counts("optional rebind owned merge", 2, 0, 0, 2);
        molt_dec_ref_obj(fixed_execution_context(), returned_owner);
        molt_dec_ref_obj(fixed_execution_context(), original);
        assert_counts("optional rebind owned caller cleanup", 2, 0, 2, 0);

        reset();
        let pair = molt_classmethod_new(fixed_execution_context(), BOXED_FALSE);
        let returned_pair = cleanup_iterator_multi_results(fixed_execution_context(), pair);
        assert_eq!(returned_pair, pair, "unpack must not substitute a key for the pair");
        assert_counts("iterator and trailing unpack result cleanup", 3, 1, 2, 2);
        molt_dec_ref_obj(fixed_execution_context(), returned_pair);
        molt_dec_ref_obj(fixed_execution_context(), pair);
        assert_counts("iterator result caller cleanup", 3, 1, 4, 0);
        reset();

        let snapshot = cleanup_local_result_store_snapshot(fixed_execution_context());
        assert_eq!(snapshot, cleanup_oracle_owner(0), "local snapshot must survive the result-carrying rebind");
        assert_counts("local result store snapshot", 2, 0, 1, 1);
        molt_dec_ref_obj(fixed_execution_context(), snapshot);
        assert_counts("local result store caller cleanup", 2, 0, 2, 0);
        reset();

        let original = molt_classmethod_new(fixed_execution_context(), BOXED_FALSE);
        let snapshot = cleanup_parameter_snapshot_rebind(fixed_execution_context(), original);
        assert_eq!(snapshot, original, "snapshot must refer to the original parameter binding");
        assert_counts("parameter snapshot before single rebind", 2, 1, 1, 2);
        molt_dec_ref_obj(fixed_execution_context(), snapshot);
        molt_dec_ref_obj(fixed_execution_context(), original);
        assert_counts("parameter snapshot caller cleanup", 2, 1, 3, 0);
        reset();

        let snapshot = cleanup_mutable_source_result_store_snapshot(fixed_execution_context());
        assert_eq!(snapshot, cleanup_oracle_owner(0), "result store must snapshot a mutable source exactly once");
        assert_counts("mutable source result store snapshot", 2, 0, 1, 1);
        molt_dec_ref_obj(fixed_execution_context(), snapshot);
        assert_counts("mutable source result store caller cleanup", 2, 0, 2, 0);
        reset();

        for (label, run) in [
            ("binding result direct", cleanup_binding_result_direct as unsafe extern "C" fn(u64) -> u64),
            ("binding result labelled", cleanup_binding_result_labelled as unsafe extern "C" fn(u64) -> u64),
            ("binding-only out direct", cleanup_binding_out_only_direct as unsafe extern "C" fn(u64) -> u64),
            ("binding-only out labelled", cleanup_binding_out_only_labelled as unsafe extern "C" fn(u64) -> u64),
            ("same binding/result direct", cleanup_binding_same_name_direct as unsafe extern "C" fn(u64) -> u64),
            ("same binding/result labelled", cleanup_binding_same_name_labelled as unsafe extern "C" fn(u64) -> u64),
            ("none result direct", cleanup_binding_none_result_direct as unsafe extern "C" fn(u64) -> u64),
            ("none result labelled", cleanup_binding_none_result_labelled as unsafe extern "C" fn(u64) -> u64),
        ] {
            let snapshot = run(fixed_execution_context());
            assert_eq!(snapshot, cleanup_oracle_owner(0), "{label}: snapshot survives local rebind");
            assert_counts(label, 2, 0, 1, 1);
            molt_dec_ref_obj(fixed_execution_context(), snapshot);
            assert_counts(label, 2, 0, 2, 0);
            reset();
        }
        for (label, run) in [
            ("raw/raw binding", cleanup_binding_raw_raw as unsafe extern "C" fn(u64, u64) -> u64),
            ("boxed/raw binding", cleanup_binding_boxed_raw as unsafe extern "C" fn(u64, u64) -> u64),
            ("raw/boxed binding", cleanup_binding_raw_boxed as unsafe extern "C" fn(u64, u64) -> u64),
            ("boxed/boxed binding", cleanup_binding_boxed_boxed as unsafe extern "C" fn(u64, u64) -> u64),
        ] {
            let result = run(fixed_execution_context(), BOXED_FALSE);
            assert_eq!(cleanup_oracle_integer(result), 1_i64 << 62, "{label}: full-width value");
            assert_counts(label, 1, 0, 0, 1);
            molt_dec_ref_obj(fixed_execution_context(), result);
            assert_counts(label, 1, 0, 1, 0);
            reset();
        }
        assert_eq!(cleanup_binding_shared_identity(fixed_execution_context(), BOXED_FALSE), BOXED_TRUE);
        assert_counts("shared materialization identity", 0, 0, 0, 0);
        reset();
        let original = molt_classmethod_new(fixed_execution_context(), BOXED_FALSE);
        let result = cleanup_binding_source_result(fixed_execution_context(), original);
        assert_eq!(result, original, "source/result overlap must preserve incoming binding");
        assert_counts("source is snapshot", 2, 1, 1, 2);
        molt_dec_ref_obj(fixed_execution_context(), result);
        molt_dec_ref_obj(fixed_execution_context(), original);
        assert_counts("source is snapshot caller cleanup", 2, 1, 3, 0);
        reset();
        let result = cleanup_load_argument_precedence(fixed_execution_context(), BOXED_FALSE);
        assert_eq!(result, cleanup_oracle_owner(0), "load argument must win over var metadata");
        assert_counts("load argument precedence", 2, 0, 1, 1);
        molt_dec_ref_obj(fixed_execution_context(), result);
        assert_counts("load argument precedence caller cleanup", 2, 0, 2, 0);
        reset();
        for run in [
            cleanup_copy_join_metadata_absent as unsafe extern "C" fn(u64, u64, u64) -> u64,
            cleanup_copy_join_metadata_empty,
            cleanup_load_join_metadata_absent,
            cleanup_load_join_metadata_empty,
        ] {
            let original = molt_classmethod_new(fixed_execution_context(), BOXED_FALSE);
            let source = molt_classmethod_new(fixed_execution_context(), BOXED_TRUE);
            let result = run(fixed_execution_context(), original, source);
            assert_eq!(result, original, "join-shaped var metadata must not replace the parameter's storage");
            assert_counts("join metadata preserves borrowed parameters", 2, 1, 0, 3);
            molt_dec_ref_obj(fixed_execution_context(), result);
            molt_dec_ref_obj(fixed_execution_context(), original);
            molt_dec_ref_obj(fixed_execution_context(), source);
            assert_counts("join metadata caller cleanup", 2, 1, 3, 0);
            reset();
        }
        assert_eq!(cleanup_phi_join_metadata(fixed_execution_context(), BOXED_TRUE, BOXED_FALSE), BOXED_TRUE,
            "phi join discovery must not rebind a load's metadata name on the true edge");
        assert_eq!(cleanup_phi_join_metadata(fixed_execution_context(), BOXED_FALSE, BOXED_TRUE), BOXED_FALSE,
            "phi join discovery must not rebind a load's metadata name on the false edge");
        assert_counts("phi metadata preserves scalar parameters", 0, 0, 0, 0);
        reset();
        let iterator = molt_classmethod_new(fixed_execution_context(), BOXED_FALSE);
        assert_eq!(cleanup_iterator_discard(fixed_execution_context(), iterator), BOXED_FALSE);
        assert_counts("discard item on the success edge", 1, 1, 1, 1);
        let value = cleanup_iterator_take(fixed_execution_context(), iterator);
        assert_eq!(value, iterator);
        assert_counts("transfer item on the success edge", 1, 2, 1, 2);
        molt_dec_ref_obj(fixed_execution_context(), value);
        molt_dec_ref_obj(fixed_execution_context(), iterator);
        assert_eq!(cleanup_iterator_take(fixed_execution_context(), BOXED_NONE), BOXED_TRUE);
        assert_eq!(cleanup_iterator_discard(fixed_execution_context(), BOXED_NONE), BOXED_TRUE);
        assert_eq!(cleanup_iterator_multi_results(fixed_execution_context(), BOXED_NONE), BOXED_TRUE);
        assert_counts("exhaustion creates no ownership obligation", 1, 2, 3, 0);
        reset();
        for (label, run) in [
            ("discard boxed checked sum", cleanup_checked_add_discard_value as unsafe extern "C" fn(u64, u64, u64) -> u64),
            ("discard boxed checked product", cleanup_checked_mul_discard_value as unsafe extern "C" fn(u64, u64, u64) -> u64),
        ] {
            let wide = molt_int_from_i64(fixed_execution_context(), 1_i64 << 50);
            let one = molt_int_from_i64(fixed_execution_context(), 1);
            assert_eq!(run(fixed_execution_context(), wide, one), BOXED_FALSE, "{label}: surviving overflow flag");
            assert_counts(label, 2, 0, 1, 1);
            molt_dec_ref_obj(fixed_execution_context(), wide);
            assert_counts(label, 2, 0, 2, 0);
            reset();
        }
        assert_eq!(cleanup_checked_raw_discard_positions(fixed_execution_context()), BOXED_TRUE);
        assert_counts("discard raw checked positions", 0, 0, 0, 0);
        reset();
        assert_eq!(cleanup_reserved_none_binding(fixed_execution_context()), BOXED_TRUE);
        assert_counts("reserved None binding and rebind", 1, 0, 1, 0);
        reset();
        assert_eq!(cleanup_reserved_none_load(fixed_execution_context()), BOXED_NONE);
        assert_eq!(cleanup_reserved_none_return(fixed_execution_context()), BOXED_NONE);
        assert_counts("reserved None load and return", 0, 0, 0, 0);
        reset();
        cleanup_iterator_pair_absent(fixed_execution_context(), BOXED_FALSE);
        assert_counts("absent iterator pair result", 1, 0, 1, 0);
        reset();
        cleanup_iterator_pair_none(fixed_execution_context(), BOXED_FALSE);
        assert_counts("reserved-none iterator pair result", 1, 0, 1, 0);
        reset();
        let source = molt_classmethod_new(fixed_execution_context(), BOXED_NONE);
        let result = cleanup_borrowed_call_bound(fixed_execution_context(), source);
        assert_eq!(result, source, "borrowed call preserves object identity");
        assert_counts("bound borrowed runtime result", 1, 1, 0, 2);
        molt_dec_ref_obj(fixed_execution_context(), result);
        cleanup_borrowed_call_absent(fixed_execution_context(), source);
        cleanup_borrowed_call_none(fixed_execution_context(), source);
        assert_counts("discarded borrowed runtime result", 1, 1, 1, 1);
        molt_dec_ref_obj(fixed_execution_context(), source);
        assert_counts("borrowed runtime caller cleanup", 1, 1, 2, 0);
        reset();
        let source = molt_classmethod_new(fixed_execution_context(), BOXED_NONE);
        let first = cleanup_dict_set_bound(fixed_execution_context(), source);
        let second = cleanup_dict_update_missing_bound(fixed_execution_context(), source);
        assert_eq!(first, source);
        assert_eq!(second, source);
        assert_counts("handwritten borrowed result publication", 1, 2, 0, 3);
        molt_dec_ref_obj(fixed_execution_context(), first);
        molt_dec_ref_obj(fixed_execution_context(), second);
        cleanup_dict_set_absent(fixed_execution_context(), source);
        cleanup_dict_set_none(fixed_execution_context(), source);
        cleanup_dict_update_missing_absent(fixed_execution_context(), source);
        cleanup_dict_update_missing_none(fixed_execution_context(), source);
        cleanup_store_index_metadata(fixed_execution_context(), source);
        cleanup_dict_store_metadata(fixed_execution_context(), source);
        cleanup_list_int_store_discard(fixed_execution_context(), source);
        cleanup_del_index_metadata(fixed_execution_context(), source);
        assert_counts("handwritten borrowed discard and out metadata", 1, 2, 2, 1);
        molt_dec_ref_obj(fixed_execution_context(), source);
        assert_counts("handwritten borrowed caller cleanup", 1, 2, 3, 0);
        reset();
        let result = cleanup_dict_set_temporary(fixed_execution_context());
        assert_counts("borrowed alias retained before source cleanup", 1, 1, 1, 1);
        molt_dec_ref_obj(fixed_execution_context(), result);
        assert_counts("borrowed alias caller cleanup", 1, 1, 2, 0);
        reset();
        // `a` allocates the container, `b` boxes a distinct operand, and `i`
        // inserts one entry. Dict's full-pairs ABI receives all operands before
        // allocation; sets retain their existing incremental insertion boundary.
        for (label, run, steps) in [
            ("dict raw", cleanup_hash_dict_raw as unsafe extern "C" fn(u64) -> u64, "bbaiii"),
            ("set raw", cleanup_hash_set_raw as unsafe extern "C" fn(u64) -> u64, "abiibi"),
            ("frozenset raw", cleanup_hash_frozenset_raw as unsafe extern "C" fn(u64) -> u64, "abiibi"),
        ] {
            for (allocate, insert) in [(0, 0), (1, 0), (0, 1), (0, 2), (0, 3)] {
                cleanup_hash_mode(allocate, insert);
                let result = run(fixed_execution_context());
                let (mut calls, mut boxes, mut allocations, mut error) = (0, 0, 0, 0);
                for step in steps.bytes() {
                    match step {
                        b'a' => {
                            if allocate != 0 { error = 71; break; }
                            allocations += 1;
                        }
                        b'b' => {
                            boxes += 1;
                            allocations += 1;
                        }
                        b'i' => {
                            calls += 1;
                            if calls == insert { error = 100 + insert; break; }
                        }
                        _ => unreachable!(),
                    }
                }
                if error == 0 {
                    assert_eq!(result, cleanup_oracle_owner(if label == "dict raw" { 2 } else { 0 }), "{label}: aggregate identity");
                    assert_counts(label, allocations, 0, allocations - 1, 1);
                    molt_dec_ref_obj(fixed_execution_context(), result);
                } else {
                    assert_eq!(result, BOXED_NONE, "{label}: failed temporary publication");
                }
                assert_counts(label, allocations, 0, allocations, 0);
                assert_eq!(cleanup_hash_inserts(), calls, "{label}: insert boundary");
                assert_eq!(cleanup_hash_boxes(), boxes, "{label}: skipped later materialization");
                assert_eq!(cleanup_hash_error(), error, "{label}: original exception");
                assert_eq!(molt_exception_pending(fixed_execution_context()), u64::from(error != 0));
                reset();
            }
        }
        for (label, bound, absent, none) in [
            ("dict", cleanup_hash_dict_bound as unsafe extern "C" fn(u64) -> u64,
                cleanup_hash_dict_absent as unsafe extern "C" fn(u64), cleanup_hash_dict_none as unsafe extern "C" fn(u64)),
            ("set", cleanup_hash_set_bound as unsafe extern "C" fn(u64) -> u64,
                cleanup_hash_set_absent as unsafe extern "C" fn(u64), cleanup_hash_set_none as unsafe extern "C" fn(u64)),
            ("frozenset", cleanup_hash_frozenset_bound as unsafe extern "C" fn(u64) -> u64,
                cleanup_hash_frozenset_absent as unsafe extern "C" fn(u64), cleanup_hash_frozenset_none as unsafe extern "C" fn(u64)),
        ] {
            for (allocate, insert, expected_calls, error) in [(0, 0, 3, 0), (1, 0, 0, 71), (0, 1, 1, 101), (0, 2, 2, 102)] {
                let allocations = if allocate != 0 { 1 } else { 2 };
                cleanup_hash_mode(allocate, insert);
                let result = bound(fixed_execution_context());
                if error == 0 {
                    assert_eq!(result, cleanup_oracle_owner(1), "{label}: published original owner");
                    assert_counts(label, allocations, 0, 1, 1);
                    molt_dec_ref_obj(fixed_execution_context(), result);
                } else {
                    assert_eq!(result, BOXED_NONE, "{label}: failure published partial container");
                }
                assert_counts(label, allocations, 0, allocations, 0);
                assert_eq!(cleanup_hash_inserts(), expected_calls, "{label}: skipped later inserts");
                assert_eq!(cleanup_hash_error(), error, "{label}: original exception");
                assert_eq!(molt_exception_pending(fixed_execution_context()), u64::from(error != 0));
                reset();
                for discarded in [absent, none] {
                    cleanup_hash_mode(allocate, insert);
                    discarded(fixed_execution_context());
                    assert_counts(label, allocations, 0, allocations, 0);
                    assert_eq!(cleanup_hash_inserts(), expected_calls, "{label}: discarded later inserts");
                    assert_eq!(cleanup_hash_error(), error, "{label}: discarded original exception");
                    assert_eq!(molt_exception_pending(fixed_execution_context()), u64::from(error != 0));
                    reset();
                }
            }
        }
    }
}
"#
    .replace(
        "@BOXED_FALSE@",
        &(molt_codegen_abi::box_bool_bits(0) as u64).to_string(),
    )
    .replace(
        "@BOXED_TRUE@",
        &(molt_codegen_abi::box_bool_bits(1) as u64).to_string(),
    )
    .replace(
        "@BOXED_NONE@",
        &(molt_codegen_abi::box_none_bits() as u64).to_string(),
    );
    link_and_run_native_object(
        &rustc,
        "native-terminal-drop-oracle",
        object_bytes,
        &format!(
            "{}{}",
            provider_source,
            native_object_execution::execution_context_fixture_source("fixture_thread_record()")
        ),
        &harness_source,
        "terminal SSA ownership oracle",
    );
}

#[test]
fn native_direct_symbol_forward_f32_emits_relocation_and_bytes_bridge() {
    let environment = super::full_runtime_fixture();
    let symbol = "molt_native_forward_f32_probe";
    let ir = native_callable_program(
        "scipy.ndimage.distance_transform_edt",
        NativeCallableBinding::DirectSymbol,
        "molt.forward_f32_v1",
        Some(symbol),
        &["payload"],
    );

    let output = SimpleBackend::with_compiler_resources(
        None,
        std::sync::Arc::clone(&environment),
        Default::default(),
        Default::default(),
    )
    .compile(ir);
    for expected in [symbol.as_bytes(), b"molt_native_forward_f32"] {
        assert!(
            object_contains(&output.bytes, expected),
            "native forward_f32 object is missing relocation {}",
            String::from_utf8_lossy(expected)
        );
    }
}

#[test]
fn native_direct_symbol_pyinit_emits_address_relocation_and_runtime_transaction() {
    let environment = super::full_runtime_fixture();
    let symbol = "PyInit__native_probe";
    let ir = native_callable_program(
        "native_probe._native_probe",
        NativeCallableBinding::DirectSymbol,
        "molt.pyinit_module_v1",
        Some(symbol),
        &["module_name", "spec", "module"],
    );

    let output = SimpleBackend::with_compiler_resources(
        None,
        std::sync::Arc::clone(&environment),
        Default::default(),
        Default::default(),
    )
    .compile(ir);
    for expected in [
        symbol.as_bytes(),
        b"molt_cpython_abi_run_static_extension_init".as_slice(),
    ] {
        assert!(
            object_contains(&output.bytes, expected),
            "native PyInit object is missing relocation {}",
            String::from_utf8_lossy(expected)
        );
    }
}

#[test]
fn native_pyinit_transfers_initializer_address_and_operands_to_runtime_transaction() {
    let environment = super::full_runtime_fixture();
    const SYMBOL: &str = "PyInit__native_execution_probe";
    const RAW_MODULE_POINTER: usize = 0x5EED_0040;
    const OWNED_MODULE: u64 = 0x45A1_7E57_D15C_A11E;
    let rustc = rustc_path();
    let ir = native_callable_program(
        "native_probe._native_execution_probe",
        NativeCallableBinding::DirectSymbol,
        "molt.pyinit_module_v1",
        Some(SYMBOL),
        &["module_name", "spec", "module"],
    );
    let output = SimpleBackend::with_compiler_resources(
        None,
        std::sync::Arc::clone(&environment),
        Default::default(),
        Default::default(),
    )
    .compile(ir);
    // Independently recognizable payloads witness each argument position.
    let module_name_bits = molt_codegen_abi::box_int_bits(1) as u64;
    let spec_bits = molt_codegen_abi::box_int_bits(2) as u64;
    let module_bits = molt_codegen_abi::box_int_bits(3) as u64;
    let provider_source = format!(
        r#"#![no_std]
use core::sync::atomic::{{AtomicU64, Ordering}};
#[export_name = "{generated_object_abi_symbol}"]
pub static GENERATED_OBJECT_ABI: u8 = 0;
// The thread record prefix compiled code addresses (molt_codegen_abi
// THREAD_RECORD_*): every word past `work` is zero, so refcount admission is
// the runtime's.
@THREAD_RECORD_STORAGE@
static WORK_WORD: core::sync::atomic::AtomicU32 = core::sync::atomic::AtomicU32::new(0);
static mut EXCEPTION_PENDING_RECORD: FixtureThreadRecord = FixtureThreadRecord::new();
static INIT_CALLS: AtomicU64 = AtomicU64::new(0);
static TRANSACTIONS: AtomicU64 = AtomicU64::new(0);
static MODULE_RELEASES: AtomicU64 = AtomicU64::new(0);
static FAILURE: AtomicU64 = AtomicU64::new(0);
#[export_name = "molt_dec_ref@EXECUTION_SUFFIX@"]
pub extern "C" fn attached_molt_dec_ref(_context: u64, _arg0: u64)  {{
    assert_eq!(_context, fixed_execution_context(), "wrong attached context");
    molt_dec_ref(_arg0)
}}
pub fn molt_dec_ref(bits: u64)  {{ molt_dec_ref_obj(bits) }}
// Lifecycle allocation and terminal free (object_lifecycle): the
// fixture has no allocator and no planned objects, so an allocation
// takes its runtime miss and no release frees inline.
#[export_name = "molt_heap_alloc@EXECUTION_SUFFIX@"]
pub extern "C" fn attached_molt_heap_alloc(_context: u64, _bytes: u64) -> u64 {{
    0
}}
#[export_name = "molt_heap_free@EXECUTION_SUFFIX@"]
pub extern "C" fn attached_molt_heap_free(_context: u64, _object: u64) {{
    unreachable!("a fixture object is never freed inline")
}}
#[export_name = "molt_dec_ref_obj@EXECUTION_SUFFIX@"]
pub extern "C" fn attached_molt_dec_ref_obj(_context: u64, _arg0: u64)  {{
    assert_eq!(_context, fixed_execution_context(), "wrong attached context");
    molt_dec_ref_obj(_arg0)
}}
pub fn molt_dec_ref_obj(bits: u64)  {{
    if bits == {OWNED_MODULE}u64 {{ MODULE_RELEASES.fetch_add(1, Ordering::SeqCst); }}
}}
#[export_name = "molt_inc_ref_obj@EXECUTION_SUFFIX@"]
pub extern "C" fn attached_molt_inc_ref_obj(_context: u64, _arg0: u64)  {{
    assert_eq!(_context, fixed_execution_context(), "wrong attached context");
    molt_inc_ref_obj(_arg0)
}}
pub fn molt_inc_ref_obj(_: u64)  {{}}
#[export_name = "molt_exception_pending@EXECUTION_SUFFIX@"]
pub extern "C" fn attached_molt_exception_pending(_context: u64) -> u64 {{
    assert_eq!(_context, fixed_execution_context(), "wrong attached context");
    molt_exception_pending()
}}
pub fn molt_exception_pending() -> u64 {{ 0 }}
fn fixture_thread_record() -> u64 {{
    unsafe {{ *FixtureThreadRecord::work(core::ptr::addr_of_mut!(EXCEPTION_PENDING_RECORD)) = core::ptr::addr_of!(WORK_WORD) as u64; }} core::ptr::addr_of!(EXCEPTION_PENDING_RECORD) as u64
}}
#[export_name = "molt_int_from_i64@EXECUTION_SUFFIX@"]
pub extern "C" fn attached_molt_int_from_i64(_context: u64, _arg0: i64) -> u64 {{
    assert_eq!(_context, fixed_execution_context(), "wrong attached context");
    molt_int_from_i64(_arg0)
}}
pub fn molt_int_from_i64(value: i64) -> u64 {{ value as u64 }}
#[export_name = "molt_async_work_poll_and_exception_pending@EXECUTION_SUFFIX@"]
pub extern "C" fn attached_molt_async_work_poll_and_exception_pending(_context: u64) -> u64 {{
    assert_eq!(_context, fixed_execution_context(), "wrong attached context");
    molt_async_work_poll_and_exception_pending()
}}
pub fn molt_async_work_poll_and_exception_pending() -> u64 {{ 0 }}
#[export_name = "molt_exception_frame_origin@EXECUTION_SUFFIX@"]
pub extern "C" fn molt_exception_frame_origin(context: u64, _: u64) -> u64 {{
    assert_eq!(context, fixed_execution_context(), "wrong attached context");
    panic!("this provider never sets an error, so no Origin edge is taken")
}}
#[no_mangle]
pub extern "C" fn {SYMBOL}() -> *mut u8 {{
    INIT_CALLS.fetch_add(1, Ordering::SeqCst);
    {RAW_MODULE_POINTER}usize as *mut u8
}}
#[export_name = "molt_cpython_abi_run_static_extension_init@EXECUTION_SUFFIX@"]
pub extern "C" fn attached_molt_cpython_abi_run_static_extension_init(
    context: u64, init_addr: u64, name: u64, spec: u64, module: u64,
) -> u64 {{
    assert_eq!(context, fixed_execution_context(), "wrong attached context");
    TRANSACTIONS.fetch_add(1, Ordering::SeqCst);
    if init_addr != {SYMBOL} as usize as u64 {{ FAILURE.store(1, Ordering::SeqCst); return 0; }}
    if (name, spec, module) != ({module_name_bits}u64, {spec_bits}u64, {module_bits}u64) {{
        FAILURE.store(2, Ordering::SeqCst); return 0;
    }}
    let init: extern "C" fn() -> *mut u8 = unsafe {{ core::mem::transmute(init_addr as usize) }};
    if init() as usize != {RAW_MODULE_POINTER}usize {{ FAILURE.store(3, Ordering::SeqCst); return 0; }}
    {OWNED_MODULE}u64
}}
#[no_mangle]
pub extern "C" fn pyinit_probe_count(index: u64) -> u64 {{
    match index {{
        0 => INIT_CALLS.load(Ordering::SeqCst),
        1 => TRANSACTIONS.load(Ordering::SeqCst),
        2 => MODULE_RELEASES.load(Ordering::SeqCst),
        _ => FAILURE.load(Ordering::SeqCst),
    }}
}}

// This isolated provider has no runtime execution attachment or lease.
#[export_name = "molt_refcount_admission@EXECUTION_SUFFIX@"]
pub extern "C" fn attached_molt_refcount_admission(_context: u64) -> u64 {{
    assert_eq!(_context, fixed_execution_context(), "wrong attached context");
    molt_refcount_admission()
}}
pub fn molt_refcount_admission() -> u64 {{ 0 }}
"#,
        generated_object_abi_symbol = molt_codegen_abi::GENERATED_OBJECT_ABI_SYMBOL,
    );
    let harness_source = format!(
        "extern \"C\" {{ #[link_name = \"native_callable_dispatch@EXECUTION_SUFFIX@\"] fn native_callable_dispatch(_context: u64) -> u64; fn fixed_execution_context() -> u64; fn pyinit_probe_count(index: u64) -> u64; }}\n\
             fn main() {{ let actual = unsafe {{ native_callable_dispatch(fixed_execution_context()) }}; \
             let [init_calls, transactions, module_releases, failure] = [0, 1, 2, 3].map(|index| unsafe {{ pyinit_probe_count(index) }}); \
             assert_eq!(failure, 0, \"runtime transaction received the wrong initializer address or payload\"); \
             assert_eq!((init_calls, transactions), (1, 1), \"PyInit must run exactly once, inside the runtime transaction\"); \
             assert_eq!(actual, {OWNED_MODULE}u64, \"compiled code must return the transaction's owned module, not the raw pointer\"); \
             assert_eq!(module_releases, 0, \"a bound owned module must transfer to the caller without release\"); }}\n"
    );
    link_and_run_native_object(
        &rustc,
        "native-pyinit-transaction-link",
        output.bytes,
        &format!(
            "{}{}",
            provider_source,
            native_object_execution::execution_context_fixture_source("fixture_thread_record()")
        ),
        &harness_source,
        "native PyInit runtime transaction",
    );
}

#[test]
#[should_panic(expected = "molt.forward_f32_v1")]
fn native_direct_symbol_forward_f32_rejects_arity_drift() {
    let ir = native_callable_program(
        "native_probe.forward",
        NativeCallableBinding::DirectSymbol,
        "molt.forward_f32_v1",
        Some("molt_native_forward_f32_probe"),
        &["payload", "extra"],
    );
    let _ = SimpleBackend::new(None, Default::default()).compile(ir);
}

#[test]
#[should_panic(expected = "direct_symbol requires native_callable_symbol")]
fn native_direct_symbol_rejects_missing_symbol() {
    let ir = native_callable_program(
        "native_probe._native_probe",
        NativeCallableBinding::DirectSymbol,
        "molt.pyinit_module_v1",
        None,
        &["module_name", "spec", "module"],
    );
    let _ = SimpleBackend::new(None, Default::default()).compile(ir);
}

#[test]
#[should_panic(expected = "invoke_ffi native_callable_symbol must be nonempty and printable")]
fn native_direct_symbol_rejects_empty_symbol() {
    let ir = native_callable_program(
        "native_probe._native_probe",
        NativeCallableBinding::DirectSymbol,
        "molt.pyinit_module_v1",
        Some(""),
        &["module_name", "spec", "module"],
    );
    let _ = SimpleBackend::new(None, Default::default()).compile(ir);
}

#[test]
fn native_fixed_aggregates_execute_aliases_and_consumer_failure_cleanup() {
    let rustc = rustc_path();
    let names = [
        "fixed_tuple",
        "fixed_list",
        "fixed_discard",
        "fixed_class",
        "fixed_class_discard",
        "fixed_slice",
        "fixed_slice_discard",
        "fixed_subscript_slice",
        "fixed_subscript_slice_discard",
        "fixed_index",
        "fixed_index_discard",
        "fixed_store_index",
        "fixed_del_index",
        "fixed_dict_set",
        "fixed_dict_update_missing",
        "fixed_dict_get",
        "fixed_dict_get_discard",
        "fixed_set_add",
        "fixed_vec_sum",
        "fixed_vec_sum_discard",
        "fixed_vec_prod",
        "fixed_vec_prod_discard",
        "fixed_vec_min",
        "fixed_vec_min_discard",
        "fixed_vec_max",
        "fixed_vec_max_discard",
        "fixed_operator_index",
        "fixed_operator_index_discard",
    ];
    let mut functions = Vec::new();
    for (name, kind, bound) in [
        (names[0], OpKind::TupleNew, true),
        (names[1], OpKind::ListNew, true),
        (names[2], OpKind::TupleNew, false),
        (names[3], OpKind::ClassDef, true),
        (names[4], OpKind::ClassDef, false),
        (names[5], OpKind::SliceNew, true),
        (names[6], OpKind::SliceNew, false),
        (names[7], OpKind::Slice, true),
        (names[8], OpKind::Slice, false),
        (names[9], OpKind::Index, true),
        (names[10], OpKind::Index, false),
        (names[11], OpKind::StoreIndex, false),
        (names[12], OpKind::DelIndex, false),
        (names[13], OpKind::DictSet, false),
        (names[14], OpKind::DictUpdateMissing, false),
        (names[15], OpKind::DictGet, true),
        (names[16], OpKind::DictGet, false),
        (names[17], OpKind::SetAdd, false),
        (names[18], OpKind::VecSum, true),
        (names[19], OpKind::VecSum, false),
        (names[20], OpKind::VecProd, true),
        (names[21], OpKind::VecProd, false),
        (names[22], OpKind::VecMin, true),
        (names[23], OpKind::VecMin, false),
        (names[24], OpKind::VecMax, true),
        (names[25], OpKind::VecMax, false),
        (names[26], OpKind::OperatorIndex, true),
        (names[27], OpKind::OperatorIndex, false),
    ] {
        let mut args: Vec<String> = if kind == OpKind::ClassDef {
            vec!["none".into()]
        } else {
            Vec::new()
        };
        match kind {
            OpKind::OperatorIndex => args.push("wide".into()),
            OpKind::Index | OpKind::SetAdd => args.extend(["wide".into(), "wider".into()]),
            OpKind::DelIndex => args.extend(["wide".into(), "wide".into()]),
            _ => args.extend(["wide".into(), "wide".into(), "wider".into()]),
        }
        let function = cleanup_oracle_function(
            name,
            &[],
            None,
            vec![
                OpIR {
                    value: Some(1_i64 << 31),
                    out: Some("limb".into()),
                    ..OpIR::new(OpKind::ConstInt)
                },
                OpIR {
                    args: Some(vec!["limb".into(), "limb".into()]),
                    var: Some("wide".into()),
                    out: Some("none".into()),
                    ..OpIR::new(OpKind::CheckedMul)
                },
                OpIR {
                    args: Some(vec!["wide".into(), "limb".into()]),
                    var: Some("wider".into()),
                    out: Some("none".into()),
                    ..OpIR::new(OpKind::CheckedAdd)
                },
                OpIR {
                    args: Some(args),
                    s_value: (kind == OpKind::ClassDef).then(|| "1,1,16,7,3".into()),
                    out: bound.then(|| "result".into()),
                    ..OpIR::new(kind)
                },
                if bound {
                    ret("result")
                } else {
                    cleanup_ret_void()
                },
            ],
        );
        functions.push(function);
    }
    let object_bytes = emit_direct_object(compile_final_functions(
        finalize_through_tir(functions),
        &names,
        None,
    ));
    let provider = r#"#![no_std]
use core::sync::atomic::{AtomicU64, Ordering::SeqCst};
#[export_name = "@ABI@"] pub static ABI: u8 = 0;
const NONE: u64 = @NONE@;
// The thread record prefix compiled code addresses (molt_codegen_abi
// THREAD_RECORD_*): every word past `work` is zero, so refcount admission is
// the runtime's.
@THREAD_RECORD_STORAGE@
static WORK_WORD: core::sync::atomic::AtomicU32 = core::sync::atomic::AtomicU32::new(0);
static mut PENDING_RECORD: FixtureThreadRecord = FixtureThreadRecord::new();
static ATTEMPTS: AtomicU64 = AtomicU64::new(0);
static CTOR_FAIL: AtomicU64 = AtomicU64::new(0);
static CALLS: AtomicU64 = AtomicU64::new(0);
static DICT_SETS: AtomicU64 = AtomicU64::new(0);
static RESULT: AtomicU64 = AtomicU64::new(0);
static FIRST: AtomicU64 = AtomicU64::new(0);
static SECOND: AtomicU64 = AtomicU64::new(0);
static RESULT_FIRST: AtomicU64 = AtomicU64::new(0);
static RESULT_SECOND: AtomicU64 = AtomicU64::new(0);
#[export_name = "molt_int_from_i64@EXECUTION_SUFFIX@"]
pub extern "C" fn attached_molt_int_from_i64(_context: u64, _arg0: i64) -> u64 {
    assert_eq!(_context, fixed_execution_context(), "wrong attached context");
    molt_int_from_i64(_arg0)
}
// A mint is a fixed allocation: its failure ends the process, so it always
// returns an object (verified-subset contract, "Allocation failure").
pub fn molt_int_from_i64(value: i64) -> u64 {
    let attempt = ATTEMPTS.fetch_add(1, SeqCst) + 1;
    assert_eq!(value, if attempt == 1 {1_i64 << 62} else {(1_i64 << 62) + (1_i64 << 31)});
    assert!(attempt <= 2, "one materialization per distinct value");
    if attempt == 1 {FIRST.store(1, SeqCst)} else {SECOND.store(1, SeqCst)}
    @PTR_100@ + attempt
}
#[export_name = "molt_inc_ref_obj@EXECUTION_SUFFIX@"]
pub extern "C" fn attached_molt_inc_ref_obj(_context: u64, _arg0: u64)  {
    assert_eq!(_context, fixed_execution_context(), "wrong attached context");
    molt_inc_ref_obj(_arg0)
}
pub fn molt_inc_ref_obj(value: u64)  {
    let refs = match value {@PTR_101@ => &FIRST, @PTR_102@ => &SECOND, @PTR_200@ => &RESULT, _ => return};
    assert!(refs.fetch_add(1, SeqCst) > 0, "retain after free");
}
// Lifecycle allocation and terminal free (object_lifecycle): the
// fixture has no allocator and no planned objects, so an allocation
// takes its runtime miss and no release frees inline.
#[export_name = "molt_heap_alloc@EXECUTION_SUFFIX@"]
pub extern "C" fn attached_molt_heap_alloc(_context: u64, _bytes: u64) -> u64 {
    0
}
#[export_name = "molt_heap_free@EXECUTION_SUFFIX@"]
pub extern "C" fn attached_molt_heap_free(_context: u64, _object: u64) {
    unreachable!("a fixture object is never freed inline")
}
#[export_name = "molt_dec_ref_obj@EXECUTION_SUFFIX@"]
pub extern "C" fn attached_molt_dec_ref_obj(_context: u64, _arg0: u64)  {
    assert_eq!(_context, fixed_execution_context(), "wrong attached context");
    molt_dec_ref_obj(_arg0)
}
pub fn molt_dec_ref_obj(value: u64)  {
    let refs = match value {@PTR_101@ => &FIRST, @PTR_102@ => &SECOND, @PTR_200@ => &RESULT, _ => return};
    let old = refs.fetch_sub(1, SeqCst); assert!(old > 0, "duplicate release");
    if value == @PTR_200@ && old == 1 {
        for _ in 0..RESULT_FIRST.load(SeqCst) {molt_dec_ref_obj(@PTR_101@)}
        for _ in 0..RESULT_SECOND.load(SeqCst) {molt_dec_ref_obj(@PTR_102@)}
    }
}
#[export_name = "molt_dec_ref@EXECUTION_SUFFIX@"]
pub extern "C" fn attached_molt_dec_ref(_context: u64, _arg0: u64)  {
    assert_eq!(_context, fixed_execution_context(), "wrong attached context");
    molt_dec_ref(_arg0)
}
pub fn molt_dec_ref(value: u64)  {molt_dec_ref_obj(value)}
unsafe fn construct(address: u64, len: u64) -> u64 {
    assert_eq!(len, 3);
    construct_words(unsafe {core::slice::from_raw_parts(address as *const u64, len as usize)})
}
fn construct_words(values: &[u64]) -> u64 {
    CALLS.fetch_add(1, SeqCst); assert_eq!(molt_exception_pending(), 0);
    assert_eq!(values, &[@PTR_101@, @PTR_101@, @PTR_102@], "preserve repeated operand identity and order");
    assert_eq!(FIRST.load(SeqCst), 1); assert_eq!(SECOND.load(SeqCst), 1);
    if CTOR_FAIL.load(SeqCst) != 0 {unsafe {*FixtureThreadRecord::pending(core::ptr::addr_of_mut!(PENDING_RECORD)) = 1;} return NONE;}
    for &value in values {molt_inc_ref_obj(value)}
    RESULT_FIRST.store(2,SeqCst); RESULT_SECOND.store(1,SeqCst);
    RESULT.store(1, SeqCst); @PTR_200@
}
#[export_name = "molt_tuple_from_values@EXECUTION_SUFFIX@"]
pub unsafe extern "C" fn attached_molt_tuple_from_values(_context: u64, _arg0: u64, _arg1: u64) -> u64 {
    assert_eq!(_context, fixed_execution_context(), "wrong attached context");
    unsafe { molt_tuple_from_values(_arg0, _arg1) }
}
pub unsafe fn molt_tuple_from_values(address: u64, len: u64) -> u64 {unsafe {construct(address,len)}}
#[export_name = "molt_list_from_values@EXECUTION_SUFFIX@"]
pub unsafe extern "C" fn attached_molt_list_from_values(_context: u64, _arg0: u64, _arg1: u64) -> u64 {
    assert_eq!(_context, fixed_execution_context(), "wrong attached context");
    unsafe { molt_list_from_values(_arg0, _arg1) }
}
pub unsafe fn molt_list_from_values(address: u64, len: u64) -> u64 {unsafe {construct(address,len)}}
#[export_name = "molt_slice_new@EXECUTION_SUFFIX@"]
pub extern "C" fn attached_molt_slice_new(_context: u64, _arg0: u64, _arg1: u64, _arg2: u64) ->u64 {
    assert_eq!(_context, fixed_execution_context(), "wrong attached context");
    molt_slice_new(_arg0, _arg1, _arg2)
}
pub fn molt_slice_new(start:u64, stop:u64, step:u64) ->u64 {construct_words(&[start,stop,step])}
#[export_name = "molt_slice@EXECUTION_SUFFIX@"]
pub extern "C" fn attached_molt_slice(_context: u64, _arg0: u64, _arg1: u64, _arg2: u64) ->u64 {
    assert_eq!(_context, fixed_execution_context(), "wrong attached context");
    molt_slice(_arg0, _arg1, _arg2)
}
pub fn molt_slice(target:u64, start:u64, end:u64) ->u64 {construct_words(&[target,start,end])}
// Real family dispatch reaches these borrowed-input/owned-result providers.
#[export_name = "molt_vec_sum@EXECUTION_SUFFIX@"]
pub extern "C" fn attached_molt_vec_sum(_context: u64, _arg0: u64, _arg1: u64, _arg2: u64) ->u64 {
    assert_eq!(_context, fixed_execution_context(), "wrong attached context");
    molt_vec_sum(_arg0, _arg1, _arg2)
}
pub fn molt_vec_sum(it:u64,acc:u64,target:u64) ->u64 {construct_words(&[it,acc,target])}
#[export_name = "molt_vec_prod@EXECUTION_SUFFIX@"]
pub extern "C" fn attached_molt_vec_prod(_context: u64, _arg0: u64, _arg1: u64, _arg2: u64) ->u64 {
    assert_eq!(_context, fixed_execution_context(), "wrong attached context");
    molt_vec_prod(_arg0, _arg1, _arg2)
}
pub fn molt_vec_prod(it:u64,acc:u64,target:u64) ->u64 {construct_words(&[it,acc,target])}
#[export_name = "molt_vec_min@EXECUTION_SUFFIX@"]
pub extern "C" fn attached_molt_vec_min(_context: u64, _arg0: u64, _arg1: u64, _arg2: u64) ->u64 {
    assert_eq!(_context, fixed_execution_context(), "wrong attached context");
    molt_vec_min(_arg0, _arg1, _arg2)
}
pub fn molt_vec_min(it:u64,acc:u64,target:u64) ->u64 {construct_words(&[it,acc,target])}
#[export_name = "molt_vec_max@EXECUTION_SUFFIX@"]
pub extern "C" fn attached_molt_vec_max(_context: u64, _arg0: u64, _arg1: u64, _arg2: u64) ->u64 {
    assert_eq!(_context, fixed_execution_context(), "wrong attached context");
    molt_vec_max(_arg0, _arg1, _arg2)
}
pub fn molt_vec_max(it:u64,acc:u64,target:u64) ->u64 {construct_words(&[it,acc,target])}
fn subscript_words(values:&[u64], expected:&[u64]) -> bool {
    CALLS.fetch_add(1,SeqCst); assert_eq!(molt_exception_pending(),0);
    assert_eq!(values,expected,"borrow each distinct operand once, in order");
    for &value in values {
        let refs = match value {@PTR_101@ => &FIRST, @PTR_102@ => &SECOND, _ => continue};
        assert!(refs.load(SeqCst) > 0, "borrowed a released temporary box");
    }
    if CTOR_FAIL.load(SeqCst) != 0 {unsafe {*FixtureThreadRecord::pending(core::ptr::addr_of_mut!(PENDING_RECORD))=1;} return false;}
    true
}
#[export_name = "molt_operator_index@EXECUTION_SUFFIX@"]
pub extern "C" fn attached_molt_operator_index(_context: u64, _arg0: u64) ->u64 {
    assert_eq!(_context, fixed_execution_context(), "wrong attached context");
    molt_operator_index(_arg0)
}
pub fn molt_operator_index(value:u64) ->u64 {
    if !subscript_words(&[value],&[@PTR_101@]) {return NONE;}
    RESULT_FIRST.store(0,SeqCst); RESULT_SECOND.store(0,SeqCst);
    RESULT.store(1,SeqCst); @PTR_200@
}
#[export_name = "molt_getitem_method@EXECUTION_SUFFIX@"]
pub extern "C" fn attached_molt_getitem_method(_context: u64, _arg0: u64, _arg1: u64) ->u64 {
    assert_eq!(_context, fixed_execution_context(), "wrong attached context");
    molt_getitem_method(_arg0, _arg1)
}
pub fn molt_getitem_method(obj:u64,key:u64) ->u64 {
    if !subscript_words(&[obj,key],&[@PTR_101@,@PTR_102@]) {return NONE;}
    molt_inc_ref_obj(key); key
}
#[export_name = "molt_list_getitem_int_fast@EXECUTION_SUFFIX@"]
pub extern "C" fn attached_molt_list_getitem_int_fast(_context: u64, _arg0: u64, _arg1: u64) ->u64 {
    assert_eq!(_context, fixed_execution_context(), "wrong attached context");
    molt_list_getitem_int_fast(_arg0, _arg1)
}
pub fn molt_list_getitem_int_fast(obj:u64,key:u64) ->u64 {molt_getitem_method(obj,key)}
#[export_name = "molt_setitem_method@EXECUTION_SUFFIX@"]
pub extern "C" fn attached_molt_setitem_method(_context: u64, _arg0: u64, _arg1: u64, _arg2: u64) ->u64 {
    assert_eq!(_context, fixed_execution_context(), "wrong attached context");
    molt_setitem_method(_arg0, _arg1, _arg2)
}
pub fn molt_setitem_method(obj:u64,key:u64,value:u64) ->u64 {
    if subscript_words(&[obj,key,value],&[@PTR_101@,@PTR_101@,@PTR_102@]) {obj} else {NONE}
}
#[export_name = "molt_dict_set@EXECUTION_SUFFIX@"]
pub extern "C" fn attached_molt_dict_set(_context: u64, _arg0: u64, _arg1: u64, _arg2: u64) ->u64 {
    assert_eq!(_context, fixed_execution_context(), "wrong attached context");
    molt_dict_set(_arg0, _arg1, _arg2)
}
pub fn molt_dict_set(obj:u64,key:u64,value:u64) ->u64 {
    DICT_SETS.fetch_add(1,SeqCst);
    // Direct dict mutation borrows its operands and returns the borrowed dict;
    // it must not dispatch through the general __setitem__ provider.
    if subscript_words(&[obj,key,value],&[@PTR_101@,@PTR_101@,@PTR_102@]) {obj} else {NONE}
}
#[export_name = "molt_delitem_method@EXECUTION_SUFFIX@"]
pub extern "C" fn attached_molt_delitem_method(_context: u64, _arg0: u64, _arg1: u64) ->u64 {
    assert_eq!(_context, fixed_execution_context(), "wrong attached context");
    molt_delitem_method(_arg0, _arg1)
}
pub fn molt_delitem_method(obj:u64,key:u64) ->u64 {
    if subscript_words(&[obj,key],&[@PTR_101@,@PTR_101@]) {obj} else {NONE}
}
#[export_name = "molt_dict_update_missing@EXECUTION_SUFFIX@"]
pub extern "C" fn attached_molt_dict_update_missing(_context: u64, _arg0: u64, _arg1: u64, _arg2: u64) ->u64 {
    assert_eq!(_context, fixed_execution_context(), "wrong attached context");
    molt_dict_update_missing(_arg0, _arg1, _arg2)
}
pub fn molt_dict_update_missing(obj:u64,key:u64,value:u64) ->u64 {
    molt_setitem_method(obj,key,value)
}
#[export_name = "molt_dict_get@EXECUTION_SUFFIX@"]
pub extern "C" fn attached_molt_dict_get(_context: u64, _arg0: u64, _arg1: u64, _arg2: u64) ->u64 {
    assert_eq!(_context, fixed_execution_context(), "wrong attached context");
    molt_dict_get(_arg0, _arg1, _arg2)
}
pub fn molt_dict_get(obj:u64,key:u64,default:u64) ->u64 {
    if !subscript_words(&[obj,key,default],&[@PTR_101@,@PTR_101@,@PTR_102@]) {return NONE;}
    molt_inc_ref_obj(default); default
}
#[export_name = "molt_set_add@EXECUTION_SUFFIX@"]
pub extern "C" fn attached_molt_set_add(_context: u64, _arg0: u64, _arg1: u64) ->u64 {
    assert_eq!(_context, fixed_execution_context(), "wrong attached context");
    molt_set_add(_arg0, _arg1)
}
pub fn molt_set_add(obj:u64,key:u64) ->u64 {
    subscript_words(&[obj,key],&[@PTR_101@,@PTR_102@]); NONE
}
#[export_name = "molt_guarded_class_def@EXECUTION_SUFFIX@"]
pub unsafe extern "C" fn attached_molt_guarded_class_def(_context: u64, _arg0: u64, _arg1: u64, _arg2: u64, _arg3: u64, _arg4: u64, _arg5: u64, _arg6: u64, _arg7: u64) ->u64 {
    assert_eq!(_context, fixed_execution_context(), "wrong attached context");
    unsafe { molt_guarded_class_def(_arg0, _arg1, _arg2, _arg3, _arg4, _arg5, _arg6, _arg7) }
}
#[allow(clippy::too_many_arguments, reason = "the body takes the intrinsic ABI's parameters one for one")]
pub unsafe fn molt_guarded_class_def(name:u64,bases:u64,nbases:u64,attrs:u64,nattrs:u64,size:u64,version:u64,flags:u64) ->u64 {
    assert_eq!(name,NONE); assert_eq!([nbases,nattrs,size,version,flags],[1,1,16,7,3]);
    let words=unsafe { [*(bases as *const u64), *(attrs as *const u64), *((attrs as *const u64).add(1))] };
    unsafe {construct(words.as_ptr() as u64,3)}
}
#[export_name = "molt_exception_pending@EXECUTION_SUFFIX@"]
pub extern "C" fn attached_molt_exception_pending(_context: u64) ->u64 {
    assert_eq!(_context, fixed_execution_context(), "wrong attached context");
    molt_exception_pending()
}
pub fn molt_exception_pending() ->u64 {unsafe {*FixtureThreadRecord::pending(core::ptr::addr_of_mut!(PENDING_RECORD)) as u64}}
fn fixture_thread_record() ->u64 {unsafe { *FixtureThreadRecord::work(core::ptr::addr_of_mut!(PENDING_RECORD)) = core::ptr::addr_of!(WORK_WORD) as u64; } core::ptr::addr_of!(PENDING_RECORD) as u64}
#[export_name = "molt_async_work_poll_and_exception_pending@EXECUTION_SUFFIX@"]
pub extern "C" fn attached_molt_async_work_poll_and_exception_pending(_context: u64) ->u64 {
    assert_eq!(_context, fixed_execution_context(), "wrong attached context");
    molt_async_work_poll_and_exception_pending()
}
pub fn molt_async_work_poll_and_exception_pending() ->u64 {molt_exception_pending()}
#[no_mangle] pub extern "C" fn fixed_reset(ctor_failure:u64) {
    assert_eq!(fixed_live(),0); ATTEMPTS.store(0,SeqCst); CALLS.store(0,SeqCst);
    DICT_SETS.store(0,SeqCst);
    CTOR_FAIL.store(ctor_failure,SeqCst); unsafe {*FixtureThreadRecord::pending(core::ptr::addr_of_mut!(PENDING_RECORD))=0;}
}
#[no_mangle] pub extern "C" fn fixed_live()->u64 {FIRST.load(SeqCst)+SECOND.load(SeqCst)+RESULT.load(SeqCst)}
#[no_mangle] pub extern "C" fn fixed_attempts()->u64 {ATTEMPTS.load(SeqCst)}
#[no_mangle] pub extern "C" fn fixed_calls()->u64 {CALLS.load(SeqCst)}
#[no_mangle] pub extern "C" fn fixed_dict_set_calls()->u64 {DICT_SETS.load(SeqCst)}

// This isolated provider has no runtime execution attachment or lease.
#[export_name = "molt_refcount_admission@EXECUTION_SUFFIX@"]
pub extern "C" fn attached_molt_refcount_admission(_context: u64) -> u64 {
    assert_eq!(_context, fixed_execution_context(), "wrong attached context");
    molt_refcount_admission()
}
pub fn molt_refcount_admission() -> u64 { 0 }
"#.replace("@ABI@", molt_codegen_abi::GENERATED_OBJECT_ABI_SYMBOL)
      .replace("@NONE@", &(molt_codegen_abi::box_none_bits() as u64).to_string());
    let harness = r#"
const NONE:u64=@NONE@;
extern "C" { fn fixed_execution_context() -> u64;
 #[link_name = "fixed_tuple@EXECUTION_SUFFIX@"] fn fixed_tuple(_context: u64)->u64; #[link_name = "fixed_list@EXECUTION_SUFFIX@"] fn fixed_list(_context: u64)->u64; #[link_name = "fixed_discard@EXECUTION_SUFFIX@"] fn fixed_discard(_context: u64);
 #[link_name = "fixed_class@EXECUTION_SUFFIX@"] fn fixed_class(_context: u64)->u64; #[link_name = "fixed_class_discard@EXECUTION_SUFFIX@"] fn fixed_class_discard(_context: u64);
 #[link_name = "fixed_slice@EXECUTION_SUFFIX@"] fn fixed_slice(_context: u64)->u64; #[link_name = "fixed_slice_discard@EXECUTION_SUFFIX@"] fn fixed_slice_discard(_context: u64);
 #[link_name = "fixed_subscript_slice@EXECUTION_SUFFIX@"] fn fixed_subscript_slice(_context: u64)->u64; #[link_name = "fixed_subscript_slice_discard@EXECUTION_SUFFIX@"] fn fixed_subscript_slice_discard(_context: u64);
 #[link_name = "fixed_index@EXECUTION_SUFFIX@"] fn fixed_index(_context: u64)->u64; #[link_name = "fixed_index_discard@EXECUTION_SUFFIX@"] fn fixed_index_discard(_context: u64); #[link_name = "fixed_store_index@EXECUTION_SUFFIX@"] fn fixed_store_index(_context: u64); #[link_name = "fixed_del_index@EXECUTION_SUFFIX@"] fn fixed_del_index(_context: u64);
 #[link_name = "fixed_dict_set@EXECUTION_SUFFIX@"] fn fixed_dict_set(_context: u64); #[link_name = "fixed_dict_update_missing@EXECUTION_SUFFIX@"] fn fixed_dict_update_missing(_context: u64); #[link_name = "fixed_dict_get@EXECUTION_SUFFIX@"] fn fixed_dict_get(_context: u64)->u64;
 #[link_name = "fixed_dict_get_discard@EXECUTION_SUFFIX@"] fn fixed_dict_get_discard(_context: u64); #[link_name = "fixed_set_add@EXECUTION_SUFFIX@"] fn fixed_set_add(_context: u64);
 #[link_name = "fixed_vec_sum@EXECUTION_SUFFIX@"] fn fixed_vec_sum(_context: u64)->u64; #[link_name = "fixed_vec_sum_discard@EXECUTION_SUFFIX@"] fn fixed_vec_sum_discard(_context: u64);
 #[link_name = "fixed_vec_prod@EXECUTION_SUFFIX@"] fn fixed_vec_prod(_context: u64)->u64; #[link_name = "fixed_vec_prod_discard@EXECUTION_SUFFIX@"] fn fixed_vec_prod_discard(_context: u64);
 #[link_name = "fixed_vec_min@EXECUTION_SUFFIX@"] fn fixed_vec_min(_context: u64)->u64; #[link_name = "fixed_vec_min_discard@EXECUTION_SUFFIX@"] fn fixed_vec_min_discard(_context: u64);
 #[link_name = "fixed_vec_max@EXECUTION_SUFFIX@"] fn fixed_vec_max(_context: u64)->u64; #[link_name = "fixed_vec_max_discard@EXECUTION_SUFFIX@"] fn fixed_vec_max_discard(_context: u64);
 #[link_name = "fixed_operator_index@EXECUTION_SUFFIX@"] fn fixed_operator_index(_context: u64)->u64; #[link_name = "fixed_operator_index_discard@EXECUTION_SUFFIX@"] fn fixed_operator_index_discard(_context: u64);
 fn fixed_reset(ctor_failure:u64); fn fixed_live()->u64;
 fn fixed_attempts()->u64; fn fixed_calls()->u64; fn fixed_dict_set_calls()->u64;
 #[link_name = "molt_exception_pending@EXECUTION_SUFFIX@"] fn molt_exception_pending(_context: u64)->u64;
 #[link_name = "molt_dec_ref_obj@EXECUTION_SUFFIX@"] fn molt_dec_ref_obj(_context: u64, value:u64);
}
fn main() {unsafe {
 // Every mint is fixed, so every consumer runs. A fixed constructor (tuple,
 // list, slice) never fails; the others may fail with their exception pending.
 for (run,fixed) in [(fixed_tuple as unsafe extern "C" fn(u64)->u64,true), (fixed_list,true), (fixed_class,false), (fixed_slice,true), (fixed_subscript_slice,false), (fixed_vec_sum,false), (fixed_vec_prod,false), (fixed_vec_min,false), (fixed_vec_max,false)] {
  for ctor_failure in if fixed {&[0][..]} else {&[0,1][..]} {
   let ctor_failure=*ctor_failure;
   fixed_reset(ctor_failure); let result=run(fixed_execution_context());
   let success=ctor_failure==0;
   assert_eq!(result,if success {@PTR_200@} else {NONE});
   assert_eq!(fixed_attempts(),2);
   assert_eq!(fixed_calls(),1);
   assert_eq!(fixed_live(),if success {4} else {0});
   assert_eq!(molt_exception_pending(fixed_execution_context()),u64::from(!success));
   if success {molt_dec_ref_obj(fixed_execution_context(), result)} assert_eq!(fixed_live(),0);
  }
 }
 for (run,fixed) in [(fixed_discard as unsafe extern "C" fn(u64),true), (fixed_class_discard,false), (fixed_slice_discard,true), (fixed_subscript_slice_discard,false), (fixed_vec_sum_discard,false), (fixed_vec_prod_discard,false), (fixed_vec_min_discard,false), (fixed_vec_max_discard,false)] {
  for consumer_failure in if fixed {&[0][..]} else {&[0,1][..]} {
   let consumer_failure=*consumer_failure;
   fixed_reset(consumer_failure); run(fixed_execution_context()); assert_eq!(fixed_live(),0);
   assert_eq!(fixed_attempts(),2);
   assert_eq!(fixed_calls(),1);
   assert_eq!(molt_exception_pending(fixed_execution_context()),u64::from(consumer_failure!=0));
  }
 }
 // operator.index returns a fresh owned result after borrowing one boxed input.
 for consumer_failure in [0,1] {
  let success=consumer_failure==0;
  fixed_reset(consumer_failure); let result=fixed_operator_index(fixed_execution_context());
  assert_eq!(result,if success {@PTR_200@} else {NONE});
  assert_eq!(fixed_attempts(),1); assert_eq!(fixed_calls(),1);
  assert_eq!(fixed_live(),u64::from(success));
  assert_eq!(molt_exception_pending(fixed_execution_context()),u64::from(!success));
  if success {molt_dec_ref_obj(fixed_execution_context(), result)} assert_eq!(fixed_live(),0);
  fixed_reset(consumer_failure); fixed_operator_index_discard(fixed_execution_context());
  assert_eq!(fixed_live(),0); assert_eq!(fixed_attempts(),1);
  assert_eq!(fixed_calls(),1);
  assert_eq!(molt_exception_pending(fixed_execution_context()),u64::from(!success));
 }
 // An owned result may alias a borrowed operand: the key keeps its box through
 // the result's own credit after the transaction releases its temporaries.
 for (run,discard) in [(fixed_index as unsafe extern "C" fn(u64)->u64,fixed_index_discard as unsafe extern "C" fn(u64)),(fixed_dict_get,fixed_dict_get_discard)] {
 for consumer_failure in [0,1] {
  let success=consumer_failure==0;
  fixed_reset(consumer_failure); let result=run(fixed_execution_context());
  assert_eq!(result,if success {@PTR_102@} else {NONE});
  assert_eq!(fixed_attempts(),2);
  assert_eq!(fixed_calls(),1);
  assert_eq!(fixed_live(),u64::from(success));
  assert_eq!(molt_exception_pending(fixed_execution_context()),u64::from(!success));
  if success {molt_dec_ref_obj(fixed_execution_context(), result)} assert_eq!(fixed_live(),0);
  fixed_reset(consumer_failure); discard(fixed_execution_context());
  assert_eq!(fixed_live(),0); assert_eq!(fixed_calls(),1);
  assert_eq!(molt_exception_pending(fixed_execution_context()),u64::from(!success));
 }
 }
 // Statements discard the borrowed container return, which aliases the first
 // operand's box; only the transaction releases that box.
 for (run,boxes,dict_sets) in [(fixed_store_index as unsafe extern "C" fn(u64),2,0),(fixed_del_index,1,0),(fixed_dict_set,2,1),(fixed_dict_update_missing,2,0),(fixed_set_add,2,0)] {
  for consumer_failure in [0,1] {
   fixed_reset(consumer_failure); run(fixed_execution_context());
   assert_eq!(fixed_attempts(),boxes);
   assert_eq!(fixed_calls(),1);
   assert_eq!(fixed_dict_set_calls(),dict_sets,"dict_set selects its direct provider, never the general store protocol");
   assert_eq!(fixed_live(),0);
   assert_eq!(molt_exception_pending(fixed_execution_context()),u64::from(consumer_failure!=0));
  }
 }
}}
"#
    .replace(
        "@NONE@",
        &(molt_codegen_abi::box_none_bits() as u64).to_string(),
    );
    link_and_run_native_object(
        &rustc,
        "native-fixed-aggregate-owners",
        object_bytes,
        &format!(
            "{}{}",
            provider,
            native_object_execution::execution_context_fixture_source("fixture_thread_record()")
        ),
        &harness,
        "native fixed aggregate materialization and ownership",
    );
}
