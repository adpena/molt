//! Every expected value was printed by CPython 3.12.16 or 3.15.2.
use super::*;

/// The lines of a text. A warning is recorded, or refused as an error.
struct Text<'a> {
    lines: std::str::SplitInclusive<'a, char>,
    warnings: Vec<(i64, String)>,
    refuse: bool,
}
impl Host for Text<'_> {
    type Error = std::convert::Infallible;
    fn line(&mut self, buffer: &mut Vec<u8>) -> Result<(), Self::Error> {
        buffer.extend_from_slice(self.lines.next().unwrap_or_default().as_bytes());
        Ok(())
    }
    fn warn(&mut self, line: i64, message: &str) -> Result<bool, Self::Error> {
        self.warnings.push((line, message.to_owned()));
        Ok(!self.refuse)
    }
}

/// A token: its kind, its text, and the line and column of its two ends.
type RowOf<T> = (Kind, T, (i64, i64), (i64, i64));
type Row = RowOf<String>;
type Failure = Fault<std::convert::Infallible>;

fn read(minor: i64, source: &str, extra: bool, host: &mut Text<'_>) -> Result<Vec<Row>, Failure> {
    let mut lexer = Lexer::new((3, minor), extra).expect("supported version");
    let mut rows = Vec::new();
    loop {
        match lexer.next(host)? {
            Item::Token(token) => {
                rows.push((token.kind, token.text.to_owned(), token.start, token.end));
            }
            Item::End | Item::Blank => return Ok(rows),
        }
        assert!(rows.len() < 100, "no end: {source:?}");
    }
}
fn host(source: &str) -> Text<'_> {
    Text {
        lines: source.split_inclusive('\n'),
        warnings: Vec::new(),
        refuse: false,
    }
}
fn tokens(minor: i64, source: &str, extra: bool) -> Vec<Row> {
    read(minor, source, extra, &mut host(source)).expect(source)
}
fn fault(minor: i64, source: &str) -> SyntaxFault {
    match read(minor, source, false, &mut host(source)) {
        Err(Fault::Syntax(fault)) => *fault,
        other => panic!("{source:?}: {other:?}"),
    }
}
#[track_caller]
fn expect(rows: &[Row], expected: &[RowOf<&str>]) {
    let rows: Vec<_> = rows
        .iter()
        .map(|(kind, text, start, end)| (*kind, text.as_str(), *start, *end))
        .collect();
    assert_eq!(rows, expected);
}

// The name is older than the lexer: `scan_tokens` is gone. The test checks
// comments and line ends against CPython's tokens.
#[test]
fn scan_tokens_matches_runtime_tuple_contract() {
    let source = "x = 1 # hi\n# full\n";
    for minor in 12..=15 {
        expect(
            &tokens(minor, source, true),
            &[
                (Kind::Name, "x", (1, 0), (1, 1)),
                (Kind::Op, "=", (1, 2), (1, 3)),
                (Kind::Number, "1", (1, 4), (1, 5)),
                (Kind::Comment, "# hi", (1, 6), (1, 10)),
                (Kind::Newline, "\n", (1, 10), (1, 11)),
                (Kind::Comment, "# full", (2, 0), (2, 6)),
                (Kind::Nl, "\n", (2, 6), (2, 7)),
                (Kind::Endmarker, "", (3, 0), (3, 0)),
            ],
        );
        expect(
            &tokens(minor, source, false),
            &[
                (Kind::Name, "x", (1, 0), (1, 1)),
                (Kind::Equal, "=", (1, 2), (1, 3)),
                (Kind::Number, "1", (1, 4), (1, 5)),
                (Kind::Newline, "# hi", (1, 6), (1, 10)),
                (Kind::Endmarker, "", (2, -1), (2, -1)),
            ],
        );
    }
}

