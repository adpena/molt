//! Shared byte lexicographic authority for strings, bytes, and bytearrays.

use std::cmp::Ordering;

/// Compare unsigned byte spans. UTF-8/WTF-8 byte order also preserves Unicode
/// code-point order. No callback runs while either borrowed span is in use.
/// The SIMD implementation is shared by runtime and C ABI storage readers.
pub fn compare_bytes(left: &[u8], right: &[u8]) -> Ordering {
    let common = left.len().min(right.len());
    if common < 32 {
        return left.cmp(right);
    }
    let at = first_difference(&left[..common], &right[..common]);
    if at == common {
        left.len().cmp(&right.len())
    } else {
        left[at].cmp(&right[at])
    }
}

/// The first index at which two spans of one length differ, or that length. Each
/// kernel names its processor feature, and rustc then refuses an intrinsic above
/// it.
#[inline]
pub fn first_difference(a: &[u8], b: &[u8]) -> usize {
    #[cfg(target_arch = "x86_64")]
    if std::arch::is_x86_feature_detected!("avx2") {
        // SAFETY: the processor has AVX2.
        return unsafe { first_difference_avx2(a, b) };
    }
    #[cfg(target_arch = "x86_64")]
    // SAFETY: the x86-64 baseline has SSE2.
    return unsafe { first_difference_sse2(a, b) };
    #[cfg(target_arch = "aarch64")]
    // SAFETY: the aarch64 baseline has NEON.
    return unsafe { first_difference_neon(a, b) };
    #[cfg(all(target_arch = "wasm32", target_feature = "simd128"))]
    return first_difference_simd128(a, b);
    #[cfg(not(any(
        target_arch = "x86_64",
        target_arch = "aarch64",
        all(target_arch = "wasm32", target_feature = "simd128")
    )))]
    first_difference_scalar(a, b)
}

fn first_difference_scalar(a: &[u8], b: &[u8]) -> usize {
    a.iter().zip(b).position(|(a, b)| a != b).unwrap_or(a.len())
}

#[cfg(target_arch = "x86_64")]
#[target_feature(enable = "avx2")]
fn first_difference_avx2(a: &[u8], b: &[u8]) -> usize {
    use std::arch::x86_64::*;
    let (a_blocks, a_tail) = a.as_chunks::<32>();
    let (b_blocks, b_tail) = b.as_chunks::<32>();
    for (index, (a, b)) in a_blocks.iter().zip(b_blocks).enumerate() {
        // SAFETY: each load reads the 32 bytes of its block.
        let (a, b) = unsafe {
            (
                _mm256_loadu_si256(a.as_ptr().cast()),
                _mm256_loadu_si256(b.as_ptr().cast()),
            )
        };
        let equal = _mm256_movemask_epi8(_mm256_cmpeq_epi8(a, b)) as u32;
        if equal != u32::MAX {
            return index * 32 + equal.trailing_ones() as usize;
        }
    }
    a.len() - a_tail.len() + first_difference_sse2(a_tail, b_tail)
}

#[cfg(target_arch = "x86_64")]
#[target_feature(enable = "sse2")]
fn first_difference_sse2(a: &[u8], b: &[u8]) -> usize {
    use std::arch::x86_64::*;
    let (a_blocks, a_tail) = a.as_chunks::<16>();
    let (b_blocks, b_tail) = b.as_chunks::<16>();
    for (index, (a, b)) in a_blocks.iter().zip(b_blocks).enumerate() {
        // SAFETY: each load reads the 16 bytes of its block.
        let (a, b) = unsafe {
            (
                _mm_loadu_si128(a.as_ptr().cast()),
                _mm_loadu_si128(b.as_ptr().cast()),
            )
        };
        let equal = _mm_movemask_epi8(_mm_cmpeq_epi8(a, b)) as u32;
        if equal != 0xFFFF {
            return index * 16 + equal.trailing_ones() as usize;
        }
    }
    a.len() - a_tail.len() + first_difference_scalar(a_tail, b_tail)
}

#[cfg(target_arch = "aarch64")]
#[target_feature(enable = "neon")]
fn first_difference_neon(a: &[u8], b: &[u8]) -> usize {
    use std::arch::aarch64::*;
    let (a_blocks, a_tail) = a.as_chunks::<16>();
    let (b_blocks, b_tail) = b.as_chunks::<16>();
    for (index, (a, b)) in a_blocks.iter().zip(b_blocks).enumerate() {
        // SAFETY: each load reads the 16 bytes of its block.
        let equal = unsafe { vceqq_u8(vld1q_u8(a.as_ptr()), vld1q_u8(b.as_ptr())) };
        // Four bits for each byte: NEON has no byte mask instruction.
        let equal = vshrn_n_u16::<4>(vreinterpretq_u16_u8(equal));
        let equal = vget_lane_u64::<0>(vreinterpret_u64_u8(equal));
        if equal != u64::MAX {
            return index * 16 + equal.trailing_ones() as usize / 4;
        }
    }
    a.len() - a_tail.len() + first_difference_scalar(a_tail, b_tail)
}

#[cfg(all(target_arch = "wasm32", target_feature = "simd128"))]
fn first_difference_simd128(a: &[u8], b: &[u8]) -> usize {
    use std::arch::wasm32::*;
    let (a_blocks, a_tail) = a.as_chunks::<16>();
    let (b_blocks, b_tail) = b.as_chunks::<16>();
    for (index, (a, b)) in a_blocks.iter().zip(b_blocks).enumerate() {
        // SAFETY: each load reads the 16 bytes of its block.
        let (a, b) = unsafe { (v128_load(a.as_ptr().cast()), v128_load(b.as_ptr().cast())) };
        let equal = u8x16_bitmask(u8x16_eq(a, b));
        if equal != 0xFFFF {
            return index * 16 + equal.trailing_ones() as usize;
        }
    }
    a.len() - a_tail.len() + first_difference_scalar(a_tail, b_tail)
}

#[cfg(test)]
mod kernel_tests {
    use super::*;

    #[test]
    fn each_compare_kernel_matches_its_scalar_twin() {
        crate::kernel_cases::for_each_case(&[0x00, 0x7f, 0x80, 0xff], |a, b| {
            let expected = first_difference_scalar(a, b);
            assert_eq!(first_difference(a, b), expected, "{a:x?} {b:x?}");
            // The dispatch above takes AVX2 where the processor has it.
            #[cfg(target_arch = "x86_64")]
            // SAFETY: the x86-64 baseline has SSE2.
            let sse2 = unsafe { first_difference_sse2(a, b) };
            #[cfg(target_arch = "x86_64")]
            assert_eq!(sse2, expected, "{a:x?} {b:x?}");
        });
    }
}
