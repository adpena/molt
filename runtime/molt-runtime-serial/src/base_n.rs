//! The base-N codecs of `binascii`: bytes in, bytes or an error text out.
//!
//! The semantics are those of CPython's `Modules/binascii.c`. No function here
//! reads a Python object, so a caller finishes every argument conversion first.
use std::borrow::Cow;

pub(crate) type Failure = Cow<'static, str>;

pub(crate) const BASE64: &[u8; 64] =
    b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
pub(crate) const URLSAFE_BASE64: &[u8; 64] =
    b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789-_";
pub(crate) const CRYPT: &[u8; 64] =
    b"./0123456789ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz";
pub(crate) const UU: &[u8; 64] = &ascii_run(b' ');
pub(crate) const BINHEX: &[u8; 64] =
    b"!\"#$%&'()*+,-012345689@ABCDEFGHIJKLMNPQRSTUVXYZ[`abcdefhijklmpqr";
pub(crate) const BASE32: &[u8; 32] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZ234567";
pub(crate) const BASE32HEX: &[u8; 32] = b"0123456789ABCDEFGHIJKLMNOPQRSTUV";
pub(crate) const BASE85: &[u8; 85] =
    b"0123456789ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz!#$%&()*+-;<=>?@^_`{|}~";
pub(crate) const ASCII85: &[u8; 85] = &ascii_run(b'!');
pub(crate) const Z85: &[u8; 85] =
    b"0123456789abcdefghijklmnopqrstuvwxyzABCDEFGHIJKLMNOPQRSTUVWXYZ.-:+=^!/*?&<>()[]{}@%$#";

/// The `N` characters that start at `first`, in code order.
const fn ascii_run<const N: usize>(first: u8) -> [u8; N] {
    let mut run = [0; N];
    let mut index = 0;
    while index < N {
        run[index] = first + index as u8;
        index += 1;
    }
    run
}

/// The digit of each byte; `u8::MAX` for a byte that is not a digit. A codec
/// with a pad character never reads it as a digit.
pub(crate) const fn digits<const N: usize>(alphabet: &[u8; N], pad: Option<u8>) -> [u8; 256] {
    let mut table = [u8::MAX; 256];
    let mut index = 0;
    while index < N {
        table[alphabet[index] as usize] = index as u8;
        index += 1;
    }
    if let Some(pad) = pad {
        table[pad as usize] = u8::MAX;
    }
    table
}

pub(crate) static BASE64_DIGITS: [u8; 256] = digits(BASE64, Some(b'='));
pub(crate) static BASE32_DIGITS: [u8; 256] = digits(BASE32, Some(b'='));
pub(crate) static BASE85_DIGITS: [u8; 256] = digits(BASE85, None);
static ASCII85_DIGITS: [u8; 256] = digits(ASCII85, None);

/// The bytes that a decoder skips when they are not data.
pub(crate) struct Ignored([bool; 256]);

impl Ignored {
    pub(crate) fn new(bytes: &[u8]) -> Self {
        let mut set = [false; 256];
        for &byte in bytes {
            set[usize::from(byte)] = true;
        }
        Self(set)
    }

    pub(crate) fn contains(&self, byte: u8) -> bool {
        self.0[usize::from(byte)]
    }
}

/// Put a newline after each `width` characters; zero keeps one line.
fn wrap(text: Vec<u8>, width: usize) -> Vec<u8> {
    if width == 0 || text.len() <= width {
        return text;
    }
    let mut lines = Vec::with_capacity(text.len() + (text.len() - 1) / width);
    for line in text.chunks(width) {
        if !lines.is_empty() {
            lines.push(b'\n');
        }
        lines.extend_from_slice(line);
    }
    lines
}

/// The line width that holds whole groups, at least one.
fn whole_groups(width: usize, group: usize) -> usize {
    match width {
        0 => 0,
        _ => (width / group).max(1) * group,
    }
}

/// Encode `BYTES` bytes as `CHARS` digits of an alphabet of `N = 2**bits`
/// characters. `pad` completes the last group; None leaves it short.
pub(crate) fn encode<const N: usize, const BYTES: usize, const CHARS: usize>(
    input: &[u8],
    alphabet: &[u8; N],
    pad: Option<u8>,
    wrapcol: usize,
) -> Vec<u8> {
    let bits = N.trailing_zeros() as usize;
    let group = |bytes: &[u8; BYTES]| -> [u8; CHARS] {
        let value = bytes
            .iter()
            .fold(0u64, |value, &byte| value << 8 | u64::from(byte));
        std::array::from_fn(|index| {
            alphabet[(value >> (bits * (CHARS - 1 - index))) as usize & (N - 1)]
        })
    };
    let mut output = Vec::with_capacity(input.len().div_ceil(BYTES) * CHARS);
    let (groups, rest) = input.as_chunks::<BYTES>();
    for bytes in groups {
        output.extend_from_slice(&group(bytes));
    }
    if !rest.is_empty() {
        let mut bytes = [0; BYTES];
        bytes[..rest.len()].copy_from_slice(rest);
        let used = (rest.len() * 8).div_ceil(bits);
        output.extend_from_slice(&group(&bytes)[..used]);
        if let Some(pad) = pad {
            output.extend(std::iter::repeat_n(pad, CHARS - used));
        }
    }
    wrap(output, whole_groups(wrapcol, CHARS))
}

