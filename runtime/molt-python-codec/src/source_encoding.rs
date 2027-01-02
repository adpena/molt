//! Python source encoding declarations and decoding over captured bytes.

use crate::charmap_codecs_generated::single_byte_charmap;
use crate::codec_registry::{EncodingKind, normalize_encoding};
use memchr::memmem;

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct EncodingDetection {
    pub encoding: String,
    pub bom_found: bool,
}

fn skip_encoding_ws(bytes: &[u8]) -> &[u8] {
    let mut idx = 0;
    while idx < bytes.len() {
        match bytes[idx] {
            b' ' | b'\t' | b'\x0c' => idx += 1,
            _ => break,
        }
    }
    &bytes[idx..]
}

fn find_encoding_cookie(line: &[u8]) -> Option<&str> {
    let comment = skip_encoding_ws(line).strip_prefix(b"#")?;
    memmem::find_iter(comment, b"coding").find_map(|start| {
        let (&separator, rest) = comment[start + b"coding".len()..].split_first()?;
        if !matches!(separator, b':' | b'=') {
            return None;
        }
        let rest = &rest[rest
            .iter()
            .take_while(|&&byte| matches!(byte, b' ' | b'\t'))
            .count()..];
        let len = rest
            .iter()
            .take_while(|&&byte| byte.is_ascii_alphanumeric() || b"-_.".contains(&byte))
            .count();
        (len != 0).then(|| std::str::from_utf8(&rest[..len]).expect("ASCII encoding label"))
    })
}

const UTF8_BOM: &[u8] = b"\xef\xbb\xbf";

fn source_encoding_cookie<'a>(first: &'a [u8], second: &'a [u8]) -> Option<&'a str> {
    find_encoding_cookie(first).or_else(|| {
        if matches!(
            skip_encoding_ws(first).first(),
            None | Some(b'#' | b'\r' | b'\n')
        ) {
            find_encoding_cookie(second)
        } else {
            None
        }
    })
}

fn canonical_cookie(label: &str) -> &str {
    // Match the CPython tokenizer's special treatment of UTF-8 and Latin-1
    // prefixes before looking up general codec aliases.
    let mut prefix = [0; 12];
    let len = label.len().min(prefix.len());
    for (slot, byte) in prefix.iter_mut().zip(label.bytes()) {
        *slot = if byte == b'_' {
            b'-'
        } else {
            byte.to_ascii_lowercase()
        };
    }
    let prefix = &prefix[..len];
    if prefix == b"utf-8" || prefix.starts_with(b"utf-8-") {
        "utf-8"
    } else if [b"latin-1".as_slice(), b"iso-8859-1", b"iso-latin-1"]
        .iter()
        .any(|base| {
            prefix
                .strip_prefix(*base)
                .is_some_and(|rest| rest.is_empty() || rest[0] == b'-')
        })
    {
        "iso-8859-1"
    } else {
        label
    }
}

pub fn detect_source_encoding(first_bytes: &[u8], second_bytes: &[u8]) -> EncodingDetection {
    let bom_found = first_bytes.starts_with(UTF8_BOM);
    let first = first_bytes.strip_prefix(UTF8_BOM).unwrap_or(first_bytes);
    let encoding = source_encoding_cookie(first, second_bytes).unwrap_or("utf-8");
    EncodingDetection {
        encoding: if bom_found && canonical_cookie(encoding) == "utf-8" {
            "utf-8-sig"
        } else {
            encoding
        }
        .into(),
        bom_found,
    }
}

/// Why the bytes of a source are no text.
#[derive(Clone, Debug, Eq, PartialEq)]
pub enum SourceDecodeError {
    /// The byte order mark says UTF-8, and the declaration says another one.
    BomConflict,
    /// This registry has no codec of the name.
    Unsupported(String),
    NotUtf8(std::str::Utf8Error),
    NotAscii,
    Unmapped {
        encoding: &'static str,
        byte: u8,
        position: usize,
    },
}

impl std::fmt::Display for SourceDecodeError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::BomConflict => {
                f.write_str("UTF-8 BOM conflicts with the source encoding declaration")
            }
            Self::Unsupported(name) => write!(f, "unsupported source encoding {name}"),
            Self::NotUtf8(error) => error.fmt(f),
            Self::NotAscii => f.write_str("source is not ASCII"),
            Self::Unmapped {
                encoding,
                byte,
                position,
            } => write!(
                f,
                "cannot decode source as {encoding}: byte 0x{byte:02x} at position {position} maps to <undefined>"
            ),
        }
    }
}

impl std::error::Error for SourceDecodeError {}

