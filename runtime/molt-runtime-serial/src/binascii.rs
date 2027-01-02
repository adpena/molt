use crate::base_n::{self, DecodeRules, Failure, Ignored};
use crate::bridge::*;
use molt_cpython_abi as abi;
use molt_runtime_capi::{
    BufferAcquireError, ByteInput, NativeObjectOwner, retire_native_reference,
};
use molt_runtime_core::prelude::*;

/// Argument Clinic's shared ascii_buffer converter, used by every a2b decoder.
/// Exact immutable bytes reuse their owner; mutable exporters retain one lease.
enum AsciiInput<'py> {
    Text(String),
    Buffer(ByteInput<'py>),
}

impl<'py> AsciiInput<'py> {
    fn acquire(py: &'py PyToken, bits: u64) -> Result<Self, u64> {
        if let Some(text) = string_obj_to_owned(obj_from_bits(bits)) {
            if !text.is_ascii() {
                return Err(raise_exception::<_>(
                    py,
                    BuiltinExc::ValueError,
                    "string argument should contain only ASCII characters",
                ));
            }
            return Ok(Self::Text(text));
        }
        let input = match unsafe { ByteInput::acquire(py, bits) } {
            Ok(input) => input,
            // Projection/allocation failures precede the CPython converter's
            // exporter call and must retain their selected exception.
            Err(BufferAcquireError::Preparation) => return Err(MoltObject::none().bits()),
            Err(BufferAcquireError::Exporter) => {
                return Err(Self::invalid(py, bits, "bytes, buffer or ASCII string"));
            }
        };
        if !input.is_c_contiguous() {
            return Err(Self::invalid(py, bits, "a contiguous buffer"));
        }
        Ok(Self::Buffer(input))
    }

    fn invalid(py: &PyToken, bits: u64, expected: &str) -> u64 {
        let label = type_name(py, TypeNameForm::TpName100, bits);
        replace_exception(
            py,
            BuiltinExc::TypeError,
            &format!("argument should be {expected}, not '{label}'"),
        )
    }

    // Borrow only after all Python conversions have completed. A mutable
    // exporter may change bytes during a later argument's truth conversion.
    unsafe fn bytes<'a>(&'a self, py: &'a PyToken) -> &'a [u8] {
        match self {
            Self::Text(text) => text.as_bytes(),
            Self::Buffer(input) => unsafe { input.bytes(py) },
        }
    }
}

fn alloc_bytes_or_oom(_py: &PyToken, data: &[u8], context: &str) -> u64 {
    let ptr = alloc_bytes(_py, data);
    if ptr.is_null() {
        let msg = format!("{context}: out of memory");
        return raise_exception::<_>(_py, BuiltinExc::MemoryError, &msg);
    }
    MoltObject::from_ptr(ptr).bits()
}

fn hex_nibble(b: u8) -> Option<u8> {
    match b {
        b'0'..=b'9' => Some(b - b'0'),
        b'a'..=b'f' => Some(b - b'a' + 10),
        b'A'..=b'F' => Some(b - b'A' + 10),
        _ => None,
    }
}

/// SIMD-accelerated hex decoding: converts hex string to bytes.
/// Validates that all characters are valid hex digits and processes
/// 32 hex chars (16 output bytes) per SIMD iteration.
/// Returns None if any non-hex character is found.
fn simd_hex_decode(input: &[u8]) -> Option<Vec<u8>> {
    if !input.len().is_multiple_of(2) {
        return None;
    }
    let mut out: Vec<u8> = Vec::with_capacity(input.len() / 2);
    let mut i = 0usize;

    #[cfg(target_arch = "aarch64")]
    {
        unsafe {
            use std::arch::aarch64::*;
            while i + 32 <= input.len() {
                let lo_chars = vld1q_u8(input.as_ptr().add(i));
                let hi_chars = vld1q_u8(input.as_ptr().add(i + 16));
                // Deinterleave: separate hi-nibble chars and lo-nibble chars
                let pairs = vuzpq_u8(lo_chars, hi_chars);
                let hi_nibble_chars = pairs.0; // chars at even positions (hi nibbles)
                let lo_nibble_chars = pairs.1; // chars at odd positions (lo nibbles)
                // Convert ASCII hex chars to nibble values using range checks
                let hi_vals = hex_chars_to_nibbles_neon(hi_nibble_chars);
                let lo_vals = hex_chars_to_nibbles_neon(lo_nibble_chars);
                // Check for invalid (0xFF sentinel)
                let invalid_hi = vceqq_u8(hi_vals, vdupq_n_u8(0xFF));
                let invalid_lo = vceqq_u8(lo_vals, vdupq_n_u8(0xFF));
                let any_invalid = vorrq_u8(invalid_hi, invalid_lo);
                if vmaxvq_u8(any_invalid) != 0 {
                    return None; // Contains non-hex chars
                }
                // Combine nibbles: (hi << 4) | lo
                let result = vorrq_u8(vshlq_n_u8(hi_vals, 4), lo_vals);
                let len = out.len();
                out.set_len(len + 16);
                vst1q_u8(out.as_mut_ptr().add(len), result);
                i += 32;
            }
        }
    }

    #[cfg(target_arch = "x86_64")]
    {
        unsafe {
            use std::arch::x86_64::*;
            while i + 32 <= input.len() {
                let lo_block = _mm_loadu_si128(input.as_ptr().add(i) as *const __m128i);
                let hi_block = _mm_loadu_si128(input.as_ptr().add(i + 16) as *const __m128i);
                // The first character of each pair is the low byte of its 16-bit
                // lane. Every x86_64 processor has these SSE2 instructions.
                let first = _mm_set1_epi16(0x00FF);
                let hi_nibble_chars = _mm_packus_epi16(
                    _mm_and_si128(lo_block, first),
                    _mm_and_si128(hi_block, first),
                );
                let lo_nibble_chars =
                    _mm_packus_epi16(_mm_srli_epi16(lo_block, 8), _mm_srli_epi16(hi_block, 8));
                let hi_vals = hex_chars_to_nibbles_sse2(hi_nibble_chars);
                let lo_vals = hex_chars_to_nibbles_sse2(lo_nibble_chars);
                // Check for 0xFF sentinel
                let sentinel = _mm_set1_epi8(0xFFu8 as i8);
                let hi_bad = _mm_cmpeq_epi8(hi_vals, sentinel);
                let lo_bad = _mm_cmpeq_epi8(lo_vals, sentinel);
                let any_bad = _mm_or_si128(hi_bad, lo_bad);
                if _mm_movemask_epi8(any_bad) != 0 {
                    return None;
                }
                // Mask off the high bits that leaked from slli_epi16
                let nibble_mask = _mm_set1_epi8(0x0F);
                let hi_shifted =
                    _mm_and_si128(_mm_slli_epi16(hi_vals, 4), _mm_set1_epi8(0xF0u8 as i8));
                let lo_masked = _mm_and_si128(lo_vals, nibble_mask);
                let result = _mm_or_si128(hi_shifted, lo_masked);
                let len = out.len();
                out.set_len(len + 16);
                _mm_storeu_si128(out.as_mut_ptr().add(len) as *mut __m128i, result);
                i += 32;
            }
        }
    }

    #[cfg(target_arch = "wasm32")]
    {
        unsafe {
            use std::arch::wasm32::*;
            while i + 32 <= input.len() {
                let lo_block = v128_load(input.as_ptr().add(i) as *const v128);
                let hi_block = v128_load(input.as_ptr().add(i + 16) as *const v128);
                // Deinterleave: separate hi-nibble and lo-nibble chars
                let hi_nibble_chars =
                    i8x16_shuffle::<0, 2, 4, 6, 8, 10, 12, 14, 16, 18, 20, 22, 24, 26, 28, 30>(
                        lo_block, hi_block,
                    );
                let lo_nibble_chars =
                    i8x16_shuffle::<1, 3, 5, 7, 9, 11, 13, 15, 17, 19, 21, 23, 25, 27, 29, 31>(
                        lo_block, hi_block,
                    );
                let hi_vals = hex_chars_to_nibbles_wasm32(hi_nibble_chars);
                let lo_vals = hex_chars_to_nibbles_wasm32(lo_nibble_chars);
                // Check for 0xFF sentinel
                let sentinel = u8x16_splat(0xFF);
                let hi_bad = u8x16_eq(hi_vals, sentinel);
                let lo_bad = u8x16_eq(lo_vals, sentinel);
                let any_bad = v128_or(hi_bad, lo_bad);
                if u8x16_bitmask(any_bad) != 0 {
                    return None;
                }
                let hi_shifted = v128_and(u16x8_shl(hi_vals, 4), u8x16_splat(0xF0));
                let lo_masked = v128_and(lo_vals, u8x16_splat(0x0F));
                let result = v128_or(hi_shifted, lo_masked);
                let len = out.len();
                out.set_len(len + 16);
                v128_store(out.as_mut_ptr().add(len) as *mut v128, result);
                i += 32;
            }
        }
    }

    // Scalar tail
    while i < input.len() {
        let hi = hex_nibble(input[i])?;
        let lo = hex_nibble(input[i + 1])?;
        out.push((hi << 4) | lo);
        i += 2;
    }
    Some(out)
}

