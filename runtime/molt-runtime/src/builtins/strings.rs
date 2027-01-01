use crate::BuiltinExc;
use crate::PyToken;
use crate::object::list_mutation::OwnedListBuilder;
use crate::object::ops_bytes::bytes_ascii_space;
use crate::runtime_flags::{self, RuntimeFlag};
use memchr::{memchr, memchr2, memmem};
use molt_obj_model::MoltObject;
use molt_obj_model::byte_replace::replace_bytes;

use crate::const_data_cache::{
    ConstDataLiteralKind, const_data_literal_insert, const_data_literal_lookup,
};
use crate::{
    MAX_SMALL_LIST, alloc_bytes, alloc_string, inc_ref_bits, usize_from_bits,
    utf8_codepoint_count_cached,
};

pub(crate) fn bytes_find_impl(hay_bytes: &[u8], needle_bytes: &[u8]) -> i64 {
    if needle_bytes.is_empty() {
        return 0;
    }
    if needle_bytes.len() == 1 {
        return memchr(needle_bytes[0], hay_bytes)
            .map(|v| v as i64)
            .unwrap_or(-1);
    }
    if needle_bytes.len() <= 4 {
        return bytes_find_short(hay_bytes, needle_bytes)
            .map(|v| v as i64)
            .unwrap_or(-1);
    }
    memmem::find(hay_bytes, needle_bytes)
        .map(|v| v as i64)
        .unwrap_or(-1)
}

pub(crate) fn bytes_rfind_impl(hay_bytes: &[u8], needle_bytes: &[u8]) -> i64 {
    if needle_bytes.is_empty() {
        return hay_bytes.len() as i64;
    }
    if needle_bytes.len() == 1 {
        return memchr::memrchr(needle_bytes[0], hay_bytes)
            .map(|v| v as i64)
            .unwrap_or(-1);
    }
    memmem::rfind(hay_bytes, needle_bytes)
        .map(|v| v as i64)
        .unwrap_or(-1)
}

pub(crate) fn bytes_count_impl(hay_bytes: &[u8], needle_bytes: &[u8]) -> i64 {
    if needle_bytes.is_empty() {
        return hay_bytes.len() as i64 + 1;
    }
    if needle_bytes.len() == 1 {
        return memchr::memchr_iter(needle_bytes[0], hay_bytes).count() as i64;
    }
    if needle_bytes.len() <= 4 {
        return bytes_count_short(hay_bytes, needle_bytes);
    }
    let finder = memmem::Finder::new(needle_bytes);
    finder.find_iter(hay_bytes).count() as i64
}

fn bytes_find_short(hay: &[u8], needle: &[u8]) -> Option<usize> {
    let needle_len = needle.len();
    let first = needle[0];
    let mut search = 0usize;
    match needle_len {
        2 => {
            let b1 = needle[1];
            while let Some(idx) = memchr(first, &hay[search..]) {
                let pos = search + idx;
                if pos + 1 < hay.len() && hay[pos + 1] == b1 {
                    return Some(pos);
                }
                search = pos + 1;
            }
        }
        3 => {
            let b1 = needle[1];
            let b2 = needle[2];
            while let Some(idx) = memchr(first, &hay[search..]) {
                let pos = search + idx;
                if pos + 2 < hay.len() && hay[pos + 1] == b1 && hay[pos + 2] == b2 {
                    return Some(pos);
                }
                search = pos + 1;
            }
        }
        4 => {
            let b1 = needle[1];
            let b2 = needle[2];
            let b3 = needle[3];
            while let Some(idx) = memchr(first, &hay[search..]) {
                let pos = search + idx;
                if pos + 3 < hay.len()
                    && hay[pos + 1] == b1
                    && hay[pos + 2] == b2
                    && hay[pos + 3] == b3
                {
                    return Some(pos);
                }
                search = pos + 1;
            }
        }
        _ => {
            while let Some(idx) = memchr(first, &hay[search..]) {
                let pos = search + idx;
                if pos + needle_len <= hay.len() && &hay[pos..pos + needle_len] == needle {
                    return Some(pos);
                }
                search = pos + 1;
            }
        }
    }
    None
}

fn bytes_count_short(hay: &[u8], needle: &[u8]) -> i64 {
    let needle_len = needle.len();
    let first = needle[0];
    let mut count = 0i64;
    let mut search = 0usize;
    match needle_len {
        2 => {
            let b1 = needle[1];
            let mut next_allowed = 0usize;
            for pos in memchr::memchr_iter(first, hay) {
                if pos < next_allowed {
                    continue;
                }
                if pos + 1 < hay.len() && hay[pos + 1] == b1 {
                    count += 1;
                    next_allowed = pos + 2;
                }
            }
        }
        3 => {
            let b1 = needle[1];
            let b2 = needle[2];
            while let Some(idx) = memchr(first, &hay[search..]) {
                let pos = search + idx;
                if pos + 2 < hay.len() && hay[pos + 1] == b1 && hay[pos + 2] == b2 {
                    count += 1;
                    search = pos + 3;
                } else {
                    search = pos + 1;
                }
            }
        }
        4 => {
            let b1 = needle[1];
            let b2 = needle[2];
            let b3 = needle[3];
            while let Some(idx) = memchr(first, &hay[search..]) {
                let pos = search + idx;
                if pos + 3 < hay.len()
                    && hay[pos + 1] == b1
                    && hay[pos + 2] == b2
                    && hay[pos + 3] == b3
                {
                    count += 1;
                    search = pos + 4;
                } else {
                    search = pos + 1;
                }
            }
        }
        _ => {
            while let Some(idx) = memchr(first, &hay[search..]) {
                let pos = search + idx;
                if pos + needle_len <= hay.len() && &hay[pos..pos + needle_len] == needle {
                    count += 1;
                    search = pos + needle_len;
                } else {
                    search = pos + 1;
                }
            }
        }
    }
    count
}

