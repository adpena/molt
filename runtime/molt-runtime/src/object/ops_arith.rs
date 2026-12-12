// Arithmetic, bitwise, and percent-format operations.
// Split from ops.rs for compilation-unit size reduction.
#![allow(clippy::items_after_test_module)]

use crate::BuiltinExc;
use crate::runtime_flags::{self, RuntimeFlag};
use crate::*;
use molt_obj_model::MoltObject;
use molt_runtime_core::numeric_error_policy_generated::{
    NumericErrorContext, python_float_divmod, python_integer_divmod,
};
use molt_runtime_core::numeric_ratio::{RatioFloatError, ratio_to_f64, u64_is_exact_binary64};
use molt_scalar::Arithmetic;
use num_bigint::{BigInt, BigUint};
use num_integer::Integer;
use num_traits::{Signed, ToPrimitive, Zero};

use super::ops::{
    as_float_extended, call_binary_dunder, call_inplace_dunder, call_numeric_dunder,
    call_sequence_dunder, concat_bytes_like, fill_repeated_bytes, float_result_bits,
    is_float_extended,
};
use super::ops_sys::runtime_target_at_least;
use crate::builtins::numbers::{ComplexArith, complex_arith, complex_operand};

pub(crate) mod native_slots;
mod percent_format;
pub(crate) mod rounding;

use percent_format::string_percent_format_impl;

pub(crate) fn raise_numeric_error(py: &PyToken<'_>, context: NumericErrorContext) -> u64 {
    let target = super::ops_sys::runtime_target_python_info(runtime_state(py));
    match context.message(target.major, target.minor) {
        Some(message) => raise_exception::<_>(py, context.error_kind(), message),
        None => raise_exception::<_>(
            py,
            BuiltinExc::RuntimeError,
            "unsupported numeric exception target version",
        ),
    }
}

/// `lhs <op> rhs` for a complex and a complex, float or int operand, computed
/// as complex arithmetic computes it for the target Python; `None` for any
/// other operand, which the binary-operator protocol dispatches.
fn complex_binary_payload(
    _py: &PyToken<'_>,
    op: ComplexArith,
    lhs: MoltObject,
    rhs: MoltObject,
) -> Option<u64> {
    let (lhs, rhs) = match (complex_operand(_py, lhs), complex_operand(_py, rhs)) {
        (Ok(Some(lhs)), Ok(Some(rhs))) => (lhs, rhs),
        (Err(()), _) | (_, Err(())) => {
            return Some(raise_exception::<u64>(
                _py,
                BuiltinExc::OverflowError,
                "int too large to convert to float",
            ));
        }
        _ => return None,
    };
    Some(
        match complex_arith(op, lhs, rhs, runtime_target_at_least(_py, 3, 14)) {
            Some(value) => complex_bits(_py, value.re, value.im),
            None => raise_numeric_error(_py, NumericErrorContext::ComplexTrueDivision),
        },
    )
}

/// Physical numeric fast paths are valid only before subtype slot dispatch.
fn builtin_operand(py: &PyToken<'_>, obj: MoltObject) -> bool {
    obj.as_ptr()
        .is_none_or(|ptr| unsafe { crate::object::iterable::builtin_receiver(py, ptr) })
}

/// Sealed numeric storage does not authorize bypassing subtype methods.
/// Inherited physical descriptors unwrap carriers and re-enter exact-builtin
/// kernels; a declined override never silently becomes a payload operation.
pub(super) fn numeric_subtype_binary_result(
    py: &PyToken<'_>,
    lhs: MoltObject,
    rhs: MoltObject,
    method: crate::NameId,
    reflected: crate::NameId,
    symbol: &str,
) -> Option<u64> {
    let needs_dispatch = |value: MoltObject| {
        !builtin_operand(py, value)
            && (crate::builtins::numbers::index_integral_payload_bits(value.bits()).is_some()
                || is_float_extended(value)
                || complex_ptr_from_bits(value.bits()).is_some())
    };
    if !needs_dispatch(lhs) && !needs_dispatch(rhs) {
        return None;
    }
    let Some(method) = method.owned_bits(py) else {
        return Some(MoltObject::none().bits());
    };
    let Some(reflected) = reflected.owned_bits(py) else {
        dec_ref_bits(py, method);
        return Some(MoltObject::none().bits());
    };
    let result = unsafe { call_binary_dunder(py, lhs.bits(), rhs.bits(), method, reflected) };
    dec_ref_bits(py, reflected);
    dec_ref_bits(py, method);
    Some(result.unwrap_or_else(|| binary_type_error(py, lhs, rhs, symbol)))
}

fn complex_binary(
    py: &PyToken<'_>,
    op: ComplexArith,
    lhs: MoltObject,
    rhs: MoltObject,
) -> Option<u64> {
    if !builtin_operand(py, lhs) || !builtin_operand(py, rhs) {
        return None;
    }
    complex_binary_payload(py, op, lhs, rhs)
}

/// Fast string concatenation for known-str operands.
/// Skips the 8-branch type dispatch in `molt_add`.
/// Falls back to `molt_add` if either operand is not actually a string
/// (defensive: the frontend may have mis-inferred the type hint).
pub(crate) fn molt_str_concat_attached_body(
    _py: &crate::PyToken<'_>,
    lhs_bits: u64,
    rhs_bits: u64,
) -> u64 {
    crate::with_attached_entry_nopanic!(_py, _py, {
        let lhs = obj_from_bits(lhs_bits);
        let rhs = obj_from_bits(rhs_bits);
        if let (Some(lp), Some(rp)) = (lhs.as_ptr(), rhs.as_ptr()) {
            unsafe {
                if object_type_id(lp) == TYPE_ID_STRING
                    && object_type_id(rp) == TYPE_ID_STRING
                    && crate::object::iterable::builtin_receiver(_py, lp)
                    && crate::object::iterable::builtin_receiver(_py, rp)
                {
                    let l_len = string_len(lp);
                    let r_len = string_len(rp);
                    let l_bytes = std::slice::from_raw_parts(string_bytes(lp), l_len);
                    let r_bytes = std::slice::from_raw_parts(string_bytes(rp), r_len);
                    if let Some(bits) = concat_bytes_like(_py, l_bytes, r_bytes, TYPE_ID_STRING) {
                        return bits;
                    }
                    return MoltObject::none().bits();
                }
            }
        }
        // Fallback: type hint was wrong, delegate to full dispatch.
        molt_add_attached_body(_py, lhs_bits, rhs_bits)
    })
}

pub(crate) fn molt_add_attached_body(_py: &crate::PyToken<'_>, a: u64, b: u64) -> u64 {
    crate::with_attached_entry_nopanic!(_py, _py, { add_impl(_py, a, b, "+") })
}

/// `err_op` selects the terminal TypeError symbol (`+` or `+=`).
fn add_impl(_py: &PyToken<'_>, a: u64, b: u64, err_op: &str) -> u64 {
    // Note: exception_pending check removed — backends guarantee molt_add
    // is only called on non-exception paths, so the TLS + atomic overhead
    // of checking every arithmetic op is unnecessary.
    let lhs = obj_from_bits(a);
    let rhs = obj_from_bits(b);
    if let Some(result) = numeric_subtype_binary_result(
        _py,
        lhs,
        rhs,
        crate::NameId::DunderAdd,
        crate::NameId::DunderRadd,
        err_op,
    ) {
        return result;
    }
    // A complex operand decides the operation: no int, float, sequence or
    // big-int case below can apply to it, so answer before those probes.
    if (complex_ptr_from_bits(a).is_some() || complex_ptr_from_bits(b).is_some())
        && let Some(bits) = complex_binary(_py, ComplexArith::Add, lhs, rhs)
    {
        return bits;
    }
    // BigInt fast path — hoisted above inline int/float checks because
    // BigInt operands fail every is_int/is_float/to_i64 check before
    // reaching the pointer dispatch, wasting ~8 branch mispredictions
    // per call.  In tight BigInt loops (e.g. fib(1_000_000)) this path
    // dominates, so checking it first avoids all that overhead.
    if let (Some(lp), Some(rp)) = (lhs.as_ptr(), rhs.as_ptr()) {
        let ltype = unsafe { object_type_id(lp) };
        let rtype = unsafe { object_type_id(rp) };
        if ltype == TYPE_ID_BIGINT && rtype == TYPE_ID_BIGINT {
            let l_ref = unsafe { bigint_ref(lp) };
            let r_ref = unsafe { bigint_ref(rp) };
            let res: BigInt = l_ref + r_ref;
            if let Some(i) = bigint_to_inline(&res) {
                return MoltObject::from_int(i).bits();
            }
            return bigint_bits(_py, res);
        }
    }
    // Integer-only projections exclude every float storage representation.
    if let (Some(li), Some(ri)) = (
        index_i64_integral_bits(lhs.bits()),
        index_i64_integral_bits(rhs.bits()),
    ) {
        let res = Arithmetic::Add.integer(li, ri);
        return int_bits_from_i128(_py, res);
    }
    // Float fast path — second most common after int, moved before
    // as_ptr / bigint checks to avoid unnecessary pointer dereferences.
    match float_pair_from_obj(_py, lhs, rhs) {
        Ok(Some((lf, rf))) => {
            return float_result_bits(_py, Arithmetic::Add.apply(lf, rf));
        }
        Err(()) => return MoltObject::none().bits(),
        Ok(None) => {}
    }
    if let (Some(lp), Some(rp)) = (lhs.as_ptr(), rhs.as_ptr()) {
        unsafe {
            let ltype = object_type_id(lp);
            let rtype = object_type_id(rp);
            // BigInt+BigInt already handled above (hoisted fast path).
            if ltype == rtype
                && matches!(ltype, TYPE_ID_STRING | TYPE_ID_BYTES | TYPE_ID_BYTEARRAY)
                && builtin_operand(_py, lhs)
                && builtin_operand(_py, rhs)
            {
                return native_slots::sequence_add(_py, a, b);
            }
            if ltype == TYPE_ID_LIST
                && rtype == TYPE_ID_LIST
                && crate::object::iterable::builtin_receiver(_py, lp)
                && crate::object::iterable::builtin_receiver(_py, rp)
            {
                let Some(combined) = crate::object::seq_access::snapshot_concat(
                    _py,
                    lp,
                    rp,
                    "list concatenation allocation failed",
                ) else {
                    return MoltObject::none().bits();
                };
                let ptr = alloc_list(_py, &combined);
                if ptr.is_null() {
                    return MoltObject::none().bits();
                }
                return MoltObject::from_ptr(ptr).bits();
            }
            if ltype == TYPE_ID_TUPLE
                && rtype == TYPE_ID_TUPLE
                && builtin_operand(_py, lhs)
                && builtin_operand(_py, rhs)
            {
                return native_slots::sequence_add(_py, a, b);
            }
            // Mixed BigInt + inline int: promote inline to BigInt ref-add
            if ltype == TYPE_ID_BIGINT
                && let Some(ri) = index_i64_integral_bits(rhs.bits())
            {
                let l_ref = bigint_ref(lp);
                let res: BigInt = l_ref + BigInt::from(ri);
                if let Some(i) = bigint_to_inline(&res) {
                    return MoltObject::from_int(i).bits();
                }
                return bigint_bits(_py, res);
            }
            if rtype == TYPE_ID_BIGINT
                && let Some(li) = index_i64_integral_bits(lhs.bits())
            {
                let r_ref = bigint_ref(rp);
                let res: BigInt = BigInt::from(li) + r_ref;
                if let Some(i) = bigint_to_inline(&res) {
                    return MoltObject::from_int(i).bits();
                }
                return bigint_bits(_py, res);
            }
        }
    }
    if let (Some(l_big), Some(r_big)) = (
        crate::builtins::numbers::index_bigint_integral_bits(lhs.bits()),
        crate::builtins::numbers::index_bigint_integral_bits(rhs.bits()),
    ) {
        let res = l_big + r_big;
        if let Some(i) = bigint_to_inline(&res) {
            return MoltObject::from_int(i).bits();
        }
        return bigint_bits(_py, res);
    }
    unsafe {
        let add_name_bits = crate::NameId::DunderAdd.bits(_py);
        let radd_name_bits = crate::NameId::DunderRadd.bits(_py);
        if let Some(res_bits) = call_binary_dunder(_py, a, b, add_name_bits, radd_name_bits) {
            return res_bits;
        }
    }
    binary_type_error(_py, lhs, rhs, err_op)
}

/// operator.concat/iconcat deliberately prefer sequence slots, unlike +/+=.
fn sequence_concat(py: &PyToken<'_>, left: u64, right: u64, inplace: bool) -> u64 {
    unsafe {
        let add = crate::NameId::DunderAdd.bits(py);
        let iadd = if inplace {
            Some(crate::NameId::DunderIadd.bits(py))
        } else {
            None
        };
        if exception_pending(py) {
            return MoltObject::none().bits();
        }
        if let Some(result) = iadd
            .and_then(|name| call_sequence_dunder(py, left, right, name))
            .or_else(|| call_sequence_dunder(py, left, right, add))
        {
            return result;
        }
        let left_sequence = super::ops::sequence_check_bits(py, left);
        if left_sequence < 0 {
            return MoltObject::none().bits();
        }
        let right_sequence = if left_sequence != 0 {
            super::ops::sequence_check_bits(py, right)
        } else {
            0
        };
        if right_sequence < 0 {
            return MoltObject::none().bits();
        }
        if left_sequence != 0 && right_sequence != 0 {
            if let Some(result) = iadd.and_then(|name| call_inplace_dunder(py, left, right, name)) {
                return result;
            }
            let reflected = crate::NameId::DunderRadd.bits(py);
            if exception_pending(py) {
                return MoltObject::none().bits();
            }
            if let Some(result) = call_numeric_dunder(py, left, right, add, reflected, None) {
                return result;
            }
        }
        let name = type_name(py, obj_from_bits(left));
        raise_exception(
            py,
            BuiltinExc::TypeError,
            &format!("'{name}' object can't be concatenated"),
        )
    }
}

pub(crate) fn molt_concat_attached_body(_py: &crate::PyToken<'_>, a: u64, b: u64) -> u64 {
    crate::with_attached_entry_nopanic!(_py, py, { sequence_concat(py, a, b, false) })
}

/// Heap/custom operands take one numeric phase, then the physical sequence
/// phase. Exact builtin pairs retain their allocation-free scalar fast paths.
fn dynamic_inplace_sequence(py: &PyToken<'_>, left: u64, right: u64, repeat: bool) -> Option<u64> {
    if builtin_operand(py, obj_from_bits(left)) && builtin_operand(py, obj_from_bits(right)) {
        return None;
    }
    unsafe {
        let (inplace, normal, reflected, symbol) = if repeat {
            (
                crate::NameId::DunderImul.bits(py),
                crate::NameId::DunderMul.bits(py),
                crate::NameId::DunderRmul.bits(py),
                "*=",
            )
        } else {
            (
                crate::NameId::DunderIadd.bits(py),
                crate::NameId::DunderAdd.bits(py),
                crate::NameId::DunderRadd.bits(py),
                "+=",
            )
        };
        if exception_pending(py) {
            return Some(MoltObject::none().bits());
        }
        if let Some(result) = call_inplace_dunder(py, left, right, inplace)
            .or_else(|| call_numeric_dunder(py, left, right, normal, reflected, None))
            .or_else(|| call_sequence_dunder(py, left, right, inplace))
            .or_else(|| call_sequence_dunder(py, left, right, normal))
        {
            return Some(result);
        }
        if repeat
            && !native_slots::has_sequence_table(py, left)
            && let Some(result) = call_sequence_dunder(py, right, left, reflected)
        {
            return Some(result);
        }
        Some(binary_type_error(
            py,
            obj_from_bits(left),
            obj_from_bits(right),
            symbol,
        ))
    }
}

pub(crate) fn molt_inplace_add_attached_body(_py: &crate::PyToken<'_>, a: u64, b: u64) -> u64 {
    crate::with_attached_entry_nopanic!(_py, _py, {
        if let Some(result) = dynamic_inplace_sequence(_py, a, b, false) {
            return result;
        }
        let lhs = obj_from_bits(a);
        if let Some(ptr) = lhs.as_ptr() {
            unsafe {
                let ltype = object_type_id(ptr);
                if matches!(ltype, TYPE_ID_LIST | TYPE_ID_LIST_BOOL | TYPE_ID_LIST_INT)
                    && crate::object::iterable::builtin_receiver(_py, ptr)
                {
                    let _ = molt_list_extend_attached_body(_py, a, b);
                    if exception_pending(_py) {
                        return MoltObject::none().bits();
                    }
                    inc_ref_bits(_py, a);
                    return a;
                }
                if ltype == TYPE_ID_STRING && crate::object::iterable::builtin_receiver(_py, ptr) {
                    // In-place string concat: O(n) amortised when refcount == 1.
                    let header = &mut *header_from_obj_ptr(ptr);
                    if header.is_uniquely_owned()
                        && (header.load_metadata_flags() & crate::object::HEADER_FLAG_IMMORTAL) == 0
                    {
                        let rhs_obj = obj_from_bits(b);
                        if let Some(r_ptr) = rhs_obj.as_ptr()
                            && object_type_id(r_ptr) == TYPE_ID_STRING
                            && crate::object::iterable::builtin_receiver(_py, r_ptr)
                        {
                            let l_len = string_len(ptr);
                            let r_len = string_len(r_ptr);
                            if let Some(content_len) = l_len.checked_add(r_len) {
                                let Some(needed) =
                                    super::layout::StringStorage::object_size(content_len)
                                else {
                                    record_memory_error_without_allocation(_py);
                                    return MoltObject::none().bits();
                                };
                                let total_sz = super::total_size_from_header(header, ptr);
                                if total_sz >= needed {
                                    // Fast: spare capacity — append in place, zero alloc
                                    let l_data = string_bytes(ptr) as *mut u8;
                                    let r_data = string_bytes(r_ptr);
                                    // Forget the side caches while the trailer still
                                    // records them; `set_len` resets it.
                                    super::ops_string::utf8_cache_forget(_py, ptr);
                                    std::ptr::copy_nonoverlapping(r_data, l_data.add(l_len), r_len);
                                    super::layout::InlineBytesStorage::set_len(ptr, content_len);
                                    super::object_set_state(ptr, 0); // invalidate hash
                                    inc_ref_bits(_py, a);
                                    return a;
                                }
                                // Slow: allocate 2x, amortised growth
                                let new_cap = total_sz
                                    .checked_mul(2)
                                    .and_then(|doubled| {
                                        needed.checked_add(64).map(|padded| doubled.max(padded))
                                    })
                                    .unwrap_or(needed);
                                let new_ptr = alloc_object(_py, new_cap, TYPE_ID_STRING);
                                if !new_ptr.is_null() {
                                    let l_data = string_bytes(ptr);
                                    let r_data = string_bytes(r_ptr);
                                    let n_data = string_bytes(new_ptr) as *mut u8;
                                    std::ptr::copy_nonoverlapping(l_data, n_data, l_len);
                                    std::ptr::copy_nonoverlapping(r_data, n_data.add(l_len), r_len);
                                    super::layout::InlineBytesStorage::set_len(
                                        new_ptr,
                                        content_len,
                                    );
                                    // Caller dec-refs old LHS after storing result.
                                    return MoltObject::from_ptr(new_ptr).bits();
                                }
                            } // if let Some(content_len) — overflow falls through
                        }
                    }
                    // Fall through to regular add (concat)
                }
                if ltype == TYPE_ID_BYTEARRAY && crate::object::iterable::builtin_receiver(_py, ptr)
                {
                    if bytearray_concat_in_place(_py, ptr, b) {
                        inc_ref_bits(_py, a);
                        return a;
                    }
                    return MoltObject::none().bits();
                }
            }
        }
        add_impl(_py, a, b, "+=")
    })
}