/// Decode digit by digit: from 3.15 `ignored` bytes may stand anywhere.
fn hex_decode(input: &[u8], ignored: &Ignored) -> Result<Vec<u8>, Failure> {
    let mut output = Vec::with_capacity(input.len() / 2);
    let mut high = None;
    for &byte in input {
        let Some(digit) = hex_nibble(byte) else {
            if ignored.contains(byte) {
                continue;
            }
            return Err("Non-hexadecimal digit found".into());
        };
        match high.take() {
            None => high = Some(digit),
            Some(high) => output.push(high << 4 | digit),
        }
    }
    match high {
        None => Ok(output),
        Some(_) => Err("Odd number of hexadecimal digits".into()),
    }
}

/// Wasm32 helper: convert hex ASCII chars to nibble values (0-15),
/// returning 0xFF for invalid characters.
#[cfg(target_arch = "wasm32")]
#[inline(always)]
unsafe fn hex_chars_to_nibbles_wasm32(chars: std::arch::wasm32::v128) -> std::arch::wasm32::v128 {
    use std::arch::wasm32::*;
    let zero = u8x16_splat(b'0');
    let nine = u8x16_splat(b'9');
    let a_lower = u8x16_splat(b'a');
    let f_lower = u8x16_splat(b'f');
    let a_upper = u8x16_splat(b'A');
    let f_upper = u8x16_splat(b'F');
    let invalid = u8x16_splat(0xFF);

    let is_digit = v128_and(u8x16_ge(chars, zero), u8x16_le(chars, nine));
    let digit_val = u8x16_sub(chars, zero);

    let is_lower = v128_and(u8x16_ge(chars, a_lower), u8x16_le(chars, f_lower));
    let lower_val = u8x16_add(u8x16_sub(chars, a_lower), u8x16_splat(10));

    let is_upper = v128_and(u8x16_ge(chars, a_upper), u8x16_le(chars, f_upper));
    let upper_val = u8x16_add(u8x16_sub(chars, a_upper), u8x16_splat(10));

    let result = v128_bitselect(digit_val, invalid, is_digit);
    let result = v128_bitselect(lower_val, result, is_lower);
    v128_bitselect(upper_val, result, is_upper)
}

/// NEON helper: convert hex ASCII chars to nibble values (0-15),
/// returning 0xFF for invalid characters.
#[cfg(target_arch = "aarch64")]
#[inline(always)]
unsafe fn hex_chars_to_nibbles_neon(
    chars: std::arch::aarch64::uint8x16_t,
) -> std::arch::aarch64::uint8x16_t {
    unsafe {
        use std::arch::aarch64::*;
        let zero = vdupq_n_u8(b'0');
        let nine = vdupq_n_u8(b'9');
        let a_lower = vdupq_n_u8(b'a');
        let f_lower = vdupq_n_u8(b'f');
        let a_upper = vdupq_n_u8(b'A');
        let f_upper = vdupq_n_u8(b'F');
        let invalid = vdupq_n_u8(0xFF);

        // Check digit range: '0'-'9' → subtract '0'
        let is_digit = vandq_u8(vcgeq_u8(chars, zero), vcleq_u8(chars, nine));
        let digit_val = vsubq_u8(chars, zero);

        // Check lowercase range: 'a'-'f' → subtract 'a' + 10
        let is_lower = vandq_u8(vcgeq_u8(chars, a_lower), vcleq_u8(chars, f_lower));
        let lower_val = vaddq_u8(vsubq_u8(chars, a_lower), vdupq_n_u8(10));

        // Check uppercase range: 'A'-'F' → subtract 'A' + 10
        let is_upper = vandq_u8(vcgeq_u8(chars, a_upper), vcleq_u8(chars, f_upper));
        let upper_val = vaddq_u8(vsubq_u8(chars, a_upper), vdupq_n_u8(10));

        // Select: digit → digit_val, lower → lower_val, upper → upper_val, else → 0xFF
        let result = vbslq_u8(is_digit, digit_val, invalid);
        let result = vbslq_u8(is_lower, lower_val, result);
        vbslq_u8(is_upper, upper_val, result)
    }
}