pub(crate) fn replace_bytes_impl_limit(
    hay: &[u8],
    needle: &[u8],
    replacement: &[u8],
    limit: usize,
) -> Vec<u8> {
    if limit == 0 {
        return hay.to_vec();
    }
    if needle.is_empty() {
        let max_inserts = limit.min(hay.len() + 1);
        if max_inserts == 0 {
            return hay.to_vec();
        }
        let extra = replacement.len().saturating_mul(max_inserts);
        let mut out = Vec::with_capacity(hay.len().saturating_add(extra));
        let mut inserted = 0usize;
        if inserted < max_inserts {
            out.extend_from_slice(replacement);
            inserted += 1;
        }
        for &byte in hay {
            out.push(byte);
            if inserted < max_inserts {
                out.extend_from_slice(replacement);
                inserted += 1;
            }
        }
        return out;
    }
    let mut out = Vec::with_capacity(hay.len());
    let finder = memmem::Finder::new(needle);
    let mut start = 0usize;
    for (replaced, idx) in finder.find_iter(hay).enumerate() {
        if replaced >= limit {
            break;
        }
        out.extend_from_slice(&hay[start..idx]);
        out.extend_from_slice(replacement);
        start = idx + needle.len();
    }
    out.extend_from_slice(&hay[start..]);
    out
}

pub(crate) fn replace_string_impl(
    _py: &PyToken<'_>,
    hay_ptr: *mut u8,
    hay_bytes: &[u8],
    needle_bytes: &[u8],
    replacement_bytes: &[u8],
    count: i64,
) -> Option<Vec<u8>> {
    if count == 0 {
        return Some(hay_bytes.to_vec());
    }
    if count > 0 {
        let limit = count as usize;
        if needle_bytes.is_empty() {
            if hay_bytes.is_ascii() && replacement_bytes.is_ascii() {
                return Some(replace_bytes_impl_limit(
                    hay_bytes,
                    needle_bytes,
                    replacement_bytes,
                    limit,
                ));
            }
            let hay_str = unsafe { std::str::from_utf8_unchecked(hay_bytes) };
            let replacement_str = unsafe { std::str::from_utf8_unchecked(replacement_bytes) };
            let codepoints =
                utf8_codepoint_count_cached(_py, hay_bytes, Some(hay_ptr as usize)) as usize;
            let max_inserts = limit.min(codepoints + 1);
            if max_inserts == 0 {
                return Some(hay_bytes.to_vec());
            }
            let mut out =
                String::with_capacity(hay_str.len() + replacement_str.len() * max_inserts);
            let mut inserted = 0usize;
            if inserted < max_inserts {
                out.push_str(replacement_str);
                inserted += 1;
            }
            for ch in hay_str.chars() {
                out.push(ch);
                if inserted < max_inserts {
                    out.push_str(replacement_str);
                    inserted += 1;
                }
            }
            return Some(out.into_bytes());
        }
        return Some(replace_bytes_impl_limit(
            hay_bytes,
            needle_bytes,
            replacement_bytes,
            limit,
        ));
    }
    if needle_bytes.is_empty() {
        if hay_bytes.is_ascii() && replacement_bytes.is_ascii() {
            return Some(replace_bytes(hay_bytes, needle_bytes, replacement_bytes));
        }
        let hay_str = unsafe { std::str::from_utf8_unchecked(hay_bytes) };
        let replacement_str = unsafe { std::str::from_utf8_unchecked(replacement_bytes) };
        let codepoints =
            utf8_codepoint_count_cached(_py, hay_bytes, Some(hay_ptr as usize)) as usize;
        let mut out =
            String::with_capacity(hay_str.len() + replacement_str.len() * (codepoints + 1));
        out.push_str(replacement_str);
        for ch in hay_str.chars() {
            out.push(ch);
            out.push_str(replacement_str);
        }
        return Some(out.into_bytes());
    }
    Some(replace_bytes(hay_bytes, needle_bytes, replacement_bytes))
}

fn split_list<'a, 'py>(py: &'a PyToken<'py>, reserve: usize) -> Option<OwnedListBuilder<'a, 'py>> {
    OwnedListBuilder::with_capacity(py, reserve.max(MAX_SMALL_LIST))
}

