//! FFI bridge shims for `molt-runtime-regex`.
//!
//! Each function here is a thin `#[no_mangle] extern "C"` wrapper around an
//! internal `pub(crate)` function.  The regex crate declares matching
//! `extern "C"` imports and they are resolved at link time.

use crate::BuiltinExc;
use crate::TypeNameForm;
use crate::builtins::type_names::object_type_name;
use crate::*;
use molt_runtime_capi::{BufferAcquireError, ByteInput};

#[cfg(feature = "stdlib_regex")]
crate::object::native_handle::native_handle_bridge!(
    __molt_regex_pattern_handle_new => "__molt_regex_pattern_handle_new",
    __molt_regex_pattern_handle_clone => "__molt_regex_pattern_handle_clone",
    molt_runtime_regex::PatternHandle
);
#[cfg(feature = "stdlib_regex")]
crate::object::native_handle::native_handle_bridge!(
    __molt_regex_scanner_handle_new => "__molt_regex_scanner_handle_new",
    __molt_regex_scanner_handle_clone => "__molt_regex_scanner_handle_clone",
    std::sync::Mutex<molt_runtime_regex::ScannerHandle>
);
#[cfg(feature = "stdlib_regex")]
crate::object::native_handle::native_handle_bridge!(
    __molt_regex_match_result_new => "__molt_regex_match_result_new",
    __molt_regex_match_result_clone => "__molt_regex_match_result_clone",
    molt_runtime_regex::MatchResult
);

/// SRE's getstring role replaces every failed buffer export, including a
/// missing slot, with its own type diagnostic. Runtime projection/allocation
/// preparation happens before that protocol and retains its original error.
fn regex_subject_buffer<T>(
    py: &PyToken<'_>,
    subject_bits: u64,
    result: Result<T, BufferAcquireError>,
) -> Option<T> {
    match result {
        Ok(input) => Some(input),
        Err(BufferAcquireError::Preparation) => None,
        Err(BufferAcquireError::Exporter) => {
            crate::builtins::exceptions::with_saved_raised_exception(py, || {
                let name = object_type_name(py, TypeNameForm::TpName200, subject_bits);
                raise_exception::<()>(
                    py,
                    BuiltinExc::TypeError,
                    &format!("expected string or bytes-like object, got '{name}'"),
                );
                false
            });
            None
        }
    }
}

fn immutable_regex_subject(py: &PyToken<'_>, bits: u64) -> bool {
    let Some(ptr) = obj_from_bits(bits).as_ptr() else {
        return false;
    };
    let type_id = unsafe { object_type_id(ptr) };
    type_id == TYPE_ID_STRING
        || (type_id == TYPE_ID_BYTES
            && crate::object::buffer_exports::is_exact_builtin_storage(py, bits))
}

/// Admit a regex subject once at the Python buffer boundary. Text and exact
/// immutable bytes retain their existing object; mutable and arbitrary
/// exporters become an immutable byte snapshot for the matching operation.
pub(crate) fn molt_re_subject_snapshot_attached_body(_py: &PyToken<'_>, subject_bits: u64) -> u64 {
    {
        let _py = unsafe { crate::PyToken::from_attached_context(_py.attached_context()) };
        if immutable_regex_subject(_py, subject_bits) {
            inc_ref_bits(_py, subject_bits);
            return subject_bits;
        }
        // ByteInput uses the canonical PyBUF_SIMPLE custody and keeps the
        // exporter alive until the snapshot has been allocated.
        let Some(input) = regex_subject_buffer(_py, subject_bits, unsafe {
            ByteInput::acquire(_py.core_token(), subject_bits)
        }) else {
            return MoltObject::none().bits();
        };
        // Read the leased length, then allocate before borrowing the mutable
        // exporter again: allocation may run finalizers, so no buffer slice
        // may remain live across it.
        let len = unsafe { input.bytes(_py.core_token()).len() };
        let snapshot = if len == 0 {
            // Keep the runtime's canonical empty-bytes singleton.
            alloc_bytes(_py, &[])
        } else {
            crate::object::builders::alloc_inline_bytes_with_len(
                _py,
                len,
                crate::object::builders::InlineBytesKind::Bytes,
            )
        };
        if snapshot.is_null() {
            return MoltObject::none().bits();
        }
        if len != 0 {
            let bytes = unsafe { input.bytes(_py.core_token()) };
            unsafe {
                std::ptr::copy_nonoverlapping(
                    bytes.as_ptr(),
                    crate::object::layout::InlineBytesStorage::data(snapshot),
                    len,
                );
            }
        }
        MoltObject::from_ptr(snapshot).bits()
    }
}