/// SSE2 helper: convert hex ASCII chars to nibble values (0-15),
/// returning 0xFF for invalid characters.
#[cfg(target_arch = "x86_64")]
#[inline(always)]
unsafe fn hex_chars_to_nibbles_sse2(
    chars: std::arch::x86_64::__m128i,
) -> std::arch::x86_64::__m128i {
    unsafe {
        use std::arch::x86_64::*;
        let zero_char = _mm_set1_epi8(b'0' as i8);
        let a_lower = _mm_set1_epi8(b'a' as i8);
        let a_upper = _mm_set1_epi8(b'A' as i8);
        let invalid = _mm_set1_epi8(0xFFu8 as i8);

        // Digit check: chars >= '0' && chars <= '9'
        let ge_zero = _mm_cmpgt_epi8(chars, _mm_set1_epi8((b'0' - 1) as i8));
        let le_nine = _mm_cmpgt_epi8(_mm_set1_epi8((b'9' + 1) as i8), chars);
        let is_digit = _mm_and_si128(ge_zero, le_nine);
        let digit_val = _mm_sub_epi8(chars, zero_char);

        // Lowercase check: 'a'-'f'
        let ge_a = _mm_cmpgt_epi8(chars, _mm_set1_epi8((b'a' - 1) as i8));
        let le_f = _mm_cmpgt_epi8(_mm_set1_epi8((b'f' + 1) as i8), chars);
        let is_lower = _mm_and_si128(ge_a, le_f);
        let lower_val = _mm_add_epi8(_mm_sub_epi8(chars, a_lower), _mm_set1_epi8(10));

        // Uppercase check: 'A'-'F'
        let ge_upper = _mm_cmpgt_epi8(chars, _mm_set1_epi8((b'A' - 1) as i8));
        let le_upper = _mm_cmpgt_epi8(_mm_set1_epi8((b'F' + 1) as i8), chars);
        let is_upper = _mm_and_si128(ge_upper, le_upper);
        let upper_val = _mm_add_epi8(_mm_sub_epi8(chars, a_upper), _mm_set1_epi8(10));

        // Blend: start with invalid, override with matches
        let result = _mm_or_si128(
            _mm_and_si128(is_digit, digit_val),
            _mm_andnot_si128(is_digit, invalid),
        );
        let result = _mm_or_si128(
            _mm_and_si128(is_lower, lower_val),
            _mm_andnot_si128(is_lower, result),
        );
        _mm_or_si128(
            _mm_and_si128(is_upper, upper_val),
            _mm_andnot_si128(is_upper, result),
        )
    }
}

/// CPython's `binascii.a2b_uu` (Modules/binascii.c). The first byte gives the
/// decoded length; a missing or line-ending byte decodes as zero, as CPython
/// 3.12 reads its buffer's NUL terminator for an empty input. Later versions
/// refuse an empty input before this step.
fn uu_decode(ascii: &[u8]) -> Result<Vec<u8>, &'static str> {
    let (&length_byte, mut rest) = ascii.split_first().unwrap_or((&0, &[]));
    let mut remaining = usize::from(length_byte.wrapping_sub(b' ') & 0o77);
    let mut out = Vec::with_capacity(remaining);
    let mut leftchar = 0u32;
    let mut leftbits = 0u32;
    while remaining > 0 {
        let value = match rest.split_first() {
            None | Some((b'\n' | b'\r', _)) => 0,
            // '`' (space + 64) also encodes zero.
            Some((&byte, _)) if (b' '..=b' ' + 64).contains(&byte) => (byte - b' ') & 0o77,
            Some(_) => return Err("Illegal char"),
        };
        rest = rest.get(1..).unwrap_or(&[]);
        leftchar = (leftchar << 6) | u32::from(value);
        leftbits += 6;
        if leftbits >= 8 {
            leftbits -= 8;
            out.push((leftchar >> leftbits) as u8);
            leftchar &= (1 << leftbits) - 1;
            remaining -= 1;
        }
    }
    if rest
        .iter()
        .any(|&byte| !matches!(byte, b' ' | b'`' | b'\n' | b'\r'))
    {
        return Err("Trailing garbage");
    }
    Ok(out)
}

/// One uuencoded line. `zero` is the character of the digit zero.
fn uu_encode(input: &[u8], zero: u8) -> Result<Vec<u8>, &'static str> {
    if input.len() > 45 {
        return Err("At most 45 bytes at once");
    }
    let mut alphabet = *base_n::UU;
    alphabet[0] = zero;
    let mut line = vec![alphabet[input.len()]];
    line.extend(base_n::encode::<64, 3, 4>(input, &alphabet, Some(zero), 0));
    line.push(b'\n');
    Ok(line)
}

fn qp_decode(input: &[u8], header: bool) -> Vec<u8> {
    let mut output = Vec::with_capacity(input.len());
    let mut rest = input;
    loop {
        let marker = if header {
            memchr::memchr2(b'=', b'_', rest)
        } else {
            memchr::memchr(b'=', rest)
        };
        let Some(at) = marker else {
            output.extend_from_slice(rest);
            return output;
        };
        output.extend_from_slice(&rest[..at]);
        let escape = rest[at] == b'=';
        rest = &rest[at + 1..];
        if !escape {
            output.push(b' ');
            continue;
        }
        match *rest {
            [] => return output,
            // A soft line break ends at the newline.
            [b'\n' | b'\r', ..] => {
                let end = memchr::memchr(b'\n', rest).map_or(rest.len(), |end| end + 1);
                rest = &rest[end..];
            }
            // Old encoders wrote "==" for "=".
            [b'=', ..] => {
                output.push(b'=');
                rest = &rest[1..];
            }
            _ => {
                let byte = match *rest {
                    [high, low, ..] => hex_nibble(high).zip(hex_nibble(low)),
                    _ => None,
                };
                if let Some((high, low)) = byte {
                    output.push(high << 4 | low);
                    rest = &rest[2..];
                } else {
                    output.push(b'=');
                }
            }
        }
    }
}

