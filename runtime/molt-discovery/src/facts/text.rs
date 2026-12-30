//! Rules of the expression algebra for exact sequences and text.
//!
//! The byte kernels are the ones the runtime runs, so a folded text equals the
//! text the program builds.

use std::borrow::Cow;

use molt_obj_model::byte_replace::{count_replaced, replace_bytes};
use molt_obj_model::unicode::UnicodeData;
use ruff_python_ast::ConversionFlag;

use super::builtin_shapes::split_parts;
use super::result::{Item, Kind, ResultId, Results};
use super::truth::{BINARY_FOLD_MAX_INTEGER_BITS, BINARY_FOLD_MAX_SEQUENCE_LENGTH};
use crate::PythonString;
use crate::value::{PyInt, Scalar};

/// A `str` method whose result depends only on the text and the target.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum StringMethod {
    IsIdentifier,
    Join,
    Replace,
    Split,
    StartsWith,
}

impl StringMethod {
    pub fn named(name: &str) -> Option<Self> {
        Some(match name {
            "isidentifier" => Self::IsIdentifier,
            "join" => Self::Join,
            "replace" => Self::Replace,
            "split" => Self::Split,
            "startswith" => Self::StartsWith,
            _ => return None,
        })
    }
}

/// Asks the caller to pay for bytes of text before they are made.
pub type Pay<'p> = &'p mut dyn FnMut(usize) -> bool;

/// Admit a text of `bytes` bytes: under the limit of a fact, and paid for.
fn admit(bytes: usize, pay: Pay) -> Option<()> {
    (bytes as u64 <= BINARY_FOLD_MAX_SEQUENCE_LENGTH && pay(bytes)).then_some(())
}

/// Exact conversion without a format specifier. A borrowed result is the
/// input string itself, including its provenance in the value-flow solver.
pub(crate) fn formatted_text<'a>(
    value: &'a Scalar,
    conversion: ConversionFlag,
    pay: Pay,
) -> Option<Cow<'a, PythonString>> {
    let text = match (value, conversion) {
        (Scalar::Str(text), ConversionFlag::None | ConversionFlag::Str) => {
            return Some(Cow::Borrowed(text));
        }
        // Printability outside ASCII depends on the target Unicode tables.
        // This operation has no target, so it must not guess those escapes.
        (Scalar::Str(text), ConversionFlag::Repr) => {
            let bytes = text.as_surrogatepass_bytes();
            admit(bytes.len(), pay)?;
            if !bytes.is_ascii() {
                return None;
            }
            text.repr()
        }
        (_, ConversionFlag::Ascii) => return None,
        (Scalar::Int(value), _) => {
            let bits = value.bit_length();
            if bits > BINARY_FOLD_MAX_INTEGER_BITS {
                return None;
            }
            admit(bits as usize / 3 + 2, pay)?;
            value.to_big().to_string()
        }
        (Scalar::Bool(true), _) => "True".into(),
        (Scalar::Bool(false), _) => "False".into(),
        (Scalar::None, _) => "None".into(),
        _ => return None,
    };
    (text.len() as u64 <= BINARY_FOLD_MAX_SEQUENCE_LENGTH).then(|| Cow::Owned(text.into()))
}

/// Admission is independent of when a consumer needs the joined bytes.
pub(crate) fn joined_size<'a>(
    mut parts: impl Iterator<Item = Option<&'a PythonString>>,
    pay: Pay,
) -> Option<usize> {
    let bytes = parts.try_fold(0usize, |sum, part| {
        sum.checked_add(part?.as_surrogatepass_bytes().len())
    })?;
    admit(bytes, pay)?;
    Some(bytes)
}

/// Check all lengths before allocating. Preserve Python code points, including
/// lone surrogates, across fragment boundaries.
pub(crate) fn joined_text<'a>(
    parts: impl Iterator<Item = Option<&'a PythonString>> + Clone,
    pay: Pay,
) -> Option<PythonString> {
    let bytes = joined_size(parts.clone(), pay)?;
    let mut joined = Vec::with_capacity(bytes);
    for part in parts {
        joined.extend_from_slice(part?.as_surrogatepass_bytes());
    }
    PythonString::from_utf8_surrogatepass(&joined).ok()
}

impl Results {
    /// The bytes of an exact `str`.
    pub fn text_bytes(&self, result: ResultId) -> Option<usize> {
        Some(self.text(result)?.as_surrogatepass_bytes().len())
    }

    /// How many elements [`Self::known_elements`] gives, before it makes them.
    pub fn known_length(&self, sequence: ResultId) -> Option<usize> {
        match self.get(sequence).items {
            Some(items) => Some(self.item_list(items).len()),
            None => Some(self.text(sequence)?.code_points().count()),
        }
    }

    /// The exact `str` a result is.
    fn text(&self, result: ResultId) -> Option<&PythonString> {
        match &self.get(result).value.as_ref()?.0 {
            Scalar::Str(text) => Some(text),
            _ => None,
        }
    }

    fn text_result(&mut self, bytes: &[u8]) -> Option<ResultId> {
        if bytes.len() as u64 > BINARY_FOLD_MAX_SEQUENCE_LENGTH {
            return None;
        }
        let text = PythonString::from_utf8_surrogatepass(bytes).ok()?;
        Some(self.scalar(Scalar::Str(text), true))
    }

