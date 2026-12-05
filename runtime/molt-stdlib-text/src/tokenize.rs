//! Pure tokenize and source-encoding algorithms for runtime stdlib support.
//!
//! Molt object allocation stays in `molt-runtime`; this module owns the
//! deterministic byte/string scanning and PEP-263-style encoding-cookie logic.

use crate::charmap_codecs_generated::{
    decode_single_byte_charmap_with_errors, single_byte_charmap,
};
use crate::codec_registry::{EncodingKind, normalize_encoding};
use crate::token_metadata_generated::TokenConstant;
use memchr::{memchr, memmem};

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct TokenRecord {
    pub kind: TokenConstant,
    pub text: String,
    pub start: (i64, i64),
    pub end: (i64, i64),
    pub line_index: usize,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct TokenScan {
    pub lines: Vec<String>,
    pub tokens: Vec<TokenRecord>,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct EncodingDetection {
    pub encoding: String,
    pub bom_found: bool,
}

#[inline]
fn is_name_start(ch: u8) -> bool {
    ch == b'_' || ch.is_ascii_alphabetic()
}

#[inline]
fn is_name_char(ch: u8) -> bool {
    is_name_start(ch) || ch.is_ascii_digit()
}

#[inline]
fn push_token(
    tokens: &mut Vec<TokenRecord>,
    kind: TokenConstant,
    text: impl Into<String>,
    start: (i64, i64),
    end: (i64, i64),
    line_index: usize,
) {
    tokens.push(TokenRecord {
        kind,
        text: text.into(),
        start,
        end,
        line_index,
    });
}

pub fn scan_tokens(source: &str) -> TokenScan {
    let mut lines = Vec::new();
    let mut tokens = Vec::new();
    let source_bytes = source.as_bytes();
    let mut line_no: i64 = 1;

    if !source_bytes.is_empty() {
        let mut start = 0usize;
        while start < source_bytes.len() {
            let line_end = memchr(b'\n', &source_bytes[start..])
                .map(|rel| start + rel + 1)
                .unwrap_or(source_bytes.len());
            let line = &source[start..line_end];
            let line_index = lines.len();
            lines.push(line.to_string());
            let line_bytes = line.as_bytes();
            let line_len = line_bytes.len();

            let trimmed_start = line_bytes.iter().position(|&b| b != b' ' && b != b'\t');
            if let Some(ts) = trimmed_start
                && line_bytes[ts] == b'#'
            {
                let comment = line.trim();
                push_token(
                    &mut tokens,
                    TokenConstant::Comment,
                    comment,
                    (line_no, 0),
                    (line_no, comment.len() as i64),
                    line_index,
                );
                if line.ends_with('\n') {
                    push_token(
                        &mut tokens,
                        TokenConstant::Nl,
                        "\n",
                        (line_no, (line_len - 1) as i64),
                        (line_no, line_len as i64),
                        line_index,
                    );
                }
                line_no += 1;
                start = line_end;
                continue;
            }

            let mut col: usize = 0;
            while col < line_len {
                let ch = line_bytes[col];
                if ch == b' ' || ch == b'\t' || ch == b'\r' || ch == b'\n' {
                    col += 1;
                    continue;
                }
                if ch == b'#' {
                    let comment = line[col..].trim_end_matches(['\r', '\n']);
                    push_token(
                        &mut tokens,
                        TokenConstant::Comment,
                        comment,
                        (line_no, col as i64),
                        (line_no, (col + comment.len()) as i64),
                        line_index,
                    );
                    break;
                }
                if is_name_start(ch) {
                    let start_col = col;
                    col += 1;
                    while col < line_len && is_name_char(line_bytes[col]) {
                        col += 1;
                    }
                    push_token(
                        &mut tokens,
                        TokenConstant::Name,
                        &line[start_col..col],
                        (line_no, start_col as i64),
                        (line_no, col as i64),
                        line_index,
                    );
                    continue;
                }
                if ch.is_ascii_digit() {
                    let start_col = col;
                    col += 1;
                    while col < line_len && line_bytes[col].is_ascii_digit() {
                        col += 1;
                    }
                    push_token(
                        &mut tokens,
                        TokenConstant::Number,
                        &line[start_col..col],
                        (line_no, start_col as i64),
                        (line_no, col as i64),
                        line_index,
                    );
                    continue;
                }
                push_token(
                    &mut tokens,
                    TokenConstant::Op,
                    &line[col..col + 1],
                    (line_no, col as i64),
                    (line_no, (col + 1) as i64),
                    line_index,
                );
                col += 1;
            }

            if line.ends_with('\n') {
                let stripped = line.trim();
                let has_content = !stripped.is_empty() && !stripped.starts_with('#');
                let kind = if has_content {
                    TokenConstant::Newline
                } else {
                    TokenConstant::Nl
                };
                push_token(
                    &mut tokens,
                    kind,
                    "\n",
                    (line_no, (line_len - 1) as i64),
                    (line_no, line_len as i64),
                    line_index,
                );
            }
            line_no += 1;
            if line_end == source_bytes.len() {
                break;
            }
            start = line_end;
        }
    }

    let end_line_index = lines.len();
    lines.push(String::new());
    push_token(
        &mut tokens,
        TokenConstant::Endmarker,
        "",
        (line_no, 0),
        (line_no, 0),
        end_line_index,
    );

    TokenScan { lines, tokens }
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

/// Decode an admitted source buffer using the CPython-style source cookie
/// and the same codec registry as text I/O. Errors preserve the original bytes
/// for diagnostics. The bool records whether the text matches those bytes.
pub fn decode_source(contents: &mut Vec<u8>) -> std::io::Result<(String, bool)> {
    use std::io::{Error, ErrorKind};

    let invalid = |message| Error::new(ErrorKind::InvalidData, message);
    let unsupported = |name| {
        Error::new(
            ErrorKind::Unsupported,
            format!("unsupported source encoding {name}"),
        )
    };
    let bom = contents.starts_with(UTF8_BOM);
    let mut lines =
        contents[usize::from(bom) * UTF8_BOM.len()..].split_inclusive(|&byte| byte == b'\n');
    let cookie = source_encoding_cookie(
        lines.next().unwrap_or_default(),
        lines.next().unwrap_or_default(),
    )
    .map(canonical_cookie);
    if bom && cookie.is_some_and(|encoding| encoding != "utf-8") {
        return Err(invalid(
            "UTF-8 BOM conflicts with the source encoding declaration".to_owned(),
        ));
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
                let cause = invalid(error.utf8_error().to_string());
                *contents = error.into_bytes();
                return Err(cause);
            }
        }
    } else {
        match encoding {
            EncodingKind::Ascii => return Err(invalid("source is not ASCII".to_owned())),
            EncodingKind::Latin1 => {
                return Ok((contents.iter().copied().map(char::from).collect(), false));
            }
            kind if single_byte_charmap(kind).is_some() => {
                let decoded = decode_single_byte_charmap_with_errors(contents, kind, "strict")
                    .map_err(|error| {
                        invalid(format!(
                            "cannot decode source as {}: {error:?}",
                            kind.name()
                        ))
                    })?;
                String::from_utf8(decoded).map_err(|error| invalid(error.to_string()))?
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

    type ObservedToken<'a> = (i64, &'a str, (i64, i64), (i64, i64), &'a str);

    #[test]
    fn scan_tokens_matches_runtime_tuple_contract() {
        let scan = scan_tokens("name = 42 # hi\n# full\n");
        let observed: Vec<ObservedToken<'_>> = scan
            .tokens
            .iter()
            .map(|token| {
                (
                    crate::token_metadata_generated::token_table(3, 12)
                        .unwrap()
                        .number(token.kind)
                        .unwrap(),
                    token.text.as_str(),
                    token.start,
                    token.end,
                    scan.lines[token.line_index].as_str(),
                )
            })
            .collect();
        assert_eq!(
            observed,
            [
                (1, "name", (1, 0), (1, 4), "name = 42 # hi\n"),
                (55, "=", (1, 5), (1, 6), "name = 42 # hi\n"),
                (2, "42", (1, 7), (1, 9), "name = 42 # hi\n"),
                (64, "# hi", (1, 10), (1, 14), "name = 42 # hi\n"),
                (4, "\n", (1, 14), (1, 15), "name = 42 # hi\n"),
                (64, "# full", (2, 0), (2, 6), "# full\n"),
                (65, "\n", (2, 6), (2, 7), "# full\n"),
                (0, "", (3, 0), (3, 0), ""),
            ]
        );
    }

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
        assert_eq!(error.kind(), std::io::ErrorKind::Unsupported);
        assert_eq!(bytes, utf7);
    }
}