fn qp_encode(input: &[u8], quotetabs: bool, istext: bool, header: bool) -> Vec<u8> {
    const LINE: usize = 76;
    fn quote(output: &mut Vec<u8>, byte: u8) {
        const HEX: &[u8; 16] = b"0123456789ABCDEF";
        output.extend_from_slice(&[
            b'=',
            HEX[usize::from(byte >> 4)],
            HEX[usize::from(byte & 15)],
        ]);
    }
    // The first line end decides the form of every line end in the result.
    let crlf = memchr::memchr(b'\n', input).is_some_and(|at| at > 0 && input[at - 1] == b'\r');
    let (soft_break, newline): (&[u8], &[u8]) = if crlf {
        (b"=\r\n", b"\r\n")
    } else {
        (b"=\n", b"\n")
    };
    let mut output = Vec::with_capacity(input.len() + input.len() / 2);
    let (mut column, mut index) = (0, 0);
    while let Some(&byte) = input.get(index) {
        let next = input.get(index + 1).copied();
        index += 1;
        let blank = matches!(byte, b' ' | b'\t');
        let line_end = matches!(byte, b'\r' | b'\n');
        let quoted = byte > b'~'
            || byte == b'='
            || (header && byte == b'_')
            // A line that is only "." ends an SMTP message.
            || (byte == b'.' && column == 0 && matches!(next, None | Some(b'\n' | b'\r' | 0)))
            || (line_end && !istext)
            || (blank && (quotetabs || next.is_none()))
            || (byte < b' ' && !blank && !line_end);
        if quoted {
            if column + 3 >= LINE {
                output.extend_from_slice(soft_break);
                column = 0;
            }
            quote(&mut output, byte);
            column += 3;
        } else if byte == b'\n' || (byte == b'\r' && next == Some(b'\n')) {
            if let Some(&last @ (b' ' | b'\t')) = output.last() {
                output.pop();
                quote(&mut output, last);
            }
            output.extend_from_slice(newline);
            column = 0;
            index += usize::from(byte == b'\r');
        } else {
            if next.is_some_and(|next| next != b'\n') && column + 1 >= LINE {
                output.extend_from_slice(soft_break);
                column = 0;
            }
            column += 1;
            output.push(if header && byte == b' ' { b'_' } else { byte });
        }
    }
    output
}

pub fn molt_binascii_error_type_attached_body(_py: &molt_runtime_core::PyToken) -> u64 {
    molt_runtime_core::with_attached_entry!(_py, _py, {
        molt_runtime_core::rt_exception_class(_py, BuiltinExc::BinasciiError)
    })
}

pub fn molt_binascii_incomplete_type_attached_body(_py: &molt_runtime_core::PyToken) -> u64 {
    molt_runtime_core::with_attached_entry!(_py, _py, {
        molt_runtime_core::rt_exception_class(_py, BuiltinExc::BinasciiIncomplete)
    })
}

type Converted<T> = Result<T, u64>;

fn given(py: &PyToken, bits: u64) -> bool {
    bits != missing_bits(py)
}

fn flag(py: &PyToken, bits: u64) -> Converted<bool> {
    let value = is_truthy(py, obj_from_bits(bits));
    if exception_pending(py) {
        return Err(MoltObject::none().bits());
    }
    Ok(value)
}

fn byte_input<'py>(py: &'py PyToken, bits: u64) -> Converted<ByteInput<'py>> {
    unsafe { ByteInput::acquire(py, bits) }.map_err(|_| MoltObject::none().bits())
}

fn optional_input<'py>(py: &'py PyToken, bits: u64) -> Converted<Option<ByteInput<'py>>> {
    given(py, bits).then(|| byte_input(py, bits)).transpose()
}

fn ignored_bytes(py: &PyToken, input: Option<&ByteInput<'_>>) -> Ignored {
    Ignored::new(input.map_or(&[], |input| unsafe { input.bytes(py) }))
}

/// The `alphabet` of a decoder is a bytes object, not a buffer.
fn decoder_alphabet<'py>(
    py: &'py PyToken,
    bits: u64,
    function: &str,
) -> Converted<Option<&'py [u8]>> {
    if !given(py, bits) {
        return Ok(None);
    }
    let pointer = obj_from_bits(bits).as_ptr();
    match pointer.filter(|&ptr| unsafe { object_type_id(ptr) } == TYPE_ID_BYTES) {
        Some(pointer) => Ok(unsafe { bytes_like_slice_raw(pointer) }),
        None => {
            let label = type_name(py, TypeNameForm::BadArgument, bits);
            let message = format!("{function}() argument 'alphabet' must be bytes, not {label}");
            Err(raise_exception(py, BuiltinExc::TypeError, &message))
        }
    }
}

fn alphabet_of<'a, const N: usize>(py: &PyToken, bytes: &'a [u8]) -> Converted<&'a [u8; N]> {
    bytes.try_into().map_err(|_| {
        let message = format!("alphabet must have length {N}");
        raise_exception(py, BuiltinExc::ValueError, &message)
    })
}

/// The `alphabet` of an encoder is a buffer. Borrow it after all conversions.
fn encoder_alphabet<'a, const N: usize>(
    py: &'a PyToken,
    input: &'a Option<ByteInput<'_>>,
    standard: &'a [u8; N],
) -> Converted<&'a [u8; N]> {
    match input {
        Some(input) => alphabet_of(py, unsafe { input.bytes(py) }),
        None => Ok(standard),
    }
}

/// Read an argument with a C API function, which may run the object's methods.
fn c_value<T>(
    py: &PyToken,
    bits: u64,
    convert: impl FnOnce(*mut abi::abi_types::PyObject) -> T,
) -> Converted<T> {
    let object = unsafe {
        NativeObjectOwner::from_owned(abi::bridge::GLOBAL_BRIDGE.borrowed_handle_to_new_pyobj(bits))
    };
    if object.as_ptr().is_null() {
        return Err(MoltObject::none().bits());
    }
    let value = retire_native_reference(|| convert(object.as_ptr()));
    if exception_pending(py) {
        return Err(MoltObject::none().bits());
    }
    Ok(value)
}

/// An int that needs no conversion. Any other object goes through the C API, which
/// calls `__index__` or refuses it: a float is no int, also when it has no fraction.
fn inline_int(bits: u64) -> Option<i64> {
    obj_from_bits(bits).as_int()
}

fn line_width(py: &PyToken, bits: u64) -> Converted<usize> {
    if let Some(width) = inline_int(bits).and_then(|width| width.try_into().ok()) {
        return Ok(width);
    }
    let mut width = 0usize;
    c_value(py, bits, |object| unsafe {
        abi::api::numbers::_PyLong_Size_t_Converter(object, (&raw mut width).cast())
    })?;
    Ok(width)
}