fn push_allocated_split_part<'a, 'py>(
    list: OwnedListBuilder<'a, 'py>,
    part: *mut u8,
) -> Option<OwnedListBuilder<'a, 'py>> {
    let part = std::ptr::NonNull::new(part)?;
    // String, bytes and bytearray allocators transfer an owned reference.
    unsafe { list.push_owned(MoltObject::from_ptr(part.as_ptr()).bits()) }
}

fn build_explicit_split_list<'a, 'py>(
    py: &'a PyToken<'py>,
    hay: &[u8],
    needle_len: usize,
    matches: impl IntoIterator<Item = usize>,
    match_bound: usize,
    mut push_part: impl FnMut(OwnedListBuilder<'a, 'py>, &[u8]) -> Option<OwnedListBuilder<'a, 'py>>,
) -> Option<u64> {
    let mut list = split_list(py, match_bound + 1)?;
    let mut start = 0;
    for idx in matches {
        list = push_part(list, &hay[start..idx])?;
        start = idx + needle_len;
    }
    Some(push_part(list, &hay[start..])?.finish())
}

fn split_from_forward_search<'a, 'py>(
    _py: &'a PyToken<'py>,
    hay: &[u8],
    needle_len: usize,
    matches: impl Iterator<Item = usize>,
    limit: usize,
    push_part: impl FnMut(OwnedListBuilder<'a, 'py>, &[u8]) -> Option<OwnedListBuilder<'a, 'py>>,
) -> Option<u64> {
    let matches = matches.take(limit);
    if limit < MAX_SMALL_LIST {
        return build_explicit_split_list(_py, hay, needle_len, matches, limit, push_part);
    }
    let indices: Vec<_> = matches.collect();
    let count = indices.len();
    build_explicit_split_list(_py, hay, needle_len, indices, count, push_part)
}

/// Find disjoint delimiters in the requested direction, then emit parts in
/// source order. Direction matters for overlapping multi-byte delimiters even
/// when the number of splits is unlimited.
fn explicit_split_to_list<'a, 'py>(
    _py: &'a PyToken<'py>,
    hay: &[u8],
    needle: &[u8],
    maxsplit: i64,
    from_right: bool,
    push_part: impl FnMut(OwnedListBuilder<'a, 'py>, &[u8]) -> Option<OwnedListBuilder<'a, 'py>>,
) -> Option<u64> {
    let limit = usize::try_from(maxsplit).unwrap_or(usize::MAX);
    if limit == 0 {
        return build_explicit_split_list(_py, hay, needle.len(), [], 0, push_part);
    }
    if let [separator] = *needle {
        // One-byte matches do not overlap, so unlimited reverse split uses
        // the same offsets. Keep the common small result's offsets on the
        // stack. For larger results count only the remaining suffix.
        if maxsplit < 0 {
            let mut matches = memchr::memchr_iter(separator, hay);
            let mut prefix = [0; MAX_SMALL_LIST - 1];
            let mut len = 0;
            for offset in matches.by_ref().take(prefix.len()) {
                prefix[len] = offset;
                len += 1;
            }
            let count = len + matches.clone().count();
            let offsets = prefix[..len].iter().copied().chain(matches);
            return build_explicit_split_list(_py, hay, 1, offsets, count, push_part);
        }
        if !from_right {
            return split_from_forward_search(
                _py,
                hay,
                1,
                memchr::memchr_iter(separator, hay),
                limit,
                push_part,
            );
        }
    } else if !from_right {
        let finder = memmem::Finder::new(needle);
        return split_from_forward_search(
            _py,
            hay,
            needle.len(),
            finder.find_iter(hay),
            limit,
            push_part,
        );
    }
    let finder = memmem::FinderRev::new(needle);
    let indices: Vec<_> = finder.rfind_iter(hay).take(limit).collect();
    let count = indices.len();
    build_explicit_split_list(
        _py,
        hay,
        needle.len(),
        indices.into_iter().rev(),
        count,
        push_part,
    )
}

pub(crate) fn split_string_bytes_to_list_maxsplit(
    py: &PyToken<'_>,
    original: u64,
    hay: &[u8],
    needle: &[u8],
    maxsplit: i64,
    from_right: bool,
) -> Option<u64> {
    explicit_split_to_list(py, hay, needle, maxsplit, from_right, |list, part| {
        let bits = split_string_part(py, original, hay.len(), part)?;
        unsafe { list.push_owned(bits) }
    })
}

pub(crate) fn split_string_part(
    py: &PyToken<'_>,
    original: u64,
    original_len: usize,
    part: &[u8],
) -> Option<u64> {
    // A whole unsplit exact string retains its identity. Substrings
    // follow the ordinary Unicode constructor's singleton rules.
    if part.len() == original_len
        && crate::type_of_bits(py, original) == crate::builtin_classes(py).str
    {
        inc_ref_bits(py, original);
        return Some(original);
    }
    let ptr = std::ptr::NonNull::new(crate::object::builders::alloc_string_uninterned(py, part))?;
    Some(MoltObject::from_ptr(ptr.as_ptr()).bits())
}