pub(crate) struct DecodeRules<'a> {
    pub(crate) digits: &'a [u8; 256],
    /// Refuse what the alphabet does not have, except an ignored byte.
    pub(crate) strict: bool,
    pub(crate) padded: bool,
    pub(crate) ignored: Ignored,
    pub(crate) canonical: bool,
}

/// RFC 4648 base64 and base32, the inverse of [`encode`].
pub(crate) fn decode<const N: usize, const BYTES: usize, const CHARS: usize>(
    input: &[u8],
    rules: &DecodeRules<'_>,
) -> Result<Vec<u8>, Failure> {
    const PAD: u8 = b'=';
    let bits = N.trailing_zeros() as usize;
    let table = rules.digits;
    let refused = |byte: u8| rules.strict && !rules.ignored.contains(byte);
    // No whole number of bytes leaves a full digit over.
    let impossible = |position: usize| position * bits % 8 >= bits;
    let mut output = Vec::with_capacity(input.len().div_ceil(CHARS) * BYTES);
    let (mut position, mut pads, mut left) = (0usize, 0usize, 0u32);
    let mut index = 0;
    while index < input.len() {
        if position == 0
            && pads == 0
            && let Some(chars) = input[index..].first_chunk::<CHARS>()
        {
            let group = chars.map(|byte| table[usize::from(byte)]);
            if group.iter().fold(0, |all, &digit| all | digit) < N as u8 {
                let value = group
                    .iter()
                    .fold(0u64, |value, &digit| value << bits | u64::from(digit));
                output.extend_from_slice(&value.to_be_bytes()[8 - BYTES..]);
                index += CHARS;
                continue;
            }
        }
        let byte = input[index];
        index += 1;
        if rules.padded && byte == PAD {
            pads += 1;
            let wanted = position != 0 && !impossible(position) && position + pads <= CHARS;
            if wanted || !refused(PAD) {
                continue;
            }
            if impossible(position) {
                break;
            }
            return Err(if position == 0 && output.is_empty() {
                "Leading padding not allowed".into()
            } else {
                "Excess padding not allowed".into()
            });
        }
        let digit = table[usize::from(byte)];
        if digit == u8::MAX {
            if refused(byte) {
                return Err(match byte {
                    PAD => "Padding not allowed".into(),
                    _ => format!("Only base{N} data is allowed").into(),
                });
            }
            continue;
        }
        if pads != 0 && refused(PAD) {
            return Err(if position + pads == CHARS {
                "Excess data after padding".into()
            } else {
                "Discontinuous padding not allowed".into()
            });
        }
        // Base64 counts the pads after the last digit, base32 those of the group.
        if N == 64 {
            pads = 0;
        }
        left = left << bits | u32::from(digit);
        position += 1;
        let over = position * bits % 8;
        if over < bits {
            output.push((left >> over) as u8);
            left &= (1 << over) - 1;
        }
        if position == CHARS {
            (position, pads) = (0, 0);
        }
    }
    if impossible(position) {
        let characters = output.len() / BYTES * CHARS + position;
        let rule = match N {
            64 => "1 more than a multiple of 4",
            _ => "1, 3, or 6 more than a multiple of 8",
        };
        return Err(format!(
            "Invalid base{N}-encoded string: number of data characters ({characters}) \
             cannot be {rule}"
        )
        .into());
    }
    if rules.padded && position != 0 && position + pads < CHARS {
        return Err("Incorrect padding".into());
    }
    if rules.canonical && left != 0 {
        return Err("Non-zero padding bits".into());
    }
    Ok(output)
}

