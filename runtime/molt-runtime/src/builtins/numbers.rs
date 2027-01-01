use crate::BuiltinExc;
use crate::PyToken;
use crate::TypeNameForm;
use crate::builtins::type_names::object_type_name;
use std::cmp::Ordering;
use std::mem;
use std::sync::atomic::Ordering as AtomicOrdering;

use molt_codegen_abi::ComplexParts;
use molt_codegen_abi::{INT_MAX_INLINE, INT_MIN_INLINE, fits_inline_int};
use molt_cpython_abi::slot_result::SlotResult;
use molt_obj_model::MoltObject;
use num_bigint::{BigInt, Sign};
use num_traits::ToPrimitive;

use crate::object::class_layout::{ScalarValueKind, scalar_value_bits};
use crate::object::ops::{as_float_extended, is_float_extended};
use crate::{
    MoltHeader, TYPE_ID_BIGINT, TYPE_ID_COMPLEX, alloc_object, call_callable0, exception_pending,
    maybe_ptr_from_bits, obj_from_bits, object_type_id, raise_exception, runtime_state_for_gil,
    type_of_bits,
};

fn builtin_int_bits_for_gil() -> Option<u64> {
    let state = runtime_state_for_gil()?;
    let ptr = state.builtin_classes.load(AtomicOrdering::Acquire);
    if ptr.is_null() {
        None
    } else {
        Some(unsafe { (*ptr).int })
    }
}

fn builtin_float_bits_for_gil() -> Option<u64> {
    let state = runtime_state_for_gil()?;
    let ptr = state.builtin_classes.load(AtomicOrdering::Acquire);
    if ptr.is_null() {
        None
    } else {
        Some(unsafe { (*ptr).float })
    }
}

pub(crate) fn int_subclass_value_bits_raw(obj_bits: u64) -> Option<u64> {
    scalar_value_bits(obj_from_bits(obj_bits), ScalarValueKind::Int)
}

#[inline(always)]
pub(crate) fn to_i64(obj: MoltObject) -> Option<i64> {
    if obj.is_int() {
        return Some(obj.as_int_unchecked());
    }
    if obj.is_bool() {
        return Some(if (obj.bits() & 0x1) == 1 { 1 } else { 0 });
    }
    // Recover integral direct float carriers emitted by codegen. A managed
    // Float intrinsic is a Python float subtype, not an integer carrier;
    // representation-complete float extraction must not widen this policy.
    if let Some(f) = as_float_extended(obj)
        && scalar_value_bits(obj, ScalarValueKind::Float).is_none()
        && f.fract() == 0.0
        && f.abs() < (1i64 << 53) as f64
    {
        return Some(f as i64);
    }
    if let Some(bits) = int_subclass_value_bits_raw(obj.bits()) {
        let val_obj = obj_from_bits(bits);
        if let Some(i) = val_obj.as_int() {
            return Some(i);
        }
        if val_obj.is_bool() {
            return Some(if val_obj.as_bool().unwrap_or(false) {
                1
            } else {
                0
            });
        }
        if let Some(ptr) = bigint_ptr_from_bits(bits) {
            return unsafe { bigint_ref(ptr) }.to_i64();
        }
    }
    // A bare heap BigInt (a Python `int` whose magnitude exceeds the inline-int
    // tag range, ~2^46) is still a plain integer. Convert it when it fits in
    // i64 so intrinsics that accept large integers (e.g. os.utime nanosecond
    // timestamps) see the value instead of falling through to `None`.
    if let Some(ptr) = bigint_ptr_from_bits(obj.bits()) {
        return unsafe { bigint_ref(ptr) }.to_i64();
    }
    None
}

pub(crate) fn bigint_ptr_from_bits(bits: u64) -> Option<*mut u8> {
    let ptr = maybe_ptr_from_bits(bits)?;
    unsafe {
        if object_type_id(ptr) == TYPE_ID_BIGINT {
            Some(ptr)
        } else {
            None
        }
    }
}

pub(crate) fn complex_ptr_from_bits(bits: u64) -> Option<*mut u8> {
    let ptr = maybe_ptr_from_bits(bits)?;
    unsafe {
        if object_type_id(ptr) == TYPE_ID_COMPLEX {
            Some(ptr)
        } else {
            None
        }
    }
}

pub(crate) unsafe fn complex_parts(ptr: *const u8) -> ComplexParts {
    unsafe { ptr.cast::<ComplexParts>().read() }
}

pub(crate) fn complex_bits(_py: &PyToken<'_>, re: f64, im: f64) -> u64 {
    let total = mem::size_of::<MoltHeader>() + mem::size_of::<ComplexParts>();
    let ptr = alloc_object(_py, total, TYPE_ID_COMPLEX);
    if ptr.is_null() {
        return MoltObject::none().bits();
    }
    unsafe {
        ptr.cast::<ComplexParts>().write(ComplexParts { re, im });
    }
    MoltObject::from_ptr(ptr).bits()
}

pub(crate) fn complex_from_obj_strict(
    _py: &PyToken<'_>,
    obj: MoltObject,
) -> Result<Option<ComplexParts>, ()> {
    if let Some(ptr) = complex_ptr_from_bits(obj.bits()) {
        return Ok(Some(unsafe { complex_parts(ptr) }));
    }
    if let Some(re) = as_float_extended(obj) {
        return Ok(Some(ComplexParts { re, im: 0.0 }));
    }
    if let Some(value) = index_i64_integral_bits(obj.bits()) {
        return Ok(Some(ComplexParts {
            re: value as f64,
            im: 0.0,
        }));
    }
    if let Some(value) = index_bigint_integral_bits(obj.bits()) {
        return checked_integer_double(&value)
            .map(|re| Some(ComplexParts { re, im: 0.0 }))
            .ok_or(());
    }
    Ok(None)
}

/// An operand of complex arithmetic: a complex number, or the real operand of
/// a mixed real/complex operation, a `float` or an `int` converted like
/// `float()`.
#[derive(Clone, Copy, Debug)]
pub(crate) enum ComplexOperand {
    Complex(ComplexParts),
    Real(f64),
}

impl ComplexOperand {
    /// The operand as the `complex(x, 0.0)` that arithmetic before 3.14 uses.
    #[inline]
    fn parts(self) -> ComplexParts {
        match self {
            Self::Complex(parts) => parts,
            Self::Real(re) => ComplexParts { re, im: 0.0 },
        }
    }
}

/// `obj` as a complex arithmetic operand: `Ok(None)` for a type complex
/// arithmetic does not accept, `Err(())` for an int too large for a float.
pub(crate) fn complex_operand(
    _py: &PyToken<'_>,
    obj: MoltObject,
) -> Result<Option<ComplexOperand>, ()> {
    if let Some(ptr) = complex_ptr_from_bits(obj.bits()) {
        return Ok(Some(ComplexOperand::Complex(unsafe { complex_parts(ptr) })));
    }
    Ok(complex_from_obj_strict(_py, obj)?.map(|parts| ComplexOperand::Real(parts.re)))
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum ComplexArith {
    Add,
    Sub,
    Mul,
    TrueDiv,
}

/// CPython's complex arithmetic (`Objects/complexobject.c`) for the target
/// Python; `None` for a zero divisor. From 3.14 a real operand combines with
/// the complex one directly (gh-69639), so no imaginary zero of its own can
/// change the sign of a zero or produce a NaN; before 3.14 it is
/// `complex(x, 0.0)`. From 3.14 a product or quotient of two complex numbers
/// that computes as `nan+nanj` also recovers the infinities and zeros of
/// C11 Annex G (gh-120010, gh-119372).
pub(crate) fn complex_arith(
    op: ComplexArith,
    lhs: ComplexOperand,
    rhs: ComplexOperand,
    py314: bool,
) -> Option<ComplexParts> {
    if py314 {
        match (lhs, rhs) {
            (ComplexOperand::Complex(a), ComplexOperand::Real(b)) => {
                return complex_real_arith(op, a, b);
            }
            (ComplexOperand::Real(a), ComplexOperand::Complex(b)) => {
                return real_complex_arith(op, a, b);
            }
            _ => {}
        }
    }
    let (a, b) = (lhs.parts(), rhs.parts());
    match op {
        ComplexArith::Add => Some(ComplexParts {
            re: a.re + b.re,
            im: a.im + b.im,
        }),
        ComplexArith::Sub => Some(ComplexParts {
            re: a.re - b.re,
            im: a.im - b.im,
        }),
        ComplexArith::Mul => Some(complex_prod(a, b, py314)),
        ComplexArith::TrueDiv => complex_quot(a, b, py314),
    }
}

/// `_Py_cr_sum`, `_Py_cr_diff`, `_Py_cr_prod`, `_Py_cr_quot`.
fn complex_real_arith(op: ComplexArith, a: ComplexParts, b: f64) -> Option<ComplexParts> {
    Some(match op {
        ComplexArith::Add => ComplexParts {
            re: a.re + b,
            im: a.im,
        },
        ComplexArith::Sub => ComplexParts {
            re: a.re - b,
            im: a.im,
        },
        ComplexArith::Mul => ComplexParts {
            re: a.re * b,
            im: a.im * b,
        },
        ComplexArith::TrueDiv => {
            if b == 0.0 {
                return None;
            }
            ComplexParts {
                re: a.re / b,
                im: a.im / b,
            }
        }
    })
}

/// `_Py_rc_sum`, `_Py_rc_diff`, `_Py_rc_prod`, `_Py_rc_quot`.
fn real_complex_arith(op: ComplexArith, a: f64, b: ComplexParts) -> Option<ComplexParts> {
    Some(match op {
        ComplexArith::Add => ComplexParts {
            re: b.re + a,
            im: b.im,
        },
        ComplexArith::Sub => ComplexParts {
            re: a - b.re,
            im: -b.im,
        },
        ComplexArith::Mul => ComplexParts {
            re: b.re * a,
            im: b.im * a,
        },
        ComplexArith::TrueDiv => return real_complex_quot(a, b),
    })
}

/// An infinity "boxed" to a signed one, and anything else to a signed zero.
#[inline]
fn annex_g_box(x: f64) -> f64 {
    (if x.is_infinite() { 1.0f64 } else { 0.0 }).copysign(x)
}

/// `c_powi`: a complex base to an integral exponent, by repeated
/// `_Py_c_prod` (`c_powu`), and `_Py_c_quot(1, ...)` for a negative one.
/// CPython takes it for a real, integral exponent of magnitude at most 100;
/// the polar formula would round differently (`(-5+12j)` for `(2+3j)**2`).
/// None is a zero denominator.
pub(crate) fn complex_powi(x: ComplexParts, n: i64, recover: bool) -> Option<ComplexParts> {
    let one = ComplexParts { re: 1.0, im: 0.0 };
    let powu = |n: u64| {
        let (mut r, mut p, mut mask) = (one, x, 1u64);
        while mask > 0 && n >= mask {
            if n & mask != 0 {
                r = complex_prod(r, p, recover);
            }
            mask <<= 1;
            p = complex_prod(p, p, recover);
        }
        r
    };
    if n > 0 {
        Some(powu(n as u64))
    } else {
        complex_quot(one, powu(n.unsigned_abs()), recover)
    }
}

/// `_Py_c_prod`.
fn complex_prod(z: ComplexParts, w: ComplexParts, recover: bool) -> ComplexParts {
    let (mut a, mut b, mut c, mut d) = (z.re, z.im, w.re, w.im);
    let (ac, bd, ad, bc) = (a * c, b * d, a * d, b * c);
    let mut r = ComplexParts {
        re: ac - bd,
        im: ad + bc,
    };
    if recover && r.re.is_nan() && r.im.is_nan() {
        let mut recalc = false;
        if a.is_infinite() || b.is_infinite() {
            a = annex_g_box(a);
            b = annex_g_box(b);
            if c.is_nan() {
                c = 0.0f64.copysign(c);
            }
            if d.is_nan() {
                d = 0.0f64.copysign(d);
            }
            recalc = true;
        }
        if c.is_infinite() || d.is_infinite() {
            c = annex_g_box(c);
            d = annex_g_box(d);
            if a.is_nan() {
                a = 0.0f64.copysign(a);
            }
            if b.is_nan() {
                b = 0.0f64.copysign(b);
            }
            recalc = true;
        }
        if !recalc && (ac.is_infinite() || bd.is_infinite() || ad.is_infinite() || bc.is_infinite())
        {
            // An overflowed partial product: its NaN partners become zeros.
            for part in [&mut a, &mut b, &mut c, &mut d] {
                if part.is_nan() {
                    *part = 0.0f64.copysign(*part);
                }
            }
            recalc = true;
        }
        if recalc {
            r.re = f64::INFINITY * (a * c - b * d);
            r.im = f64::INFINITY * (a * d + b * c);
        }
    }
    r
}

/// `_Py_c_quot`: Smith's algorithm, dividing by the larger denominator part.
fn complex_quot(a: ComplexParts, b: ComplexParts, recover: bool) -> Option<ComplexParts> {
    let abs_breal = b.re.abs();
    let abs_bimag = b.im.abs();
    let mut r = if abs_breal >= abs_bimag {
        if abs_breal == 0.0 {
            return None;
        }
        let ratio = b.im / b.re;
        let denom = b.re + b.im * ratio;
        ComplexParts {
            re: (a.re + a.im * ratio) / denom,
            im: (a.im - a.re * ratio) / denom,
        }
    } else if abs_bimag >= abs_breal {
        let ratio = b.re / b.im;
        let denom = b.re * ratio + b.im;
        ComplexParts {
            re: (a.re * ratio + a.im) / denom,
            im: (a.im * ratio - a.re) / denom,
        }
    } else {
        // A NaN denominator part.
        ComplexParts {
            re: f64::NAN,
            im: f64::NAN,
        }
    };
    if recover && r.re.is_nan() && r.im.is_nan() {
        if (a.re.is_infinite() || a.im.is_infinite()) && b.re.is_finite() && b.im.is_finite() {
            let x = annex_g_box(a.re);
            let y = annex_g_box(a.im);
            r.re = f64::INFINITY * (x * b.re + y * b.im);
            r.im = f64::INFINITY * (y * b.re - x * b.im);
        } else if (abs_breal.is_infinite() || abs_bimag.is_infinite())
            && a.re.is_finite()
            && a.im.is_finite()
        {
            let x = annex_g_box(b.re);
            let y = annex_g_box(b.im);
            r.re = 0.0 * (a.re * x + a.im * y);
            r.im = 0.0 * (a.im * x - a.re * y);
        }
    }
    Some(r)
}

/// `_Py_rc_quot`: [`complex_quot`] for a real dividend, without the terms of
/// its (absent) imaginary zero.
fn real_complex_quot(a: f64, b: ComplexParts) -> Option<ComplexParts> {
    let abs_breal = b.re.abs();
    let abs_bimag = b.im.abs();
    let mut r = if abs_breal >= abs_bimag {
        if abs_breal == 0.0 {
            return None;
        }
        let ratio = b.im / b.re;
        let denom = b.re + b.im * ratio;
        ComplexParts {
            re: a / denom,
            im: (-a * ratio) / denom,
        }
    } else if abs_bimag >= abs_breal {
        let ratio = b.re / b.im;
        let denom = b.re * ratio + b.im;
        ComplexParts {
            re: (a * ratio) / denom,
            im: (-a) / denom,
        }
    } else {
        ComplexParts {
            re: f64::NAN,
            im: f64::NAN,
        }
    };
    if r.re.is_nan()
        && r.im.is_nan()
        && a.is_finite()
        && (abs_breal.is_infinite() || abs_bimag.is_infinite())
    {
        let x = annex_g_box(b.re);
        let y = annex_g_box(b.im);
        r.re = 0.0 * (a * x);
        r.im = 0.0 * (-a * y);
    }
    Some(r)
}

pub(crate) fn to_bigint(obj: MoltObject) -> Option<BigInt> {
    if let Some(i) = to_i64(obj) {
        return Some(BigInt::from(i));
    }
    if let Some(ptr) = bigint_ptr_from_bits(obj.bits()) {
        return Some(unsafe { bigint_ref(ptr).clone() });
    }
    if let Some(bits) = int_subclass_value_bits_raw(obj.bits()) {
        let val_obj = obj_from_bits(bits);
        if let Some(i) = val_obj.as_int() {
            return Some(BigInt::from(i));
        }
        if val_obj.is_bool() {
            return Some(BigInt::from(if val_obj.as_bool().unwrap_or(false) {
                1
            } else {
                0
            }));
        }
        if let Some(ptr) = bigint_ptr_from_bits(bits) {
            return Some(unsafe { bigint_ref(ptr).clone() });
        }
    }
    None
}

pub(crate) const INT_BYTES_OK: i32 = 0;
pub(crate) const INT_BYTES_OVERFLOW: i32 = 1;
pub(crate) const INT_BYTES_NEGATIVE_UNSIGNED: i32 = 2;
pub(crate) const INT_BYTES_INVALID: i32 = -1;

/// CPython 3.13 requires a sign bit for an empty signed -1 export. The
/// explicitly published five-argument 3.12 C ABI keeps its earlier behavior.
#[derive(Clone, Copy, PartialEq, Eq)]
pub(crate) enum EmptySignedBytes {
    AllowMinusOne,
    RequireSignBit,
}

/// Shared arbitrary-width two's-complement decoder for Python `int.from_bytes`
/// and the CPython ABI `_PyLong_FromByteArray` hook.
pub(crate) fn bigint_from_bytes(data: &[u8], little_endian: bool, signed: bool) -> BigInt {
    match (little_endian, signed) {
        (true, true) => BigInt::from_signed_bytes_le(data),
        (false, true) => BigInt::from_signed_bytes_be(data),
        (true, false) => BigInt::from_bytes_le(Sign::Plus, data),
        (false, false) => BigInt::from_bytes_be(Sign::Plus, data),
    }
}

/// Emit one fixed-width integer from borrowed magnitude words. Words are
/// little-significance u32 values regardless of host endian or BigInt limb size.
/// Overflow still writes the low bytes; unsigned negatives leave output intact.
fn magnitude_to_bytes(
    negative: bool,
    bit_len: u64,
    mut words: impl Iterator<Item = u32>,
    out: &mut [u8],
    little_endian: bool,
    signed: bool,
    empty_signed: EmptySignedBytes,
) -> i32 {
    if negative && !signed {
        return INT_BYTES_NEGATIVE_UNSIGNED;
    }
    if out.is_empty() {
        return if bit_len == 0
            || negative && bit_len == 1 && empty_signed == EmptySignedBytes::AllowMinusOne
        {
            INT_BYTES_OK
        } else {
            INT_BYTES_OVERFLOW
        };
    }
    let mut word = 0u32;
    let mut carry = u16::from(negative);
    let mut seen_nonzero = false;
    let mut power_of_two = true;
    for index in 0..out.len() {
        if index % 4 == 0 {
            word = words.next().unwrap_or(0);
            if word != 0 {
                power_of_two &= !seen_nonzero && word.is_power_of_two();
                seen_nonzero = true;
            }
        }
        let magnitude = (word >> ((index % 4) * 8)) as u8;
        let byte = if negative {
            let complemented = u16::from(!magnitude) + carry;
            carry = complemented >> 8;
            complemented as u8
        } else {
            magnitude
        };
        let target = if little_endian {
            index
        } else {
            out.len() - 1 - index
        };
        out[target] = byte;
    }
    // An overflowing width is larger than every representable BigInt bit count.
    let fits = (out.len() as u64).checked_mul(8).is_none_or(|width| {
        if !signed {
            bit_len <= width
        } else if negative {
            bit_len < width || bit_len == width && power_of_two && seen_nonzero
        } else {
            bit_len < width
        }
    });
    if fits {
        INT_BYTES_OK
    } else {
        INT_BYTES_OVERFLOW
    }
}

/// Shared arbitrary-width encoder: no owned BigInt or byte staging allocation.
pub(crate) fn bigint_to_bytes(
    value: &BigInt,
    out: &mut [u8],
    little_endian: bool,
    signed: bool,
    empty_signed: EmptySignedBytes,
) -> i32 {
    magnitude_to_bytes(
        value.sign() == Sign::Minus,
        value.bits(),
        value.iter_u32_digits(),
        out,
        little_endian,
        signed,
        empty_signed,
    )
}

/// Encode a payload admitted by index_integral_payload_bits while its original
/// owner remains alive. This neither calls guest protocols nor allocates.
pub(crate) fn integral_payload_to_bytes(
    bits: u64,
    out: &mut [u8],
    little_endian: bool,
    signed: bool,
    empty_signed: EmptySignedBytes,
) -> i32 {
    let obj = obj_from_bits(bits);
    if let Some(value) = obj.as_int().or_else(|| obj.as_bool().map(i64::from)) {
        let magnitude = value.unsigned_abs();
        return magnitude_to_bytes(
            value < 0,
            u64::from(u64::BITS - magnitude.leading_zeros()),
            [magnitude as u32, (magnitude >> 32) as u32].into_iter(),
            out,
            little_endian,
            signed,
            empty_signed,
        );
    }
    let Some(ptr) = bigint_ptr_from_bits(bits) else {
        return INT_BYTES_INVALID;
    };
    bigint_to_bytes(
        unsafe { bigint_ref(ptr) },
        out,
        little_endian,
        signed,
        empty_signed,
    )
}

pub(crate) fn bigint_num_bits(value: &BigInt) -> Option<usize> {
    usize::try_from(value.bits()).ok()
}

pub(crate) fn bigint_to_inline(value: &BigInt) -> Option<i64> {
    let val = value.to_i64()?;
    fits_inline_int(val).then_some(val)
}

pub(crate) fn int_bits_from_bigint(_py: &PyToken<'_>, value: BigInt) -> u64 {
    if let Some(i) = bigint_to_inline(&value) {
        return MoltObject::from_int(i).bits();
    }
    bigint_bits(_py, value)
}

pub(crate) fn inline_int_from_i128(val: i128) -> Option<i64> {
    if (i128::from(INT_MIN_INLINE)..=i128::from(INT_MAX_INLINE)).contains(&val) {
        Some(val as i64)
    } else {
        None
    }
}

pub(crate) fn int_bits_from_i64(_py: &PyToken<'_>, val: i64) -> u64 {
    if let Some(inline) = inline_int_from_i128(val as i128) {
        return MoltObject::from_int(inline).bits();
    }
    bigint_bits(_py, BigInt::from(val))
}

pub(crate) fn bigint_bits(_py: &PyToken<'_>, value: BigInt) -> u64 {
    // BigInt contains a Vec<u64> which stores digits on the heap.
    // The BigInt struct itself is fixed-size (Sign enum + Vec metadata).
    // We allocate space for MoltHeader + the BigInt struct.
    // The Vec's heap buffer is separate and managed by the Vec allocator.
    let bigint_size = mem::size_of::<BigInt>();
    let total = mem::size_of::<MoltHeader>() + bigint_size;
    let ptr = alloc_object(_py, total, TYPE_ID_BIGINT);
    if ptr.is_null() {
        return MoltObject::none().bits();
    }
    unsafe {
        std::ptr::write(ptr as *mut BigInt, value);
    }
    MoltObject::from_ptr(ptr).bits()
}

#[inline]
pub(crate) fn int_bits_from_i128(_py: &PyToken<'_>, val: i128) -> u64 {
    if let Some(i) = inline_int_from_i128(val) {
        MoltObject::from_int(i).bits()
    } else {
        bigint_bits(_py, BigInt::from(val))
    }
}

#[inline]
pub(crate) fn int_bits_from_u128(_py: &PyToken<'_>, val: u128) -> u64 {
    match i128::try_from(val) {
        Ok(signed) => int_bits_from_i128(_py, signed),
        Err(_) => bigint_bits(_py, BigInt::from(val)),
    }
}

pub(crate) unsafe fn bigint_ref(ptr: *mut u8) -> &'static BigInt {
    unsafe { &*(ptr as *const BigInt) }
}