pub(crate) fn bytes_strip_range(
    hay: &[u8],
    strip: &[u8],
    left: bool,
    right: bool,
) -> (usize, usize) {
    if strip.is_empty() {
        return (0, hay.len());
    }
    let mut table = [false; 256];
    for &byte in strip {
        table[byte as usize] = true;
    }
    let mut start = 0usize;
    let mut end = hay.len();
    if left {
        while start < end && table[hay[start] as usize] {
            start += 1;
        }
    }
    if right {
        while end > start && table[hay[end - 1] as usize] {
            end -= 1;
        }
    }
    (start, end)
}

pub(crate) fn split_bytes_to_list_maxsplit<F>(
    _py: &PyToken<'_>,
    hay: &[u8],
    needle: &[u8],
    maxsplit: i64,
    from_right: bool,
    mut alloc: F,
) -> Option<u64>
where
    F: FnMut(&[u8]) -> *mut u8,
{
    explicit_split_to_list(_py, hay, needle, maxsplit, from_right, |list, part| {
        push_allocated_split_part(list, alloc(part))
    })
}

/// The first index from `start` whose byte is ASCII whitespace, or is not, as
/// `space` asks; the length of `hay` if there is none.
#[inline]
fn next_ascii_space(hay: &[u8], start: usize, space: bool) -> usize {
    let mut at = start;
    while let Some(block) = hay[at..].first_chunk::<16>() {
        if let Some(index) = ascii_space_in_block(block, space) {
            return at + index;
        }
        at += 16;
    }
    next_ascii_space_scalar(hay, at, space)
}

fn next_ascii_space_scalar(hay: &[u8], start: usize, space: bool) -> usize {
    (start..hay.len())
        .find(|&at| bytes_ascii_space(hay[at]) == space)
        .unwrap_or(hay.len())
}

/// [`next_ascii_space`] in 16 bytes. Each kernel names its processor feature, and
/// rustc then refuses an intrinsic above it.
#[inline]
fn ascii_space_in_block(block: &[u8; 16], space: bool) -> Option<usize> {
    #[cfg(target_arch = "x86_64")]
    #[target_feature(enable = "sse2")]
    fn sse2(block: &[u8; 16]) -> u32 {
        use std::arch::x86_64::*;
        // SAFETY: `block` is 16 bytes.
        let bytes = unsafe { _mm_loadu_si128(block.as_ptr().cast()) };
        let control = _mm_sub_epi8(bytes, _mm_set1_epi8(b'\t' as i8));
        let control = _mm_cmpeq_epi8(_mm_min_epu8(control, _mm_set1_epi8(4)), control);
        let blank = _mm_cmpeq_epi8(bytes, _mm_set1_epi8(b' ' as i8));
        _mm_movemask_epi8(_mm_or_si128(control, blank)) as u32
    }
    #[cfg(all(target_arch = "wasm32", target_feature = "simd128"))]
    fn simd128(block: &[u8; 16]) -> u32 {
        use std::arch::wasm32::*;
        // SAFETY: `block` is 16 bytes.
        let bytes = unsafe { v128_load(block.as_ptr().cast()) };
        let control = u8x16_le(u8x16_sub(bytes, u8x16_splat(b'\t')), u8x16_splat(4));
        let blank = u8x16_eq(bytes, u8x16_splat(b' '));
        u32::from(u8x16_bitmask(v128_or(control, blank)))
    }
    // NEON has no byte mask instruction. Words are short, and a byte loop that the
    // processor predicts starts the next word sooner.
    #[cfg(target_arch = "aarch64")]
    #[target_feature(enable = "neon")]
    fn neon(block: &[u8; 16], space: bool) -> Option<usize> {
        use std::arch::aarch64::*;
        // SAFETY: `block` is 16 bytes.
        let bytes = unsafe { vld1q_u8(block.as_ptr()) };
        let control = vcleq_u8(vsubq_u8(bytes, vdupq_n_u8(b'\t')), vdupq_n_u8(4));
        let found = vorrq_u8(control, vceqq_u8(bytes, vdupq_n_u8(b' ')));
        let wanted = if space { found } else { vmvnq_u8(found) };
        if vmaxvq_u8(wanted) == 0 {
            return None;
        }
        let mut lanes = [0u8; 16];
        // SAFETY: `lanes` is 16 bytes.
        unsafe { vst1q_u8(lanes.as_mut_ptr(), wanted) };
        lanes.iter().position(|&lane| lane != 0)
    }
    #[cfg(any(
        target_arch = "x86_64",
        all(target_arch = "wasm32", target_feature = "simd128")
    ))]
    {
        #[cfg(target_arch = "x86_64")]
        // SAFETY: the x86-64 baseline has SSE2.
        let found = unsafe { sse2(block) };
        #[cfg(target_arch = "wasm32")]
        let found = simd128(block);
        let wanted = if space { found } else { found ^ 0xFFFF };
        (wanted != 0).then(|| wanted.trailing_zeros() as usize)
    }
    #[cfg(target_arch = "aarch64")]
    // SAFETY: the aarch64 baseline has NEON.
    return unsafe { neon(block, space) };
    #[cfg(not(any(
        target_arch = "x86_64",
        target_arch = "aarch64",
        all(target_arch = "wasm32", target_feature = "simd128")
    )))]
    block
        .iter()
        .position(|&byte| bytes_ascii_space(byte) == space)
}

