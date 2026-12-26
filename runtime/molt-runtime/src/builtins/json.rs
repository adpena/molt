use crate::BuiltinExc;
use crate::resource::TempArena;
use crate::*;
use std::collections::HashSet;
use std::fmt::Write as _;
#[cfg(feature = "stdlib_serialization")]
use std::io::Cursor;

mod scanner;
pub(crate) use scanner::*;

// --- JSON ---

/// # Safety
/// Dereferences raw pointers. Caller must ensure ptr is valid UTF-8 of at least len bytes.
pub(crate) unsafe fn molt_json_parse_int_attached_body(
    _py: &crate::PyToken<'_>,
    ptr: *const u8,
    len_bits: u64,
) -> i64 {
    unsafe {
        crate::with_attached_entry_nopanic!(_py, _py, {
            let Some(len) = usize_from_bits(len_bits) else {
                return 0;
            };
            let s = {
                let slice = std::slice::from_raw_parts(ptr, len);
                std::str::from_utf8(slice).unwrap()
            };
            let v: serde_json::Value = serde_json::from_str(s).unwrap();
            v.as_i64().unwrap_or(0)
        })
    }
}

fn json_escape_codepoint(code: u32, out: &mut String) {
    if code <= 0xFFFF {
        let _ = write!(out, "\\u{code:04x}");
        return;
    }
    let adjusted = code - 0x10000;
    let high = 0xD800 + ((adjusted >> 10) & 0x3FF);
    let low = 0xDC00 + (adjusted & 0x3FF);
    let _ = write!(out, "\\u{high:04x}\\u{low:04x}");
}

fn json_encode_basestring_impl(value: &str, ensure_ascii: bool) -> String {
    let bytes = value.as_bytes();
    let mut out = String::with_capacity(value.len().saturating_add(8));
    out.push('"');

    if !ensure_ascii {
        // SIMD fast path: scan for safe ASCII runs and copy them in bulk.
        // A byte is "safe" if it's in [0x20..0x7F] and not '"' (0x22) or '\\' (0x5C).
        let mut i = 0usize;

        #[cfg(target_arch = "aarch64")]
        {
            unsafe {
                use std::arch::aarch64::*;
                let lo_bound = vdupq_n_u8(0x20); // space
                let hi_bound = vdupq_n_u8(0x7E); // '~'
                let quote = vdupq_n_u8(b'"');
                let backslash = vdupq_n_u8(b'\\');
                while i + 16 <= bytes.len() {
                    let chunk = vld1q_u8(bytes.as_ptr().add(i));
                    let ge_lo = vcgeq_u8(chunk, lo_bound);
                    let le_hi = vcleq_u8(chunk, hi_bound);
                    let not_quote = vmvnq_u8(vceqq_u8(chunk, quote));
                    let not_bs = vmvnq_u8(vceqq_u8(chunk, backslash));
                    let safe = vandq_u8(vandq_u8(ge_lo, le_hi), vandq_u8(not_quote, not_bs));
                    if vminvq_u8(safe) == 0xFF {
                        // All 16 bytes are safe — copy in bulk
                        out.push_str(std::str::from_utf8_unchecked(&bytes[i..i + 16]));
                        i += 16;
                        continue;
                    }
                    break;
                }
            }
        }

        #[cfg(target_arch = "x86_64")]
        {
            unsafe {
                use std::arch::x86_64::*;
                let lo_bound = _mm_set1_epi8(0x1F); // below space
                let hi_bound = _mm_set1_epi8(0x7F_u8 as i8); // DEL
                let quote = _mm_set1_epi8(b'"' as i8);
                let backslash = _mm_set1_epi8(b'\\' as i8);
                while i + 16 <= bytes.len() {
                    let chunk = _mm_loadu_si128(bytes.as_ptr().add(i) as *const __m128i);
                    // Safe: > 0x1F && < 0x7F && != '"' && != '\\'
                    let gt_lo = _mm_cmpgt_epi8(chunk, lo_bound);
                    let lt_hi = _mm_cmpgt_epi8(hi_bound, chunk);
                    let not_quote =
                        _mm_andnot_si128(_mm_cmpeq_epi8(chunk, quote), _mm_set1_epi8(-1));
                    let not_bs =
                        _mm_andnot_si128(_mm_cmpeq_epi8(chunk, backslash), _mm_set1_epi8(-1));
                    let safe = _mm_and_si128(
                        _mm_and_si128(gt_lo, lt_hi),
                        _mm_and_si128(not_quote, not_bs),
                    );
                    if _mm_movemask_epi8(safe) == 0xFFFF {
                        out.push_str(std::str::from_utf8_unchecked(&bytes[i..i + 16]));
                        i += 16;
                        continue;
                    }
                    break;
                }
            }
        }

        #[cfg(target_arch = "wasm32")]
        {
            if cfg!(target_feature = "simd128") {
                unsafe {
                    use std::arch::wasm32::*;
                    let lo_bound = u8x16_splat(0x20); // space
                    let hi_bound = u8x16_splat(0x7E); // '~'
                    let quote = u8x16_splat(b'"');
                    let backslash = u8x16_splat(b'\\');
                    while i + 16 <= bytes.len() {
                        let chunk = v128_load(bytes.as_ptr().add(i) as *const v128);
                        let ge_lo = u8x16_ge(chunk, lo_bound);
                        let le_hi = u8x16_le(chunk, hi_bound);
                        let not_quote = v128_not(u8x16_eq(chunk, quote));
                        let not_bs = v128_not(u8x16_eq(chunk, backslash));
                        let safe = v128_and(v128_and(ge_lo, le_hi), v128_and(not_quote, not_bs));
                        if u8x16_bitmask(safe) == 0xFFFF {
                            out.push_str(std::str::from_utf8_unchecked(&bytes[i..i + 16]));
                            i += 16;
                            continue;
                        }
                        break;
                    }
                }
            }
        }

        // Process remaining characters (including where SIMD found a special char)
        for ch in value[i..].chars() {
            let code = ch as u32;
            match ch {
                '"' => out.push_str("\\\""),
                '\\' => out.push_str("\\\\"),
                '\u{08}' => out.push_str("\\b"),
                '\u{0C}' => out.push_str("\\f"),
                '\n' => out.push_str("\\n"),
                '\r' => out.push_str("\\r"),
                '\t' => out.push_str("\\t"),
                _ => {
                    if code < 0x20 {
                        json_escape_codepoint(code, &mut out);
                    } else {
                        out.push(ch);
                    }
                }
            }
        }
    } else {
        // ensure_ascii mode — SIMD scan for safe ASCII runs, escape everything else.
        // Safe: 0x20 <= byte <= 0x7E && byte != '"' && byte != '\\'
        let mut i = 0usize;

        #[cfg(target_arch = "aarch64")]
        {
            unsafe {
                use std::arch::aarch64::*;
                let lo_bound = vdupq_n_u8(0x20);
                let hi_bound = vdupq_n_u8(0x7E);
                let quote = vdupq_n_u8(b'"');
                let backslash = vdupq_n_u8(b'\\');
                while i + 16 <= bytes.len() {
                    let chunk = vld1q_u8(bytes.as_ptr().add(i));
                    let ge_lo = vcgeq_u8(chunk, lo_bound);
                    let le_hi = vcleq_u8(chunk, hi_bound);
                    let not_quote = vmvnq_u8(vceqq_u8(chunk, quote));
                    let not_bs = vmvnq_u8(vceqq_u8(chunk, backslash));
                    let safe = vandq_u8(vandq_u8(ge_lo, le_hi), vandq_u8(not_quote, not_bs));
                    if vminvq_u8(safe) == 0xFF {
                        out.push_str(std::str::from_utf8_unchecked(&bytes[i..i + 16]));
                        i += 16;
                        continue;
                    }
                    break;
                }
            }
        }
        #[cfg(target_arch = "x86_64")]
        {
            unsafe {
                use std::arch::x86_64::*;
                let lo_bound = _mm_set1_epi8(0x1F);
                let hi_bound = _mm_set1_epi8(0x7F_u8 as i8);
                let quote = _mm_set1_epi8(b'"' as i8);
                let backslash = _mm_set1_epi8(b'\\' as i8);
                while i + 16 <= bytes.len() {
                    let chunk = _mm_loadu_si128(bytes.as_ptr().add(i) as *const __m128i);
                    let gt_lo = _mm_cmpgt_epi8(chunk, lo_bound);
                    let lt_hi = _mm_cmpgt_epi8(hi_bound, chunk);
                    let not_quote =
                        _mm_andnot_si128(_mm_cmpeq_epi8(chunk, quote), _mm_set1_epi8(-1));
                    let not_bs =
                        _mm_andnot_si128(_mm_cmpeq_epi8(chunk, backslash), _mm_set1_epi8(-1));
                    let safe = _mm_and_si128(
                        _mm_and_si128(gt_lo, lt_hi),
                        _mm_and_si128(not_quote, not_bs),
                    );
                    if _mm_movemask_epi8(safe) == 0xFFFF {
                        out.push_str(std::str::from_utf8_unchecked(&bytes[i..i + 16]));
                        i += 16;
                        continue;
                    }
                    break;
                }
            }
        }
        #[cfg(target_arch = "wasm32")]
        {
            if cfg!(target_feature = "simd128") {
                unsafe {
                    use std::arch::wasm32::*;
                    let lo_bound = u8x16_splat(0x20);
                    let hi_bound = u8x16_splat(0x7E);
                    let quote = u8x16_splat(b'"');
                    let backslash = u8x16_splat(b'\\');
                    while i + 16 <= bytes.len() {
                        let chunk = v128_load(bytes.as_ptr().add(i) as *const v128);
                        let ge_lo = u8x16_ge(chunk, lo_bound);
                        let le_hi = u8x16_le(chunk, hi_bound);
                        let not_quote = v128_not(u8x16_eq(chunk, quote));
                        let not_bs = v128_not(u8x16_eq(chunk, backslash));
                        let safe = v128_and(v128_and(ge_lo, le_hi), v128_and(not_quote, not_bs));
                        if u8x16_bitmask(safe) == 0xFFFF {
                            out.push_str(std::str::from_utf8_unchecked(&bytes[i..i + 16]));
                            i += 16;
                            continue;
                        }
                        break;
                    }
                }
            }
        }

        for ch in value[i..].chars() {
            let code = ch as u32;
            match ch {
                '"' => out.push_str("\\\""),
                '\\' => out.push_str("\\\\"),
                '\u{08}' => out.push_str("\\b"),
                '\u{0C}' => out.push_str("\\f"),
                '\n' => out.push_str("\\n"),
                '\r' => out.push_str("\\r"),
                '\t' => out.push_str("\\t"),
                _ => {
                    if !(0x20..=0x7E).contains(&code) {
                        json_escape_codepoint(code, &mut out);
                    } else {
                        out.push(ch);
                    }
                }
            }
        }
    }
    out.push('"');
    out
}