pub(crate) fn compare_bigint_float(big: &BigInt, f: f64) -> Option<Ordering> {
    if f.is_nan() {
        return None;
    }
    if f.is_infinite() {
        if f.is_sign_positive() {
            return Some(Ordering::Less);
        }
        return Some(Ordering::Greater);
    }
    // Compare to the exact integral part, never a rounded integer-to-float
    // conversion (which equates 2**53+1 with float(2**53)). The fractional
    // remainder only matters when the integer parts are equal.
    let integer_order = big.cmp(&bigint_from_f64_trunc(f));
    if integer_order != Ordering::Equal {
        return Some(integer_order);
    }
    match f.fract().partial_cmp(&0.0) {
        Some(Ordering::Greater) => Some(Ordering::Less),
        Some(Ordering::Less) => Some(Ordering::Greater),
        _ => Some(Ordering::Equal),
    }
}

pub(crate) fn bigint_from_f64_trunc(val: f64) -> BigInt {
    if val == 0.0 {
        return BigInt::from(0);
    }
    let bits = val.to_bits();
    let sign = if (bits >> 63) != 0 { -1 } else { 1 };
    let exp_bits = ((bits >> 52) & 0x7ff) as i32;
    let frac_bits = bits & ((1u64 << 52) - 1);
    let (mantissa, exp) = if exp_bits == 0 {
        (frac_bits, 1 - 1023 - 52)
    } else {
        ((1u64 << 52) | frac_bits, exp_bits - 1023 - 52)
    };
    let mut big = BigInt::from(mantissa);
    if exp >= 0 {
        big <<= exp as usize;
    } else {
        big >>= (-exp) as usize;
    }
    if sign < 0 { -big } else { big }
}

pub(crate) fn round_half_even(val: f64) -> f64 {
    if !val.is_finite() {
        return val;
    }
    let floor = val.floor();
    let ceil = val.ceil();
    let diff_floor = (val - floor).abs();
    let diff_ceil = (ceil - val).abs();
    if diff_floor < diff_ceil {
        return floor;
    }
    if diff_ceil < diff_floor {
        return ceil;
    }
    if floor.abs() > i64::MAX as f64 {
        return floor;
    }
    let floor_int = floor as i64;
    if floor_int & 1 == 0 { floor } else { ceil }
}

/// Borrow a validated integer carrier from direct or sealed tagged Int storage.
/// At most one intrinsic word is read: nested objects and every float carrier
/// are rejected. The caller keeps the original owner alive while using these
/// bits. This projection neither allocates/retains nor dispatches protocols.
pub(crate) fn index_integral_payload_bits(bits: u64) -> Option<u64> {
    // An inline int or bool is its own payload; only a heap object can be an
    // int subclass instance.
    let direct = obj_from_bits(bits);
    if direct.is_int() || direct.is_bool() {
        return Some(bits);
    }
    let payload = int_subclass_value_bits_raw(bits).unwrap_or(bits);
    let obj = obj_from_bits(payload);
    (obj.is_int() || obj.is_bool() || bigint_ptr_from_bits(payload).is_some()).then_some(payload)
}

/// Project an integer to a bounded scalar while its storage owner is live.
/// Overflow carries only its sign so clipping and checked conversions share
/// this path without copying the arbitrary-precision magnitude.
pub(crate) fn bounded_integral_bits(bits: u64) -> Option<Result<i64, Sign>> {
    let payload = index_integral_payload_bits(bits)?;
    let obj = obj_from_bits(payload);
    if let Some(value) = obj.as_int() {
        return Some(Ok(value));
    }
    if let Some(value) = obj.as_bool() {
        return Some(Ok(i64::from(value)));
    }
    let value = unsafe { bigint_ref(bigint_ptr_from_bits(payload)?) };
    Some(value.to_i64().ok_or_else(|| value.sign()))
}

pub(crate) fn index_i64_integral_bits(bits: u64) -> Option<i64> {
    bounded_integral_bits(bits)?.ok()
}

pub(crate) fn index_bigint_integral_bits(bits: u64) -> Option<BigInt> {
    let payload = index_integral_payload_bits(bits)?;
    let obj = obj_from_bits(payload);
    if let Some(value) = obj.as_int() {
        return Some(BigInt::from(value));
    }
    if let Some(value) = obj.as_bool() {
        return Some(BigInt::from(u8::from(value)));
    }
    Some(unsafe { bigint_ref(bigint_ptr_from_bits(payload)?) }.clone())
}

/// CPython's checked C-int argument domain, after canonical __index__ dispatch.
/// Keep public API limits independent of the target pointer width and of the
/// NaN-box inline representation. Rejected values never become runtime state.
pub(crate) fn index_c_int_from_obj(
    _py: &PyToken<'_>,
    obj_bits: u64,
) -> Option<std::os::raw::c_int> {
    let value = bounded_index_from_obj(_py, obj_bits, not_an_integer(_py, obj_bits))?
        .ok()
        .and_then(|v| i32::try_from(v).ok());
    value.or_else(|| {
        raise_exception::<Option<i32>>(
            _py,
            BuiltinExc::OverflowError,
            "Python int too large to convert to C int",
        )
    })
}

/// From 3.13 CPython warns before it reads a bool as a file descriptor. False
/// says that the warning became an error.
pub(crate) fn admit_descriptor_object(py: &PyToken<'_>, bits: u64) -> bool {
    obj_from_bits(bits).as_bool().is_none()
        || !crate::object::ops_sys::runtime_target_at_least(py, 3, 13)
        || crate::builtins::warnings_ext::emit_runtime_warning(
            py,
            "bool is used as a file descriptor",
            BuiltinExc::RuntimeWarning,
        )
}

/// CPython's `_fd_converter` for a `dir_fd` that is not `None`.
pub(crate) fn dir_fd_from_obj(py: &PyToken<'_>, bits: u64) -> Option<std::os::raw::c_int> {
    if !admit_descriptor_object(py, bits) {
        return None;
    }
    let refusal = LazyMessage(|| {
        format!(
            "argument should be integer or None, not {}",
            object_type_name(py, TypeNameForm::ShortName200, bits)
        )
    });
    let value = bounded_index_from_obj(py, bits, refusal)?;
    let text = match value {
        Ok(value) => match i32::try_from(value) {
            Ok(fd) => return Some(fd),
            Err(_) if value < 0 => "fd is less than minimum",
            Err(_) => "fd is greater than maximum",
        },
        Err(Sign::Minus) => "fd is less than minimum",
        Err(_) => "fd is greater than maximum",
    };
    raise_exception::<Option<i32>>(py, BuiltinExc::OverflowError, text)
}

/// CPython's `path_t` with `allow_fd`: a value with `__index__` that is neither
/// `str` nor `bytes` is a file descriptor, and `_fd_converter` reads it.
/// `Ok(None)` says that the value is a path.
pub(crate) fn descriptor_of_path_argument(
    py: &PyToken<'_>,
    bits: u64,
) -> Result<Option<std::os::raw::c_int>, ()> {
    let text = obj_from_bits(bits).as_ptr().is_some_and(|pointer| unsafe {
        matches!(
            crate::object_type_id(pointer),
            crate::TYPE_ID_STRING | crate::TYPE_ID_BYTES
        )
    });
    if text || (index_integral_payload_bits(bits).is_none() && !has_index_protocol(py, bits)?) {
        return Ok(None);
    }
    dir_fd_from_obj(py, bits).map(Some).ok_or(())
}

/// CPython's `Py_off_t` argument converter (Modules/posixmodule.c), after
/// canonical __index__ dispatch: `PyLong_AsLong` where C long is 64 bits, and
/// `PyLong_AsLongLong` (HAVE_LARGEFILE_SUPPORT) on Windows and 32-bit targets.
pub(crate) fn index_off_t_from_obj(py: &PyToken<'_>, obj_bits: u64) -> Option<i64> {
    #[cfg(any(windows, target_pointer_width = "32"))]
    const OVERFLOW: &str = "int too big to convert";
    #[cfg(not(any(windows, target_pointer_width = "32")))]
    const OVERFLOW: &str = "Python int too large to convert to C long";
    let value = bounded_index_from_obj(py, obj_bits, not_an_integer(py, obj_bits))?.ok();
    value.or_else(|| raise_exception::<Option<i64>>(py, BuiltinExc::OverflowError, OVERFLOW))
}

/// Index-sized conversion with CPython's no-error overflow policy. Slice/search
/// bounds and byte membership share __index__ admission and target-width clipping.
pub(crate) fn index_ssize_clamped_from_obj(
    py: &PyToken<'_>,
    bits: u64,
    err: impl ErrorText,
) -> Option<isize> {
    Some(match bounded_index_from_obj(py, bits, err)? {
        Ok(value) => value.clamp(isize::MIN as i64, isize::MAX as i64) as isize,
        Err(Sign::Minus) => isize::MIN,
        Err(_) => isize::MAX,
    })
}

pub(crate) fn index_i64_from_obj(_py: &PyToken<'_>, obj_bits: u64, err: impl ErrorText) -> i64 {
    let Some(value) = bounded_index_from_obj(_py, obj_bits, err) else {
        return 0;
    };
    value.unwrap_or_else(|_| {
        raise_exception::<i64>(
            _py,
            BuiltinExc::OverflowError,
            "Python int too large to convert to C ssize_t",
        )
    })
}

/// Mixed float arithmetic admits numeric payloads only when one operand is
/// actually a float. Conversion failure is distinct from unsupported operands:
/// callers must return the original exception before considering another slot.
#[inline]
pub(crate) fn float_pair_from_obj(
    py: &PyToken<'_>,
    lhs: MoltObject,
    rhs: MoltObject,
) -> Result<Option<(f64, f64)>, ()> {
    if !is_float_extended(lhs) && !is_float_extended(rhs) {
        return Ok(None);
    }
    fn operand(py: &PyToken<'_>, obj: MoltObject) -> Result<Option<f64>, ()> {
        if let Some(ptr) = bigint_ptr_from_bits(obj.bits()) {
            // Reuse the constructor/C-API integer conversion authority. A
            // bigint can convert to Some(infinity), which Python rejects.
            return integer_as_double(py, unsafe { bigint_ref(ptr) })
                .map(Some)
                .ok_or(());
        }
        // Existing float infinities and NaNs are values, not overflow.
        Ok(to_f64(obj))
    }
    let Some(lf) = operand(py, lhs)? else {
        return Ok(None);
    };
    let Some(rf) = operand(py, rhs)? else {
        return Ok(None);
    };
    Ok(Some((lf, rf)))
}

pub(crate) fn compare_numbers(lhs: MoltObject, rhs: MoltObject) -> Option<Ordering> {
    if let (Some(li), Some(ri)) = (to_i64(lhs), to_i64(rhs)) {
        return Some(li.cmp(&ri));
    }
    if let (Some(l_big), Some(r_big)) = (to_bigint(lhs), to_bigint(rhs)) {
        return Some(l_big.cmp(&r_big));
    }
    if let Some(ptr) = bigint_ptr_from_bits(lhs.bits())
        && let Some(f) = to_f64(rhs)
    {
        return compare_bigint_float(unsafe { bigint_ref(ptr) }, f);
    }
    if let Some(ptr) = bigint_ptr_from_bits(rhs.bits())
        && let Some(f) = to_f64(lhs)
    {
        return compare_bigint_float(unsafe { bigint_ref(ptr) }, f).map(Ordering::reverse);
    }
    if let (Some(lf), Some(rf)) = (to_f64(lhs), to_f64(rhs)) {
        return lf.partial_cmp(&rf);
    }
    None
}

/// Required Py_ssize_t argument conversion. The boxed result uses i64 on every
/// backend; admission follows the target pointer width. Inline and validated
/// scalar carriers do not construct an error message on successful conversion.
pub(crate) fn index_ssize_from_obj(_py: &PyToken<'_>, obj_bits: u64) -> i64 {
    let Some(value) = bounded_index_from_obj(_py, obj_bits, not_an_integer(_py, obj_bits)) else {
        return 0;
    };
    match value.ok().and_then(|v| isize::try_from(v).ok()) {
        Some(value) => value as i64,
        None => raise_exception::<i64>(
            _py,
            BuiltinExc::OverflowError,
            "Python int too large to convert to C ssize_t",
        ),
    }
}

/// The optional-index Argument Clinic convention takes None as an omitted
/// bound and names the original operand in the overflow diagnostic.
pub(crate) fn optional_index_ssize_from_obj(
    py: &PyToken<'_>,
    bits: u64,
    default: i64,
) -> Option<i64> {
    if obj_from_bits(bits).is_none() {
        return Some(default);
    }
    let type_name = || object_type_name(py, TypeNameForm::TpName200, bits);
    let error =
        LazyMessage(|| format!("argument should be integer or None, not '{}'", type_name()));
    let value = bounded_index_from_obj(py, bits, error)?
        .ok()
        .and_then(|value| isize::try_from(value).ok());
    value.map(|value| value as i64).or_else(|| {
        raise_exception::<Option<i64>>(
            py,
            BuiltinExc::OverflowError,
            &format!("cannot fit '{}' into an index-sized integer", type_name()),
        )
    })
}

pub(crate) fn index_i64_with_overflow(
    _py: &PyToken<'_>,
    obj_bits: u64,
    err: impl ErrorText,
    overflow_err: Option<&str>,
) -> Option<i64> {
    if let Ok(i) = bounded_index_from_obj(_py, obj_bits, err)? {
        return Some(i);
    }
    let msg = match overflow_err {
        Some(msg) => msg.to_string(),
        None => format!(
            "cannot fit '{}' into an index-sized integer",
            object_type_name(_py, TypeNameForm::TpName200, obj_bits)
        ),
    };
    raise_exception::<Option<i64>>(_py, BuiltinExc::IndexError, &msg)
}

fn sequence_index_type_error(_py: &PyToken<'_>, key_bits: u64, container_tp: &str) -> String {
    format!(
        "{} indices must be integers or slices, not {}",
        container_tp,
        object_type_name(_py, TypeNameForm::TpName200, key_bits),
    )
}

pub(crate) fn sequence_index_i64_with_type_error(
    _py: &PyToken<'_>,
    key_bits: u64,
    type_err: impl ErrorText,
) -> Option<i64> {
    index_i64_with_overflow(_py, key_bits, type_err, None)
}

pub(crate) fn string_index_i64(py: &PyToken<'_>, index_bits: u64) -> Option<i64> {
    sequence_index_i64_with_type_error(
        py,
        index_bits,
        LazyMessage(|| {
            format!(
                "string indices must be integers, not '{}'",
                object_type_name(py, TypeNameForm::TpName200, index_bits)
            )
        }),
    )
}

pub(crate) fn sequence_index_bigint(
    _py: &PyToken<'_>,
    key_bits: u64,
    container_tp: &str,
) -> Option<BigInt> {
    index_bigint_from_obj(
        _py,
        key_bits,
        LazyMessage(|| sequence_index_type_error(_py, key_bits, container_tp)),
    )
}

