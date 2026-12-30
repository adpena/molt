//! CPython's locale-independent `ctype` tables (`Python/pyctype.c`).

use std::os::raw::{c_uchar, c_uint};

const LOWER: c_uint = 0x01;
const UPPER: c_uint = 0x02;
const DIGIT: c_uint = 0x04;
const SPACE: c_uint = 0x08;
const XDIGIT: c_uint = 0x10;

const fn classes(byte: u8) -> c_uint {
    let mut classes = match byte {
        b'a'..=b'z' => LOWER,
        b'A'..=b'Z' => UPPER,
        b'0'..=b'9' => DIGIT,
        b'\t'..=b'\r' | b' ' => SPACE,
        _ => 0,
    };
    if byte.is_ascii_hexdigit() {
        classes |= XDIGIT;
    }
    classes
}

#[unsafe(no_mangle)]
pub static _Py_ctype_table: [c_uint; 256] = {
    let mut table = [0; 256];
    let mut byte = 0;
    while byte < 256 {
        table[byte] = classes(byte as u8);
        byte += 1;
    }
    table
};

#[unsafe(no_mangle)]
pub static _Py_ctype_tolower: [c_uchar; 256] = {
    let mut table = [0; 256];
    let mut byte = 0;
    while byte < 256 {
        table[byte] = (byte as u8).to_ascii_lowercase();
        byte += 1;
    }
    table
};

#[unsafe(no_mangle)]
pub static _Py_ctype_toupper: [c_uchar; 256] = {
    let mut table = [0; 256];
    let mut byte = 0;
    while byte < 256 {
        table[byte] = (byte as u8).to_ascii_uppercase();
        byte += 1;
    }
    table
};