fn char_index_to_byte_index(text: &[u8], char_idx: usize) -> Option<usize> {
    let mut idx = 0;
    for _ in 0..char_idx {
        idx = molt_obj_model::text_storage::step(text, idx, false)?.0;
    }
    Some(idx)
}

fn byte_index_to_char_index(text: &[u8], byte_idx: usize) -> usize {
    let mut idx = 0;
    let mut count = 0;
    while let Some((next, _)) = molt_obj_model::text_storage::step(text, idx, false) {
        if next > byte_idx {
            break;
        }
        count += 1;
        idx = next;
    }
    count
}

fn json_hex_value(byte: u8) -> Option<u32> {
    match byte {
        b'0'..=b'9' => Some((byte - b'0') as u32),
        b'a'..=b'f' => Some((byte - b'a' + 10) as u32),
        b'A'..=b'F' => Some((byte - b'A' + 10) as u32),
        _ => None,
    }
}

fn json_parse_hex4(bytes: &[u8], start: usize) -> Option<u32> {
    if start.checked_add(4)? > bytes.len() {
        return None;
    }
    let mut code = 0u32;
    for byte in &bytes[start..start + 4] {
        code = (code << 4) | json_hex_value(*byte)?;
    }
    Some(code)
}

pub(crate) fn molt_json_encode_basestring_obj_attached_body(
    _py: &crate::PyToken<'_>,
    obj_bits: u64,
) -> u64 {
    crate::with_attached_entry_nopanic!(_py, _py, {
        let Some(value) = string_obj_to_owned(obj_from_bits(obj_bits)) else {
            let type_name = type_name(_py, obj_from_bits(obj_bits));
            let msg = format!("first argument must be a string, not {type_name}");
            return raise_exception::<_>(_py, BuiltinExc::TypeError, &msg);
        };
        let encoded = json_encode_basestring_impl(value.as_str(), false);
        let ptr = alloc_string(_py, encoded.as_bytes());
        if ptr.is_null() {
            return crate::builtins::exceptions::ExceptionSentinel::exception_sentinel();
        }
        MoltObject::from_ptr(ptr).bits()
    })
}