/// Coerce a subscript key to an `i64` sequence index under CPython `__index__`
/// semantics. This is the single authority for tuple / list / bytearray index
/// extraction (and shares its integral fast path with `range`).
///
/// Accepts `int`, `bool`, an `int` subclass, a bare `bigint`, and any object
/// implementing `__index__`. REJECTS `float` (even an integral `2.0`), `str`,
/// `None`, and every other non-index type with `TypeError: <container> indices
/// must be integers or slices, not <keytype>` — byte-identical to CPython
/// 3.12+ (`_PyIndex_Check` gates sequence subscript, and `float` has no
/// `nb_index`). An index magnitude exceeding `isize` raises
/// `IndexError: cannot fit '<type>' into an index-sized integer`.
///
/// Do NOT reintroduce a `to_i64` fast path here: `to_i64` is a *numeric*
/// coercion that silently accepts integral floats, whereas sequence indexing is
/// the integer protocol (`__index__`), which floats deliberately do not satisfy.
///
/// Returns `None` with a pending exception on any error; the caller must
/// propagate (`return MoltObject::none().bits()`).
pub(crate) fn sequence_index_i64(
    _py: &PyToken<'_>,
    key_bits: u64,
    container_tp: &str,
) -> Option<i64> {
    let type_err = LazyMessage(|| sequence_index_type_error(_py, key_bits, container_tp));
    index_i64_with_overflow(_py, key_bits, type_err, None)
}

/// Foreign storage is inspected only after entering a numeric conversion.
/// Pure managed carrier probes above must remain allocation-free and must not
/// admit native arithmetic operands before their operator dispatch.
fn native_numeric_object(bits: u64) -> Option<*mut molt_cpython_abi::abi_types::PyObject> {
    let ptr = obj_from_bits(bits).as_ptr()?;
    (unsafe { object_type_id(ptr) } == crate::TYPE_ID_FOREIGN).then(|| {
        std::ptr::with_exposed_provenance_mut(unsafe {
            crate::object::foreign::foreign_ptr_from_obj(ptr)
        })
    })
}

fn native_numeric_failed(py: &PyToken<'_>, operation: &str) -> bool {
    if molt_cpython_abi::api::errors::raised_error_pending() {
        crate::cpython_abi_hooks::propagate_native_failure(py, operation);
    }
    exception_pending(py)
}

fn native_numeric_result(
    py: &PyToken<'_>,
    result: molt_cpython_abi::hooks::OwnedHandleResult,
    operation: &str,
) -> Option<u64> {
    match result.decode() {
        molt_cpython_abi::hooks::DecodedHandleResult::Ok(bits) => Some(bits),
        _ => {
            crate::cpython_abi_hooks::propagate_native_failure(py, operation);
            None
        }
    }
}

/// Read integer storage at a fallible conversion boundary. The caller retains
/// the actual integer owner; a foreign physical payload has its own temporary
/// owned projection. This is deliberately separate from pure carrier probes.
pub(crate) fn integer_storage_bigint(py: &PyToken<'_>, bits: u64) -> Result<Option<BigInt>, ()> {
    project_integer_storage(py, bits, index_bigint_integral_bits)
}

fn project_integer_storage<T>(
    py: &PyToken<'_>,
    bits: u64,
    project: impl Fn(u64) -> Option<T>,
) -> Result<Option<T>, ()> {
    if let Some(value) = project(bits) {
        return Ok(Some(value));
    }
    let Some(native) = native_numeric_object(bits) else {
        return Ok(None);
    };
    // This retained FOREIGN owner already proves native reference admission.
    // PyLong_Check is a type predicate, not a pending-error status channel.
    if unsafe { molt_cpython_abi::api::numbers::PyLong_Check(native) } == 0 {
        return Ok(None);
    }
    let payload = native_numeric_result(
        py,
        unsafe { molt_cpython_abi::api::numbers::native_numeric_payload(native) },
        "integer storage projection",
    )
    .ok_or(())?;
    let _owner = obj_from_bits(payload)
        .as_ptr()
        .map(|__ptr| crate::PtrDropGuard::preserving(py, __ptr));
    let Some(value) = project(payload) else {
        raise_exception::<()>(
            py,
            BuiltinExc::SystemError,
            "integer storage projection returned no integer payload",
        );
        return Err(());
    };
    Ok(Some(value))
}

/// Scalar extraction from admitted integer storage, without __index__ dispatch.
/// Overflow returns None without an exception; callers own their range policy.
pub(crate) fn integer_storage_i64(py: &PyToken<'_>, bits: u64) -> Option<i64> {
    if let Some(value) = index_i64_integral_bits(bits) {
        return Some(value);
    }
    let native = native_numeric_object(bits)?;
    let admitted = unsafe { molt_cpython_abi::api::numbers::PyLong_Check(native) } != 0;
    if native_numeric_failed(py, "integer storage admission") || !admitted {
        return None;
    }
    let mut overflow = 0;
    let value = unsafe {
        molt_cpython_abi::api::numbers::PyLong_AsLongLongAndOverflow(native, &mut overflow)
    };
    if native_numeric_failed(py, "integer scalar extraction") || overflow != 0 {
        None
    } else {
        Some(value)
    }
}

/// Scalar extraction from admitted float storage, without __float__ dispatch.
/// Native float subtypes expose their physical value just like managed ones.
pub(crate) fn float_storage_value(py: &PyToken<'_>, bits: u64) -> Result<Option<f64>, ()> {
    if let Some(value) = as_float_extended(obj_from_bits(bits)) {
        return Ok(Some(value));
    }
    let Some(native) = native_numeric_object(bits) else {
        return Ok(None);
    };
    if unsafe { molt_cpython_abi::api::numbers::PyFloat_Check(native) } == 0 {
        return Ok(None);
    }
    unsafe { molt_cpython_abi::api::numbers::float_as_double(native) }
        .map(Some)
        .map_err(|_| {
            crate::cpython_abi_hooks::propagate_native_failure(py, "float scalar extraction")
        })
}

/// Copy foreign integer storage into the managed carrier required by a scalar
/// subclass field. Public int() identity is handled separately below.
pub(crate) fn managed_integer_from_storage(py: &PyToken<'_>, bits: u64) -> Option<u64> {
    if let Some(native) = native_numeric_object(bits) {
        let admitted = unsafe { molt_cpython_abi::api::numbers::PyLong_Check(native) } != 0;
        if native_numeric_failed(py, "integer carrier admission") || !admitted {
            return None;
        }
        return native_numeric_result(
            py,
            unsafe { molt_cpython_abi::api::numbers::native_numeric_payload(native) },
            "integer carrier projection",
        );
    }
    exact_integer_from_storage(py, bits)
}

/// Return an owned exact integer from validated integer storage. A sealed
/// subclass payload is borrowed from its owner; retaining that payload avoids
/// cloning/reboxing arbitrary-width integers. Semantic subtype storage itself
/// must be copied to an exact owner.
pub(crate) fn exact_integer_from_storage(py: &PyToken<'_>, bits: u64) -> Option<u64> {
    if let Some(native) = native_numeric_object(bits) {
        use molt_cpython_abi::api::{abstract_number, numbers, object};
        let admitted = unsafe { numbers::PyLong_Check(native) } != 0;
        if native_numeric_failed(py, "exact integer admission") || !admitted {
            return None;
        }
        let exact = unsafe { numbers::PyLong_CheckExact(native) } != 0;
        if native_numeric_failed(py, "exact integer class") {
            return None;
        }
        if exact {
            crate::inc_ref_bits(py, bits);
            return Some(bits);
        }
        let exact = unsafe { abstract_number::exact_integer_result(object::Py_NewRef(native)) };
        return native_numeric_result(
            py,
            unsafe { molt_cpython_abi::bridge::owned_native_result_to_runtime(exact) },
            "exact integer normalization",
        );
    }
    let payload = index_integral_payload_bits(bits)?;
    let obj = obj_from_bits(payload);
    if let Some(value) = obj.as_bool() {
        return Some(MoltObject::from_int(i64::from(value)).bits());
    }
    if obj.is_int() {
        return Some(payload);
    }
    if builtin_int_bits_for_gil() == Some(type_of_bits(py, payload)) {
        crate::inc_ref_bits(py, payload);
        return Some(payload);
    }
    Some(int_bits_from_bigint(py, unsafe {
        bigint_ref(bigint_ptr_from_bits(payload)?).clone()
    }))
}

/// One type-level slot call owns conversion, strict result validation, subtype
/// warnings, and owned-result transfer. None without an error means absent.
fn integer_from_special(py: &PyToken<'_>, bits: u64, name: crate::NameId) -> Option<u64> {
    let callable =
        match unsafe { crate::builtins::attr::lookup_special_method(py, bits, name).into_result() }
        {
            Ok(method) => method?,
            Err(()) => return None,
        };
    let callable_owner = obj_from_bits(callable)
        .as_ptr()
        .map(|__ptr| crate::PtrDropGuard::new(py, __ptr));
    let result = unsafe { call_callable0(py, callable) };
    drop(callable_owner);
    let mut result_owner = obj_from_bits(result)
        .as_ptr()
        .map(|__ptr| crate::PtrDropGuard::new(py, __ptr));
    if exception_pending(py) {
        return None;
    }
    let protocol = name.as_str();
    let slot = if name == crate::NameId::DunderIndex {
        SlotResult::Index
    } else {
        SlotResult::Int
    };
    if let Some(native) = native_numeric_object(result) {
        use molt_cpython_abi::api::{abstract_number, object, refcount};
        let validated = unsafe {
            abstract_number::integer_slot_result(object::Py_NewRef(native), slot, |modern| {
                String::from_utf8_lossy(&crate::builtins::classes::slot_owner_name(
                    py, bits, modern,
                ))
                .into_owned()
            })
        };
        if validated.is_null() {
            crate::cpython_abi_hooks::propagate_native_failure(py, protocol);
            return None;
        }
        unsafe { refcount::Py_DECREF(validated) };
        // Validation retains the same native owner. Transfer the original
        // callback wrapper rather than projecting a second runtime identity.
        if let Some(owner) = &mut result_owner {
            owner.release();
        }
        return Some(result);
    }
    if index_integral_payload_bits(result).is_none() {
        crate::builtins::classes::raise_slot_result_type_error::<()>(py, slot, bits, result);
        return None;
    }
    if obj_from_bits(result).is_int()
        || builtin_int_bits_for_gil() == Some(type_of_bits(py, result))
    {
        if let Some(owner) = &mut result_owner {
            owner.release();
        }
        return Some(result);
    }
    if !warn_numeric_subclass_result(py, slot, bits, result) {
        return None;
    }
    if let Some(owner) = &mut result_owner {
        owner.release();
    }
    Some(result)
}

/// Consume a validated integer result at a public exact-int boundary. Exact
/// owners transfer directly; only subtypes require payload projection.
pub(crate) fn exact_integer_from_owned(py: &PyToken<'_>, bits: u64) -> u64 {
    if obj_from_bits(bits).is_int() || builtin_int_bits_for_gil() == Some(type_of_bits(py, bits)) {
        return bits;
    }
    let _owner = obj_from_bits(bits)
        .as_ptr()
        .map(|__ptr| crate::PtrDropGuard::new(py, __ptr));
    exact_integer_from_storage(py, bits).unwrap_or_else(|| {
        if !exception_pending(py) {
            raise_exception::<()>(
                py,
                BuiltinExc::SystemError,
                "validated integer result has no payload",
            );
        }
        MoltObject::none().bits()
    })
}

/// Private _PyNumber_Index semantics. Existing integers ignore __index__ overrides;
/// other operands use that slot. Missing protocols leave the error to the
/// caller, so successful conversions do not allocate diagnostic strings.
pub(crate) fn index_from_number_protocol(py: &PyToken<'_>, bits: u64) -> Option<u64> {
    if index_integral_payload_bits(bits).is_some() {
        crate::inc_ref_bits(py, bits);
        return Some(bits);
    }
    if let Some(native) = native_numeric_object(bits) {
        // These native predicates read physical slot metadata. An admitted
        // prior error is not a failed inquiry, and no Python lookup is needed.
        if unsafe { molt_cpython_abi::api::numbers::PyLong_Check(native) } != 0 {
            crate::inc_ref_bits(py, bits);
            return Some(bits);
        }
        if unsafe { molt_cpython_abi::api::abstract_number::PyIndex_Check(native) } == 0 {
            return None;
        }
        let result = crate::object::foreign::retire_native_reference(|| unsafe {
            let index = molt_cpython_abi::api::abstract_number::number_index(native);
            molt_cpython_abi::bridge::owned_native_result_to_runtime(index)
        });
        return native_numeric_result(py, result, "native index conversion");
    }
    integer_from_special(py, bits, crate::NameId::DunderIndex)
}

/// CPython `PyIndex_Check`: index-slot presence without binding a descriptor
/// or invoking it (3.15 logarithm `__index__` retry, 3.15 `_PyTime` seconds).
pub(crate) fn has_index_protocol(py: &PyToken<'_>, bits: u64) -> Result<bool, ()> {
    if let Some(native) = native_numeric_object(bits) {
        return Ok(unsafe { molt_cpython_abi::api::abstract_number::PyIndex_Check(native) } != 0);
    }
    unsafe { crate::builtins::attr::has_special_method(py, bits, crate::NameId::DunderIndex) }
}

/// Required index conversion, shared by public operator.index and the private
/// C-API projection. Diagnostic formatting belongs only to the absent path.
pub(crate) fn index_from_object(py: &PyToken<'_>, bits: u64) -> u64 {
    if let Some(result) = index_from_number_protocol(py, bits) {
        return result;
    }
    if !exception_pending(py) {
        not_an_integer(py, bits)
            .with_text(|text| raise_exception::<()>(py, BuiltinExc::TypeError, text));
    }
    MoltObject::none().bits()
}

/// CPython `PyNumber_Index`: the exact int that `bits` converts to through
/// `__index__`, owned by the caller, or `None` with the exception raised. A
/// bool or an int subclass becomes an exact int. `operator.index` and every
/// argument that CPython converts with `PyNumber_Index` share this authority.
pub(crate) fn number_index(py: &PyToken<'_>, bits: u64) -> Option<u64> {
    let value = index_from_object(py, bits);
    if exception_pending(py) {
        if obj_from_bits(value).is_ptr() {
            drop(crate::builtins::exceptions::ExceptionValue::adopt(
                py, value,
            ));
        }
        return None;
    }
    let exact = exact_integer_from_owned(py, value);
    (!exception_pending(py)).then_some(exact)
}

/// The text of an error that a conversion raises only when it fails. A
/// literal passes as `&str`; a formatted message passes as `LazyMessage`, so
/// the success path builds no string.
pub(crate) trait ErrorText {
    fn with_text<R>(self, f: impl FnOnce(&str) -> R) -> R;
}

impl ErrorText for &str {
    fn with_text<R>(self, f: impl FnOnce(&str) -> R) -> R {
        f(self)
    }
}

impl ErrorText for &String {
    fn with_text<R>(self, f: impl FnOnce(&str) -> R) -> R {
        f(self.as_str())
    }
}

/// A message built only when the conversion fails.
pub(crate) struct LazyMessage<F>(pub(crate) F);

impl<F: FnOnce() -> String> ErrorText for LazyMessage<F> {
    fn with_text<R>(self, f: impl FnOnce(&str) -> R) -> R {
        f(&(self.0)())
    }
}

/// `PyNumber_Check`: the class has `__index__`, `__int__` or `__float__`, or
/// the object is a complex number. `None`: an exception is pending.
pub(crate) fn is_number(py: &PyToken<'_>, bits: u64) -> Option<bool> {
    use crate::NameId::{DunderFloat, DunderIndex, DunderInt};
    use crate::RuntimeName;
    let object = obj_from_bits(bits);
    let Some(ptr) = object.as_ptr() else {
        return Some(!object.is_none());
    };
    if unsafe { object_type_id(ptr) } == crate::TYPE_ID_COMPLEX {
        return Some(true);
    }
    let class = crate::builtins::type_ops::type_of_bits(py, bits);
    let classes = crate::builtins::classes::builtin_classes(py);
    if class == classes.str || class == classes.bytes {
        return Some(false);
    }
    let Some(class) = obj_from_bits(class).as_ptr() else {
        return Some(false);
    };
    for name in [DunderIndex, DunderInt, DunderFloat] {
        let found = unsafe { crate::class_attr_lookup_raw_mro(py, class, name.bits(py)) };
        if found.ok()?.is_some() {
            return Some(true);
        }
    }
    Some(false)
}

/// CPython's `__index__` TypeError for `bits`, built only on failure.
pub(crate) fn not_an_integer<'a>(
    py: &'a PyToken<'_>,
    bits: u64,
) -> LazyMessage<impl FnOnce() -> String + 'a> {
    LazyMessage(move || {
        format!(
            "'{}' object cannot be interpreted as an integer",
            object_type_name(py, TypeNameForm::TpName200, bits)
        )
    })
}

pub(crate) fn index_bigint_from_obj(
    py: &PyToken<'_>,
    bits: u64,
    err: impl ErrorText,
) -> Option<BigInt> {
    project_index_from_obj(py, bits, err, index_bigint_integral_bits)
}

fn bounded_index_from_obj(
    py: &PyToken<'_>,
    bits: u64,
    err: impl ErrorText,
) -> Option<Result<i64, Sign>> {
    project_index_from_obj(py, bits, err, bounded_integral_bits)
}

fn project_index_from_obj<T>(
    py: &PyToken<'_>,
    bits: u64,
    err: impl ErrorText,
    project: impl Fn(u64) -> Option<T>,
) -> Option<T> {
    match project_integer_storage(py, bits, &project) {
        Ok(Some(value)) => return Some(value),
        Ok(None) => {}
        Err(()) => return None,
    }
    if let Some(result) = integer_from_special(py, bits, crate::NameId::DunderIndex) {
        let _owner = obj_from_bits(result)
            .as_ptr()
            .map(|__ptr| crate::PtrDropGuard::new(py, __ptr));
        return project_integer_storage(py, result, project).ok().flatten();
    }
    if !exception_pending(py) {
        err.with_text(|text| raise_exception::<()>(py, BuiltinExc::TypeError, text));
    }
    None
}

/// int() numeric dispatch, shared by the constructor and the C API. Exact
/// builtin values retain their direct path; subtypes first reach __int__.
/// None without an exception permits the caller's string/buffer parser.
pub(crate) fn int_from_number_protocol(py: &PyToken<'_>, bits: u64) -> Option<u64> {
    let obj = obj_from_bits(bits);
    if let Some(native) = native_numeric_object(bits) {
        let exact = unsafe { molt_cpython_abi::api::numbers::PyLong_CheckExact(native) } != 0;
        if native_numeric_failed(py, "int exact receiver") {
            return None;
        }
        if exact {
            crate::inc_ref_bits(py, bits);
            return Some(bits);
        }
    }
    if obj.is_int()
        || obj.is_bool()
        || (bigint_ptr_from_bits(bits).is_some()
            && builtin_int_bits_for_gil() == Some(type_of_bits(py, bits)))
    {
        return exact_integer_from_storage(py, bits);
    }
    if is_exact_float(py, bits) {
        let value = as_float_extended(obj).expect("exact float has a payload");
        if value.is_nan() {
            raise_exception::<()>(
                py,
                BuiltinExc::ValueError,
                "cannot convert float NaN to integer",
            );
            return None;
        }
        if value.is_infinite() {
            raise_exception::<()>(
                py,
                BuiltinExc::OverflowError,
                "cannot convert float infinity to integer",
            );
            return None;
        }
        // The existing full-width boxer avoids both BigInt allocation and the
        // inline representation's narrower integer range for common inputs.
        if value >= i64::MIN as f64 && value < -(i64::MIN as f64) {
            return Some(int_bits_from_i64(py, value as i64));
        }
        return Some(int_bits_from_bigint(py, bigint_from_f64_trunc(value)));
    }
    if let Some(value) = integer_from_special(py, bits, crate::NameId::DunderInt) {
        return Some(exact_integer_from_owned(py, value));
    }
    if exception_pending(py) {
        return None;
    }
    if let Some(value) = index_from_number_protocol(py, bits) {
        return Some(exact_integer_from_owned(py, value));
    }
    if exception_pending(py) || crate::object::ops_sys::runtime_target_minor(py) >= 14 {
        return None;
    }
    let callable = match unsafe {
        crate::builtins::attr::lookup_special_method(py, bits, crate::NameId::DunderTrunc)
            .into_result()
    } {
        Ok(method) => method?,
        Err(()) => return None,
    };
    let callable_owner = obj_from_bits(callable)
        .as_ptr()
        .map(|__ptr| crate::PtrDropGuard::new(py, __ptr));
    if !crate::builtins::warnings_ext::emit_deprecation_warning(
        py,
        "The delegation of int() to __trunc__ is deprecated.",
    ) {
        return None;
    }
    let result = unsafe { call_callable0(py, callable) };
    drop(callable_owner);
    let _result_owner = obj_from_bits(result)
        .as_ptr()
        .map(|__ptr| crate::PtrDropGuard::new(py, __ptr));
    if exception_pending(py) {
        return None;
    }
    let converted = index_from_number_protocol(py, result);
    if converted.is_none() && !exception_pending(py) {
        raise_exception::<()>(
            py,
            BuiltinExc::TypeError,
            &format!(
                "__trunc__ returned non-Integral (type {})",
                object_type_name(py, TypeNameForm::TpName200, result)
            ),
        );
    }
    converted.map(|value| exact_integer_from_owned(py, value))
}

