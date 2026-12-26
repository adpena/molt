use super::*;
use crate::BuiltinExc;
use crate::builtins::numbers::{index_c_int_from_obj, index_ssize_from_obj};
use crate::object::ops_sys::runtime_target_minor;
use molt_obj_model::text_storage;
use num_traits::ToPrimitive;
use std::collections::HashSet;

fn string_strip_impl(
    _py: &PyToken<'_>,
    hay_bits: u64,
    chars_bits: u64,
    left: bool,
    right: bool,
) -> u64 {
    let chars = obj_from_bits(chars_bits);
    let method = match (left, right) {
        (true, true) => NameId::Strip,
        (true, false) => NameId::Lstrip,
        (false, true) => NameId::Rstrip,
        _ => unreachable!(),
    };
    let Some(hay_ptr) = validate_string_receiver(_py, hay_bits, method) else {
        return MoltObject::none().bits();
    };
    unsafe {
        let hay_bytes = std::slice::from_raw_parts(string_bytes(hay_ptr), string_len(hay_ptr));
        let strip_chars: Option<HashSet<u32>> = if chars.is_none() {
            None
        } else {
            let Some(chars_ptr) = chars
                .as_ptr()
                .filter(|ptr| object_type_id(*ptr) == TYPE_ID_STRING)
            else {
                return raise_exception::<_>(
                    _py,
                    BuiltinExc::TypeError,
                    &format!("{} arg must be None or str", method.as_str()),
                );
            };
            let chars_bytes =
                std::slice::from_raw_parts(string_bytes(chars_ptr), string_len(chars_ptr));
            Some(text_storage::code_points(chars_bytes).collect())
        };
        let data = crate::object::ops::unicode_data_for_bytes(_py, hay_bytes);
        let contains = |code| match &strip_chars {
            Some(chars) => chars.contains(&code),
            None => data.is_space(code),
        };
        let mut start = 0;
        let mut end = hay_bytes.len();
        if left {
            while let Some((next, code)) = text_storage::step(hay_bytes, start, false) {
                if !contains(code) {
                    break;
                }
                start = next;
            }
        }
        if right {
            while end > start {
                let (next, code) = text_storage::step(hay_bytes, end, true).unwrap();
                if !contains(code) {
                    break;
                }
                end = next;
            }
        }
        if start == 0
            && end == hay_bytes.len()
            && type_of_bits(_py, hay_bits) == builtin_classes(_py).str
        {
            inc_ref_bits(_py, hay_bits);
            return hay_bits;
        }
        let ptr = alloc_string_nointern(_py, &hay_bytes[start..end]);
        if ptr.is_null() {
            return MoltObject::none().bits();
        }
        MoltObject::from_ptr(ptr).bits()
    }
}

pub(crate) fn molt_string_strip_attached_body(
    _py: &crate::PyToken<'_>,
    hay_bits: u64,
    chars_bits: u64,
) -> u64 {
    crate::with_attached_entry_nopanic!(_py, _py, {
        string_strip_impl(_py, hay_bits, chars_bits, true, true)
    })
}