pub(crate) fn molt_json_encode_basestring_ascii_obj_attached_body(
    _py: &crate::PyToken<'_>,
    obj_bits: u64,
) -> u64 {
    crate::with_attached_entry_nopanic!(_py, _py, {
        let Some(value) = string_obj_to_owned(obj_from_bits(obj_bits)) else {
            let type_name = type_name(_py, obj_from_bits(obj_bits));
            let msg = format!("first argument must be a string, not {type_name}");
            return raise_exception::<_>(_py, BuiltinExc::TypeError, &msg);
        };
        let encoded = json_encode_basestring_impl(value.as_str(), true);
        let ptr = alloc_string(_py, encoded.as_bytes());
        if ptr.is_null() {
            return crate::builtins::exceptions::ExceptionSentinel::exception_sentinel();
        }
        MoltObject::from_ptr(ptr).bits()
    })
}

fn value_to_object(
    _py: &PyToken<'_>,
    value: serde_json::Value,
    arena: &mut TempArena,
) -> Result<MoltObject, i32> {
    match value {
        serde_json::Value::Null => Ok(MoltObject::none()),
        serde_json::Value::Bool(b) => Ok(MoltObject::from_bool(b)),
        serde_json::Value::Number(n) => {
            if let Some(i) = n.as_i64() {
                Ok(MoltObject::from_int(i))
            } else if let Some(f) = n.as_f64() {
                Ok(MoltObject::from_float(f))
            } else {
                Err(2)
            }
        }
        serde_json::Value::String(s) => {
            let ptr = alloc_string(_py, s.as_bytes());
            if ptr.is_null() {
                Err(2)
            } else {
                Ok(MoltObject::from_ptr(ptr))
            }
        }
        serde_json::Value::Array(items) => {
            if items.len() > MAX_SMALL_LIST {
                return Err(2);
            }
            if items.is_empty() {
                let ptr = alloc_list(_py, &[]);
                if ptr.is_null() {
                    return Err(2);
                }
                return Ok(MoltObject::from_ptr(ptr));
            }
            let len = items.len();
            let elems_ptr = arena.alloc_slice::<u64>(len);
            if elems_ptr.is_null() {
                return Err(2);
            }
            for (idx, item) in items.into_iter().enumerate() {
                let obj = value_to_object(_py, item, arena)?;
                unsafe {
                    *elems_ptr.add(idx) = obj.bits();
                }
            }
            let elems = unsafe { std::slice::from_raw_parts(elems_ptr, len) };
            let ptr = alloc_list(_py, elems);
            if ptr.is_null() {
                Err(2)
            } else {
                Ok(MoltObject::from_ptr(ptr))
            }
        }
        serde_json::Value::Object(map) => {
            if map.len() > MAX_SMALL_LIST {
                return Err(2);
            }
            if map.is_empty() {
                let ptr = alloc_dict_with_pairs(_py, &[]);
                if ptr.is_null() {
                    return Err(2);
                }
                return Ok(MoltObject::from_ptr(ptr));
            }
            let len = map.len();
            let pairs_ptr = arena.alloc_slice::<u64>(len * 2);
            if pairs_ptr.is_null() {
                return Err(2);
            }
            for (idx, (key, value)) in map.into_iter().enumerate() {
                let key_ptr = alloc_string(_py, key.as_bytes());
                if key_ptr.is_null() {
                    return Err(2);
                }
                let val_obj = value_to_object(_py, value, arena)?;
                unsafe {
                    *pairs_ptr.add(idx * 2) = MoltObject::from_ptr(key_ptr).bits();
                    *pairs_ptr.add(idx * 2 + 1) = val_obj.bits();
                }
            }
            let pairs = unsafe { std::slice::from_raw_parts(pairs_ptr, len * 2) };
            let ptr = alloc_dict_with_pairs(_py, pairs);
            if ptr.is_null() {
                Err(2)
            } else {
                Ok(MoltObject::from_ptr(ptr))
            }
        }
    }
}

#[cfg(feature = "stdlib_serialization")]
fn msgpack_value_to_object(
    _py: &PyToken<'_>,
    value: rmpv::Value,
    arena: &mut TempArena,
) -> Result<MoltObject, i32> {
    match value {
        rmpv::Value::Nil => Ok(MoltObject::none()),
        rmpv::Value::Boolean(b) => Ok(MoltObject::from_bool(b)),
        rmpv::Value::Integer(i) => {
            if let Some(v) = i.as_i64() {
                Ok(MoltObject::from_int(v))
            } else if let Some(v) = i.as_u64() {
                if v <= i64::MAX as u64 {
                    Ok(MoltObject::from_int(v as i64))
                } else {
                    Err(2)
                }
            } else {
                Err(2)
            }
        }
        rmpv::Value::F32(f) => Ok(MoltObject::from_float(f as f64)),
        rmpv::Value::F64(f) => Ok(MoltObject::from_float(f)),
        rmpv::Value::String(s) => {
            let s = s.as_str().ok_or(2)?;
            let ptr = alloc_string(_py, s.as_bytes());
            if ptr.is_null() {
                Err(2)
            } else {
                Ok(MoltObject::from_ptr(ptr))
            }
        }
        rmpv::Value::Binary(b) => {
            let ptr = alloc_bytes(_py, &b);
            if ptr.is_null() {
                Err(2)
            } else {
                Ok(MoltObject::from_ptr(ptr))
            }
        }
        rmpv::Value::Array(items) => {
            if items.len() > MAX_SMALL_LIST {
                return Err(2);
            }
            if items.is_empty() {
                let ptr = alloc_list(_py, &[]);
                if ptr.is_null() {
                    return Err(2);
                }
                return Ok(MoltObject::from_ptr(ptr));
            }
            let len = items.len();
            let elems_ptr = arena.alloc_slice::<u64>(len);
            if elems_ptr.is_null() {
                return Err(2);
            }
            for (idx, item) in items.into_iter().enumerate() {
                let obj = msgpack_value_to_object(_py, item, arena)?;
                unsafe {
                    *elems_ptr.add(idx) = obj.bits();
                }
            }
            let elems = unsafe { std::slice::from_raw_parts(elems_ptr, len) };
            let ptr = alloc_list(_py, elems);
            if ptr.is_null() {
                Err(2)
            } else {
                Ok(MoltObject::from_ptr(ptr))
            }
        }
        rmpv::Value::Map(items) => {
            if items.len() > MAX_SMALL_LIST {
                return Err(2);
            }
            if items.is_empty() {
                let ptr = alloc_dict_with_pairs(_py, &[]);
                if ptr.is_null() {
                    return Err(2);
                }
                return Ok(MoltObject::from_ptr(ptr));
            }
            let len = items.len();
            let pairs_ptr = arena.alloc_slice::<u64>(len * 2);
            if pairs_ptr.is_null() {
                return Err(2);
            }
            for (idx, (key, value)) in items.into_iter().enumerate() {
                let key_obj = msgpack_key_to_object(_py, key)?;
                let val_obj = msgpack_value_to_object(_py, value, arena)?;
                unsafe {
                    *pairs_ptr.add(idx * 2) = key_obj.bits();
                    *pairs_ptr.add(idx * 2 + 1) = val_obj.bits();
                }
            }
            let pairs = unsafe { std::slice::from_raw_parts(pairs_ptr, len * 2) };
            let ptr = alloc_dict_with_pairs(_py, pairs);
            if ptr.is_null() {
                Err(2)
            } else {
                Ok(MoltObject::from_ptr(ptr))
            }
        }
        _ => Err(2),
    }
}