pub(crate) fn molt_inplace_concat_attached_body(_py: &crate::PyToken<'_>, a: u64, b: u64) -> u64 {
    crate::with_attached_entry_nopanic!(_py, py, { sequence_concat(py, a, b, true) })
}

pub(crate) fn molt_sub_attached_body(_py: &crate::PyToken<'_>, a: u64, b: u64) -> u64 {
    crate::with_attached_entry_nopanic!(_py, _py, { sub_impl(_py, a, b, "-") })
}

/// `err_op` selects the terminal TypeError symbol (`-` or `-=`).
fn sub_impl(_py: &PyToken<'_>, a: u64, b: u64, err_op: &str) -> u64 {
    let lhs = obj_from_bits(a);
    let rhs = obj_from_bits(b);
    if let Some(result) = numeric_subtype_binary_result(
        _py,
        lhs,
        rhs,
        crate::NameId::DunderSub,
        crate::NameId::DunderRsub,
        err_op,
    ) {
        return result;
    }
    // A complex operand decides the operation: no int, float, sequence or
    // big-int case below can apply to it, so answer before those probes.
    if (complex_ptr_from_bits(a).is_some() || complex_ptr_from_bits(b).is_some())
        && let Some(bits) = complex_binary(_py, ComplexArith::Sub, lhs, rhs)
    {
        return bits;
    }
    // BigInt fast path — hoisted above inline int/float checks to avoid
    // wasted branch mispredictions when both operands are heap BigInts.
    if let (Some(lp), Some(rp)) = (lhs.as_ptr(), rhs.as_ptr()) {
        let ltype = unsafe { object_type_id(lp) };
        let rtype = unsafe { object_type_id(rp) };
        if ltype == TYPE_ID_BIGINT && rtype == TYPE_ID_BIGINT {
            let l_ref = unsafe { bigint_ref(lp) };
            let r_ref = unsafe { bigint_ref(rp) };
            let res: BigInt = l_ref - r_ref;
            if let Some(i) = bigint_to_inline(&res) {
                return MoltObject::from_int(i).bits();
            }
            return bigint_bits(_py, res);
        }
    }
    if let (Some(li), Some(ri)) = (
        index_i64_integral_bits(lhs.bits()),
        index_i64_integral_bits(rhs.bits()),
    ) {
        let res = Arithmetic::Sub.integer(li, ri);
        return int_bits_from_i128(_py, res);
    }
    // Float fast path — moved before bigint/as_ptr checks.
    match float_pair_from_obj(_py, lhs, rhs) {
        Ok(Some((lf, rf))) => {
            return float_result_bits(_py, Arithmetic::Sub.apply(lf, rf));
        }
        Err(()) => return MoltObject::none().bits(),
        Ok(None) => {}
    }
    if let (Some(l_big), Some(r_big)) = (
        crate::builtins::numbers::index_bigint_integral_bits(lhs.bits()),
        crate::builtins::numbers::index_bigint_integral_bits(rhs.bits()),
    ) {
        let res = l_big - r_big;
        if let Some(i) = bigint_to_inline(&res) {
            return MoltObject::from_int(i).bits();
        }
        return bigint_bits(_py, res);
    }
    if let (Some(lp), Some(rp)) = (lhs.as_ptr(), rhs.as_ptr()) {
        unsafe {
            let ltype = object_type_id(lp);
            let rtype = object_type_id(rp);
            if is_set_like_type(ltype)
                && is_set_like_type(rtype)
                && builtin_operand(_py, lhs)
                && builtin_operand(_py, rhs)
            {
                return set_like_difference(_py, lp, rp, ltype);
            }
            if (is_set_view_type(ltype) || is_set_view_type(rtype))
                && builtin_operand(_py, lhs)
                && builtin_operand(_py, rhs)
            {
                return native_slots::view_sub_slot(_py.attached_context(), a, b);
            }
        }
    }
    unsafe {
        let sub_name_bits = crate::NameId::DunderSub.bits(_py);
        let rsub_name_bits = crate::NameId::DunderRsub.bits(_py);
        if let Some(res_bits) = call_binary_dunder(_py, a, b, sub_name_bits, rsub_name_bits) {
            return res_bits;
        }
    }
    binary_type_error(_py, lhs, rhs, err_op)
}

pub(crate) fn molt_inplace_sub_attached_body(_py: &crate::PyToken<'_>, a: u64, b: u64) -> u64 {
    crate::with_attached_entry_nopanic!(_py, _py, {
        let lhs = obj_from_bits(a);
        let rhs = obj_from_bits(b);
        // Int/float fast paths — avoid dunder dispatch overhead for numeric types.
        // Integer-only projections exclude every float storage representation.
        if builtin_operand(_py, lhs)
            && builtin_operand(_py, rhs)
            && let (Some(li), Some(ri)) = (
                index_i64_integral_bits(lhs.bits()),
                index_i64_integral_bits(rhs.bits()),
            )
        {
            return int_bits_from_i128(_py, Arithmetic::Sub.integer(li, ri));
        }
        if builtin_operand(_py, lhs) && builtin_operand(_py, rhs) {
            match float_pair_from_obj(_py, lhs, rhs) {
                Ok(Some((lf, rf))) => {
                    return float_result_bits(_py, Arithmetic::Sub.apply(lf, rf));
                }
                Err(()) => return MoltObject::none().bits(),
                Ok(None) => {}
            }
        }
        if let Some(ptr) = lhs.as_ptr() {
            unsafe {
                if object_type_id(ptr) == TYPE_ID_SET
                    && crate::object::iterable::builtin_receiver(_py, ptr)
                {
                    let result = native_slots::set_isub_slot(_py.attached_context(), a, b);
                    if exception_pending(_py) || !is_not_implemented_bits(_py, result) {
                        return result;
                    }
                    dec_ref_bits(_py, result);
                    return sub_impl(_py, a, b, "-=");
                }
            }
        }
        unsafe {
            let isub_name_bits = crate::NameId::DunderIsub.bits(_py);
            if let Some(res_bits) = call_inplace_dunder(_py, a, b, isub_name_bits) {
                return res_bits;
            }
        }
        sub_impl(_py, a, b, "-=")
    })
}

/// The sequence-repeat index protocol and target Py_ssize_t boundary.
/// This also admits negative counts before the caller clamps them to empty.
///
/// Exact builtin sequences have sequence-repeat slots, not numeric multiply
/// slots. Defer their repetition until the other operand's numeric method.
fn exact_repeat_sequence(py: &PyToken<'_>, value: MoltObject) -> Option<*mut u8> {
    let ptr = value.as_ptr()?;
    unsafe {
        let builtins = builtin_classes(py);
        let builtin = match object_type_id(ptr) {
            TYPE_ID_LIST | TYPE_ID_LIST_INT | TYPE_ID_LIST_BOOL => builtins.list,
            TYPE_ID_TUPLE => builtins.tuple,
            TYPE_ID_STRING => builtins.str,
            TYPE_ID_BYTES => builtins.bytes,
            TYPE_ID_BYTEARRAY => builtins.bytearray,
            _ => return None,
        };
        let class = object_class_bits(ptr);
        (class == 0 || class == builtin).then_some(ptr)
    }
}

pub(crate) fn sequence_repeat_count(py: &PyToken<'_>, bits: u64) -> Option<i64> {
    if exception_pending(py) {
        return None;
    }
    if let Some(value) = index_i64_integral_bits(bits) {
        return match isize::try_from(value) {
            Ok(value) => Some(value as i64),
            Err(_) => raise_exception(
                py,
                BuiltinExc::OverflowError,
                "cannot fit 'int' into an index-sized integer",
            ),
        };
    }
    let message = crate::builtins::numbers::LazyMessage(|| {
        let name = type_name(py, obj_from_bits(bits));
        format!("can't multiply sequence by non-int of type '{name}'")
    });
    let value = index_bigint_from_obj(py, bits, message)?;
    value.to_isize().map(|value| value as i64).or_else(|| {
        raise_exception(
            py,
            BuiltinExc::OverflowError,
            "cannot fit 'int' into an index-sized integer",
        )
    })
}

pub(crate) fn repeat_sequence(_py: &PyToken<'_>, ptr: *mut u8, count: i64) -> Option<u64> {
    unsafe {
        let type_id = object_type_id(ptr);
        // The result is empty when the count or the source is: CPython returns
        // it at once however large the count, so no kind below repeats an
        // empty source `count` times.
        let source_len = match type_id {
            TYPE_ID_LIST | TYPE_ID_TUPLE => crate::object::seq_access::len(ptr),
            TYPE_ID_LIST_BOOL => crate::object::layout::list_bool_vec_ref(ptr).len(),
            TYPE_ID_LIST_INT => crate::object::layout::list_int_vec_ref(ptr).len(),
            TYPE_ID_STRING => string_len(ptr),
            TYPE_ID_BYTES | TYPE_ID_BYTEARRAY => bytes_len(ptr),
            _ => return None,
        };
        if count <= 0 || source_len == 0 {
            if type_id == TYPE_ID_LIST_INT {
                return crate::object::builders::alloc_list_int_from_raw_slice(_py, &[])
                    .ok()
                    .map(|out| MoltObject::from_ptr(out).bits());
            }
            if type_id == TYPE_ID_LIST && crate::object::seq_access::len(ptr) == 1 {
                let mut fill = 0;
                if crate::object::seq_access::read_item_owned(_py, ptr, 0, &mut fill) == 0 {
                    return None;
                }
                let inline = crate::object::layout::InlineListInt::from_bits(fill).is_some();
                dec_ref_bits(_py, fill);
                if inline {
                    return crate::object::builders::alloc_list_int_from_fill(_py, 0, fill)
                        .ok()
                        .map(|out| MoltObject::from_ptr(out).bits());
                }
            }
            let out_ptr = match type_id {
                TYPE_ID_LIST | TYPE_ID_LIST_BOOL => alloc_list(_py, &[]),
                TYPE_ID_TUPLE => alloc_tuple(_py, &[]),
                TYPE_ID_STRING => alloc_string(_py, &[]),
                TYPE_ID_BYTES => alloc_bytes(_py, &[]),
                TYPE_ID_BYTEARRAY => alloc_bytearray(_py, &[]),
                _ => return None,
            };
            if out_ptr.is_null() {
                return crate::builtins::exceptions::ExceptionSentinel::exception_sentinel();
            }
            return Some(MoltObject::from_ptr(out_ptr).bits());
        }
        if count == 1
            && type_id == TYPE_ID_TUPLE
            && crate::object::iterable::builtin_receiver(_py, ptr)
        {
            let bits = MoltObject::from_ptr(ptr).bits();
            inc_ref_bits(_py, bits);
            return Some(bits);
        }

        let times = match usize::try_from(count)
            .ok()
            .filter(|&count| count <= isize::MAX as usize)
        {
            Some(times) => times,
            None => {
                return raise_exception(
                    _py,
                    BuiltinExc::OverflowError,
                    "cannot fit 'int' into an index-sized integer",
                );
            }
        };
        match type_id {
            TYPE_ID_LIST => {
                let elems = crate::object::seq_access::snapshot(
                    _py,
                    ptr,
                    "list repeat snapshot allocation failed",
                )?;
                let total = match elems.len().checked_mul(times) {
                    Some(total) => total,
                    None => {
                        return {
                            crate::record_memory_error_without_allocation(_py);
                            crate::builtins::exceptions::ExceptionSentinel::exception_sentinel()
                        };
                    }
                };
                if elems.len() == 1 {
                    let val = elems[0];
                    let val_obj = obj_from_bits(val);

                    // Bool fast path: [True] * N or [False] * N → ListBoolStorage.
                    // Uses u8 backing (1 byte per element) instead of u64 (8 bytes),
                    // giving 8x cache-line density for iteration-heavy patterns like
                    // sieve of Eratosthenes.
                    if val_obj.is_bool() {
                        let fill: u8 = if val_obj.as_bool().unwrap_or(false) {
                            1
                        } else {
                            0
                        };
                        return match crate::object::builders::alloc_list_bool_filled(
                            _py, total, fill,
                        ) {
                            Ok(out_ptr) => Some(MoltObject::from_ptr(out_ptr).bits()),
                            Err(_) => None,
                        };
                    }

                    // Int fast path: [0] * N, [42] * N, [-1] * N → ListIntStorage.
                    // Uses flat i64 backing store (no NaN-boxing per element),
                    // enabling direct memory loads in the native backend's inline
                    // getitem/setitem paths.
                    if crate::object::layout::InlineListInt::from_bits(val).is_some() {
                        return match crate::object::builders::alloc_list_int_from_fill(
                            _py, total, val,
                        ) {
                            Ok(out_ptr) => Some(MoltObject::from_ptr(out_ptr).bits()),
                            Err(_) => None,
                        };
                    }

                    // The canonical fill allocator retains each repeated owner.
                    let out_ptr = crate::object::builders::alloc_list_filled(_py, total, val_obj);
                    if out_ptr.is_null() {
                        return None;
                    }
                    Some(MoltObject::from_ptr(out_ptr).bits())
                } else {
                    let mut combined = Vec::new();
                    if combined.try_reserve_exact(total).is_err() {
                        return {
                            crate::record_memory_error_without_allocation(_py);
                            crate::builtins::exceptions::ExceptionSentinel::exception_sentinel()
                        };
                    }
                    for _ in 0..times {
                        combined.extend_from_slice(&elems);
                    }
                    let out_ptr = alloc_list(_py, &combined);
                    if out_ptr.is_null() {
                        return crate::builtins::exceptions::ExceptionSentinel::exception_sentinel(
                        );
                    }
                    Some(MoltObject::from_ptr(out_ptr).bits())
                }
            }
            TYPE_ID_LIST_BOOL => {
                let elems = crate::object::layout::list_bool_vec_ref(ptr);
                let src = elems.as_slice();
                match crate::object::builders::alloc_list_bool_from_repeated_raw_slice(
                    _py, src, times,
                ) {
                    Ok(out_ptr) => Some(MoltObject::from_ptr(out_ptr).bits()),
                    Err(_) => None,
                }
            }
            TYPE_ID_LIST_INT => {
                let elems = crate::object::layout::list_int_vec_ref(ptr);
                match crate::object::builders::alloc_list_int_from_repeated_raw_slice(
                    _py,
                    elems.as_slice(),
                    times,
                ) {
                    Ok(out_ptr) => Some(MoltObject::from_ptr(out_ptr).bits()),
                    Err(_) => None,
                }
            }
            TYPE_ID_TUPLE => {
                crate::object::seq_access::with_immutable_tuple_slice(ptr, |elems| {
                    let total = match elems.len().checked_mul(times) {
                        Some(total) => total,
                        None => {
                            return {
                                crate::record_memory_error_without_allocation(_py);
                                crate::builtins::exceptions::ExceptionSentinel::exception_sentinel()
                            };
                        }
                    };
                    if elems.len() == 1 {
                        let val = elems[0];
                        let mut combined = Vec::new();
                        if combined.try_reserve_exact(total).is_err() {
                            return {
                                crate::record_memory_error_without_allocation(_py);
                                crate::builtins::exceptions::ExceptionSentinel::exception_sentinel()
                            };
                        }
                        combined.resize(total, val);
                        let out_ptr = crate::object::builders::alloc_tuple_owned(_py, &combined);
                        if out_ptr.is_null() {
                            return crate::builtins::exceptions::ExceptionSentinel::exception_sentinel();
                        }
                        if crate::object::refcount_opt::is_heap_ref(val) {
                            let obj_ptr = MoltObject::from_bits(val).as_ptr().unwrap();
                            let header = header_from_obj_ptr(obj_ptr);
                            let flags = (*header).load_synchronized_flags();
                            (*header).retain_owned_mirrored(
                                val,
                                total,
                                "tuple repeat batch retain",
                                flags,
                            );
                        }
                        Some(MoltObject::from_ptr(out_ptr).bits())
                    } else {
                        let mut combined = Vec::new();
                        if combined.try_reserve_exact(total).is_err() {
                            return {
                                crate::record_memory_error_without_allocation(_py);
                                crate::builtins::exceptions::ExceptionSentinel::exception_sentinel()
                            };
                        }
                        for _ in 0..times {
                            combined.extend_from_slice(elems);
                        }
                        let out_ptr = alloc_tuple(_py, &combined);
                        if out_ptr.is_null() {
                            return crate::builtins::exceptions::ExceptionSentinel::exception_sentinel();
                        }
                        Some(MoltObject::from_ptr(out_ptr).bits())
                    }
                })?
            }
            TYPE_ID_STRING => {
                let len = string_len(ptr);
                let bytes = std::slice::from_raw_parts(string_bytes(ptr), len);
                let total = match len.checked_mul(times) {
                    Some(total) => total,
                    None => {
                        return {
                            crate::record_memory_error_without_allocation(_py);
                            crate::builtins::exceptions::ExceptionSentinel::exception_sentinel()
                        };
                    }
                };
                let out_ptr = alloc_inline_bytes_with_len(_py, total, InlineBytesKind::String);
                if out_ptr.is_null() {
                    return crate::builtins::exceptions::ExceptionSentinel::exception_sentinel();
                }
                let data_ptr = super::layout::InlineBytesStorage::data(out_ptr);
                let out_slice = std::slice::from_raw_parts_mut(data_ptr, total);
                fill_repeated_bytes(out_slice, bytes);
                Some(MoltObject::from_ptr(out_ptr).bits())
            }
            TYPE_ID_BYTES => {
                let len = bytes_len(ptr);
                let bytes = std::slice::from_raw_parts(bytes_data(ptr), len);
                let total = match len.checked_mul(times) {
                    Some(total) => total,
                    None => {
                        return {
                            crate::record_memory_error_without_allocation(_py);
                            crate::builtins::exceptions::ExceptionSentinel::exception_sentinel()
                        };
                    }
                };
                let out_ptr = alloc_inline_bytes_with_len(_py, total, InlineBytesKind::Bytes);
                if out_ptr.is_null() {
                    return crate::builtins::exceptions::ExceptionSentinel::exception_sentinel();
                }
                let data_ptr = super::layout::InlineBytesStorage::data(out_ptr);
                let out_slice = std::slice::from_raw_parts_mut(data_ptr, total);
                fill_repeated_bytes(out_slice, bytes);
                Some(MoltObject::from_ptr(out_ptr).bits())
            }
            TYPE_ID_BYTEARRAY => {
                let len = bytes_len(ptr);
                let bytes = std::slice::from_raw_parts(bytes_data(ptr), len);
                let total = match len.checked_mul(times) {
                    Some(total) => total,
                    None => {
                        return {
                            crate::record_memory_error_without_allocation(_py);
                            crate::builtins::exceptions::ExceptionSentinel::exception_sentinel()
                        };
                    }
                };
                let mut out = Vec::new();
                if out.try_reserve_exact(total).is_err() {
                    return {
                        crate::record_memory_error_without_allocation(_py);
                        crate::builtins::exceptions::ExceptionSentinel::exception_sentinel()
                    };
                }
                for _ in 0..times {
                    out.extend_from_slice(bytes);
                }
                let out_ptr = alloc_bytearray(_py, &out);
                if out_ptr.is_null() {
                    return crate::builtins::exceptions::ExceptionSentinel::exception_sentinel();
                }
                Some(MoltObject::from_ptr(out_ptr).bits())
            }
            _ => None,
        }
    }
}