pub(crate) fn split_bytes_whitespace_to_list_maxsplit<F>(
    _py: &PyToken<'_>,
    hay: &[u8],
    maxsplit: i64,
    mut alloc: F,
) -> Option<u64>
where
    F: FnMut(&[u8]) -> *mut u8,
{
    let mut list = split_list(_py, 0)?;
    let mut start = next_ascii_space(hay, 0, false);
    let mut remaining = usize::try_from(maxsplit).unwrap_or(usize::MAX);
    while start < hay.len() {
        if remaining == 0 {
            list = push_allocated_split_part(list, alloc(&hay[start..]))?;
            break;
        }
        let end = next_ascii_space(hay, start, true);
        list = push_allocated_split_part(list, alloc(&hay[start..end]))?;
        start = next_ascii_space(hay, end, false);
        remaining -= 1;
    }
    Some(list.finish())
}

pub(crate) fn rsplit_bytes_whitespace_to_list_maxsplit<F>(
    _py: &PyToken<'_>,
    hay: &[u8],
    maxsplit: i64,
    mut alloc: F,
) -> Option<u64>
where
    F: FnMut(&[u8]) -> *mut u8,
{
    if maxsplit < 0 {
        return split_bytes_whitespace_to_list_maxsplit(_py, hay, maxsplit, alloc);
    }
    let mut list = split_list(_py, 0)?;
    let mut end = hay.len();
    while end > 0 && bytes_ascii_space(hay[end - 1]) {
        end -= 1;
    }
    if end == 0 {
        return Some(list.finish());
    }
    if maxsplit == 0 {
        // Only trailing whitespace is stripped before an unsplit remainder.
        list = push_allocated_split_part(list, alloc(&hay[..end]))?;
        return Some(list.finish());
    }
    let mut parts: Vec<(usize, usize)> = Vec::new();
    let mut splits = 0i64;
    let mut idx = end;
    while splits < maxsplit {
        while idx > 0 && !bytes_ascii_space(hay[idx - 1]) {
            idx -= 1;
        }
        if idx == 0 {
            break;
        }
        parts.push((idx, end));
        splits += 1;
        while idx > 0 && bytes_ascii_space(hay[idx - 1]) {
            idx -= 1;
        }
        end = idx;
        if end == 0 {
            break;
        }
    }
    if end > 0 {
        parts.push((0, end));
    }
    parts.reverse();
    for (start, end) in parts {
        list = push_allocated_split_part(list, alloc(&hay[start..end]))?;
    }
    Some(list.finish())
}

pub(crate) fn splitlines_bytes_to_list<F>(
    _py: &PyToken<'_>,
    hay: &[u8],
    keepends: bool,
    mut alloc: F,
) -> Option<u64>
where
    F: FnMut(&[u8]) -> *mut u8,
{
    let mut list = split_list(_py, 0)?;
    let mut start = 0usize;
    let mut idx = 0usize;
    // Use memchr2 (SIMD-backed) to find '\n' or '\r' line breaks
    while idx < hay.len() {
        if let Some(break_pos) = memchr2(b'\n', b'\r', &hay[idx..]) {
            let abs_pos = idx + break_pos;
            let byte = hay[abs_pos];
            let mut break_end = abs_pos + 1;
            if byte == b'\r' && break_end < hay.len() && hay[break_end] == b'\n' {
                break_end += 1;
            }
            let part = if keepends {
                &hay[start..break_end]
            } else {
                &hay[start..abs_pos]
            };
            list = push_allocated_split_part(list, alloc(part))?;
            start = break_end;
            idx = break_end;
        } else {
            break;
        }
    }
    if start < hay.len() {
        let part = &hay[start..];
        list = push_allocated_split_part(list, alloc(part))?;
    }
    Some(list.finish())
}

fn string_whitespace_split(
    _py: &PyToken<'_>,
    hay: &[u8],
    maxsplit: i64,
    from_right: bool,
) -> Option<u64> {
    let parts = crate::object::ops::unicode_data_for_bytes(_py, hay)
        .whitespace_parts(hay, maxsplit, from_right);
    let mut list = split_list(_py, parts.len())?;
    for (start, end) in parts {
        list = push_allocated_split_part(list, alloc_string(_py, &hay[start..end]))?;
    }
    Some(list.finish())
}

pub(crate) fn split_string_whitespace_to_list_maxsplit(
    _py: &PyToken<'_>,
    hay: &[u8],
    maxsplit: i64,
) -> Option<u64> {
    string_whitespace_split(_py, hay, maxsplit, false)
}

pub(crate) fn rsplit_string_whitespace_to_list_maxsplit(
    _py: &PyToken<'_>,
    hay: &[u8],
    maxsplit: i64,
) -> Option<u64> {
    string_whitespace_split(_py, hay, maxsplit, true)
}