#[cfg(feature = "stdlib_serialization")]
fn msgpack_key_to_object(_py: &PyToken<'_>, value: rmpv::Value) -> Result<MoltObject, i32> {
    match value {
        rmpv::Value::Nil => Ok(MoltObject::none()),
        rmpv::Value::Boolean(b) => Ok(MoltObject::from_bool(b)),
        rmpv::Value::Integer(i) => {
            if let Some(v) = i.as_i64() {
                Ok(MoltObject::from_int(v))
            } else if let Some(v) = i.as_u64() {
                if v <= i64::MAX as u64 {
                    Ok(MoltObject::from_int(v as i64))
                } else {
                    Err(2)
                }
            } else {
                Err(2)
            }
        }
        rmpv::Value::String(s) => {
            let ptr = alloc_string(_py, s.as_bytes());
            if ptr.is_null() {
                Err(2)
            } else {
                Ok(MoltObject::from_ptr(ptr))
            }
        }
        rmpv::Value::Binary(b) => {
            let ptr = alloc_bytes(_py, &b);
            if ptr.is_null() {
                Err(2)
            } else {
                Ok(MoltObject::from_ptr(ptr))
            }
        }
        _ => Err(2),
    }
}

#[cfg(feature = "stdlib_serialization")]
fn cbor_value_to_object(
    _py: &PyToken<'_>,
    value: serde_cbor::Value,
    arena: &mut TempArena,
) -> Result<MoltObject, i32> {
    match value {
        serde_cbor::Value::Null => Ok(MoltObject::none()),
        serde_cbor::Value::Bool(b) => Ok(MoltObject::from_bool(b)),
        serde_cbor::Value::Integer(i) => {
            if i < i64::MIN as i128 || i > i64::MAX as i128 {
                return Err(2);
            }
            Ok(MoltObject::from_int(i as i64))
        }
        serde_cbor::Value::Float(f) => Ok(MoltObject::from_float(f)),
        serde_cbor::Value::Text(s) => {
            let ptr = alloc_string(_py, s.as_bytes());
            if ptr.is_null() {
                Err(2)
            } else {
                Ok(MoltObject::from_ptr(ptr))
            }
        }
        serde_cbor::Value::Bytes(b) => {
            let ptr = alloc_bytes(_py, &b);
            if ptr.is_null() {
                Err(2)
            } else {
                Ok(MoltObject::from_ptr(ptr))
            }
        }
        serde_cbor::Value::Array(items) => {
            if items.len() > MAX_SMALL_LIST {
                return Err(2);
            }
            if items.is_empty() {
                let ptr = alloc_list(_py, &[]);
                if ptr.is_null() {
                    return Err(2);
                }
                return Ok(MoltObject::from_ptr(ptr));
            }
            let len = items.len();
            let elems_ptr = arena.alloc_slice::<u64>(len);
            if elems_ptr.is_null() {
                return Err(2);
            }
            for (idx, item) in items.into_iter().enumerate() {
                let obj = cbor_value_to_object(_py, item, arena)?;
                unsafe {
                    *elems_ptr.add(idx) = obj.bits();
                }
            }
            let elems = unsafe { std::slice::from_raw_parts(elems_ptr, len) };
            let ptr = alloc_list(_py, elems);
            if ptr.is_null() {
                Err(2)
            } else {
                Ok(MoltObject::from_ptr(ptr))
            }
        }
        serde_cbor::Value::Map(items) => {
            if items.len() > MAX_SMALL_LIST {
                return Err(2);
            }
            if items.is_empty() {
                let ptr = alloc_dict_with_pairs(_py, &[]);
                if ptr.is_null() {
                    return Err(2);
                }
                return Ok(MoltObject::from_ptr(ptr));
            }
            let len = items.len();
            let pairs_ptr = arena.alloc_slice::<u64>(len * 2);
            if pairs_ptr.is_null() {
                return Err(2);
            }
            for (idx, (key, value)) in items.into_iter().enumerate() {
                let key_obj = cbor_key_to_object(_py, key)?;
                let val_obj = cbor_value_to_object(_py, value, arena)?;
                unsafe {
                    *pairs_ptr.add(idx * 2) = key_obj.bits();
                    *pairs_ptr.add(idx * 2 + 1) = val_obj.bits();
                }
            }
            let pairs = unsafe { std::slice::from_raw_parts(pairs_ptr, len * 2) };
            let ptr = alloc_dict_with_pairs(_py, pairs);
            if ptr.is_null() {
                Err(2)
            } else {
                Ok(MoltObject::from_ptr(ptr))
            }
        }
        _ => Err(2),
    }
}