    /// `owner.method(*arguments)` for an exact `str` and known arguments.
    pub fn string_method(
        &mut self,
        unicode: &UnicodeData,
        owner: ResultId,
        method: StringMethod,
        arguments: &[ResultId],
        pay: Pay,
    ) -> Option<ResultId> {
        match (method, arguments) {
            (StringMethod::IsIdentifier, []) => {
                let text = self.text(owner)?.as_surrogatepass_bytes();
                let identifier = unicode.is_identifier(text);
                Some(self.scalar(Scalar::Bool(identifier), true))
            }
            (StringMethod::StartsWith, [prefix]) => self.starts_with(owner, *prefix),
            (StringMethod::Join, [elements]) => {
                let elements = self.known_elements(*elements)?;
                let separator = self.text(owner)?.as_surrogatepass_bytes();
                let mut bytes = separator.len() * elements.len().saturating_sub(1);
                for element in &elements {
                    bytes += self.text_bytes(*element)?;
                }
                admit(bytes, pay)?;
                let mut joined = Vec::with_capacity(bytes);
                for (index, element) in elements.iter().enumerate() {
                    if index > 0 {
                        joined.extend_from_slice(separator);
                    }
                    joined.extend_from_slice(self.text(*element)?.as_surrogatepass_bytes());
                }
                self.text_result(&joined)
            }
            (StringMethod::Replace, [old, new]) => {
                let old = self.text(*old)?.as_surrogatepass_bytes();
                // `str` places an empty needle between code points, not bytes.
                if old.is_empty() {
                    return None;
                }
                let new = self.text(*new)?.as_surrogatepass_bytes();
                let text = self.text(owner)?.as_surrogatepass_bytes();
                let count = count_replaced(text, old);
                admit(text.len() - count * old.len() + count * new.len(), pay)?;
                let replaced = replace_bytes(text, old, new);
                self.text_result(&replaced)
            }
            (StringMethod::Split, [] | [_] | [_, _]) => {
                admit(self.text_bytes(owner)?, pay)?;
                let parts = split_parts(
                    self,
                    unicode,
                    owner,
                    arguments.first().copied(),
                    arguments.get(1).copied(),
                    BINARY_FOLD_MAX_SEQUENCE_LENGTH as usize,
                )?;
                let parts: Vec<ResultId> = parts
                    .into_iter()
                    .map(|part| self.scalar(part, true))
                    .collect();
                Some(self.sequence(Kind::List, &parts))
            }
            _ => None,
        }
    }

    pub(super) fn starts_with(&mut self, owner: ResultId, prefix: ResultId) -> Option<ResultId> {
        let starts = self
            .text(owner)?
            .as_surrogatepass_bytes()
            .starts_with(self.text(prefix)?.as_surrogatepass_bytes());
        Some(self.scalar(Scalar::Bool(starts), true))
    }

    /// `str(value)` for an exact `str`, `int`, `bool` or `None`.
    pub fn display_string(&mut self, value: ResultId, pay: Pay) -> Option<ResultId> {
        self.formatted(value, ConversionFlag::Str, pay)
    }

    /// A replacement field with no format specification.
    pub fn formatted(
        &mut self,
        value: ResultId,
        conversion: ConversionFlag,
        pay: Pay,
    ) -> Option<ResultId> {
        match formatted_text(&self.get(value).value.as_ref()?.0, conversion, pay)? {
            Cow::Borrowed(_) => Some(value),
            Cow::Owned(text) => Some(self.scalar(Scalar::Str(text), true)),
        }
    }

    /// The concatenation of an f-string's formatted parts.
    pub fn joined_strings(&mut self, parts: &[ResultId], pay: Pay) -> Option<ResultId> {
        let text = joined_text(parts.iter().map(|&part| self.text(part)), pay)?;
        Some(self.scalar(Scalar::Str(text), true))
    }

    /// The elements of a sequence whose length and members are known.
    pub fn known_elements(&mut self, sequence: ResultId) -> Option<Vec<ResultId>> {
        let data = self.get(sequence);
        if let Some(items) = data.items {
            if !matches!(data.kind, Kind::Tuple | Kind::List) {
                return None;
            }
            return self
                .item_list(items)
                .iter()
                .map(|item: &Item| (!item.expanded).then_some(item.result))
                .collect();
        }
        let points: Vec<u32> = self.text(sequence)?.code_points().collect();
        Some(
            points
                .into_iter()
                .map(|point| self.scalar(Scalar::Str(PythonString::from_code_point(point)), false))
                .collect(),
        )
    }

    /// `left + right` for two lists or two tuples with known elements.
    pub fn concatenated(&mut self, left: ResultId, right: ResultId) -> Option<ResultId> {
        let kind = self.get(left).kind;
        if kind != self.get(right).kind || !matches!(kind, Kind::Tuple | Kind::List) {
            return None;
        }
        let mut elements = self.known_elements(left)?;
        elements.extend(self.known_elements(right)?);
        if elements.len() as u64 > BINARY_FOLD_MAX_SEQUENCE_LENGTH {
            return None;
        }
        Some(self.sequence(kind, &elements))
    }

    /// A list after `append(element)`; unknown for any other owner.
    pub fn appended(&mut self, list: ResultId, element: ResultId) -> ResultId {
        let element = self.sequence(Kind::List, &[element]);
        self.concatenated(list, element).unwrap_or(self.unknown)
    }

    /// A list after `list[index] = value`; unknown for any other owner or index.
    pub fn with_element(&mut self, list: ResultId, index: ResultId, value: ResultId) -> ResultId {
        let position = match self.get(index).value.as_ref().map(|value| &value.0) {
            Some(Scalar::Int(PyInt::Small(position))) => usize::try_from(*position).ok(),
            _ => None,
        };
        if self.get(list).kind == Kind::List
            && let Some(position) = position
            && let Some(mut elements) = self.known_elements(list)
            && let Some(element) = elements.get_mut(position)
        {
            *element = value;
            return self.sequence(Kind::List, &elements);
        }
        self.unknown
    }
}
