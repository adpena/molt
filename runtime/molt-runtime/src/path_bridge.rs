//! FFI bridge shims for `molt-runtime-path`.
//!
//! Each function here is a thin `#[no_mangle] extern "C"` wrapper around an
//! internal `pub(crate)` function.  The path crate declares matching
//! `extern "C"` imports and they are resolved at link time.

use crate::BuiltinExc;
use crate::audit::AuditArgs;
use crate::object::ops_format::string_obj_bytes as _string_obj_bytes;
use crate::*;

// ---------------------------------------------------------------------------
// Exception / error handling
// ---------------------------------------------------------------------------

#[unsafe(export_name = molt_codegen_abi::attached_symbol!("__molt_path_raise_exception"))]
pub extern "C" fn __molt_path_raise_exception(
    __molt_context: u64,
    kind_code: u16,
    msg_ptr: *const u8,
    msg_len: usize,
) -> u64 {
    {
        let _py = unsafe { crate::PyToken::from_attached_context(__molt_context) };
        let msg = unsafe { std::slice::from_raw_parts(msg_ptr, msg_len) };
        crate::builtins::exceptions::raise_exception_code_bytes(_py, kind_code, msg)
    }
}

#[unsafe(export_name = molt_codegen_abi::attached_symbol!("__molt_path_exception_pending"))]
pub extern "C" fn __molt_path_exception_pending(__molt_context: u64) -> i32 {
    {
        let _py = unsafe { crate::PyToken::from_attached_context(__molt_context) };
        if exception_pending(_py) { 1 } else { 0 }
    }
}

/// The error that the path crate sent: a system number, or the text of an error
/// without one.
///
/// # Safety
/// `text` must be valid for `len` bytes of UTF-8.
unsafe fn native_error(raw_error: i64, text: *const u8, len: usize) -> std::io::Error {
    match i32::try_from(raw_error) {
        Ok(raw) => std::io::Error::from_raw_os_error(raw),
        Err(_) => {
            let text = unsafe { std::slice::from_raw_parts(text, len) };
            std::io::Error::other(String::from_utf8_lossy(text).into_owned())
        }
    }
}

#[unsafe(export_name = molt_codegen_abi::attached_symbol!("__molt_path_raise_os_error"))]
pub extern "C" fn __molt_path_raise_os_error(
    __molt_context: u64,
    raw_error: i64,
    err_msg_ptr: *const u8,
    err_msg_len: usize,
    ctx_ptr: *const u8,
    ctx_len: usize,
) -> u64 {
    {
        let _py = unsafe { crate::PyToken::from_attached_context(__molt_context) };
        let ctx =
            unsafe { std::str::from_utf8_unchecked(std::slice::from_raw_parts(ctx_ptr, ctx_len)) };
        let err = unsafe { native_error(raw_error, err_msg_ptr, err_msg_len) };
        crate::builtins::io::PathIoError::from_native(err).raise(_py, ctx)
    }
}

#[unsafe(export_name = molt_codegen_abi::attached_symbol!("__molt_path_raise_os_error_errno"))]
pub extern "C" fn __molt_path_raise_os_error_errno(
    __molt_context: u64,
    errno: i64,
    ctx_ptr: *const u8,
    ctx_len: usize,
) -> u64 {
    {
        let _py = unsafe { crate::PyToken::from_attached_context(__molt_context) };
        let ctx =
            unsafe { std::str::from_utf8_unchecked(std::slice::from_raw_parts(ctx_ptr, ctx_len)) };
        raise_os_error_errno::<u64>(_py, errno, ctx)
    }
}

#[unsafe(export_name = molt_codegen_abi::attached_symbol!("__molt_path_raise_os_error_filename"))]
pub extern "C" fn __molt_path_raise_os_error_filename(
    __molt_context: u64,
    raw_error: i64,
    err_msg_ptr: *const u8,
    err_msg_len: usize,
    filename_bits: u64,
) -> u64 {
    let _py = unsafe { crate::PyToken::from_attached_context(__molt_context) };
    let err = unsafe { native_error(raw_error, err_msg_ptr, err_msg_len) };
    crate::builtins::io::PathIoError::from_native(err).raise_errno(_py, Some(filename_bits))
}