#[cfg(feature = "stdlib_serialization")]
fn cbor_key_to_object(_py: &PyToken<'_>, value: serde_cbor::Value) -> Result<MoltObject, i32> {
    match value {
        serde_cbor::Value::Null => Ok(MoltObject::none()),
        serde_cbor::Value::Bool(b) => Ok(MoltObject::from_bool(b)),
        serde_cbor::Value::Integer(i) => {
            let i_val = i;
            if i_val < i64::MIN as i128 || i_val > i64::MAX as i128 {
                Err(2)
            } else {
                Ok(MoltObject::from_int(i_val as i64))
            }
        }
        serde_cbor::Value::Text(s) => {
            let ptr = alloc_string(_py, s.as_bytes());
            if ptr.is_null() {
                Err(2)
            } else {
                Ok(MoltObject::from_ptr(ptr))
            }
        }
        serde_cbor::Value::Bytes(b) => {
            let ptr = alloc_bytes(_py, &b);
            if ptr.is_null() {
                Err(2)
            } else {
                Ok(MoltObject::from_ptr(ptr))
            }
        }
        _ => Err(2),
    }
}

unsafe fn parse_json_scalar(
    _py: &PyToken<'_>,
    ptr: *const u8,
    len: usize,
    arena: &mut TempArena,
) -> Result<MoltObject, i32> {
    unsafe {
        let slice = std::slice::from_raw_parts(ptr, len);
        let s = std::str::from_utf8(slice).map_err(|_| 1)?;
        let v: serde_json::Value = serde_json::from_str(s).map_err(|_| 1)?;
        value_to_object(_py, v, arena)
    }
}

/// # Safety
/// Dereferences raw pointers. Caller must ensure ptr is valid UTF-8 of at least len bytes.
pub(crate) unsafe fn molt_json_parse_scalar_attached_body(
    _py: &crate::PyToken<'_>,
    ptr: *const u8,
    len_bits: u64,
    out: *mut u64,
) -> i32 {
    unsafe {
        crate::with_attached_entry_nopanic!(_py, _py, {
            let Some(len) = usize_from_bits(len_bits) else {
                return 1;
            };
            if out.is_null() {
                return 2;
            }
            let obj = PARSE_ARENA.with(|arena| {
                let mut arena = arena.borrow_mut();
                let result = parse_json_scalar(_py, ptr, len, &mut arena);
                arena.reset();
                result
            });
            let obj = match obj {
                Ok(val) => val,
                Err(code) => return code,
            };
            *out = obj.bits();
            0
        })
    }
}

/// # Safety
/// Caller must ensure ptr is valid for len bytes.
#[cfg(feature = "stdlib_serialization")]
pub(crate) unsafe fn molt_msgpack_parse_scalar_attached_body(
    _py: &crate::PyToken<'_>,
    ptr: *const u8,
    len_bits: u64,
    out: *mut u64,
) -> i32 {
    unsafe {
        crate::with_attached_entry_nopanic!(_py, _py, {
            let Some(len) = usize_from_bits(len_bits) else {
                return 1;
            };
            if out.is_null() {
                return 2;
            }
            let slice = std::slice::from_raw_parts(ptr, len);
            let mut cursor = Cursor::new(slice);
            let v = match rmpv::decode::read_value(&mut cursor) {
                Ok(val) => val,
                Err(_) => return 1,
            };
            let obj = PARSE_ARENA.with(|arena| {
                let mut arena = arena.borrow_mut();
                let result = msgpack_value_to_object(_py, v, &mut arena);
                arena.reset();
                result
            });
            let obj = match obj {
                Ok(val) => val,
                Err(code) => return code,
            };
            *out = obj.bits();
            0
        })
    }
}

/// # Safety
/// Caller must ensure ptr is valid for len bytes.
#[cfg(feature = "stdlib_serialization")]
pub(crate) unsafe fn molt_cbor_parse_scalar_attached_body(
    _py: &crate::PyToken<'_>,
    ptr: *const u8,
    len_bits: u64,
    out: *mut u64,
) -> i32 {
    unsafe {
        crate::with_attached_entry_nopanic!(_py, _py, {
            let Some(len) = usize_from_bits(len_bits) else {
                return 1;
            };
            if out.is_null() {
                return 2;
            }
            let slice = std::slice::from_raw_parts(ptr, len);
            let v: serde_cbor::Value = match serde_cbor::from_slice(slice) {
                Ok(val) => val,
                Err(_) => return 1,
            };
            let obj = PARSE_ARENA.with(|arena| {
                let mut arena = arena.borrow_mut();
                let result = cbor_value_to_object(_py, v, &mut arena);
                arena.reset();
                result
            });
            let obj = match obj {
                Ok(val) => val,
                Err(code) => return code,
            };
            *out = obj.bits();
            0
        })
    }
}

pub(crate) fn molt_json_parse_scalar_obj_attached_body(
    _py: &crate::PyToken<'_>,
    obj_bits: u64,
) -> u64 {
    crate::with_attached_entry_nopanic!(_py, _py, {
        let obj = obj_from_bits(obj_bits);
        let Some(ptr) = obj.as_ptr() else {
            return raise_exception::<_>(_py, BuiltinExc::TypeError, "json.parse expects str");
        };
        unsafe {
            if object_type_id(ptr) != TYPE_ID_STRING {
                let msg = format!("json.parse expects str, got {}", type_name(_py, obj));
                return raise_exception::<_>(_py, BuiltinExc::TypeError, &msg);
            }
            let len = string_len(ptr);
            let data = string_bytes(ptr);
            let obj = PARSE_ARENA.with(|arena| {
                let mut arena = arena.borrow_mut();
                let result = parse_json_scalar(_py, data, len, &mut arena);
                arena.reset();
                result
            });
            match obj {
                Ok(val) => val.bits(),
                Err(_) => raise_exception::<_>(_py, BuiltinExc::ValueError, "invalid JSON payload"),
            }
        }
    })
}