/// Warn that `owner`'s `slot` method returned `result_bits`, an instance of
/// a strict subclass of the expected type. False when the warning raised.
pub(crate) fn warn_numeric_subclass_result(
    py: &PyToken<'_>,
    slot: SlotResult,
    owner: u64,
    result_bits: u64,
) -> bool {
    let message =
        crate::builtins::classes::slot_result_subclass_warning(py, slot, owner, result_bits);
    crate::builtins::warnings_ext::emit_deprecation_warning(py, &message)
}

pub(crate) fn checked_integer_double(value: &BigInt) -> Option<f64> {
    value.to_f64().filter(|value| value.is_finite())
}

pub(crate) fn integer_as_double(py: &PyToken<'_>, value: &BigInt) -> Option<f64> {
    // num_bigint may return Some(infinity), not just None, on overflow.
    if let Some(value) = checked_integer_double(value) {
        return Some(value);
    }
    raise_exception::<()>(
        py,
        BuiltinExc::OverflowError,
        "int too large to convert to float",
    );
    None
}

/// Exact float identity is semantic: TYPE_ID_FLOAT is also subclass storage.
pub(crate) fn is_exact_float(py: &PyToken<'_>, bits: u64) -> bool {
    let obj = obj_from_bits(bits);
    obj.is_float()
        || (as_float_extended(obj).is_some()
            && builtin_float_bits_for_gil() == Some(type_of_bits(py, bits)))
}

/// Exact-float storage for consumers that must dispatch subclass special methods.
/// This is separate from the managed-only carrier predicate above: a native
/// exact float is admitted through its physical type, without projecting it.
#[cfg(feature = "stdlib_math")]
pub(crate) fn exact_float_storage_value(py: &PyToken<'_>, bits: u64) -> Result<Option<f64>, ()> {
    if is_exact_float(py, bits) {
        return Ok(as_float_extended(obj_from_bits(bits)));
    }
    let Some(native) = native_numeric_object(bits) else {
        return Ok(None);
    };
    let class = unsafe { molt_cpython_abi::api::object::Py_TYPE(native) };
    if class.is_null() {
        crate::cpython_abi_hooks::propagate_native_failure(py, "exact float storage admission");
        return Err(());
    }
    if !std::ptr::eq(class, &raw mut molt_cpython_abi::abi_types::PyFloat_Type) {
        return Ok(None);
    }
    // An admitted exact float has a complete physical payload. This public
    // reader cannot invoke a conversion slot or confuse -1.0 with an error.
    unsafe { molt_cpython_abi::api::numbers::float_as_double(native) }
        .map(Some)
        .map_err(|_| crate::cpython_abi_hooks::propagate_native_failure(py, "exact float storage"))
}

/// int.__float__ owns the native payload conversion inherited by int subclasses.
/// Explicit base calls read that payload without redispatching __float__/__index__.
pub(crate) extern "C" fn int_float_slot(__context: u64, bits: u64) -> u64 {
    let __attached_py = unsafe { crate::PyToken::from_attached_context(__context) };

    crate::with_attached_entry_nopanic!(__attached_py, py, {
        let Some(value) = index_bigint_integral_bits(bits) else {
            return raise_exception::<_>(
                py,
                BuiltinExc::TypeError,
                "int.__float__ requires an int",
            );
        };
        let Some(value) = integer_as_double(py, &value) else {
            return crate::MoltObject::none().bits();
        };
        crate::object::ops::float_result_bits(py, value)
    })
}

/// Numeric scalar extraction usually needs no heap owner. An exact __float__
/// callback result retains its identity until the object-producing consumer
/// transfers it, or the scalar consumer retires it after reading the value.
pub(crate) struct FloatConversion<'guard> {
    value: f64,
    owner: Option<(u64, crate::PtrDropGuard<'guard>)>,
}

impl<'guard> FloatConversion<'guard> {
    fn value(value: f64) -> Self {
        Self { value, owner: None }
    }

    fn owned(py: &'guard PyToken<'guard>, bits: u64, value: f64) -> Self {
        Self {
            value,
            owner: obj_from_bits(bits)
                .as_ptr()
                .map(|ptr| (bits, crate::PtrDropGuard::new(py, ptr))),
        }
    }

    pub(crate) fn into_value(self) -> f64 {
        self.value
    }

    pub(crate) fn into_bits(mut self, py: &'guard PyToken<'guard>) -> u64 {
        if let Some((bits, owner)) = &mut self.owner {
            owner.release();
            return *bits;
        }
        crate::object::ops::float_result_bits(py, self.value)
    }
}

/// Shared numeric protocol used by the float constructor after its exact-float
/// identity fast path. No text parsing and no instance-attribute lookup occurs.
/// A missing numeric protocol returns None without an exception, permitting
/// the constructor's text parser; every protocol failure returns None with its
/// original pending exception. Int subclasses must reach __float__ before any
/// integral payload extraction. Float subclasses likewise reach their slot here.
pub(crate) fn float_from_number_protocol<'guard>(
    py: &'guard PyToken<'guard>,
    bits: u64,
) -> Option<FloatConversion<'guard>> {
    let obj = obj_from_bits(bits);
    if let Some(native) = native_numeric_object(bits) {
        let exact = unsafe { molt_cpython_abi::api::numbers::PyFloat_CheckExact(native) } != 0;
        if exact {
            let value = float_storage_value(py, bits).ok()??;
            crate::inc_ref_bits(py, bits);
            return Some(FloatConversion::owned(py, bits, value));
        }
    }
    if is_exact_float(py, bits) {
        crate::inc_ref_bits(py, bits);
        return as_float_extended(obj).map(|value| FloatConversion::owned(py, bits, value));
    }
    if let Some(value) = obj.as_int() {
        return Some(FloatConversion::value(value as f64));
    }
    if let Some(value) = obj.as_bool() {
        return Some(FloatConversion::value(if value { 1.0 } else { 0.0 }));
    }
    if let Some(ptr) = bigint_ptr_from_bits(bits)
        && builtin_int_bits_for_gil() == Some(type_of_bits(py, bits))
    {
        return integer_as_double(py, unsafe { bigint_ref(ptr) }).map(FloatConversion::value);
    }
    let float_method = match unsafe {
        crate::builtins::attr::lookup_special_method(py, bits, crate::NameId::DunderFloat)
            .into_result()
    } {
        Ok(method) => method,
        Err(()) => return None,
    };
    if let Some(call_bits) = float_method {
        let callable_owner = obj_from_bits(call_bits)
            .as_ptr()
            .map(|__ptr| crate::PtrDropGuard::new(py, __ptr));
        let result = unsafe { call_callable0(py, call_bits) };
        drop(callable_owner);
        let mut result_owner = obj_from_bits(result)
            .as_ptr()
            .map(|__ptr| crate::PtrDropGuard::new(py, __ptr));
        if exception_pending(py) {
            return None;
        }
        let owner_name = |modern| {
            String::from_utf8_lossy(&crate::builtins::classes::slot_owner_name(py, bits, modern))
                .into_owned()
        };
        let (value, exact) = if let Some(native) = native_numeric_object(result) {
            use molt_cpython_abi::api::{abstract_number, numbers, object, refcount};
            let validated = unsafe {
                abstract_number::float_slot_result(object::Py_NewRef(native), owner_name)
            };
            let Ok((validated, exact)) = validated else {
                crate::cpython_abi_hooks::propagate_native_failure(py, "__float__ result");
                return None;
            };
            let value = unsafe { numbers::float_as_double(validated) };
            unsafe { refcount::Py_DECREF(validated) };
            let value = value
                .map_err(|_| {
                    crate::cpython_abi_hooks::propagate_native_failure(py, "__float__ payload")
                })
                .ok()?;
            (value, exact)
        } else if let Some(value) = as_float_extended(obj_from_bits(result)) {
            let exact = is_exact_float(py, result);
            if !exact && !warn_numeric_subclass_result(py, SlotResult::Float, bits, result) {
                return None;
            }
            (value, exact)
        } else {
            crate::builtins::classes::raise_slot_result_type_error::<()>(
                py,
                SlotResult::Float,
                bits,
                result,
            );
            return None;
        };
        if exact {
            if let Some(owner) = &mut result_owner {
                owner.release();
            }
            return Some(FloatConversion::owned(py, result, value));
        }
        return Some(FloatConversion::value(value));
    }
    if exception_pending(py) {
        return None;
    }
    let index = index_from_number_protocol(py, bits)?;
    let _index_owner = obj_from_bits(index)
        .as_ptr()
        .map(|__ptr| crate::PtrDropGuard::new(py, __ptr));
    let value = integer_storage_bigint(py, index).ok()??;
    // Keep the original index result through overflow creation, as
    // PyNumber_Float does around PyLong_AsDouble.
    integer_as_double(py, &value).map(FloatConversion::value)
}

/// PyFloat_AsDouble-style numeric conversion. An existing float or float
/// subclass is read directly, ignoring an overridden __float__. Other values
/// use type-level __float__, then __index__; text is never parsed. None always
/// means a pending exception, including callback/warning errors and integer
/// overflow. Float infinity and NaN remain valid values.
pub(crate) fn float_as_double(py: &PyToken<'_>, bits: u64) -> Option<f64> {
    match float_storage_value(py, bits) {
        Ok(Some(value)) => return Some(value),
        Ok(None) => {}
        Err(()) => return None,
    }
    if let Some(native) = native_numeric_object(bits) {
        // Native numeric slots are direct slot operations, not generic callable
        // invocations. Consume their explicit scalar status without boxing.
        return crate::object::foreign::retire_native_reference(|| unsafe {
            molt_cpython_abi::api::numbers::float_as_double(native)
        })
        .map_err(|_| crate::cpython_abi_hooks::propagate_native_failure(py, "float conversion"))
        .ok();
    }
    if let Some(value) = float_from_number_protocol(py, bits) {
        return Some(value.into_value());
    }
    if !exception_pending(py) {
        raise_exception::<()>(
            py,
            BuiltinExc::TypeError,
            &format!(
                "must be real number, not {}",
                object_type_name(py, TypeNameForm::TpName50, bits)
            ),
        );
    }
    None
}

#[inline]
pub(crate) fn to_f64(obj: MoltObject) -> Option<f64> {
    // Shared float storage projection includes managed scalar subclasses.
    if let Some(val) = as_float_extended(obj) {
        return Some(val);
    }
    if let Some(i) = to_i64(obj) {
        return Some(i as f64);
    }
    if let Some(ptr) = bigint_ptr_from_bits(obj.bits()) {
        return unsafe { bigint_ref(ptr) }.to_f64();
    }
    None
}

#[cfg(test)]
mod float_conversion_tests {
    use super::*;
    use crate::builtins::functions::alloc_runtime_function_obj;
    use crate::*;
    use std::sync::atomic::{AtomicU64, Ordering};

    static FLOAT_CALLS: AtomicU64 = AtomicU64::new(0);
    static INDEX_CALLS: AtomicU64 = AtomicU64::new(0);
    static RESULT: AtomicU64 = AtomicU64::new(0);
    static RAISE: AtomicU64 = AtomicU64::new(0);

    extern "C" fn float_conversion_callback(__context: u64, _self: u64) -> u64 {
        assert_eq!(
            __context,
            crate::state::molt_attached_context(),
            "Python callback context identity"
        );
        let py = unsafe { crate::PyToken::from_attached_context(__context) };
        {
            FLOAT_CALLS.fetch_add(1, Ordering::SeqCst);
            if RAISE.load(Ordering::SeqCst) != 0 {
                return raise_exception::<_>(
                    py,
                    BuiltinExc::RuntimeError,
                    "float protocol failure",
                );
            }
            let result = RESULT.load(Ordering::SeqCst);
            inc_ref_bits(py, result);
            result
        }
    }

    extern "C" fn index_conversion_callback(__context: u64, _self: u64) -> u64 {
        assert_eq!(
            __context,
            crate::state::molt_attached_context(),
            "Python callback context identity"
        );
        let py = unsafe { crate::PyToken::from_attached_context(__context) };
        {
            INDEX_CALLS.fetch_add(1, Ordering::SeqCst);
            if RAISE.load(Ordering::SeqCst) != 0 {
                return raise_exception::<_>(py, BuiltinExc::LookupError, "index protocol failure");
            }
            let result = RESULT.load(Ordering::SeqCst);
            inc_ref_bits(py, result);
            result
        }
    }

    fn conversion_class(py: &PyToken<'_>, base: u64, float: bool, index: bool) -> u64 {
        let name = dynamic_attr_name_bits(py, b"FloatConversionContract").unwrap();
        let class = crate::molt_class_new_attached_body(py, name);
        dec_ref_bits(py, name);
        crate::molt_class_set_base_attached_body(py, class, base);
        struct ConversionMethod {
            name: crate::NameId,
            enabled: bool,
            callback: unsafe extern "C" fn(u64, u64) -> u64,
            symbol: &'static str,
        }
        let methods = [
            ConversionMethod {
                name: crate::NameId::DunderFloat,
                enabled: float,
                callback: float_conversion_callback,
                symbol: "float_conversion_callback",
            },
            ConversionMethod {
                name: crate::NameId::DunderIndex,
                enabled: index,
                callback: index_conversion_callback,
                symbol: "index_conversion_callback",
            },
        ];
        for method in methods {
            if !method.enabled {
                continue;
            }
            let name = method.name.owned_bits(py).unwrap();
            let function = alloc_runtime_function_obj(
                py,
                crate::test_named_callable_ref(method.symbol, method.callback as *const ()),
                1,
            );
            assert!(!function.is_null());
            let function = MoltObject::from_ptr(function).bits();
            crate::molt_set_attr_name_attached_body(py, class, name, function);
            dec_ref_bits(py, name);
            dec_ref_bits(py, function);
        }
        unsafe {
            crate::object::class_finish_definition(py, obj_from_bits(class).as_ptr().unwrap())
                .unwrap();
        }
        assert!(!exception_pending(py));
        class
    }

    fn plain_instance(py: &PyToken<'_>, class: u64) -> u64 {
        let ptr = obj_from_bits(class).as_ptr().unwrap();
        let size = unsafe { crate::object::layout::class_cached_layout_size(ptr).unwrap() };
        let instance = crate::object::builders::alloc_class_instance(py, size, class);
        unsafe {
            crate::object::gc::gc_publish_initialized(
                py,
                obj_from_bits(instance).as_ptr().unwrap(),
            );
        }
        instance
    }

    fn reset_callbacks(result: u64, raise: bool) {
        RESULT.store(result, Ordering::SeqCst);
        RAISE.store(u64::from(raise), Ordering::SeqCst);
        FLOAT_CALLS.store(0, Ordering::SeqCst);
        INDEX_CALLS.store(0, Ordering::SeqCst);
    }

    fn assert_error(py: &PyToken<'_>, kind: crate::BuiltinExc, message: &str) {
        assert!(exception_pending(py));
        let error = crate::builtins::exceptions::molt_exception_last_pending_attached_body(py);
        assert!(crate::builtins::exceptions::exception_matches_kind(
            py, error, kind
        ));
        let text = crate::builtins::exceptions::format_exception_message(
            py,
            obj_from_bits(error).as_ptr().unwrap(),
        );
        assert_eq!(text, message);
        clear_exception(py);
        dec_ref_bits(py, error);
    }

    fn install_scalar_test_method(
        py: &PyToken<'_>,
        class: u64,
        name: &[u8],
        symbol: &str,
        callback: *const (),
        arity: u64,
    ) {
        let name = dynamic_attr_name_bits(py, name).unwrap();
        let function =
            alloc_runtime_function_obj(py, crate::test_named_callable_ref(symbol, callback), arity);
        assert!(!function.is_null());
        let function = MoltObject::from_ptr(function).bits();
        let result = crate::molt_set_attr_name_attached_body(py, class, name, function);
        for value in [result, function, name] {
            dec_ref_bits(py, value);
        }
        assert!(!exception_pending(py));
    }

    extern "C" fn scalar_binary_override(__context: u64, value: u64, _other: u64) -> u64 {
        float_conversion_callback(__context, value)
    }

    #[test]
    fn bounded_index_respects_range_policy_and_retains_callback_storage() {
        let _transaction = crate::test_support::RuntimeTestTransaction::new();
        crate::with_gil_entry_nopanic!(py, {
            let class = conversion_class(py, builtin_classes(py).object, false, true);
            let adapter = plain_instance(py, class);
            for (value, clipped) in [
                (BigInt::from(i64::MAX), isize::MAX),
                (BigInt::from(i64::MIN), isize::MIN),
                (BigInt::from(1) << 65536usize, isize::MAX),
                (BigInt::from(-1) << 65536usize, isize::MIN),
            ] {
                let expected = value.to_i64();
                let bits = bigint_bits(py, value);
                let ptr = obj_from_bits(bits).as_ptr().unwrap();
                let header = unsafe { crate::header_from_obj_ptr(ptr) };
                let before = unsafe { (*header).ref_count_snapshot() };
                reset_callbacks(bits, false);
                for receiver in [bits, adapter] {
                    let unused = || LazyMessage(|| panic!("unexpected index type diagnostic"));
                    assert_eq!(
                        index_ssize_clamped_from_obj(py, receiver, unused()),
                        Some(clipped)
                    );
                    assert_eq!(
                        index_i64_with_overflow(py, receiver, unused(), Some("range exceeded")),
                        expected
                    );
                    if expected.is_none() {
                        assert_error(py, BuiltinExc::IndexError, "range exceeded");
                    }
                    assert!(!exception_pending(py));
                }
                assert_eq!(INDEX_CALLS.load(Ordering::SeqCst), 2);
                assert_eq!(unsafe { (*header).ref_count_snapshot() }, before);
                dec_ref_bits(py, bits);
            }
            reset_callbacks(0, true);
            assert_eq!(sequence_index_i64(py, adapter, "tuple"), None);
            assert_error(py, BuiltinExc::LookupError, "index protocol failure");
            assert_eq!(INDEX_CALLS.load(Ordering::SeqCst), 1);
            dec_ref_bits(py, adapter);
            dec_ref_bits(py, class);
        });
    }