/// Write ASCII-lowered bytes from `src` into `dst` using SIMD when available.
/// `dst` must have the same length as `src`. All bytes in `src` must be ASCII.
#[inline]
pub(super) fn ascii_lower_into(src: &[u8], dst: &mut [u8]) {
    debug_assert_eq!(src.len(), dst.len());
    let mut i = 0usize;
    #[cfg(target_arch = "aarch64")]
    {
        if src.len() >= 16 && std::arch::is_aarch64_feature_detected!("neon") {
            unsafe {
                use std::arch::aarch64::*;
                let upper_a = vdupq_n_u8(b'A');
                let upper_z = vdupq_n_u8(b'Z');
                let case_bit = vdupq_n_u8(0x20);
                while i + 16 <= src.len() {
                    let v = vld1q_u8(src.as_ptr().add(i));
                    let is_upper = vandq_u8(vcgeq_u8(v, upper_a), vcleq_u8(v, upper_z));
                    let to_lower = vandq_u8(is_upper, case_bit);
                    let result = vorrq_u8(v, to_lower);
                    vst1q_u8(dst.as_mut_ptr().add(i), result);
                    i += 16;
                }
            }
        }
    }
    #[cfg(target_arch = "x86_64")]
    {
        if src.len() >= 16 && std::arch::is_x86_feature_detected!("sse2") {
            unsafe {
                use std::arch::x86_64::*;
                let case_bit = _mm_set1_epi8(0x20);
                while i + 16 <= src.len() {
                    let v = _mm_loadu_si128(src.as_ptr().add(i) as *const __m128i);
                    let ge_a = _mm_cmpgt_epi8(v, _mm_set1_epi8(b'A' as i8 - 1));
                    let le_z = _mm_cmpgt_epi8(_mm_set1_epi8(b'Z' as i8 + 1), v);
                    let is_upper = _mm_and_si128(ge_a, le_z);
                    let to_lower = _mm_and_si128(is_upper, case_bit);
                    let result = _mm_or_si128(v, to_lower);
                    _mm_storeu_si128(dst.as_mut_ptr().add(i) as *mut __m128i, result);
                    i += 16;
                }
            }
        }
    }
    for j in i..src.len() {
        dst[j] = if src[j].is_ascii_uppercase() {
            src[j].to_ascii_lowercase()
        } else {
            src[j]
        };
    }
}

/// Write ASCII-uppered bytes from `src` into `dst` using SIMD when available.
/// `dst` must have the same length as `src`. All bytes in `src` must be ASCII.
#[inline]
pub(super) fn ascii_upper_into(src: &[u8], dst: &mut [u8]) {
    debug_assert_eq!(src.len(), dst.len());
    let mut i = 0usize;
    #[cfg(target_arch = "aarch64")]
    {
        if src.len() >= 16 && std::arch::is_aarch64_feature_detected!("neon") {
            unsafe {
                use std::arch::aarch64::*;
                let lower_a = vdupq_n_u8(b'a');
                let lower_z = vdupq_n_u8(b'z');
                let case_bit = vdupq_n_u8(0x20);
                while i + 16 <= src.len() {
                    let v = vld1q_u8(src.as_ptr().add(i));
                    let is_lower = vandq_u8(vcgeq_u8(v, lower_a), vcleq_u8(v, lower_z));
                    let clear = vandq_u8(is_lower, case_bit);
                    let result = veorq_u8(v, clear);
                    vst1q_u8(dst.as_mut_ptr().add(i), result);
                    i += 16;
                }
            }
        }
    }
    #[cfg(target_arch = "x86_64")]
    {
        if src.len() >= 16 && std::arch::is_x86_feature_detected!("sse2") {
            unsafe {
                use std::arch::x86_64::*;
                let case_bit = _mm_set1_epi8(0x20);
                while i + 16 <= src.len() {
                    let v = _mm_loadu_si128(src.as_ptr().add(i) as *const __m128i);
                    let ge_a = _mm_cmpgt_epi8(v, _mm_set1_epi8(b'a' as i8 - 1));
                    let le_z = _mm_cmpgt_epi8(_mm_set1_epi8(b'z' as i8 + 1), v);
                    let is_lower = _mm_and_si128(ge_a, le_z);
                    let clear = _mm_and_si128(is_lower, case_bit);
                    let result = _mm_xor_si128(v, clear);
                    _mm_storeu_si128(dst.as_mut_ptr().add(i) as *mut __m128i, result);
                    i += 16;
                }
            }
        }
    }
    for j in i..src.len() {
        dst[j] = if src[j].is_ascii_lowercase() {
            src[j].to_ascii_uppercase()
        } else {
            src[j]
        };
    }
}

pub(crate) fn molt_string_lstrip_attached_body(
    _py: &crate::PyToken<'_>,
    hay_bits: u64,
    chars_bits: u64,
) -> u64 {
    crate::with_attached_entry_nopanic!(_py, _py, {
        string_strip_impl(_py, hay_bits, chars_bits, true, false)
    })
}

pub(crate) fn molt_string_rstrip_attached_body(
    _py: &crate::PyToken<'_>,
    hay_bits: u64,
    chars_bits: u64,
) -> u64 {
    crate::with_attached_entry_nopanic!(_py, _py, {
        string_strip_impl(_py, hay_bits, chars_bits, false, true)
    })
}

