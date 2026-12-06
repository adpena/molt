//! Decode the exact string spans already admitted by the Ruff lexer and parser.

use molt_obj_model::unicode_escape::{EscapeError, decode_escape};
use ruff_python_ast::{InterpolatedStringLiteralElement, StringFlags, StringLiteral};
use ruff_text_size::TextRange;

use crate::{PythonString, TargetMinor};

#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) enum Escapes {
    Decoded,
    Raw,
    FormatSpec312,
}

impl Escapes {
    pub(super) fn from_flags(flags: impl StringFlags) -> Self {
        if flags.prefix().is_raw() {
            Self::Raw
        } else {
            Self::Decoded
        }
    }

    pub(super) fn format_spec(self, target: TargetMinor) -> Self {
        // CPython 3.12 decodes format-specifier escapes even in raw f-strings.
        // Starting in 3.13 the grammar uses the tokenizer's raw flag.
        if self == Self::Raw && target == TargetMinor::Py312 {
            Self::FormatSpec312
        } else {
            self
        }
    }
}

pub(super) fn ordinary(source: &str, literal: &StringLiteral) -> PythonString {
    let body = TextRange::new(
        literal.range.start() + literal.flags.opener_len(),
        literal.range.end() - literal.flags.closer_len(),
    );
    cooked_or_lossless(
        &source[body],
        &literal.value,
        Escapes::from_flags(literal.flags),
        false,
    )
    .expect("Ruff admitted the string literal")
}

pub(super) fn interpolated(
    source: &str,
    part: &InterpolatedStringLiteralElement,
    escapes: Escapes,
) -> Result<PythonString, EscapeError> {
    cooked_or_lossless(&source[part.range], &part.value, escapes, true)
}

fn cooked_or_lossless(
    source: &str,
    cooked: &str,
    escapes: Escapes,
    interpolated: bool,
) -> Result<PythonString, EscapeError> {
    let raw = escapes == Escapes::Raw;
    // U+FFFD in the cooked text only admits inspection of the original token.
    // The shared escape step decides whether an actual escape encoded a surrogate.
    if escapes == Escapes::FormatSpec312
        || (cooked.contains('\r') && source.contains('\r'))
        || (!raw && cooked.contains(char::REPLACEMENT_CHARACTER) && has_surrogate_escape(source))
    {
        return decode(source, raw, interpolated);
    }
    Ok(cooked.into())
}

fn has_surrogate_escape(mut text: &str) -> bool {
    while let Some(start) = text.find('\\') {
        let Ok((length, point)) = decode_escape(text.as_bytes(), start, unicode_names2::character)
        else {
            // An admitted interpolated piece can end at a lone backslash.
            return false;
        };
        if point.is_some_and(|point| matches!(point, 0xd800..=0xdfff)) {
            return true;
        }
        text = &text[start + length..];
    }
    false
}

fn decode(text: &str, raw: bool, interpolated: bool) -> Result<PythonString, EscapeError> {
    let special =
        |ch: char| ch == '\r' || (!raw && ch == '\\') || (interpolated && matches!(ch, '{' | '}'));
    let Some(mut position) = text.find(special) else {
        return Ok(text.into());
    };
    // CPython's tokenizer normalizes physical newlines before decoding. Keep
    // the original range for positions, even when the value is normalized.
    let normalized;
    let text = if text.contains('\r') {
        normalized = text.replace("\r\n", "\n").replace('\r', "\n");
        let Some(next) = normalized.find(special) else {
            return Ok(normalized.into());
        };
        position = next;
        &normalized
    } else {
        text
    };
    let mut result = PythonString::from(&text[..position]);
    loop {
        let bytes = text.as_bytes();
        let last = position + 1 == bytes.len();
        let length = match bytes[position] {
            // Ruff's F/TStringMiddle range stops at interpolation braces and
            // includes doubled literal braces. A boundary backslash is text.
            b'\\' if interpolated && last => {
                result.push_str("\\");
                1
            }
            b'\\' => {
                let (length, point) = decode_escape(bytes, position, unicode_names2::character)?;
                if let Some(point) = point {
                    result.push_code_point(point);
                }
                length
            }
            brace @ (b'{' | b'}') => {
                result.push_code_point(u32::from(brace));
                1 + usize::from(bytes.get(position + 1) == Some(&brace))
            }
            _ => unreachable!("all physical CRs have been normalized"),
        };
        position += length;
        let rest = &text[position..];
        let Some(next) = rest.find(special) else {
            result.push_str(rest);
            return Ok(result);
        };
        result.push_str(&rest[..next]);
        position += next;
    }
}