unsafe fn list_repeat_in_place(_py: &PyToken<'_>, ptr: *mut u8, count: i64) -> bool {
    let count = if count <= 0 {
        0
    } else {
        match usize::try_from(count) {
            Ok(value) => value,
            Err(_) => {
                return raise_exception::<_>(
                    _py,
                    BuiltinExc::OverflowError,
                    "cannot fit 'int' into an index-sized integer",
                );
            }
        }
    };
    unsafe { crate::object::list_mutation::repeat(_py, ptr, count) }
}

unsafe fn bytearray_repeat_in_place(_py: &PyToken<'_>, ptr: *mut u8, count: i64) -> bool {
    unsafe {
        if count <= 0 {
            return crate::object::buffer_exports::bytearray_mutate(
                _py,
                ptr,
                0,
                crate::object::molt_vec::MoltVec::clear,
            )
            .is_some();
        }
        let count = match usize::try_from(count) {
            Ok(val) => val,
            Err(_) => {
                return raise_exception::<_>(
                    _py,
                    BuiltinExc::OverflowError,
                    "cannot fit 'int' into an index-sized integer",
                );
            }
        };
        if count == 1 {
            return true;
        }
        let len = bytearray_len(ptr);
        if len == 0 {
            return true;
        }
        let total = match len.checked_mul(count) {
            Some(total) => total,
            None => {
                return raise_exception::<_>(
                    _py,
                    BuiltinExc::OverflowError,
                    "cannot fit 'int' into an index-sized integer",
                );
            }
        };
        crate::object::buffer_exports::bytearray_mutate(_py, ptr, total, |elems| {
            for _ in 1..count {
                elems.extend_from_within(..len);
            }
        })
        .is_some()
    }
}

/// Mutate a sequence after count conversion and numeric dispatch have completed.
/// Read the current physical layout: an index callback may have promoted a list.
/// Successful publication retains the same receiver once for the owned result.
pub(crate) fn repeat_sequence_in_place(py: &PyToken<'_>, ptr: *mut u8, count: i64) -> Option<u64> {
    unsafe {
        let ok = match object_type_id(ptr) {
            TYPE_ID_LIST => list_repeat_in_place(py, ptr, count),
            TYPE_ID_LIST_BOOL | TYPE_ID_LIST_INT => {
                crate::object::ops_list::promote_specialized_list_to_list(py, ptr);
                if exception_pending(py) {
                    return None;
                }
                list_repeat_in_place(py, ptr, count)
            }
            TYPE_ID_BYTEARRAY => bytearray_repeat_in_place(py, ptr, count),
            _ => return None,
        };
        if !ok || exception_pending(py) {
            return None;
        }
        let result = MoltObject::from_ptr(ptr).bits();
        inc_ref_bits(py, result);
        Some(result)
    }
}

unsafe fn bytearray_concat_in_place(_py: &PyToken<'_>, ptr: *mut u8, other_bits: u64) -> bool {
    unsafe {
        let buffer = match crate::object::buffer_exports::ScopedBuffer::simple(_py, other_bits) {
            Ok(buffer) => buffer,
            Err(_) => {
                molt_cpython_abi::api::errors::PyErr_Clear();
                crate::clear_exception(_py);
                return native_slots::SequenceConcatKind::BytesLike.raise(
                    _py,
                    MoltObject::from_ptr(ptr).bits(),
                    other_bits,
                );
            }
        };
        let payload = buffer.as_slice();
        let Some(required_len) = bytearray_len(ptr).checked_add(payload.len()) else {
            return {
                crate::record_memory_error_without_allocation(_py);
                crate::builtins::exceptions::ExceptionSentinel::exception_sentinel()
            };
        };
        crate::object::buffer_exports::bytearray_mutate(_py, ptr, required_len, |elems| {
            elems.extend_from_slice(payload)
        })
        .is_some()
    }
}

pub(crate) fn molt_inplace_mul_attached_body(_py: &crate::PyToken<'_>, a: u64, b: u64) -> u64 {
    crate::with_attached_entry_nopanic!(_py, _py, {
        if let Some(result) = dynamic_inplace_sequence(_py, a, b, true) {
            return result;
        }
        let lhs = obj_from_bits(a);
        let rhs = obj_from_bits(b);
        // Int/float fast paths — avoid dunder dispatch overhead for numeric types.
        // Integer-only projections exclude every float storage representation.
        if builtin_operand(_py, lhs)
            && builtin_operand(_py, rhs)
            && let (Some(li), Some(ri)) = (
                index_i64_integral_bits(lhs.bits()),
                index_i64_integral_bits(rhs.bits()),
            )
        {
            return int_bits_from_i128(_py, Arithmetic::Mul.integer(li, ri));
        }
        if builtin_operand(_py, lhs) && builtin_operand(_py, rhs) {
            match float_pair_from_obj(_py, lhs, rhs) {
                Ok(Some((lf, rf))) => {
                    return float_result_bits(_py, Arithmetic::Mul.apply(lf, rf));
                }
                Err(()) => return MoltObject::none().bits(),
                Ok(None) => {}
            }
        }
        if let Some(ptr) = lhs.as_ptr() {
            unsafe {
                let ltype = object_type_id(ptr);
                if (matches!(ltype, TYPE_ID_LIST | TYPE_ID_LIST_BOOL | TYPE_ID_LIST_INT)
                    && crate::object::iterable::builtin_receiver(_py, ptr))
                    || (ltype == TYPE_ID_BYTEARRAY
                        && crate::object::iterable::builtin_receiver(_py, ptr))
                {
                    let Some(count) = sequence_repeat_count(_py, b) else {
                        return MoltObject::none().bits();
                    };
                    return repeat_sequence_in_place(_py, ptr, count)
                        .unwrap_or_else(|| MoltObject::none().bits());
                }
            }
        }
        mul_impl(_py, a, b, "*=")
    })
}

pub(crate) fn molt_mul_attached_body(_py: &crate::PyToken<'_>, a: u64, b: u64) -> u64 {
    crate::with_attached_entry_nopanic!(_py, _py, { mul_impl(_py, a, b, "*") })
}

/// `err_op` selects the terminal TypeError symbol (`*` or `*=`).
fn mul_impl(_py: &PyToken<'_>, a: u64, b: u64, err_op: &str) -> u64 {
    let lhs = obj_from_bits(a);
    let rhs = obj_from_bits(b);
    if let Some(result) = numeric_subtype_binary_result(
        _py,
        lhs,
        rhs,
        crate::NameId::DunderMul,
        crate::NameId::DunderRmul,
        err_op,
    ) {
        return result;
    }
    // A complex operand decides the operation: no int, float, sequence or
    // big-int case below can apply to it, so answer before those probes.
    if (complex_ptr_from_bits(a).is_some() || complex_ptr_from_bits(b).is_some())
        && let Some(bits) = complex_binary(_py, ComplexArith::Mul, lhs, rhs)
    {
        return bits;
    }
    // BigInt fast path — hoisted to avoid wasted to_i64/is_float checks
    // when both operands are heap BigInts.
    if let (Some(lp), Some(rp)) = (lhs.as_ptr(), rhs.as_ptr()) {
        let ltype = unsafe { object_type_id(lp) };
        let rtype = unsafe { object_type_id(rp) };
        if ltype == TYPE_ID_BIGINT && rtype == TYPE_ID_BIGINT {
            let l_ref = unsafe { bigint_ref(lp) };
            let r_ref = unsafe { bigint_ref(rp) };
            let res: BigInt = l_ref * r_ref;
            if let Some(i) = bigint_to_inline(&res) {
                return MoltObject::from_int(i).bits();
            }
            return bigint_bits(_py, res);
        }
    }
    if let (Some(li), Some(ri)) = (
        index_i64_integral_bits(lhs.bits()),
        index_i64_integral_bits(rhs.bits()),
    ) {
        let res = Arithmetic::Mul.integer(li, ri);
        return int_bits_from_i128(_py, res);
    }
    // Float fast path — moved before repeat_sequence/bigint checks.
    match float_pair_from_obj(_py, lhs, rhs) {
        Ok(Some((lf, rf))) => {
            return float_result_bits(_py, Arithmetic::Mul.apply(lf, rf));
        }
        Err(()) => return MoltObject::none().bits(),
        Ok(None) => {}
    }
    // Python tries numeric multiplication before falling back to the
    // sequence's index protocol. A callback may mutate the sequence, so
    // retain no storage view across either protocol invocation.
    let sequence = exact_repeat_sequence(_py, lhs)
        .map(|ptr| (ptr, b))
        .or_else(|| exact_repeat_sequence(_py, rhs).map(|ptr| (ptr, a)));
    if let Some((ptr, other)) = sequence {
        if !builtin_operand(_py, lhs) || !builtin_operand(_py, rhs) {
            unsafe {
                let mul = crate::NameId::DunderMul.bits(_py);
                let rmul = crate::NameId::DunderRmul.bits(_py);
                if let Some(result) = call_numeric_dunder(_py, a, b, mul, rmul, None) {
                    return result;
                }
            }
        }
        let Some(count) = sequence_repeat_count(_py, other) else {
            return MoltObject::none().bits();
        };
        return repeat_sequence(_py, ptr, count).unwrap_or_else(|| MoltObject::none().bits());
    }
    if let (Some(l_big), Some(r_big)) = (
        crate::builtins::numbers::index_bigint_integral_bits(lhs.bits()),
        crate::builtins::numbers::index_bigint_integral_bits(rhs.bits()),
    ) {
        let res = l_big * r_big;
        if let Some(i) = bigint_to_inline(&res) {
            return MoltObject::from_int(i).bits();
        }
        return bigint_bits(_py, res);
    }
    unsafe {
        let mul_name_bits = crate::NameId::DunderMul.bits(_py);
        let rmul_name_bits = crate::NameId::DunderRmul.bits(_py);
        if let Some(res_bits) = call_binary_dunder(_py, a, b, mul_name_bits, rmul_name_bits) {
            return res_bits;
        }
    }
    binary_type_error(_py, lhs, rhs, err_op)
}

pub(crate) fn molt_div_attached_body(_py: &crate::PyToken<'_>, a: u64, b: u64) -> u64 {
    crate::with_attached_entry_nopanic!(_py, _py, { div_impl(_py, a, b, "/") })
}

/// True-division core. `err_op` is the operator symbol used for the terminal
/// "unsupported operand type(s)" TypeError — `/` for `molt_div`, `/=` for the
/// in-place path (`molt_inplace_div`), matching CPython's `op_name` threading
/// (`binary_op1`/`binary_iop1`). Every other (numeric / ZeroDivision / dunder)
/// outcome is symbol-independent and identical for both spellings.
fn div_impl(_py: &PyToken<'_>, a: u64, b: u64, err_op: &str) -> u64 {
    {
        let lhs = obj_from_bits(a);
        let rhs = obj_from_bits(b);
        if let Some(result) = numeric_subtype_binary_result(
            _py,
            lhs,
            rhs,
            crate::NameId::DunderTruediv,
            crate::NameId::DunderRtruediv,
            err_op,
        ) {
            return result;
        }
        // Python true division: int / int always returns float
        // Integer-only projections exclude every float storage representation.
        if let (Some(li), Some(ri)) = (
            index_i64_integral_bits(lhs.bits()),
            index_i64_integral_bits(rhs.bits()),
        ) {
            if ri == 0 {
                return raise_numeric_error(_py, NumericErrorContext::IntegerTrueDivision);
            }
            // Hardware division is exact only when both integer conversions are.
            if u64_is_exact_binary64(li.unsigned_abs()) && u64_is_exact_binary64(ri.unsigned_abs())
            {
                return float_result_bits(_py, li as f64 / ri as f64);
            }
        }
        match float_pair_from_obj(_py, lhs, rhs) {
            Ok(Some((lf, rf))) => {
                if rf == 0.0 {
                    return raise_numeric_error(_py, NumericErrorContext::FloatTrueDivision);
                }
                return float_result_bits(_py, lf / rf);
            }
            Err(()) => return MoltObject::none().bits(),
            Ok(None) => {}
        }
        if (complex_ptr_from_bits(a).is_some() || complex_ptr_from_bits(b).is_some())
            && let Some(bits) = complex_binary(_py, ComplexArith::TrueDiv, lhs, rhs)
        {
            return bits;
        }
        // Integer true division where at least one operand is a BigInt that is
        // not exactly representable as binary64. Python
        // `int / int` always yields a correctly-rounded float; emit it via the
        // CPython `long_true_divide` algorithm. Both operands must be integer
        // (int / bool / BigInt); a non-numeric object falls through to dunder
        // dispatch. Floats and complexes are already handled above, so `to_bigint`
        // here only matches genuine integers.
        if (crate::builtins::numbers::index_integral_payload_bits(a)
            .and_then(bigint_ptr_from_bits)
            .is_some()
            || crate::builtins::numbers::index_integral_payload_bits(b)
                .and_then(bigint_ptr_from_bits)
                .is_some())
            && let (Some(la), Some(lb)) = (
                crate::builtins::numbers::index_bigint_integral_bits(lhs.bits()),
                crate::builtins::numbers::index_bigint_integral_bits(rhs.bits()),
            )
        {
            match ratio_to_f64(&la, &lb) {
                Ok(q) => return float_result_bits(_py, q),
                Err(RatioFloatError::ZeroDenominator) => {
                    return raise_numeric_error(_py, NumericErrorContext::IntegerTrueDivision);
                }
                Err(RatioFloatError::Overflow) => {
                    return raise_exception::<_>(
                        _py,
                        BuiltinExc::OverflowError,
                        "integer division result too large for a float",
                    );
                }
            }
        }
        unsafe {
            let div_name_bits = crate::NameId::DunderTruediv.bits(_py);
            let rdiv_name_bits = crate::NameId::DunderRtruediv.bits(_py);
            if let Some(res_bits) = call_binary_dunder(_py, a, b, div_name_bits, rdiv_name_bits) {
                return res_bits;
            }
        }
        binary_type_error(_py, lhs, rhs, err_op)
    }
}

pub(crate) fn molt_inplace_div_attached_body(_py: &crate::PyToken<'_>, a: u64, b: u64) -> u64 {
    crate::with_attached_entry_nopanic!(_py, _py, {
        unsafe {
            let idiv_name_bits = crate::NameId::DunderItruediv.bits(_py);
            if let Some(res_bits) = call_inplace_dunder(_py, a, b, idiv_name_bits) {
                return res_bits;
            }
        }
        // Binary fallback with the AUGMENTED symbol so a final TypeError reads
        // `unsupported operand type(s) for /=:` (CPython parity), not `for /:`.
        div_impl(_py, a, b, "/=")
    })
}

pub(crate) fn molt_floordiv_attached_body(_py: &crate::PyToken<'_>, a: u64, b: u64) -> u64 {
    crate::with_attached_entry_nopanic!(_py, _py, { floordiv_impl(_py, a, b, "//") })
}