/// The running value of a CRC: an int of any size, modulo 2**32. From 3.15 a
/// value outside 32 bits also warns.
fn crc_start(py: &PyToken, bits: u64) -> Converted<u32> {
    const IN_RANGE: std::ops::RangeInclusive<i64> = i32::MIN as i64..=u32::MAX as i64;
    let value = inline_int(bits).filter(|value| IN_RANGE.contains(value));
    if let Some(value) = value {
        return Ok(value as u32);
    }
    if !rt_target_at_least(py, 3, 15) {
        return c_value(py, bits, |object| unsafe {
            abi::api::numbers::PyLong_AsUnsignedLongMask(object) as u32
        });
    }
    // Native byte order, `__index__` allowed, an unsigned buffer.
    const FLAGS: std::ffi::c_int = 3 | 16 | 4;
    let mut value = 0u32;
    c_value(py, bits, |object| unsafe {
        let buffer = (&raw mut value).cast();
        if abi::api::numbers::PyLong_AsNativeBytes(object, buffer, 4, FLAGS) > 4 {
            abi::api::errors::PyErr_WarnEx(
                (&raw mut abi::abi_types::PyExc_DeprecationWarning).cast(),
                c"integer value out of range".as_ptr(),
                1,
            );
        }
    })?;
    Ok(value)
}

fn group_size(py: &PyToken, bits: u64) -> Converted<isize> {
    if let Some(size) = inline_int(bits).and_then(|size| i32::try_from(size).ok()) {
        return Ok(size as isize);
    }
    if rt_target_at_least(py, 3, 15) {
        return crate::structs::index_offset(py, bits, false);
    }
    // Through 3.14 the parameter is a C int.
    c_value(py, bits, |object| unsafe {
        abi::api::numbers::_PyLong_AsInt(object) as isize
    })
}

fn separator(py: &PyToken, bits: u64) -> Converted<u8> {
    use molt_runtime_core::hex::Separator;
    let pointer = obj_from_bits(bits).as_ptr();
    let separator = match pointer.map(|ptr| (ptr, unsafe { object_type_id(ptr) })) {
        Some((ptr, TYPE_ID_STRING)) => Separator::Text(unsafe { string_bytes(ptr) }),
        Some((ptr, TYPE_ID_BYTES)) => {
            Separator::Bytes(unsafe { bytes_like_slice_raw(ptr) }.unwrap_or(&[]))
        }
        _ => Separator::Other(Some(c_value(py, bits, |object| unsafe {
            abi::api::object::PyObject_Length(object) as i64
        })?)),
    };
    separator
        .byte(true)
        .map_err(|(kind, message)| raise_exception(py, kind, message))
}

/// Give the bytes of a codec, or its error text as `binascii.Error`.
fn finish(py: &PyToken, function: &str, result: Result<Vec<u8>, Failure>) -> Converted<u64> {
    let bytes = result.map_err(|message| raise_binascii_error(py, &message))?;
    Ok(alloc_bytes_or_oom(py, &bytes, function))
}

/// Run an entry body that stops early with the value a raised error leaves.
fn answer(py: &PyToken, body: impl FnOnce() -> Converted<u64>) -> u64 {
    molt_runtime_core::with_attached_entry!(py, _py, {
        match body() {
            Ok(bits) | Err(bits) => bits,
        }
    })
}

/// Decode with a caller's digits or with the standard ones.
fn with_digits<const N: usize, T>(
    py: &PyToken,
    alphabet: Option<&[u8]>,
    pad: Option<u8>,
    standard: &'static [u8; 256],
    decode: impl FnOnce(&[u8; 256]) -> T,
) -> Converted<T> {
    let Some(alphabet) = alphabet else {
        return Ok(decode(standard));
    };
    let alphabet: &[u8; N] = alphabet_of(py, alphabet)?;
    Ok(decode(&base_n::digits(alphabet, pad)))
}

/// The module constants of 3.15, in the order that `binascii.py` unpacks.
pub fn molt_binascii_alphabets_attached_body(_py: &molt_runtime_core::PyToken) -> u64 {
    answer(_py, || {
        let alphabets: [&[u8]; 10] = [
            base_n::BASE64,
            base_n::URLSAFE_BASE64,
            base_n::CRYPT,
            base_n::UU,
            base_n::BINHEX,
            base_n::BASE85,
            base_n::ASCII85,
            base_n::Z85,
            base_n::BASE32,
            base_n::BASE32HEX,
        ];
        let mut owners = Vec::with_capacity(alphabets.len());
        for alphabet in alphabets {
            let bits = alloc_bytes_or_oom(_py, alphabet, "binascii");
            if exception_pending(_py) {
                return Err(bits);
            }
            owners.push(unsafe { OwnedRuntimeValue::from_owned_bits(_py, bits) });
        }
        let items: Vec<u64> = owners.iter().map(OwnedRuntimeValue::bits).collect();
        let tuple = alloc_tuple(_py, &items);
        if tuple.is_null() {
            return Err(MoltObject::none().bits());
        }
        Ok(MoltObject::from_ptr(tuple).bits())
    })
}

/// `a2b_base64` through 3.14.
pub fn molt_binascii_a2b_base64_attached_body(
    _py: &molt_runtime_core::PyToken,
    data_bits: u64,
    strict_bits: u64,
) -> u64 {
    answer(_py, || {
        let input = AsciiInput::acquire(_py, data_bits)?;
        let strict = flag(_py, strict_bits)?;
        let data = unsafe { input.bytes(_py) };
        let decoded = if rt_target_at_least(_py, 3, 13) {
            let rules = DecodeRules {
                digits: &base_n::BASE64_DIGITS,
                strict,
                padded: true,
                ignored: Ignored::new(&[]),
                canonical: false,
            };
            base_n::decode::<64, 3, 4>(data, &rules)
        } else {
            base_n::decode_base64_312(data, strict)
        };
        finish(_py, "a2b_base64", decoded)
    })
}

pub fn molt_binascii_a2b_base64_315_attached_body(
    _py: &molt_runtime_core::PyToken,
    data_bits: u64,
    strict_bits: u64,
    padded_bits: u64,
    alphabet_bits: u64,
    ignorechars_bits: u64,
    canonical_bits: u64,
) -> u64 {
    answer(_py, || {
        let input = AsciiInput::acquire(_py, data_bits)?;
        // Without the argument, `ignorechars` selects the strict mode.
        let strict = if given(_py, strict_bits) {
            flag(_py, strict_bits)?
        } else {
            given(_py, ignorechars_bits)
        };
        let padded = flag(_py, padded_bits)?;
        let alphabet = decoder_alphabet(_py, alphabet_bits, "a2b_base64")?;
        let ignorechars = optional_input(_py, ignorechars_bits)?;
        let canonical = flag(_py, canonical_bits)?;
        let pad = Some(b'=');
        let standard = &base_n::BASE64_DIGITS;
        let decoded = with_digits::<64, _>(_py, alphabet, pad, standard, |digits| {
            let rules = DecodeRules {
                digits,
                strict,
                padded,
                ignored: ignored_bytes(_py, ignorechars.as_ref()),
                canonical,
            };
            base_n::decode::<64, 3, 4>(unsafe { input.bytes(_py) }, &rules)
        })?;
        finish(_py, "a2b_base64", decoded)
    })
}

