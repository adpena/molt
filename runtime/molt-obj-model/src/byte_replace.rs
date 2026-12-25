//! Byte replacement shared by the runtime's `replace` methods and the build's
//! text evaluator (`docs/design/rust_compiler_pipeline.md`, "Text that a call
//! evaluates").

use memchr::{memchr, memmem};

/// How often [`replace_bytes`] replaces a `needle` that is not empty.
pub fn count_replaced(hay: &[u8], needle: &[u8]) -> usize {
    memmem::find_iter(hay, needle).count()
}

/// `hay` with each `needle` replaced, as `bytes.replace` gives it. An empty
/// needle stands between the bytes; `str` places it between code points itself.
pub fn replace_bytes(hay: &[u8], needle: &[u8], replacement: &[u8]) -> Vec<u8> {
    if needle.is_empty() {
        let mut out = Vec::with_capacity(hay.len() + replacement.len() * (hay.len() + 1));
        out.extend_from_slice(replacement);
        for &b in hay {
            out.push(b);
            out.extend_from_slice(replacement);
        }
        return out;
    }
    if needle == replacement {
        return hay.to_vec();
    }
    if needle.len() == 1 {
        let needle_byte = needle[0];
        if replacement.len() == 1 {
            let mut out = hay.to_vec();
            let repl = replacement[0];
            if repl != needle_byte {
                simd_replace_byte(&mut out, needle_byte, repl);
            }
            return out;
        }
        let mut count = 0usize;
        let mut offset = 0usize;
        while let Some(idx) = memchr(needle_byte, &hay[offset..]) {
            count += 1;
            offset += idx + 1;
        }
        let extra = replacement.len().saturating_sub(1) * count;
        let mut out = Vec::with_capacity(hay.len().saturating_add(extra));
        let mut start = 0usize;
        let mut search = 0usize;
        while let Some(idx) = memchr(needle_byte, &hay[search..]) {
            let absolute = search + idx;
            out.extend_from_slice(&hay[start..absolute]);
            out.extend_from_slice(replacement);
            start = absolute + 1;
            search = start;
        }
        out.extend_from_slice(&hay[start..]);
        return out;
    }
    if needle.len() == replacement.len() {
        let mut out = hay.to_vec();
        if needle.len() == 2 {
            let n0 = needle[0];
            let n1 = needle[1];
            let r0 = replacement[0];
            let r1 = replacement[1];
            let mut i = 0usize;
            while i + 1 < hay.len() {
                if hay[i] == n0 && hay[i + 1] == n1 {
                    out[i] = r0;
                    out[i + 1] = r1;
                    i += 2;
                } else {
                    i += 1;
                }
            }
            return out;
        }
        let finder = memmem::Finder::new(needle);
        for idx in finder.find_iter(hay) {
            out[idx..idx + needle.len()].copy_from_slice(replacement);
        }
        return out;
    }
    let mut out = Vec::with_capacity(hay.len());
    let finder = memmem::Finder::new(needle);
    let mut start = 0usize;
    for idx in finder.find_iter(hay) {
        out.extend_from_slice(&hay[start..idx]);
        out.extend_from_slice(replacement);
        start = idx + needle.len();
    }
    out.extend_from_slice(&hay[start..]);
    out
}

/// SIMD-accelerated single-byte replacement in a mutable buffer.
/// Uses SSE2 (16B), AVX2 (32B), or NEON (16B) to process chunks, comparing
/// and conditionally replacing bytes in bulk using vector operations.
fn simd_replace_byte(buf: &mut [u8], needle: u8, repl: u8) {
    let len = buf.len();
    let ptr = buf.as_mut_ptr();
    let mut i = 0usize;

    #[cfg(target_arch = "x86_64")]
    {
        if std::arch::is_x86_feature_detected!("avx2") {
            unsafe {
                use std::arch::x86_64::*;
                let needle_vec = _mm256_set1_epi8(needle as i8);
                let repl_vec = _mm256_set1_epi8(repl as i8);
                while i + 32 <= len {
                    let chunk = _mm256_loadu_si256(ptr.add(i) as *const __m256i);
                    let mask = _mm256_cmpeq_epi8(chunk, needle_vec);
                    // blend: where mask is 0xFF pick repl, else keep original
                    let result = _mm256_blendv_epi8(chunk, repl_vec, mask);
                    _mm256_storeu_si256(ptr.add(i) as *mut __m256i, result);
                    i += 32;
                }
            }
        } else {
            unsafe {
                use std::arch::x86_64::*;
                let needle_vec = _mm_set1_epi8(needle as i8);
                let repl_vec = _mm_set1_epi8(repl as i8);
                while i + 16 <= len {
                    let chunk = _mm_loadu_si128(ptr.add(i) as *const __m128i);
                    let mask = _mm_cmpeq_epi8(chunk, needle_vec);
                    let result = _mm_blendv_epi8(chunk, repl_vec, mask);
                    _mm_storeu_si128(ptr.add(i) as *mut __m128i, result);
                    i += 16;
                }
            }
        }
    }

    #[cfg(target_arch = "aarch64")]
    {
        unsafe {
            use std::arch::aarch64::*;
            let needle_vec = vdupq_n_u8(needle);
            let repl_vec = vdupq_n_u8(repl);
            while i + 16 <= len {
                let chunk = vld1q_u8(ptr.add(i));
                let mask = vceqq_u8(chunk, needle_vec);
                // bit-select: where mask=1 pick repl, else chunk
                let result = vbslq_u8(mask, repl_vec, chunk);
                vst1q_u8(ptr.add(i), result);
                i += 16;
            }
        }
    }

    #[cfg(target_arch = "wasm32")]
    {
        if cfg!(target_feature = "simd128") {
            unsafe {
                use std::arch::wasm32::*;
                let needle_vec = u8x16_splat(needle);
                let repl_vec = u8x16_splat(repl);
                while i + 16 <= len {
                    let chunk = v128_load(ptr.add(i) as *const v128);
                    let mask = u8x16_eq(chunk, needle_vec);
                    // bitselect: where mask=0xFF pick repl, else chunk
                    let result = v128_bitselect(repl_vec, chunk, mask);
                    v128_store(ptr.add(i) as *mut v128, result);
                    i += 16;
                }
            }
        }
    }

    // Scalar tail
    while i < len {
        unsafe {
            let b = ptr.add(i);
            if *b == needle {
                *b = repl;
            }
        }
        i += 1;
    }
}