// ---------------------------------------------------------------------------
// Object allocation
// ---------------------------------------------------------------------------

#[unsafe(export_name = molt_codegen_abi::attached_symbol!("__molt_path_alloc_tuple"))]
pub extern "C" fn __molt_path_alloc_tuple(
    __molt_context: u64,
    elems_ptr: *const u64,
    elems_len: usize,
) -> *mut u8 {
    {
        let _py = unsafe { crate::PyToken::from_attached_context(__molt_context) };
        let elems = unsafe { std::slice::from_raw_parts(elems_ptr, elems_len) };
        alloc_tuple(_py, elems)
    }
}

#[unsafe(export_name = molt_codegen_abi::attached_symbol!("__molt_path_alloc_list"))]
pub extern "C" fn __molt_path_alloc_list(
    __molt_context: u64,
    elems_ptr: *const u64,
    elems_len: usize,
) -> *mut u8 {
    {
        let _py = unsafe { crate::PyToken::from_attached_context(__molt_context) };
        let elems = unsafe { std::slice::from_raw_parts(elems_ptr, elems_len) };
        alloc_list(_py, elems)
    }
}

#[unsafe(export_name = molt_codegen_abi::attached_symbol!("__molt_path_alloc_string"))]
pub extern "C" fn __molt_path_alloc_string(
    __molt_context: u64,
    data_ptr: *const u8,
    data_len: usize,
) -> *mut u8 {
    {
        let _py = unsafe { crate::PyToken::from_attached_context(__molt_context) };
        let data = unsafe { std::slice::from_raw_parts(data_ptr, data_len) };
        alloc_string(_py, data)
    }
}

#[unsafe(export_name = molt_codegen_abi::attached_symbol!("__molt_path_alloc_bytes"))]
pub extern "C" fn __molt_path_alloc_bytes(
    __molt_context: u64,
    data_ptr: *const u8,
    data_len: usize,
) -> *mut u8 {
    {
        let _py = unsafe { crate::PyToken::from_attached_context(__molt_context) };
        let data = unsafe { std::slice::from_raw_parts(data_ptr, data_len) };
        alloc_bytes(_py, data)
    }
}

#[unsafe(export_name = molt_codegen_abi::attached_symbol!("__molt_path_alloc_dict_with_pairs"))]
pub extern "C" fn __molt_path_alloc_dict_with_pairs(
    __molt_context: u64,
    pairs_ptr: *const u64,
    pairs_len: usize,
) -> *mut u8 {
    {
        let _py = unsafe { crate::PyToken::from_attached_context(__molt_context) };
        let pairs = unsafe { std::slice::from_raw_parts(pairs_ptr, pairs_len) };
        alloc_dict_with_pairs(_py, pairs)
    }
}

// ---------------------------------------------------------------------------
// Object inspection
// ---------------------------------------------------------------------------

#[unsafe(no_mangle)]
pub extern "C" fn __molt_path_object_type_id(ptr: *mut u8) -> u32 {
    unsafe { object_type_id(ptr) }
}

#[unsafe(no_mangle)]
pub extern "C" fn __molt_path_string_obj_to_owned(
    bits: u64,
    out_ptr: *mut *const u8,
    out_len: *mut usize,
) -> i32 {
    let obj = obj_from_bits(bits);
    match _string_obj_bytes(obj) {
        Some(s) => {
            let bytes = s.into_boxed_slice();
            unsafe { crate::resource::bridge_buffer::export_u8_box(bytes, out_ptr, out_len) }
        }
        None => 0,
    }
}

#[unsafe(export_name = molt_codegen_abi::attached_symbol!("__molt_path_is_truthy"))]
pub extern "C" fn __molt_path_is_truthy(__molt_context: u64, bits: u64) -> i32 {
    {
        let _py = unsafe { crate::PyToken::from_attached_context(__molt_context) };
        let obj = obj_from_bits(bits);
        if is_truthy(_py, obj) { 1 } else { 0 }
    }
}

#[unsafe(no_mangle)]
pub extern "C" fn __molt_path_bytes_like_slice(
    ptr: *mut u8,
    out_ptr: *mut *const u8,
    out_len: *mut usize,
) -> i32 {
    match unsafe { crate::object::memoryview::bytes_like_slice(ptr) } {
        Some(slice) => {
            unsafe {
                *out_ptr = slice.as_ptr();
                *out_len = slice.len();
            }
            1
        }
        None => 0,
    }
}