/// Floor-division core. `err_op` selects the terminal TypeError symbol (`//`
/// vs `//=`); all other outcomes are spelling-independent.
fn floordiv_impl(_py: &PyToken<'_>, a: u64, b: u64, err_op: &str) -> u64 {
    {
        let lhs = obj_from_bits(a);
        let rhs = obj_from_bits(b);
        if let Some(result) = numeric_subtype_binary_result(
            _py,
            lhs,
            rhs,
            crate::NameId::DunderFloordiv,
            crate::NameId::DunderRfloordiv,
            err_op,
        ) {
            return result;
        }
        if let (Some(li), Some(ri)) = (
            index_i64_integral_bits(lhs.bits()),
            index_i64_integral_bits(rhs.bits()),
        ) {
            if ri == 0 {
                return raise_numeric_error(_py, NumericErrorContext::IntegerFloorDivision);
            }
            let (quotient, _) = python_integer_divmod(i128::from(li), i128::from(ri))
                .expect("nonzero i64 operands fit i128 division");
            return int_bits_from_i128(_py, quotient);
        }
        if let (Some(l_big), Some(r_big)) = (
            crate::builtins::numbers::index_bigint_integral_bits(lhs.bits()),
            crate::builtins::numbers::index_bigint_integral_bits(rhs.bits()),
        ) {
            if r_big.is_zero() {
                return raise_numeric_error(_py, NumericErrorContext::IntegerFloorDivision);
            }
            let res = l_big.div_floor(&r_big);
            if let Some(i) = bigint_to_inline(&res) {
                return MoltObject::from_int(i).bits();
            }
            return bigint_bits(_py, res);
        }
        match float_pair_from_obj(_py, lhs, rhs) {
            Ok(Some((lf, rf))) => {
                if rf == 0.0 {
                    return raise_numeric_error(_py, NumericErrorContext::FloatFloorDivision);
                }
                return float_result_bits(
                    _py,
                    python_float_divmod(lf, rf)
                        .expect("nonzero divisor checked")
                        .0,
                );
            }
            Err(()) => return MoltObject::none().bits(),
            Ok(None) => {}
        }
        unsafe {
            let div_name_bits = crate::NameId::DunderFloordiv.bits(_py);
            let rdiv_name_bits = crate::NameId::DunderRfloordiv.bits(_py);
            if let Some(res_bits) = call_binary_dunder(_py, a, b, div_name_bits, rdiv_name_bits) {
                return res_bits;
            }
        }
        binary_type_error(_py, lhs, rhs, err_op)
    }
}

pub(crate) fn molt_inplace_floordiv_attached_body(_py: &crate::PyToken<'_>, a: u64, b: u64) -> u64 {
    crate::with_attached_entry_nopanic!(_py, _py, {
        unsafe {
            let idiv_name_bits = crate::NameId::DunderIfloordiv.bits(_py);
            if let Some(res_bits) = call_inplace_dunder(_py, a, b, idiv_name_bits) {
                return res_bits;
            }
        }
        floordiv_impl(_py, a, b, "//=")
    })
}

pub(crate) fn molt_mod_attached_body(_py: &crate::PyToken<'_>, a: u64, b: u64) -> u64 {
    crate::with_attached_entry_nopanic!(_py, _py, { mod_impl(_py, a, b, "%") })
}

/// Modulo / `%`-format core. `err_op` selects the terminal TypeError symbol
/// (`%` vs `%=`); the `%`-string-format path and numeric paths are
/// spelling-independent.
fn mod_impl(_py: &PyToken<'_>, a: u64, b: u64, err_op: &str) -> u64 {
    {
        let lhs = obj_from_bits(a);
        let rhs = obj_from_bits(b);
        if let Some(result) = numeric_subtype_binary_result(
            _py,
            lhs,
            rhs,
            crate::NameId::DunderMod,
            crate::NameId::DunderRmod,
            err_op,
        ) {
            return result;
        }
        // Int fast path first — much more common than string % formatting.
        if let (Some(li), Some(ri)) = (
            index_i64_integral_bits(lhs.bits()),
            index_i64_integral_bits(rhs.bits()),
        ) {
            if ri == 0 {
                return raise_numeric_error(_py, NumericErrorContext::IntegerModulo);
            }
            let (_, remainder) = python_integer_divmod(i128::from(li), i128::from(ri))
                .expect("nonzero i64 operands fit i128 division");
            return int_bits_from_i128(_py, remainder);
        }
        // Exact formatting slots are usable after excluding an overriding
        // reflected subtype. Such a subtype uses normal numeric arbitration.
        if let Some(ptr) = lhs.as_ptr() {
            let storage = unsafe { object_type_id(ptr) };
            let slot: Option<extern "C" fn(u64, u64, u64) -> u64> = match storage {
                TYPE_ID_STRING => Some(native_slots::string_mod_slot),
                TYPE_ID_BYTES => Some(native_slots::bytes_mod_slot),
                TYPE_ID_BYTEARRAY => Some(native_slots::bytearray_mod_slot),
                _ => None,
            };
            if let Some(slot) = slot
                && unsafe { crate::object::iterable::builtin_receiver(_py, ptr) }
                && !rhs.as_ptr().is_some_and(|right| unsafe {
                    object_type_id(right) == storage
                        && !crate::object::iterable::builtin_receiver(_py, right)
                })
            {
                return slot(_py.attached_context(), a, b);
            }
        }
        if let (Some(l_big), Some(r_big)) = (
            crate::builtins::numbers::index_bigint_integral_bits(lhs.bits()),
            crate::builtins::numbers::index_bigint_integral_bits(rhs.bits()),
        ) {
            if r_big.is_zero() {
                return raise_numeric_error(_py, NumericErrorContext::IntegerModulo);
            }
            let res = l_big.mod_floor(&r_big);
            if let Some(i) = bigint_to_inline(&res) {
                return MoltObject::from_int(i).bits();
            }
            return bigint_bits(_py, res);
        }
        match float_pair_from_obj(_py, lhs, rhs) {
            Ok(Some((lf, rf))) => {
                if rf == 0.0 {
                    return raise_numeric_error(_py, NumericErrorContext::FloatModulo);
                }
                return float_result_bits(
                    _py,
                    python_float_divmod(lf, rf)
                        .expect("nonzero divisor checked")
                        .1,
                );
            }
            Err(()) => return MoltObject::none().bits(),
            Ok(None) => {}
        }
        unsafe {
            let mod_name_bits = crate::NameId::DunderMod.bits(_py);
            let rmod_name_bits = crate::NameId::DunderRmod.bits(_py);
            if let Some(res_bits) = call_binary_dunder(_py, a, b, mod_name_bits, rmod_name_bits) {
                return res_bits;
            }
        }
        binary_type_error(_py, lhs, rhs, err_op)
    }
}

pub(crate) fn molt_inplace_mod_attached_body(_py: &crate::PyToken<'_>, a: u64, b: u64) -> u64 {
    crate::with_attached_entry_nopanic!(_py, _py, {
        unsafe {
            let imod_name_bits = crate::NameId::DunderImod.bits(_py);
            if let Some(res_bits) = call_inplace_dunder(_py, a, b, imod_name_bits) {
                return res_bits;
            }
        }
        mod_impl(_py, a, b, "%=")
    })
}

fn complex_pow(base: ComplexParts, exp: ComplexParts) -> Result<ComplexParts, ()> {
    // A zero exponent is an identity even for nonfinite bases. Resolve it
    // before logarithms, which otherwise turn zero * infinity into NaN.
    if exp.re == 0.0 && exp.im == 0.0 {
        return Ok(ComplexParts { re: 1.0, im: 0.0 });
    }
    if base.re == 0.0 && base.im == 0.0 {
        if exp.im != 0.0 || exp.re < 0.0 {
            return Err(());
        }
        return Ok(ComplexParts { re: 0.0, im: 0.0 });
    }
    // Match the scalar CPython polar formula. hypot avoids intermediate
    // squared overflow/underflow; a real exponent needs no log computation.
    let magnitude = base.re.hypot(base.im);
    let argument = base.im.atan2(base.re);
    let mut length = magnitude.powf(exp.re);
    let mut phase = argument * exp.re;
    if exp.im != 0.0 {
        length *= (-argument * exp.im).exp();
        phase += exp.im * magnitude.ln();
    }
    Ok(ComplexParts {
        re: length * phase.cos(),
        im: length * phase.sin(),
    })
}

fn complex_power_payload(
    py: &PyToken<'_>,
    lhs: MoltObject,
    rhs: MoltObject,
    modulus: u64,
) -> Option<u64> {
    // CPython converts left, then right, before rejecting a complex modulus.
    let operand = |value| match complex_from_obj_strict(py, value) {
        Ok(value) => Ok(value),
        Err(()) => Err(raise_exception(
            py,
            BuiltinExc::OverflowError,
            "int too large to convert to float",
        )),
    };
    let base = match operand(lhs) {
        Ok(Some(value)) => value,
        Ok(None) => return None,
        Err(error) => return Some(error),
    };
    let exponent = match operand(rhs) {
        Ok(Some(value)) => value,
        Ok(None) => return None,
        Err(error) => return Some(error),
    };
    if !obj_from_bits(modulus).is_none() {
        return Some(raise_exception(
            py,
            BuiltinExc::ValueError,
            "complex modulo",
        ));
    }
    // CPython's `complex_pow`: a real, integral exponent of magnitude at
    // most 100 takes repeated multiplication (`c_powi`), not the polar form.
    let integral =
        exponent.im == 0.0 && exponent.re == exponent.re.floor() && exponent.re.abs() <= 100.0;
    let result = if integral && (base.re != 0.0 || base.im != 0.0 || exponent.re > 0.0) {
        crate::builtins::numbers::complex_powi(
            base,
            exponent.re as i64,
            runtime_target_at_least(py, 3, 14),
        )
        .ok_or(())
    } else {
        complex_pow(base, exponent)
    };
    Some(match result {
        Ok(out) => complex_bits(py, out.re, out.im),
        Err(()) => raise_numeric_error(py, NumericErrorContext::ComplexNegativePower),
    })
}
fn pow_i64_checked(base: i64, exp: i64) -> Option<i64> {
    if exp < 0 {
        return None;
    }
    let mut result: i128 = 1;
    let mut base_val: i128 = base as i128;
    let mut exp_val = exp;
    let max = i128::from(molt_codegen_abi::INT_MAX_INLINE);
    let min = i128::from(molt_codegen_abi::INT_MIN_INLINE);
    while exp_val > 0 {
        if (exp_val & 1) != 0 {
            result = result.saturating_mul(base_val);
            if result > max || result < min {
                return None;
            }
        }
        exp_val >>= 1;
        if exp_val > 0 {
            base_val = base_val.saturating_mul(base_val);
            if base_val > max || base_val < min {
                return None;
            }
        }
    }
    Some(result as i64)
}

/// Bounded exact integer-power cases, with a typed nonnegative exponent.
/// Identity bases precede exponent conversion, so even arbitrarily wide
/// exponents need no result allocation. None records a general exponent that
/// the existing library API cannot represent; it must never wrap to u32.
/// General large-power allocation/error parity remains a separate contract gap.
fn integer_pow_nonnegative(base: &BigInt, exponent: &BigUint) -> Option<BigInt> {
    if exponent.is_zero() {
        return Some(BigInt::from(1));
    }
    if base.is_zero() {
        return Some(BigInt::from(0));
    }
    if base == &BigInt::from(1) {
        return Some(BigInt::from(1));
    }
    if base == &BigInt::from(-1) {
        return Some(BigInt::from(if exponent.is_odd() { -1 } else { 1 }));
    }
    Some(base.pow(exponent.to_u32()?))
}

fn mod_py_i128(value: i128, modulus: i128) -> i128 {
    let mut rem = value % modulus;
    if rem != 0 && (rem > 0) != (modulus > 0) {
        rem += modulus;
    }
    rem
}

fn mod_pow_i128(_py: &PyToken<'_>, mut base: i128, exp: u64, modulus: i128) -> i128 {
    let mut result: i128 = 1;
    base = mod_py_i128(base, modulus);
    let mut exp_val = exp;
    while exp_val > 0 {
        if (exp_val & 1) != 0 {
            result = mod_py_i128(result * base, modulus);
        }
        exp_val >>= 1;
        if exp_val > 0 {
            base = mod_py_i128(base * base, modulus);
        }
    }
    mod_py_i128(result, modulus)
}

fn egcd_i128(a: i128, b: i128) -> (i128, i128, i128) {
    if b == 0 {
        return (a, 1, 0);
    }
    let (g, x, y) = egcd_i128(b, a % b);
    (g, y, x - (a / b) * y)
}

fn mod_inverse_i128(_py: &PyToken<'_>, value: i128, modulus: i128) -> Option<i128> {
    let (g, x, _) = egcd_i128(value, modulus);
    if g == 1 || g == -1 {
        Some(mod_py_i128(x, modulus))
    } else {
        None
    }
}

fn egcd_bigint(a: BigInt, b: BigInt) -> (BigInt, BigInt, BigInt) {
    if b.is_zero() {
        return (a, BigInt::from(1), BigInt::from(0));
    }
    let (q, r) = a.div_mod_floor(&b);
    let (g, x, y) = egcd_bigint(b, r);
    (g, y.clone(), x - q * y)
}

fn mod_inverse_bigint(value: BigInt, modulus: &BigInt) -> Option<BigInt> {
    let (g, x, _) = egcd_bigint(value, modulus.clone());
    if g == BigInt::from(1) || g == BigInt::from(-1) {
        Some(x.mod_floor(modulus))
    } else {
        None
    }
}

/// A raw power slot pins only its actual native callable. Python slots share
/// one dispatcher identity and resolve their descriptors at invocation time.
struct PowerSlot<'a, 'py> {
    py: &'a PyToken<'py>,
    native: Option<(u64, u64)>, // executable identity, owned descriptor
}
impl PartialEq for PowerSlot<'_, '_> {
    fn eq(&self, other: &Self) -> bool {
        self.native.map(|slot| slot.0) == other.native.map(|slot| slot.0)
    }
}
impl Eq for PowerSlot<'_, '_> {}
impl Drop for PowerSlot<'_, '_> {
    fn drop(&mut self) {
        if let Some((_, callable)) = self.native {
            dec_ref_bits(self.py, callable);
        }
    }
}

unsafe fn power_slot<'a, 'py>(
    py: &'a PyToken<'py>,
    value: u64,
    forward: u64,
    reflected: u64,
) -> Result<Option<PowerSlot<'a, 'py>>, u64> {
    unsafe {
        let class = type_of_bits(py, value);
        let Some(class_ptr) = obj_from_bits(class).as_ptr() else {
            return Ok(None);
        };
        inc_ref_bits(py, class);
        let left = match class_attr_lookup_raw_mro(py, class_ptr, forward) {
            Ok(left) => left,
            Err(()) => {
                dec_ref_bits(py, class);
                return Err(MoltObject::none().bits());
            }
        };
        if let Some(left) = left {
            inc_ref_bits(py, left);
        }
        let right = match class_attr_lookup_raw_mro(py, class_ptr, reflected) {
            Ok(right) => right,
            Err(()) => {
                dec_ref_bits(py, class);
                if let Some(left) = left {
                    dec_ref_bits(py, left);
                }
                return Err(MoltObject::none().bits());
            }
        };
        let native = match (left, right) {
            (Some(left), Some(right)) => {
                let left_owner =
                    crate::cpython_abi_hooks::builtin_slot_owner(py, left, b"__pow__", false);
                let right_owner =
                    crate::cpython_abi_hooks::builtin_slot_owner(py, right, b"__rpow__", false);
                left_owner
                    .filter(|&owner| Some(owner) == right_owner && issubclass_bits(class, owner))
                    .map(|_| (function_fn_ptr(obj_from_bits(left).as_ptr().unwrap()), left))
            }
            _ => None,
        };
        dec_ref_bits(py, class);
        if native.is_none()
            && let Some(left) = left
        {
            dec_ref_bits(py, left);
        }
        if left.is_some() || right.is_some() {
            Ok(Some(PowerSlot { py, native }))
        } else {
            Ok(None)
        }
    }
}

/// Normal and in-place C/API/source power share the raw-slot state machine.
/// Exact builtin arithmetic stays on the existing allocation-free dispatch
/// path. Only Python wrappers interpret the semantic target's ternary rule.
pub(crate) fn number_power(a: u64, b: u64, modulus: u64, inplace: bool) -> u64 {
    crate::with_gil_entry_nopanic!(py, {
        unsafe {
            if inplace {
                let name = crate::NameId::DunderIpow.bits(py);
                if let Some(result) = call_inplace_dunder(py, a, b, name) {
                    return result;
                }
            }
            let symbol = if inplace { "**=" } else { "** or pow()" };
            if [a, b, modulus]
                .into_iter()
                .all(|value| builtin_operand(py, obj_from_bits(value)))
            {
                if obj_from_bits(modulus).is_none() {
                    return pow_impl(py, a, b, symbol);
                }
                if [a, b, modulus].into_iter().all(|value| {
                    crate::builtins::numbers::index_integral_payload_bits(value).is_some()
                }) {
                    return modular_power_impl(py, a, b, modulus);
                }
            }
            let forward = crate::NameId::DunderPow.bits(py);
            let reflected = crate::NameId::DunderRpow.bits(py);
            let left = match power_slot(py, a, forward, reflected) {
                Ok(slot) => slot,
                Err(result) => return result,
            };
            let left_type = type_of_bits(py, a);
            let right_type = type_of_bits(py, b);
            let right = if left_type == right_type {
                None
            } else {
                match power_slot(py, b, forward, reflected) {
                    Ok(slot) => slot,
                    Err(result) => return result,
                }
            };
            molt_cpython_abi::api::abstract_number::ternary_slot_dispatch(
                left,
                right,
                left_type != right_type && issubclass_bits(right_type, left_type),
                || power_slot(py, modulus, forward, reflected),
                |slot| {
                    if let Some((_, callable)) = slot.native {
                        // power_slot admitted an immutable declaring builtin's
                        // raw slot, not a Python descriptor receiver. Reuse the
                        // canonical already-bound native/WASM ABI invocation.
                        let result = call_function_obj_bound_vec(py, callable, &[a, b, modulus]);
                        if exception_pending(py) {
                            dec_ref_bits(py, result);
                            Some(MoltObject::none().bits())
                        } else if is_not_implemented_bits(py, result) {
                            dec_ref_bits(py, result);
                            None
                        } else {
                            Some(result)
                        }
                    } else {
                        let left = match power_slot(py, a, forward, reflected) {
                            Ok(slot) => slot,
                            Err(result) => return Some(result),
                        };
                        let right = match power_slot(py, b, forward, reflected) {
                            Ok(slot) => slot,
                            Err(result) => return Some(result),
                        };
                        let left_dispatches = left.is_some_and(|slot| slot.native.is_none());
                        let right_dispatches = right.is_some_and(|slot| slot.native.is_none())
                            && (obj_from_bits(modulus).is_none()
                                || runtime_target_at_least(py, 3, 14));
                        super::ops::call_numeric_dunder_sides(
                            py,
                            a,
                            b,
                            forward,
                            reflected,
                            (!obj_from_bits(modulus).is_none()).then_some(modulus),
                            [left_dispatches, right_dispatches],
                        )
                    }
                },
            )
            .unwrap_or_else(|| {
                if obj_from_bits(modulus).is_none() {
                    binary_type_error(py, obj_from_bits(a), obj_from_bits(b), symbol)
                } else {
                    let message = format!(
                        "unsupported operand type(s) for pow(): '{}', '{}', '{}'",
                        type_name(py, obj_from_bits(a)),
                        type_name(py, obj_from_bits(b)),
                        type_name(py, obj_from_bits(modulus))
                    );
                    raise_exception(py, BuiltinExc::TypeError, &message)
                }
            })
        }
    })
}