    #[test]
    fn private_index_retains_callback_result_until_public_normalization() {
        let _transaction = crate::test_support::RuntimeTestTransaction::new();
        crate::cpython_abi_hooks::register_cpython_hooks();
        crate::with_gil_entry_nopanic!(py, {
            let _callbacks = std::mem::DropGuard::new(py, |state| {
                reset_callbacks(0, false);
                crate::molt_warnings_resetwarnings_attached_body(state);
            });
            let int_class = conversion_class(py, builtin_classes(py).int, false, true);
            let producer_class = conversion_class(py, builtin_classes(py).object, false, true);
            let producer = plain_instance(py, producer_class);
            let wide = bigint_bits(py, (BigInt::from(1u8) << 100usize) + 13u8);
            let subtype = crate::molt_int_new_attached_body(py, int_class, wide, missing_bits(py));
            let ignore = dynamic_attr_name_bits(py, b"ignore").unwrap();
            crate::molt_warnings_resetwarnings_attached_body(py);
            crate::molt_warnings_simplefilter_attached_body(
                py,
                ignore,
                crate::builtins::exceptions::exception_class_bits(
                    py,
                    BuiltinExc::DeprecationWarning,
                ),
                MoltObject::from_int(0).bits(),
                MoltObject::from_bool(false).bits(),
            );
            dec_ref_bits(py, ignore);
            reset_callbacks(subtype, false);
            let private = index_from_object(py, producer);
            assert_eq!(
                private, subtype,
                "private index must retain the callback's actual owner"
            );
            assert_eq!(INDEX_CALLS.load(Ordering::SeqCst), 1);
            dec_ref_bits(py, private);
            // Exercise the actual ABI provider too; a public operator.index
            // dispatch here would silently discard the subtype before C reads.
            let projected = unsafe {
                (molt_cpython_abi::hooks::hooks_or_stubs().number_unary_op)(
                    molt_cpython_abi::NumberUnaryOp::Index as u32,
                    producer,
                )
            };
            let molt_cpython_abi::hooks::DecodedHandleResult::Ok(projected) = projected.decode()
            else {
                panic!("private index provider failed");
            };
            assert_eq!(projected, subtype);
            dec_ref_bits(py, projected);
            let public = crate::molt_operator_index_attached_body(py, producer);
            assert_eq!(
                public, wide,
                "public index reuses the existing exact payload"
            );
            dec_ref_bits(py, public);
            reset_callbacks(0, true);
            let direct = index_from_object(py, subtype);
            assert_eq!(direct, subtype);
            assert_eq!(INDEX_CALLS.load(Ordering::SeqCst), 0);
            dec_ref_bits(py, direct);
            assert!(!exception_pending(py));
            for input in [wide, subtype] {
                let header =
                    unsafe { crate::header_from_obj_ptr(obj_from_bits(input).as_ptr().unwrap()) };
                let before = unsafe { (*header).ref_count_snapshot() };
                raise_exception::<()>(py, BuiltinExc::LookupError, "existing index error");
                let original =
                    crate::builtins::exceptions::molt_exception_last_pending_attached_body(py);
                let failed = crate::molt_operator_index_attached_body(py, input);
                assert_eq!(failed, MoltObject::none().bits());
                assert_eq!(unsafe { (*header).ref_count_snapshot() }, before);
                let observed =
                    crate::builtins::exceptions::molt_exception_last_pending_attached_body(py);
                assert_eq!(observed, original);
                assert_eq!(INDEX_CALLS.load(Ordering::SeqCst), 0);
                clear_exception(py);
                dec_ref_bits(py, observed);
                dec_ref_bits(py, original);
            }
            for value in [producer, producer_class, subtype, wide, int_class] {
                dec_ref_bits(py, value);
            }
        });
    }

    #[test]
    fn integer_conversion_preserves_exact_owners_and_dispatches_subtypes() {
        let _transaction = crate::test_support::RuntimeTestTransaction::new();
        crate::with_gil_entry_nopanic!(py, {
            let class = conversion_class(py, builtin_classes(py).int, false, true);
            install_scalar_test_method(
                py,
                class,
                b"__int__",
                "float_conversion_callback",
                float_conversion_callback as *const (),
                1,
            );
            let wide = bigint_bits(py, (BigInt::from(1u8) << 100usize) + 3u8);
            for payload in [MoltObject::from_int(42).bits(), wide] {
                let value = crate::molt_int_new_attached_body(py, class, payload, missing_bits(py));
                assert!(!exception_pending(py));
                reset_callbacks(MoltObject::from_int(99).bits(), false);
                let converted = crate::molt_int_from_obj_attached_body(
                    py,
                    value,
                    MoltObject::none().bits(),
                    MoltObject::from_bool(false).bits(),
                );
                assert_eq!(obj_from_bits(converted).as_int(), Some(99));
                assert_eq!(FLOAT_CALLS.load(Ordering::SeqCst), 1);
                assert_eq!(INDEX_CALLS.load(Ordering::SeqCst), 0);
                for operation in [
                    crate::molt_operator_index as unsafe extern "C" fn(u64, u64) -> u64,
                    crate::molt_int_int,
                    crate::molt_int_index,
                ] {
                    let extracted = unsafe { operation(py.attached_context(), value) };
                    assert_eq!(
                        extracted, payload,
                        "base slot reuses the exact payload owner"
                    );
                    dec_ref_bits(py, extracted);
                }
                assert_eq!(INDEX_CALLS.load(Ordering::SeqCst), 0);
                assert_eq!(FLOAT_CALLS.load(Ordering::SeqCst), 1);
                let exact = crate::molt_int_from_obj_attached_body(
                    py,
                    payload,
                    MoltObject::none().bits(),
                    MoltObject::from_bool(false).bits(),
                );
                assert_eq!(exact, payload);
                for owned in [exact, converted, value] {
                    dec_ref_bits(py, owned);
                }
            }
            for base in [builtin_classes(py).float, builtin_classes(py).object] {
                let class = conversion_class(py, base, false, true);
                install_scalar_test_method(
                    py,
                    class,
                    b"__int__",
                    "float_conversion_callback",
                    float_conversion_callback as *const (),
                    1,
                );
                let value = if base == builtin_classes(py).float {
                    crate::molt_float_new_attached_body(
                        py,
                        class,
                        MoltObject::from_float(1.25).bits(),
                    )
                } else {
                    plain_instance(py, class)
                };
                reset_callbacks(MoltObject::from_int(99).bits(), false);
                assert_eq!(
                    int_from_number_protocol(py, value),
                    Some(MoltObject::from_int(99).bits())
                );
                assert_eq!(FLOAT_CALLS.load(Ordering::SeqCst), 1);
                assert_eq!(INDEX_CALLS.load(Ordering::SeqCst), 0);
                reset_callbacks(MoltObject::from_float(2.0).bits(), false);
                assert_eq!(int_from_number_protocol(py, value), None);
                assert_error(
                    py,
                    crate::BuiltinExc::TypeError,
                    "FloatConversionContract.__int__() must return an int, not float",
                );
                assert_eq!(INDEX_CALLS.load(Ordering::SeqCst), 0);
                reset_callbacks(wide, true);
                assert_eq!(int_from_number_protocol(py, value), None);
                assert_error(
                    py,
                    crate::BuiltinExc::RuntimeError,
                    "float protocol failure",
                );
                assert_eq!(INDEX_CALLS.load(Ordering::SeqCst), 0);
                for owned in [value, class] {
                    dec_ref_bits(py, owned);
                }
            }
            reset_callbacks(0, false);
            for owned in [wide, class] {
                dec_ref_bits(py, owned);
            }
        });
    }

    #[test]
    fn integer_trunc_delegation_is_target_versioned_and_warning_precedes_callback() {
        let transaction = crate::test_support::RuntimeTestTransaction::new();
        crate::with_gil_entry_nopanic!(py, {
            let _reset = std::mem::DropGuard::new(py, |state| {
                crate::molt_warnings_resetwarnings_attached_body(state);
            });
            let class = conversion_class(py, builtin_classes(py).object, false, false);
            install_scalar_test_method(
                py,
                class,
                b"__trunc__",
                "float_conversion_callback",
                float_conversion_callback as *const (),
                1,
            );
            let value = plain_instance(py, class);
            let category = crate::builtins::exceptions::exception_class_bits(
                py,
                BuiltinExc::DeprecationWarning,
            );
            let ignore = dynamic_attr_name_bits(py, b"ignore").unwrap();
            let error = dynamic_attr_name_bits(py, b"error").unwrap();
            for minor in [12, 13, 14] {
                transaction.with_target_python_minor(py, minor, || {
                    for (action, raises) in [(ignore, false), (error, true)] {
                        crate::molt_warnings_resetwarnings_attached_body(py);
                        crate::molt_warnings_simplefilter_attached_body(
                            py,
                            action,
                            category,
                            MoltObject::from_int(0).bits(),
                            MoltObject::from_bool(false).bits(),
                        );
                        reset_callbacks(MoltObject::from_int(11).bits(), false);
                        let actual = int_from_number_protocol(py, value);
                        if minor >= 14 {
                            assert_eq!(actual, None);
                            assert!(!exception_pending(py));
                            assert_eq!(FLOAT_CALLS.load(Ordering::SeqCst), 0);
                        } else if raises {
                            assert_eq!(actual, None);
                            assert_error(
                                py,
                                crate::BuiltinExc::DeprecationWarning,
                                "The delegation of int() to __trunc__ is deprecated.",
                            );
                            assert_eq!(FLOAT_CALLS.load(Ordering::SeqCst), 0);
                        } else {
                            assert_eq!(actual, Some(MoltObject::from_int(11).bits()));
                            assert!(!exception_pending(py));
                            assert_eq!(FLOAT_CALLS.load(Ordering::SeqCst), 1);
                        }
                    }
                });
            }
            reset_callbacks(0, false);
            for owned in [value, class, ignore, error] {
                dec_ref_bits(py, owned);
            }
        });
    }

    #[test]
    fn float_conversion_contract_typed_storage_and_exact_identity() {
        let _transaction = crate::test_support::RuntimeTestTransaction::new();
        crate::with_gil_entry_nopanic!(py, {
            let parent = conversion_class(py, builtin_classes(py).float, true, false);
            let class = conversion_class(py, parent, false, false);
            for input in [
                0.0,
                -0.0,
                3.0,
                1.25,
                f64::from_bits(1),
                f64::INFINITY,
                f64::NEG_INFINITY,
                f64::NAN,
            ] {
                let carrier = crate::object::ops::float_result_bits(py, input);
                let value = crate::molt_float_new_attached_body(py, class, carrier);
                assert!(!exception_pending(py));
                let object = obj_from_bits(value);
                assert_eq!(
                    scalar_value_bits(object, ScalarValueKind::Float),
                    Some(carrier)
                );
                assert_eq!(scalar_value_bits(object, ScalarValueKind::Int), None);
                assert!(is_float_extended(object));
                assert!(!is_exact_float(py, value));
                assert_eq!(
                    to_i64(object),
                    None,
                    "tagged float is not an integer carrier"
                );
                reset_callbacks(MoltObject::from_int(99).bits(), true);
                for actual in [
                    as_float_extended(object).unwrap(),
                    float_as_double(py, value).unwrap(),
                ] {
                    if input.is_nan() {
                        assert!(actual.is_nan());
                    } else {
                        assert_eq!(actual.to_bits(), input.to_bits());
                    }
                }
                assert_eq!(FLOAT_CALLS.load(Ordering::SeqCst), 0);
                let hash = crate::object::ops_hash::molt_float_hash_method_attached_body(py, value);
                assert!(!exception_pending(py));
                for value in [hash, value, carrier] {
                    dec_ref_bits(py, value);
                }
            }
            let integer_class = conversion_class(py, builtin_classes(py).int, false, false);
            let large = bigint_bits(py, BigInt::from(1u8) << 80usize);
            for payload in [MoltObject::from_int(42).bits(), large] {
                let value =
                    crate::molt_int_new_attached_body(py, integer_class, payload, missing_bits(py));
                assert_eq!(
                    scalar_value_bits(obj_from_bits(value), ScalarValueKind::Int),
                    Some(payload)
                );
                assert_eq!(
                    scalar_value_bits(obj_from_bits(value), ScalarValueKind::Float),
                    None
                );
                assert_eq!(as_float_extended(obj_from_bits(value)), None);
                assert_eq!(
                    to_bigint(obj_from_bits(value)),
                    to_bigint(obj_from_bits(payload))
                );
                dec_ref_bits(py, value);
            }
            reset_callbacks(0, false);
            for value in [large, integer_class, class, parent] {
                dec_ref_bits(py, value);
            }
        });
    }

    #[test]
    fn float_conversion_contract_ordinary_words_and_unsealed_classes_are_not_scalar_storage() {
        let _transaction = crate::test_support::RuntimeTestTransaction::new();
        crate::with_gil_entry_nopanic!(py, {
            let name = dynamic_attr_name_bits(py, b"ScalarStorageLookalike").unwrap();
            let class = crate::molt_class_new_attached_body(py, name);
            let class_ptr = obj_from_bits(class).as_ptr().unwrap();
            assert_eq!(
                unsafe {
                    crate::object::class_layout::scalar_value_offset(
                        py,
                        class_ptr,
                        ScalarValueKind::Float,
                    )
                },
                None
            );
            assert_error(
                py,
                crate::BuiltinExc::SystemError,
                "scalar class has no matching intrinsic value word",
            );
            let base_result =
                crate::molt_class_set_base_attached_body(py, class, builtin_classes(py).object);
            let slots = dynamic_attr_name_bits(py, b"__slots__").unwrap();
            let field = dynamic_attr_name_bits(py, b"payload").unwrap();
            let declaration = MoltObject::from_ptr(alloc_tuple(py, &[field])).bits();
            unsafe {
                let namespace = obj_from_bits(class_dict_bits(class_ptr)).as_ptr().unwrap();
                assert!(dict_set_in_place(py, namespace, slots, declaration));
                crate::object::class_finish_definition(py, class_ptr).unwrap();
                assert_eq!(
                    crate::object::class_layout::field_at_offset(class_ptr, 0)
                        .unwrap()
                        .kind,
                    crate::object::class_layout::ClassFieldKind::DeclaredSlot,
                );
            }
            let value = plain_instance(py, class);
            let assigned = crate::molt_set_attr_name_attached_body(
                py,
                value,
                field,
                MoltObject::from_float(1.25).bits(),
            );
            assert!(!exception_pending(py));
            assert_eq!(
                scalar_value_bits(obj_from_bits(value), ScalarValueKind::Float),
                None
            );
            assert_eq!(
                scalar_value_bits(obj_from_bits(value), ScalarValueKind::Int),
                None
            );
            assert!(!is_float_extended(obj_from_bits(value)));
            assert_eq!(as_float_extended(obj_from_bits(value)), None);
            for value in [
                assigned,
                value,
                declaration,
                field,
                slots,
                base_result,
                class,
                name,
            ] {
                dec_ref_bits(py, value);
            }
        });
    }

    #[test]
    fn float_conversion_contract_unary_entrypoints_share_payload_and_override_policy() {
        let _transaction = crate::test_support::RuntimeTestTransaction::new();
        crate::with_gil_entry_nopanic!(py, {
            let operations: [(unsafe extern "C" fn(u64, u64) -> u64, bool); 4] = [
                (crate::molt_neg, true),
                (crate::molt_operator_neg, true),
                (crate::molt_pos, false),
                (crate::molt_operator_pos, false),
            ];
            let inherited = conversion_class(py, builtin_classes(py).float, false, false);
            for input in [
                0.0,
                -0.0,
                3.0,
                1.25,
                f64::from_bits(1),
                f64::INFINITY,
                f64::NAN,
            ] {
                let carrier = crate::object::ops::float_result_bits(py, input);
                let value = crate::molt_float_new_attached_body(py, inherited, carrier);
                for receiver in [carrier, value] {
                    for (operation, negate) in operations {
                        let result = unsafe { operation(py.attached_context(), receiver) };
                        assert!(!exception_pending(py));
                        assert!(is_exact_float(py, result));
                        let actual = as_float_extended(obj_from_bits(result)).unwrap();
                        let expected = if negate { -input } else { input };
                        if expected.is_nan() {
                            assert!(actual.is_nan());
                        } else {
                            assert_eq!(actual.to_bits(), expected.to_bits());
                        }
                        dec_ref_bits(py, result);
                    }
                }
                dec_ref_bits(py, value);
                dec_ref_bits(py, carrier);
            }
            dec_ref_bits(py, inherited);
            for base in [builtin_classes(py).int, builtin_classes(py).float] {
                let class = conversion_class(py, base, false, false);
                for name in [b"__neg__".as_slice(), b"__pos__".as_slice()] {
                    install_scalar_test_method(
                        py,
                        class,
                        name,
                        "float_conversion_callback",
                        float_conversion_callback as *const (),
                        1,
                    );
                }
                let value = if base == builtin_classes(py).int {
                    crate::molt_int_new_attached_body(
                        py,
                        class,
                        MoltObject::from_int(42).bits(),
                        missing_bits(py),
                    )
                } else {
                    crate::molt_float_new_attached_body(
                        py,
                        class,
                        MoltObject::from_float(3.0).bits(),
                    )
                };
                for (operation, _) in operations {
                    reset_callbacks(MoltObject::from_int(99).bits(), false);
                    let result = unsafe { operation(py.attached_context(), value) };
                    assert_eq!(obj_from_bits(result).as_int(), Some(99));
                    assert_eq!(FLOAT_CALLS.load(Ordering::SeqCst), 1);
                    dec_ref_bits(py, result);
                    reset_callbacks(MoltObject::none().bits(), true);
                    let result = unsafe { operation(py.attached_context(), value) };
                    assert_error(
                        py,
                        crate::BuiltinExc::RuntimeError,
                        "float protocol failure",
                    );
                    assert_eq!(FLOAT_CALLS.load(Ordering::SeqCst), 1);
                    dec_ref_bits(py, result);
                }
                dec_ref_bits(py, value);
                dec_ref_bits(py, class);
            }
            reset_callbacks(0, false);
        });
    }

