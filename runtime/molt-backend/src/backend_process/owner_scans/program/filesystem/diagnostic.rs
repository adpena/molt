//! The refusals that the front end and code generation report for one source,
//! and their wire rows.
use super::{
    CodegenRefusal, ProgramSourceRefusal, SourceCapture, SourceDecodeError, bytes_to_lower_hex,
    wire,
};

#[derive(Debug, Eq, PartialEq)]
pub(in super::super) enum SourceDiagnostic {
    Syntax(SyntaxDiagnostic),
    Codegen(CodegenRefusal),
    /// The compiler's own parser refused the source. An image has no other
    /// authority, so its text is not that of CPython.
    Parser(wire::SyntaxRefusal),
}

/// What the parser refused, and where.
pub(super) fn parser_refusal(cause: &ProgramSourceRefusal, text: &str) -> wire::SyntaxRefusal {
    use molt_discovery::ParseRefusal;
    use molt_discovery::admission::AdmissionRule;
    let (range, message) = match cause {
        ProgramSourceRefusal::Parse(
            ParseRefusal::Syntax { range, message }
            | ParseRefusal::UnsupportedForTarget { range, message },
        ) => (*range, message.as_str()),
        ProgramSourceRefusal::Parse(ParseRefusal::Rule(refusal)) => (
            refusal.range,
            match refusal.rule {
                AdmissionRule::TryElseWithoutExcept => "a try with an else needs an except clause",
                AdmissionRule::TypeParamDefaultBefore313 => {
                    "a type parameter has a default only from Python 3.13"
                }
                AdmissionRule::UnknownFutureFeature => "the __future__ feature is not defined",
                AdmissionRule::LazyFutureImport => "an import from __future__ cannot be lazy",
                AdmissionRule::UnknownCharacterName => "unknown Unicode character name",
                AdmissionRule::InvalidFormatSpecifierEscape(message) => message,
            },
        ),
        ProgramSourceRefusal::SymbolTable(error) => return error.into(),
        ProgramSourceRefusal::Codegen(refusal) => return refusal.into(),
        ProgramSourceRefusal::UnknownSupportRoots(roots) => {
            return unlocated_refusal(format!("unknown support roots: {}", roots.join(", ")));
        }
    };
    let place = |offset: usize| {
        let before = &text[..offset.min(text.len())];
        let line = before.rfind('\n').map_or(0, |end| end + 1);
        let count = before.bytes().filter(|byte| *byte == b'\n').count();
        (count as u32 + 1, (before.len() - line) as u32)
    };
    let (lineno, col_offset) = place(range.start().to_usize());
    let (end_lineno, end_col_offset) = place(range.end().to_usize());
    wire::SyntaxRefusal {
        lineno,
        col_offset,
        end_lineno,
        end_col_offset,
        ..unlocated_refusal(message.to_owned())
    }
}

/// The bytes of a source are no text of its declared encoding.
pub(super) fn encoding_refusal(cause: &SourceDecodeError) -> wire::SyntaxRefusal {
    unlocated_refusal(cause.to_string())
}

fn unlocated_refusal(message: String) -> wire::SyntaxRefusal {
    wire::SyntaxRefusal {
        kind: wire::SyntaxRefusalKind::Parse,
        message,
        lineno: 0,
        col_offset: 0,
        end_lineno: 0,
        end_col_offset: 0,
        encoding_error: None,
    }
}

/// The driver names a refused generation by its physical file; the path its
/// code reports is the driver's projection of that path.
pub(super) fn refused_row(
    module: &str,
    capture: &SourceCapture,
    diagnostic: &SourceDiagnostic,
) -> Result<wire::ProgramRefusedSource, String> {
    let (diagnostic, codegen_refusal) = match diagnostic {
        SourceDiagnostic::Syntax(diagnostic) => (Some(diagnostic.into()), None),
        SourceDiagnostic::Codegen(refusal) => (None, Some(refusal.into())),
        SourceDiagnostic::Parser(refusal) => (None, Some(refusal.clone())),
    };
    Ok(wire::ProgramRefusedSource {
        module: module.to_owned(),
        path: capture
            .path()
            .to_str()
            .ok_or("non-UTF-8 refused source path")?
            .to_owned(),
        raw_digest: bytes_to_lower_hex(capture.sha256()),
        diagnostic,
        codegen_refusal,
    })
}