pub(crate) fn molt_pow_attached_body(_py: &crate::PyToken<'_>, a: u64, b: u64) -> u64 {
    number_power(a, b, MoltObject::none().bits(), false)
}

/// Power / `**` core. `err_op` selects the terminal TypeError symbol (`**` vs
/// `**=`); complex / numeric / dunder outcomes are spelling-independent.
fn pow_impl(_py: &PyToken<'_>, a: u64, b: u64, err_op: &str) -> u64 {
    {
        let lhs = obj_from_bits(a);
        let rhs = obj_from_bits(b);
        if let Some(result) = numeric_subtype_binary_result(
            _py,
            lhs,
            rhs,
            crate::NameId::DunderPow,
            crate::NameId::DunderRpow,
            err_op,
        ) {
            return result;
        }
        if (complex_ptr_from_bits(a).is_some() || complex_ptr_from_bits(b).is_some())
            && builtin_operand(_py, lhs)
            && builtin_operand(_py, rhs)
            && let Some(result) = complex_power_payload(_py, lhs, rhs, MoltObject::none().bits())
        {
            return result;
        }
        // Integer-only projections exclude every float storage representation.
        if let (Some(li), Some(ri)) = (
            index_i64_integral_bits(lhs.bits()),
            index_i64_integral_bits(rhs.bits()),
        ) {
            if ri >= 0 {
                if let Some(res) = pow_i64_checked(li, ri) {
                    return int_bits_from_i64(_py, res);
                }
                let Some(res) =
                    integer_pow_nonnegative(&BigInt::from(li), &BigUint::from(ri as u64))
                else {
                    return raise_exception::<_>(
                        _py,
                        BuiltinExc::OverflowError,
                        "exponent too large",
                    );
                };
                if let Some(i) = bigint_to_inline(&res) {
                    return MoltObject::from_int(i).bits();
                }
                return bigint_bits(_py, res);
            }
            let lf = li as f64;
            let rf = ri as f64;
            if lf == 0.0 && rf < 0.0 {
                return raise_numeric_error(_py, NumericErrorContext::NegativePower);
            }
            let out = lf.powf(rf);
            if out.is_infinite() && lf.is_finite() && rf.is_finite() {
                return raise_exception::<_>(_py, BuiltinExc::OverflowError, "math range error");
            }
            return float_result_bits(_py, out);
        }
        if let (Some(l_big), Some(r_big)) = (
            crate::builtins::numbers::index_bigint_integral_bits(lhs.bits()),
            crate::builtins::numbers::index_bigint_integral_bits(rhs.bits()),
        ) {
            if !r_big.is_negative() {
                let Some(res) = integer_pow_nonnegative(&l_big, r_big.magnitude()) else {
                    return raise_exception::<_>(
                        _py,
                        BuiltinExc::OverflowError,
                        "exponent too large",
                    );
                };
                return int_bits_from_bigint(_py, res);
            }
            let (Some(lf), Some(rf)) = (
                crate::builtins::numbers::checked_integer_double(&l_big),
                crate::builtins::numbers::checked_integer_double(&r_big),
            ) else {
                return raise_exception::<_>(
                    _py,
                    BuiltinExc::OverflowError,
                    "int too large to convert to float",
                );
            };
            if lf == 0.0 && rf < 0.0 {
                return raise_numeric_error(_py, NumericErrorContext::NegativePower);
            }
            return float_result_bits(_py, lf.powf(rf));
        }
        if let Some((lf, rf)) = match float_pair_from_obj(_py, lhs, rhs) {
            Ok(pair) => pair,
            Err(()) => return MoltObject::none().bits(),
        } {
            if lf == 0.0 && rf < 0.0 {
                return raise_numeric_error(_py, NumericErrorContext::NegativePower);
            }
            if lf < 0.0 && rf.is_finite() && rf.fract() != 0.0 {
                let base = ComplexParts { re: lf, im: 0.0 };
                let exp = ComplexParts { re: rf, im: 0.0 };
                if let Ok(out) = complex_pow(base, exp) {
                    return complex_bits(_py, out.re, out.im);
                }
            }
            let out = lf.powf(rf);
            if out.is_infinite() && lf.is_finite() && rf.is_finite() {
                return raise_exception::<_>(_py, BuiltinExc::OverflowError, "math range error");
            }
            return float_result_bits(_py, out);
        }
        unsafe {
            let pow_name_bits = crate::NameId::DunderPow.bits(_py);
            let rpow_name_bits = crate::NameId::DunderRpow.bits(_py);
            if let Some(res_bits) = call_binary_dunder(_py, a, b, pow_name_bits, rpow_name_bits) {
                return res_bits;
            }
        }
        binary_type_error(_py, lhs, rhs, err_op)
    }
}

pub(crate) fn molt_inplace_pow_attached_body(_py: &crate::PyToken<'_>, a: u64, b: u64) -> u64 {
    number_power(a, b, MoltObject::none().bits(), true)
}

pub(crate) fn molt_pow_mod_attached_body(_py: &crate::PyToken<'_>, a: u64, b: u64, m: u64) -> u64 {
    number_power(a, b, m, false)
}

fn modular_power_impl(_py: &PyToken<'_>, a: u64, b: u64, m: u64) -> u64 {
    let lhs = obj_from_bits(a);
    let rhs = obj_from_bits(b);
    let mod_obj = obj_from_bits(m);
    if let (Some(li), Some(ri), Some(mi)) = (
        index_i64_integral_bits(lhs.bits()),
        index_i64_integral_bits(rhs.bits()),
        index_i64_integral_bits(mod_obj.bits()),
    ) {
        let (base, exp, modulus) = (li as i128, ri, mi as i128);
        if modulus == 0 {
            return raise_numeric_error(_py, NumericErrorContext::ModularPowerZero);
        }
        let result = if exp < 0 {
            let mod_abs = modulus.abs();
            let base_mod = mod_py_i128(base, mod_abs);
            let Some(inv) = mod_inverse_i128(_py, base_mod, mod_abs) else {
                return raise_exception::<_>(
                    _py,
                    BuiltinExc::ValueError,
                    "base is not invertible for the given modulus",
                );
            };
            let inv_mod = mod_py_i128(inv, modulus);
            mod_pow_i128(_py, inv_mod, exp.unsigned_abs(), modulus)
        } else {
            mod_pow_i128(_py, base, exp as u64, modulus)
        };
        return int_bits_from_i128(_py, result);
    }
    if let (Some(base), Some(exp), Some(modulus)) = (
        crate::builtins::numbers::index_bigint_integral_bits(lhs.bits()),
        crate::builtins::numbers::index_bigint_integral_bits(rhs.bits()),
        crate::builtins::numbers::index_bigint_integral_bits(mod_obj.bits()),
    ) {
        if modulus.is_zero() {
            return raise_numeric_error(_py, NumericErrorContext::ModularPowerZero);
        }
        let result = if exp.is_negative() {
            let mod_abs = modulus.abs();
            let base_mod = base.mod_floor(&mod_abs);
            let Some(inv) = mod_inverse_bigint(base_mod, &mod_abs) else {
                return raise_exception::<_>(
                    _py,
                    BuiltinExc::ValueError,
                    "base is not invertible for the given modulus",
                );
            };
            inv.modpow(&(-exp), &modulus)
        } else {
            base.modpow(&exp, &modulus)
        };
        if let Some(i) = bigint_to_inline(&result) {
            return MoltObject::from_int(i).bits();
        }
        return bigint_bits(_py, result);
    }
    raise_exception::<_>(
        _py,
        BuiltinExc::TypeError,
        "pow() 3rd argument not allowed unless all arguments are integers",
    )
}

pub(crate) fn molt_round_attached_body(
    _py: &crate::PyToken<'_>,
    val_bits: u64,
    ndigits_bits: u64,
    has_ndigits_bits: u64,
) -> u64 {
    crate::with_attached_entry_nopanic!(_py, py, {
        let supplied = to_i64(obj_from_bits(has_ndigits_bits)).unwrap_or(0) != 0;
        rounding::round(py, val_bits, ndigits_bits, supplied)
    })
}

pub(crate) fn molt_trunc_attached_body(_py: &crate::PyToken<'_>, val_bits: u64) -> u64 {
    crate::with_attached_entry_nopanic!(_py, _py, {
        let val = obj_from_bits(val_bits);
        // A bare heap BigInt is already an exact int; return it unchanged
        // (retaining the owned alias) BEFORE the `to_i64` fast path so a
        // fit-i64 BigInt whose magnitude exceeds the 47-bit inline window is
        // not re-boxed through the truncating inline `from_int`.
        if bigint_ptr_from_bits(val_bits).is_some() {
            inc_ref_bits(_py, val_bits);
            return val_bits;
        }
        if let Some(i) = index_i64_integral_bits(val.bits()) {
            // Full-range boxing — never inline-only `from_int`, which would
            // silently truncate exact-integer floats or i64 magnitudes
            // >= 2**46 (mod 2**47).
            return int_bits_from_i64(_py, i);
        }
        if let Some(f) = to_f64(val) {
            if f.is_nan() {
                return raise_exception::<_>(
                    _py,
                    BuiltinExc::ValueError,
                    "cannot convert float NaN to integer",
                );
            }
            if f.is_infinite() {
                return raise_exception::<_>(
                    _py,
                    BuiltinExc::OverflowError,
                    "cannot convert float infinity to integer",
                );
            }
            let big = bigint_from_f64_trunc(f);
            if let Some(i) = bigint_to_inline(&big) {
                return MoltObject::from_int(i).bits();
            }
            return bigint_bits(_py, big);
        }
        if let Some(ptr) = maybe_ptr_from_bits(val_bits) {
            unsafe {
                let trunc_name_bits = crate::NameId::DunderTrunc.bits(_py);
                if let Some(call_bits) =
                    match attr_lookup_ptr(_py, ptr, trunc_name_bits).into_result() {
                        Ok(value) => value,
                        Err(()) => return MoltObject::none().bits(),
                    }
                {
                    let res_bits = call_callable0(_py, call_bits);
                    dec_ref_bits(_py, call_bits);
                    return res_bits;
                }
            }
        }
        raise_exception::<_>(_py, BuiltinExc::TypeError, "trunc() expects a real number")
    })
}

mod set_like;
pub(super) use set_like::{
    set_like_copy_bits, set_like_difference, set_like_intersection, set_like_ptr_from_bits,
    set_like_result_type_id, set_like_symdiff, set_like_union,
};
pub(super) fn binary_type_error(
    _py: &PyToken<'_>,
    lhs: MoltObject,
    rhs: MoltObject,
    op: &str,
) -> u64 {
    let msg = format!(
        "unsupported operand type(s) for {op}: '{}' and '{}'",
        type_name(_py, lhs),
        type_name(_py, rhs)
    );
    raise_exception::<_>(_py, BuiltinExc::TypeError, &msg)
}

fn is_union_operand(_py: &PyToken<'_>, obj: MoltObject) -> bool {
    if obj.is_none() {
        return true;
    }
    let Some(ptr) = obj.as_ptr() else {
        return false;
    };
    unsafe {
        matches!(
            object_type_id(ptr),
            TYPE_ID_TYPE | TYPE_ID_GENERIC_ALIAS | TYPE_ID_UNION
        ) || crate::builtins::types::sentinel::is_sentinel(ptr)
    }
}

pub(crate) fn union_slot_result(py: &PyToken<'_>, lhs: u64, rhs: u64) -> u64 {
    let lhs = obj_from_bits(lhs);
    let rhs = obj_from_bits(rhs);
    if is_union_operand(py, lhs) && is_union_operand(py, rhs) {
        build_union_type(py, lhs, rhs)
    } else {
        not_implemented_bits(py)
    }
}

fn build_union_type(py: &PyToken<'_>, lhs: MoltObject, rhs: MoltObject) -> u64 {
    use crate::object::ops_compare::{CompareBoolOutcome, compare_object_eq_bool};
    use crate::object::seq_access::pin_tuple;

    // Published union tuples are immutable. Retain their storage through all
    // alias callbacks without allocating snapshots or pinning every argument.
    let normalize = |obj: MoltObject| {
        if obj.is_none() {
            builtin_classes(py).none_type
        } else {
            obj.bits()
        }
    };
    let left = normalize(lhs);
    let right = normalize(rhs);
    let arguments = |bits| unsafe {
        let ptr = obj_from_bits(bits).as_ptr()?;
        if object_type_id(ptr) != TYPE_ID_UNION {
            return None;
        }
        pin_tuple(py, obj_from_bits(union_type_args_bits(ptr)).as_ptr()?)
    };
    let left_owner = arguments(left);
    let right_owner = arguments(right);
    let left_args = left_owner.as_deref().unwrap_or(std::slice::from_ref(&left));
    let right_args = right_owner
        .as_deref()
        .unwrap_or(std::slice::from_ref(&right));
    let Some(capacity) = left_args.len().checked_add(right_args.len()) else {
        return {
            crate::record_memory_error_without_allocation(py);
            crate::builtins::exceptions::ExceptionSentinel::exception_sentinel()
        };
    };
    let mut merged: Option<crate::object::backing::TrackedVecOwner<u64>> = None;
    for &candidate in right_args {
        let mut duplicate = false;
        for &existing in left_args {
            if existing == candidate {
                duplicate = true;
                break;
            }
            // CPython's union merge uses identity for types and rich equality
            // only for two GenericAlias operands; metaclass __eq__ is irrelevant.
            let both_aliases = [existing, candidate].into_iter().all(|bits| {
                obj_from_bits(bits)
                    .as_ptr()
                    .is_some_and(|ptr| unsafe { object_type_id(ptr) == TYPE_ID_GENERIC_ALIAS })
            });
            if both_aliases {
                match compare_object_eq_bool(py, obj_from_bits(existing), obj_from_bits(candidate))
                {
                    CompareBoolOutcome::True => {
                        duplicate = true;
                        break;
                    }
                    CompareBoolOutcome::False => {}
                    CompareBoolOutcome::Error | CompareBoolOutcome::NotComparable => {
                        return MoltObject::none().bits();
                    }
                }
            }
        }
        if duplicate {
            continue;
        }
        if merged.is_none() {
            let Some(ptr) = crate::object::backing::tracked_vec_box_from_slice(left_args, capacity)
            else {
                return {
                    crate::record_memory_error_without_allocation(py);
                    crate::builtins::exceptions::ExceptionSentinel::exception_sentinel()
                };
            };
            merged = Some(unsafe { crate::object::backing::tracked_vec_box_from_raw(ptr) });
        }
        merged
            .as_mut()
            .expect("initialized union arguments")
            .push(candidate);
    }
    let Some(merged) = merged else {
        // Every right argument is already on the left. Through 3.13 the left
        // operand is the result; from 3.14 a union operand always yields a
        // new union object over a new argument tuple, while a single type
        // still yields itself.
        if left_owner.is_none() || !crate::object::ops_sys::runtime_target_at_least(py, 3, 14) {
            inc_ref_bits(py, left);
            return left;
        }
        let tuple_ptr = alloc_tuple(py, left_args);
        if tuple_ptr.is_null() {
            return MoltObject::none().bits();
        }
        let args_bits = MoltObject::from_ptr(tuple_ptr).bits();
        let union_ptr = alloc_union_type(py, args_bits);
        dec_ref_bits(py, args_bits);
        if union_ptr.is_null() {
            return MoltObject::none().bits();
        }
        return MoltObject::from_ptr(union_ptr).bits();
    };
    let tuple_ptr = alloc_tuple(py, merged.as_slice());
    if tuple_ptr.is_null() {
        return MoltObject::none().bits();
    }
    let args_bits = MoltObject::from_ptr(tuple_ptr).bits();
    let union_ptr = alloc_union_type(py, args_bits);
    dec_ref_bits(py, args_bits);
    if union_ptr.is_null() {
        return MoltObject::none().bits();
    }
    MoltObject::from_ptr(union_ptr).bits()
}

pub(crate) fn molt_bit_or_attached_body(_py: &crate::PyToken<'_>, a: u64, b: u64) -> u64 {
    crate::with_attached_entry_nopanic!(_py, _py, { bit_or_impl(_py, a, b, "|") })
}