/// `b2a_base64` through 3.14.
pub fn molt_binascii_b2a_base64_attached_body(
    _py: &molt_runtime_core::PyToken,
    data_bits: u64,
    newline_bits: u64,
) -> u64 {
    answer(_py, || {
        let input = byte_input(_py, data_bits)?;
        let newline = flag(_py, newline_bits)?;
        let data = unsafe { input.bytes(_py) };
        let mut text = base_n::encode::<64, 3, 4>(data, base_n::BASE64, Some(b'='), 0);
        if newline {
            text.push(b'\n');
        }
        finish(_py, "b2a_base64", Ok(text))
    })
}

pub fn molt_binascii_b2a_base64_315_attached_body(
    _py: &molt_runtime_core::PyToken,
    data_bits: u64,
    padded_bits: u64,
    wrapcol_bits: u64,
    newline_bits: u64,
    alphabet_bits: u64,
) -> u64 {
    answer(_py, || {
        let input = byte_input(_py, data_bits)?;
        let pad = flag(_py, padded_bits)?.then_some(b'=');
        let wrapcol = line_width(_py, wrapcol_bits)?;
        let newline = flag(_py, newline_bits)?;
        let alphabet = optional_input(_py, alphabet_bits)?;
        let alphabet = encoder_alphabet(_py, &alphabet, base_n::BASE64)?;
        let data = unsafe { input.bytes(_py) };
        let mut text = base_n::encode::<64, 3, 4>(data, alphabet, pad, wrapcol);
        if newline {
            text.push(b'\n');
        }
        finish(_py, "b2a_base64", Ok(text))
    })
}

pub fn molt_binascii_a2b_base32_attached_body(
    _py: &molt_runtime_core::PyToken,
    data_bits: u64,
    padded_bits: u64,
    alphabet_bits: u64,
    ignorechars_bits: u64,
    canonical_bits: u64,
) -> u64 {
    answer(_py, || {
        let input = AsciiInput::acquire(_py, data_bits)?;
        let padded = flag(_py, padded_bits)?;
        let alphabet = decoder_alphabet(_py, alphabet_bits, "a2b_base32")?;
        let ignorechars = optional_input(_py, ignorechars_bits)?;
        let canonical = flag(_py, canonical_bits)?;
        let pad = Some(b'=');
        let standard = &base_n::BASE32_DIGITS;
        let decoded = with_digits::<32, _>(_py, alphabet, pad, standard, |digits| {
            let rules = DecodeRules {
                digits,
                strict: true,
                padded,
                ignored: ignored_bytes(_py, ignorechars.as_ref()),
                canonical,
            };
            base_n::decode::<32, 5, 8>(unsafe { input.bytes(_py) }, &rules)
        })?;
        finish(_py, "a2b_base32", decoded)
    })
}

pub fn molt_binascii_b2a_base32_attached_body(
    _py: &molt_runtime_core::PyToken,
    data_bits: u64,
    padded_bits: u64,
    wrapcol_bits: u64,
    alphabet_bits: u64,
) -> u64 {
    answer(_py, || {
        let input = byte_input(_py, data_bits)?;
        let pad = flag(_py, padded_bits)?.then_some(b'=');
        let wrapcol = line_width(_py, wrapcol_bits)?;
        let alphabet = optional_input(_py, alphabet_bits)?;
        let alphabet = encoder_alphabet(_py, &alphabet, base_n::BASE32)?;
        let data = unsafe { input.bytes(_py) };
        let text = base_n::encode::<32, 5, 8>(data, alphabet, pad, wrapcol);
        finish(_py, "b2a_base32", Ok(text))
    })
}

pub fn molt_binascii_a2b_base85_attached_body(
    _py: &molt_runtime_core::PyToken,
    data_bits: u64,
    alphabet_bits: u64,
    ignorechars_bits: u64,
    canonical_bits: u64,
) -> u64 {
    answer(_py, || {
        let input = AsciiInput::acquire(_py, data_bits)?;
        let alphabet = decoder_alphabet(_py, alphabet_bits, "a2b_base85")?;
        let ignorechars = optional_input(_py, ignorechars_bits)?;
        let canonical = flag(_py, canonical_bits)?;
        let standard = &base_n::BASE85_DIGITS;
        let decoded = with_digits::<85, _>(_py, alphabet, None, standard, |digits| {
            let ignored = ignored_bytes(_py, ignorechars.as_ref());
            base_n::decode_base85(unsafe { input.bytes(_py) }, digits, &ignored, canonical)
        })?;
        finish(_py, "a2b_base85", decoded)
    })
}

pub fn molt_binascii_b2a_base85_attached_body(
    _py: &molt_runtime_core::PyToken,
    data_bits: u64,
    pad_bits: u64,
    wrapcol_bits: u64,
    alphabet_bits: u64,
) -> u64 {
    answer(_py, || {
        let input = byte_input(_py, data_bits)?;
        let pad = flag(_py, pad_bits)?;
        let wrapcol = line_width(_py, wrapcol_bits)?;
        let alphabet = optional_input(_py, alphabet_bits)?;
        let alphabet = encoder_alphabet(_py, &alphabet, base_n::BASE85)?;
        let text = base_n::encode_base85(unsafe { input.bytes(_py) }, alphabet, pad, wrapcol);
        finish(_py, "b2a_base85", Ok(text))
    })
}

pub fn molt_binascii_a2b_ascii85_attached_body(
    _py: &molt_runtime_core::PyToken,
    data_bits: u64,
    foldspaces_bits: u64,
    adobe_bits: u64,
    ignorechars_bits: u64,
    canonical_bits: u64,
) -> u64 {
    answer(_py, || {
        let input = AsciiInput::acquire(_py, data_bits)?;
        let foldspaces = flag(_py, foldspaces_bits)?;
        let adobe = flag(_py, adobe_bits)?;
        let ignorechars = optional_input(_py, ignorechars_bits)?;
        let canonical = flag(_py, canonical_bits)?;
        let ignored = ignored_bytes(_py, ignorechars.as_ref());
        let data = unsafe { input.bytes(_py) };
        let decoded = base_n::decode_ascii85(data, foldspaces, adobe, &ignored, canonical);
        finish(_py, "a2b_ascii85", decoded)
    })
}