/// The storage of a `str` method's receiver.
///
/// # Safety
/// The caller holds a reference to the receiver as long as it reads the storage.
unsafe fn receiver<'a>(py: &PyToken<'_>, bits: u64, method: NameId) -> Option<&'a [u8]> {
    let ptr = validate_string_receiver(py, bits, method)?;
    Some(unsafe { std::slice::from_raw_parts(string_bytes(ptr), string_len(ptr)) })
}

/// The storage of a `str`, or None for any other object.
///
/// # Safety
/// The caller holds a reference to the object as long as it reads the storage.
unsafe fn string_storage<'a>(bits: u64) -> Option<&'a [u8]> {
    let ptr = obj_from_bits(bits).as_ptr()?;
    unsafe {
        (object_type_id(ptr) == TYPE_ID_STRING)
            .then(|| std::slice::from_raw_parts(string_bytes(ptr), string_len(ptr)))
    }
}

/// The storage of a `str` argument, or the refusal of `_PyArg_BadArgument`.
///
/// # Safety
/// The caller holds a reference to the argument as long as it reads the storage.
unsafe fn string_argument<'a>(py: &PyToken<'_>, bits: u64, label: &str) -> Result<&'a [u8], u64> {
    unsafe { string_storage(bits) }.ok_or_else(|| bad_argument(py, label, "str", bits))
}

fn new_string(py: &PyToken<'_>, text: &[u8]) -> u64 {
    let ptr = alloc_string(py, text);
    if ptr.is_null() {
        return MoltObject::none().bits();
    }
    MoltObject::from_ptr(ptr).bits()
}

/// `text`, a part of the receiver. A `str` that kept all its text is returned itself.
fn part_of_receiver(py: &PyToken<'_>, hay_bits: u64, hay: &[u8], text: &[u8]) -> u64 {
    if text.len() == hay.len() && type_of_bits(py, hay_bits) == builtin_classes(py).str {
        inc_ref_bits(py, hay_bits);
        return hay_bits;
    }
    new_string(py, text)
}

pub(crate) fn molt_string_removeprefix_attached_body(
    _py: &crate::PyToken<'_>,
    hay_bits: u64,
    prefix_bits: u64,
) -> u64 {
    crate::with_attached_entry_nopanic!(_py, _py, {
        let Some(hay) = (unsafe { receiver(_py, hay_bits, NameId::Removeprefix) }) else {
            return MoltObject::none().bits();
        };
        match unsafe { string_argument(_py, prefix_bits, "removeprefix() argument") } {
            Ok(prefix) => {
                let rest = hay.strip_prefix(prefix).unwrap_or(hay);
                part_of_receiver(_py, hay_bits, hay, rest)
            }
            Err(raised) => raised,
        }
    })
}

pub(crate) fn molt_string_removesuffix_attached_body(
    _py: &crate::PyToken<'_>,
    hay_bits: u64,
    suffix_bits: u64,
) -> u64 {
    crate::with_attached_entry_nopanic!(_py, _py, {
        let Some(hay) = (unsafe { receiver(_py, hay_bits, NameId::Removesuffix) }) else {
            return MoltObject::none().bits();
        };
        match unsafe { string_argument(_py, suffix_bits, "removesuffix() argument") } {
            Ok(suffix) => {
                let rest = hay.strip_suffix(suffix).unwrap_or(hay);
                part_of_receiver(_py, hay_bits, hay, rest)
            }
            Err(raised) => raised,
        }
    })
}

/// The one code point of a fill argument, as storage.
///
/// # Safety
/// The caller holds a reference to the argument as long as it reads the storage.
unsafe fn fill_argument<'a>(py: &PyToken<'_>, fill_bits: u64) -> Option<&'a [u8]> {
    if fill_bits == missing_bits(py) {
        return Some(b" ");
    }
    let message = match unsafe { string_storage(fill_bits) } {
        Some(fill) if text_storage::code_points(fill).take(2).count() == 1 => return Some(fill),
        Some(_) => "The fill character must be exactly one character long".to_owned(),
        None => format!(
            "The fill character must be a unicode character, not {}",
            class_name_for_error(type_of_bits(py, fill_bits))
        ),
    };
    raise_exception(py, BuiltinExc::TypeError, &message)
}