/// `binascii.a2b_base64` of CPython 3.12: complete padding ends the data.
/// One pass and one output allocation; no filtered-input copy or invented pad.
pub(crate) fn decode_base64_312(input: &[u8], strict: bool) -> Result<Vec<u8>, Failure> {
    let mut output = Vec::with_capacity(input.len().div_ceil(4) * 3);
    if strict && input.first() == Some(&b'=') {
        return Err("Leading padding not allowed".into());
    }
    let mut quad = 0u8;
    let mut left = 0u8;
    let mut pads = 0u8;
    let mut padding_started = false;
    let mut index = 0;
    while index < input.len() {
        // A whole valid quantum is one transition of the same state machine.
        // The invalid sentinel keeps padding/junk on its ordered scalar path.
        if quad == 0 && input.len() - index >= 4 {
            let chunk = &input[index..index + 4];
            let a = BASE64_DIGITS[chunk[0] as usize];
            let b = BASE64_DIGITS[chunk[1] as usize];
            let c = BASE64_DIGITS[chunk[2] as usize];
            let d = BASE64_DIGITS[chunk[3] as usize];
            if (a | b | c | d) < 64 {
                output.extend_from_slice(&[(a << 2) | (b >> 4), (b << 4) | (c >> 2), (c << 6) | d]);
                index += 4;
                pads = 0;
                continue;
            }
        }
        let byte = input[index];
        index += 1;
        if byte == b'=' {
            padding_started = true;
            if strict && quad == 0 {
                return Err("Excess padding not allowed".into());
            }
            if quad >= 2 {
                pads += 1;
                if quad + pads >= 4 {
                    if strict && index < input.len() {
                        return Err("Excess data after padding".into());
                    }
                    return Ok(output);
                }
            }
            continue;
        }
        let value = BASE64_DIGITS[byte as usize];
        if value >= 64 {
            if strict {
                return Err("Only base64 data is allowed".into());
            }
            // Ignored bytes leave every parser state unchanged. Reduce whole
            // chunks without a short-circuit branch so LLVM can vectorize the
            // alphabet/padding predicate; no filtered-input buffer is needed.
            while input.len() - index >= 16 {
                let retained = input[index..index + 16].iter().fold(0u8, |mask, &byte| {
                    mask | u8::from(
                        (byte.wrapping_sub(b'A') <= 25)
                            | (byte.wrapping_sub(b'a') <= 25)
                            | (byte.wrapping_sub(b'0') <= 9)
                            | (byte == b'+')
                            | (byte == b'/')
                            | (byte == b'='),
                    )
                });
                if retained != 0 {
                    break;
                }
                index += 16;
            }
            continue;
        }
        if strict && padding_started {
            return Err("Discontinuous padding not allowed".into());
        }
        pads = 0;
        match quad {
            0 => {
                left = value;
                quad = 1;
            }
            1 => {
                output.push((left << 2) | (value >> 4));
                left = value & 0x0f;
                quad = 2;
            }
            2 => {
                output.push((left << 4) | (value >> 2));
                left = value & 0x03;
                quad = 3;
            }
            3 => {
                output.push((left << 6) | value);
                left = 0;
                quad = 0;
            }
            _ => unreachable!("base64 quantum has four states"),
        }
    }
    match quad {
        0 => Ok(output),
        1 => Err(format!("Invalid base64-encoded string: number of data characters ({}) cannot be 1 more than a multiple of 4", output.len() / 3 * 4 + 1).into()),
        _ => Err("Incorrect padding".into()),
    }
}

/// Four bytes as five digits. `short` gives the one-character form of a group.
fn encode_85(
    input: &[u8],
    alphabet: &[u8; 85],
    pad: bool,
    output: &mut Vec<u8>,
    short: impl Fn(u32) -> Option<u8>,
) {
    for bytes in input.chunks(4) {
        let mut word = [0; 4];
        word[..bytes.len()].copy_from_slice(bytes);
        let mut value = u32::from_be_bytes(word);
        let whole = pad || bytes.len() == 4;
        if whole && let Some(character) = short(value) {
            output.push(character);
            continue;
        }
        let mut group = [0; 5];
        for character in group.iter_mut().rev() {
            *character = alphabet[(value % 85) as usize];
            value /= 85;
        }
        output.extend_from_slice(&group[..if whole { 5 } else { bytes.len() + 1 }]);
    }
}

pub(crate) fn encode_base85(
    input: &[u8],
    alphabet: &[u8; 85],
    pad: bool,
    wrapcol: usize,
) -> Vec<u8> {
    let mut output = Vec::with_capacity(input.len().div_ceil(4) * 5);
    encode_85(input, alphabet, pad, &mut output, |_| None);
    wrap(output, whole_groups(wrapcol, 5))
}

const SPACES: u32 = u32::from_be_bytes(*b"    ");

