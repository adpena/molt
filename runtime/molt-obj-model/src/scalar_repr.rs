//! `repr` of the scalars that a Python literal can hold. The runtime prints
//! them, and the compiler quotes them in CPython's own messages.

use crate::float_repr::repr_float;
use crate::unicode::UnicodeData;
use std::fmt::Write;

fn quote_for(bytes: &[u8]) -> char {
    if bytes.contains(&b'\'') && !bytes.contains(&b'"') {
        '"'
    } else {
        '\''
    }
}

/// `repr(bytes)`.
pub fn repr_bytes(bytes: &[u8]) -> String {
    let quote = quote_for(bytes);
    let mut out = String::from("b");
    out.push(quote);
    for &b in bytes {
        match b {
            b'\\' => out.push_str("\\\\"),
            b'\n' => out.push_str("\\n"),
            b'\r' => out.push_str("\\r"),
            b'\t' => out.push_str("\\t"),
            _ if b == quote as u8 => {
                out.push('\\');
                out.push(quote);
            }
            0x20..=0x7e => out.push(b as char),
            _ => write!(out, "\\x{b:02x}").expect("writing to String cannot fail"),
        }
    }
    out.push(quote);
    out
}

/// `repr(str)` of surrogatepass UTF-8. The tables decide what is printable.
pub fn repr_text(data: &UnicodeData, bytes: &[u8]) -> String {
    let quote = quote_for(bytes);
    let mut out = String::new();
    out.push(quote);
    for code in crate::text_storage::code_points(bytes) {
        match code {
            0x5C => out.push_str("\\\\"),
            0x0A => out.push_str("\\n"),
            0x0D => out.push_str("\\r"),
            0x09 => out.push_str("\\t"),
            _ if code == quote as u32 => {
                out.push('\\');
                out.push(quote);
            }
            _ => match char::from_u32(code).filter(|_| data.is_printable(code)) {
                Some(ch) => out.push(ch),
                None => match code {
                    0..=0xff => write!(out, "\\x{code:02x}"),
                    0x100..=0xffff => write!(out, "\\u{code:04x}"),
                    _ => write!(out, "\\U{code:08x}"),
                }
                .expect("writing to String cannot fail"),
            },
        }
    }
    out.push(quote);
    out
}

/// `repr(complex)`. A positive zero real part is not written.
pub fn repr_complex(real: f64, imag: f64) -> String {
    let part = |value| {
        let text = repr_float(value);
        text.strip_suffix(".0").map(str::to_owned).unwrap_or(text)
    };
    if real == 0.0 && !real.is_sign_negative() {
        return format!("{}j", part(imag));
    }
    let sign = if imag.is_sign_negative() && !imag.is_nan() {
        "-"
    } else {
        "+"
    };
    format!("({}{sign}{}j)", part(real), part(imag.abs()))
}