// ---------------------------------------------------------------------------
// Reference counting
// ---------------------------------------------------------------------------

#[unsafe(export_name = molt_codegen_abi::attached_symbol!("__molt_path_dec_ref_bits"))]
pub extern "C" fn __molt_path_dec_ref_bits(__molt_context: u64, bits: u64) {
    {
        let _py = unsafe { crate::PyToken::from_attached_context(__molt_context) };
        dec_ref_bits(_py, bits);
    }
}

#[unsafe(export_name = molt_codegen_abi::attached_symbol!("__molt_path_inc_ref_bits"))]
pub extern "C" fn __molt_path_inc_ref_bits(__molt_context: u64, bits: u64) {
    {
        let _py = unsafe { crate::PyToken::from_attached_context(__molt_context) };
        inc_ref_bits(_py, bits);
    }
}

// ---------------------------------------------------------------------------
// Numeric helpers
// ---------------------------------------------------------------------------

#[unsafe(no_mangle)]
pub extern "C" fn __molt_path_to_i64(bits: u64, out: *mut i64) -> i32 {
    let obj = obj_from_bits(bits);
    match to_i64(obj) {
        Some(v) => {
            unsafe {
                *out = v;
            }
            1
        }
        None => 0,
    }
}

#[unsafe(no_mangle)]
pub extern "C" fn __molt_path_to_f64(bits: u64, out: *mut f64) -> i32 {
    let obj = obj_from_bits(bits);
    match to_f64(obj) {
        Some(v) => {
            unsafe {
                *out = v;
            }
            1
        }
        None => 0,
    }
}

// ---------------------------------------------------------------------------
// Container helpers
// ---------------------------------------------------------------------------

#[unsafe(export_name = molt_codegen_abi::attached_symbol!("__molt_path_seq_snapshot"))]
pub extern "C" fn __molt_path_seq_snapshot(
    __molt_context: u64,
    ptr: *mut u8,
    out_ptr: *mut *const u64,
    out_len: *mut usize,
) -> i32 {
    {
        let _py = unsafe { crate::PyToken::from_attached_context(__molt_context) };
        unsafe { crate::seq_snapshot_bridge::export(_py, ptr, out_ptr, out_len) }
    }
}

// ---------------------------------------------------------------------------
// Iteration helpers
// ---------------------------------------------------------------------------

// ---------------------------------------------------------------------------
// Capability helpers
// ---------------------------------------------------------------------------

/// Require a borrowed operation name and audit arguments from the path crate.
/// Returns 1 on success; on refusal writes the exact exception sentinel and
/// returns 0. All pointers are borrowed for this call, as in the other bridges.
#[unsafe(export_name = molt_codegen_abi::attached_symbol!("__molt_path_require_operation"))]
pub extern "C" fn __molt_path_require_operation(
    __molt_context: u64,
    operation_ptr: *const u8,
    operation_len: usize,
    arg_kind: u32,
    arg_ptr: *const u8,
    arg_len: usize,
    out_error_bits: *mut u64,
) -> i32 {
    {
        let _py = unsafe { crate::PyToken::from_attached_context(__molt_context) };
        let operation = unsafe {
            std::str::from_utf8_unchecked(std::slice::from_raw_parts(operation_ptr, operation_len))
        };
        let args = match arg_kind {
            0 => AuditArgs::None,
            1 => {
                let path = unsafe {
                    std::str::from_utf8_unchecked(std::slice::from_raw_parts(arg_ptr, arg_len))
                };
                AuditArgs::Path(path.to_string())
            }
            _ => {
                let error = raise_exception::<u64>(
                    _py,
                    BuiltinExc::ValueError,
                    "invalid path operation audit argument kind",
                );
                unsafe { *out_error_bits = error };
                return 0;
            }
        };
        match crate::require_named_operation::<u64>(_py, operation, args) {
            Ok(()) => 1,
            Err(error) => {
                unsafe { *out_error_bits = error };
                0
            }
        }
    }
}

// ---------------------------------------------------------------------------
// Hash helpers
// ---------------------------------------------------------------------------