/// `head`, `left` fills, `body` and `right` fills.
fn padded(
    py: &PyToken<'_>,
    (head, body): (&[u8], &[u8]),
    fill: &[u8],
    (left, right): (usize, usize),
) -> u64 {
    let mut out = Vec::new();
    let size = left
        .checked_add(right)
        .and_then(|count| count.checked_mul(fill.len()))
        .and_then(|size| size.checked_add(head.len() + body.len()));
    if size.is_none_or(|size| out.try_reserve_exact(size).is_err()) {
        return raise_exception(py, BuiltinExc::MemoryError, "");
    }
    let pad = |out: &mut Vec<u8>, count: usize| match fill {
        [byte] => out.resize(out.len() + count, *byte),
        _ => (0..count).for_each(|_| out.extend_from_slice(fill)),
    };
    out.extend_from_slice(head);
    pad(&mut out, left);
    out.extend_from_slice(body);
    pad(&mut out, right);
    new_string(py, &out)
}

/// Pad the receiver to `width` code points. `left` gives the fills before the
/// text from the number of fills and the width.
fn align(
    py: &PyToken<'_>,
    hay_bits: u64,
    width_bits: u64,
    fill_bits: u64,
    method: NameId,
    left: impl FnOnce(usize, usize) -> usize,
) -> u64 {
    let none = MoltObject::none().bits();
    let Some(hay) = (unsafe { receiver(py, hay_bits, method) }) else {
        return none;
    };
    let width = index_ssize_from_obj(py, width_bits);
    if exception_pending(py) {
        return none;
    }
    let Some(fill) = (unsafe { fill_argument(py, fill_bits) }) else {
        return none;
    };
    let width = width.max(0) as usize;
    let pad = width.saturating_sub(utf8_codepoint_count_cached(py, hay, None) as usize);
    if pad == 0 {
        return part_of_receiver(py, hay_bits, hay, hay);
    }
    let left = left(pad, width);
    padded(py, (&[], hay), fill, (left, pad - left))
}

pub(crate) fn molt_string_zfill_attached_body(
    _py: &crate::PyToken<'_>,
    hay_bits: u64,
    width_bits: u64,
) -> u64 {
    crate::with_attached_entry_nopanic!(_py, _py, {
        let none = MoltObject::none().bits();
        let Some(hay) = (unsafe { receiver(_py, hay_bits, NameId::Zfill) }) else {
            return none;
        };
        let width = index_ssize_from_obj(_py, width_bits);
        if exception_pending(_py) {
            return none;
        }
        let pad = (width.max(0) as usize)
            .saturating_sub(utf8_codepoint_count_cached(_py, hay, None) as usize);
        if pad == 0 {
            return part_of_receiver(_py, hay_bits, hay, hay);
        }
        let sign = usize::from(matches!(hay.first(), Some(b'+' | b'-')));
        padded(_py, hay.split_at(sign), b"0", (pad, 0))
    })
}

pub(crate) fn molt_string_center_attached_body(
    _py: &crate::PyToken<'_>,
    hay_bits: u64,
    width_bits: u64,
    fill_bits: u64,
) -> u64 {
    crate::with_attached_entry_nopanic!(_py, _py, {
        // The odd fill goes to the right, unless the width is odd too
        // (Objects/unicodeobject.c, unicode_center_impl).
        align(
            _py,
            hay_bits,
            width_bits,
            fill_bits,
            NameId::Center,
            |pad, width| pad / 2 + (pad & width & 1),
        )
    })
}

pub(crate) fn molt_string_ljust_attached_body(
    _py: &crate::PyToken<'_>,
    hay_bits: u64,
    width_bits: u64,
    fill_bits: u64,
) -> u64 {
    crate::with_attached_entry_nopanic!(_py, _py, {
        align(
            _py,
            hay_bits,
            width_bits,
            fill_bits,
            NameId::Ljust,
            |_, _| 0,
        )
    })
}