/// Retain immutable subjects directly; otherwise acquire exactly one SIMPLE
/// export and transfer it to the ordinary traced memoryview storage owner.
/// The Python scanner owns this view until exhaustion, never a GREEN handle.
pub(crate) fn molt_re_subject_view_attached_body(_py: &PyToken<'_>, subject_bits: u64) -> u64 {
    {
        let _py = unsafe { crate::PyToken::from_attached_context(_py.attached_context()) };
        if immutable_regex_subject(_py, subject_bits) {
            inc_ref_bits(_py, subject_bits);
            return subject_bits;
        }
        let Some(lease) = regex_subject_buffer(_py, subject_bits, unsafe {
            molt_runtime_capi::acquire_buffer(subject_bits, molt_runtime_capi::PyBUF_SIMPLE)
        }) else {
            return MoltObject::none().bits();
        };
        let descriptor = match unsafe {
            molt_cpython_abi::api::buffer::descriptor_from_pybuffer(lease.descriptor())
        } {
            Ok(descriptor) => descriptor,
            Err(molt_cpython_abi::api::buffer::InvalidBufferDescriptor) => {
                return raise_exception(
                    _py,
                    BuiltinExc::BufferError,
                    "invalid or indirect memoryview buffer descriptor",
                );
            }
        };
        let format = unsafe { (*lease.descriptor()).format };
        unsafe {
            crate::object::memoryview::from_native_descriptor(_py, &descriptor, format, Some(lease))
        }
    }
}

