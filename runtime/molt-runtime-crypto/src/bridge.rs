//! FFI bridge to molt-runtime internal functions.
//!
//! These `extern "C"` declarations are resolved at link time when
//! molt-runtime-crypto is linked into the same binary as molt-runtime.
//! Each function has a corresponding `#[no_mangle]` shim in
//! `molt-runtime/src/crypto_bridge.rs`.

use molt_runtime_core::prelude::*;
use std::sync::{Arc, Mutex};

unsafe extern "C" {
    #[link_name = molt_runtime_core::attached_symbol!("__molt_crypto_hash_owner_new")]
    fn __molt_crypto_hash_owner_new(__molt_context: u64, pointer: *const std::ffi::c_void) -> u64;
    #[link_name = molt_runtime_core::attached_symbol!("__molt_crypto_hash_owner_clone")]
    fn __molt_crypto_hash_owner_clone(__molt_context: u64, bits: u64) -> *const std::ffi::c_void;
    #[link_name = molt_runtime_core::attached_symbol!("__molt_crypto_hmac_owner_new")]
    fn __molt_crypto_hmac_owner_new(__molt_context: u64, pointer: *const std::ffi::c_void) -> u64;
    #[link_name = molt_runtime_core::attached_symbol!("__molt_crypto_hmac_owner_clone")]
    fn __molt_crypto_hmac_owner_clone(__molt_context: u64, bits: u64) -> *const std::ffi::c_void;
}

pub(crate) fn new_hash_owner(_py: &PyToken, value: crate::hashlib::HashHandle) -> u64 {
    let owner = Arc::new(Mutex::new(value));
    unsafe { molt_runtime_core::transfer_native_arc(_py, owner, __molt_crypto_hash_owner_new) }
}

pub(crate) fn hash_owner(
    _py: &PyToken,
    bits: u64,
) -> Option<Arc<Mutex<crate::hashlib::HashHandle>>> {
    unsafe { molt_runtime_core::clone_native_arc(_py, bits, __molt_crypto_hash_owner_clone) }
}

pub(crate) fn new_hmac_owner(_py: &PyToken, value: crate::hmac::HmacHandle) -> u64 {
    let owner = Arc::new(Mutex::new(value));
    unsafe { molt_runtime_core::transfer_native_arc(_py, owner, __molt_crypto_hmac_owner_new) }
}

pub(crate) fn hmac_owner(_py: &PyToken, bits: u64) -> Option<Arc<Mutex<crate::hmac::HmacHandle>>> {
    unsafe { molt_runtime_core::clone_native_arc(_py, bits, __molt_crypto_hmac_owner_clone) }
}

// ---------------------------------------------------------------------------
// Exception / error handling
// ---------------------------------------------------------------------------

unsafe extern "C" {
    #[link_name = molt_runtime_core::attached_symbol!("__molt_crypto_raise_exception")]
    fn __molt_crypto_raise_exception(
        __molt_context: u64,
        kind_code: u16,
        msg_ptr: *const u8,
        msg_len: usize,
    ) -> u64;

    #[link_name = molt_runtime_core::attached_symbol!("__molt_crypto_exception_pending")]
    fn __molt_crypto_exception_pending(__molt_context: u64) -> i32;
}

pub fn raise_exception<T: ExceptionSentinel>(
    _py: &PyToken,
    type_name: impl Into<ExcKind>,
    msg: &str,
) -> T {
    let bits = unsafe {
        __molt_crypto_raise_exception(
            _py.attached_context(),
            type_name.into().code(),
            msg.as_ptr(),
            msg.len(),
        )
    };
    T::from_bits(bits)
}

pub fn exception_pending(_py: &PyToken) -> bool {
    unsafe { __molt_crypto_exception_pending(_py.attached_context()) != 0 }
}

/// Trait for exception return sentinels.
pub trait ExceptionSentinel {
    fn from_bits(bits: u64) -> Self;
}

impl ExceptionSentinel for u64 {
    #[inline]
    fn from_bits(bits: u64) -> Self {
        bits
    }
}

// ---------------------------------------------------------------------------
// Object allocation
// ---------------------------------------------------------------------------

unsafe extern "C" {
    #[link_name = molt_runtime_core::attached_symbol!("__molt_crypto_alloc_bytes")]
    fn __molt_crypto_alloc_bytes(
        __molt_context: u64,
        data_ptr: *const u8,
        data_len: usize,
    ) -> *mut u8;
    #[link_name = molt_runtime_core::attached_symbol!("__molt_crypto_alloc_string")]
    fn __molt_crypto_alloc_string(
        __molt_context: u64,
        data_ptr: *const u8,
        data_len: usize,
    ) -> *mut u8;
}

pub fn alloc_bytes(_py: &PyToken, data: &[u8]) -> *mut u8 {
    unsafe { __molt_crypto_alloc_bytes(_py.attached_context(), data.as_ptr(), data.len()) }
}

pub fn alloc_string(_py: &PyToken, data: &[u8]) -> *mut u8 {
    unsafe { __molt_crypto_alloc_string(_py.attached_context(), data.as_ptr(), data.len()) }
}

