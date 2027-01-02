//! The lexer behind `_tokenize.TokenizerIter`.
//!
//! The rules come from the lexical grammar in the Python Language Reference
//! and from the observed tokens of CPython 3.12.16, 3.13.18, 3.14.10 and
//! 3.15.2. No CPython lexer text is copied. The lexer reads one physical line
//! at a time and keeps the lines of the token that it reads.

use crate::token_metadata_generated::{TokenConstant as Kind, TokenTable, token_table};
use molt_obj_model::unicode::UnicodeData;
pub use molt_python_codec::source_encoding::{
    EncodingDetection, SourceDecodeError, decode_source, detect_source_encoding,
};
use std::borrow::Cow;

const MAX_BLOCKS: usize = 100;
const MAX_BRACKETS: usize = 200;
const MAX_FORMATTED: usize = 149;
const MAX_FIELDS: i32 = 3;
const TAB: i64 = 8;

/// What the lexer asks of its caller.
pub trait Host {
    type Error;
    /// Append the next physical line in UTF-8. The input ends when nothing
    /// comes.
    fn line(&mut self, buffer: &mut Vec<u8>) -> Result<(), Self::Error>;
    /// Emit a `SyntaxWarning` for `line`. False: a filter makes it an error.
    fn warn(&mut self, line: i64, message: &str) -> Result<bool, Self::Error>;
}

/// The rules that differ between the supported Python versions.
#[derive(Clone, Copy, Debug)]
struct Rules {
    /// `<>` is one operator.
    diamond: bool,
    /// `async` and `await` have their own kinds.
    async_kinds: bool,
    /// A line with a null byte ends the open blocks before it raises.
    blocks_end_before_null: bool,
    /// The end of the line ends the format spec of a single-quoted string.
    line_ends_spec: bool,
    /// The columns of the leading-zeros error count bytes.
    zeros_count_bytes: bool,
    /// The unterminated-string error asks about an escaped quote.
    escaped_quote_hint: bool,
    /// Template strings exist, and prefixes that exclude each other raise.
    templates: bool,
    /// `)` and `]` cannot close a replacement field with extra tokens either.
    fields_close_with_brace: bool,
    /// The invalid-escape warning proposes a repair.
    escape_advice: bool,
    /// The missing-brace error names the line of the open brace.
    names_field_line: bool,
}

