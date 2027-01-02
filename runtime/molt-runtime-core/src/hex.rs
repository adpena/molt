//! Hexadecimal text of bytes, behind `binascii.hexlify` and the `hex` methods
//! of `bytes`, `bytearray` and `memoryview` (CPython's `Python/pystrhex.c`).

use crate::BuiltinExc;

pub fn encode(bytes: &[u8]) -> Vec<u8> {
    const HEX: &[u8; 16] = b"0123456789abcdef";
    let mut raw: Vec<u8> = Vec::with_capacity(bytes.len() * 2);
    let mut i = 0usize;
    #[cfg(target_arch = "aarch64")]
    {
        if bytes.len() >= 16 && std::arch::is_aarch64_feature_detected!("neon") {
            unsafe {
                use std::arch::aarch64::*;
                let hex_lut = vld1q_u8(b"0123456789abcdef".as_ptr());
                let mask_lo = vdupq_n_u8(0x0F);
                while i + 16 <= bytes.len() {
                    let chunk = vld1q_u8(bytes.as_ptr().add(i));
                    let hi_nibbles = vshrq_n_u8(chunk, 4);
                    let lo_nibbles = vandq_u8(chunk, mask_lo);
                    let hi_hex = vqtbl1q_u8(hex_lut, hi_nibbles);
                    let lo_hex = vqtbl1q_u8(hex_lut, lo_nibbles);
                    let zipped_lo = vzip1q_u8(hi_hex, lo_hex);
                    let zipped_hi = vzip2q_u8(hi_hex, lo_hex);
                    let len = raw.len();
                    raw.set_len(len + 32);
                    vst1q_u8(raw.as_mut_ptr().add(len), zipped_lo);
                    vst1q_u8(raw.as_mut_ptr().add(len + 16), zipped_hi);
                    i += 16;
                }
            }
        }
    }
    #[cfg(target_arch = "x86_64")]
    {
        if bytes.len() >= 16 && std::arch::is_x86_feature_detected!("ssse3") {
            unsafe {
                use std::arch::x86_64::*;
                let mask_lo = _mm_set1_epi8(0x0F);
                let hex_lut = _mm_setr_epi8(
                    b'0' as i8, b'1' as i8, b'2' as i8, b'3' as i8, b'4' as i8, b'5' as i8,
                    b'6' as i8, b'7' as i8, b'8' as i8, b'9' as i8, b'a' as i8, b'b' as i8,
                    b'c' as i8, b'd' as i8, b'e' as i8, b'f' as i8,
                );
                while i + 16 <= bytes.len() {
                    let chunk = _mm_loadu_si128(bytes.as_ptr().add(i) as *const __m128i);
                    let hi_nibbles = _mm_and_si128(_mm_srli_epi16(chunk, 4), mask_lo);
                    let lo_nibbles = _mm_and_si128(chunk, mask_lo);
                    let hi_hex = _mm_shuffle_epi8(hex_lut, hi_nibbles);
                    let lo_hex = _mm_shuffle_epi8(hex_lut, lo_nibbles);
                    let interleaved_lo = _mm_unpacklo_epi8(hi_hex, lo_hex);
                    let interleaved_hi = _mm_unpackhi_epi8(hi_hex, lo_hex);
                    let len = raw.len();
                    raw.set_len(len + 32);
                    _mm_storeu_si128(raw.as_mut_ptr().add(len) as *mut __m128i, interleaved_lo);
                    _mm_storeu_si128(
                        raw.as_mut_ptr().add(len + 16) as *mut __m128i,
                        interleaved_hi,
                    );
                    i += 16;
                }
            }
        }
    }
    #[cfg(target_arch = "wasm32")]
    {
        if cfg!(target_feature = "simd128") && bytes.len() >= 16 {
            unsafe {
                use std::arch::wasm32::*;
                let mask_lo = u8x16_splat(0x0F);
                let hex_lut = v128_load(b"0123456789abcdef".as_ptr() as *const v128);
                while i + 16 <= bytes.len() {
                    let chunk = v128_load(bytes.as_ptr().add(i) as *const v128);
                    let hi_nibbles = v128_and(u16x8_shr(chunk, 4), mask_lo);
                    let lo_nibbles = v128_and(chunk, mask_lo);
                    let hi_hex = i8x16_swizzle(hex_lut, hi_nibbles);
                    let lo_hex = i8x16_swizzle(hex_lut, lo_nibbles);
                    // Interleave hi and lo hex chars
                    let interleaved_lo =
                        i8x16_shuffle::<0, 16, 1, 17, 2, 18, 3, 19, 4, 20, 5, 21, 6, 22, 7, 23>(
                            hi_hex, lo_hex,
                        );
                    let interleaved_hi = i8x16_shuffle::<
                        8,
                        24,
                        9,
                        25,
                        10,
                        26,
                        11,
                        27,
                        12,
                        28,
                        13,
                        29,
                        14,
                        30,
                        15,
                        31,
                    >(hi_hex, lo_hex);
                    let len = raw.len();
                    raw.set_len(len + 32);
                    v128_store(raw.as_mut_ptr().add(len) as *mut v128, interleaved_lo);
                    v128_store(raw.as_mut_ptr().add(len + 16) as *mut v128, interleaved_hi);
                    i += 16;
                }
            }
        }
    }
    // Scalar tail
    for &b in &bytes[i..] {
        raw.push(HEX[(b >> 4) as usize]);
        raw.push(HEX[(b & 0xF) as usize]);
    }
    raw
}