#[test]
fn lines_blocks_and_strings_match_cpython() {
    expect(
        &tokens(15, "if a:\r\n\tb\n  \nc", true),
        &[
            (Kind::Name, "if", (1, 0), (1, 2)),
            (Kind::Name, "a", (1, 3), (1, 4)),
            (Kind::Op, ":", (1, 4), (1, 5)),
            (Kind::Newline, "\r\n", (1, 5), (1, 7)),
            (Kind::Indent, "\t", (2, 0), (2, 1)),
            (Kind::Name, "b", (2, 1), (2, 2)),
            (Kind::Newline, "\n", (2, 2), (2, 3)),
            (Kind::Nl, "\n", (3, 2), (3, 3)),
            (Kind::Dedent, "", (4, 0), (4, 0)),
            (Kind::Name, "c", (4, 0), (4, 1)),
            (Kind::Newline, "", (4, 1), (4, 2)),
            (Kind::Endmarker, "", (5, 0), (5, 0)),
        ],
    );
    expect(
        &tokens(
            15,
            "\u{e9} = f'a{{{\u{e9}!r:>{w}}\\\n}}' '''\n\u{e9}'''\n",
            true,
        ),
        &[
            (Kind::Name, "\u{e9}", (1, 0), (1, 1)),
            (Kind::Op, "=", (1, 2), (1, 3)),
            (Kind::FstringStart, "f'", (1, 4), (1, 6)),
            (Kind::FstringMiddle, "a{", (1, 6), (1, 8)),
            (Kind::Op, "{", (1, 9), (1, 10)),
            (Kind::Name, "\u{e9}", (1, 10), (1, 11)),
            (Kind::Op, "!", (1, 11), (1, 12)),
            (Kind::Name, "r", (1, 12), (1, 13)),
            (Kind::Op, ":", (1, 13), (1, 14)),
            (Kind::FstringMiddle, ">", (1, 14), (1, 15)),
            (Kind::Op, "{", (1, 15), (1, 16)),
            (Kind::Name, "w", (1, 16), (1, 17)),
            (Kind::Op, "}", (1, 17), (1, 18)),
            (Kind::FstringMiddle, "", (1, 18), (1, 18)),
            (Kind::Op, "}", (1, 18), (1, 19)),
            (Kind::FstringMiddle, "\\\n}", (1, 19), (2, 1)),
            (Kind::FstringEnd, "'", (2, 2), (2, 3)),
            (Kind::String, "'''\n\u{e9}'''", (2, 4), (3, 4)),
            (Kind::Newline, "\n", (3, 4), (3, 5)),
            (Kind::Endmarker, "", (4, 0), (4, 0)),
        ],
    );
}

#[test]
fn a_brace_after_a_nested_field_closes_the_outer_field() {
    for (minor, letter, middle, end) in [
        (12, 'f', Kind::FstringMiddle, Kind::FstringEnd),
        (15, 'f', Kind::FstringMiddle, Kind::FstringEnd),
        (15, 't', Kind::TstringMiddle, Kind::TstringEnd),
    ] {
        let rows = tokens(minor, &format!("{letter}\"{{x:{{y}}}}}}}}\"\n"), true);
        expect(
            &rows[6..11],
            &[
                (Kind::Op, "}", (1, 7), (1, 8)),
                (middle, "", (1, 8), (1, 8)),
                (Kind::Op, "}", (1, 8), (1, 9)),
                (middle, "}", (1, 9), (1, 10)),
                (end, "\"", (1, 11), (1, 12)),
            ],
        );
    }
}

#[test]
fn a_bracket_is_compared_with_the_open_one_before_the_field_is() {
    // The inner string ends inside its field and leaves a brace open.
    let source = "f'''{[f\"{x:\"]]}'''\n";
    for minor in 12..=15 {
        let mut text = host(source);
        let mut lexer = Lexer::new((3, minor), true).expect("supported version");
        let mut ends = Vec::new();
        let fault = loop {
            match lexer.next(&mut text) {
                Ok(Item::Token(token)) => ends.push((token.text.to_owned(), token.end)),
                Err(Fault::Syntax(fault)) => break *fault,
                other => panic!("3.{minor}: {other:?}"),
            }
        };
        let closed = [("]".to_owned(), (1, 13)), ("]".to_owned(), (1, 14))];
        assert_eq!(ends[ends.len() - 2..], closed, "3.{minor}");
        assert_eq!(fault.message, "f-string: single '}' is not allowed");
        assert_eq!((fault.line, fault.column), (1, 15));
    }
    for (minor, source, message) in [
        (
            15,
            "f'''{[f\"{x:\"})}'''\n",
            "closing parenthesis ')' does not match opening parenthesis '['",
        ),
        (
            12,
            "f'''{[f\"{x:\"})}'''\n",
            "closing parenthesis ')' does not match opening parenthesis '['",
        ),
    ] {
        assert_eq!(fault(minor, source).message, message, "3.{minor}");
    }
}

#[test]
fn versions_differ_where_cpython_differs() {
    let kinds = |minor, source| -> Vec<Kind> {
        tokens(minor, source, false)
            .into_iter()
            .map(|row| row.0)
            .collect()
    };
    let end = [Kind::Newline, Kind::Endmarker];
    let with_end = |kinds: &[Kind]| [kinds, &end].concat();
    assert_eq!(
        kinds(12, "a <> b\n"),
        with_end(&[Kind::Name, Kind::Notequal, Kind::Name])
    );
    assert_eq!(
        kinds(13, "a <> b\n"),
        with_end(&[Kind::Name, Kind::Less, Kind::Greater, Kind::Name])
    );
    assert_eq!(kinds(12, "async\n"), with_end(&[Kind::Async]));
    assert_eq!(kinds(13, "async\n"), with_end(&[Kind::Name]));
    assert_eq!(
        kinds(13, "bruf'x'\n"),
        with_end(&[Kind::Name, Kind::String])
    );
    assert_eq!(kinds(13, "t'{x}'\n"), with_end(&[Kind::Name, Kind::String]));
    assert_eq!(
        kinds(14, "t'{x}'\n"),
        with_end(&[
            Kind::TstringStart,
            Kind::Lbrace,
            Kind::Name,
            Kind::Rbrace,
            Kind::TstringEnd
        ])
    );
}