/// Decode an admitted source buffer using the CPython-style source cookie
/// and the same codec registry as text I/O. Errors preserve the original bytes
/// for diagnostics. The bool records whether the text matches those bytes.
pub fn decode_source(contents: &mut Vec<u8>) -> Result<(String, bool), SourceDecodeError> {
    let unsupported = |name: &str| SourceDecodeError::Unsupported(name.to_owned());
    let bom = contents.starts_with(UTF8_BOM);
    let mut lines =
        contents[usize::from(bom) * UTF8_BOM.len()..].split_inclusive(|&byte| byte == b'\n');
    let cookie = source_encoding_cookie(
        lines.next().unwrap_or_default(),
        lines.next().unwrap_or_default(),
    )
    .map(canonical_cookie);
    if bom && cookie.is_some_and(|encoding| encoding != "utf-8") {
        return Err(SourceDecodeError::BomConflict);
    }
    let encoding = match cookie {
        None | Some("utf-8") => EncodingKind::Utf8,
        Some(label) => normalize_encoding(label).ok_or_else(|| unsupported(label))?,
    };
    let unchanged = !bom
        && (matches!(encoding, EncodingKind::Utf8 | EncodingKind::Utf8Sig)
            || matches!(encoding, EncodingKind::Ascii | EncodingKind::Latin1)
                && contents.is_ascii());
    let mut text = if unchanged || matches!(encoding, EncodingKind::Utf8 | EncodingKind::Utf8Sig) {
        match String::from_utf8(std::mem::take(contents)) {
            Ok(text) => text,
            Err(error) => {
                let cause = SourceDecodeError::NotUtf8(error.utf8_error());
                *contents = error.into_bytes();
                return Err(cause);
            }
        }
    } else {
        match encoding {
            EncodingKind::Ascii => return Err(SourceDecodeError::NotAscii),
            EncodingKind::Latin1 => {
                return Ok((contents.iter().copied().map(char::from).collect(), false));
            }
            _ if let Some(table) = single_byte_charmap(encoding) => {
                let text = contents
                    .iter()
                    .enumerate()
                    .map(|(position, &byte)| {
                        table.decode(byte).and_then(char::from_u32).ok_or_else(|| {
                            SourceDecodeError::Unmapped {
                                encoding: encoding.name(),
                                byte,
                                position,
                            }
                        })
                    })
                    .collect::<Result<String, _>>()?;
                let unchanged = text.as_bytes() == *contents;
                return Ok((text, unchanged));
            }
            _ => {
                return Err(unsupported(encoding.name()));
            }
        }
    };
    if bom {
        text.drain(..UTF8_BOM.len());
    }
    Ok((text, unchanged))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn skip_encoding_ws_trims_python_prefix_whitespace() {
        assert_eq!(skip_encoding_ws(b" \t\x0ccoding"), b"coding");
    }

    #[test]
    fn find_encoding_cookie_handles_standard_cookie() {
        assert_eq!(find_encoding_cookie(b"# coding: utf-8"), Some("utf-8"));
        assert_eq!(
            find_encoding_cookie(b"# -*- coding: latin-1 -*-"),
            Some("latin-1")
        );
    }

    #[test]
    fn find_encoding_cookie_rejects_non_cookie_lines() {
        assert_eq!(find_encoding_cookie(b"print('hi')"), None);
        assert_eq!(find_encoding_cookie(b"# comment only"), None);
        assert_eq!(find_encoding_cookie(b"# coding : latin-1"), None);
        assert_eq!(find_encoding_cookie(b"# coding:\x0clatin-1"), None);
        assert_eq!(
            find_encoding_cookie(b"# encoding matters, coding: cp1252"),
            Some("cp1252")
        );
    }

    #[test]
    fn detect_source_encoding_handles_bom_and_second_line_cookie() {
        assert_eq!(
            detect_source_encoding(b"\xEF\xBB\xBF# coding: utf-8", b""),
            EncodingDetection {
                encoding: "utf-8-sig".to_string(),
                bom_found: true,
            }
        );
        assert_eq!(
            detect_source_encoding(b"#!/usr/bin/python\n", b"# coding=latin-1\n"),
            EncodingDetection {
                encoding: "latin-1".to_string(),
                bom_found: false,
            }
        );
        assert_eq!(
            detect_source_encoding(b"", b""),
            EncodingDetection {
                encoding: "utf-8".to_string(),
                bom_found: false,
            }
        );
    }

    #[test]
    fn source_decoding_checks_cookie_position_bom_and_byte_identity() {
        let plain = b"print('ok')\n# coding: latin-1\n";
        let decoded = decode_source(&mut plain.to_vec()).unwrap();
        assert_eq!(decoded.0.as_bytes(), plain);
        assert!(decoded.1);

        let source = b"#!/bin/python\n# coding: cp1252\nprint('\x80')\n";
        let decoded = decode_source(&mut source.to_vec()).unwrap();
        assert_eq!(decoded.0, "#!/bin/python\n# coding: cp1252\nprint('€')\n");
        assert!(!decoded.1);

        let source = b"# coding: cp1252\nprint('ok')\n";
        let decoded = decode_source(&mut source.to_vec()).unwrap();
        assert_eq!(decoded.0.as_bytes(), source);
        assert!(decoded.1);

        let source = b"# coding: latin-1\r\nprint('\x80')\r\n";
        let decoded = decode_source(&mut source.to_vec()).unwrap();
        assert_eq!(decoded.0, "# coding: latin-1\r\nprint('\u{80}')\r\n");
        assert!(!decoded.1);

        for rejected in [
            b"\xef\xbb\xbf# coding: latin-1\n".as_slice(),
            b"\xef\xbb\xbf# coding: utf8\n",
            b"\xef\xbb\xbfvalue = '\xff'\n",
            b"# coding: cp1252\nvalue = '\x81'\n",
            b"# coding: missing-encoding\n",
            b"value = 0\n# coding: latin-1\nvalue = '\x80'\n",
        ] {
            let mut bytes = rejected.to_vec();
            assert!(decode_source(&mut bytes).is_err(), "{rejected:?}");
            assert_eq!(bytes, rejected);
        }

        // CPython accepts this source. The Rust registry lacks the codec, so
        // the source authority must resolve it before treating it as invalid.
        let utf7 = b"# coding: utf-7\nvalue = '+AOk-'\n";
        let mut bytes = utf7.to_vec();
        let error = decode_source(&mut bytes).unwrap_err();
        assert!(matches!(error, SourceDecodeError::Unsupported(_)));
        assert_eq!(bytes, utf7);
    }
}