pub(crate) fn molt_string_rjust_attached_body(
    _py: &crate::PyToken<'_>,
    hay_bits: u64,
    width_bits: u64,
    fill_bits: u64,
) -> u64 {
    crate::with_attached_entry_nopanic!(_py, _py, {
        align(
            _py,
            hay_bits,
            width_bits,
            fill_bits,
            NameId::Rjust,
            |pad, _| pad,
        )
    })
}

pub(crate) fn molt_string_expandtabs_attached_body(
    _py: &crate::PyToken<'_>,
    hay_bits: u64,
    tabsize_bits: u64,
) -> u64 {
    crate::with_attached_entry_nopanic!(_py, _py, {
        let none = MoltObject::none().bits();
        let Some(hay) = (unsafe { receiver(_py, hay_bits, NameId::Expandtabs) }) else {
            return none;
        };
        let tabsize = if tabsize_bits == missing_bits(_py) {
            8
        } else {
            match index_c_int_from_obj(_py, tabsize_bits) {
                Some(size) => size.max(0) as usize,
                None => return none,
            }
        };
        if !hay.contains(&b'\t') {
            return part_of_receiver(_py, hay_bits, hay, hay);
        }
        let mut out: Vec<u8> = Vec::with_capacity(hay.len());
        let mut column = 0;
        // Each part but the first follows a tab.
        for (index, part) in hay.split(|&byte| byte == b'\t').enumerate() {
            if index > 0 && tabsize > 0 {
                let spaces = tabsize - column % tabsize;
                if out.try_reserve(spaces).is_err() {
                    return raise_exception(_py, BuiltinExc::MemoryError, "");
                }
                out.resize(out.len() + spaces, b' ');
                column = 0;
            }
            out.extend_from_slice(part);
            let line = part
                .iter()
                .rposition(|byte| matches!(byte, b'\n' | b'\r'))
                .map_or(0, |end| {
                    column = 0;
                    end + 1
                });
            column += utf8_codepoint_count_cached(_py, &part[line..], None) as usize;
        }
        new_string(_py, &out)
    })
}

/// Append what a translate table gave for one character.
fn push_mapping(py: &PyToken<'_>, out: &mut Vec<u8>, mapped_bits: u64) -> Option<()> {
    let mapped = obj_from_bits(mapped_bits);
    if mapped.is_none() {
        return Some(());
    }
    if let Some(text) = unsafe { string_storage(mapped_bits) } {
        out.extend_from_slice(text);
        return Some(());
    }
    let Some(code) = to_bigint(mapped) else {
        return raise_exception(
            py,
            BuiltinExc::TypeError,
            "character mapping must return integer, None or str",
        );
    };
    match code.to_u32().filter(|&code| code <= 0x10_FFFF) {
        Some(code) => {
            text_storage::push_code_point(out, code);
            Some(())
        }
        None => raise_exception(
            py,
            BuiltinExc::ValueError,
            "character mapping must be in range(0x110000)",
        ),
    }
}

pub(crate) fn molt_string_translate_attached_body(
    _py: &crate::PyToken<'_>,
    hay_bits: u64,
    table_bits: u64,
) -> u64 {
    crate::with_attached_entry_nopanic!(_py, _py, {
        let none = MoltObject::none().bits();
        let Some(hay) = (unsafe { receiver(_py, hay_bits, NameId::Translate) }) else {
            return none;
        };
        // A dict subclass can answer for itself.
        let dict = (type_of_bits(_py, table_bits) == builtin_classes(_py).dict)
            .then(|| obj_from_bits(table_bits).as_ptr())
            .flatten();
        let mut out = Vec::with_capacity(hay.len());
        for code in text_storage::code_points(hay) {
            let key_bits = MoltObject::from_int(i64::from(code)).bits();
            let mapped = if let Some(dict) = dict {
                match unsafe { dict_get_in_place(_py, dict, key_bits) } {
                    Ok(Some(mapped)) => {
                        inc_ref_bits(_py, mapped);
                        Some(mapped)
                    }
                    Ok(None) => None,
                    Err(()) => return none,
                }
            } else {
                let mapped = molt_getitem_method_attached_body(_py, table_bits, key_bits);
                if !exception_pending(_py) {
                    Some(mapped)
                } else if crate::builtins::exceptions::take_pending_kind(
                    _py,
                    BuiltinExc::LookupError,
                ) {
                    None
                } else {
                    return none;
                }
            };
            let Some(mapped) = mapped else {
                text_storage::push_code_point(&mut out, code);
                continue;
            };
            let pushed = push_mapping(_py, &mut out, mapped);
            dec_ref_bits(_py, mapped);
            if pushed.is_none() {
                return none;
            }
        }
        new_string(_py, &out)
    })
}

