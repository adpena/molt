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
                replace_byte(&mut out, needle_byte, repl);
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

/// Write `repl` over each `needle` in `buf`. The size profiles do not vectorize a
/// plain loop, so each processor has its own kernel; each replaces whole blocks
/// and gives the end of the last one. A kernel names its processor feature, and
/// rustc then refuses an intrinsic above it.
fn replace_byte(buf: &mut [u8], needle: u8, repl: u8) {
    #[cfg(target_arch = "x86_64")]
    let done = if std::arch::is_x86_feature_detected!("avx2") {
        // SAFETY: the processor has AVX2.
        unsafe { replace_byte_avx2(buf, needle, repl) }
    } else {
        // SAFETY: the x86-64 baseline has SSE2.
        unsafe { replace_byte_sse2(buf, needle, repl) }
    };
    #[cfg(target_arch = "aarch64")]
    // SAFETY: the aarch64 baseline has NEON.
    let done = unsafe { replace_byte_neon(buf, needle, repl) };
    #[cfg(all(target_arch = "wasm32", target_feature = "simd128"))]
    let done = replace_byte_simd128(buf, needle, repl);
    #[cfg(not(any(
        target_arch = "x86_64",
        target_arch = "aarch64",
        all(target_arch = "wasm32", target_feature = "simd128")
    )))]
    let done = 0;
    replace_byte_scalar(&mut buf[done..], needle, repl);
}

fn replace_byte_scalar(buf: &mut [u8], needle: u8, repl: u8) {
    for byte in buf {
        if *byte == needle {
            *byte = repl;
        }
    }
}

#[cfg(target_arch = "x86_64")]
#[target_feature(enable = "avx2")]
fn replace_byte_avx2(buf: &mut [u8], needle: u8, repl: u8) -> usize {
    use std::arch::x86_64::*;
    let needle = _mm256_set1_epi8(needle as i8);
    let repl = _mm256_set1_epi8(repl as i8);
    let (blocks, _) = buf.as_chunks_mut::<32>();
    for block in &mut *blocks {
        let block = block.as_mut_ptr().cast::<__m256i>();
        // SAFETY: `block` is 32 bytes that this loop alone borrows.
        let bytes = unsafe { _mm256_loadu_si256(block) };
        let found = _mm256_cmpeq_epi8(bytes, needle);
        let bytes = _mm256_blendv_epi8(bytes, repl, found);
        // SAFETY: as above.
        unsafe { _mm256_storeu_si256(block, bytes) };
    }
    blocks.len() * 32
}

#[cfg(target_arch = "x86_64")]
#[target_feature(enable = "sse2")]
fn replace_byte_sse2(buf: &mut [u8], needle: u8, repl: u8) -> usize {
    use std::arch::x86_64::*;
    let needle = _mm_set1_epi8(needle as i8);
    let repl = _mm_set1_epi8(repl as i8);
    let (blocks, _) = buf.as_chunks_mut::<16>();
    for block in &mut *blocks {
        let block = block.as_mut_ptr().cast::<__m128i>();
        // SAFETY: `block` is 16 bytes that this loop alone borrows.
        let bytes = unsafe { _mm_loadu_si128(block) };
        let found = _mm_cmpeq_epi8(bytes, needle);
        // The byte blend of SSE4.1 is above the x86-64 baseline.
        let bytes = _mm_or_si128(_mm_and_si128(found, repl), _mm_andnot_si128(found, bytes));
        // SAFETY: as above.
        unsafe { _mm_storeu_si128(block, bytes) };
    }
    blocks.len() * 16
}

#[cfg(target_arch = "aarch64")]
#[target_feature(enable = "neon")]
fn replace_byte_neon(buf: &mut [u8], needle: u8, repl: u8) -> usize {
    use std::arch::aarch64::*;
    let needle = vdupq_n_u8(needle);
    let repl = vdupq_n_u8(repl);
    let (blocks, _) = buf.as_chunks_mut::<16>();
    for block in &mut *blocks {
        // SAFETY: `block` is 16 bytes.
        let bytes = unsafe { vld1q_u8(block.as_ptr()) };
        let bytes = vbslq_u8(vceqq_u8(bytes, needle), repl, bytes);
        // SAFETY: `block` is 16 bytes that this loop alone borrows.
        unsafe { vst1q_u8(block.as_mut_ptr(), bytes) };
    }
    blocks.len() * 16
}

#[cfg(all(target_arch = "wasm32", target_feature = "simd128"))]
fn replace_byte_simd128(buf: &mut [u8], needle: u8, repl: u8) -> usize {
    use std::arch::wasm32::*;
    let needle = u8x16_splat(needle);
    let repl = u8x16_splat(repl);
    let (blocks, _) = buf.as_chunks_mut::<16>();
    for block in &mut *blocks {
        let block = block.as_mut_ptr().cast::<v128>();
        // SAFETY: `block` is 16 bytes that this loop alone borrows.
        let bytes = unsafe { v128_load(block) };
        let bytes = v128_bitselect(repl, bytes, u8x16_eq(bytes, needle));
        // SAFETY: as above.
        unsafe { v128_store(block, bytes) };
    }
    blocks.len() * 16
}

#[cfg(test)]
mod kernel_tests {
    use super::*;

    #[test]
    fn each_replace_kernel_matches_its_scalar_twin() {
        const NEEDLE: u8 = 0x80;
        crate::kernel_cases::for_each_case(&[0x00, 0x7f, NEEDLE, 0xff], |_, bytes| {
            let mut expected = [0u8; 80];
            let expected = &mut expected[..bytes.len()];
            expected.copy_from_slice(bytes);
            replace_byte_scalar(expected, NEEDLE, 0x21);
            let mut replaced = [0u8; 80];
            let replaced = &mut replaced[..bytes.len()];
            replaced.copy_from_slice(bytes);
            replace_byte(replaced, NEEDLE, 0x21);
            assert_eq!(replaced, expected, "{bytes:x?}");
            #[cfg(target_arch = "x86_64")]
            {
                // The dispatch above takes AVX2 where the processor has it.
                replaced.copy_from_slice(bytes);
                // SAFETY: the x86-64 baseline has SSE2.
                let done = unsafe { replace_byte_sse2(replaced, NEEDLE, 0x21) };
                replace_byte_scalar(&mut replaced[done..], NEEDLE, 0x21);
                assert_eq!(replaced, expected, "{bytes:x?}");
            }
        });
    }
}