pub(crate) fn splitlines_string_to_list(
    _py: &PyToken<'_>,
    hay: &[u8],
    keepends: bool,
) -> Option<u64> {
    use molt_obj_model::text_storage::step;
    let mut list = split_list(_py, 0)?;
    let mut start = 0;
    let mut at = 0;
    while let Some((mut next, code)) = step(hay, at, false) {
        let end = at;
        at = next;
        if !matches!(code, 0x0A..=0x0D | 0x1C..=0x1E | 0x85 | 0x2028 | 0x2029) {
            continue;
        }
        if hay[end..].starts_with(b"\r\n") {
            next += 1;
        }
        let part = &hay[start..if keepends { next } else { end }];
        list = push_allocated_split_part(list, alloc_string(_py, part))?;
        start = next;
        at = next;
    }
    if start < hay.len() {
        list = push_allocated_split_part(list, alloc_string(_py, &hay[start..]))?;
    }
    Some(list.finish())
}

pub(crate) fn is_wtf8(bytes: &[u8]) -> bool {
    let mut idx = 0usize;
    while idx < bytes.len() {
        let first = bytes[idx];
        if first < 0x80 {
            idx += 1;
            continue;
        }
        if first < 0xC0 {
            return false;
        }
        let (needed, min_code) = if first < 0xE0 {
            (1usize, 0x80u32)
        } else if first < 0xF0 {
            (2usize, 0x800u32)
        } else if first < 0xF8 {
            (3usize, 0x10000u32)
        } else {
            return false;
        };
        if idx + needed >= bytes.len() {
            return false;
        }
        let mut code: u32 = (first & (0x7F >> needed)) as u32;
        for off in 1..=needed {
            let byte = bytes[idx + off];
            if (byte & 0xC0) != 0x80 {
                return false;
            }
            code = (code << 6) | (byte & 0x3F) as u32;
        }
        if code < min_code || code > 0x10FFFF {
            return false;
        }
        idx += needed + 1;
    }
    true
}

// --- String/bytes FFI ---

fn trace_string_from_bytes() -> bool {
    runtime_flags::enabled(RuntimeFlag::MOLT_TRACE_STRING_FROM_BYTES)
}

#[inline]
unsafe fn write_bits_out(out: *mut u64, bits: u64) {
    unsafe {
        std::ptr::write_unaligned(out, bits);
    }
}

/// # Safety
/// Caller must ensure ptr is null or valid for len bytes, and a nonnull out
/// points to eight writable bytes (alignment is not required).
/// A valid out is initialized to None before failure; nonzero status records
/// a pending exception (1: invalid input, 2: output/allocation failure).
pub(crate) unsafe fn molt_string_from_bytes_attached_body(
    _py: &crate::PyToken<'_>,
    ptr: *const u8,
    len_bits: u64,
    out: *mut u64,
) -> i32 {
    unsafe {
        if !out.is_null() {
            write_bits_out(out, MoltObject::none().bits());
        }
        crate::with_attached_entry_nopanic!(_py, _py, {
            let Some(len) = usize_from_bits(len_bits).filter(|len| *len <= isize::MAX as usize)
            else {
                crate::raise_exception::<()>(
                    _py,
                    BuiltinExc::OverflowError,
                    "string literal byte length is too large",
                );
                return 1;
            };
            if trace_string_from_bytes() {
                eprintln!(
                    "[molt string_from_bytes] enter ptr=0x{:x} len={} out=0x{:x}",
                    ptr as usize, len, out as usize
                );
            }
            if out.is_null() {
                if trace_string_from_bytes() {
                    eprintln!("[molt string_from_bytes] out null");
                }
                crate::raise_exception::<()>(
                    _py,
                    BuiltinExc::SystemError,
                    "string literal output pointer is null",
                );
                return 2;
            }
            if ptr.is_null() {
                if len != 0 {
                    if trace_string_from_bytes() {
                        eprintln!("[molt string_from_bytes] ptr null with nonzero len");
                    }
                    crate::raise_exception::<()>(
                        _py,
                        BuiltinExc::ValueError,
                        "string literal input pointer is null",
                    );
                    return 1;
                }
                // Empty string: allocate directly to avoid from_raw_parts UB
                // with a null pointer (even with len 0).
                let obj_ptr = alloc_string(_py, &[]);
                if obj_ptr.is_null() {
                    if trace_string_from_bytes() {
                        eprintln!("[molt string_from_bytes] alloc empty failed");
                    }
                    return 2;
                }
                write_bits_out(out, MoltObject::from_ptr(obj_ptr).bits());
                if trace_string_from_bytes() {
                    eprintln!("[molt string_from_bytes] empty ok");
                }
                return 0;
            }

            // --- Const string intern fast path ---
            // `const_str` ops always pass the same data-segment pointer for
            // the same literal, so (ptr, len) is an identity key.
            let data_key = ptr as usize;
            if let Some(bits) =
                const_data_literal_lookup(_py, ConstDataLiteralKind::String, data_key, len)
            {
                write_bits_out(out, bits);
                if trace_string_from_bytes() {
                    eprintln!("[molt string_from_bytes] cache hit bits=0x{:x}", bits);
                }
                return 0;
            }

            let slice = std::slice::from_raw_parts(ptr, len);
            if !is_wtf8(slice) {
                if trace_string_from_bytes() {
                    eprintln!("[molt string_from_bytes] invalid wtf8");
                }
                crate::raise_exception::<()>(
                    _py,
                    BuiltinExc::ValueError,
                    "invalid WTF-8 string literal",
                );
                return 1;
            }
            let obj_ptr = alloc_string(_py, slice);
            if obj_ptr.is_null() {
                if trace_string_from_bytes() {
                    eprintln!("[molt string_from_bytes] alloc_string failed");
                }
                return 2;
            }
            let bits = MoltObject::from_ptr(obj_ptr).bits();

            // Cache the newly allocated string for future calls with the
            // same data-segment pointer.
            const_data_literal_insert(_py, ConstDataLiteralKind::String, data_key, len, bits);

            write_bits_out(out, bits);
            if trace_string_from_bytes() {
                eprintln!("[molt string_from_bytes] fresh ok bits=0x{:x}", bits);
            }
            0
        })
    }
}