#[test]
fn faults_carry_the_text_and_place_of_cpython() {
    use SyntaxKind::{Indentation, Syntax, Tab};
    for (minor, source, kind, message, line, column, text, end) in [
        (
            12,
            "'a\\'\n",
            Syntax,
            "unterminated string literal (detected at line 1)",
            1,
            1,
            "'a\\'",
            Some((1, 1)),
        ),
        (
            15,
            "'a\\'\n",
            Syntax,
            "unterminated string literal (detected at line 1); perhaps you escaped the end quote?",
            1,
            1,
            "'a\\'",
            Some((1, 1)),
        ),
        (
            15,
            "'''a\nb\n",
            Syntax,
            "unterminated triple-quoted string literal (detected at line 2)",
            1,
            1,
            "'''a",
            Some((1, 1)),
        ),
        (
            15,
            "f'{x)}'\n",
            Syntax,
            "f-string: unmatched ')'",
            1,
            5,
            "f'{x)}'",
            Some((1, 5)),
        ),
        (
            15,
            "(\n]\n",
            Syntax,
            "closing parenthesis ']' does not match opening parenthesis '(' on line 1",
            2,
            1,
            "]",
            Some((2, 1)),
        ),
        (
            15,
            "01\n",
            Syntax,
            "leading zeros in decimal integer literals are not permitted; use an 0o prefix for \
             octal integers",
            1,
            1,
            "01",
            Some((1, 2)),
        ),
        (
            15,
            "a\u{20ac}\n",
            Syntax,
            "invalid character '\u{20ac}' (U+20AC)",
            1,
            2,
            "a\u{20ac}",
            Some((1, 2)),
        ),
        (
            15,
            "bu'x'\n",
            Syntax,
            "'u' and 'b' prefixes are incompatible",
            1,
            1,
            "bu'x'",
            Some((1, 3)),
        ),
        (
            12,
            "f'{a:b{c:d{e:f{g}}}}'\n",
            Syntax,
            "f-string: expressions nested too deeply",
            1,
            14,
            "f'{a:b{c:d{e:f{g}}}}'",
            Some((1, 14)),
        ),
        (
            14,
            "TfuRb'x'\n",
            Syntax,
            "'u' and 'b' prefixes are incompatible",
            1,
            1,
            "TfuRb'x'",
            Some((1, 6)),
        ),
        (
            15,
            "f'''{\n[f\"\\\n{x:\" \n'''\n",
            Syntax,
            "f-string: expecting '}' to close '{' on line 2",
            4,
            1,
            "'''",
            Some((4, 1)),
        ),
        (
            15,
            "f'''{\n[\nf\"{x:\"})\n'''\n",
            Syntax,
            "closing parenthesis ')' does not match opening parenthesis '[' on line 2",
            3,
            8,
            "f\"{x:\"})",
            Some((3, 8)),
        ),
        (
            15,
            "a\0\n",
            Syntax,
            "source code cannot contain null bytes",
            1,
            0,
            "a",
            Some((1, 0)),
        ),
        (
            15,
            "if a:\n  b\n c\n",
            Indentation,
            "unindent does not match any outer indentation level",
            3,
            3,
            " c",
            None,
        ),
        (
            15,
            "if a:\n\tb\n        c\n",
            Tab,
            "inconsistent use of tabs and spaces in indentation",
            3,
            10,
            "        c",
            None,
        ),
        (
            15,
            "a \\ b\n",
            Syntax,
            "unexpected character after line continuation character",
            1,
            6,
            "a \\ b",
            None,
        ),
    ] {
        let expected = SyntaxFault {
            kind,
            message: message.into(),
            line,
            column,
            text: text.to_owned(),
            end,
        };
        assert_eq!(fault(minor, source), expected, "3.{minor}: {source:?}");
    }
    assert_eq!(
        read(15, "(\n", false, &mut host("(\n")),
        Err(Fault::OpenAtEnd { line: 1, offset: 0 })
    );
}

#[test]
fn a_refused_warning_is_a_fault_at_its_last_character() {
    let source = "f'\\{x}'\n";
    let mut text = host(source);
    assert!(read(12, source, true, &mut text).is_ok());
    let message = "invalid escape sequence '\\{'";
    assert_eq!(text.warnings, [(1, message.to_owned())]);

    let mut text = host(source);
    text.refuse = true;
    let Err(Fault::Syntax(fault)) = read(12, source, true, &mut text) else {
        panic!("the filter makes the warning an error");
    };
    assert_eq!(fault.message, message);
    assert_eq!((fault.column, fault.end), (4, Some((1, 4))));

    let source = "1if x\n";
    let mut text = host(source);
    assert!(read(15, source, false, &mut text).is_ok());
    assert_eq!(text.warnings, [(1, "invalid decimal literal".to_owned())]);
}