#[cfg(feature = "stdlib_serialization")]
pub(crate) fn molt_msgpack_parse_scalar_obj_attached_body(
    _py: &crate::PyToken<'_>,
    obj_bits: u64,
) -> u64 {
    crate::with_attached_entry_nopanic!(_py, _py, {
        let obj = obj_from_bits(obj_bits);
        let Some(ptr) = obj.as_ptr() else {
            return raise_exception::<_>(_py, BuiltinExc::TypeError, "msgpack.parse expects bytes");
        };
        unsafe {
            let type_id = object_type_id(ptr);
            if type_id != TYPE_ID_BYTES && type_id != TYPE_ID_BYTEARRAY {
                let msg = format!("msgpack.parse expects bytes, got {}", type_name(_py, obj));
                return raise_exception::<_>(_py, BuiltinExc::TypeError, &msg);
            }
            let len = bytes_len(ptr);
            let data = bytes_data(ptr);
            let slice = std::slice::from_raw_parts(data, len);
            let mut cursor = Cursor::new(slice);
            let v = match rmpv::decode::read_value(&mut cursor) {
                Ok(val) => val,
                Err(_) => {
                    return raise_exception::<u64>(
                        _py,
                        BuiltinExc::ValueError,
                        "invalid msgpack payload",
                    );
                }
            };
            let obj = PARSE_ARENA.with(|arena| {
                let mut arena = arena.borrow_mut();
                let result = msgpack_value_to_object(_py, v, &mut arena);
                arena.reset();
                result
            });
            match obj {
                Ok(val) => val.bits(),
                Err(_) => {
                    raise_exception::<u64>(_py, BuiltinExc::ValueError, "invalid msgpack payload")
                }
            }
        }
    })
}

#[cfg(feature = "stdlib_serialization")]
pub(crate) fn molt_cbor_parse_scalar_obj_attached_body(
    _py: &crate::PyToken<'_>,
    obj_bits: u64,
) -> u64 {
    crate::with_attached_entry_nopanic!(_py, _py, {
        let obj = obj_from_bits(obj_bits);
        let Some(ptr) = obj.as_ptr() else {
            return raise_exception::<_>(_py, BuiltinExc::TypeError, "cbor.parse expects bytes");
        };
        unsafe {
            let type_id = object_type_id(ptr);
            if type_id != TYPE_ID_BYTES && type_id != TYPE_ID_BYTEARRAY {
                let msg = format!("cbor.parse expects bytes, got {}", type_name(_py, obj));
                return raise_exception::<_>(_py, BuiltinExc::TypeError, &msg);
            }
            let len = bytes_len(ptr);
            let data = bytes_data(ptr);
            let slice = std::slice::from_raw_parts(data, len);
            let v: serde_cbor::Value = match serde_cbor::from_slice(slice) {
                Ok(val) => val,
                Err(_) => {
                    return raise_exception::<u64>(
                        _py,
                        BuiltinExc::ValueError,
                        "invalid cbor payload",
                    );
                }
            };
            let obj = PARSE_ARENA.with(|arena| {
                let mut arena = arena.borrow_mut();
                let result = cbor_value_to_object(_py, v, &mut arena);
                arena.reset();
                result
            });
            match obj {
                Ok(val) => val.bits(),
                Err(_) => {
                    raise_exception::<u64>(_py, BuiltinExc::ValueError, "invalid cbor payload")
                }
            }
        }
    })
}

struct JsonDumpsOptions {
    skipkeys: bool,
    ensure_ascii: bool,
    check_circular: bool,
    allow_nan: bool,
    sort_keys: bool,
    indent_text: Option<String>,
    item_separator: String,
    key_separator: String,
    default_fn: Option<u64>,
}

enum JsonEncodeError {
    Raised(u64),
    Type(String),
    Value(String),
}

fn bits_to_optional_callable(bits: u64) -> Option<u64> {
    if obj_from_bits(bits).is_none() {
        None
    } else {
        Some(bits)
    }
}

fn release_bits(_py: &PyToken<'_>, bits: &[u64]) {
    for bit in bits {
        dec_ref_bits(_py, *bit);
    }
}

fn parse_json_indent_text(_py: &PyToken<'_>, indent_bits: u64) -> Result<Option<String>, u64> {
    let indent_obj = obj_from_bits(indent_bits);
    if indent_obj.is_none() {
        return Ok(None);
    }
    if let Some(value) = to_i64(indent_obj) {
        let n = if value < 0 { 0 } else { value as usize };
        return Ok(Some(" ".repeat(n)));
    }
    if let Some(text) = string_obj_to_owned(indent_obj) {
        return Ok(Some(text));
    }
    Err(raise_exception::<u64>(
        _py,
        BuiltinExc::TypeError,
        "indent must be None, an integer, or a string",
    ))
}

fn parse_json_separator(_py: &PyToken<'_>, bits: u64, name: &str) -> Result<String, u64> {
    let Some(text) = string_obj_to_owned(obj_from_bits(bits)) else {
        let msg = format!("{name} must be a string");
        return Err(raise_exception::<u64>(_py, BuiltinExc::TypeError, &msg));
    };
    Ok(text)
}

fn json_write_indent(out: &mut String, indent_text: Option<&str>, depth: usize) {
    if let Some(indent) = indent_text {
        out.push('\n');
        for _ in 0..depth {
            out.push_str(indent);
        }
    }
}

fn json_float_token(value: f64, allow_nan: bool) -> Result<String, JsonEncodeError> {
    if value.is_finite() {
        return Ok(molt_runtime_core::float_repr::repr_float(value));
    }
    if !allow_nan {
        return Err(JsonEncodeError::Value(
            "Out of range float values are not JSON compliant".to_string(),
        ));
    }
    if value.is_nan() {
        Ok("NaN".to_string())
    } else if value.is_sign_positive() {
        Ok("Infinity".to_string())
    } else {
        Ok("-Infinity".to_string())
    }
}

/// CPython's encoder writes every `int` instance, subclasses and heap-sized
/// values included, as `int.__repr__` does: decimal digits, refused past
/// `sys.set_int_max_str_digits`. `bool` is matched before this.
fn json_int_text(py: &PyToken<'_>, obj: MoltObject) -> Result<Option<String>, JsonEncodeError> {
    let value = int_subclass_value_bits_raw(obj.bits())
        .map(obj_from_bits)
        .unwrap_or(obj);
    if value.is_int()
        && let Some(small) = value.as_int()
    {
        return Ok(Some(small.to_string()));
    }
    let Some(big) = bigint_ptr_from_bits(value.bits()) else {
        return Ok(None);
    };
    crate::object::ops_format::format_bigint_decimal(py, unsafe { bigint_ref(big) })
        .map(Some)
        .map_err(|error| match error {
            crate::object::ops_format::FormatError::Diagnostic(_, message) => {
                JsonEncodeError::Value(message.into_owned())
            }
            crate::object::ops_format::FormatError::Bytes(_, message) => {
                JsonEncodeError::Value(String::from_utf8_lossy(&message).into_owned())
            }
            crate::object::ops_format::FormatError::Pending => {
                JsonEncodeError::Raised(MoltObject::none().bits())
            }
        })
}