    #[test]
    fn float_conversion_contract_sum_range_and_decimal_preserve_subtype_protocols() {
        let _transaction = crate::test_support::RuntimeTestTransaction::new();
        crate::with_gil_entry_nopanic!(py, {
            let class = conversion_class(py, builtin_classes(py).float, false, false);
            let value =
                crate::molt_float_new_attached_body(py, class, MoltObject::from_float(1.0).bits());
            for name in [
                b"__add__".as_slice(),
                b"__radd__".as_slice(),
                b"__eq__".as_slice(),
            ] {
                install_scalar_test_method(
                    py,
                    class,
                    name,
                    "scalar_binary_override",
                    scalar_binary_override as *const (),
                    2,
                );
            }
            let singleton = MoltObject::from_ptr(alloc_tuple(py, &[value])).bits();
            let plain =
                MoltObject::from_ptr(alloc_tuple(py, &[MoltObject::from_float(2.0).bits()])).bits();
            let empty = MoltObject::from_ptr(alloc_tuple(py, &[])).bits();
            for (items, start) in [
                (singleton, MoltObject::from_int(0).bits()),
                (singleton, MoltObject::from_float(2.0).bits()),
                (plain, value),
            ] {
                reset_callbacks(MoltObject::from_int(99).bits(), false);
                let result =
                    crate::object::ops_builtins::molt_sum_builtin_attached_body(py, items, start);
                assert!(!exception_pending(py));
                assert_eq!(obj_from_bits(result).as_int(), Some(99));
                assert_eq!(FLOAT_CALLS.load(Ordering::SeqCst), 1);
                dec_ref_bits(py, result);
            }
            reset_callbacks(MoltObject::from_int(99).bits(), false);
            let result =
                crate::object::ops_builtins::molt_sum_builtin_attached_body(py, empty, value);
            assert_eq!(result, value);
            assert_eq!(FLOAT_CALLS.load(Ordering::SeqCst), 0);
            dec_ref_bits(py, result);

            let range = crate::molt_range_new_attached_body(
                py,
                MoltObject::from_int(0).bits(),
                MoltObject::from_int(3).bits(),
                MoltObject::from_int(1).bits(),
            );
            reset_callbacks(MoltObject::from_bool(false).bits(), false);
            assert_eq!(
                obj_from_bits(crate::molt_contains_attached_body(py, range, value)).as_bool(),
                Some(false)
            );
            assert_eq!(FLOAT_CALLS.load(Ordering::SeqCst), 3);
            reset_callbacks(MoltObject::from_bool(true).bits(), false);
            assert_eq!(
                obj_from_bits(crate::molt_range_count_attached_body(py, range, value)).as_int(),
                Some(3)
            );
            assert_eq!(FLOAT_CALLS.load(Ordering::SeqCst), 3);
            reset_callbacks(MoltObject::from_bool(true).bits(), false);
            assert_eq!(
                obj_from_bits(crate::molt_range_index_attached_body(py, range, value)).as_int(),
                Some(0)
            );
            assert_eq!(FLOAT_CALLS.load(Ordering::SeqCst), 1);

            let format = dynamic_attr_name_bits(py, b"%d").unwrap();
            let rendered = crate::molt_mod_attached_body(py, format, value);
            assert_eq!(
                string_obj_to_owned(obj_from_bits(rendered)).as_deref(),
                Some("1")
            );
            dec_ref_bits(py, rendered);
            install_scalar_test_method(
                py,
                class,
                b"__int__",
                "float_conversion_callback",
                float_conversion_callback as *const (),
                1,
            );
            reset_callbacks(MoltObject::from_int(99).bits(), false);
            let rendered = crate::molt_mod_attached_body(py, format, value);
            assert_eq!(
                string_obj_to_owned(obj_from_bits(rendered)).as_deref(),
                Some("99")
            );
            assert_eq!(FLOAT_CALLS.load(Ordering::SeqCst), 1);
            assert!(!exception_pending(py));
            reset_callbacks(0, false);
            for value in [
                rendered, format, range, empty, plain, singleton, value, class,
            ] {
                dec_ref_bits(py, value);
            }
        });
    }

    #[test]
    fn float_conversion_contract_binary_subtype_dispatch_and_declined_slots() {
        let _transaction = crate::test_support::RuntimeTestTransaction::new();
        crate::with_gil_entry_nopanic!(py, {
            type BinaryOperation = (
                &'static [u8],
                &'static [u8],
                unsafe extern "C" fn(u64, u64, u64) -> u64,
            );
            let operations: [BinaryOperation; 8] = [
                (b"__add__", b"__radd__", crate::molt_add),
                (b"__sub__", b"__rsub__", crate::molt_sub),
                (b"__mul__", b"__rmul__", crate::molt_mul),
                (b"__truediv__", b"__rtruediv__", crate::molt_div),
                (b"__floordiv__", b"__rfloordiv__", crate::molt_floordiv),
                (b"__mod__", b"__rmod__", crate::molt_mod),
                (b"__divmod__", b"__rdivmod__", crate::molt_divmod_builtin),
                (b"__pow__", b"__rpow__", crate::molt_pow),
            ];
            let base = conversion_class(py, builtin_classes(py).float, false, false);
            let base_value =
                crate::molt_float_new_attached_body(py, base, MoltObject::from_float(3.0).bits());
            let heap_value = crate::object::ops::alloc_heap_float(py, 3.0);
            for (forward, reflected, operation) in operations {
                let class = conversion_class(py, base, false, false);
                let value = crate::molt_float_new_attached_body(
                    py,
                    class,
                    MoltObject::from_float(2.0).bits(),
                );
                let inherited = unsafe { operation(py.attached_context(), base_value, value) };
                assert!(
                    !exception_pending(py),
                    "inherited float slot must terminate"
                );
                dec_ref_bits(py, inherited);
                let native = unsafe {
                    operation(
                        py.attached_context(),
                        heap_value,
                        MoltObject::from_int(2).bits(),
                    )
                };
                assert!(!exception_pending(py));
                if forward == b"__divmod__" {
                    unsafe {
                        crate::object::seq_access::with_immutable_tuple_slice(
                            obj_from_bits(native).as_ptr().unwrap(),
                            |items| assert!(items.iter().all(|bits| is_exact_float(py, *bits))),
                        )
                        .unwrap();
                    }
                } else {
                    assert!(
                        is_exact_float(py, native),
                        "integral heap float remains float arithmetic"
                    );
                }
                dec_ref_bits(py, native);
                install_scalar_test_method(
                    py,
                    class,
                    forward,
                    "scalar_binary_override",
                    scalar_binary_override as *const (),
                    2,
                );
                install_scalar_test_method(
                    py,
                    class,
                    reflected,
                    "scalar_binary_override",
                    scalar_binary_override as *const (),
                    2,
                );
                if forward == b"__add__" {
                    reset_callbacks(MoltObject::from_int(99).bits(), false);
                    let result = crate::object::ops_arith::native_slots::float_add_slot(
                        py.attached_context(),
                        value,
                        MoltObject::from_int(1).bits(),
                    );
                    assert!(is_exact_float(py, result));
                    assert_eq!(as_float_extended(obj_from_bits(result)), Some(3.0));
                    assert_eq!(FLOAT_CALLS.load(Ordering::SeqCst), 0);
                    dec_ref_bits(py, result);
                }
                // Covers the direct slot, unrelated-type reflection, and the
                // derived reflected slot's priority over an inherited base slot.
                for (left, right) in [
                    (value, MoltObject::from_int(1).bits()),
                    (MoltObject::from_int(1).bits(), value),
                    (base_value, value),
                ] {
                    reset_callbacks(MoltObject::from_int(99).bits(), false);
                    let result = unsafe { operation(py.attached_context(), left, right) };
                    assert_eq!(obj_from_bits(result).as_int(), Some(99));
                    assert_eq!(FLOAT_CALLS.load(Ordering::SeqCst), 1);
                    assert!(!exception_pending(py));
                    dec_ref_bits(py, result);
                }
                reset_callbacks(not_implemented_bits(py), false);
                let result = unsafe { operation(py.attached_context(), value, value) };
                assert_eq!(FLOAT_CALLS.load(Ordering::SeqCst), 1);
                assert!(
                    exception_pending(py),
                    "declined same-type slot cannot read payload instead"
                );
                let error =
                    crate::builtins::exceptions::molt_exception_last_pending_attached_body(py);
                assert!(crate::builtins::exceptions::exception_matches_kind(
                    py,
                    error,
                    crate::BuiltinExc::TypeError
                ));
                clear_exception(py);
                for value in [error, result, value, class] {
                    dec_ref_bits(py, value);
                }
            }
            for (name, operation) in [
                (
                    b"__isub__".as_slice(),
                    crate::molt_inplace_sub as unsafe extern "C" fn(u64, u64, u64) -> u64,
                ),
                (
                    b"__imul__".as_slice(),
                    crate::molt_inplace_mul as unsafe extern "C" fn(u64, u64, u64) -> u64,
                ),
            ] {
                install_scalar_test_method(
                    py,
                    base,
                    name,
                    "scalar_binary_override",
                    scalar_binary_override as *const (),
                    2,
                );
                reset_callbacks(MoltObject::from_int(99).bits(), false);
                let result = unsafe {
                    operation(
                        py.attached_context(),
                        base_value,
                        MoltObject::from_int(1).bits(),
                    )
                };
                assert_eq!(obj_from_bits(result).as_int(), Some(99));
                assert_eq!(FLOAT_CALLS.load(Ordering::SeqCst), 1);
                assert!(!exception_pending(py));
                dec_ref_bits(py, result);
            }
            reset_callbacks(0, false);
            dec_ref_bits(py, heap_value);
            dec_ref_bits(py, base_value);
            dec_ref_bits(py, base);
        });
    }

    #[test]
    fn float_conversion_contract_integer_admission_is_independent_of_float_carrier() {
        let _transaction = crate::test_support::RuntimeTestTransaction::new();
        crate::with_gil_entry_nopanic!(py, {
            let class = conversion_class(py, builtin_classes(py).float, false, false);
            let inline = MoltObject::from_float(3.0).bits();
            let heap = crate::object::ops::alloc_heap_float(py, 3.0);
            let tagged = crate::molt_float_new_attached_body(py, class, inline);
            for value in [inline, heap, tagged] {
                assert_eq!(index_i64_integral_bits(value), None);
                assert_eq!(index_bigint_integral_bits(value), None);
                let result = crate::molt_inplace_floordiv_attached_body(
                    py,
                    value,
                    MoltObject::from_int(2).bits(),
                );
                assert!(is_exact_float(py, result));
                assert_eq!(as_float_extended(obj_from_bits(result)), Some(1.0));
                dec_ref_bits(py, result);
                for operation in [crate::molt_floordiv, crate::molt_inplace_floordiv] {
                    let failed = unsafe {
                        operation(py.attached_context(), value, MoltObject::from_int(0).bits())
                    };
                    assert_error(
                        py,
                        crate::BuiltinExc::ZeroDivisionError,
                        // CPython 3.14+ (the default target 3.15); 3.12 says
                        // "float floor division by zero".
                        "division by zero",
                    );
                    dec_ref_bits(py, failed);
                }
                let absolute = crate::molt_abs_builtin_attached_body(py, value);
                assert!(is_exact_float(py, absolute));
                dec_ref_bits(py, absolute);
                let rounded = crate::molt_round_attached_body(
                    py,
                    value,
                    MoltObject::from_int(0).bits(),
                    MoltObject::from_int(1).bits(),
                );
                assert!(is_exact_float(py, rounded));
                dec_ref_bits(py, rounded);
                let complex = complex_from_obj_strict(py, obj_from_bits(value))
                    .unwrap()
                    .unwrap();
                assert_eq!(complex.re, 3.0);
                for operation in [crate::molt_bit_or, crate::molt_bit_and, crate::molt_bit_xor] {
                    let failed = unsafe {
                        operation(py.attached_context(), value, MoltObject::from_int(1).bits())
                    };
                    assert!(exception_pending(py));
                    let error =
                        crate::builtins::exceptions::molt_exception_last_pending_attached_body(py);
                    assert!(crate::builtins::exceptions::exception_matches_kind(
                        py,
                        error,
                        crate::BuiltinExc::TypeError
                    ));
                    clear_exception(py);
                    dec_ref_bits(py, error);
                    dec_ref_bits(py, failed);
                }
            }
            install_scalar_test_method(
                py,
                class,
                b"__floordiv__",
                "scalar_binary_override",
                scalar_binary_override as *const (),
                2,
            );
            reset_callbacks(not_implemented_bits(py), false);
            let failed = crate::molt_inplace_floordiv_attached_body(py, tagged, tagged);
            assert_error(
                py,
                crate::BuiltinExc::TypeError,
                "unsupported operand type(s) for //=: 'FloatConversionContract' and 'FloatConversionContract'",
            );
            assert_eq!(FLOAT_CALLS.load(Ordering::SeqCst), 1);
            reset_callbacks(0, false);
            for value in [failed, tagged, heap, class] {
                dec_ref_bits(py, value);
            }
        });
    }

    #[test]
    fn float_conversion_contract_percent_integer_results_reject_all_float_carriers() {
        let _transaction = crate::test_support::RuntimeTestTransaction::new();
        crate::with_gil_entry_nopanic!(py, {
            let float_class = conversion_class(py, builtin_classes(py).float, false, false);
            let inline = MoltObject::from_float(1.0).bits();
            let heap = crate::object::ops::alloc_heap_float(py, 1.0);
            let tagged = crate::molt_float_new_attached_body(py, float_class, inline);
            install_scalar_test_method(
                py,
                float_class,
                b"__int__",
                "float_conversion_callback",
                float_conversion_callback as *const (),
                1,
            );
            let index_class = conversion_class(py, builtin_classes(py).object, false, true);
            let index_value = plain_instance(py, index_class);
            for (receiver, format) in [
                (tagged, b"%d".as_slice()),
                (index_value, b"%d".as_slice()),
                (index_value, b"%x".as_slice()),
                (index_value, b"%c".as_slice()),
            ] {
                let format = dynamic_attr_name_bits(py, format).unwrap();
                for returned in [inline, heap, tagged] {
                    reset_callbacks(returned, false);
                    let failed = crate::molt_mod_attached_body(py, format, receiver);
                    assert!(exception_pending(py));
                    let error =
                        crate::builtins::exceptions::molt_exception_last_pending_attached_body(py);
                    assert!(crate::builtins::exceptions::exception_matches_kind(
                        py,
                        error,
                        crate::BuiltinExc::TypeError
                    ));
                    assert_eq!(
                        FLOAT_CALLS.load(Ordering::SeqCst) + INDEX_CALLS.load(Ordering::SeqCst),
                        1
                    );
                    clear_exception(py);
                    dec_ref_bits(py, error);
                    dec_ref_bits(py, failed);
                }
                dec_ref_bits(py, format);
            }
            reset_callbacks(0, false);
            for value in [index_value, index_class, tagged, heap, float_class] {
                dec_ref_bits(py, value);
            }
        });
    }

    #[test]
    fn inherited_float_descriptors_read_the_payload_without_conversion_callbacks() {
        let _transaction = crate::test_support::RuntimeTestTransaction::new();
        crate::with_gil_entry_nopanic!(py, {
            let class = conversion_class(py, builtin_classes(py).float, true, false);
            for (input, integer, hex) in [
                (0.0, true, "0x0.0p+0"),
                (-0.0, true, "-0x0.0p+0"),
                (1.25, false, "0x1.4000000000000p+0"),
                (f64::from_bits(1), false, "0x0.0000000000001p-1022"),
                (f64::INFINITY, false, "inf"),
                (f64::NAN, false, "nan"),
            ] {
                let input_bits = crate::object::ops::float_result_bits(py, input);
                let value = crate::molt_float_new_attached_body(py, class, input_bits);
                assert!(!exception_pending(py));
                reset_callbacks(MoltObject::from_int(99).bits(), true);
                for descriptor in [crate::molt_float_float, crate::molt_float_conjugate] {
                    let result = unsafe { descriptor(py.attached_context(), value) };
                    let actual = as_float_extended(obj_from_bits(result)).unwrap();
                    assert!(is_exact_float(py, result));
                    if input.is_nan() {
                        assert!(actual.is_nan());
                    } else {
                        assert_eq!(actual.to_bits(), input.to_bits());
                    }
                    dec_ref_bits(py, result);
                }
                assert_eq!(
                    crate::molt_float_is_integer_attached_body(py, value),
                    MoltObject::from_bool(integer).bits(),
                );
                let rendered = crate::molt_float_hex_attached_body(py, value);
                assert_eq!(
                    string_obj_to_owned(obj_from_bits(rendered)).as_deref(),
                    Some(hex)
                );
                dec_ref_bits(py, rendered);
                let ratio = crate::molt_float_as_integer_ratio_attached_body(py, value);
                if input.is_nan() {
                    assert_error(
                        py,
                        crate::BuiltinExc::ValueError,
                        "cannot convert NaN to integer ratio",
                    );
                } else if input.is_infinite() {
                    assert_error(
                        py,
                        crate::BuiltinExc::OverflowError,
                        "cannot convert Infinity to integer ratio",
                    );
                } else if input == 0.0 || input == 1.25 {
                    let expected = if input == 0.0 { [0, 1] } else { [5, 4] };
                    let ptr = obj_from_bits(ratio).as_ptr().unwrap();
                    let actual = unsafe {
                        crate::object::seq_access::with_immutable_tuple_slice(ptr, |items| {
                            items
                                .iter()
                                .map(|bits| obj_from_bits(*bits).as_int().unwrap())
                                .collect::<Vec<_>>()
                        })
                    }
                    .unwrap();
                    assert_eq!(actual, expected);
                }
                dec_ref_bits(py, ratio);
                assert!(!exception_pending(py));
                assert_eq!(FLOAT_CALLS.load(Ordering::SeqCst), 0);
                dec_ref_bits(py, value);
                dec_ref_bits(py, input_bits);
            }
            // A conversion protocol alone never admits an unrelated receiver
            // to the float descriptor's storage contract.
            let unrelated = conversion_class(py, builtin_classes(py).object, true, false);
            let value = plain_instance(py, unrelated);
            reset_callbacks(MoltObject::from_float(1.25).bits(), false);
            // The call of the descriptor refuses the receiver. The body behind it
            // asks no more, so the test calls what Python calls. The texts are
            // those of CPython 3.12 to 3.15.
            for (method, message) in [
                (
                    "__float__",
                    "descriptor '__float__' requires a 'float' object but received a \
                     'FloatConversionContract'",
                ),
                (
                    "conjugate",
                    "descriptor 'conjugate' for 'float' objects doesn't apply to a \
                     'FloatConversionContract' object",
                ),
                (
                    "is_integer",
                    "descriptor 'is_integer' for 'float' objects doesn't apply to a \
                     'FloatConversionContract' object",
                ),
                (
                    "as_integer_ratio",
                    "descriptor 'as_integer_ratio' for 'float' objects doesn't apply to a \
                     'FloatConversionContract' object",
                ),
                (
                    "hex",
                    "descriptor 'hex' for 'float' objects doesn't apply to a \
                     'FloatConversionContract' object",
                ),
            ] {
                let name = dynamic_attr_name_bits(py, method.as_bytes()).unwrap();
                let descriptor =
                    crate::molt_get_attr_name_attached_body(py, builtin_classes(py).float, name);
                assert!(!exception_pending(py));
                let result = unsafe { crate::call_callable1(py, descriptor, value) };
                assert_error(py, crate::BuiltinExc::TypeError, message);
                for bits in [name, descriptor, result] {
                    dec_ref_bits(py, bits);
                }
            }
            assert_eq!(FLOAT_CALLS.load(Ordering::SeqCst), 0);
            reset_callbacks(0, false);
            for value in [value, unrelated, class] {
                dec_ref_bits(py, value);
            }
        });
    }

    fn assert_scalar_rendered_text(py: &PyToken<'_>, rendered: u64, expected: &str) {
        assert!(!exception_pending(py));
        assert_eq!(
            string_obj_to_owned(obj_from_bits(rendered)).as_deref(),
            Some(expected),
        );
        dec_ref_bits(py, rendered);
    }