/// `err_op` selects the terminal TypeError symbol (`|` or `|=`).
fn bit_or_impl(_py: &PyToken<'_>, a: u64, b: u64, err_op: &str) -> u64 {
    let lhs = obj_from_bits(a);
    let rhs = obj_from_bits(b);
    if let Some(result) = numeric_subtype_binary_result(
        _py,
        lhs,
        rhs,
        crate::NameId::DunderOr,
        crate::NameId::DunderRor,
        err_op,
    ) {
        return result;
    }
    // Integer-only projections exclude every float storage representation.
    if let (Some(li), Some(ri)) = (
        index_i64_integral_bits(lhs.bits()),
        index_i64_integral_bits(rhs.bits()),
    ) {
        if lhs.is_bool() && rhs.is_bool() {
            return MoltObject::from_bool((li != 0) | (ri != 0)).bits();
        }
        let res = li | ri;
        if inline_int_from_i128(res as i128).is_some() {
            return int_bits_from_i64(_py, res);
        }
        return bigint_bits(_py, BigInt::from(li) | BigInt::from(ri));
    }
    if let (Some(l_big), Some(r_big)) = (
        crate::builtins::numbers::index_bigint_integral_bits(lhs.bits()),
        crate::builtins::numbers::index_bigint_integral_bits(rhs.bits()),
    ) {
        let res = l_big | r_big;
        if let Some(i) = bigint_to_inline(&res) {
            return MoltObject::from_int(i).bits();
        }
        return bigint_bits(_py, res);
    }
    if is_union_operand(_py, lhs) && is_union_operand(_py, rhs) {
        let metatype = builtin_classes(_py).type_obj;
        let custom_type_operand = |operand: MoltObject| {
            operand.as_ptr().is_some_and(|ptr| unsafe {
                object_type_id(ptr) == TYPE_ID_TYPE && object_class_bits(ptr) != metatype
            })
        };
        if custom_type_operand(lhs) || custom_type_operand(rhs) {
            let forward = crate::NameId::DunderOr.bits(_py);
            let reflected = crate::NameId::DunderRor.bits(_py);
            if let Some(result) = unsafe { call_binary_dunder(_py, a, b, forward, reflected) } {
                return result;
            }
        }
        return build_union_type(_py, lhs, rhs);
    }
    if let (Some(lp), Some(rp)) = (lhs.as_ptr(), rhs.as_ptr()) {
        unsafe {
            let ltype = object_type_id(lp);
            let rtype = object_type_id(rp);
            if is_set_like_type(ltype)
                && is_set_like_type(rtype)
                && builtin_operand(_py, lhs)
                && builtin_operand(_py, rhs)
            {
                return set_like_union(_py, lp, rp, set_like_result_type_id(ltype));
            }
            if (is_set_view_type(ltype) || is_set_view_type(rtype))
                && builtin_operand(_py, lhs)
                && builtin_operand(_py, rhs)
            {
                return native_slots::view_or_slot(_py.attached_context(), a, b);
            }
            if ltype == TYPE_ID_DICT && rtype == TYPE_ID_DICT {
                let builtins = builtin_classes(_py);
                let lhs_class = object_class_bits(lp);
                let rhs_class = object_class_bits(rp);
                let lhs_exact = lhs_class == 0 || lhs_class == builtins.dict;
                let rhs_exact = rhs_class == 0 || rhs_class == builtins.dict;
                if !lhs_exact || !rhs_exact {
                    // Dict subclasses must dispatch through dunder resolution.
                    // Skip the dict fast-path so __or__/__ror__ can run.
                    // (Exact dict stays on the optimized union path.)
                } else {
                    return native_slots::dict_binary_exact(_py, a, b);
                }
            }
        }
    }
    unsafe {
        let or_name_bits = crate::NameId::DunderOr.bits(_py);
        let ror_name_bits = crate::NameId::DunderRor.bits(_py);
        if let Some(res_bits) = call_binary_dunder(_py, a, b, or_name_bits, ror_name_bits) {
            return res_bits;
        }
    }
    binary_type_error(_py, lhs, rhs, err_op)
}

pub(crate) fn molt_inplace_bit_or_attached_body(_py: &crate::PyToken<'_>, a: u64, b: u64) -> u64 {
    crate::with_attached_entry_nopanic!(_py, _py, {
        let lhs = obj_from_bits(a);
        if let Some(ptr) = lhs.as_ptr() {
            unsafe {
                if object_type_id(ptr) == TYPE_ID_SET
                    && crate::object::iterable::builtin_receiver(_py, ptr)
                {
                    let result = native_slots::set_ior_slot(_py.attached_context(), a, b);
                    if exception_pending(_py) || !is_not_implemented_bits(_py, result) {
                        return result;
                    }
                    dec_ref_bits(_py, result);
                    return bit_or_impl(_py, a, b, "|=");
                }
            }
        }
        if let Some(ptr) = lhs.as_ptr() {
            unsafe {
                if object_type_id(ptr) == TYPE_ID_DICT {
                    let builtins = builtin_classes(_py);
                    let class_bits = object_class_bits(ptr);
                    let exact_dict = class_bits == 0 || class_bits == builtins.dict;
                    if exact_dict {
                        return native_slots::dict_ior_slot(_py.attached_context(), a, b);
                    }
                }
            }
        }
        unsafe {
            let ior_name_bits = crate::NameId::DunderIor.bits(_py);
            if let Some(res_bits) = call_inplace_dunder(_py, a, b, ior_name_bits) {
                return res_bits;
            }
        }
        bit_or_impl(_py, a, b, "|=")
    })
}

pub(crate) fn molt_bit_and_attached_body(_py: &crate::PyToken<'_>, a: u64, b: u64) -> u64 {
    crate::with_attached_entry_nopanic!(_py, _py, { bit_and_impl(_py, a, b, "&") })
}

/// `err_op` selects the terminal TypeError symbol (`&` or `&=`).
fn bit_and_impl(_py: &PyToken<'_>, a: u64, b: u64, err_op: &str) -> u64 {
    let lhs = obj_from_bits(a);
    let rhs = obj_from_bits(b);
    if let Some(result) = numeric_subtype_binary_result(
        _py,
        lhs,
        rhs,
        crate::NameId::DunderAnd,
        crate::NameId::DunderRand,
        err_op,
    ) {
        return result;
    }
    // Integer-only projections exclude every float storage representation.
    if let (Some(li), Some(ri)) = (
        index_i64_integral_bits(lhs.bits()),
        index_i64_integral_bits(rhs.bits()),
    ) {
        if lhs.is_bool() && rhs.is_bool() {
            return MoltObject::from_bool((li != 0) & (ri != 0)).bits();
        }
        let res = li & ri;
        if inline_int_from_i128(res as i128).is_some() {
            return int_bits_from_i64(_py, res);
        }
        return bigint_bits(_py, BigInt::from(li) & BigInt::from(ri));
    }
    if let (Some(l_big), Some(r_big)) = (
        crate::builtins::numbers::index_bigint_integral_bits(lhs.bits()),
        crate::builtins::numbers::index_bigint_integral_bits(rhs.bits()),
    ) {
        let res = l_big & r_big;
        if let Some(i) = bigint_to_inline(&res) {
            return MoltObject::from_int(i).bits();
        }
        return bigint_bits(_py, res);
    }
    if let (Some(lp), Some(rp)) = (lhs.as_ptr(), rhs.as_ptr()) {
        unsafe {
            let ltype = object_type_id(lp);
            let rtype = object_type_id(rp);
            if is_set_like_type(ltype)
                && is_set_like_type(rtype)
                && builtin_operand(_py, lhs)
                && builtin_operand(_py, rhs)
            {
                return set_like_intersection(_py, lp, rp, set_like_result_type_id(ltype));
            }
            if (is_set_view_type(ltype) || is_set_view_type(rtype))
                && builtin_operand(_py, lhs)
                && builtin_operand(_py, rhs)
            {
                return native_slots::view_and_slot(_py.attached_context(), a, b);
            }
        }
    }
    unsafe {
        let and_name_bits = crate::NameId::DunderAnd.bits(_py);
        let rand_name_bits = crate::NameId::DunderRand.bits(_py);
        if let Some(res_bits) = call_binary_dunder(_py, a, b, and_name_bits, rand_name_bits) {
            return res_bits;
        }
    }
    binary_type_error(_py, lhs, rhs, err_op)
}

pub(crate) fn molt_inplace_bit_and_attached_body(_py: &crate::PyToken<'_>, a: u64, b: u64) -> u64 {
    crate::with_attached_entry_nopanic!(_py, _py, {
        let lhs = obj_from_bits(a);
        if let Some(ptr) = lhs.as_ptr() {
            unsafe {
                if object_type_id(ptr) == TYPE_ID_SET
                    && crate::object::iterable::builtin_receiver(_py, ptr)
                {
                    let result = native_slots::set_iand_slot(_py.attached_context(), a, b);
                    if exception_pending(_py) || !is_not_implemented_bits(_py, result) {
                        return result;
                    }
                    dec_ref_bits(_py, result);
                    return bit_and_impl(_py, a, b, "&=");
                }
            }
        }
        unsafe {
            let iand_name_bits = crate::NameId::DunderIand.bits(_py);
            if let Some(res_bits) = call_inplace_dunder(_py, a, b, iand_name_bits) {
                return res_bits;
            }
        }
        bit_and_impl(_py, a, b, "&=")
    })
}

pub(crate) fn molt_bit_xor_attached_body(_py: &crate::PyToken<'_>, a: u64, b: u64) -> u64 {
    crate::with_attached_entry_nopanic!(_py, _py, { bit_xor_impl(_py, a, b, "^") })
}

/// `err_op` selects the terminal TypeError symbol (`^` or `^=`).
fn bit_xor_impl(_py: &PyToken<'_>, a: u64, b: u64, err_op: &str) -> u64 {
    let lhs = obj_from_bits(a);
    let rhs = obj_from_bits(b);
    if let Some(result) = numeric_subtype_binary_result(
        _py,
        lhs,
        rhs,
        crate::NameId::DunderXor,
        crate::NameId::DunderRxor,
        err_op,
    ) {
        return result;
    }
    // Integer-only projections exclude every float storage representation.
    if let (Some(li), Some(ri)) = (
        index_i64_integral_bits(lhs.bits()),
        index_i64_integral_bits(rhs.bits()),
    ) {
        if lhs.is_bool() && rhs.is_bool() {
            return MoltObject::from_bool((li != 0) ^ (ri != 0)).bits();
        }
        let res = li ^ ri;
        if inline_int_from_i128(res as i128).is_some() {
            return int_bits_from_i64(_py, res);
        }
        return bigint_bits(_py, BigInt::from(li) ^ BigInt::from(ri));
    }
    if let (Some(l_big), Some(r_big)) = (
        crate::builtins::numbers::index_bigint_integral_bits(lhs.bits()),
        crate::builtins::numbers::index_bigint_integral_bits(rhs.bits()),
    ) {
        let res = l_big ^ r_big;
        if let Some(i) = bigint_to_inline(&res) {
            return MoltObject::from_int(i).bits();
        }
        return bigint_bits(_py, res);
    }
    if let (Some(lp), Some(rp)) = (lhs.as_ptr(), rhs.as_ptr()) {
        unsafe {
            let ltype = object_type_id(lp);
            let rtype = object_type_id(rp);
            if is_set_like_type(ltype)
                && is_set_like_type(rtype)
                && builtin_operand(_py, lhs)
                && builtin_operand(_py, rhs)
            {
                return set_like_symdiff(_py, lp, rp, set_like_result_type_id(ltype));
            }
            if (is_set_view_type(ltype) || is_set_view_type(rtype))
                && builtin_operand(_py, lhs)
                && builtin_operand(_py, rhs)
            {
                return native_slots::view_xor_slot(_py.attached_context(), a, b);
            }
        }
    }
    unsafe {
        let xor_name_bits = crate::NameId::DunderXor.bits(_py);
        let rxor_name_bits = crate::NameId::DunderRxor.bits(_py);
        if let Some(res_bits) = call_binary_dunder(_py, a, b, xor_name_bits, rxor_name_bits) {
            return res_bits;
        }
    }
    binary_type_error(_py, lhs, rhs, err_op)
}

pub(crate) fn molt_invert_attached_body(_py: &crate::PyToken<'_>, val: u64) -> u64 {
    crate::with_attached_entry_nopanic!(_py, _py, {
        let obj = obj_from_bits(val);
        if let Some(result) = unary_subtype_result(_py, obj, crate::NameId::DunderInvert) {
            return result;
        }
        // Python 3.12+ DeprecationWarning for ~bool.
        // Constant bools (~True/~False) are handled at compile time by
        // _prescan_compile_warnings. Variable-typed ~x is caught here
        // at runtime.
        if obj.is_bool() {
            let msg = concat!(
                "Bitwise inversion '~' on bool is deprecated and will be ",
                "removed in Python 3.16. This returns the bitwise inversion ",
                "of the underlying int object and is usually not what you ",
                "expect from negating a bool. Use the 'not' operator for ",
                "boolean negation or ~int(x) if you really want the bitwise ",
                "inversion of the underlying int."
            );
            if !crate::builtins::warnings_ext::emit_deprecation_warning(_py, msg) {
                return MoltObject::none().bits();
            }
        }
        if let Some(i) = index_i64_integral_bits(obj.bits()) {
            let res = -(i as i128) - 1;
            return int_bits_from_i128(_py, res);
        }
        if let Some(big) = crate::builtins::numbers::index_bigint_integral_bits(obj.bits()) {
            let res = -big - BigInt::from(1);
            if let Some(i) = bigint_to_inline(&res) {
                return MoltObject::from_int(i).bits();
            }
            return bigint_bits(_py, res);
        }
        if let Some(ptr) = maybe_ptr_from_bits(val)
            && let Some(name_bits) = crate::NameId::DunderInvert.owned_bits(_py)
        {
            unsafe {
                let call_bits = attr_lookup_ptr(_py, ptr, name_bits).into_result();
                dec_ref_bits(_py, name_bits);
                let call_bits = match call_bits {
                    Ok(value) => value,
                    Err(()) => return MoltObject::none().bits(),
                };
                if let Some(call_bits) = call_bits {
                    let res_bits = call_callable0(_py, call_bits);
                    dec_ref_bits(_py, call_bits);
                    return res_bits;
                }
            }
        }
        let msg = format!("bad operand type for unary ~: '{}'", type_name(_py, obj));
        raise_exception::<_>(_py, BuiltinExc::TypeError, &msg)
    })
}

/// Resolve a subtype's unary protocol before any physical numeric projection.
/// A missing inherited slot still permits the base numeric payload operation.
pub(super) fn unary_subtype_result(
    py: &PyToken<'_>,
    value: MoltObject,
    name: crate::NameId,
) -> Option<u64> {
    if builtin_operand(py, value) {
        return None;
    }
    match unsafe {
        crate::builtins::attr::lookup_special_method(py, value.bits(), name).into_result()
    } {
        Ok(Some(method)) => {
            let result = unsafe { call_callable0(py, method) };
            dec_ref_bits(py, method);
            Some(result)
        }
        Ok(None) => None,
        Err(()) => Some(MoltObject::none().bits()),
    }
}

pub(crate) fn molt_neg_attached_body(_py: &crate::PyToken<'_>, val: u64) -> u64 {
    crate::with_attached_entry_nopanic!(_py, _py, {
        let obj = obj_from_bits(val);
        if let Some(result) = unary_subtype_result(_py, obj, crate::NameId::DunderNeg) {
            return result;
        }
        // Float identity and signed zero survive integral-carrier recovery.
        if let Some(f) = as_float_extended(obj) {
            return float_result_bits(_py, -f);
        }
        if let Some(i) = index_i64_integral_bits(obj.bits()) {
            return int_bits_from_i128(_py, -(i as i128));
        }
        if let Some(big) = crate::builtins::numbers::index_bigint_integral_bits(obj.bits()) {
            return int_bits_from_bigint(_py, -big);
        }
        if let Some(ptr) = complex_ptr_from_bits(val) {
            let value = unsafe { *complex_ref(ptr) };
            return complex_bits(_py, -value.re, -value.im);
        }
        let type_name = class_name_for_error(type_of_bits(_py, val));
        let msg = format!("bad operand type for unary -: '{type_name}'");
        raise_exception::<_>(_py, BuiltinExc::TypeError, &msg)
    })
}

pub(crate) fn molt_pos_attached_body(_py: &crate::PyToken<'_>, val: u64) -> u64 {
    crate::with_attached_entry_nopanic!(_py, _py, {
        let obj = obj_from_bits(val);
        if let Some(result) = unary_subtype_result(_py, obj, crate::NameId::DunderPos) {
            return result;
        }
        if let Some(f) = as_float_extended(obj) {
            return float_result_bits(_py, f);
        }
        if let Some(i) = index_i64_integral_bits(obj.bits()) {
            return int_bits_from_i64(_py, i);
        }
        if let Some(big) = crate::builtins::numbers::index_bigint_integral_bits(obj.bits()) {
            return int_bits_from_bigint(_py, big);
        }
        if let Some(ptr) = complex_ptr_from_bits(val) {
            let value = unsafe { *complex_ref(ptr) };
            return complex_bits(_py, value.re, value.im);
        }
        let type_name = class_name_for_error(type_of_bits(_py, val));
        let msg = format!("bad operand type for unary +: '{type_name}'");
        raise_exception::<_>(_py, BuiltinExc::TypeError, &msg)
    })
}

pub(crate) fn molt_inplace_bit_xor_attached_body(_py: &crate::PyToken<'_>, a: u64, b: u64) -> u64 {
    crate::with_attached_entry_nopanic!(_py, _py, {
        let lhs = obj_from_bits(a);
        if let Some(ptr) = lhs.as_ptr() {
            unsafe {
                if object_type_id(ptr) == TYPE_ID_SET
                    && crate::object::iterable::builtin_receiver(_py, ptr)
                {
                    let result = native_slots::set_ixor_slot(_py.attached_context(), a, b);
                    if exception_pending(_py) || !is_not_implemented_bits(_py, result) {
                        return result;
                    }
                    dec_ref_bits(_py, result);
                    return bit_xor_impl(_py, a, b, "^=");
                }
            }
        }
        unsafe {
            let ixor_name_bits = crate::NameId::DunderIxor.bits(_py);
            if let Some(res_bits) = call_inplace_dunder(_py, a, b, ixor_name_bits) {
                return res_bits;
            }
        }
        bit_xor_impl(_py, a, b, "^=")
    })
}