/// # Safety
/// Caller must ensure ptr is null or valid for len bytes, and a nonnull out
/// points to eight writable bytes (alignment is not required).
/// A valid out is initialized to None before failure; nonzero status records
/// a pending exception (1: invalid input, 2: output/allocation failure).
pub(crate) unsafe fn molt_bytes_from_bytes_attached_body(
    _py: &crate::PyToken<'_>,
    ptr: *const u8,
    len_bits: u64,
    out: *mut u64,
) -> i32 {
    unsafe {
        if !out.is_null() {
            write_bits_out(out, MoltObject::none().bits());
        }
        crate::with_attached_entry_nopanic!(_py, _py, {
            let trace = runtime_flags::enabled(RuntimeFlag::MOLT_TRACE_BYTES_FROM_BYTES);
            let Some(len) = usize_from_bits(len_bits).filter(|len| *len <= isize::MAX as usize)
            else {
                crate::raise_exception::<()>(
                    _py,
                    BuiltinExc::OverflowError,
                    "bytes literal byte length is too large",
                );
                return 1;
            };
            if out.is_null() {
                crate::raise_exception::<()>(
                    _py,
                    BuiltinExc::SystemError,
                    "bytes literal output pointer is null",
                );
                return 2;
            }
            if ptr.is_null() {
                if len != 0 {
                    crate::raise_exception::<()>(
                        _py,
                        BuiltinExc::ValueError,
                        "bytes literal input pointer is null",
                    );
                    return 1;
                }
                let obj_ptr = alloc_bytes(_py, &[]);
                if obj_ptr.is_null() {
                    return 2;
                }
                if trace {
                    let header = crate::object::header_from_obj_ptr(obj_ptr);
                    eprintln!(
                        "[molt bytes_from_bytes] empty ptr=0x{:x} type_id={} flags=0x{:x}",
                        obj_ptr as usize,
                        (*header).type_id,
                        (*header).load_metadata_flags()
                    );
                }
                write_bits_out(out, MoltObject::from_ptr(obj_ptr).bits());
                return 0;
            }
            let data_key = ptr as usize;
            if let Some(bits) =
                const_data_literal_lookup(_py, ConstDataLiteralKind::Bytes, data_key, len)
            {
                write_bits_out(out, bits);
                if trace {
                    eprintln!("[molt bytes_from_bytes] cache hit bits=0x{:x}", bits);
                }
                return 0;
            }
            let slice = std::slice::from_raw_parts(ptr, len);
            let obj_ptr = alloc_bytes(_py, slice);
            if obj_ptr.is_null() {
                return 2;
            }
            let bits = MoltObject::from_ptr(obj_ptr).bits();
            const_data_literal_insert(_py, ConstDataLiteralKind::Bytes, data_key, len, bits);
            if trace {
                let header = crate::object::header_from_obj_ptr(obj_ptr);
                eprintln!(
                    "[molt bytes_from_bytes] len={} ptr=0x{:x} type_id={} flags=0x{:x}",
                    len,
                    obj_ptr as usize,
                    (*header).type_id,
                    (*header).load_metadata_flags()
                );
            }
            write_bits_out(out, bits);
            0
        })
    }
}

#[cfg(test)]
mod literal_failure_tests {
    use super::{
        molt_bytes_from_bytes, molt_bytes_from_bytes_attached_body, molt_string_from_bytes,
        molt_string_from_bytes_attached_body,
    };
    use crate::resource::{LimitedTracker, ResourceLimits, set_tracker};
    use crate::{MoltObject, dec_ref_bits, exception_pending, obj_from_bits};

    type Materializer = unsafe extern "C" fn(u64, *const u8, u64, *mut u64) -> i32;