impl Rules {
    const fn for_minor(minor: i64) -> Self {
        Self {
            diamond: minor < 13,
            async_kinds: minor < 13,
            blocks_end_before_null: minor < 13,
            line_ends_spec: minor < 13,
            zeros_count_bytes: minor < 13,
            escaped_quote_hint: minor >= 13,
            templates: minor >= 14,
            fields_close_with_brace: minor >= 14,
            escape_advice: minor >= 14,
            names_field_line: minor >= 15,
        }
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum SyntaxKind {
    Syntax,
    Indentation,
    Tab,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct SyntaxFault {
    pub kind: SyntaxKind,
    pub message: Cow<'static, str>,
    pub line: i64,
    pub column: i64,
    pub text: String,
    /// The end line and column. A fault of the whole input has none.
    pub end: Option<(i64, i64)>,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub enum Fault<E> {
    Host(E),
    Syntax(Box<SyntaxFault>),
    /// The input ends inside brackets or after a continuation.
    OpenAtEnd {
        line: i64,
        offset: i64,
    },
    /// The input failed before, and no line is left to read.
    Unreadable,
    /// The token text is not UTF-8: a lone carriage return took the first byte
    /// of a character.
    Undecodable(Vec<u8>),
}

impl<E> From<SyntaxFault> for Fault<E> {
    fn from(fault: SyntaxFault) -> Self {
        Self::Syntax(Box::new(fault))
    }
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub enum Line<'a> {
    /// The empty text of a token after the last line.
    Empty,
    /// The line of the token before.
    Same,
    New(Cow<'a, str>),
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct Lexeme<'a> {
    pub kind: Kind,
    pub text: &'a str,
    pub start: (i64, i64),
    pub end: (i64, i64),
    pub line: Line<'a>,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub enum Item<'a> {
    Token(Lexeme<'a>),
    /// The iterator is past its end marker.
    End,
    /// The end marker of an input without a line, when no extra token is
    /// wanted: CPython has no line to give and stops without a value.
    Blank,
}

/// Why the lexer cannot go on. Each later call raises again.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum Stuck {
    Unknown,
    /// The same fault, but the rest of the text still gives tokens.
    UnknownInText,
    Whole(SyntaxKind, &'static str),
}

const UNKNOWN: &str = "unknown tokenization error";
const BAD_TABS: &str = "inconsistent use of tabs and spaces in indentation";

/// One open f-string or t-string.
#[derive(Clone, Debug)]
struct Formatted {
    template: bool,
    raw: bool,
    quote: u8,
    size: usize,
    /// The start of the string, its line and the start of that line.
    start: usize,
    line: i64,
    line_start: usize,
    /// The next token is text, not a part of an expression.
    text: bool,
    /// The text is a format spec.
    spec: bool,
    /// The open brackets, and how many of them open a replacement field,
    /// minus one.
    depth: i32,
    field: i32,
}

impl Formatted {
    const fn letter(&self) -> char {
        if self.template { 't' } else { 'f' }
    }
    const fn start_kind(&self) -> Kind {
        if self.template {
            Kind::TstringStart
        } else {
            Kind::FstringStart
        }
    }
    const fn middle_kind(&self) -> Kind {
        if self.template {
            Kind::TstringMiddle
        } else {
            Kind::FstringMiddle
        }
    }
    const fn end_kind(&self) -> Kind {
        if self.template {
            Kind::TstringEnd
        } else {
            Kind::FstringEnd
        }
    }
    const fn in_field(&self) -> bool {
        self.field >= 0 && self.depth - 1 == self.field
    }
}

/// A token as bytes of the buffer.
struct Raw {
    kind: Kind,
    span: Option<(usize, usize)>,
}

pub struct Lexer {
    table: &'static TokenTable,
    unicode: &'static UnicodeData,
    rules: Rules,
    /// Comments, blank lines and the exact text of line ends are tokens.
    extra: bool,

    buffer: Vec<u8>,
    position: usize,
    /// The start of the current physical line, and its number from 1.
    line_start: usize,
    line: i64,
    /// The input gave no newline for the current line.
    implicit_newline: bool,
    ended: bool,
    failed: bool,
    stuck: Option<Stuck>,

    start: Option<usize>,
    /// The first line of the current string, and its start.
    first_line: i64,
    first_line_start: usize,

    at_line_start: bool,
    /// The columns of the open blocks. A tab counts to the next multiple of 8
    /// in the first column and as 1 in the second.
    blocks: Vec<(i64, i64)>,
    /// The INDENT tokens to give, or the DEDENT tokens when negative.
    pending: i64,
    after_blocks: Option<Box<SyntaxFault>>,
    blank_comment: bool,

    /// The open brackets.
    brackets: Vec<u8>,
    /// The line of the last bracket at each depth, also when it is closed:
    /// CPython names such a line.
    bracket_lines: Vec<i64>,
    formatted: Vec<Formatted>,

    done: bool,
    last_line: i64,
    /// The bytes minus the characters of the current line up to the last token.
    wide: i64,
}

fn characters(text: &[u8]) -> usize {
    text.iter().filter(|&&byte| byte & 0xc0 != 0x80).count()
}
fn column(text: &[u8]) -> i64 {
    characters(text) as i64
}
const fn is_word(byte: u8) -> bool {
    byte >= 0x80 || byte == b'_' || byte.is_ascii_alphanumeric()
}
fn is_digit(byte: Option<u8>) -> bool {
    byte.is_some_and(|byte| byte.is_ascii_digit())
}

impl Lexer {
    /// None: the version has no admitted token table.
    pub fn new((major, minor): (i64, i64), extra: bool) -> Option<Self> {
        Some(Self {
            table: token_table(major, minor)?,
            unicode: UnicodeData::for_version((major, minor))?,
            rules: Rules::for_minor(minor),
            extra,
            buffer: Vec::new(),
            position: 0,
            line_start: 0,
            line: 0,
            implicit_newline: false,
            ended: false,
            failed: false,
            stuck: None,
            start: None,
            first_line: 0,
            first_line_start: 0,
            at_line_start: true,
            blocks: vec![(0, 0)],
            pending: 0,
            after_blocks: None,
            blank_comment: false,
            brackets: Vec::new(),
            bracket_lines: Vec::new(),
            formatted: Vec::new(),
            done: false,
            last_line: 0,
            wide: 0,
        })
    }

    pub fn table(&self) -> &'static TokenTable {
        self.table
    }

    /// The next token with its place in the source.
    pub fn next<H: Host>(&mut self, host: &mut H) -> Result<Item<'_>, Fault<H::Error>> {
        let Raw { kind, span } = Scan { lexer: self, host }.token()?;
        if self.done {
            return Ok(Item::End);
        }
        let (from, to) = span.unwrap_or((0, 0));
        if std::str::from_utf8(&self.buffer[from..to]).is_err() {
            return Err(Fault::Undecodable(self.buffer[from..to].to_vec()));
        }
        let literal = matches!(
            kind,
            Kind::String
                | Kind::FstringStart
                | Kind::FstringMiddle
                | Kind::FstringEnd
                | Kind::TstringStart
                | Kind::TstringMiddle
                | Kind::TstringEnd
        );
        let after_end = kind == Kind::Endmarker || (kind == Kind::Dedent && self.ended);
        let base = if literal {
            self.first_line_start
        } else {
            self.line_start
        };
        let mut line = Line::Same;
        let mut fresh = false;
        if after_end && self.extra {
            line = Line::Empty;
            fresh = true;
        } else if self.line != self.last_line {
            let mut end = self.buffer.len();
            if end < base {
                return Err(Fault::Unreadable);
            }
            if end > base && self.implicit_newline {
                end -= 1;
            }
            self.wide = 0;
            line = Line::New(String::from_utf8_lossy(&self.buffer[base..end]));
            fresh = true;
        } else if self.line == 0 {
            self.done = kind == Kind::Endmarker;
            return Ok(Item::Blank);
        }

        let mut start = (if literal { self.first_line } else { self.line }, -1);
        let mut end = (self.line, -1);
        self.last_line = start.0;
        if let Some((from, to)) = span {
            if from >= base {
                if fresh {
                    let before = characters(&self.buffer[base..from]);
                    self.wide = (from - base - before) as i64;
                }
                start.1 = (from - base) as i64 - self.wide;
            }
            if to >= self.line_start {
                let begin = if start.0 == end.0 {
                    from
                } else {
                    self.line_start
                };
                let width = characters(&self.buffer[begin..to]);
                self.wide += (to - begin - width) as i64;
                end.1 = width as i64 + if start.0 == end.0 { start.1 } else { 0 };
            }
        }
        let mut text = &self.buffer[from..to];
        if self.extra {
            if after_end {
                start = (end.0 + 1, 0);
                end = start;
            }
            if kind == Kind::Newline {
                if !self.implicit_newline {
                    text = if self.buffer[from] == b'\r' {
                        b"\r\n"
                    } else {
                        b"\n"
                    };
                }
                end.1 += 1;
            }
            if kind == Kind::Nl && self.implicit_newline {
                text = b"";
            }
        }
        self.done = kind == Kind::Endmarker;
        Ok(Item::Token(Lexeme {
            kind,
            text: std::str::from_utf8(text).unwrap_or_default(),
            start,
            end,
            line,
        }))
    }

    /// The text of the current line up to its end, for a fault.
    fn line_text(&self) -> String {
        let rest = self.buffer.get(self.line_start..).unwrap_or_default();
        let end = rest.iter().position(|byte| matches!(byte, b'\n' | 0));
        String::from_utf8_lossy(&rest[..end.unwrap_or(rest.len())]).into_owned()
    }
    fn column_of(&self, position: usize) -> i64 {
        self.buffer.get(self.line_start..position).map_or(0, column)
    }

    /// A fault of the whole input so far.
    fn whole<E>(&mut self, kind: SyntaxKind, message: &'static str) -> Fault<E> {
        self.position = self.buffer.len();
        self.whole_here(kind, message)
    }
    fn whole_here<E>(&mut self, kind: SyntaxKind, message: &'static str) -> Fault<E> {
        if message != UNKNOWN {
            self.stuck = Some(Stuck::Whole(kind, message));
        } else if self.stuck.is_none() {
            self.stuck = Some(Stuck::Unknown);
        }
        let Some((_, text)) = self.buffer.split_last() else {
            return Fault::Unreadable;
        };
        let before_null = text.iter().position(|&byte| byte == 0);
        SyntaxFault {
            kind,
            message: message.into(),
            line: self.line,
            column: column(&text[..before_null.unwrap_or(text.len())]) + 1,
            text: String::from_utf8_lossy(text).into_owned(),
            end: None,
        }
        .into()
    }
    fn unknown<E>(&mut self) -> Fault<E> {
        self.whole_here(SyntaxKind::Syntax, UNKNOWN)
    }

    /// A fault that ends at the last character read.
    fn error<E>(&mut self, message: impl Into<Cow<'static, str>>) -> Fault<E> {
        let here = self.column_of(self.position);
        self.error_at(message, (here, here))
    }
    fn error_at<E>(
        &mut self,
        message: impl Into<Cow<'static, str>>,
        (column, end): (i64, i64),
    ) -> Fault<E> {
        if self.stuck == Some(Stuck::Unknown) {
            return self.unknown();
        }
        self.stuck = Some(Stuck::Unknown);
        SyntaxFault {
            kind: SyntaxKind::Syntax,
            message: message.into(),
            line: self.line,
            column,
            text: self.line_text(),
            end: Some((self.line, end)),
        }
        .into()
    }

    /// The input ends where the statement cannot.
    fn open_at_end<E>(&mut self) -> Fault<E> {
        self.ended = true;
        self.stuck = None;
        self.position = self.buffer.len();
        Fault::OpenAtEnd {
            line: self.line,
            offset: self.buffer.len() as i64,
        }
    }

    /// Return to the first line of a string that does not end.
    fn rewind(&mut self, start: usize, line: i64, line_start: usize) {
        self.position = start + 1;
        self.line = line;
        self.line_start = line_start;
    }
    fn back(&mut self, byte: Option<u8>) {
        if byte.is_some() {
            self.position -= 1;
        }
    }
    fn give(&self, kind: Kind) -> Raw {
        let start = self.start.unwrap_or(self.position);
        Raw {
            kind,
            span: Some((start, self.position)),
        }
    }
    /// A token that has a place only when the caller wants extra tokens.
    fn mark(&self, kind: Kind, from: usize) -> Raw {
        Raw {
            kind,
            span: self.extra.then_some((from, self.position)),
        }
    }
}

struct Scan<'a, H> {
    lexer: &'a mut Lexer,
    host: &'a mut H,
}

type Step<H, T> = Result<T, Fault<<H as Host>::Error>>;

impl<H: Host> Scan<'_, H> {
    // Input.

    /// Read one more line. False at the end of the input.
    fn more(&mut self) -> Step<H, bool> {
        let lexer = &mut *self.lexer;
        if lexer.ended || lexer.stuck.is_some() {
            return Ok(false);
        }
        if lexer.start.is_none() && lexer.formatted.is_empty() {
            lexer.buffer.clear();
            lexer.position = 0;
            lexer.first_line_start = 0;
        }
        let begin = lexer.buffer.len();
        lexer.failed = true;
        self.host.line(&mut lexer.buffer).map_err(Fault::Host)?;
        lexer.failed = false;
        let Some(&last) = lexer.buffer[begin..].last() else {
            lexer.ended = true;
            return Ok(false);
        };
        lexer.implicit_newline = last != b'\n';
        if lexer.implicit_newline {
            lexer.buffer.push(b'\n');
        }
        lexer.line_start = begin;
        lexer.position = begin;
        lexer.line += 1;
        if lexer.buffer[begin..].contains(&0) {
            let fault = lexer.error("source code cannot contain null bytes");
            lexer.position = lexer.buffer.len();
            return Err(fault);
        }
        Ok(true)
    }
    fn next(&mut self) -> Step<H, Option<u8>> {
        if self.lexer.position == self.lexer.buffer.len() && !self.more()? {
            return Ok(None);
        }
        let byte = self.lexer.buffer[self.lexer.position];
        self.lexer.position += 1;
        Ok(Some(byte))
    }
    fn peek(&mut self) -> Step<H, Option<u8>> {
        let byte = self.next()?;
        self.lexer.back(byte);
        Ok(byte)
    }

    /// Emit a warning that ends at the last character read.
    fn warn(&mut self, warning: &str, error: impl Into<Cow<'static, str>>) -> Step<H, ()> {
        match self.host.warn(self.lexer.line, warning) {
            Ok(true) => Ok(()),
            Ok(false) => Err(self.lexer.error(error)),
            Err(error) => Err(Fault::Host(error)),
        }
    }

    // Lines.

    fn token(&mut self) -> Step<H, Raw> {
        if self.lexer.failed {
            return Err(Fault::Unreadable);
        }
        match self.lexer.formatted.last() {
            Some(string) if string.text => self.text(),
            _ => self.regular(),
        }
    }

    /// A token outside the text of an f-string or t-string.
    fn regular(&mut self) -> Step<H, Raw> {
        loop {
            self.lexer.start = None;
            let blank = std::mem::take(&mut self.lexer.at_line_start) && self.indentation()?;
            let lexer = &mut *self.lexer;
            if lexer.pending < 0 {
                lexer.pending += 1;
                return Ok(lexer.mark(Kind::Dedent, lexer.position));
            }
            if let Some(fault) = lexer.after_blocks.take() {
                return Err(Fault::Syntax(fault));
            }
            if lexer.pending > 0 {
                lexer.pending -= 1;
                return Ok(lexer.mark(Kind::Indent, lexer.line_start));
            }
            if let Some(token) = self.line_token(blank)? {
                return Ok(token);
            }
        }
    }

    /// Measure the indentation of a line and open or close blocks. True: the
    /// line is blank.
    fn indentation(&mut self) -> Step<H, bool> {
        let (mut wide, mut narrow) = (0, 0);
        // The indentation before the first continuation, when it is not zero.
        let mut joined = 0;
        let byte = loop {
            let byte = match self.next() {
                Err(Fault::Syntax(fault))
                    if self.lexer.rules.blocks_end_before_null
                        && self.lexer.blocks.len() > 1
                        && self.lexer.brackets.is_empty() =>
                {
                    self.lexer.after_blocks = Some(fault);
                    None
                }
                byte => byte?,
            };
            match byte {
                Some(b' ') => {
                    wide += 1;
                    narrow += 1;
                }
                Some(b'\t') => {
                    wide = (wide / TAB + 1) * TAB;
                    narrow += 1;
                }
                Some(0x0c) => (wide, narrow) = (0, 0),
                Some(b'\\') => {
                    if joined == 0 {
                        joined = wide;
                    }
                    self.continuation()?;
                }
                _ => break byte,
            }
        };
        let lexer = &mut *self.lexer;
        lexer.back(byte);
        if matches!(byte, Some(b'#' | b'\n' | b'\r')) {
            return Ok(true);
        }
        if !lexer.brackets.is_empty() {
            return Ok(false);
        }
        if byte.is_none() {
            lexer.pending = 1 - lexer.blocks.len() as i64;
            lexer.blocks.truncate(1);
            return Ok(false);
        }
        if joined != 0 {
            (wide, narrow) = (joined, joined);
        }
        let (top, narrow_top) = lexer.blocks[lexer.blocks.len() - 1];
        if wide == top {
            if narrow != narrow_top {
                return Err(lexer.whole(SyntaxKind::Tab, BAD_TABS));
            }
        } else if wide > top {
            if lexer.blocks.len() >= MAX_BLOCKS {
                return Err(lexer.whole(SyntaxKind::Indentation, "too many levels of indentation"));
            }
            if narrow <= narrow_top {
                return Err(lexer.whole(SyntaxKind::Tab, BAD_TABS));
            }
            lexer.pending += 1;
            lexer.blocks.push((wide, narrow));
        } else {
            while lexer.blocks.len() > 1 && wide < lexer.blocks[lexer.blocks.len() - 1].0 {
                lexer.pending -= 1;
                lexer.blocks.pop();
            }
            let (top, narrow_top) = lexer.blocks[lexer.blocks.len() - 1];
            if wide != top {
                return Err(lexer.whole(
                    SyntaxKind::Indentation,
                    "unindent does not match any outer indentation level",
                ));
            }
            if narrow != narrow_top {
                return Err(lexer.whole(SyntaxKind::Tab, BAD_TABS));
            }
        }
        Ok(false)
    }

    /// The rest of a backslash that joins two lines.
    fn continuation(&mut self) -> Step<H, ()> {
        let mut byte = self.next()?;
        if byte == Some(b'\r') {
            byte = self.next()?;
            if byte != Some(b'\n') {
                self.lexer.back(byte);
                byte = Some(b'\r');
            }
        }
        if byte != Some(b'\n') {
            return Err(self.lexer.whole_here(
                SyntaxKind::Syntax,
                "unexpected character after line continuation character",
            ));
        }
        if self.peek()?.is_none() {
            return Err(self.lexer.open_at_end());
        }
        Ok(())
    }

    /// A token of the current logical line. None: the line gives no more.
    fn line_token(&mut self, mut blank: bool) -> Step<H, Option<Raw>> {
        let (byte, joined) = loop {
            self.lexer.start = None;
            let mut byte = self.next()?;
            while matches!(byte, Some(b' ' | b'\t' | 0x0c)) {
                byte = self.next()?;
            }
            self.lexer.start = Some(self.lexer.position - usize::from(byte.is_some()));
            if byte == Some(b'#') {
                while !matches!(byte, None | Some(b'\n' | b'\r')) {
                    byte = self.next()?;
                }
                if self.lexer.extra {
                    self.lexer.back(byte);
                    self.lexer.blank_comment = blank;
                    return Ok(Some(self.lexer.give(Kind::Comment)));
                }
            }
            // A lone carriage return joins the character after it.
            let joined = byte == Some(b'\r');
            if joined {
                byte = self.next()?;
            }
            let Some(byte) = byte else {
                return self.end().map(Some);
            };
            match byte {
                b'\n' => {
                    let lexer = &mut *self.lexer;
                    lexer.at_line_start = true;
                    blank |= std::mem::take(&mut lexer.blank_comment);
                    if blank || !lexer.brackets.is_empty() {
                        return Ok(lexer.extra.then(|| lexer.give(Kind::Nl)));
                    }
                    let mut token = lexer.give(Kind::Newline);
                    token.span = token.span.map(|(from, to)| (from, to - 1));
                    return Ok(Some(token));
                }
                b'\\' => self.continuation()?,
                _ => break (byte, joined),
            }
        };
        if !joined && is_word(byte) && !byte.is_ascii_digit() {
            return self.word().map(Some);
        }
        if byte == b'.' {
            let next = self.next()?;
            if is_digit(next) {
                return self.fraction().map(Some);
            }
            self.lexer.back(next);
        }
        match byte {
            b'0'..=b'9' => self.number(byte),
            b'\'' | b'"' => self.string(byte, &[]),
            _ => self.operator(byte),
        }
        .map(Some)
    }

    fn end(&mut self) -> Step<H, Raw> {
        let lexer = &mut *self.lexer;
        match lexer.stuck {
            Some(Stuck::Whole(kind, message)) => Err(lexer.whole(kind, message)),
            Some(_) => Err(lexer.whole(SyntaxKind::Syntax, UNKNOWN)),
            None if !lexer.brackets.is_empty() => Err(lexer.open_at_end()),
            None => Ok(lexer.mark(Kind::Endmarker, lexer.position)),
        }
    }

    // Words.

    fn word(&mut self) -> Step<H, Raw> {
        let mut byte = self.next()?;
        while byte.is_some_and(is_word) {
            byte = self.next()?;
        }
        let start = self.lexer.start.unwrap_or_default();
        if let Some(quote @ (b'\'' | b'"')) = byte {
            let end = self.lexer.position - 1;
            let letters = self.lexer.buffer[start..end].to_ascii_lowercase();
            match self.prefix(&letters) {
                Prefix::String => return self.string(quote, &letters),
                Prefix::Clash(left, right) if self.lexer.rules.templates => {
                    let columns = (
                        self.lexer.column_of(start) + 1,
                        self.lexer.column_of(end) + 1,
                    );
                    return Err(self.lexer.error_at(
                        format!("'{left}' and '{right}' prefixes are incompatible"),
                        columns,
                    ));
                }
                _ => {}
            }
        }
        self.lexer.back(byte);
        if !self.lexer.extra {
            let text = &self.lexer.buffer[start..self.lexer.position];
            if !text.is_ascii() {
                self.check_identifier(start)?;
            } else if self.lexer.rules.async_kinds {
                match text {
                    b"async" => return Ok(self.lexer.give(Kind::Async)),
                    b"await" => return Ok(self.lexer.give(Kind::Await)),
                    _ => {}
                }
            }
        }
        Ok(self.lexer.give(Kind::Name))
    }

    fn prefix(&self, letters: &[u8]) -> Prefix {
        let known: &[u8] = if self.lexer.rules.templates {
            b"bruft"
        } else {
            b"bruf"
        };
        let distinct = |index: usize| !letters[..index].contains(&letters[index]);
        if !(0..letters.len()).all(|index| known.contains(&letters[index]) && distinct(index)) {
            return Prefix::Name;
        }
        ["ub", "ur", "uf", "ut", "bf", "bt", "ft"]
            .iter()
            .find(|pair| pair.bytes().all(|letter| letters.contains(&letter)))
            .map_or(Prefix::String, |pair| {
                let pair = pair.as_bytes();
                Prefix::Clash(char::from(pair[0]), char::from(pair[1]))
            })
    }

    fn check_identifier(&mut self, start: usize) -> Step<H, ()> {
        let lexer = &mut *self.lexer;
        let text = String::from_utf8_lossy(&lexer.buffer[start..lexer.position]);
        let unicode = lexer.unicode;
        let wrong = text.char_indices().find(|&(index, character)| {
            let code = u32::from(character);
            !if index == 0 {
                unicode.is_identifier_start(code)
            } else {
                unicode.is_identifier_continue(code)
            }
        });
        let Some((index, character)) = wrong else {
            return Ok(());
        };
        let code = u32::from(character);
        let message = if unicode.is_printable(code) {
            format!("invalid character '{character}' (U+{code:04X})")
        } else {
            format!("invalid non-printable character U+{code:04X}")
        };
        lexer.position = start + index + character.len_utf8();
        Err(lexer.error(message))
    }

    // Numbers. `first` is the first byte after the part that a method read.

    fn number(&mut self, first: u8) -> Step<H, Raw> {
        if first != b'0' {
            let byte = self.digits()?;
            return self.after_integer(byte);
        }
        let mut byte = self.next()?;
        match byte {
            Some(b'x' | b'X') => return self.radix("hexadecimal", 16),
            Some(b'o' | b'O') => return self.radix("octal", 8),
            Some(b'b' | b'B') => return self.radix("binary", 2),
            _ => {}
        }
        loop {
            if byte == Some(b'_') {
                byte = self.next()?;
                if !is_digit(byte) {
                    return Err(self.invalid(byte, "decimal"));
                }
            }
            if byte != Some(b'0') {
                break;
            }
            byte = self.next()?;
        }
        let zeros = self.lexer.position - usize::from(byte.is_some());
        let leading = is_digit(byte);
        if leading {
            byte = self.digits()?;
        }
        if !leading || matches!(byte, Some(b'.' | b'e' | b'E' | b'j' | b'J')) {
            return self.after_integer(byte);
        }
        self.lexer.back(byte);
        if self.lexer.extra {
            return Ok(self.lexer.give(Kind::Number));
        }
        let lexer = &mut *self.lexer;
        let start = lexer.start.unwrap_or_default();
        let columns = [start, zeros].map(|position| {
            1 + if lexer.rules.zeros_count_bytes {
                position as i64 - lexer.line_start as i64
            } else {
                lexer.column_of(position)
            }
        });
        Err(lexer.error_at(
            "leading zeros in decimal integer literals are not permitted; use an 0o prefix for \
             octal integers",
            (columns[0], columns[1]),
        ))
    }
    fn invalid(&mut self, byte: Option<u8>, name: &str) -> Fault<H::Error> {
        self.lexer.back(byte);
        self.lexer.error(format!("invalid {name} literal"))
    }
    /// The rest of a run of decimal digits, and the first byte after it.
    fn digits(&mut self) -> Step<H, Option<u8>> {
        loop {
            let mut byte = self.next()?;
            while is_digit(byte) {
                byte = self.next()?;
            }
            if byte != Some(b'_') {
                return Ok(byte);
            }
            byte = self.next()?;
            if !is_digit(byte) {
                return Err(self.invalid(byte, "decimal"));
            }
        }
    }
    fn radix(&mut self, name: &'static str, base: u32) -> Step<H, Raw> {
        let accepts = |byte: Option<u8>| byte.is_some_and(|byte| char::from(byte).is_digit(base));
        let mut byte = self.next()?;
        loop {
            if byte == Some(b'_') {
                byte = self.next()?;
            }
            if !accepts(byte) {
                self.refuse_digit(byte, name)?;
                return Err(self.invalid(byte, name));
            }
            while accepts(byte) {
                byte = self.next()?;
            }
            if byte != Some(b'_') {
                break;
            }
        }
        self.refuse_digit(byte, name)?;
        self.end_number(byte, name)
    }
    fn refuse_digit(&mut self, byte: Option<u8>, name: &str) -> Step<H, ()> {
        match byte {
            Some(byte @ b'0'..=b'9') => {
                let digit = char::from(byte);
                Err(self
                    .lexer
                    .error(format!("invalid digit '{digit}' in {name} literal")))
            }
            _ => Ok(()),
        }
    }
    fn after_integer(&mut self, byte: Option<u8>) -> Step<H, Raw> {
        if byte != Some(b'.') {
            return self.after_digits(byte);
        }
        let byte = self.next()?;
        if is_digit(byte) {
            return self.fraction();
        }
        self.after_digits(byte)
    }
    fn fraction(&mut self) -> Step<H, Raw> {
        let byte = self.digits()?;
        self.after_digits(byte)
    }
    fn after_digits(&mut self, byte: Option<u8>) -> Step<H, Raw> {
        match byte {
            Some(b'e' | b'E') => self.exponent(byte),
            Some(b'j' | b'J') => self.imaginary(),
            _ => self.end_number(byte, "decimal"),
        }
    }
    fn exponent(&mut self, letter: Option<u8>) -> Step<H, Raw> {
        let mut byte = self.next()?;
        if matches!(byte, Some(b'+' | b'-')) {
            byte = self.next()?;
            if !is_digit(byte) {
                return Err(self.invalid(byte, "decimal"));
            }
        } else if !is_digit(byte) {
            self.lexer.back(byte);
            return self.end_number(letter, "decimal");
        }
        match self.digits()? {
            Some(b'j' | b'J') => self.imaginary(),
            byte => self.end_number(byte, "decimal"),
        }
    }
    fn imaginary(&mut self) -> Step<H, Raw> {
        let byte = self.next()?;
        self.end_number(byte, "imaginary")
    }
    /// A keyword may follow a number directly. Another word may not.
    fn end_number(&mut self, byte: Option<u8>, name: &'static str) -> Step<H, Raw> {
        self.lexer.back(byte);
        if !self.lexer.extra
            && let Some(byte) = byte
        {
            let rest = &self.lexer.buffer[self.lexer.position..];
            let length = rest.iter().position(|&byte| !is_word(byte));
            let word = &rest[..length.unwrap_or(rest.len())];
            let keyword = matches!(word, b"and" | b"else" | b"for" | b"not" | b"or")
                || [b"if", b"in", b"is"]
                    .iter()
                    .any(|start| word.starts_with(*start));
            if keyword {
                let message = format!("invalid {name} literal");
                self.warn(&message, message.clone())?;
            } else if byte.is_ascii() && is_word(byte) {
                return Err(self.lexer.error(format!("invalid {name} literal")));
            }
        }
        Ok(self.lexer.give(Kind::Number))
    }

    // Strings.

    fn string(&mut self, quote: u8, prefix: &[u8]) -> Step<H, Raw> {
        let lexer = &mut *self.lexer;
        lexer.first_line = lexer.line;
        lexer.first_line_start = lexer.line_start;
        let template = prefix.contains(&b't');
        let formatted = template || prefix.contains(&b'f');
        let mut size = 1;
        if self.peek()? == Some(quote) {
            self.next()?;
            if self.peek()? == Some(quote) {
                self.next()?;
                size = 3;
            } else if formatted {
                self.lexer.position -= 1;
            } else {
                return Ok(self.lexer.give(Kind::String));
            }
        }
        if formatted {
            let lexer = &mut *self.lexer;
            if lexer.formatted.len() >= MAX_FORMATTED {
                return Err(lexer.error(if lexer.rules.templates {
                    "too many nested f-strings or t-strings"
                } else {
                    "too many nested f-strings"
                }));
            }
            let string = Formatted {
                template,
                raw: prefix.contains(&b'r'),
                quote,
                size,
                start: lexer.start.unwrap_or_default(),
                line: lexer.first_line,
                line_start: lexer.first_line_start,
                text: true,
                spec: false,
                depth: 0,
                field: -1,
            };
            let token = lexer.give(string.start_kind());
            lexer.formatted.push(string);
            return Ok(token);
        }
        let mut quotes = 0;
        let mut escaped_quote = false;
        while quotes != size {
            let byte = self.next()?;
            if self.lexer.stuck == Some(Stuck::Unknown) {
                return Err(self.lexer.unknown());
            }
            if byte.is_none() || (size == 1 && byte == Some(b'\n')) {
                return Err(self.unterminated(quote, size, byte.is_none(), escaped_quote));
            }
            if byte == Some(quote) {
                quotes += 1;
                continue;
            }
            quotes = 0;
            if byte == Some(b'\\') {
                let byte = self.next()?;
                escaped_quote |= byte == Some(quote);
                if byte == Some(b'\r') {
                    self.next()?;
                }
            }
        }
        Ok(self.lexer.give(Kind::String))
    }

    fn unterminated(
        &mut self,
        quote: u8,
        size: usize,
        at_end: bool,
        escaped_quote: bool,
    ) -> Fault<H::Error> {
        let lexer = &mut *self.lexer;
        let last = lexer.line;
        lexer.rewind(
            lexer.start.unwrap_or_default(),
            lexer.first_line,
            lexer.first_line_start,
        );
        // The quote can be the end of the string around the expression.
        if let Some(outer) = lexer.formatted.last()
            && outer.quote == quote
            && outer.size == size
        {
            // The count goes back over every open bracket, also over one that
            // an ended string left open.
            let place = usize::try_from(outer.depth - outer.field)
                .ok()
                .and_then(|back| lexer.brackets.len().checked_sub(back))
                .and_then(|index| lexer.bracket_lines.get(index).copied())
                .filter(|&line| lexer.rules.names_field_line && line != lexer.line)
                .map_or(String::new(), |line| {
                    format!(" to close '{{' on line {line}")
                });
            let letter = outer.letter();
            return lexer.error(format!("{letter}-string: expecting '}}'{place}"));
        }
        let fault = if size == 3 {
            lexer.error(format!(
                "unterminated triple-quoted string literal (detected at line {last})"
            ))
        } else {
            let hint = if escaped_quote && lexer.rules.escaped_quote_hint {
                "; perhaps you escaped the end quote?"
            } else {
                ""
            };
            lexer.error(format!(
                "unterminated string literal (detected at line {last}){hint}"
            ))
        };
        if size == 3 || at_end {
            lexer.stuck = Some(Stuck::UnknownInText);
        }
        fault
    }

    /// The text of an f-string or t-string up to its end or to a field.
    fn text(&mut self) -> Step<H, Raw> {
        let lexer = &mut *self.lexer;
        lexer.start = Some(lexer.position);
        lexer.first_line = lexer.line;
        lexer.first_line_start = lexer.line_start;
        let index = lexer.formatted.len() - 1;
        let string = &lexer.formatted[index];
        let (quote, size, raw, spec) = (string.quote, string.size, string.raw, string.spec);
        let in_field = string.depth > 0;
        let (letter, middle, end) = (string.letter(), string.middle_kind(), string.end_kind());

        let byte = self.next()?;
        if byte == Some(b'{') && self.peek()? != Some(b'{') {
            self.open_field(byte)?;
            return self.regular();
        }
        self.lexer.back(byte);
        let rest = &self.lexer.buffer[self.lexer.position..];
        if rest.len() >= size && rest[..size].iter().all(|&byte| byte == quote) {
            self.lexer.position += size;
            self.lexer.formatted.pop();
            return Ok(self.lexer.give(end));
        }
        let mut quotes = 0;
        let mut named = false;
        while quotes != size {
            let byte = self.next()?;
            if self.lexer.stuck == Some(Stuck::Unknown) {
                return Err(self.lexer.unknown());
            }
            if byte.is_none() || (size == 1 && byte == Some(b'\n')) {
                if spec && byte.is_some() {
                    if self.lexer.rules.line_ends_spec {
                        self.close_text(byte);
                        return Ok(self.lexer.give(middle));
                    }
                    return Err(self.lexer.error(format!(
                        "{letter}-string: newlines are not allowed in format specifiers for \
                         single quoted {letter}-strings"
                    )));
                }
                let last = self.lexer.line;
                let string = &self.lexer.formatted[index];
                let (start, line, line_start) = (string.start, string.line, string.line_start);
                self.lexer.rewind(start, line, line_start);
                let triple = if size == 3 { "triple-quoted " } else { "" };
                return Err(self.lexer.error(format!(
                    "unterminated {triple}{letter}-string literal (detected at line {last})"
                )));
            }
            if byte == Some(quote) {
                quotes += 1;
                continue;
            }
            quotes = 0;
            match byte {
                Some(b'{') => {
                    if spec || self.peek()? != Some(b'{') {
                        self.open_field(byte)?;
                        return Ok(self.lexer.give(middle));
                    }
                    return self.doubled_brace(middle);
                }
                Some(b'}') if named => return Ok(self.lexer.give(middle)),
                Some(b'}') => {
                    // Inside a field the first brace closes it.
                    if spec || in_field || self.peek()? != Some(b'}') {
                        self.close_text(byte);
                        return Ok(self.lexer.give(middle));
                    }
                    return self.doubled_brace(middle);
                }
                Some(b'\\') => {
                    let mut byte = self.next()?;
                    if byte == Some(b'\r') {
                        byte = self.next()?;
                    }
                    match byte {
                        Some(brace @ (b'{' | b'}')) => {
                            if !raw {
                                self.warn_escape(char::from(brace))?;
                            }
                            self.lexer.back(byte);
                        }
                        Some(b'N') if !raw && self.peek()? == Some(b'{') => {
                            self.next()?;
                            named = true;
                        }
                        _ => {}
                    }
                }
                _ => {}
            }
        }
        self.lexer.position -= size;
        Ok(self.lexer.give(middle))
    }
    /// The text ends before the brace of a field.
    fn open_field(&mut self, brace: Option<u8>) -> Step<H, ()> {
        self.close_text(brace);
        if let Some(string) = self.lexer.formatted.last_mut() {
            string.field += 1;
            if string.field >= MAX_FIELDS {
                let letter = string.letter();
                let message = format!("{letter}-string: expressions nested too deeply");
                return Err(self.lexer.error(message));
            }
        }
        Ok(())
    }
    fn close_text(&mut self, byte: Option<u8>) {
        self.lexer.back(byte);
        if let Some(string) = self.lexer.formatted.last_mut() {
            string.text = false;
            string.spec = false;
        }
    }
    /// The token has one of the two braces.
    fn doubled_brace(&mut self, middle: Kind) -> Step<H, Raw> {
        self.next()?;
        let mut token = self.lexer.give(middle);
        token.span = token.span.map(|(from, to)| (from, to - 1));
        Ok(token)
    }
    fn warn_escape(&mut self, brace: char) -> Step<H, ()> {
        if !self.lexer.rules.escape_advice {
            let message = format!("invalid escape sequence '\\{brace}'");
            return self.warn(&message, message.clone());
        }
        let fact = format!("\"\\{brace}\" is an invalid escape sequence. ");
        let advice = format!("Did you mean \"\\\\{brace}\"? A raw string is also an option.");
        self.warn(
            &format!("{fact}Such sequences will not work in the future. {advice}"),
            format!("{fact}{advice}"),
        )
    }

    // Operators.

    fn operator(&mut self, byte: u8) -> Step<H, Raw> {
        let extra = self.lexer.extra;
        let kind = move |kind| if extra { Kind::Op } else { kind };
        let lexer = &mut *self.lexer;
        if byte == b':'
            && let Some(string) = lexer.formatted.last_mut()
            && string.in_field()
        {
            string.text = true;
            string.spec = true;
            return Ok(lexer.give(kind(Kind::Colon)));
        }
        let rest = &lexer.buffer[lexer.position - 1..];
        for size in [3, 2] {
            let Some(spelling) = rest.get(..size) else {
                continue;
            };
            let known = lexer
                .table
                .operator(spelling)
                .or((lexer.rules.diamond && spelling == b"<>").then_some(Kind::Notequal));
            if let Some(known) = known {
                lexer.position += size - 1;
                return Ok(lexer.give(kind(known)));
            }
        }
        match byte {
            b'(' | b'[' | b'{' => {
                if lexer.brackets.len() >= MAX_BRACKETS {
                    return Err(lexer.error("too many nested parentheses"));
                }
                lexer.bracket_lines.truncate(lexer.brackets.len());
                lexer.bracket_lines.push(lexer.line);
                lexer.brackets.push(byte);
                if let Some(string) = lexer.formatted.last_mut() {
                    string.depth += 1;
                }
            }
            b')' | b']' | b'}' => self.close_bracket(byte)?,
            _ => {}
        }
        if byte.is_ascii_control() {
            return Err(self
                .lexer
                .error(format!("invalid non-printable character U+{byte:04X}")));
        }
        let known = self.lexer.table.operator(&[byte]).unwrap_or(Kind::Op);
        Ok(self.lexer.give(kind(known)))
    }

    fn close_bracket(&mut self, byte: u8) -> Step<H, ()> {
        let lexer = &mut *self.lexer;
        let closing = char::from(byte);
        let brace = byte == b'}';
        let string = lexer.formatted.last();
        let letter = string.map(Formatted::letter).unwrap_or_default();
        let outside_field = string.is_some_and(|string| string.depth == 0);
        let in_field = string.is_some_and(|string| string.depth - 1 == string.field);
        let unmatched =
            |lexer: &mut Lexer| Err(lexer.error(format!("{letter}-string: unmatched '{closing}'")));
        if brace && outside_field {
            return Err(lexer.error(format!("{letter}-string: single '}}' is not allowed")));
        }
        if lexer.brackets.is_empty() && !lexer.extra {
            return Err(lexer.error(format!("unmatched '{closing}'")));
        }
        if let Some(open) = lexer.brackets.pop()
            && !matches!([open, byte], [b'(', b')'] | [b'[', b']'] | [b'{', b'}'])
        {
            let checked = lexer.rules.fields_close_with_brace || !lexer.extra;
            if open == b'{' && in_field && checked {
                return unmatched(lexer);
            }
            if !lexer.extra {
                let opening = char::from(open);
                let line = lexer.bracket_lines[lexer.brackets.len()];
                let place = if line == lexer.line {
                    String::new()
                } else {
                    format!(" on line {line}")
                };
                return Err(lexer.error(format!(
                    "closing parenthesis '{closing}' does not match opening parenthesis \
                     '{opening}'{place}"
                )));
            }
        }
        if let Some(string) = lexer.formatted.last_mut() {
            string.depth -= 1;
            if brace && string.depth == string.field {
                string.field -= 1;
                string.text = true;
                string.spec = false;
            } else if string.depth < 0 {
                return unmatched(lexer);
            }
        }
        Ok(())
    }
}

enum Prefix {
    /// The letters before the quote are a name.
    Name,
    String,
    /// Two letters that exclude each other.
    Clash(char, char),
}

#[cfg(test)]
#[path = "tokenize_tests.rs"]
mod tests;
