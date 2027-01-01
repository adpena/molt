//! Source admission: whether CPython of a target minor accepts a module.
//!
//! Acceptance is the parser's verdict plus every version-gated syntax check
//! for the target minor. A source CPython would refuse never reaches a table.

use ruff_python_ast::{ModModule, PythonVersion};
use ruff_python_parser::{Mode, ParseOptions, Parsed, parse_unchecked};
use ruff_text_size::TextRange;

use crate::admission::{AdmissionRefusal, first_refusal};
use crate::catalog_generated::TargetProperty;

/// A supported CPython target minor (Molt targets 3.12 through 3.15).
#[derive(Clone, Copy, Debug, Eq, PartialEq, Hash, Ord, PartialOrd)]
pub enum TargetMinor {
    Py312,
    Py313,
    Py314,
    Py315,
}

impl TargetMinor {
    /// The Unicode database of this target's `str` methods.
    pub fn unicode(self) -> &'static molt_obj_model::unicode::UnicodeData {
        molt_obj_model::unicode::UnicodeData::for_version((3, i64::from(self.minor())))
            .expect("every supported target has a Unicode database")
    }

    pub const ALL: [TargetMinor; 4] = [Self::Py312, Self::Py313, Self::Py314, Self::Py315];

    /// The minor as CPython spells it in `sys.version_info`.
    pub fn minor(self) -> u8 {
        match self {
            Self::Py312 => 12,
            Self::Py313 => 13,
            Self::Py314 => 14,
            Self::Py315 => 15,
        }
    }

    pub fn from_minor(minor: u8) -> Option<Self> {
        Self::ALL.into_iter().find(|target| target.minor() == minor)
    }

    /// Whether this target has `feature` (the version feature table).
    pub fn has(self, feature: crate::TargetPythonFeature) -> bool {
        molt_obj_model::python_version::target_has(3, i64::from(self.minor()), feature)
    }

    pub(crate) fn docstrings_require_utf8(self) -> bool {
        self >= Self::Py313
    }

    fn python_version(self) -> PythonVersion {
        match self {
            Self::Py312 => PythonVersion::PY312,
            Self::Py313 => PythonVersion::PY313,
            Self::Py314 => PythonVersion::PY314,
            Self::Py315 => PythonVersion::PY315,
        }
    }
}

impl TargetProperty {
    /// The text of this fact on the target that `sys.platform` names. The
    /// version is no text.
    pub fn text(self, sys_platform: &str) -> Option<&str> {
        match self {
            Self::SysPlatform => Some(sys_platform),
            Self::OsName if sys_platform == "win32" => Some("nt"),
            Self::OsName => Some("posix"),
            Self::SysVersionInfo => None,
        }
    }
}

/// Why a source is not admitted for a target minor.
#[derive(Clone, Debug, Eq, PartialEq)]
pub enum ParseRefusal {
    /// The grammar rejects the source.
    Syntax { range: TextRange, message: String },
    /// The grammar accepts it, but the target minor does not support a construct.
    UnsupportedForTarget { range: TextRange, message: String },
    /// A parse-time rule CPython enforces beyond the grammar (`admission`).
    Rule(AdmissionRefusal),
}

/// An admitted module: its syntax tree for one target minor.
pub struct ParsedModule {
    pub target: TargetMinor,
    pub parsed: Parsed<ModModule>,
}

/// Refuse a text that is not one expression, as `eval` compiles it.
pub(crate) fn check_expression(source: &str, target: TargetMinor) -> Result<(), ParseRefusal> {
    let options = ParseOptions::from(Mode::Expression).with_target_version(target.python_version());
    match parse_unchecked(source, options).errors().first() {
        Some(error) => Err(ParseRefusal::Syntax {
            range: error.location,
            message: error.error.to_string(),
        }),
        None => Ok(()),
    }
}

/// Parse `source` as a module for `target`, refusing exactly what CPython of
/// that minor refuses at parse time.
pub fn parse_module(source: &str, target: TargetMinor) -> Result<ParsedModule, ParseRefusal> {
    let options = ParseOptions::from(Mode::Module).with_target_version(target.python_version());
    let parsed = parse_unchecked(source, options);
    if let Some(error) = parsed.errors().first() {
        return Err(ParseRefusal::Syntax {
            range: error.location,
            message: error.error.to_string(),
        });
    }
    if let Some(error) = parsed.unsupported_syntax_errors().first() {
        return Err(ParseRefusal::UnsupportedForTarget {
            range: error.range,
            message: error.to_string(),
        });
    }
    let parsed = parsed
        .try_into_module()
        .expect("a module-mode parse yields a module");
    if let Some(refusal) = first_refusal(parsed.syntax(), source, target) {
        return Err(ParseRefusal::Rule(refusal));
    }
    Ok(ParsedModule { target, parsed })
}