/// Copy one requested byte capture from the original subject. Allocate the
/// destination before borrowing exporter memory so no live slice crosses a
/// possible GC/finalizer boundary; only the capture bytes are copied.
#[unsafe(export_name = molt_codegen_abi::attached_symbol!("__molt_regex_subject_slice"))]
pub extern "C" fn __molt_regex_subject_slice(
    __molt_context: u64,
    subject_bits: u64,
    start: usize,
    end: usize,
) -> u64 {
    {
        let _py = unsafe { crate::PyToken::from_attached_context(__molt_context) };
        if start > end {
            return raise_exception::<u64>(_py, BuiltinExc::IndexError, "invalid group span");
        }
        if let Some(subject_ptr) = obj_from_bits(subject_bits).as_ptr()
            && unsafe { object_type_id(subject_ptr) } == TYPE_ID_STRING
        {
            let subject = obj_from_bits(subject_bits);
            let (byte_start, byte_end) = (unsafe {
                crate::object::ops_format::with_string_bytes(subject, |bytes| {
                    let key = Some(subject_ptr as usize);
                    let start = crate::object::ops_string::utf8_char_to_byte_index_cached(
                        _py,
                        bytes,
                        i64::try_from(start).unwrap_or(i64::MAX),
                        key,
                    );
                    let end = crate::object::ops_string::utf8_char_to_byte_index_cached(
                        _py,
                        bytes,
                        i64::try_from(end).unwrap_or(i64::MAX),
                        key,
                    );
                    (start, end)
                })
            })
            .expect(
                "TYPE_ID_STRING must expose its physical UTF-8 surrogatepass storage under the GIL",
            );
            let size = byte_end.saturating_sub(byte_start);
            let ptr = if size == 0 {
                alloc_string(_py, &[])
            } else {
                crate::object::builders::alloc_inline_bytes_with_len(
                    _py,
                    size,
                    crate::object::builders::InlineBytesKind::String,
                )
            };
            if ptr.is_null() {
                return MoltObject::none().bits();
            }
            if size != 0 {
                // Allocation may run finalizers. Reacquire the immutable string
                // storage only after it has completed, and never retain this
                // borrow across another runtime call.
                (unsafe {
                    crate::object::ops_format::with_string_bytes(
                        obj_from_bits(subject_bits),
                        |bytes| {
                            std::ptr::copy_nonoverlapping(
                                bytes.as_ptr().add(byte_start),
                                crate::object::layout::InlineBytesStorage::data(ptr),
                                size,
                            );
                        },
                    )
                })
                .expect("retained TYPE_ID_STRING must keep its physical storage");
            }
            return MoltObject::from_ptr(ptr).bits();
        }
        let Some(input) = regex_subject_buffer(_py, subject_bits, unsafe {
            ByteInput::acquire(_py.core_token(), subject_bits)
        }) else {
            return MoltObject::none().bits();
        };
        let len = unsafe { input.bytes(_py.core_token()).len() };
        // Match marks belong to the earlier search operation. The source may
        // have shrunk since then; CPython clamps both marks to its current
        // buffer length when each capture is read.
        let start = start.min(len);
        let end = end.min(len);
        let size = end.saturating_sub(start);
        let ptr = if size == 0 {
            alloc_bytes(_py, &[])
        } else {
            crate::object::builders::alloc_inline_bytes_with_len(
                _py,
                size,
                crate::object::builders::InlineBytesKind::Bytes,
            )
        };
        if ptr.is_null() {
            return MoltObject::none().bits();
        }
        if size != 0 {
            let bytes = unsafe { input.bytes(_py.core_token()) };
            unsafe {
                std::ptr::copy_nonoverlapping(
                    bytes.as_ptr().add(start),
                    crate::object::layout::InlineBytesStorage::data(ptr),
                    size,
                );
            }
        }
        MoltObject::from_ptr(ptr).bits()
    }
}

// ---------------------------------------------------------------------------
// Exception / error handling
// ---------------------------------------------------------------------------