#[inline]
fn trace_bigint_shift_enabled() -> bool {
    runtime_flags::enabled(RuntimeFlag::MOLT_TRACE_BIGINT_SHIFT)
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum ShiftCount {
    FitsUsize(usize),
    TooLarge,
}

enum StrictInteger {
    Inline(i64),
    Big(BigInt),
}

impl StrictInteger {
    fn is_zero(&self) -> bool {
        match self {
            Self::Inline(value) => *value == 0,
            Self::Big(value) => value.is_zero(),
        }
    }

    fn magnitude_bits(&self) -> u64 {
        match self {
            Self::Inline(value) => BigInt::from(*value).bits(),
            Self::Big(value) => value.bits(),
        }
    }

    fn is_negative(&self) -> bool {
        match self {
            Self::Inline(value) => *value < 0,
            Self::Big(value) => value.is_negative(),
        }
    }
}

fn strict_integer_from_obj(obj_bits: u64) -> Option<StrictInteger> {
    let obj = obj_from_bits(obj_bits);
    if obj.is_int() {
        return Some(StrictInteger::Inline(obj.as_int_unchecked()));
    }
    if obj.is_bool() {
        return Some(StrictInteger::Inline(if (obj.bits() & 0x1) == 1 {
            1
        } else {
            0
        }));
    }
    if let Some(ptr) = bigint_ptr_from_bits(obj_bits) {
        return Some(StrictInteger::Big(unsafe { bigint_ref(ptr).clone() }));
    }
    if let Some(bits) = int_subclass_value_bits_raw(obj_bits) {
        let val_obj = obj_from_bits(bits);
        if val_obj.is_int() {
            return Some(StrictInteger::Inline(val_obj.as_int_unchecked()));
        }
        if val_obj.is_bool() {
            return Some(StrictInteger::Inline(if (val_obj.bits() & 0x1) == 1 {
                1
            } else {
                0
            }));
        }
        if let Some(ptr) = bigint_ptr_from_bits(bits) {
            return Some(StrictInteger::Big(unsafe { bigint_ref(ptr).clone() }));
        }
    }
    None
}

fn shift_count_from_integer(_py: &PyToken<'_>, count: StrictInteger) -> Option<ShiftCount> {
    match count {
        StrictInteger::Inline(value) => {
            if value < 0 {
                raise_exception::<u64>(_py, BuiltinExc::ValueError, "negative shift count");
                return None;
            }
            Some(match usize::try_from(value) {
                Ok(value) => ShiftCount::FitsUsize(value),
                Err(_) => ShiftCount::TooLarge,
            })
        }
        StrictInteger::Big(value) => {
            if value.is_negative() {
                raise_exception::<u64>(_py, BuiltinExc::ValueError, "negative shift count");
                return None;
            }
            Some(match value.to_usize() {
                Some(value) => ShiftCount::FitsUsize(value),
                None => ShiftCount::TooLarge,
            })
        }
    }
}

fn right_shift_saturation_result(_py: &PyToken<'_>, value: &StrictInteger) -> u64 {
    if value.is_negative() {
        int_bits_from_i64(_py, -1)
    } else {
        int_bits_from_i64(_py, 0)
    }
}

pub(crate) fn molt_lshift_attached_body(_py: &crate::PyToken<'_>, a: u64, b: u64) -> u64 {
    crate::with_attached_entry_nopanic!(_py, _py, { lshift_impl(_py, a, b, "<<") })
}

/// Left-shift core. `err_op` selects the terminal TypeError symbol (`<<` vs
/// `<<=`); numeric / overflow outcomes are spelling-independent.
fn lshift_impl(_py: &PyToken<'_>, a: u64, b: u64, err_op: &str) -> u64 {
    {
        let trace_shift = trace_bigint_shift_enabled();
        let lhs = obj_from_bits(a);
        let rhs = obj_from_bits(b);
        if let Some(result) = numeric_subtype_binary_result(
            _py,
            lhs,
            rhs,
            crate::NameId::DunderLshift,
            crate::NameId::DunderRlshift,
            err_op,
        ) {
            return result;
        }
        // CPython tries `a.__lshift__(b)` then `b.__rlshift__(a)` for any operand
        // the integer fast path can't consume (e.g. a user class defining
        // `__lshift__`). Only fall to TypeError once that chain is exhausted —
        // raising on the first non-integer operand skipped the dunder protocol
        // entirely (so `x << y` on a custom class wrongly raised).
        let (Some(value), Some(count)) = (strict_integer_from_obj(a), strict_integer_from_obj(b))
        else {
            unsafe {
                let lshift_name_bits = crate::NameId::DunderLshift.bits(_py);
                let rlshift_name_bits = crate::NameId::DunderRlshift.bits(_py);
                if let Some(res_bits) =
                    call_binary_dunder(_py, a, b, lshift_name_bits, rlshift_name_bits)
                {
                    return res_bits;
                }
            }
            return binary_type_error(_py, lhs, rhs, err_op);
        };
        let Some(shift) = shift_count_from_integer(_py, count) else {
            return MoltObject::none().bits();
        };
        if value.is_zero() {
            return int_bits_from_i64(_py, 0);
        }
        let shift_u = match shift {
            ShiftCount::FitsUsize(value) => value,
            ShiftCount::TooLarge => {
                return raise_exception::<_>(
                    _py,
                    BuiltinExc::OverflowError,
                    "too many digits in integer",
                );
            }
        };
        let value_bits = value.magnitude_bits();
        let shift_bits = match u64::try_from(shift_u) {
            Ok(value) => value,
            Err(_) => {
                return raise_exception::<_>(
                    _py,
                    BuiltinExc::OverflowError,
                    "too many digits in integer",
                );
            }
        };
        if let Err(msg) = crate::resource::check_lshift_size(value_bits, shift_bits) {
            return raise_exception::<_>(_py, BuiltinExc::MemoryError, &msg);
        }
        let value = match value {
            StrictInteger::Inline(value) => {
                // `checked_shl` checks only the count: the shift is exact
                // when the arithmetic right shift gives the value back.
                let wide = value as i128;
                if shift_u < 127 {
                    let result = wide << shift_u;
                    if result >> shift_u == wide {
                        return int_bits_from_i128(_py, result);
                    }
                }
                BigInt::from(value)
            }
            StrictInteger::Big(value) => value,
        };
        let value_for_trace = trace_shift.then(|| value.clone());
        let res = value << shift_u;
        if let Some(i) = bigint_to_inline(&res) {
            return MoltObject::from_int(i).bits();
        }
        let bits = bigint_bits(_py, res.clone());
        if trace_shift {
            eprintln!(
                "[molt shift] bigint lhs={} shift={} branch=bigint result={} bits=0x{:x}",
                value_for_trace.expect("trace clone present"),
                shift_u,
                res,
                bits
            );
        }
        bits
    }
}

pub(crate) fn molt_inplace_lshift_attached_body(_py: &crate::PyToken<'_>, a: u64, b: u64) -> u64 {
    crate::with_attached_entry_nopanic!(_py, _py, {
        unsafe {
            let ilshift_name_bits = crate::NameId::DunderIlshift.bits(_py);
            if let Some(res_bits) = call_inplace_dunder(_py, a, b, ilshift_name_bits) {
                return res_bits;
            }
        }
        lshift_impl(_py, a, b, "<<=")
    })
}

pub(crate) fn molt_rshift_attached_body(_py: &crate::PyToken<'_>, a: u64, b: u64) -> u64 {
    crate::with_attached_entry_nopanic!(_py, _py, { rshift_impl(_py, a, b, ">>") })
}

/// Right-shift core. `err_op` selects the terminal TypeError symbol (`>>` vs
/// `>>=`); numeric / saturation outcomes are spelling-independent.
fn rshift_impl(_py: &PyToken<'_>, a: u64, b: u64, err_op: &str) -> u64 {
    {
        let lhs = obj_from_bits(a);
        let rhs = obj_from_bits(b);
        if let Some(result) = numeric_subtype_binary_result(
            _py,
            lhs,
            rhs,
            crate::NameId::DunderRshift,
            crate::NameId::DunderRrshift,
            err_op,
        ) {
            return result;
        }
        // Try `a.__rshift__(b)` then `b.__rrshift__(a)` for any operand the
        // integer fast path can't consume (mirrors `lshift_impl`).
        let (Some(value), Some(count)) = (strict_integer_from_obj(a), strict_integer_from_obj(b))
        else {
            unsafe {
                let rshift_name_bits = crate::NameId::DunderRshift.bits(_py);
                let rrshift_name_bits = crate::NameId::DunderRrshift.bits(_py);
                if let Some(res_bits) =
                    call_binary_dunder(_py, a, b, rshift_name_bits, rrshift_name_bits)
                {
                    return res_bits;
                }
            }
            return binary_type_error(_py, lhs, rhs, err_op);
        };
        let Some(shift) = shift_count_from_integer(_py, count) else {
            return MoltObject::none().bits();
        };
        if value.is_zero() {
            return int_bits_from_i64(_py, 0);
        }
        let shift_u = match shift {
            ShiftCount::FitsUsize(value) => value,
            ShiftCount::TooLarge => return right_shift_saturation_result(_py, &value),
        };
        if u64::try_from(shift_u).map_or(true, |shift_bits| shift_bits >= value.magnitude_bits()) {
            return right_shift_saturation_result(_py, &value);
        }
        let res = match value {
            StrictInteger::Inline(value) => return int_bits_from_i64(_py, value >> shift_u),
            StrictInteger::Big(value) => value >> shift_u,
        };
        if let Some(i) = bigint_to_inline(&res) {
            return MoltObject::from_int(i).bits();
        }
        bigint_bits(_py, res)
    }
}

pub(crate) fn molt_inplace_rshift_attached_body(_py: &crate::PyToken<'_>, a: u64, b: u64) -> u64 {
    crate::with_attached_entry_nopanic!(_py, _py, {
        unsafe {
            let irshift_name_bits = crate::NameId::DunderIrshift.bits(_py);
            if let Some(res_bits) = call_inplace_dunder(_py, a, b, irshift_name_bits) {
                return res_bits;
            }
        }
        rshift_impl(_py, a, b, ">>=")
    })
}

#[cfg(test)]
mod tests {
    use super::complex_pow;
    use crate::*;
    use num_bigint::BigInt;
    use num_integer::Integer;
    use num_traits::Zero;

    fn repr_string(_py: &PyToken<'_>, bits: u64) -> String {
        let repr_bits = crate::molt_repr_from_obj_attached_body(_py, bits);
        let rendered =
            string_obj_to_owned(obj_from_bits(repr_bits)).expect("repr must be a string object");
        dec_ref_bits(_py, repr_bits);
        rendered
    }

    fn pending_exception_kind_and_message(_py: &PyToken<'_>) -> (String, String) {
        let exc_bits = crate::molt_exception_last_attached_body(_py);
        let kind_bits = crate::molt_exception_kind_attached_body(_py, exc_bits);
        let msg = crate::builtins::exceptions::format_exception_message(
            _py,
            obj_from_bits(exc_bits).as_ptr().expect("pending exception"),
        );
        let kind =
            string_obj_to_owned(obj_from_bits(kind_bits)).expect("exception kind must be string");
        dec_ref_bits(_py, kind_bits);
        dec_ref_bits(_py, exc_bits);
        let _ = crate::molt_exception_clear_attached_body(_py);
        (kind, msg)
    }

    #[test]
    fn integer_true_divide_uses_exact_ratio_for_heap_i64() {
        let _guard = crate::test_support::RuntimeTestTransaction::new();
        crate::with_gil_entry_nopanic!(_py, {
            let _ = crate::molt_exception_clear_attached_body(_py);
            for (num, den, expected) in [
                ((1_i64 << 53) + 1, 3_i64, 0x4325_5555_5555_5556_u64),
                ((1_i64 << 60) + 4, 3, 0x4395_5555_5555_5555),
                (1_i64 << 60, 3, 0x4395_5555_5555_5555),
                (i64::MAX, 3, 0x43c5_5555_5555_5555),
            ] {
                let a = int_bits_from_bigint(_py, BigInt::from(num));
                let b = MoltObject::from_int(den).bits();
                let result = molt_div_attached_body(_py, a, b);
                assert_eq!(
                    obj_from_bits(result).as_float().unwrap().to_bits(),
                    expected
                );
                dec_ref_bits(_py, result);
                dec_ref_bits(_py, a);
            }
            assert_eq!(
                crate::builtins::exceptions::molt_exception_pending_attached_body(_py),
                0
            );
        });
    }

    #[test]
    fn numeric_zero_error_family_matches_each_admitted_cpython_minor() {
        let _guard = crate::test_support::RuntimeTestTransaction::new();
        crate::with_gil_entry_nopanic!(_py, {
            let _ = crate::molt_exception_clear_attached_body(_py);
            let state = runtime_state(_py);
            let saved = state.sys_version_info.lock().unwrap().clone();
            let mut target = crate::object::ops_sys::runtime_target_python_info(state);
            let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                for minor in [12, 13, 14, 15] {
                    target.major = 3;
                    target.minor = minor;
                    *state.sys_version_info.lock().unwrap() = Some(target.clone());
                    let integer = MoltObject::from_int(7).bits();
                    let float = MoltObject::from_float(7.0).bits();
                    let zero = MoltObject::from_bool(false).bits();
                    let float_zero = MoltObject::from_float(-0.0).bits();
                    for (operation, legacy_integer, legacy_float) in [
                        (
                            molt_div as unsafe extern "C" fn(u64, u64, u64) -> u64,
                            "division by zero",
                            "float division by zero",
                        ),
                        (
                            molt_inplace_div,
                            "division by zero",
                            "float division by zero",
                        ),
                        (
                            molt_floordiv,
                            "integer division or modulo by zero",
                            "float floor division by zero",
                        ),
                        (
                            molt_inplace_floordiv,
                            "integer division or modulo by zero",
                            "float floor division by zero",
                        ),
                        (
                            molt_mod,
                            "integer modulo by zero",
                            if minor == 12 {
                                "float modulo"
                            } else {
                                "float modulo by zero"
                            },
                        ),
                        (
                            molt_inplace_mod,
                            "integer modulo by zero",
                            if minor == 12 {
                                "float modulo"
                            } else {
                                "float modulo by zero"
                            },
                        ),
                    ] {
                        for (lhs, rhs, legacy) in [
                            (integer, zero, legacy_integer),
                            (float, float_zero, legacy_float),
                        ] {
                            unsafe { operation(_py.attached_context(), lhs, rhs) };
                            let (kind, message) = pending_exception_kind_and_message(_py);
                            assert_eq!(kind, "ZeroDivisionError");
                            assert_eq!(
                                message,
                                if minor >= 14 {
                                    "division by zero"
                                } else {
                                    legacy
                                }
                            );
                        }
                        let big = bigint_bits(_py, BigInt::from(10).pow(80));
                        unsafe { operation(_py.attached_context(), big, zero) };
                        let (kind, message) = pending_exception_kind_and_message(_py);
                        assert_eq!(kind, "ZeroDivisionError");
                        assert_eq!(
                            message,
                            if minor >= 14 {
                                "division by zero"
                            } else {
                                legacy_integer
                            }
                        );
                        dec_ref_bits(_py, big);
                    }
                    for (lhs, rhs, legacy) in [
                        (integer, zero, "integer division or modulo by zero"),
                        (float, float_zero, "float divmod()"),
                    ] {
                        crate::molt_divmod_builtin_attached_body(_py, lhs, rhs);
                        assert_eq!(
                            pending_exception_kind_and_message(_py),
                            (
                                "ZeroDivisionError".into(),
                                if minor >= 14 {
                                    "division by zero"
                                } else {
                                    legacy
                                }
                                .into(),
                            )
                        );
                    }
                    let complex = complex_bits(_py, 7.0, 1.0);
                    let complex_zero = complex_bits(_py, 0.0, -0.0);
                    molt_div_attached_body(_py, complex, complex_zero);
                    assert_eq!(
                        pending_exception_kind_and_message(_py),
                        (
                            "ZeroDivisionError".into(),
                            if minor >= 14 {
                                "division by zero"
                            } else {
                                "complex division by zero"
                            }
                            .into(),
                        )
                    );
                    let negative = MoltObject::from_int(-1).bits();
                    for operation in [
                        molt_pow as unsafe extern "C" fn(u64, u64, u64) -> u64,
                        molt_inplace_pow,
                    ] {
                        unsafe { operation(_py.attached_context(), zero, negative) };
                        assert_eq!(
                            pending_exception_kind_and_message(_py),
                            (
                                "ZeroDivisionError".into(),
                                if minor >= 14 {
                                    "zero to a negative power"
                                } else {
                                    "0.0 cannot be raised to a negative power"
                                }
                                .into(),
                            )
                        );
                    }
                    let complex_exponent = complex_bits(_py, -1.0, 1.0);
                    molt_pow_attached_body(_py, complex_zero, complex_exponent);
                    assert_eq!(
                        pending_exception_kind_and_message(_py),
                        (
                            "ZeroDivisionError".into(),
                            if minor >= 14 {
                                "zero to a negative or complex power"
                            } else {
                                "0.0 to a negative or complex power"
                            }
                            .into(),
                        )
                    );
                    super::molt_pow_mod_attached_body(_py, integer, negative, zero);
                    assert_eq!(
                        pending_exception_kind_and_message(_py),
                        ("ValueError".into(), "pow() 3rd argument cannot be 0".into(),)
                    );
                    for bits in [complex, complex_zero, complex_exponent] {
                        dec_ref_bits(_py, bits);
                    }
                }
            }));
            *state.sys_version_info.lock().unwrap() = saved;
            if let Err(payload) = result {
                std::panic::resume_unwind(payload);
            }
        });
    }

    #[test]
    fn complex_power_preserves_zero_identity_and_scaled_magnitude() {
        for base in [
            ComplexParts {
                re: f64::INFINITY,
                im: 0.0,
            },
            ComplexParts {
                re: f64::NAN,
                im: 1.0,
            },
            ComplexParts { re: 0.0, im: -0.0 },
        ] {
            let result = complex_pow(base, ComplexParts { re: -0.0, im: 0.0 }).unwrap();
            assert_eq!(result.re, 1.0);
            assert_eq!(result.im.to_bits(), 0.0_f64.to_bits());
        }
        for (base, expected) in [(1e-300_f64, 1e-150_f64), (1e300, 1e150)] {
            let result = complex_pow(
                ComplexParts { re: base, im: 0.0 },
                ComplexParts { re: 0.5, im: 0.0 },
            )
            .unwrap();
            assert_eq!(result.re.to_bits(), expected.to_bits());
            assert_eq!(result.im.to_bits(), 0.0_f64.to_bits());
        }
    }

    #[test]
    fn integer_power_identities_keep_wide_exponents_exact() {
        let _guard = crate::test_support::RuntimeTestTransaction::new();
        crate::with_gil_entry_nopanic!(_py, {
            let _ = crate::molt_exception_clear_attached_body(_py);
            let huge = BigInt::from(10u32).pow(400);
            for exponent in [
                BigInt::from(0),
                BigInt::from(1),
                BigInt::from(1u64 << 63),
                huge.clone(),
                &huge + 1,
            ] {
                let exponent_bits = int_bits_from_bigint(_py, exponent.clone());
                for (base, base_bits) in [
                    (0, MoltObject::from_int(0).bits()),
                    (1, MoltObject::from_int(1).bits()),
                    (-1, MoltObject::from_int(-1).bits()),
                    (0, MoltObject::from_bool(false).bits()),
                    (1, MoltObject::from_bool(true).bits()),
                ] {
                    let expected = if exponent.is_zero() || base == 1 {
                        1
                    } else if base == 0 {
                        0
                    } else if exponent.is_odd() {
                        -1
                    } else {
                        1
                    };
                    for operation in [
                        molt_pow as unsafe extern "C" fn(u64, u64, u64) -> u64,
                        molt_inplace_pow,
                    ] {
                        let result =
                            unsafe { operation(_py.attached_context(), base_bits, exponent_bits) };
                        assert_eq!(to_i64(obj_from_bits(result)), Some(expected));
                        assert_eq!(
                            crate::builtins::exceptions::molt_exception_pending_attached_body(_py),
                            0
                        );
                        dec_ref_bits(_py, result);
                    }
                }
                dec_ref_bits(_py, exponent_bits);
            }
            let base = bigint_bits(_py, huge);
            let result = molt_pow_attached_body(_py, base, MoltObject::from_int(0).bits());
            assert_eq!(to_i64(obj_from_bits(result)), Some(1));
            dec_ref_bits(_py, base);
            dec_ref_bits(_py, result);
        });
    }

    #[test]
    fn bigint_float_conversion_overflow_precedes_arithmetic_zero_errors() {
        let _guard = crate::test_support::RuntimeTestTransaction::new();
        crate::with_gil_entry_nopanic!(_py, {
            let _ = crate::molt_exception_clear_attached_body(_py);
            let huge = bigint_bits(_py, BigInt::from(10u32).pow(400));
            let negative_huge = bigint_bits(_py, -BigInt::from(10u32).pow(400));
            let one = MoltObject::from_float(1.0).bits();
            let zero = MoltObject::from_float(0.0).bits();
            let complex = complex_bits(_py, 1.0, 0.0);
            for operation in [
                molt_add as unsafe extern "C" fn(u64, u64, u64) -> u64,
                molt_sub,
                molt_mul,
                molt_div,
                molt_floordiv,
                molt_mod,
                crate::molt_divmod_builtin,
                molt_pow,
            ] {
                for (lhs, rhs) in [(huge, one), (one, huge), (huge, zero)] {
                    let _ = unsafe { operation(_py.attached_context(), lhs, rhs) };
                    assert_eq!(
                        pending_exception_kind_and_message(_py),
                        (
                            "OverflowError".to_string(),
                            "int too large to convert to float".to_string()
                        )
                    );
                    let _ = crate::molt_exception_clear_attached_body(_py);
                }
            }
            for (lhs, rhs) in [
                (huge, complex),
                (complex, huge),
                (huge, MoltObject::from_int(-1).bits()),
                (MoltObject::from_int(0).bits(), negative_huge),
            ] {
                let _ = molt_pow_attached_body(_py, lhs, rhs);
                assert_eq!(
                    pending_exception_kind_and_message(_py),
                    (
                        "OverflowError".to_string(),
                        "int too large to convert to float".to_string()
                    )
                );
                let _ = crate::molt_exception_clear_attached_body(_py);
            }
            // Ratio and ordering avoid lossy conversion by design.
            assert_eq!(
                obj_from_bits(molt_div_attached_body(_py, huge, huge)).as_float(),
                Some(1.0)
            );
            assert_eq!(
                compare_numbers(obj_from_bits(huge), MoltObject::from_float(f64::INFINITY)),
                Some(std::cmp::Ordering::Less)
            );
            assert_eq!(
                crate::builtins::exceptions::molt_exception_pending_attached_body(_py),
                0
            );
            dec_ref_bits(_py, huge);
            dec_ref_bits(_py, negative_huge);
            dec_ref_bits(_py, complex);
        });
    }

    #[test]
    fn float_divrem_and_scaled_complex_dispatch_match_python_edges() {
        let _guard = crate::test_support::RuntimeTestTransaction::new();
        crate::with_gil_entry_nopanic!(_py, {
            let _ = crate::molt_exception_clear_attached_body(_py);
            for (lhs, rhs, quotient, remainder) in [
                (1.0_f64, 0.1_f64, 9.0_f64, 0.09999999999999995_f64),
                (7.0, -3.0, -3.0, -2.0),
                (-7.0, 3.0, -3.0, 2.0),
                (0.0, -3.0, -0.0, -0.0),
            ] {
                let a = MoltObject::from_float(lhs).bits();
                let b = MoltObject::from_float(rhs).bits();
                for (operation, expected) in [
                    (
                        molt_floordiv as unsafe extern "C" fn(u64, u64, u64) -> u64,
                        quotient,
                    ),
                    (molt_mod, remainder),
                ] {
                    let output = unsafe { operation(_py.attached_context(), a, b) };
                    assert_eq!(
                        obj_from_bits(output).as_float().unwrap().to_bits(),
                        expected.to_bits()
                    );
                    assert_eq!(
                        crate::builtins::exceptions::molt_exception_pending_attached_body(_py),
                        0
                    );
                    dec_ref_bits(_py, output);
                }
            }
            let divisor = complex_bits(_py, 1e-300, 0.0);
            let output = molt_div_attached_body(_py, MoltObject::from_float(1.0).bits(), divisor);
            let result = complex_from_obj_strict(_py, obj_from_bits(output))
                .expect("finite complex quotient must coerce")
                .expect("quotient must be a complex value");
            assert_eq!(result.re, 1.0 / 1e-300);
            assert_eq!(result.im.abs(), 0.0);
            assert_eq!(
                crate::builtins::exceptions::molt_exception_pending_attached_body(_py),
                0
            );
            dec_ref_bits(_py, output);
            dec_ref_bits(_py, divisor);
        });
    }

    #[test]
    fn modular_power_minimum_signed_exponent_is_not_negated() {
        let _guard = crate::test_support::RuntimeTestTransaction::new();
        crate::with_gil_entry_nopanic!(_py, {
            let _ = crate::molt_exception_clear_attached_body(_py);
            let exponent = int_bits_from_i64(_py, i64::MIN);
            let output = super::molt_pow_mod_attached_body(
                _py,
                MoltObject::from_int(3).bits(),
                exponent,
                MoltObject::from_int(7).bits(),
            );
            assert_eq!(to_i64(obj_from_bits(output)), Some(4));
            assert_eq!(
                crate::builtins::exceptions::molt_exception_pending_attached_body(_py),
                0
            );
            dec_ref_bits(_py, exponent);
            dec_ref_bits(_py, output);
        });
    }

    #[test]
    fn signed_floor_mod_preserve_wide_integer_and_bool_results() {
        let _guard = crate::test_support::RuntimeTestTransaction::new();
        crate::with_gil_entry_nopanic!(_py, {
            let _ = crate::molt_exception_clear_attached_body(_py);
            for (a, b, quotient, remainder) in [
                (7i128, -3i128, -3i128, -2i128),
                (-7, -3, 2, -1),
                (-7, 3, -3, 2),
                (i128::from(i64::MIN), -1, 1i128 << 63, 0),
                (-1, i128::from(i64::MAX), -1, i128::from(i64::MAX) - 1),
            ] {
                let lhs = int_bits_from_i128(_py, a);
                let rhs = int_bits_from_i128(_py, b);
                for (operation, expected) in [
                    (
                        molt_floordiv as unsafe extern "C" fn(u64, u64, u64) -> u64,
                        quotient,
                    ),
                    (molt_mod, remainder),
                ] {
                    let output = unsafe { operation(_py.attached_context(), lhs, rhs) };
                    assert_eq!(
                        to_bigint(obj_from_bits(output)),
                        Some(BigInt::from(expected))
                    );
                    dec_ref_bits(_py, output);
                }
                dec_ref_bits(_py, lhs);
                dec_ref_bits(_py, rhs);
            }
            let output = molt_mod_attached_body(
                _py,
                MoltObject::from_bool(true).bits(),
                MoltObject::from_int(-3).bits(),
            );
            assert_eq!(to_i64(obj_from_bits(output)), Some(-2));
            dec_ref_bits(_py, output);
        });
    }

    #[test]
    fn molt_lshift_promotes_bigint_operand_correctly() {
        let _guard = crate::test_support::RuntimeTestTransaction::new();
        // Clear any pending exception leaked from prior tests so that
        // `molt_repr_from_obj`'s pending-exception fast path doesn't return
        // None and trip the assertion below.
        crate::with_gil_entry_nopanic!(_py, {
            let _ = crate::molt_exception_clear_attached_body(_py);
            let lhs = int_bits_from_i128(_py, 283686952306183);
            let rhs = MoltObject::from_int(8).bits();
            let out = molt_lshift_attached_body(_py, lhs, rhs);
            let repr_bits = crate::molt_repr_from_obj_attached_body(_py, out);
            let rendered = string_obj_to_owned(obj_from_bits(repr_bits))
                .expect("repr must be a string object");
            dec_ref_bits(_py, repr_bits);
            dec_ref_bits(_py, out);
            assert_eq!(rendered, "72623859790382848");
        });
    }

    #[test]
    fn molt_lshift_of_inline_int_past_i128_reaches_bigint() {
        let _guard = crate::test_support::RuntimeTestTransaction::new();
        crate::with_gil_entry_nopanic!(_py, {
            let _ = crate::molt_exception_clear_attached_body(_py);
            // 2**31 << 100 = 2**131 and (2**46 - 1) << 100 leave i128; an
            // i128 shift that checks only its count wrapped them.
            let cases = [
                (1_i64 << 31, 100, "2722258935367507707706996859454145691648"),
                (
                    molt_codegen_abi::INT_MAX_INLINE,
                    100,
                    "89202980794121224915542644861191949320716288",
                ),
                (
                    molt_codegen_abi::INT_MIN_INLINE,
                    100,
                    "-89202980794122492566142873090593446023921664",
                ),
                (-1, 126, "-85070591730234615865843651857942052864"),
                (1, 100, "1267650600228229401496703205376"),
            ];
            for (value, count, expected) in cases {
                let out = molt_lshift_attached_body(
                    _py,
                    MoltObject::from_int(value).bits(),
                    MoltObject::from_int(count).bits(),
                );
                assert_eq!(repr_string(_py, out), expected, "{value} << {count}");
                dec_ref_bits(_py, out);
            }
        });
    }

    #[test]
    fn molt_shift_counts_do_not_truncate_at_u32_width() {
        let _guard = crate::test_support::RuntimeTestTransaction::new();
        crate::with_gil_entry_nopanic!(_py, {
            let _ = crate::molt_exception_clear_attached_body(_py);
            let huge_inline_count = int_bits_from_i128(_py, 1_i128 << 32);
            let one = MoltObject::from_int(1).bits();
            let minus_eight = MoltObject::from_int(-8).bits();

            let pos_out = molt_rshift_attached_body(_py, one, huge_inline_count);
            assert_eq!(repr_string(_py, pos_out), "0");
            assert_eq!(
                crate::builtins::exceptions::molt_exception_pending_attached_body(_py),
                0
            );

            let neg_out = molt_rshift_attached_body(_py, minus_eight, huge_inline_count);
            assert_eq!(repr_string(_py, neg_out), "-1");
            assert_eq!(
                crate::builtins::exceptions::molt_exception_pending_attached_body(_py),
                0
            );
        });
    }

    #[test]
    fn molt_shift_counts_accept_heap_bigint_sign_without_i64_narrowing() {
        let _guard = crate::test_support::RuntimeTestTransaction::new();
        crate::with_gil_entry_nopanic!(_py, {
            let _ = crate::molt_exception_clear_attached_body(_py);
            let huge_count = int_bits_from_i128(_py, 1_i128 << 70);
            let huge_negative_count = int_bits_from_i128(_py, -(1_i128 << 70));

            let zero_lshift =
                molt_lshift_attached_body(_py, MoltObject::from_int(0).bits(), huge_count);
            assert_eq!(repr_string(_py, zero_lshift), "0");
            assert_eq!(
                crate::builtins::exceptions::molt_exception_pending_attached_body(_py),
                0
            );

            let right = molt_rshift_attached_body(_py, MoltObject::from_int(1).bits(), huge_count);
            assert_eq!(repr_string(_py, right), "0");
            assert_eq!(
                crate::builtins::exceptions::molt_exception_pending_attached_body(_py),
                0
            );

            let invalid =
                molt_lshift_attached_body(_py, MoltObject::from_int(1).bits(), huge_negative_count);
            assert!(obj_from_bits(invalid).is_none());
            let (kind, msg) = pending_exception_kind_and_message(_py);
            assert_eq!(kind, "ValueError");
            assert_eq!(msg, "negative shift count");
        });
    }

    #[test]
    fn molt_lshift_rejects_unallocatable_counts_before_bigint_shift() {
        let _guard = crate::test_support::RuntimeTestTransaction::new();
        crate::with_gil_entry_nopanic!(_py, {
            let _ = crate::molt_exception_clear_attached_body(_py);
            let count = bigint_bits(_py, BigInt::from(10u32).pow(100));
            let out = molt_lshift_attached_body(_py, MoltObject::from_int(1).bits(), count);
            assert!(obj_from_bits(out).is_none());
            let (kind, msg) = pending_exception_kind_and_message(_py);
            assert_eq!(kind, "OverflowError");
            assert_eq!(msg, "too many digits in integer");

            let resource_limited_count = int_bits_from_i128(_py, 1_i128 << 32);
            let out = molt_lshift_attached_body(
                _py,
                MoltObject::from_int(1).bits(),
                resource_limited_count,
            );
            assert!(obj_from_bits(out).is_none());
            let (kind, msg) = pending_exception_kind_and_message(_py);
            assert_eq!(kind, "MemoryError");
            assert!(msg.starts_with("left shift result too large:"));
        });
    }

    #[test]
    fn molt_shift_operands_reject_exact_floats_and_generic_index_objects() {
        let _guard = crate::test_support::RuntimeTestTransaction::new();
        crate::with_gil_entry_nopanic!(_py, {
            let _ = crate::molt_exception_clear_attached_body(_py);
            let one = MoltObject::from_int(1).bits();
            let one_float = MoltObject::from_float(1.0).bits();
            let out = molt_lshift_attached_body(_py, one, one_float);
            assert!(obj_from_bits(out).is_none());
            let (kind, msg) = pending_exception_kind_and_message(_py);
            assert_eq!(kind, "TypeError");
            assert_eq!(msg, "unsupported operand type(s) for <<: 'int' and 'float'");

            let out = molt_lshift_attached_body(_py, one_float, MoltObject::from_int(2).bits());
            assert!(obj_from_bits(out).is_none());
            let (kind, msg) = pending_exception_kind_and_message(_py);
            assert_eq!(kind, "TypeError");
            assert_eq!(msg, "unsupported operand type(s) for <<: 'float' and 'int'");
        });
    }
}