pub(crate) fn encode_ascii85(
    input: &[u8],
    foldspaces: bool,
    wrapcol: usize,
    pad: bool,
    adobe: bool,
) -> Vec<u8> {
    let mut output = Vec::with_capacity(input.len().div_ceil(4) * 5 + 4);
    if adobe {
        output.extend_from_slice(b"<~");
    }
    encode_85(input, ASCII85, pad, &mut output, |value| match value {
        0 => Some(b'z'),
        SPACES if foldspaces => Some(b'y'),
        _ => None,
    });
    if !adobe {
        return wrap(output, wrapcol);
    }
    output.extend_from_slice(b"~>");
    let mut output = wrap(output, if wrapcol == 1 { 2 } else { wrapcol });
    // A line break never splits the end marker.
    if let [.., mark, line, _] = output.as_mut_slice()
        && *line == b'\n'
    {
        std::mem::swap(mark, line);
    }
    output
}

#[derive(Clone, Copy)]
enum Dialect {
    Base85,
    Ascii85 { foldspaces: bool },
}

/// Five digits as four bytes. The largest digit completes the last group.
fn decode_85(
    input: &[u8],
    table: &[u8; 256],
    dialect: Dialect,
    ignored: &Ignored,
    canonical: bool,
) -> Result<Vec<u8>, Failure> {
    let name = match dialect {
        Dialect::Base85 => "Base85",
        Dialect::Ascii85 { .. } => "Ascii85",
    };
    let mut output = Vec::with_capacity(input.len().div_ceil(5) * 4);
    let (mut value, mut position, mut index) = (0u32, 0, 0);
    while index < input.len() || position != 0 {
        let byte = input.get(index).copied();
        let digit = byte.map_or(84, |byte| table[usize::from(byte)]);
        let at = index;
        index += 1;
        match (dialect, byte) {
            _ if digit < 85 => {
                let Some(next) = value
                    .checked_mul(85)
                    .and_then(|value| value.checked_add(u32::from(digit)))
                else {
                    return Err(match dialect {
                        Dialect::Ascii85 { .. } => "Ascii85 overflow".into(),
                        Dialect::Base85 => {
                            format!("Base85 overflow in hunk starting at byte {}", at / 5 * 5)
                                .into()
                        }
                    });
                };
                value = next;
                position += 1;
                if position < 5 {
                    continue;
                }
            }
            (Dialect::Ascii85 { foldspaces }, Some(short))
                if short == b'z' || (short == b'y' && foldspaces) =>
            {
                if position != 0 {
                    return Err(format!("'{}' inside Ascii85 5-tuple", char::from(short)).into());
                }
                output.extend_from_slice(&if short == b'z' { 0 } else { SPACES }.to_be_bytes());
                continue;
            }
            (_, Some(byte)) if !ignored.contains(byte) => {
                return Err(match dialect {
                    Dialect::Ascii85 { .. } => {
                        format!("Non-Ascii85 digit found: {}", char::from(byte)).into()
                    }
                    Dialect::Base85 => format!("bad Base85 character at position {at}").into(),
                });
            }
            _ => continue,
        }
        let missing = index.saturating_sub(input.len());
        if missing == 4 {
            return Err(format!("Incomplete {name} group").into());
        }
        output.extend_from_slice(&value.to_be_bytes()[..4 - missing]);
        if canonical {
            if missing == 0 && value == 0 && matches!(dialect, Dialect::Ascii85 { .. }) {
                return Err("Non-canonical encoding, use 'z' for all-zero groups".into());
            }
            // The encoder pads with zero bytes; both groups must agree on the
            // digits that the input has.
            let encoded = value >> (8 * missing) << (8 * missing);
            let unit = 85u32.pow(missing as u32);
            if encoded / unit != value / unit {
                return Err("Non-zero padding bits".into());
            }
        }
        (value, position) = (0, 0);
    }
    Ok(output)
}

pub(crate) fn decode_base85(
    input: &[u8],
    digits: &[u8; 256],
    ignored: &Ignored,
    canonical: bool,
) -> Result<Vec<u8>, Failure> {
    decode_85(input, digits, Dialect::Base85, ignored, canonical)
}

pub(crate) fn decode_ascii85(
    input: &[u8],
    foldspaces: bool,
    adobe: bool,
    ignored: &Ignored,
    canonical: bool,
) -> Result<Vec<u8>, Failure> {
    let mut data = input;
    if adobe {
        data = data
            .strip_suffix(b"~>")
            .ok_or("Ascii85 encoded byte sequences must end with b'~>'")?;
        data = data.strip_prefix(b"<~").unwrap_or(data);
    }
    let dialect = Dialect::Ascii85 { foldspaces };
    decode_85(data, &ASCII85_DIGITS, dialect, ignored, canonical)
}