fn coerce_dict_key_to_text(
    _py: &PyToken<'_>,
    key: MoltObject,
    allow_nan: bool,
) -> Result<Option<String>, JsonEncodeError> {
    if let Some(s) = string_obj_to_owned(key) {
        return Ok(Some(s));
    }
    if key.is_none() {
        return Ok(Some("null".to_string()));
    }
    if let Some(b) = key.as_bool() {
        return Ok(Some(if b { "true" } else { "false" }.to_string()));
    }
    if let Some(text) = json_int_text(_py, key)? {
        return Ok(Some(text));
    }
    if let Some(f) = key.as_float() {
        return Ok(Some(json_float_token(f, allow_nan)?));
    }
    Ok(None)
}

fn object_to_json_with_options(
    _py: &PyToken<'_>,
    obj: MoltObject,
    out: &mut String,
    options: &JsonDumpsOptions,
    depth: usize,
    stack: &mut Vec<usize>,
    stack_set: &mut HashSet<usize>,
) -> Result<(), JsonEncodeError> {
    if obj.is_none() {
        out.push_str("null");
        return Ok(());
    }
    if let Some(value) = obj.as_bool() {
        out.push_str(if value { "true" } else { "false" });
        return Ok(());
    }
    if let Some(text) = json_int_text(_py, obj)? {
        out.push_str(&text);
        return Ok(());
    }
    if let Some(value) = obj.as_float() {
        out.push_str(&json_float_token(value, options.allow_nan)?);
        return Ok(());
    }

    let Some(ptr) = obj.as_ptr() else {
        let tn = type_name(_py, obj);
        if let Some(default_fn) = options.default_fn {
            let out_bits = unsafe { call_callable1(_py, default_fn, obj.bits()) };
            if exception_pending(_py) {
                return Err(JsonEncodeError::Raised(out_bits));
            }
            return object_to_json_with_options(
                _py,
                obj_from_bits(out_bits),
                out,
                options,
                depth,
                stack,
                stack_set,
            );
        }
        return Err(JsonEncodeError::Type(format!(
            "Object of type {tn} is not JSON serializable"
        )));
    };

    let type_id = unsafe { object_type_id(ptr) };
    match type_id {
        TYPE_ID_STRING => {
            let s = string_obj_to_owned(obj).unwrap_or_default();
            out.push_str(&json_encode_basestring_impl(&s, options.ensure_ascii));
            Ok(())
        }
        TYPE_ID_BYTES | TYPE_ID_BYTEARRAY => Err(JsonEncodeError::Type(
            "Object of type bytes is not JSON serializable".to_string(),
        )),
        TYPE_ID_LIST | TYPE_ID_TUPLE => {
            let marker = ptr as usize;
            if options.check_circular {
                if !stack_set.insert(marker) {
                    return Err(JsonEncodeError::Value(
                        "Circular reference detected".to_string(),
                    ));
                }
                stack.push(marker);
            }

            let Some(elems) = (unsafe {
                crate::object::seq_access::snapshot(_py, ptr, "sequence snapshot allocation failed")
            }) else {
                return Err(JsonEncodeError::Value(
                    "sequence snapshot allocation failed".to_string(),
                ));
            };
            out.push('[');
            for (idx, elem_bits) in elems.iter().enumerate() {
                if idx > 0 {
                    out.push_str(&options.item_separator);
                }
                json_write_indent(out, options.indent_text.as_deref(), depth + 1);
                object_to_json_with_options(
                    _py,
                    obj_from_bits(*elem_bits),
                    out,
                    options,
                    depth + 1,
                    stack,
                    stack_set,
                )?;
            }
            if !elems.is_empty() {
                json_write_indent(out, options.indent_text.as_deref(), depth);
            }
            out.push(']');

            if options.check_circular
                && let Some(popped) = stack.pop()
            {
                stack_set.remove(&popped);
            }
            Ok(())
        }
        TYPE_ID_DICT => {
            let marker = ptr as usize;
            if options.check_circular {
                if !stack_set.insert(marker) {
                    return Err(JsonEncodeError::Value(
                        "Circular reference detected".to_string(),
                    ));
                }
                stack.push(marker);
            }

            let order = unsafe {
                crate::object::ops_dict::dict_snapshot(
                    _py,
                    ptr,
                    if options.sort_keys {
                        crate::object::ops_dict::DictSnapshotKind::Items
                    } else {
                        crate::object::ops_dict::DictSnapshotKind::Entries
                    },
                )
            }
            .ok_or_else(|| JsonEncodeError::Raised(MoltObject::none().bits()))?;
            let order = if options.sort_keys && !order.is_empty() {
                // CPython sorts original (key, value) tuples before key
                // conversion or skipkeys. The ordinary list/tuple comparison
                // authority owns callbacks, truth conversion, ties and errors.
                let list = crate::object::builders::alloc_list_from_snapshot(_py, order);
                if list.is_null() {
                    return Err(JsonEncodeError::Raised(MoltObject::none().bits()));
                }
                let owner = unsafe {
                    crate::object::seq_access::PinnedSequenceItem::from_owned_bits(
                        _py,
                        MoltObject::from_ptr(list).bits(),
                    )
                };
                if !crate::object::ops_list::sort_in_place(
                    _py,
                    owner.bits(),
                    MoltObject::none().bits(),
                    false,
                ) {
                    return Err(JsonEncodeError::Raised(MoltObject::none().bits()));
                }
                // The snapshot pins every sorted tuple through key conversion
                // and recursive encoding, independently of the private list.
                // Retire that list before any JSON/default callbacks.
                unsafe {
                    crate::object::seq_access::snapshot(
                        _py,
                        list,
                        "JSON sorted item snapshot allocation failed",
                    )
                }
                .ok_or_else(|| JsonEncodeError::Raised(MoltObject::none().bits()))?
            } else {
                order
            };
            let width = if options.sort_keys { 1 } else { 2 };
            out.push('{');
            let mut emitted = false;
            for row in order.chunks_exact(width) {
                let (key_bits, val_bits) = if options.sort_keys {
                    let tuple = obj_from_bits(row[0]).as_ptr().expect("dict item tuple");
                    unsafe {
                        (
                            crate::object::seq_access::item(tuple, 0).expect("dict item key"),
                            crate::object::seq_access::item(tuple, 1).expect("dict item value"),
                        )
                    }
                } else {
                    (row[0], row[1])
                };
                let key_obj = obj_from_bits(key_bits);
                let key_text = match coerce_dict_key_to_text(_py, key_obj, options.allow_nan)? {
                    Some(text) => text,
                    None => {
                        if options.skipkeys {
                            continue;
                        }
                        let tn = type_name(_py, key_obj);
                        return Err(JsonEncodeError::Type(format!(
                            "keys must be str, int, float, bool or None, not {tn}"
                        )));
                    }
                };
                // Coerce one key, then encode its value before visiting the
                // next key. Default callbacks and errors must retain that order.
                if emitted {
                    out.push_str(&options.item_separator);
                }
                json_write_indent(out, options.indent_text.as_deref(), depth + 1);
                out.push_str(&json_encode_basestring_impl(
                    &key_text,
                    options.ensure_ascii,
                ));
                out.push_str(&options.key_separator);
                object_to_json_with_options(
                    _py,
                    obj_from_bits(val_bits),
                    out,
                    options,
                    depth + 1,
                    stack,
                    stack_set,
                )?;
                emitted = true;
            }
            if emitted {
                json_write_indent(out, options.indent_text.as_deref(), depth);
            } else if !order.is_empty()
                && options.indent_text.is_some()
                && !crate::object::ops_sys::runtime_target_at_least(_py, 3, 13)
            {
                // CPython 3.12 opens and closes the indentation even when it skips every key.
                json_write_indent(out, options.indent_text.as_deref(), depth + 1);
                json_write_indent(out, options.indent_text.as_deref(), depth);
            }
            out.push('}');

            if options.check_circular
                && let Some(popped) = stack.pop()
            {
                stack_set.remove(&popped);
            }
            Ok(())
        }
        _ => {
            if let Some(default_fn) = options.default_fn {
                let out_bits = unsafe { call_callable1(_py, default_fn, obj.bits()) };
                if exception_pending(_py) {
                    return Err(JsonEncodeError::Raised(out_bits));
                }
                object_to_json_with_options(
                    _py,
                    obj_from_bits(out_bits),
                    out,
                    options,
                    depth,
                    stack,
                    stack_set,
                )
            } else {
                // json/encoder.py writes `o.__class__.__name__`, without a module.
                let tn = class_name_for_error(type_of_bits(_py, obj.bits()));
                Err(JsonEncodeError::Type(format!(
                    "Object of type {tn} is not JSON serializable"
                )))
            }
        }
    }
}

