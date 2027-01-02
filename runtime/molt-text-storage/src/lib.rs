//! Python code points in Molt's UTF-8 surrogatepass string storage.
//!
//! Adjacent surrogate code points remain distinct. This is broader than
//! well-formed WTF-8 and cannot borrow the external `wtf8::Wtf8` type.

const _: Option<&str> = option_env!("MOLT_CARGO_INPUT_MOLT_TEXT_STORAGE");

/// Iterate storage already admitted by a string producer, without allocating
/// or validating it a second time. Arbitrary external bytes belong to the
/// encoding-specific decoder before entering string storage.
///
/// Parsing uses ordinary bounds-checked reads and never casts bytes to a Rust
/// string or foreign unsized type. Invalid storage is an internal producer
/// defect; truncated storage panics, and debug builds check encoding validity.
#[inline]
pub fn code_points(bytes: &[u8]) -> CodePoints<'_> {
    CodePoints {
        bytes: bytes.iter(),
    }
}

/// How many bytes at the start of `bytes` are ASCII. It tests 16 bytes at a time
/// in plain integers, so every processor runs this one kernel.
pub fn ascii_prefix_len(bytes: &[u8]) -> usize {
    const HIGH_BITS: u128 = u128::from_ne_bytes([0x80; 16]);
    let (blocks, _) = bytes.as_chunks::<16>();
    let whole = blocks
        .iter()
        .take_while(|block| u128::from_ne_bytes(**block) & HIGH_BITS == 0)
        .count()
        * 16;
    let tail = &bytes[whole..];
    whole
        + tail
            .iter()
            .position(|byte| !byte.is_ascii())
            .unwrap_or(tail.len())
}

/// Bytes of the code point whose first byte is `first`; one for a byte that
/// starts none, so a scan always advances.
pub const fn code_point_width(first: u8) -> usize {
    if first < 0xC0 {
        1
    } else if first < 0xE0 {
        2
    } else if first < 0xF0 {
        3
    } else if first < 0xF8 {
        4
    } else {
        1
    }
}

/// Step over one code point at a known code point boundary in either direction.
pub fn step(bytes: &[u8], cursor: usize, from_right: bool) -> Option<(usize, u32)> {
    let start = if from_right {
        if cursor == 0 {
            return None;
        }
        let mut start = cursor - 1;
        while start > 0 && bytes[start] & 0xc0 == 0x80 {
            start -= 1;
        }
        start
    } else {
        if cursor == bytes.len() {
            return None;
        }
        cursor
    };
    let code = if bytes[start].is_ascii() {
        u32::from(bytes[start])
    } else {
        code_points(&bytes[start..]).next().unwrap()
    };
    let next = if from_right {
        start
    } else {
        start + code_point_width(bytes[start])
    };
    Some((next, code))
}

#[derive(Clone)]
pub struct CodePoints<'a> {
    bytes: std::slice::Iter<'a, u8>,
}

impl<'a> CodePoints<'a> {
    /// The storage that this iterator has not read.
    #[inline]
    pub fn rest(&self) -> &'a [u8] {
        self.bytes.as_slice()
    }

    #[inline]
    fn continuation(&mut self) -> u32 {
        let byte = *self.bytes.next().expect("truncated Python string storage");
        debug_assert_eq!(byte & 0xc0, 0x80, "invalid Python string continuation");
        u32::from(byte & 0x3f)
    }
}

impl Iterator for CodePoints<'_> {
    type Item = u32;

    #[inline]
    fn next(&mut self) -> Option<u32> {
        let first = *self.bytes.next()?;
        if first < 0x80 {
            return Some(u32::from(first));
        }
        debug_assert!((0xc2..=0xf4).contains(&first), "invalid Python string lead");
        let second = self.continuation();
        let (code, minimum) = if first < 0xe0 {
            ((u32::from(first & 0x1f) << 6) | second, 0x80)
        } else {
            let third = self.continuation();
            if first < 0xf0 {
                (
                    (u32::from(first & 0x0f) << 12) | (second << 6) | third,
                    0x800,
                )
            } else {
                let fourth = self.continuation();
                (
                    (u32::from(first & 0x07) << 18) | (second << 12) | (third << 6) | fourth,
                    0x10000,
                )
            }
        };
        debug_assert!(
            (minimum..=0x10ffff).contains(&code),
            "invalid Python code point"
        );
        Some(code)
    }

    fn size_hint(&self) -> (usize, Option<usize>) {
        let remaining = self.bytes.len();
        (remaining.div_ceil(4), Some(remaining))
    }
}

impl std::iter::FusedIterator for CodePoints<'_> {}

/// Pass the storage bytes of one Python code point to a synchronous consumer.
/// These bytes may encode a surrogate and must never become a Rust str.
#[inline(always)]
pub fn with_code_point_bytes<T>(code: u32, consume: impl FnOnce(&[u8]) -> T) -> T {
    if code <= 0x7f {
        consume(&[code as u8])
    } else if code <= 0x7ff {
        consume(&[0xc0 | ((code >> 6) as u8), 0x80 | (code as u8 & 0x3f)])
    } else if code <= 0xffff {
        consume(&[
            0xe0 | ((code >> 12) as u8),
            0x80 | (((code >> 6) as u8) & 0x3f),
            0x80 | (code as u8 & 0x3f),
        ])
    } else {
        assert!(code <= 0x10ffff, "Python code point exceeds U+10FFFF");
        consume(&[
            0xf0 | ((code >> 18) as u8),
            0x80 | (((code >> 12) as u8) & 0x3f),
            0x80 | (((code >> 6) as u8) & 0x3f),
            0x80 | (code as u8 & 0x3f),
        ])
    }
}

/// Append one Python code point directly, with no intermediate buffer.
#[inline(always)]
pub fn push_code_point(out: &mut Vec<u8>, code: u32) {
    if code <= 0x7f {
        out.push(code as u8);
    } else {
        with_code_point_bytes(code, |storage| out.extend_from_slice(storage));
    }
}

#[inline]
pub fn push_backslash_bytes(out: &mut Vec<u8>, bytes: &[u8]) {
    const HEX: &[u8; 16] = b"0123456789abcdef";
    for &byte in bytes {
        out.push(b'\\');
        out.push(b'x');
        out.push(HEX[(byte >> 4) as usize]);
        out.push(HEX[(byte & 0x0f) as usize]);
    }
}

#[cfg(test)]
#[path = "../../test_support/kernel_cases.rs"]
mod kernel_cases;
#[cfg(test)]
#[path = "text_storage_tests.rs"]
mod text_storage_tests;