pub(crate) fn molt_matmul_attached_body(_py: &crate::PyToken<'_>, a: u64, b: u64) -> u64 {
    crate::with_attached_entry_nopanic!(_py, _py, { matmul_impl(_py, a, b, "@") })
}

/// Matrix-multiply core. `err_op` selects the terminal TypeError symbol (`@`
/// vs `@=`); the buffer2d fast path and dunder outcomes are spelling-
/// independent.
fn matmul_impl(_py: &PyToken<'_>, a: u64, b: u64, err_op: &str) -> u64 {
    {
        let lhs = obj_from_bits(a);
        let rhs = obj_from_bits(b);
        if let (Some(lp), Some(rp)) = (lhs.as_ptr(), rhs.as_ptr()) {
            unsafe {
                if object_type_id(lp) == TYPE_ID_BUFFER2D && object_type_id(rp) == TYPE_ID_BUFFER2D
                {
                    return molt_buffer2d_matmul_attached_body(_py, a, b);
                }
            }
        }
        unsafe {
            let matmul_name_bits = crate::NameId::DunderMatmul.bits(_py);
            let rmatmul_name_bits = crate::NameId::DunderRmatmul.bits(_py);
            if let Some(res_bits) =
                call_binary_dunder(_py, a, b, matmul_name_bits, rmatmul_name_bits)
            {
                return res_bits;
            }
        }
        binary_type_error(_py, lhs, rhs, err_op)
    }
}

pub(crate) fn molt_inplace_matmul_attached_body(_py: &crate::PyToken<'_>, a: u64, b: u64) -> u64 {
    crate::with_attached_entry_nopanic!(_py, _py, {
        unsafe {
            let imatmul_name_bits = crate::NameId::DunderImatmul.bits(_py);
            if let Some(res_bits) = call_inplace_dunder(_py, a, b, imatmul_name_bits) {
                return res_bits;
            }
        }
        matmul_impl(_py, a, b, "@=")
    })
}

include!("../attached_exports_generated/object/ops_arith.rs");

#[cfg(test)]
mod formal_modular_power_witness {
    use super::*;

    #[test]
    fn modular_power_accepts_wide_exponents_and_normalizes_residues() {
        let _guard = crate::test_support::RuntimeTestTransaction::new();
        crate::with_gil_entry_nopanic!(py, {
            let wide = BigInt::from(1u8) << 64usize;
            let wide_modulus = BigInt::from(1u8) << 80usize;
            let rows = [
                (3, wide.clone(), BigInt::from(7), BigInt::from(4)),
                (3, -&wide, BigInt::from(7), BigInt::from(2)),
                (
                    3,
                    (BigInt::from(1u8) << 80usize) + 1u8,
                    BigInt::from(-7),
                    BigInt::from(-2),
                ),
                (0, -&wide, BigInt::from(1), BigInt::from(0)),
                (7, BigInt::from(0), -&wide_modulus, -&wide_modulus + 1u8),
                (3, BigInt::from(i64::MIN), BigInt::from(7), BigInt::from(4)),
            ];
            let mut outcomes = Vec::new();
            let mut expected = Vec::new();
            for (base, exponent, modulus, want) in rows {
                let exp = int_bits_from_bigint(py, exponent);
                let modulus = int_bits_from_bigint(py, modulus);
                let result =
                    molt_pow_mod_attached_body(py, MoltObject::from_int(base).bits(), exp, modulus);
                expected.push(Ok(want));
                if exception_pending(py) {
                    let error = crate::molt_exception_last_pending_attached_body(py);
                    let overflow = crate::builtins::exceptions::exception_matches_kind(
                        py,
                        error,
                        BuiltinExc::OverflowError,
                    );
                    outcomes.push(Err(if overflow {
                        "OverflowError"
                    } else {
                        "other error"
                    }));
                    crate::molt_exception_clear_attached_body(py);
                    dec_ref_bits(py, error);
                } else {
                    let value = crate::builtins::numbers::index_bigint_integral_bits(result);
                    outcomes.push(value.ok_or("noninteger return"));
                }
                for bits in [result, exp, modulus] {
                    dec_ref_bits(py, bits);
                }
            }
            assert_eq!(outcomes, expected);
        });
    }
}