pub fn molt_binascii_b2a_ascii85_attached_body(
    _py: &molt_runtime_core::PyToken,
    data_bits: u64,
    foldspaces_bits: u64,
    wrapcol_bits: u64,
    pad_bits: u64,
    adobe_bits: u64,
) -> u64 {
    answer(_py, || {
        let input = byte_input(_py, data_bits)?;
        let foldspaces = flag(_py, foldspaces_bits)?;
        let wrapcol = line_width(_py, wrapcol_bits)?;
        let pad = flag(_py, pad_bits)?;
        let adobe = flag(_py, adobe_bits)?;
        let data = unsafe { input.bytes(_py) };
        let text = base_n::encode_ascii85(data, foldspaces, wrapcol, pad, adobe);
        finish(_py, "b2a_ascii85", Ok(text))
    })
}

/// `a2b_hex` through 3.14.
pub fn molt_binascii_a2b_hex_attached_body(
    _py: &molt_runtime_core::PyToken,
    data_bits: u64,
) -> u64 {
    answer(_py, || {
        let input = AsciiInput::acquire(_py, data_bits)?;
        let text = unsafe { input.bytes(_py) };
        let decoded = if text.len().is_multiple_of(2) {
            simd_hex_decode(text).ok_or("Non-hexadecimal digit found".into())
        } else {
            Err("Odd-length string".into())
        };
        finish(_py, "a2b_hex", decoded)
    })
}

pub fn molt_binascii_a2b_hex_315_attached_body(
    _py: &molt_runtime_core::PyToken,
    data_bits: u64,
    ignorechars_bits: u64,
) -> u64 {
    answer(_py, || {
        let input = AsciiInput::acquire(_py, data_bits)?;
        let ignorechars = optional_input(_py, ignorechars_bits)?;
        let text = unsafe { input.bytes(_py) };
        let decoded = match simd_hex_decode(text) {
            Some(bytes) => Ok(bytes),
            None => hex_decode(text, &ignored_bytes(_py, ignorechars.as_ref())),
        };
        finish(_py, "a2b_hex", decoded)
    })
}

pub fn molt_binascii_b2a_hex_attached_body(
    _py: &molt_runtime_core::PyToken,
    data_bits: u64,
    sep_bits: u64,
    bytes_per_sep_bits: u64,
) -> u64 {
    answer(_py, || {
        use molt_runtime_core::hex;
        let input = byte_input(_py, data_bits)?;
        let group = group_size(_py, bytes_per_sep_bits)?;
        let text = if given(_py, sep_bits) {
            let separator = separator(_py, sep_bits)?;
            hex::encode_groups(unsafe { input.bytes(_py) }, separator, group)
        } else {
            hex::encode(unsafe { input.bytes(_py) })
        };
        finish(_py, "b2a_hex", Ok(text))
    })
}

pub fn molt_binascii_a2b_qp_attached_body(
    _py: &molt_runtime_core::PyToken,
    data_bits: u64,
    header_bits: u64,
) -> u64 {
    answer(_py, || {
        let input = AsciiInput::acquire(_py, data_bits)?;
        let header = flag(_py, header_bits)?;
        let decoded = qp_decode(unsafe { input.bytes(_py) }, header);
        finish(_py, "a2b_qp", Ok(decoded))
    })
}

pub fn molt_binascii_b2a_qp_attached_body(
    _py: &molt_runtime_core::PyToken,
    data_bits: u64,
    quotetabs_bits: u64,
    istext_bits: u64,
    header_bits: u64,
) -> u64 {
    answer(_py, || {
        let input = byte_input(_py, data_bits)?;
        let quotetabs = flag(_py, quotetabs_bits)?;
        let istext = flag(_py, istext_bits)?;
        let header = flag(_py, header_bits)?;
        let text = qp_encode(unsafe { input.bytes(_py) }, quotetabs, istext, header);
        finish(_py, "b2a_qp", Ok(text))
    })
}

pub fn molt_binascii_a2b_uu_attached_body(_py: &molt_runtime_core::PyToken, data_bits: u64) -> u64 {
    answer(_py, || {
        let input = AsciiInput::acquire(_py, data_bits)?;
        let line = unsafe { input.bytes(_py) };
        let decoded = if line.is_empty() && rt_target_at_least(_py, 3, 13) {
            Err("Missing length byte".into())
        } else {
            uu_decode(line).map_err(Failure::from)
        };
        finish(_py, "a2b_uu", decoded)
    })
}

pub fn molt_binascii_b2a_uu_attached_body(
    _py: &molt_runtime_core::PyToken,
    data_bits: u64,
    backtick_bits: u64,
) -> u64 {
    answer(_py, || {
        let input = byte_input(_py, data_bits)?;
        let zero = if flag(_py, backtick_bits)? {
            b'`'
        } else {
            b' '
        };
        let line = uu_encode(unsafe { input.bytes(_py) }, zero).map_err(Failure::from);
        finish(_py, "b2a_uu", line)
    })
}

pub fn molt_binascii_crc32_attached_body(
    _py: &molt_runtime_core::PyToken,
    data_bits: u64,
    value_bits: u64,
) -> u64 {
    answer(_py, || {
        let input = byte_input(_py, data_bits)?;
        let start = crc_start(_py, value_bits)?;
        let crc = molt_runtime_core::crc32::crc32(unsafe { input.bytes(_py) }, start);
        Ok(MoltObject::from_int(i64::from(crc)).bits())
    })
}

pub fn molt_binascii_crc_hqx_attached_body(
    _py: &molt_runtime_core::PyToken,
    data_bits: u64,
    value_bits: u64,
) -> u64 {
    answer(_py, || {
        let input = byte_input(_py, data_bits)?;
        let mut crc = crc_start(_py, value_bits)? & 0xFFFF;
        for &byte in unsafe { input.bytes(_py) } {
            crc ^= u32::from(byte) << 8;
            for _ in 0..8 {
                crc = (crc << 1 ^ if crc & 0x8000 != 0 { 0x1021 } else { 0 }) & 0xFFFF;
            }
        }
        Ok(MoltObject::from_int(i64::from(crc)).bits())
    })
}

// ---------------------------------------------------------------------------
// UU codec-level intrinsics (full-message framing around per-line primitives)
// ---------------------------------------------------------------------------