impl From<&SyntaxDiagnostic> for wire::ProgramSyntaxDiagnostic {
    fn from(diagnostic: &SyntaxDiagnostic) -> Self {
        use wire::ProgramSyntaxAttribute as A;
        let (message, location) = match &diagnostic.args {
            SyntaxErrorArgs::Message(message) => (message, None),
            SyntaxErrorArgs::Located {
                message,
                location,
                end,
            } => (
                message,
                Some(wire::ProgramSyntaxLocation {
                    filename: location.filename.clone(),
                    lineno: location.lineno,
                    offset: location.offset,
                    text: location.text.clone(),
                    end: end.is_some(),
                    end_lineno: end.and_then(|(line, _)| line),
                    end_offset: end.and_then(|(_, offset)| offset),
                }),
            ),
        };
        let row = |attribute, text: &Option<String>, number| wire::ProgramSyntaxOverride {
            attribute,
            text: text.clone(),
            number,
        };
        Self {
            kind: match diagnostic.kind {
                SyntaxErrorKind::Syntax => wire::ProgramSyntaxErrorKind::Syntax,
                SyntaxErrorKind::Indentation => wire::ProgramSyntaxErrorKind::Indentation,
                SyntaxErrorKind::Tab => wire::ProgramSyntaxErrorKind::Tab,
            },
            message: message.to_string(),
            location,
            overrides: diagnostic
                .overrides
                .iter()
                .map(|value| match value {
                    SyntaxOverride::Message(text) => row(A::Msg, text, None),
                    SyntaxOverride::Filename(text) => row(A::Filename, text, None),
                    SyntaxOverride::Text(text) => row(A::Text, text, None),
                    SyntaxOverride::Line(number) => row(A::Lineno, &None, *number),
                    SyntaxOverride::Offset(number) => row(A::Offset, &None, *number),
                    SyntaxOverride::EndLine(number) => row(A::EndLineno, &None, *number),
                    SyntaxOverride::EndOffset(number) => row(A::EndOffset, &None, *number),
                    SyntaxOverride::PrintFileAndLine(number) => {
                        row(A::PrintFileAndLine, &None, *number)
                    }
                })
                .collect(),
        }
    }
}

impl TryFrom<&wire::ProgramSyntaxDiagnostic> for SyntaxDiagnostic {
    type Error = String;

    fn try_from(wire: &wire::ProgramSyntaxDiagnostic) -> Result<Self, String> {
        use wire::ProgramSyntaxAttribute as A;
        let args = match &wire.location {
            None => SyntaxErrorArgs::Message(wire.message.as_str().into()),
            Some(location) => {
                if !location.end && (location.end_lineno, location.end_offset) != (None, None) {
                    return Err("a four-item SyntaxError location has an end".into());
                }
                SyntaxErrorArgs::Located {
                    message: wire.message.as_str().into(),
                    location: SyntaxLocation {
                        filename: location.filename.clone(),
                        lineno: location.lineno,
                        offset: location.offset,
                        text: location.text.clone(),
                    },
                    end: location
                        .end
                        .then_some((location.end_lineno, location.end_offset)),
                }
            }
        };
        let overrides = wire
            .overrides
            .iter()
            .map(|row| {
                let text = matches!(row.attribute, A::Msg | A::Filename | A::Text);
                if (text && row.number.is_some()) || (!text && row.text.is_some()) {
                    return Err(format!("mistyped SyntaxError override {:?}", row.attribute));
                }
                let (text, number) = (row.text.clone(), row.number);
                Ok(match row.attribute {
                    A::Msg => SyntaxOverride::Message(text),
                    A::Filename => SyntaxOverride::Filename(text),
                    A::Text => SyntaxOverride::Text(text),
                    A::Lineno => SyntaxOverride::Line(number),
                    A::Offset => SyntaxOverride::Offset(number),
                    A::EndLineno => SyntaxOverride::EndLine(number),
                    A::EndOffset => SyntaxOverride::EndOffset(number),
                    A::PrintFileAndLine => SyntaxOverride::PrintFileAndLine(number),
                })
            })
            .collect::<Result<_, String>>()?;
        Ok(Self {
            kind: match wire.kind {
                wire::ProgramSyntaxErrorKind::Syntax => SyntaxErrorKind::Syntax,
                wire::ProgramSyntaxErrorKind::Indentation => SyntaxErrorKind::Indentation,
                wire::ProgramSyntaxErrorKind::Tab => SyntaxErrorKind::Tab,
            },
            args,
            overrides,
        })
    }
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub(in super::super) enum SyntaxErrorKind {
    Syntax,
    Indentation,
    Tab,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub(in super::super) struct SyntaxLocation {
    pub(in super::super) filename: Option<String>,
    pub(in super::super) lineno: Option<i64>,
    pub(in super::super) offset: Option<i64>,
    pub(in super::super) text: Option<String>,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub(in super::super) enum SyntaxErrorArgs {
    Message(Box<str>),
    Located {
        message: Box<str>,
        location: SyntaxLocation,
        /// None denotes a four-item location tuple. Some retains both
        /// positional values, including explicit Python None.
        end: Option<(Option<i64>, Option<i64>)>,
    },
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub(in super::super) enum SyntaxOverride {
    Message(Option<String>),
    Filename(Option<String>),
    Line(Option<i64>),
    Offset(Option<i64>),
    Text(Option<String>),
    EndLine(Option<i64>),
    EndOffset(Option<i64>),
    PrintFileAndLine(Option<i64>),
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub(in super::super) struct SyntaxDiagnostic {
    pub(in super::super) kind: SyntaxErrorKind,
    pub(in super::super) args: SyntaxErrorArgs,
    pub(in super::super) overrides: Box<[SyntaxOverride]>,
}