    #[test]
    fn literal_invalid_inputs_define_unaligned_outputs_and_record_exceptions() {
        let _transaction = crate::test_support::RuntimeTestTransaction::new();
        crate::with_gil_entry_nopanic!(py, {
            for materialize in [
                molt_string_from_bytes as Materializer,
                molt_bytes_from_bytes as Materializer,
            ] {
                for len in [1, u64::MAX] {
                    let mut storage = [0xa5_u8; 10];
                    let out = unsafe { storage.as_mut_ptr().add(1).cast::<u64>() };
                    assert_eq!(
                        unsafe { materialize(py.attached_context(), std::ptr::null(), len, out) },
                        1
                    );
                    assert_eq!(unsafe { out.read_unaligned() }, MoltObject::none().bits());
                    assert_eq!(storage[0], 0xa5);
                    assert_eq!(storage[9], 0xa5);
                    assert!(exception_pending(py));
                    crate::clear_exception(py);
                }
                assert_eq!(
                    unsafe {
                        materialize(
                            py.attached_context(),
                            std::ptr::null(),
                            0,
                            std::ptr::null_mut(),
                        )
                    },
                    2
                );
                assert!(exception_pending(py));
                crate::clear_exception(py);

                // A null input with zero length is a valid empty literal.
                let mut out = MoltObject::none().bits();
                assert_eq!(
                    unsafe { materialize(py.attached_context(), std::ptr::null(), 0, &mut out) },
                    0
                );
                assert!(obj_from_bits(out).as_ptr().is_some());
                assert!(!exception_pending(py));
                dec_ref_bits(py, out);
            }
        });
    }

    #[test]
    fn invalid_wtf8_string_defines_none_but_binary_bytes_remain_valid() {
        let _transaction = crate::test_support::RuntimeTestTransaction::new();
        crate::with_gil_entry_nopanic!(py, {
            static INVALID_WTF8: &[u8] = &[0xff, 0, 0x80];
            let mut out = 0;
            assert_eq!(
                unsafe {
                    molt_string_from_bytes_attached_body(py, INVALID_WTF8.as_ptr(), 3, &mut out)
                },
                1
            );
            assert_eq!(out, MoltObject::none().bits());
            assert!(exception_pending(py));
            crate::clear_exception(py);
            assert_eq!(
                unsafe {
                    molt_bytes_from_bytes_attached_body(py, INVALID_WTF8.as_ptr(), 3, &mut out)
                },
                0
            );
            let ptr = obj_from_bits(out).as_ptr().expect("owned bytes result");
            assert_eq!(unsafe { crate::object_type_id(ptr) }, crate::TYPE_ID_BYTES);
            assert!(!exception_pending(py));
            dec_ref_bits(py, out);
        });
    }

    #[test]
    fn literal_budget_failure_defines_none_and_does_not_poison_later_materialization() {
        let _transaction = crate::test_support::RuntimeTestTransaction::new();
        crate::with_gil_entry_nopanic!(py, {
            let cases: [(Materializer, &[u8], u32); 2] = [
                (
                    molt_string_from_bytes,
                    b"non-interned string literal budget failure postcondition",
                    crate::TYPE_ID_STRING,
                ),
                (
                    molt_bytes_from_bytes,
                    b"\xff binary literal budget failure postcondition",
                    crate::TYPE_ID_BYTES,
                ),
            ];
            set_tracker(Box::new(LimitedTracker::new(&ResourceLimits {
                max_memory: Some(0),
                ..Default::default()
            })));
            let reset = crate::test_support::restore_unlimited_tracker_on_drop();
            for (materialize, bytes, _) in cases {
                let mut out = 0;
                assert_eq!(
                    unsafe {
                        materialize(
                            py.attached_context(),
                            bytes.as_ptr(),
                            bytes.len() as u64,
                            &mut out,
                        )
                    },
                    2
                );
                assert_eq!(out, MoltObject::none().bits());
                assert!(exception_pending(py));
                crate::clear_exception(py);
            }
            drop(reset);
            for (materialize, bytes, type_id) in cases {
                let mut out = MoltObject::none().bits();
                assert_eq!(
                    unsafe {
                        materialize(
                            py.attached_context(),
                            bytes.as_ptr(),
                            bytes.len() as u64,
                            &mut out,
                        )
                    },
                    0
                );
                let ptr = obj_from_bits(out).as_ptr().expect("owned literal result");
                assert_eq!(unsafe { crate::object_type_id(ptr) }, type_id);
                assert!(!exception_pending(py));
                dec_ref_bits(py, out);
            }
        });
    }
}

#[cfg(test)]
mod search_tests {
    use super::bytes_rfind_impl;

    #[test]
    fn reverse_search_preserves_empty_single_and_overlapping_semantics() {
        assert_eq!(bytes_rfind_impl(b"ababab", b""), 6);
        assert_eq!(bytes_rfind_impl(b"ababab", b"b"), 5);
        assert_eq!(bytes_rfind_impl(b"ababab", b"abab"), 2);
        assert_eq!(bytes_rfind_impl(b"ababab", b"xyz"), -1);
    }
}

include!("../attached_exports_generated/builtins/strings.rs");

#[cfg(test)]
mod kernel_tests {
    use super::*;

    #[test]
    fn the_whitespace_scan_matches_its_scalar_twin() {
        // Each edge of the two whitespace ranges, and a byte past ASCII.
        let classes = [0x08, b'\t', b'\r', 0x0e, 0x1f, b' ', 0x21, 0x89, 0xa0];
        crate::kernel_cases::for_each_case(&classes, |_, hay| {
            for space in [false, true] {
                assert_eq!(
                    next_ascii_space(hay, 0, space),
                    next_ascii_space_scalar(hay, 0, space),
                    "{hay:x?}"
                );
            }
        });
    }
}