    #[test]
    fn float_conversion_contract_integral_projection_borrows_one_validated_carrier() {
        let _transaction = crate::test_support::RuntimeTestTransaction::new();
        crate::with_gil_entry_nopanic!(py, {
            let class = conversion_class(py, builtin_classes(py).int, true, true);
            let small = MoltObject::from_int(42).bits();
            let boolean = MoltObject::from_bool(true).bits();
            let large = bigint_bits(py, BigInt::from(1u8) << 80usize);
            for bits in [small, boolean, large] {
                assert_eq!(index_integral_payload_bits(bits), Some(bits));
            }
            assert_eq!(index_i64_integral_bits(boolean), Some(1));
            assert_eq!(index_bigint_integral_bits(boolean), Some(BigInt::from(1u8)));
            let wrapped = crate::molt_int_new_attached_body(py, class, large, missing_bits(py));
            let nested = crate::molt_int_new_attached_body(py, class, small, missing_bits(py));
            let heap_float = crate::object::ops::alloc_heap_float(py, 1.0);
            reset_callbacks(0, true);
            assert_eq!(index_integral_payload_bits(wrapped), Some(large));
            assert_eq!(index_i64_integral_bits(wrapped), None);
            assert_eq!(
                index_bigint_integral_bits(wrapped),
                Some(BigInt::from(1u8) << 80usize)
            );
            assert_eq!(index_integral_payload_bits(nested), Some(small));
            assert_eq!(index_i64_integral_bits(nested), Some(42));
            let offset = unsafe {
                crate::object::class_layout::scalar_value_offset(
                    py,
                    obj_from_bits(class).as_ptr().unwrap(),
                    ScalarValueKind::Int,
                )
            }
            .unwrap();
            let ptr = obj_from_bits(wrapped).as_ptr().unwrap();
            for invalid in [
                MoltObject::from_float(1.0).bits(),
                heap_float,
                nested,
                MoltObject::none().bits(),
            ] {
                unsafe {
                    crate::object::accessors::object_field_set_ptr_raw(py, ptr, offset, invalid)
                }
                .expect("scalar field assignment succeeds");
                assert!(!exception_pending(py));
                assert_eq!(
                    scalar_value_bits(obj_from_bits(wrapped), ScalarValueKind::Int),
                    Some(invalid)
                );
                assert_eq!(index_integral_payload_bits(wrapped), None);
                assert_eq!(index_i64_integral_bits(wrapped), None);
                assert_eq!(index_bigint_integral_bits(wrapped), None);
            }
            unsafe { crate::object::accessors::object_field_set_ptr_raw(py, ptr, offset, large) }
                .expect("scalar field restoration succeeds");
            assert_eq!(index_integral_payload_bits(wrapped), Some(large));
            assert_eq!(FLOAT_CALLS.load(Ordering::SeqCst), 0);
            assert_eq!(INDEX_CALLS.load(Ordering::SeqCst), 0);
            assert!(!exception_pending(py));
            reset_callbacks(0, false);
            for value in [wrapped, nested, heap_float, large, class] {
                dec_ref_bits(py, value);
            }
        });
    }

    #[test]
    fn float_conversion_contract_integer_formatting_shares_payload_admission() {
        let _transaction = crate::test_support::RuntimeTestTransaction::new();
        crate::with_gil_entry_nopanic!(py, {
            let class = conversion_class(py, builtin_classes(py).int, true, true);
            let small = MoltObject::from_int(42).bits();
            let large = bigint_bits(py, BigInt::from(1u8) << 80usize);
            let renderers: [unsafe extern "C" fn(u64, u64, u64) -> u64; 2] =
                [crate::molt_string_format, crate::molt_format_builtin];
            for (payload, spec, expected) in [
                (small, "d", "42"),
                (small, "b", "101010"),
                (small, "o", "52"),
                (small, "x", "2a"),
                (small, "X", "2A"),
                (small, "c", "*"),
                (small, "n", "42"),
                (small, ">6", "    42"),
                (large, "d", "1208925819614629174706176"),
                (large, "x", "100000000000000000000"),
                (large, ">26", " 1208925819614629174706176"),
            ] {
                let value = crate::molt_int_new_attached_body(py, class, payload, missing_bits(py));
                let spec = dynamic_attr_name_bits(py, spec.as_bytes()).unwrap();
                for receiver in [payload, value] {
                    for render in renderers {
                        reset_callbacks(0, true);
                        assert_scalar_rendered_text(
                            py,
                            unsafe { render(py.attached_context(), receiver, spec) },
                            expected,
                        );
                        assert_eq!(FLOAT_CALLS.load(Ordering::SeqCst), 0);
                        assert_eq!(INDEX_CALLS.load(Ordering::SeqCst), 0);
                    }
                }
                dec_ref_bits(py, spec);
                dec_ref_bits(py, value);
            }
            // A conversion protocol alone does not admit arbitrary objects to
            // a native numeric __format__ implementation.
            reset_callbacks(0, false);
            let unrelated = conversion_class(py, builtin_classes(py).object, true, false);
            let value = plain_instance(py, unrelated);
            let spec = dynamic_attr_name_bits(py, b".2f").unwrap();
            for render in renderers {
                reset_callbacks(MoltObject::from_float(2.5).bits(), false);
                let failed = unsafe { render(py.attached_context(), value, spec) };
                assert_error(
                    py,
                    crate::BuiltinExc::TypeError,
                    "unsupported format string passed to FloatConversionContract.__format__",
                );
                assert_eq!(FLOAT_CALLS.load(Ordering::SeqCst), 0);
                dec_ref_bits(py, failed);
            }
            reset_callbacks(0, false);
            for value in [spec, value, unrelated, large, class] {
                dec_ref_bits(py, value);
            }
        });
    }

    #[test]
    fn float_conversion_contract_scalar_default_formatting_preserves_overrides() {
        let _transaction = crate::test_support::RuntimeTestTransaction::new();
        crate::with_gil_entry_nopanic!(py, {
            let int_class = conversion_class(py, builtin_classes(py).int, true, true);
            let float_class = conversion_class(py, builtin_classes(py).float, true, true);
            let large = bigint_bits(py, BigInt::from(1u8) << 80usize);
            let integer = crate::molt_int_new_attached_body(py, int_class, large, missing_bits(py));
            let floating = crate::molt_float_new_attached_body(
                py,
                float_class,
                MoltObject::from_float(-0.0).bits(),
            );
            let empty = dynamic_attr_name_bits(py, b"").unwrap();
            let custom = dynamic_attr_name_bits(py, b"scalar-rendered").unwrap();
            let unary: [unsafe extern "C" fn(u64, u64) -> u64; 2] =
                [crate::molt_repr_builtin, crate::molt_str_from_obj];
            let renderers: [unsafe extern "C" fn(u64, u64, u64) -> u64; 2] =
                [crate::molt_string_format, crate::molt_format_builtin];
            for (class, value, spec, expected) in [
                (int_class, integer, "d", "1208925819614629174706176"),
                (float_class, floating, ".1f", "-0.0"),
            ] {
                for render in unary {
                    reset_callbacks(0, true);
                    assert_scalar_rendered_text(
                        py,
                        unsafe { render(py.attached_context(), value) },
                        expected,
                    );
                    assert_eq!(FLOAT_CALLS.load(Ordering::SeqCst), 0);
                    assert_eq!(INDEX_CALLS.load(Ordering::SeqCst), 0);
                }
                for render in renderers {
                    reset_callbacks(0, true);
                    assert_scalar_rendered_text(
                        py,
                        unsafe { render(py.attached_context(), value, empty) },
                        expected,
                    );
                    assert_eq!(FLOAT_CALLS.load(Ordering::SeqCst), 0);
                    assert_eq!(INDEX_CALLS.load(Ordering::SeqCst), 0);
                }
                if class == float_class {
                    for code in ["d", "x"] {
                        let spec = dynamic_attr_name_bits(py, code.as_bytes()).unwrap();
                        for render in renderers {
                            reset_callbacks(0, true);
                            let failed = unsafe { render(py.attached_context(), value, spec) };
                            let message = format!(
                                "Unknown format code '{code}' for object of type 'FloatConversionContract'"
                            );
                            assert_error(py, crate::BuiltinExc::ValueError, &message);
                            assert_eq!(FLOAT_CALLS.load(Ordering::SeqCst), 0);
                            assert_eq!(INDEX_CALLS.load(Ordering::SeqCst), 0);
                            dec_ref_bits(py, failed);
                        }
                        dec_ref_bits(py, spec);
                    }
                }
                install_scalar_test_method(
                    py,
                    class,
                    b"__repr__",
                    "float_conversion_callback",
                    float_conversion_callback as *const (),
                    1,
                );
                for render in unary {
                    reset_callbacks(custom, false);
                    assert_scalar_rendered_text(
                        py,
                        unsafe { render(py.attached_context(), value) },
                        "scalar-rendered",
                    );
                    assert_eq!(FLOAT_CALLS.load(Ordering::SeqCst), 1);
                }
                for render in renderers {
                    reset_callbacks(custom, false);
                    assert_scalar_rendered_text(
                        py,
                        unsafe { render(py.attached_context(), value, empty) },
                        "scalar-rendered",
                    );
                    assert_eq!(FLOAT_CALLS.load(Ordering::SeqCst), 1);
                }
                // Generic formatting consults __format__. Its declaring base
                // implementation keeps the payload receiver for nonempty specs.
                install_scalar_test_method(
                    py,
                    class,
                    b"__format__",
                    "scalar_binary_override",
                    scalar_binary_override as *const (),
                    2,
                );
                let spec = dynamic_attr_name_bits(py, spec.as_bytes()).unwrap();
                reset_callbacks(custom, false);
                assert_scalar_rendered_text(
                    py,
                    crate::molt_format_builtin_attached_body(py, value, spec),
                    "scalar-rendered",
                );
                assert_eq!(FLOAT_CALLS.load(Ordering::SeqCst), 1);
                reset_callbacks(0, true);
                assert_scalar_rendered_text(
                    py,
                    crate::molt_string_format_attached_body(py, value, spec),
                    expected,
                );
                assert_eq!(FLOAT_CALLS.load(Ordering::SeqCst), 0);
                assert_eq!(INDEX_CALLS.load(Ordering::SeqCst), 0);
                dec_ref_bits(py, spec);
                install_scalar_test_method(
                    py,
                    class,
                    b"__str__",
                    "index_conversion_callback",
                    index_conversion_callback as *const (),
                    1,
                );
                reset_callbacks(custom, false);
                assert_scalar_rendered_text(
                    py,
                    crate::molt_string_format_attached_body(py, value, empty),
                    "scalar-rendered",
                );
                assert_eq!(FLOAT_CALLS.load(Ordering::SeqCst), 0);
                assert_eq!(INDEX_CALLS.load(Ordering::SeqCst), 1);
                reset_callbacks(0, true);
                let failed = crate::molt_string_format_attached_body(py, value, empty);
                assert_error(py, crate::BuiltinExc::LookupError, "index protocol failure");
                assert_eq!(FLOAT_CALLS.load(Ordering::SeqCst), 0);
                assert_eq!(INDEX_CALLS.load(Ordering::SeqCst), 1);
                dec_ref_bits(py, failed);
            }
            reset_callbacks(0, false);
            for value in [
                custom,
                empty,
                floating,
                integer,
                large,
                float_class,
                int_class,
            ] {
                dec_ref_bits(py, value);
            }
        });
    }

    #[test]
    fn float_conversion_contract_format_slots_and_pending_errors() {
        let _transaction = crate::test_support::RuntimeTestTransaction::new();
        crate::with_gil_entry_nopanic!(py, {
            let class = conversion_class(py, builtin_classes(py).int, true, true);
            let huge = bigint_bits(py, BigInt::from(1u8) << 4096usize);
            let spec = dynamic_attr_name_bits(py, b".2f").unwrap();
            let percent = dynamic_attr_name_bits(py, b"%.2f").unwrap();
            for payload in [MoltObject::from_int(42).bits(), huge] {
                let value = crate::molt_int_new_attached_body(py, class, payload, missing_bits(py));
                assert_eq!(
                    scalar_value_bits(obj_from_bits(value), ScalarValueKind::Int),
                    Some(payload)
                );
                assert_eq!(type_of_bits(py, value), class);
                let renderers: [unsafe extern "C" fn(u64, u64, u64) -> u64; 2] =
                    [crate::molt_string_format, crate::molt_format_builtin];
                for render in renderers {
                    reset_callbacks(MoltObject::from_float(2.5).bits(), false);
                    let rendered = unsafe { render(py.attached_context(), value, spec) };
                    assert_eq!(
                        string_obj_to_owned(obj_from_bits(rendered)).as_deref(),
                        Some("2.50")
                    );
                    assert_eq!(FLOAT_CALLS.load(Ordering::SeqCst), 1);
                    assert_eq!(INDEX_CALLS.load(Ordering::SeqCst), 0);
                    dec_ref_bits(py, rendered);
                    reset_callbacks(MoltObject::from_float(2.5).bits(), true);
                    let failed = unsafe { render(py.attached_context(), value, spec) };
                    assert_error(
                        py,
                        crate::BuiltinExc::RuntimeError,
                        "float protocol failure",
                    );
                    assert_eq!(FLOAT_CALLS.load(Ordering::SeqCst), 1);
                    assert_eq!(INDEX_CALLS.load(Ordering::SeqCst), 0);
                    dec_ref_bits(py, failed);
                }
                reset_callbacks(MoltObject::from_float(2.5).bits(), false);
                let rendered = crate::molt_mod_attached_body(py, percent, value);
                assert_eq!(
                    string_obj_to_owned(obj_from_bits(rendered)).as_deref(),
                    Some("2.50")
                );
                assert_eq!(FLOAT_CALLS.load(Ordering::SeqCst), 1);
                dec_ref_bits(py, rendered);
                dec_ref_bits(py, value);
            }
            let inherited = conversion_class(py, builtin_classes(py).int, false, true);
            let value = crate::molt_int_new_attached_body(
                py,
                inherited,
                MoltObject::from_int(42).bits(),
                missing_bits(py),
            );
            reset_callbacks(MoltObject::from_int(99).bits(), true);
            let method = unsafe {
                crate::builtins::attr::lookup_special_method(py, value, crate::NameId::DunderFloat)
                    .into_result()
            }
            .expect("special lookup succeeds")
            .unwrap();
            let converted = unsafe { call_callable0(py, method) };
            assert_eq!(as_float_extended(obj_from_bits(converted)), Some(42.0));
            assert!(is_exact_float(py, converted));
            assert!(!exception_pending(py));
            assert_eq!(INDEX_CALLS.load(Ordering::SeqCst), 0);
            for value in [
                converted, method, value, inherited, huge, class, spec, percent,
            ] {
                dec_ref_bits(py, value);
            }
        });
    }

    #[test]
    fn float_conversion_contract_c_api_managed_subclass_identity_and_policy() {
        let _transaction = crate::test_support::RuntimeTestTransaction::new();
        crate::cpython_abi_hooks::register_cpython_hooks();
        crate::with_gil_entry_nopanic!(py, {
            use molt_cpython_abi::{
                OwnedHandleResult,
                api::{abstract_number, errors, numbers, refcount},
                bridge::GLOBAL_BRIDGE,
            };
            for base in [builtin_classes(py).int, builtin_classes(py).float] {
                let class = conversion_class(py, base, true, true);
                let value = if base == builtin_classes(py).int {
                    crate::molt_int_new_attached_body(
                        py,
                        class,
                        MoltObject::from_int(42).bits(),
                        missing_bits(py),
                    )
                } else {
                    crate::molt_float_new_attached_body(
                        py,
                        class,
                        MoltObject::from_float(1.25).bits(),
                    )
                };
                inc_ref_bits(py, value);
                let op =
                    unsafe { GLOBAL_BRIDGE.owned_result_to_pyobj(OwnedHandleResult::ok(value)) };
                assert!(!op.is_null());
                reset_callbacks(MoltObject::from_float(6.25).bits(), false);
                let result = unsafe { abstract_number::PyNumber_Float(op) };
                assert!(!result.is_null());
                assert_eq!(unsafe { numbers::PyFloat_AsDouble(result) }, 6.25);
                assert_eq!(unsafe { numbers::PyFloat_CheckExact(result) }, 1);
                assert_eq!(FLOAT_CALLS.load(Ordering::SeqCst), 1);
                unsafe { refcount::Py_DECREF(result) };
                reset_callbacks(MoltObject::from_float(6.25).bits(), false);
                let expected = if base == builtin_classes(py).float {
                    1.25
                } else {
                    6.25
                };
                assert_eq!(unsafe { numbers::PyFloat_AsDouble(op) }, expected);
                assert_eq!(
                    FLOAT_CALLS.load(Ordering::SeqCst),
                    u64::from(base != builtin_classes(py).float)
                );
                assert_eq!(INDEX_CALLS.load(Ordering::SeqCst), 0);
                assert!(unsafe { errors::PyErr_Occurred() }.is_null());
                unsafe { refcount::Py_DECREF(op) };
                dec_ref_bits(py, value);
                dec_ref_bits(py, class);
            }
            let exact = crate::object::ops::float_result_bits(py, f64::NAN);
            let copied = crate::molt_float_from_obj_attached_body(py, exact);
            assert_eq!(copied, exact);
            let subclass = conversion_class(py, builtin_classes(py).float, false, false);
            let value = crate::molt_float_new_attached_body(py, subclass, exact);
            let copied_subclass = crate::molt_float_float_attached_body(py, value);
            assert!(
                as_float_extended(obj_from_bits(copied_subclass))
                    .unwrap()
                    .is_nan()
            );
            assert!(is_exact_float(py, copied_subclass));
            assert_ne!(copied_subclass, value);
            for value in [copied_subclass, value, subclass, copied, exact] {
                dec_ref_bits(py, value);
            }
        });
    }

    static NATIVE_FLOAT_FAILURE: std::sync::atomic::AtomicUsize =
        std::sync::atomic::AtomicUsize::new(0);

    unsafe extern "C" fn native_float_failure(
        _op: *mut molt_cpython_abi::abi_types::PyObject,
    ) -> *mut molt_cpython_abi::abi_types::PyObject {
        let error = NATIVE_FLOAT_FAILURE.load(Ordering::SeqCst)
            as *mut molt_cpython_abi::abi_types::PyObject;
        unsafe {
            molt_cpython_abi::api::refcount::Py_INCREF(error);
            molt_cpython_abi::api::errors::PyErr_SetRaisedException(error);
        }
        std::ptr::null_mut()
    }

    unsafe extern "C" fn native_index_forbidden(
        _op: *mut molt_cpython_abi::abi_types::PyObject,
    ) -> *mut molt_cpython_abi::abi_types::PyObject {
        INDEX_CALLS.fetch_add(1, Ordering::SeqCst);
        std::ptr::null_mut()
    }

    #[test]
    fn float_conversion_contract_c_api_foreign_callback_error_identity() {
        let _transaction = crate::test_support::RuntimeTestTransaction::new();
        crate::cpython_abi_hooks::register_cpython_hooks();
        crate::with_gil_entry_nopanic!(_py, {
            use molt_cpython_abi::{
                abi_types::*,
                api::{abstract_number, errors, numbers, refcount},
            };
            unsafe {
                errors::PyErr_SetString(
                    (&raw mut PyExc_TypeError).cast(),
                    c"preserve native float failure".as_ptr(),
                );
                let failure = errors::PyErr_GetRaisedException();
                let failure_owner = refcount::OwnedPyObject::from_owned(failure);
                assert!(!failure.is_null());
                let failure_slot = std::mem::DropGuard::new((), |()| {
                    NATIVE_FLOAT_FAILURE.store(0, Ordering::SeqCst);
                });
                NATIVE_FLOAT_FAILURE.store(failure as usize, Ordering::SeqCst);
                INDEX_CALLS.store(0, Ordering::SeqCst);
                let mut methods: PyNumberMethods = std::mem::zeroed();
                methods.nb_float = Some(native_float_failure);
                methods.nb_index = Some(native_index_forbidden);
                let mut ty: PyTypeObject = std::mem::zeroed();
                ty.ob_base.ob_base.refcount.set(IMMORTAL_REFCNT);
                ty.ob_base.ob_base.ob_type = &raw mut PyType_Type;
                ty.tp_name = c"NativeFloatFailure".as_ptr();
                ty.tp_as_number = &raw mut methods;
                let mut op = PyObject::new(1, &mut ty);
                assert_eq!(numbers::PyFloat_AsDouble(&mut op), -1.0);
                let raised = errors::PyErr_GetRaisedException();
                let raised_owner = refcount::OwnedPyObject::from_owned(raised);
                assert_eq!(raised, failure);
                drop(raised_owner);
                assert!(abstract_number::PyNumber_Float(&mut op).is_null());
                let raised = errors::PyErr_GetRaisedException();
                let raised_owner = refcount::OwnedPyObject::from_owned(raised);
                assert_eq!(raised, failure);
                drop(raised_owner);
                assert_eq!(INDEX_CALLS.load(Ordering::SeqCst), 0);
                drop(failure_slot);
                drop(failure_owner);
            }
        });
    }