/// Fill a new translate table from the arguments of `maketrans`.
fn fill_table(
    py: &PyToken<'_>,
    table: *mut u8,
    x_bits: u64,
    y_bits: u64,
    z_bits: u64,
) -> Option<()> {
    let set = |key: u64, value: u64| {
        let stored = unsafe { dict_set_in_place(py, table, key, value) };
        (stored && !exception_pending(py)).then_some(())
    };
    let code = |code: u32| MoltObject::from_int(i64::from(code)).bits();
    if y_bits != missing_bits(py) {
        let y = unsafe { string_argument(py, y_bits, "maketrans() argument 2") }.ok()?;
        let z = if z_bits == missing_bits(py) {
            &[][..]
        } else {
            unsafe { string_argument(py, z_bits, "maketrans() argument 3") }.ok()?
        };
        let Some(x) = (unsafe { string_storage(x_bits) }) else {
            return raise_exception(
                py,
                BuiltinExc::TypeError,
                "first maketrans argument must be a string if there is a second argument",
            );
        };
        if text_storage::code_points(x).count() != text_storage::code_points(y).count() {
            return raise_exception(
                py,
                BuiltinExc::ValueError,
                "the first two maketrans arguments must have equal length",
            );
        }
        for (from, to) in text_storage::code_points(x).zip(text_storage::code_points(y)) {
            set(code(from), code(to))?;
        }
        return text_storage::code_points(z)
            .try_for_each(|deleted| set(code(deleted), MoltObject::none().bits()));
    }
    let source = (type_of_bits(py, x_bits) == builtin_classes(py).dict)
        .then(|| obj_from_bits(x_bits).as_ptr())
        .flatten();
    let Some(source) = source else {
        return raise_exception(
            py,
            BuiltinExc::TypeError,
            "if you give only one argument to maketrans it must be a dict",
        );
    };
    // CPython 3.14 lost a space in each message.
    let since_3_14 = runtime_target_minor(py) >= 14;
    let pairs = unsafe {
        crate::object::ops_dict::dict_snapshot(
            py,
            source,
            crate::object::ops_dict::DictSnapshotKind::Entries,
        )
    }?;
    for &[key, value] in pairs.as_chunks::<2>().0 {
        let key = match unsafe { string_storage(key) } {
            Some(text) => {
                let mut points = text_storage::code_points(text);
                let (Some(point), None) = (points.next(), points.next()) else {
                    return raise_exception(
                        py,
                        BuiltinExc::ValueError,
                        if since_3_14 {
                            "string keys in translatetable must be of length 1"
                        } else {
                            "string keys in translate table must be of length 1"
                        },
                    );
                };
                code(point)
            }
            None if to_bigint(obj_from_bits(key)).is_some() => key,
            None => {
                return raise_exception(
                    py,
                    BuiltinExc::TypeError,
                    if since_3_14 {
                        "keys in translate table mustbe strings or integers"
                    } else {
                        "keys in translate table must be strings or integers"
                    },
                );
            }
        };
        set(key, value)?;
    }
    Some(())
}

pub(crate) fn molt_string_maketrans_attached_body(
    _py: &crate::PyToken<'_>,
    x_bits: u64,
    y_bits: u64,
    z_bits: u64,
) -> u64 {
    crate::with_attached_entry_nopanic!(_py, _py, {
        let table = alloc_dict_with_pairs(_py, &[]);
        if table.is_null() {
            return MoltObject::none().bits();
        }
        let table_bits = MoltObject::from_ptr(table).bits();
        if fill_table(_py, table, x_bits, y_bits, z_bits).is_none() {
            dec_ref_bits(_py, table_bits);
            return MoltObject::none().bits();
        }
        table_bits
    })
}