// ---------------------------------------------------------------------------
// Object inspection
// ---------------------------------------------------------------------------

unsafe extern "C" {
    fn __molt_crypto_object_type_id(ptr: *mut u8) -> u32;
    fn __molt_crypto_string_obj_to_owned(
        bits: u64,
        out_ptr: *mut *const u8,
        out_len: *mut usize,
    ) -> i32;
    #[link_name = molt_runtime_core::attached_symbol!("__molt_crypto_type_name")]
    fn __molt_crypto_type_name(
        __molt_context: u64,
        form: u32,
        bits: u64,
        out_ptr: *mut *const u8,
        out_len: *mut usize,
    ) -> i32;
    #[link_name = molt_runtime_core::attached_symbol!("__molt_crypto_is_truthy")]
    fn __molt_crypto_is_truthy(__molt_context: u64, bits: u64) -> i32;
}

/// # Safety
///
/// `ptr` must be a valid Molt runtime object pointer for the lifetime of this
/// call.
pub unsafe fn object_type_id(ptr: *mut u8) -> u32 {
    unsafe { __molt_crypto_object_type_id(ptr) }
}

/// Returns an owned String from a string object, or None.
pub fn string_obj_to_owned(obj: MoltObject) -> Option<String> {
    let mut out_ptr: *const u8 = std::ptr::null();
    let mut out_len: usize = 0;
    let ok = unsafe { __molt_crypto_string_obj_to_owned(obj.bits(), &mut out_ptr, &mut out_len) };
    if ok != 0 {
        // The bridge allocates via Box, we must reconstruct and own it.
        let boxed = unsafe { bridge_owned_u8_buffer(out_ptr, out_len) };
        Some(String::from_utf8_lossy(&boxed).into_owned())
    } else {
        None
    }
}

/// Returns a type name string. The bridge allocates via Box<[u8]>.
pub fn type_name(_py: &PyToken, form: TypeNameForm, bits: u64) -> String {
    let mut out_ptr: *const u8 = std::ptr::null();
    let mut out_len: usize = 0;
    let ok = unsafe {
        __molt_crypto_type_name(
            _py.attached_context(),
            form.code(),
            bits,
            &mut out_ptr,
            &mut out_len,
        )
    };
    if ok != 0 && !out_ptr.is_null() {
        let boxed = unsafe { bridge_owned_u8_buffer(out_ptr, out_len) };
        String::from_utf8_lossy(&boxed).into_owned()
    } else {
        "<unknown>".to_owned()
    }
}

pub fn is_truthy(_py: &PyToken, obj: MoltObject) -> bool {
    unsafe { __molt_crypto_is_truthy(_py.attached_context(), obj.bits()) != 0 }
}

// ---------------------------------------------------------------------------
// Reference counting / pointer management
// ---------------------------------------------------------------------------

unsafe extern "C" {
    fn __molt_crypto_release_ptr(ptr: *mut u8);
    #[link_name = molt_runtime_core::attached_symbol!("__molt_crypto_dec_ref_bits")]
    fn __molt_crypto_dec_ref_bits(__molt_context: u64, bits: u64);
    #[link_name = molt_runtime_core::attached_symbol!("__molt_crypto_inc_ref_bits")]
    fn __molt_crypto_inc_ref_bits(__molt_context: u64, bits: u64);
}

/// # Safety
///
/// `ptr` must have been allocated by the paired runtime bridge and must not be
/// used again after release.
pub unsafe fn release_ptr(ptr: *mut u8) {
    unsafe { __molt_crypto_release_ptr(ptr) }
}

pub fn dec_ref_bits(_py: &PyToken, bits: u64) {
    unsafe { __molt_crypto_dec_ref_bits(_py.attached_context(), bits) }
}

pub fn inc_ref_bits(_py: &PyToken, bits: u64) {
    unsafe { __molt_crypto_inc_ref_bits(_py.attached_context(), bits) }
}

// ---------------------------------------------------------------------------
// Numeric helpers
// ---------------------------------------------------------------------------

unsafe extern "C" {
    fn __molt_crypto_to_i64(bits: u64, out: *mut i64) -> i32;
    #[link_name = molt_runtime_core::attached_symbol!("__molt_crypto_int_bits_from_i64")]
    fn __molt_crypto_int_bits_from_i64(__molt_context: u64, val: i64) -> u64;
    #[link_name = molt_runtime_core::attached_symbol!("__molt_crypto_int_bits_from_bigint")]
    fn __molt_crypto_int_bits_from_bigint(
        __molt_context: u64,
        sign: i32,
        data_ptr: *const u8,
        data_len: usize,
    ) -> u64;
}

pub fn to_i64(obj: MoltObject) -> Option<i64> {
    let mut out: i64 = 0;
    let ok = unsafe { __molt_crypto_to_i64(obj.bits(), &mut out) };
    if ok != 0 { Some(out) } else { None }
}