#[unsafe(export_name = molt_codegen_abi::attached_symbol!("__molt_path_molt_object_hash"))]
pub extern "C" fn __molt_path_molt_object_hash(__molt_context: u64, bits: u64) -> u64 {
    let _py = unsafe { crate::PyToken::from_attached_context(__molt_context) };

    molt_object_hash_attached_body(_py, bits)
}

// ---------------------------------------------------------------------------
// Path resolution helpers
// ---------------------------------------------------------------------------

#[unsafe(export_name = molt_codegen_abi::attached_symbol!("__molt_path_path_from_bits"))]
pub extern "C" fn __molt_path_path_from_bits(
    __molt_context: u64,
    bits: u64,
    out_ptr: *mut *const u8,
    out_len: *mut usize,
    out_bytes: *mut bool,
) -> i32 {
    {
        let _py = unsafe { crate::PyToken::from_attached_context(__molt_context) };
        match crate::builtins::io::path_from_bits_with_flavor(_py, bits) {
            Ok((path, flavor)) => {
                unsafe { *out_bytes = flavor == crate::builtins::io::PathFlavor::Bytes };
                // Same-build, in-process transport preserves the OS representation.
                // These bytes are never an external serialization format.
                let bytes = path
                    .into_os_string()
                    .into_encoded_bytes()
                    .into_boxed_slice();
                unsafe { crate::resource::bridge_buffer::export_u8_box(bytes, out_ptr, out_len) }
            }
            Err(_) => 0,
        }
    }
}

#[unsafe(export_name = molt_codegen_abi::attached_symbol!("__molt_path_path_result"))]
pub extern "C" fn __molt_path_path_result(
    __molt_context: u64,
    data: *const u8,
    len: usize,
    bytes: bool,
) -> u64 {
    {
        let _py = unsafe { crate::PyToken::from_attached_context(__molt_context) };
        // Same-process, same-target OsStr bytes from the extracted path crate.
        let raw = unsafe { std::slice::from_raw_parts(data, len) };
        let path = unsafe { std::ffi::OsStr::from_encoded_bytes_unchecked(raw) };
        crate::builtins::io::path_result_bits(
            _py,
            std::path::Path::new(path),
            if bytes {
                crate::builtins::io::PathFlavor::Bytes
            } else {
                crate::builtins::io::PathFlavor::Str
            },
        )
    }
}

/// Return the canonical owned Python path, preserving str/bytes identity.
#[unsafe(export_name = molt_codegen_abi::attached_symbol!("__molt_path_fspath_bits"))]
pub extern "C" fn __molt_path_fspath_bits(__molt_context: u64, bits: u64) -> u64 {
    {
        let _py = unsafe { crate::PyToken::from_attached_context(__molt_context) };
        match crate::builtins::io_path_utils::fspath_bits_with_flavor(_py, bits) {
            Ok((path, _)) => path,
            Err(error) => error,
        }
    }
}

#[cfg(all(test, feature = "stdlib_path"))]
mod path_transport_tests {
    use super::*;

    #[test]
    fn canonical_pid_requires_exact_permission() {
        for grants in ["", "os.getpid"] {
            crate::test_support::RuntimeTestTransaction::with_explicit_capabilities(grants, |py| {
                let result = molt_os_getpid_attached_body(py.core_token());
                if grants.is_empty() {
                    assert_eq!(result, MoltObject::none().bits());
                    let error = crate::molt_exception_last_pending_attached_body(py);
                    let _owner = unsafe {
                        molt_runtime_core::OwnedRuntimeValue::from_owned_bits(
                            py.core_token(),
                            error,
                        )
                    };
                    assert!(crate::builtins::exceptions::exception_matches_kind(
                        py,
                        error,
                        crate::BuiltinExc::PermissionError
                    ));
                    crate::molt_exception_clear_attached_body(py);
                } else {
                    let pid = to_i64(obj_from_bits(result)).expect("PID integer");
                    #[cfg(not(target_arch = "wasm32"))]
                    assert_eq!(pid, std::process::id() as i64);
                    #[cfg(target_arch = "wasm32")]
                    assert!(pid >= 0);
                    assert!(!exception_pending(py));
                }
            });
        }
    }