#[unsafe(export_name = molt_codegen_abi::attached_symbol!("__molt_regex_raise_exception"))]
pub extern "C" fn __molt_regex_raise_exception(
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

// ---------------------------------------------------------------------------
// Object allocation
// ---------------------------------------------------------------------------

#[unsafe(export_name = molt_codegen_abi::attached_symbol!("__molt_regex_alloc_tuple"))]
pub extern "C" fn __molt_regex_alloc_tuple(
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

#[unsafe(export_name = molt_codegen_abi::attached_symbol!("__molt_regex_alloc_list"))]
pub extern "C" fn __molt_regex_alloc_list(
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

#[unsafe(export_name = molt_codegen_abi::attached_symbol!("__molt_regex_alloc_string"))]
pub extern "C" fn __molt_regex_alloc_string(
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

#[unsafe(export_name = molt_codegen_abi::attached_symbol!("__molt_regex_alloc_bytes"))]
pub extern "C" fn __molt_regex_alloc_bytes(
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

#[unsafe(export_name = molt_codegen_abi::attached_symbol!("__molt_regex_alloc_dict_with_pairs"))]
pub extern "C" fn __molt_regex_alloc_dict_with_pairs(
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
pub extern "C" fn __molt_regex_object_type_id(ptr: *mut u8) -> u32 {
    unsafe { object_type_id(ptr) }
}

/// Borrow bytes storage for one regex transition. For mutable exporters the
/// argument is the iterator-owned memoryview, which pins the PyBUF_SIMPLE
/// lease; the slice never outlives this call.
#[unsafe(no_mangle)]
pub extern "C" fn __molt_regex_bytes_view(
    bits: u64,
    out_ptr: *mut *const u8,
    out_len: *mut usize,
) -> i32 {
    let obj = obj_from_bits(bits);
    let Some(ptr) = obj.as_ptr() else {
        return 0;
    };
    match unsafe { object_type_id(ptr) } {
        TYPE_ID_BYTES => unsafe {
            *out_ptr = bytes_data(ptr);
            *out_len = bytes_len(ptr);
        },
        TYPE_ID_MEMORYVIEW => {
            let Some(bytes) =
                (unsafe { crate::object::memoryview::bytes_like_slice_checked(ptr).ok() })
            else {
                return 0;
            };
            unsafe {
                *out_ptr = bytes.as_ptr();
                *out_len = bytes.len();
            }
        }
        _ => return 0,
    }
    1
}

// ---------------------------------------------------------------------------
// Reference counting
// ---------------------------------------------------------------------------

#[unsafe(export_name = molt_codegen_abi::attached_symbol!("__molt_regex_dec_ref_bits"))]
pub extern "C" fn __molt_regex_dec_ref_bits(__molt_context: u64, bits: u64) {
    {
        let _py = unsafe { crate::PyToken::from_attached_context(__molt_context) };
        dec_ref_bits(_py, bits);
    }
}

// ---------------------------------------------------------------------------
// Numeric helpers
// ---------------------------------------------------------------------------

#[unsafe(export_name = molt_codegen_abi::attached_symbol!("__molt_regex_group_index"))]
pub unsafe extern "C" fn __molt_regex_group_index(
    __molt_context: u64,
    bits: u64,
    names: u64,
    out: *mut i64,
) -> i32 {
    let py = unsafe { crate::PyToken::from_attached_context(__molt_context) };
    let index = if let Some(index) = crate::builtins::numbers::index_from_number_protocol(py, bits)
    {
        index
    } else if exception_pending(py) {
        return 0;
    } else if obj_from_bits(names)
        .as_ptr()
        .is_some_and(|ptr| unsafe { object_type_id(ptr) == TYPE_ID_DICT && dict_len(ptr) != 0 })
    {
        crate::object::ops_dict::molt_dict_get_attached_body(
            py,
            names,
            bits,
            MoltObject::none().bits(),
        )
    } else {
        MoltObject::none().bits()
    };
    let value = to_i64(obj_from_bits(index));
    dec_ref_bits(py, index);
    if let Some(value) = value {
        unsafe { out.write(value) };
        return 1;
    }
    if !exception_pending(py) {
        raise_exception::<()>(py, BuiltinExc::IndexError, "no such group");
    }
    0
}

#[unsafe(no_mangle)]
pub extern "C" fn __molt_regex_to_i64(bits: u64, out: *mut i64) -> i32 {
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

#[cfg(test)]
#[path = "regex_bridge_tests.rs"]
mod tests;

// ---------------------------------------------------------------------------
// Container helpers
// ---------------------------------------------------------------------------

#[unsafe(export_name = molt_codegen_abi::attached_symbol!("__molt_regex_seq_snapshot"))]
pub extern "C" fn __molt_regex_seq_snapshot(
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

#[unsafe(export_name = molt_codegen_abi::attached_symbol!("__molt_regex_dict_snapshot"))]
pub extern "C" fn __molt_regex_dict_snapshot(
    __molt_context: u64,
    ptr: *mut u8,
    out_ptr: *mut *const u64,
    out_len: *mut usize,
) -> i32 {
    {
        let _py = unsafe { crate::PyToken::from_attached_context(__molt_context) };
        unsafe { crate::seq_snapshot_bridge::export_dict(_py, ptr, out_ptr, out_len) }
    }
}

include!(concat!(
    env!("CARGO_MANIFEST_DIR"),
    "/src/attached_exports_generated/regex_bridge.rs"
));