pub fn int_bits_from_i64(_py: &PyToken, val: i64) -> u64 {
    unsafe { __molt_crypto_int_bits_from_i64(_py.attached_context(), val) }
}

pub fn int_bits_from_bigint(_py: &PyToken, value: num_bigint::BigInt) -> u64 {
    use num_bigint::Sign;
    let (sign, bytes) = value.to_bytes_be();
    let sign_i32 = match sign {
        Sign::Minus => -1i32,
        Sign::NoSign => 0i32,
        Sign::Plus => 1i32,
    };
    unsafe {
        __molt_crypto_int_bits_from_bigint(
            _py.attached_context(),
            sign_i32,
            bytes.as_ptr(),
            bytes.len(),
        )
    }
}

// ---------------------------------------------------------------------------
// Container helpers
// ---------------------------------------------------------------------------

#[allow(improper_ctypes)]
unsafe extern "C" {
    #[link_name = molt_runtime_core::attached_symbol!("__molt_crypto_dict_get_in_place")]
    fn __molt_crypto_dict_get_in_place(
        __molt_context: u64,
        dict_ptr: *mut u8,
        key_bits: u64,
        out: *mut u64,
    ) -> i32;
    fn __molt_crypto_list_len(ptr: *mut u8) -> usize;
    #[link_name = molt_runtime_core::attached_symbol!("__molt_crypto_seq_snapshot")]
    fn __molt_crypto_seq_snapshot(
        __molt_context: u64,
        ptr: *mut u8,
        out_ptr: *mut *const u64,
        out_len: *mut usize,
    ) -> i32;
    #[link_name = molt_runtime_core::attached_symbol!("molt_seq_read_item_owned") ]
    fn molt_seq_read_item_owned(
        __molt_context: u64,
        ptr: *mut u8,
        index: usize,
        out: *mut u64,
    ) -> i32;
}

/// # Safety
///
/// `dict_ptr` must refer to a live Molt dictionary object for the duration of
/// this call.
pub unsafe fn dict_get_in_place(
    _py: &PyToken,
    dict_ptr: *mut u8,
    key_bits: u64,
) -> Result<Option<u64>, molt_runtime_core::ErrorIndicatorSet> {
    let mut out: u64 = 0;
    let ok = unsafe {
        __molt_crypto_dict_get_in_place(_py.attached_context(), dict_ptr, key_bits, &mut out)
    };
    match ok {
        1 => Ok(Some(out)),
        0 => Ok(None),
        -1 => Err(molt_runtime_core::ErrorIndicatorSet),
        _ => unreachable!("invalid dictionary lookup status"),
    }
}

/// # Safety
///
/// `ptr` must refer to a live Molt list object.
pub unsafe fn list_len(ptr: *mut u8) -> usize {
    unsafe { __molt_crypto_list_len(ptr) }
}

/// # Safety
///
/// `ptr` must refer to a live Molt list or tuple for the duration of this call.
pub unsafe fn seq_snapshot(_py: &PyToken, ptr: *mut u8) -> OwnedBridgeHandleSnapshot<'_> {
    let mut out_ptr: *const u64 = std::ptr::null();
    let mut out_len = 0usize;
    let ok = unsafe {
        __molt_crypto_seq_snapshot(_py.attached_context(), ptr, &mut out_ptr, &mut out_len)
    };
    if ok == 0 {
        out_ptr = std::ptr::null();
        out_len = 0;
    }
    unsafe { bridge_owned_handle_snapshot(_py, out_ptr, out_len) }
}

/// Return one owned sequence handle. The caller assumes the returned reference
/// and must either return it to Python or release it with [`dec_ref_bits`].
///
/// # Safety
///
/// `ptr` must refer to a live Molt mutable sequence and the caller must hold
/// the GIL. Every returned handle transfers one owned reference to the caller.
pub unsafe fn seq_read_item_owned(_py: &PyToken, ptr: *mut u8, index: usize) -> Option<u64> {
    let mut out = 0u64;
    if unsafe { molt_seq_read_item_owned(_py.attached_context(), ptr, index, &mut out) } != 0 {
        Some(out)
    } else {
        None
    }
}

// ---------------------------------------------------------------------------
// OS randomness
// ---------------------------------------------------------------------------

unsafe extern "C" {
    #[link_name = molt_runtime_core::attached_symbol!("__molt_crypto_require_random_entropy")]
    fn __molt_crypto_require_random_entropy(__molt_context: u64) -> i32;
    fn __molt_crypto_fill_os_random(buf_ptr: *mut u8, buf_len: usize) -> i32;
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct FillOsRandomError;

pub fn require_random_entropy(_py: &PyToken) -> bool {
    unsafe { __molt_crypto_require_random_entropy(_py.attached_context()) != 0 }
}

pub fn fill_os_random(buf: &mut [u8]) -> Result<(), FillOsRandomError> {
    let ok = unsafe { __molt_crypto_fill_os_random(buf.as_mut_ptr(), buf.len()) };
    if ok != 0 {
        Ok(())
    } else {
        Err(FillOsRandomError)
    }
}