/// `molt_uu_codec_encode(data, filename, mode)` — full UU-encoded message with
/// begin/end framing.  Reuses the internal `uu_encode` per-line function.
pub fn molt_uu_codec_encode_attached_body(
    _py: &molt_runtime_core::PyToken,
    data_bits: u64,
    filename_bits: u64,
    mode_bits: u64,
) -> u64 {
    molt_runtime_core::with_attached_entry!(_py, _py, {
        let input_export = match unsafe { ByteInput::acquire(_py, data_bits) } {
            Ok(export) => export,
            Err(_) => return MoltObject::none().bits(),
        };
        let filename = match string_obj_to_owned(obj_from_bits(filename_bits)) {
            Some(s) => s.replace('\n', "\\n").replace('\r', "\\r"),
            None => "<data>".to_string(),
        };
        let mode = to_i64(obj_from_bits(mode_bits)).unwrap_or(0o666) & 0o777;

        let mut out = Vec::with_capacity((unsafe { input_export.bytes(_py) }).len() * 2 + 64);
        // begin header
        let header = format!("begin {mode:o} {filename}\n");
        out.extend_from_slice(header.as_bytes());

        // Encode in 45-byte chunks
        let mut offset = 0usize;
        while offset < (unsafe { input_export.bytes(_py) }).len() {
            let end = std::cmp::min(offset + 45, (unsafe { input_export.bytes(_py) }).len());
            let chunk = &(unsafe { input_export.bytes(_py) })[offset..end];
            match uu_encode(chunk, b' ') {
                Ok(encoded) => out.extend_from_slice(&encoded),
                Err(msg) => return raise_exception::<_>(_py, BuiltinExc::ValueError, msg),
            }
            offset = end;
        }

        // Trailer
        out.extend_from_slice(b" \nend\n");

        alloc_bytes_or_oom(_py, &out, "uu_codec_encode")
    })
}

/// `molt_uu_codec_decode(data)` — decode a full UU-encoded message (find begin,
/// decode lines, expect end).
pub fn molt_uu_codec_decode_attached_body(_py: &molt_runtime_core::PyToken, data_bits: u64) -> u64 {
    molt_runtime_core::with_attached_entry!(_py, _py, {
        let input_export = match unsafe { ByteInput::acquire(_py, data_bits) } {
            Ok(export) => export,
            Err(_) => return MoltObject::none().bits(),
        };

        // Find start of encoded data — scan for line starting with "begin"
        let mut pos = 0usize;
        let mut found_begin = false;
        loop {
            if pos >= (unsafe { input_export.bytes(_py) }).len() {
                break;
            }
            // Find end of current line
            let line_end = (unsafe { input_export.bytes(_py) })[pos..]
                .iter()
                .position(|&b| b == b'\n')
                .map(|i| pos + i + 1)
                .unwrap_or((unsafe { input_export.bytes(_py) }).len());
            let line = &(unsafe { input_export.bytes(_py) })[pos..line_end];
            if line.len() >= 5 && &line[..5] == b"begin" {
                pos = line_end;
                found_begin = true;
                break;
            }
            pos = line_end;
        }

        if !found_begin {
            return raise_exception::<_>(
                _py,
                BuiltinExc::ValueError,
                "Missing \"begin\" line in input data",
            );
        }

        // Decode lines until "end" or EOF
        let mut out = Vec::with_capacity((unsafe { input_export.bytes(_py) }).len());
        let mut found_end = false;
        loop {
            if pos >= (unsafe { input_export.bytes(_py) }).len() {
                break;
            }
            let line_end = (unsafe { input_export.bytes(_py) })[pos..]
                .iter()
                .position(|&b| b == b'\n')
                .map(|i| pos + i + 1)
                .unwrap_or((unsafe { input_export.bytes(_py) }).len());
            let line = &(unsafe { input_export.bytes(_py) })[pos..line_end];
            pos = line_end;

            if line == b"end\n" || line == b"end" {
                found_end = true;
                break;
            }

            // Try normal decode; on error, honor CPython's broken-uuencoder recovery.
            match uu_decode(line) {
                Ok(decoded) => out.extend_from_slice(&decoded),
                Err(_) => {
                    // Broken uuencoders can emit trailing padding; the byte-count header
                    // gives the recoverable payload width.
                    if !line.is_empty() {
                        let nbytes = ((((line[0].wrapping_sub(32)) & 63) as usize) * 4 + 5) / 3;
                        let truncated = &line[..std::cmp::min(nbytes, line.len())];
                        if let Ok(decoded) = uu_decode(truncated) {
                            out.extend_from_slice(&decoded);
                        }
                    }
                }
            }
        }

        if !found_end {
            return raise_exception::<_>(_py, BuiltinExc::ValueError, "Truncated input data");
        }

        alloc_bytes_or_oom(_py, &out, "uu_codec_decode")
    })
}

include!("attached_exports_generated/binascii.rs");

#[cfg(test)]
mod tests {
    use super::{Ignored, hex_decode, simd_hex_decode, uu_decode};

    /// Each processor has its own vector code, and only its own host runs it.
    #[test]
    fn vector_hex_decoding_gives_the_scalar_result() {
        let none = Ignored::new(b"");
        let mut state = 0x9E37_79B9_7F4A_7C15_u64;
        for digits in [b"0123456789abcdef", b"0123456789ABCDEF"] {
            for length in 0..=130 {
                let mut text: Vec<u8> = (0..length)
                    .map(|_| {
                        state ^= state << 13;
                        state ^= state >> 7;
                        state ^= state << 17;
                        digits[(state >> 60) as usize]
                    })
                    .collect();
                assert_eq!(simd_hex_decode(&text), hex_decode(&text, &none).ok());
                for at in 0..length {
                    let digit = text[at];
                    for other in *b"/:@G`g\x00\xB0" {
                        text[at] = other;
                        assert_eq!(simd_hex_decode(&text), None, "{other:#x} at {at}");
                    }
                    text[at] = digit;
                }
            }
        }
    }

    /// Expected values are CPython 3.12 `binascii.a2b_uu`.
    #[test]
    fn a2b_uu_matches_cpython() {
        assert_eq!(uu_decode(b""), Ok(vec![0; 32]));
        assert_eq!(uu_decode(b"!"), Ok(vec![0]));
        assert_eq!(uu_decode(b"!!!!"), Err("Trailing garbage"));
        assert_eq!(uu_decode(b"#86)C\n"), Ok(b"abc".to_vec()));
        assert_eq!(uu_decode(b"#86)C``"), Ok(b"abc".to_vec()));
        assert_eq!(uu_decode(b"#86)Cxx"), Err("Trailing garbage"));
        assert_eq!(uu_decode(b"#86"), Ok(b"a`\0".to_vec()));
        assert_eq!(uu_decode(b"\x7f"), Ok(vec![0; 31]));
        assert_eq!(uu_decode(b" "), Ok(Vec::new()));
        assert_eq!(uu_decode(b"#8\x016)C"), Err("Illegal char"));
    }
}