    #[test]
    fn float_conversion_contract_mixed_arithmetic_preserves_overflow() {
        let _transaction = crate::test_support::RuntimeTestTransaction::new();
        crate::with_gil_entry_nopanic!(py, {
            let operations: &[unsafe extern "C" fn(u64, u64, u64) -> u64] = &[
                crate::molt_add,
                crate::molt_sub,
                crate::molt_inplace_sub,
                crate::molt_mul,
                crate::molt_inplace_mul,
                crate::molt_div,
                crate::molt_floordiv,
                crate::molt_mod,
                crate::molt_divmod_builtin,
            ];
            for sign in [1, -1] {
                let huge = bigint_bits(py, BigInt::from(sign) << 4096usize);
                for number in [1.5, 0.0, f64::INFINITY, f64::NAN] {
                    let float = crate::object::ops::float_result_bits(py, number);
                    for operation in operations {
                        for (lhs, rhs) in [(huge, float), (float, huge)] {
                            let result = unsafe { operation(py.attached_context(), lhs, rhs) };
                            assert_error(
                                py,
                                crate::BuiltinExc::OverflowError,
                                "int too large to convert to float",
                            );
                            dec_ref_bits(py, result);
                        }
                    }
                    dec_ref_bits(py, float);
                }
                dec_ref_bits(py, huge);
            }
            let finite = bigint_bits(py, BigInt::from(10u8).pow(300));
            for number in [1.5, f64::INFINITY, f64::NEG_INFINITY, f64::NAN] {
                let float = crate::object::ops::float_result_bits(py, number);
                for (lhs, rhs) in [(finite, float), (float, finite)] {
                    let result = crate::molt_add_attached_body(py, lhs, rhs);
                    assert!(!exception_pending(py));
                    let value = to_f64(obj_from_bits(result)).unwrap();
                    assert!(value == number + 1e300 || (value.is_nan() && number.is_nan()));
                    dec_ref_bits(py, result);
                }
                dec_ref_bits(py, float);
            }
            dec_ref_bits(py, finite);
        });
    }

    #[test]
    fn float_conversion_contract_constructor_and_as_double_subclass_policies() {
        let _transaction = crate::test_support::RuntimeTestTransaction::new();
        crate::with_gil_entry_nopanic!(py, {
            let class = conversion_class(py, builtin_classes(py).float, true, false);
            let value =
                crate::molt_float_new_attached_body(py, class, MoltObject::from_float(1.25).bits());
            assert!(!exception_pending(py));
            reset_callbacks(MoltObject::from_float(2.5).bits(), false);
            assert_eq!(float_as_double(py, value), Some(1.25));
            assert_eq!(FLOAT_CALLS.load(Ordering::SeqCst), 0);
            let constructed = crate::molt_float_from_obj_attached_body(py, value);
            assert_eq!(as_float_extended(obj_from_bits(constructed)), Some(2.5));
            assert_eq!(FLOAT_CALLS.load(Ordering::SeqCst), 1);
            let from_number =
                crate::molt_float_from_number_attached_body(py, builtin_classes(py).float, value);
            assert_eq!(as_float_extended(obj_from_bits(from_number)), Some(1.25));
            assert_eq!(FLOAT_CALLS.load(Ordering::SeqCst), 1);
            for bits in [constructed, from_number, value, class] {
                dec_ref_bits(py, bits);
            }

            let class = conversion_class(py, builtin_classes(py).int, true, true);
            let value = crate::molt_int_new_attached_body(
                py,
                class,
                MoltObject::from_int(1).bits(),
                missing_bits(py),
            );
            assert!(!exception_pending(py));
            reset_callbacks(MoltObject::from_float(3.5).bits(), false);
            assert_eq!(float_as_double(py, value), Some(3.5));
            assert_eq!(FLOAT_CALLS.load(Ordering::SeqCst), 1);
            assert_eq!(INDEX_CALLS.load(Ordering::SeqCst), 0);
            dec_ref_bits(py, value);
            dec_ref_bits(py, class);
        });
    }

    #[test]
    fn float_conversion_contract_protocol_order_errors_and_integer_overflow() {
        let _transaction = crate::test_support::RuntimeTestTransaction::new();
        crate::with_gil_entry_nopanic!(py, {
            let class = conversion_class(py, builtin_classes(py).object, true, true);
            let value = plain_instance(py, class);
            reset_callbacks(MoltObject::from_int(4).bits(), true);
            assert_eq!(float_as_double(py, value), None);
            assert_error(
                py,
                crate::BuiltinExc::RuntimeError,
                "float protocol failure",
            );
            assert_eq!(FLOAT_CALLS.load(Ordering::SeqCst), 1);
            assert_eq!(INDEX_CALLS.load(Ordering::SeqCst), 0);
            reset_callbacks(MoltObject::from_int(4).bits(), false);
            assert_eq!(float_as_double(py, value), None);
            assert_error(
                py,
                crate::BuiltinExc::TypeError,
                "FloatConversionContract.__float__() must return a float, not int",
            );
            assert_eq!(INDEX_CALLS.load(Ordering::SeqCst), 0);
            dec_ref_bits(py, value);
            dec_ref_bits(py, class);

            let class = conversion_class(py, builtin_classes(py).object, false, true);
            let value = plain_instance(py, class);
            reset_callbacks(MoltObject::from_float(1.5).bits(), false);
            assert_eq!(float_as_double(py, value), None);
            assert_error(
                py,
                crate::BuiltinExc::TypeError,
                "FloatConversionContract.__index__() must return an int, not float",
            );
            reset_callbacks(MoltObject::from_int(4).bits(), true);
            assert_eq!(float_as_double(py, value), None);
            assert_error(py, crate::BuiltinExc::LookupError, "index protocol failure");
            let huge = bigint_bits(py, BigInt::from(1u8) << 4096usize);
            reset_callbacks(huge, false);
            for input in [huge, value] {
                assert_eq!(float_as_double(py, input), None);
                assert_error(
                    py,
                    crate::BuiltinExc::OverflowError,
                    "int too large to convert to float",
                );
            }
            for bits in [huge, value, class] {
                dec_ref_bits(py, bits);
            }
            for number in [f64::INFINITY, f64::NEG_INFINITY, f64::NAN] {
                let value = crate::object::ops::float_result_bits(py, number);
                let converted = float_as_double(py, value).unwrap();
                assert!(converted == number || (converted.is_nan() && number.is_nan()));
                dec_ref_bits(py, value);
            }
        });
    }

    #[test]
    fn float_conversion_contract_strict_subclass_warnings_can_raise() {
        let _transaction = crate::test_support::RuntimeTestTransaction::new();
        crate::with_gil_entry_nopanic!(py, {
            let _reset = std::mem::DropGuard::new(py, |py| {
                crate::molt_warnings_resetwarnings_attached_body(py);
            });
            crate::molt_warnings_resetwarnings_attached_body(py);
            let category = crate::builtins::exceptions::exception_class_bits(
                py,
                BuiltinExc::DeprecationWarning,
            );
            let float_class = conversion_class(py, builtin_classes(py).float, false, false);
            let returned = crate::molt_float_new_attached_body(
                py,
                float_class,
                MoltObject::from_float(4.25).bits(),
            );
            let class = conversion_class(py, builtin_classes(py).object, true, false);
            let value = plain_instance(py, class);
            let ignore = dynamic_attr_name_bits(py, b"ignore").unwrap();
            crate::molt_warnings_simplefilter_attached_body(
                py,
                ignore,
                category,
                MoltObject::from_int(0).bits(),
                MoltObject::from_bool(false).bits(),
            );
            reset_callbacks(returned, false);
            assert_eq!(float_as_double(py, value), Some(4.25));
            assert!(!exception_pending(py));
            let error = dynamic_attr_name_bits(py, b"error").unwrap();
            crate::molt_warnings_simplefilter_attached_body(
                py,
                error,
                category,
                MoltObject::from_int(0).bits(),
                MoltObject::from_bool(false).bits(),
            );
            assert_eq!(float_as_double(py, value), None);
            assert_error(
                py,
                crate::BuiltinExc::DeprecationWarning,
                "FloatConversionContract.__float__() must return a float, not FloatConversionContract.  The ability to return an instance of a strict subclass of float is deprecated, and may be removed in a future version of Python.",
            );
            for bits in [returned, float_class, value, class, ignore, error] {
                dec_ref_bits(py, bits);
            }

            let class = conversion_class(py, builtin_classes(py).object, false, true);
            let value = plain_instance(py, class);
            reset_callbacks(MoltObject::from_bool(true).bits(), false);
            assert_eq!(float_as_double(py, value), None);
            assert_error(
                py,
                crate::BuiltinExc::DeprecationWarning,
                "FloatConversionContract.__index__() must return an int, not bool.  The ability to return an instance of a strict subclass of int is deprecated, and may be removed in a future version of Python.",
            );
            dec_ref_bits(py, value);
            dec_ref_bits(py, class);
        });
    }
}

#[cfg(test)]
mod complex_arith_tests {
    use super::*;

    const INF: f64 = f64::INFINITY;
    const NAN: f64 = f64::NAN;

    fn c(re: f64, im: f64) -> ComplexOperand {
        ComplexOperand::Complex(ComplexParts { re, im })
    }

    fn r(value: f64) -> ComplexOperand {
        ComplexOperand::Real(value)
    }

    /// `c_powi`, against CPython 3.12's exact results: `(2+3j)**2` is
    /// `(-5+12j)` by multiplication, where the polar formula rounds to
    /// `(-4.999999999999999+11.999999999999998j)`.
    #[test]
    fn integral_complex_powers_multiply_as_cpython_does() {
        let x = ComplexParts { re: 2.0, im: 3.0 };
        identical(complex_powi(x, 2, false), -5.0, 12.0);
        identical(complex_powi(x, 3, false), -46.0, 9.0);
        identical(complex_powi(x, 0, false), 1.0, 0.0);
        let y = ComplexParts { re: 1.0, im: 1.0 };
        identical(complex_powi(y, -2, false), 0.0, -0.5);
        assert!(complex_powi(ComplexParts { re: 0.0, im: 0.0 }, -1, false).is_none());
    }

    /// `assertComplexesAreIdentical`: NaNs match NaNs, zeros match by sign.
    fn identical(actual: Option<ComplexParts>, re: f64, im: f64) {
        let actual = actual.expect("a quotient, not a zero division");
        for (got, want) in [(actual.re, re), (actual.im, im)] {
            if want.is_nan() {
                assert!(got.is_nan(), "{actual:?} != ({re}, {im})");
            } else {
                assert_eq!(got.to_bits(), want.to_bits(), "{actual:?} != ({re}, {im})");
            }
        }
    }

    // Expected values: CPython 3.14 Lib/test/test_complex.py.
    #[test]
    fn mixed_mode_keeps_signed_zeros_from_3_14() {
        let (add, sub) = (ComplexArith::Add, ComplexArith::Sub);
        let (mul, div) = (ComplexArith::Mul, ComplexArith::TrueDiv);
        identical(complex_arith(add, c(-0.0, -0.0), r(-0.0), true), -0.0, -0.0);
        identical(complex_arith(add, r(-0.0), c(-0.0, -0.0), true), -0.0, -0.0);
        identical(complex_arith(sub, c(-0.0, -0.0), r(0.0), true), -0.0, -0.0);
        identical(complex_arith(sub, r(-0.0), c(0.0, 0.0), true), -0.0, -0.0);
        for (k, re, im) in [
            (2.0, INF, 2.0),
            (INF, INF, INF),
            (0.0, NAN, 0.0),
            (-0.0, NAN, -0.0),
        ] {
            identical(complex_arith(mul, c(INF, 1.0), r(k), true), re, im);
            identical(complex_arith(mul, r(k), c(INF, 1.0), true), re, im);
        }
        identical(complex_arith(div, c(INF, NAN), r(2.0), true), INF, NAN);
        identical(complex_arith(div, r(1.0), c(1.0, 2.0), true), 0.2, -0.4);
        identical(complex_arith(div, r(1.0), c(2.0, -1.0), true), 0.4, 0.2);
        identical(complex_arith(div, r(INF), c(1.0, 0.0), true), INF, NAN);
        identical(complex_arith(div, r(INF), c(0.0, 1.0), true), NAN, -INF);
        identical(complex_arith(div, r(1.0), c(INF, INF), true), 0.0, -0.0);
        identical(complex_arith(div, r(1.0), c(-INF, INF), true), -0.0, -0.0);
        identical(complex_arith(div, r(1.0), c(INF, NAN), true), 0.0, -0.0);
        identical(complex_arith(div, r(1.0), c(NAN, INF), true), 0.0, -0.0);
        identical(complex_arith(div, r(INF), c(NAN, INF), true), NAN, NAN);
    }

    // Before 3.14 the real operand is `complex(x, 0.0)` (IEEE-754: -0.0 + 0.0
    // is 0.0, and INF * 0.0 is NaN).
    #[test]
    fn real_operand_is_a_complex_with_zero_imaginary_before_3_14() {
        identical(
            complex_arith(ComplexArith::Add, c(-0.0, -0.0), r(-0.0), false),
            -0.0,
            0.0,
        );
        identical(
            complex_arith(ComplexArith::Add, r(1.0), c(1.0, -0.0), false),
            2.0,
            0.0,
        );
        identical(
            complex_arith(ComplexArith::Mul, c(INF, 1.0), r(2.0), false),
            INF,
            NAN,
        );
    }

    #[test]
    fn annex_g_recovery_from_3_14_only() {
        let mul = ComplexArith::Mul;
        for (z, w, re, im) in [
            ((1e300, 1.0), (INF, INF), NAN, INF),
            ((1e300, 1.0), (NAN, INF), -INF, INF),
            ((1e300, 1.0), (INF, NAN), INF, INF),
            ((INF, 1.0), (NAN, INF), NAN, INF),
            ((NAN, 1.0), (1.0, INF), -INF, NAN),
            ((1e200, NAN), (1e200, NAN), INF, NAN),
            ((NAN, 1e200), (NAN, 1e200), -INF, NAN),
            ((NAN, NAN), (NAN, NAN), NAN, NAN),
        ] {
            identical(complex_arith(mul, c(z.0, z.1), c(w.0, w.1), true), re, im);
            identical(complex_arith(mul, c(w.0, w.1), c(z.0, z.1), true), re, im);
        }
        identical(
            complex_arith(mul, c(1e300, 1.0), c(NAN, INF), false),
            NAN,
            NAN,
        );
        let div = ComplexArith::TrueDiv;
        for (z, w, re, im) in [
            ((INF, 1.0), (0.0, 1.0), NAN, -INF),
            ((INF, -INF), (1.0, 0.0), INF, -INF),
            ((INF, INF), (0.0, 1.0), INF, -INF),
            ((1.0, 1.0), (INF, INF), 0.0, 0.0),
            ((1.0, 1.0), (-INF, INF), 0.0, -0.0),
            ((1.0, 1.0), (-INF, -INF), -0.0, 0.0),
            ((INF, 1.0), (INF, INF), NAN, NAN),
            ((0.0, 0.0), (NAN, 0.0), NAN, NAN),
        ] {
            identical(complex_arith(div, c(z.0, z.1), c(w.0, w.1), true), re, im);
        }
        identical(
            complex_arith(div, c(INF, -INF), c(1.0, 0.0), false),
            NAN,
            NAN,
        );
    }

    #[test]
    fn smith_division_avoids_spurious_overflow() {
        // CPython's check_div(complex(1e200, 1e200), 1+0j): the textbook
        // formula overflows its denominator.
        identical(
            complex_arith(ComplexArith::TrueDiv, c(1e200, 1e200), c(1.0, 0.0), false),
            1e200,
            1e200,
        );
        identical(
            complex_arith(
                ComplexArith::TrueDiv,
                c(1e300, 1e300),
                c(1e300, 1e300),
                false,
            ),
            1.0,
            0.0,
        );
    }

    #[test]
    fn zero_divisors() {
        for py314 in [false, true] {
            assert!(
                complex_arith(ComplexArith::TrueDiv, c(1.0, 1.0), c(0.0, 0.0), py314).is_none()
            );
            assert!(complex_arith(ComplexArith::TrueDiv, r(1.0), c(0.0, -0.0), py314).is_none());
            assert!(complex_arith(ComplexArith::TrueDiv, c(1.0, 1.0), r(0.0), py314).is_none());
        }
    }
}

#[cfg(test)]
mod integer_byte_emission_tests {
    use super::*;

    #[test]
    fn borrowed_integer_encoder_preserves_fixed_width_bytes_and_status() {
        let values = [
            i128::MIN,
            -(1i128 << 96) - 1,
            -(1i128 << 64),
            -32769,
            -32768,
            -256,
            -129,
            -128,
            -1,
            0,
            1,
            127,
            128,
            255,
            256,
            (1i128 << 30) + 3,
            (1i128 << 64) + 0x1234,
            i128::MAX,
        ];
        for value in values {
            let big = BigInt::from(value);
            let raw = value.to_le_bytes();
            for len in 0..=20 {
                for little in [false, true] {
                    for (signed, empty_signed) in [
                        (false, EmptySignedBytes::AllowMinusOne),
                        (true, EmptySignedBytes::AllowMinusOne),
                        (false, EmptySignedBytes::RequireSignBit),
                        (true, EmptySignedBytes::RequireSignBit),
                    ] {
                        let mut out = [0xa5; 20];
                        let expected_status = if value < 0 && !signed {
                            INT_BYTES_NEGATIVE_UNSIGNED
                        } else if len == 0 {
                            if value == 0
                                || signed
                                    && value == -1
                                    && empty_signed == EmptySignedBytes::AllowMinusOne
                            {
                                INT_BYTES_OK
                            } else {
                                INT_BYTES_OVERFLOW
                            }
                        } else if len >= 16
                            || if signed {
                                value >= -(1i128 << (len * 8 - 1))
                                    && value < (1i128 << (len * 8 - 1))
                            } else {
                                (value as u128) < (1u128 << (len * 8))
                            }
                        {
                            INT_BYTES_OK
                        } else {
                            INT_BYTES_OVERFLOW
                        };
                        assert_eq!(
                            bigint_to_bytes(&big, &mut out[..len], little, signed, empty_signed),
                            expected_status
                        );
                        for (index, actual) in out.iter().copied().enumerate() {
                            let expected =
                                if index >= len || expected_status == INT_BYTES_NEGATIVE_UNSIGNED {
                                    0xa5
                                } else {
                                    let low_index = if little { index } else { len - 1 - index };
                                    raw.get(low_index).copied().unwrap_or(if value < 0 {
                                        255
                                    } else {
                                        0
                                    })
                                };
                            assert_eq!(
                                actual, expected,
                                "value={value} len={len} little={little} signed={signed} index={index}"
                            );
                        }
                    }
                }
            }
        }
        // More than i128, with a literal byte pattern and carry across empty limbs.
        let source = [0u8, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 1];
        let positive = BigInt::from_bytes_le(Sign::Plus, &source);
        let negative = -&positive;
        let mut out = [0xa5; 17];
        assert_eq!(
            bigint_to_bytes(
                &negative,
                &mut out,
                true,
                true,
                EmptySignedBytes::RequireSignBit
            ),
            INT_BYTES_OK
        );
        assert_eq!(out, [0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 255]);
        assert_eq!(
            bigint_to_bytes(
                &positive,
                &mut out,
                false,
                false,
                EmptySignedBytes::RequireSignBit
            ),
            INT_BYTES_OK
        );
        assert_eq!(out, [1, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0]);
    }
}