#[allow(
    clippy::too_many_arguments,
    reason = "the body takes the intrinsic ABI's parameters one for one"
)]
pub(crate) fn molt_json_dumps_ex_attached_body(
    _py: &crate::PyToken<'_>,
    obj_bits: u64,
    skipkeys_bits: u64,
    ensure_ascii_bits: u64,
    check_circular_bits: u64,
    allow_nan_bits: u64,
    sort_keys_bits: u64,
    indent_bits: u64,
    item_separator_bits: u64,
    key_separator_bits: u64,
    default_fn_bits: u64,
) -> u64 {
    crate::with_attached_entry_nopanic!(_py, _py, {
        let indent_text = match parse_json_indent_text(_py, indent_bits) {
            Ok(text) => text,
            Err(bits) => return bits,
        };
        let item_separator = match parse_json_separator(_py, item_separator_bits, "item_separator")
        {
            Ok(text) => text,
            Err(bits) => return bits,
        };
        let key_separator = match parse_json_separator(_py, key_separator_bits, "key_separator") {
            Ok(text) => text,
            Err(bits) => return bits,
        };
        let options = JsonDumpsOptions {
            skipkeys: is_truthy(_py, obj_from_bits(skipkeys_bits)),
            ensure_ascii: is_truthy(_py, obj_from_bits(ensure_ascii_bits)),
            check_circular: is_truthy(_py, obj_from_bits(check_circular_bits)),
            allow_nan: is_truthy(_py, obj_from_bits(allow_nan_bits)),
            sort_keys: is_truthy(_py, obj_from_bits(sort_keys_bits)),
            indent_text,
            item_separator,
            key_separator,
            default_fn: bits_to_optional_callable(default_fn_bits),
        };

        let mut out = String::with_capacity(128);
        let mut stack = Vec::new();
        let mut stack_set = HashSet::new();
        match object_to_json_with_options(
            _py,
            obj_from_bits(obj_bits),
            &mut out,
            &options,
            0,
            &mut stack,
            &mut stack_set,
        ) {
            Ok(()) => {
                let ptr = alloc_string(_py, out.as_bytes());
                if ptr.is_null() {
                    return MoltObject::none().bits();
                }
                MoltObject::from_ptr(ptr).bits()
            }
            Err(JsonEncodeError::Raised(bits)) => bits,
            Err(JsonEncodeError::Type(msg)) => {
                raise_exception::<u64>(_py, BuiltinExc::TypeError, &msg)
            }
            Err(JsonEncodeError::Value(msg)) => {
                raise_exception::<u64>(_py, BuiltinExc::ValueError, &msg)
            }
        }
    })
}

/// Return default separators based on indent value.
/// If indent is None -> (", ", ": "), otherwise -> (",", ": ").
pub(crate) fn molt_json_default_separators_attached_body(
    _py: &crate::PyToken<'_>,
    indent_bits: u64,
) -> u64 {
    crate::with_attached_entry_nopanic!(_py, _py, {
        let is_none = obj_from_bits(indent_bits).is_none();
        let (item_sep, key_sep) = if is_none { (", ", ": ") } else { (",", ": ") };
        let item_ptr = alloc_string(_py, item_sep.as_bytes());
        let key_ptr = alloc_string(_py, key_sep.as_bytes());
        if item_ptr.is_null() || key_ptr.is_null() {
            return MoltObject::none().bits();
        }
        let item_bits = MoltObject::from_ptr(item_ptr).bits();
        let key_bits = MoltObject::from_ptr(key_ptr).bits();
        let tuple_ptr = alloc_tuple(_py, &[item_bits, key_bits]);
        dec_ref_bits(_py, item_bits);
        dec_ref_bits(_py, key_bits);
        if tuple_ptr.is_null() {
            return MoltObject::none().bits();
        }
        MoltObject::from_ptr(tuple_ptr).bits()
    })
}

#[cfg(test)]
#[path = "json_tests.rs"]
mod float_text_tests;

include!("../attached_exports_generated/builtins/json.rs");
