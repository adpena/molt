//! One escape step for Python source literals and the `unicode_escape` codec.

#[derive(Debug)]
pub enum EscapeError {
    TrailingBackslash,
    /// `truncated` means that the input ended inside the escape, so more input
    /// can complete it.
    Invalid {
        end: usize,
        message: &'static str,
        truncated: bool,
    },
}

/// The number of bytes consumed from the leading backslash and the decoded
/// code point, if any. An unrecognized escape consumes only the backslash:
/// the caller copies the next input unit using its own source encoding.
pub fn decode_escape(
    input: &[u8],
    start: usize,
    named: impl FnOnce(&str) -> Option<char>,
) -> Result<(usize, Option<u32>), EscapeError> {
    let tail = &input[start + 1..];
    let Some((&escape, rest)) = tail.split_first() else {
        return Err(EscapeError::TrailingBackslash);
    };
    let failure = |length: usize, message, truncated| EscapeError::Invalid {
        end: start + length - 1,
        message,
        truncated,
    };
    let point = match escape {
        b'\\' | b'\'' | b'"' => u32::from(escape),
        b'a' => 0x07,
        b'b' => 0x08,
        b't' => 0x09,
        b'n' => 0x0a,
        b'v' => 0x0b,
        b'f' => 0x0c,
        b'r' => 0x0d,
        b'\n' => return Ok((2, None)),
        b'x' | b'u' | b'U' => {
            let (digits, message) = match escape {
                b'x' => (2, "truncated \\xXX escape"),
                b'u' => (4, "truncated \\uXXXX escape"),
                _ => (8, "truncated \\UXXXXXXXX escape"),
            };
            let mut point = 0;
            for index in 0..digits {
                let Some(digit) = rest
                    .get(index)
                    .and_then(|&byte| char::from(byte).to_digit(16))
                else {
                    return Err(failure(2 + index, message, index >= rest.len()));
                };
                point = (point << 4) | digit;
            }
            return if point <= 0x10ffff {
                Ok((2 + digits, Some(point)))
            } else {
                Err(failure(2 + digits, "illegal Unicode character", false))
            };
        }
        b'N' => {
            let malformed = "malformed \\N character escape";
            let Some(name) = rest.strip_prefix(b"{") else {
                return Err(failure(2, malformed, rest.is_empty()));
            };
            let Some(close) = name.iter().position(|&byte| byte == b'}') else {
                return Err(failure(2 + rest.len(), malformed, true));
            };
            let length = close + 4;
            if close == 0 {
                return Err(failure(3, malformed, false));
            }
            let Some(point) = std::str::from_utf8(&name[..close]).ok().and_then(named) else {
                return Err(failure(length, "unknown Unicode character name", false));
            };
            return Ok((length, Some(u32::from(point))));
        }
        b'0'..=b'7' => {
            let mut point = u32::from(escape - b'0');
            let mut length = 2;
            for &digit in rest
                .iter()
                .take(2)
                .take_while(|byte| matches!(byte, b'0'..=b'7'))
            {
                point = (point << 3) | u32::from(digit - b'0');
                length += 1;
            }
            return Ok((length, Some(point)));
        }
        _ => return Ok((1, Some(u32::from(b'\\')))),
    };
    Ok((2, Some(point)))
}