include!("../attached_exports_generated/object/ops_string_affix.rs");

#[cfg(test)]
mod whitespace_contract_tests {
    use super::*;

    #[test]
    fn split_contract_ascii_scalar_and_vector_predicates_match_generated_authority() {
        for code in 0u8..128 {
            for len in [1, 15, 16, 17, 33] {
                let data = vec![code; len];
                assert_eq!(
                    simd_is_all_ascii_text_whitespace(&data),
                    molt_obj_model::unicode::UnicodeData::for_version((3, 12))
                        .unwrap()
                        .is_space(u32::from(code)),
                    "text code={code} len={len}"
                );
                assert_eq!(
                    crate::object::ops::simd_is_all_ascii_whitespace(&data),
                    crate::object::ops_bytes::bytes_ascii_space(code),
                    "bytes code={code} len={len}"
                );
            }
        }
        assert!(!simd_is_all_ascii_text_whitespace(b""));
    }

    #[test]
    fn split_contract_text_trim_and_isspace_share_wtf8_whitespace() {
        let _transaction = crate::test_support::RuntimeTestTransaction::new();
        crate::with_gil_entry_nopanic!(py, {
            let none = MoltObject::none().bits();
            for whitespace in [
                b"\x0b".as_slice(),
                b"\x1c",
                b"\x1d",
                b"\x1e",
                b"\x1f",
                b"\xc2\xa0",
                b"\xe2\x80\x83",
            ] {
                let bytes = [whitespace, b"\xed\xa0\x80x", whitespace].concat();
                let hay = alloc_string(py, &bytes);
                assert!(!hay.is_null());
                let hay = MoltObject::from_ptr(hay).bits();
                let space = alloc_string(py, whitespace);
                assert!(!space.is_null());
                let space = MoltObject::from_ptr(space).bits();
                assert_eq!(
                    crate::object::ops_string::molt_string_isspace_attached_body(py, space),
                    MoltObject::from_bool(true).bits()
                );
                assert_eq!(
                    crate::object::ops_string::molt_string_isspace_attached_body(py, hay),
                    MoltObject::from_bool(false).bits()
                );
                let methods: [(unsafe extern "C" fn(u64, u64, u64) -> u64, Vec<u8>); 3] = [
                    (molt_string_strip, b"\xed\xa0\x80x".to_vec()),
                    (
                        molt_string_lstrip,
                        [b"\xed\xa0\x80x".as_slice(), whitespace].concat(),
                    ),
                    (molt_string_rstrip, [whitespace, b"\xed\xa0\x80x"].concat()),
                ];
                for (trim, expected) in methods {
                    let result = unsafe { trim(py.attached_context(), hay, none) };
                    assert!(!exception_pending(py));
                    let ptr = obj_from_bits(result).as_ptr().unwrap();
                    unsafe {
                        assert_eq!(
                            std::slice::from_raw_parts(string_bytes(ptr), string_len(ptr)),
                            expected
                        );
                    }
                    dec_ref_bits(py, result);
                }
                dec_ref_bits(py, space);
                dec_ref_bits(py, hay);
            }
            let chars = alloc_string(py, b"\xed\xa0\x80");
            let hay = alloc_string(py, b"\xed\xa0\x80x\xed\xa0\x80");
            assert!(!chars.is_null() && !hay.is_null());
            let chars = MoltObject::from_ptr(chars).bits();
            let hay = MoltObject::from_ptr(hay).bits();
            let result = molt_string_strip_attached_body(py, hay, chars);
            assert!(!exception_pending(py));
            let ptr = obj_from_bits(result).as_ptr().unwrap();
            unsafe {
                assert_eq!(
                    std::slice::from_raw_parts(string_bytes(ptr), string_len(ptr)),
                    b"x"
                );
            }
            for bits in [result, hay, chars] {
                dec_ref_bits(py, bits);
            }
        });
    }
}