/// Encode with `separator` between groups of `group` bytes. A positive size
/// counts the groups from the right, a negative one from the left; zero makes
/// one group.
pub fn encode_groups(bytes: &[u8], separator: u8, group: isize) -> Vec<u8> {
    let digits = encode(bytes);
    let size = group.unsigned_abs();
    if size == 0 || size >= bytes.len() {
        return digits;
    }
    let first = match bytes.len() % size {
        rest if rest != 0 && group > 0 => rest,
        _ => size,
    };
    let mut text = Vec::with_capacity(digits.len() + (bytes.len() - 1) / size);
    let (head, tail) = digits.split_at(first * 2);
    text.extend_from_slice(head);
    for digits in tail.chunks(size * 2) {
        text.push(separator);
        text.extend_from_slice(digits);
    }
    text
}

/// A `sep` argument: the UTF-8 of a `str`, the content of a `bytes`, or the
/// `len()` of another object.
pub enum Separator<'a> {
    Text(&'a [u8]),
    Bytes(&'a [u8]),
    Other(Option<i64>),
}

impl Separator<'_> {
    /// The separator byte, or CPython's error. Only a bytes result can hold a
    /// byte over 127.
    pub fn byte(self, bytes_result: bool) -> Result<u8, (BuiltinExc, &'static str)> {
        let (length, value) = match self {
            Self::Text(&[byte]) | Self::Bytes(&[byte]) => (1, Some(byte)),
            // U+0080 to U+00FF; no later character has a one-byte form.
            Self::Text(&[lead @ 0xC2..=0xC3, next]) => (1, Some(lead << 6 | next & 0x3F)),
            Self::Text(text) => (
                text.iter().filter(|&&byte| byte & 0xC0 != 0x80).count(),
                None,
            ),
            Self::Bytes(bytes) => (bytes.len(), None),
            Self::Other(Some(1)) => {
                return Err((BuiltinExc::TypeError, "sep must be str or bytes."));
            }
            Self::Other(_) => (0, None),
        };
        if length != 1 {
            return Err((BuiltinExc::ValueError, "sep must be length 1."));
        }
        value
            .filter(|byte| bytes_result || byte.is_ascii())
            .ok_or((BuiltinExc::ValueError, "sep must be ASCII."))
    }
}

#[cfg(test)]
mod tests {
    /// Each processor has its own vector code, and only its own host runs it.
    #[test]
    fn vector_hex_encoding_gives_the_scalar_result() {
        let values: Vec<u8> = (0..=255).cycle().take(512).collect();
        for start in 0..256 {
            for length in 0..=66 {
                let bytes = &values[start..start + length];
                let scalar: String = bytes.iter().map(|byte| format!("{byte:02x}")).collect();
                assert_eq!(super::encode(bytes), scalar.as_bytes());
            }
        }
    }
}