    #[cfg(all(unix, not(target_arch = "wasm32")))]
    #[test]
    fn cached_platform_host_facts_require_each_runtime_permission() {
        use crate::builtins::platform_mod::*;
        let readers: [fn(&PyToken<'_>) -> u64; 7] = [
            |py| molt_platform_system_attached_body(py),
            |py| molt_platform_machine_attached_body(py),
            |py| molt_platform_node_attached_body(py),
            |py| molt_platform_release_attached_body(py),
            |py| molt_platform_version_attached_body(py),
            |py| {
                molt_platform_platform_attached_body(
                    py,
                    MoltObject::from_bool(false).bits(),
                    MoltObject::from_bool(false).bits(),
                )
            },
            |py| molt_platform_uname_attached_body(py),
        ];
        // Prime the process-wide cache, then start a new runtime without grants.
        // Checking only cache initialization would leak every subsequent read.
        for grants in ["os.uname", ""] {
            crate::test_support::RuntimeTestTransaction::with_explicit_capabilities(grants, |py| {
                for read in readers {
                    let bits = read(py);
                    if grants.is_empty() {
                        assert_eq!(bits, MoltObject::none().bits());
                        let error = crate::molt_exception_last_pending_attached_body(py);
                        let _owner = unsafe {
                            molt_runtime_core::OwnedRuntimeValue::from_owned_bits(
                                py.core_token(),
                                error,
                            )
                        };
                        assert!(crate::builtins::exceptions::exception_matches_kind(
                            py,
                            error,
                            crate::BuiltinExc::PermissionError
                        ));
                        crate::molt_exception_clear_attached_body(py);
                        assert_eq!(
                            crate::builtins::exceptions::format_exception_message(
                                py,
                                obj_from_bits(error).as_ptr().unwrap()
                            ),
                            "missing [os.uname] capabilities for 'os.uname'"
                        );
                    } else {
                        assert!(!obj_from_bits(bits).is_none());
                        assert!(!exception_pending(py));
                        dec_ref_bits(py, bits);
                    }
                }
                // Compile-time metadata does not disclose host uname state.
                let bits = molt_platform_processor_attached_body(py);
                assert!(!obj_from_bits(bits).is_none());
                assert!(!exception_pending(py));
                dec_ref_bits(py, bits);
            });
        }
    }

    #[test]
    fn path_operation_bridges_preserve_exact_grants_and_complete_refusal() {
        for (grants, missing) in [
            ("os.cpu_count", Some("fs.read, fs.write")),
            ("os.cpu_count,fs.read", Some("fs.write")),
            ("os.cpu_count,fs.read,fs.write", None),
        ] {
            crate::test_support::RuntimeTestTransaction::with_explicit_capabilities(grants, |py| {
                assert!(!crate::has_named_capability(py, "process"));
                let cpu_count =
                    molt_runtime_path::os_ext::molt_os_cpu_count_attached_body(py.core_token());
                assert!(to_i64(obj_from_bits(cpu_count)).is_some_and(|count| count > 0));
                assert!(!exception_pending(py));

                // Both extracted and reduced-profile bridges must transport
                // the same canonical decision, including every missing grant.
                for extracted in [true, false] {
                    let result = molt_runtime_core::with_core_gil!(core, {
                        if extracted {
                            molt_runtime_path::bridge::require_operation(
                                core,
                                "shutil.copy",
                                molt_runtime_path::bridge::AuditArg::Path("source".into()),
                            )
                        } else {
                            crate::bridge::require_operation(
                                core,
                                "shutil.copy",
                                crate::bridge::AuditArg::Path("source".into()),
                            )
                        }
                    });
                    if let Some(missing) = missing {
                        assert_eq!(result, Err(MoltObject::none().bits()));
                        assert!(exception_pending(py));
                        let exception = crate::molt_exception_last_pending_attached_body(py);
                        let _exception_owner = unsafe {
                            molt_runtime_core::OwnedRuntimeValue::from_owned_bits(
                                py.core_token(),
                                exception,
                            )
                        };
                        assert!(crate::builtins::exceptions::exception_matches_kind(
                            py,
                            exception,
                            crate::BuiltinExc::PermissionError
                        ));
                        crate::molt_exception_clear_attached_body(py);
                        assert_eq!(
                            crate::builtins::exceptions::format_exception_message(
                                py,
                                obj_from_bits(exception).as_ptr().unwrap(),
                            ),
                            format!("missing [{missing}] capabilities for 'shutil.copy'"),
                        );
                    } else {
                        assert_eq!(result, Ok(()));
                        assert!(!exception_pending(py));
                    }
                }

                // Successful FFI transport must leave failure-only output
                // untouched; an unknown operation must never be admitted.
                let operation = "os.cpu_count";
                let marker = MoltObject::from_int(73).bits();
                let mut error_bits = marker;
                assert_eq!(
                    __molt_path_require_operation(
                        py.attached_context(),
                        operation.as_ptr(),
                        operation.len(),
                        0,
                        std::ptr::null(),
                        0,
                        &mut error_bits,
                    ),
                    1
                );
                assert_eq!(error_bits, marker);
                let operation = "path.operation.unknown";
                assert_eq!(
                    __molt_path_require_operation(
                        py.attached_context(),
                        operation.as_ptr(),
                        operation.len(),
                        0,
                        std::ptr::null(),
                        0,
                        &mut error_bits,
                    ),
                    0
                );
                assert_eq!(error_bits, MoltObject::none().bits());
                let exception = crate::molt_exception_last_pending_attached_body(py);
                let _exception_owner = unsafe {
                    molt_runtime_core::OwnedRuntimeValue::from_owned_bits(
                        py.core_token(),
                        exception,
                    )
                };
                assert!(crate::builtins::exceptions::exception_matches_kind(
                    py,
                    exception,
                    crate::BuiltinExc::ValueError
                ));
                crate::molt_exception_clear_attached_body(py);
            });
        }
    }

    #[test]
    fn fspath_transports_preserve_owned_identity_and_type_errors() {
        let _transaction = crate::test_support::RuntimeTestTransaction::new();
        crate::with_gil_entry_nopanic!(py, {
            type FspathTransport = (&'static str, fn(&molt_runtime_core::PyToken, u64) -> u64);
            let transports: [FspathTransport; 3] = [
                ("direct", crate::bridge::fspath_bits),
                ("satellite", molt_runtime_path::bridge::fspath_bits),
                ("public", |py, bits| {
                    molt_runtime_path::os_ext::molt_os_fspath_attached_body(py, bits)
                }),
            ];
            for (name, transport) in transports {
                for pointer in [
                    alloc_string(py, b"molt-fspath-owned-text"),
                    alloc_bytes(py, b"molt-fspath-owned-\xff"),
                ] {
                    assert!(!pointer.is_null());
                    let _input_owner = crate::PtrDropGuard::new(py, pointer);
                    let bits = MoltObject::from_ptr(pointer).bits();
                    let references =
                        || unsafe { (*crate::header_from_obj_ptr(pointer)).ref_count_snapshot() };
                    let before = references();
                    let result = transport(py.core_token(), bits);
                    assert!(!exception_pending(py), "{name}");
                    assert_eq!(result, bits, "{name}: preserve str/bytes identity");
                    assert_eq!(references(), before + 1, "{name}: return an owned result");
                    dec_ref_bits(py, result);
                    assert_eq!(references(), before, "{name}: release exactly one result");
                }
                let result = transport(py.core_token(), MoltObject::from_int(42).bits());
                assert_eq!(result, MoltObject::none().bits(), "{name}");
                assert!(exception_pending(py), "{name}");
                let exception = crate::molt_exception_last_pending_attached_body(py);
                let _exception_owner = unsafe {
                    molt_runtime_core::OwnedRuntimeValue::from_owned_bits(
                        py.core_token(),
                        exception,
                    )
                };
                assert!(
                    crate::builtins::exceptions::exception_matches_kind(
                        py,
                        exception,
                        crate::BuiltinExc::TypeError
                    ),
                    "{name}"
                );
                crate::molt_exception_clear_attached_body(py);
                assert_eq!(
                    crate::builtins::exceptions::format_exception_message(
                        py,
                        obj_from_bits(exception).as_ptr().unwrap()
                    ),
                    "expected str, bytes or os.PathLike object, not int",
                    "{name}",
                );
            }
        });
    }

    #[test]
    fn path_bridge_preserves_bytes_and_does_not_publish_failure_output() {
        let _transaction = crate::test_support::RuntimeTestTransaction::new();
        crate::with_gil_entry_nopanic!(py, {
            let input = b"molt-path-transport";
            let ptr = alloc_bytes(py, input);
            assert!(!ptr.is_null());
            let _owner = crate::PtrDropGuard::new(py, ptr);
            let bits = MoltObject::from_ptr(ptr).bits();
            molt_runtime_core::with_core_gil!(core, {
                let path = molt_runtime_path::bridge::path_from_bits(core, bits).unwrap();
                assert_eq!(path, std::path::PathBuf::from("molt-path-transport"));
            });
            let result =
                molt_runtime_path::os_ext::molt_os_fspath_attached_body(py.core_token(), bits);
            let _result_owner = unsafe {
                molt_runtime_core::OwnedRuntimeValue::from_owned_bits(py.core_token(), result)
            };
            assert_eq!(
                result, bits,
                "public fspath must retain the original bytes result"
            );
            assert!(!exception_pending(py));

            let marker = b"unchanged output";
            let mut out = marker.as_ptr();
            let mut length = marker.len();
            assert_eq!(
                __molt_path_path_from_bits(
                    py.attached_context(),
                    MoltObject::from_int(42).bits(),
                    &mut out,
                    &mut length,
                    &mut false
                ),
                0
            );
            assert_eq!(out, marker.as_ptr());
            assert_eq!(length, marker.len());
            assert!(exception_pending(py));
            let exception = crate::molt_exception_last_pending_attached_body(py);
            let _exception_owner = unsafe {
                molt_runtime_core::OwnedRuntimeValue::from_owned_bits(py.core_token(), exception)
            };
            assert!(crate::builtins::exceptions::exception_matches_kind(
                py,
                exception,
                crate::BuiltinExc::TypeError
            ));
            crate::molt_exception_clear_attached_body(py);
        });
    }

    #[cfg(unix)]
    #[test]
    fn path_bridge_roundtrips_non_utf8_os_bytes_through_the_real_consumer() {
        use std::os::unix::ffi::OsStrExt;
        let _transaction = crate::test_support::RuntimeTestTransaction::new();
        crate::with_gil_entry_nopanic!(py, {
            let input = b"molt-path-\xff";
            let ptr = alloc_bytes(py, input);
            assert!(!ptr.is_null());
            let _owner = crate::PtrDropGuard::new(py, ptr);
            let bits = MoltObject::from_ptr(ptr).bits();
            molt_runtime_core::with_core_gil!(core, {
                let path = molt_runtime_path::bridge::path_from_bits(core, bits).unwrap();
                assert_eq!(path.as_os_str().as_bytes(), input);
            });
            assert!(!exception_pending(py));
        });
    }
}

#[unsafe(export_name = molt_codegen_abi::attached_symbol!("__molt_path_dir_fd"))]
pub unsafe extern "C" fn __molt_path_dir_fd(__molt_context: u64, bits: u64, out: *mut i32) -> i32 {
    let py = unsafe { crate::PyToken::from_attached_context(__molt_context) };
    let Some(value) = crate::builtins::numbers::dir_fd_from_obj(py, bits) else {
        return 0;
    };
    unsafe { *out = value };
    1
}

/// 1 with the descriptor in `out`, 2 for a path, 0 with an exception pending.
#[unsafe(export_name = molt_codegen_abi::attached_symbol!("__molt_path_descriptor"))]
pub unsafe extern "C" fn __molt_path_descriptor(
    __molt_context: u64,
    bits: u64,
    out: *mut i32,
) -> i32 {
    let py = unsafe { crate::PyToken::from_attached_context(__molt_context) };
    match crate::builtins::numbers::descriptor_of_path_argument(py, bits) {
        Ok(Some(value)) => {
            unsafe { *out = value };
            1
        }
        Ok(None) => 2,
        Err(()) => 0,
    }
}

#[unsafe(export_name = molt_codegen_abi::attached_symbol!("__molt_path_index_c_int"))]
pub unsafe extern "C" fn __molt_path_index_c_int(
    __molt_context: u64,
    bits: u64,
    out: *mut i32,
) -> i32 {
    {
        let py = unsafe { crate::PyToken::from_attached_context(__molt_context) };
        let Some(value) = crate::builtins::numbers::index_c_int_from_obj(py, bits) else {
            return 0;
        };
        unsafe {
            *out = value;
        }
        1
    }
}

#[unsafe(export_name = molt_codegen_abi::attached_symbol!("__molt_path_index_i64"))]
pub unsafe extern "C" fn __molt_path_index_i64(
    __molt_context: u64,
    bits: u64,
    out: *mut i64,
) -> i32 {
    {
        let py = unsafe { crate::PyToken::from_attached_context(__molt_context) };
        // Every path-crate consumer (lseek pos, truncate/ftruncate length)
        // takes CPython's `Py_off_t` argument.
        let Some(value) = crate::builtins::numbers::index_off_t_from_obj(py, bits) else {
            return 0;
        };
        unsafe {
            *out = value;
        }
        1
    }
}

/// Fixed stack receiver; -1 is a raised error, 0 an explicitly suppressed OS
/// failure, 1 initialized metadata. Policy failures are never suppressed.
#[unsafe(export_name = molt_codegen_abi::attached_symbol!("__molt_path_metadata"))]
pub extern "C" fn __molt_path_metadata(
    __molt_context: u64,
    path: *const u8,
    len: usize,
    follow: bool,
    operation: *const std::ffi::c_void,
    suppress: bool,
    out: *mut molt_runtime_platform::stat_support::PathMetadata,
) -> i32 {
    {
        let py = unsafe { crate::PyToken::from_attached_context(__molt_context) };
        let path = unsafe {
            std::ffi::OsStr::from_encoded_bytes_unchecked(std::slice::from_raw_parts(path, len))
        };
        let operation = unsafe { *operation.cast::<OperationId>() };
        match crate::builtins::io::path_metadata(py, std::path::Path::new(path), follow, operation)
        {
            Err(_) => -1,
            Ok(Ok(metadata)) => {
                unsafe {
                    out.write(metadata);
                }
                1
            }
            Ok(Err(_)) if suppress => 0,
            Ok(Err(error)) => {
                error.raise(py, operation.as_str());
                -1
            }
        }
    }
}

#[unsafe(export_name = molt_codegen_abi::attached_symbol!("__molt_path_samefile"))]
pub extern "C" fn __molt_path_samefile(
    __molt_context: u64,
    left: *const u8,
    left_len: usize,
    right: *const u8,
    right_len: usize,
    operation: *const std::ffi::c_void,
) -> u64 {
    {
        let py = unsafe { crate::PyToken::from_attached_context(__molt_context) };
        let left = unsafe {
            std::ffi::OsStr::from_encoded_bytes_unchecked(std::slice::from_raw_parts(
                left, left_len,
            ))
        };
        let right = unsafe {
            std::ffi::OsStr::from_encoded_bytes_unchecked(std::slice::from_raw_parts(
                right, right_len,
            ))
        };
        let operation = unsafe { *operation.cast::<OperationId>() };
        match crate::builtins::io::paths_same_file(
            py,
            std::path::Path::new(left),
            std::path::Path::new(right),
            operation,
        ) {
            Err(error) => error,
            Ok(Ok(same)) => MoltObject::from_bool(same).bits(),
            Ok(Err(error)) => error.raise(py, operation.as_str()),
        }
    }
}

#[unsafe(export_name = molt_codegen_abi::attached_symbol!("__molt_path_readlink"))]
pub extern "C" fn __molt_path_readlink(
    __molt_context: u64,
    path: *const u8,
    len: usize,
    bytes: bool,
) -> u64 {
    {
        let py = unsafe { crate::PyToken::from_attached_context(__molt_context) };
        let path = unsafe {
            std::ffi::OsStr::from_encoded_bytes_unchecked(std::slice::from_raw_parts(path, len))
        };
        match crate::builtins::io::path_read_link(
            py,
            std::path::Path::new(path),
            OperationId::OsReadlink,
        ) {
            Err(error) => error,
            Ok(Ok(value)) => crate::builtins::io::path_result_bits(
                py,
                &value,
                if bytes {
                    crate::builtins::io::PathFlavor::Bytes
                } else {
                    crate::builtins::io::PathFlavor::Str
                },
            ),
            Ok(Err(error)) => error.raise(py, "readlink"),
        }
    }
}
