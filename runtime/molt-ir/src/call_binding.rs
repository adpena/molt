//! Compile-time argument binding (HF-670): a def's parameter shape and the
//! one binder that maps a call's source-order arguments onto it.
//!
//! The frontend publishes each def's [`PythonSignature`] on the `func_new` /
//! `func_new_closure` that creates its function object, and a source call
//! with named keywords crosses the wire as one `call_keywords` carrying its
//! [`KeywordNames`]. When TIR knows a keyword call's callee, [`bind_static_call`]
//! decides, at compile time, which argument fills each parameter of the
//! callee's compiled entry; the call becomes an ordinary positional call and
//! no name is compared at run time. A call it cannot bind keeps its keyword
//! form and takes the runtime's vector entry, which binds the same way
//! CPython does (invariant J2, call_anatomy.md 4.2).
//!
//! Physical entry order (after any closure parameter): `positional`, then
//! `*args`, then `keyword_only`, then `**kwargs`.

use crate::tir::ops::{AttrValue, TirOp};

/// TIR attribute projection of a definition's [`PythonSignature`] on its creation,
/// a proven call or a read proved to load that exact published function.
pub const PYTHON_SIGNATURE_ATTR: &str = "python_signature";
/// TIR attribute projection of [`KeywordNames`] on a `call_keywords`.
pub const KEYWORD_NAMES_ATTR: &str = "keyword_names";

/// A def's parameter shape, built once by the frontend from its
/// `ast.arguments` (`molt.compiler_analysis.python_signature`).
#[derive(Debug, Clone, PartialEq, Eq, serde::Deserialize, serde::Serialize)]
#[serde(deny_unknown_fields)]
pub struct PythonSignature {
    /// Positional-only names, then positional-or-keyword names.
    pub positional: Vec<String>,
    /// How many leading `positional` names are positional-only.
    pub positional_only: u32,
    /// Keyword-only names, in source order.
    pub keyword_only: Vec<String>,
    /// How many trailing `positional` names have defaults.
    pub positional_defaults: u32,
    /// The keyword-only names that have defaults, in source order.
    pub keyword_only_defaults: Vec<String>,
    pub var_positional: bool,
    pub var_keyword: bool,
}

impl PythonSignature {
    /// A full-arity positional call fits the physical entry without binding.
    pub fn direct_shape(&self) -> bool {
        !self.var_positional && !self.var_keyword && self.keyword_only.is_empty()
    }

    /// The compiled entry's Python parameters (closure excluded).
    pub fn parameter_count(&self) -> usize {
        self.positional.len()
            + self.keyword_only.len()
            + usize::from(self.var_positional)
            + usize::from(self.var_keyword)
    }

    /// Whether the shape is internally consistent: counts within their lists,
    /// keyword-only defaults among the keyword-only names, no name twice.
    pub fn is_well_formed(&self) -> bool {
        let names = self.positional.iter().chain(&self.keyword_only);
        let mut seen = std::collections::BTreeSet::new();
        names.into_iter().all(|name| seen.insert(name.as_str()))
            && self.positional_only as usize <= self.positional.len()
            && self.positional_defaults as usize <= self.positional.len()
            && self
                .keyword_only_defaults
                .iter()
                .all(|name| self.keyword_only.contains(name))
    }

    pub fn encode(&self) -> Vec<u8> {
        let mut bytes = Vec::new();
        put_names(&mut bytes, &self.positional);
        bytes.extend_from_slice(&self.positional_only.to_le_bytes());
        put_names(&mut bytes, &self.keyword_only);
        bytes.extend_from_slice(&self.positional_defaults.to_le_bytes());
        put_names(&mut bytes, &self.keyword_only_defaults);
        bytes.push(u8::from(self.var_positional) | (u8::from(self.var_keyword) << 1));
        bytes
    }

    pub fn decode(mut bytes: &[u8]) -> Option<Self> {
        let positional = take_names(&mut bytes)?;
        let positional_only = take_u32(&mut bytes)?;
        let keyword_only = take_names(&mut bytes)?;
        let positional_defaults = take_u32(&mut bytes)?;
        let keyword_only_defaults = take_names(&mut bytes)?;
        let (&flags, rest) = bytes.split_first()?;
        (rest.is_empty() && flags <= 0b11).then_some(Self {
            positional,
            positional_only,
            keyword_only,
            positional_defaults,
            keyword_only_defaults,
            var_positional: flags & 1 != 0,
            var_keyword: flags & 2 != 0,
        })
    }
}

/// A `call_keywords`'s keyword identifiers in source order; its last
/// `len()` argument operands are their values.
#[derive(Debug, Clone, PartialEq, Eq, serde::Deserialize, serde::Serialize)]
#[serde(transparent)]
pub struct KeywordNames(pub Vec<String>);

impl KeywordNames {
    pub fn len(&self) -> usize {
        self.0.len()
    }

    pub fn is_empty(&self) -> bool {
        self.0.is_empty()
    }

    /// Non-empty, and no name twice: CPython refuses a repeated keyword at
    /// compile time (`SyntaxError: keyword argument repeated`).
    pub fn is_well_formed(&self) -> bool {
        let mut seen = std::collections::BTreeSet::new();
        !self.0.is_empty() && self.0.iter().all(|name| seen.insert(name.as_str()))
    }

    pub fn encode(&self) -> Vec<u8> {
        let mut bytes = Vec::new();
        put_names(&mut bytes, &self.0);
        bytes
    }

    pub fn decode(mut bytes: &[u8]) -> Option<Self> {
        let names = take_names(&mut bytes)?;
        bytes.is_empty().then_some(Self(names))
    }
}

fn put_names(bytes: &mut Vec<u8>, names: &[String]) {
    let count = u32::try_from(names.len()).expect("a parameter list fits u32");
    bytes.extend_from_slice(&count.to_le_bytes());
    for name in names {
        let length = u32::try_from(name.len()).expect("an identifier fits u32");
        bytes.extend_from_slice(&length.to_le_bytes());
        bytes.extend_from_slice(name.as_bytes());
    }
}

fn take_u32(bytes: &mut &[u8]) -> Option<u32> {
    let value = u32::from_le_bytes(bytes.get(..4)?.try_into().ok()?);
    *bytes = &bytes[4..];
    Some(value)
}

fn take_names(bytes: &mut &[u8]) -> Option<Vec<String>> {
    let count = take_u32(bytes)? as usize;
    let mut names = Vec::with_capacity(count.min(bytes.len()));
    for _ in 0..count {
        let length = take_u32(bytes)? as usize;
        let name = std::str::from_utf8(bytes.get(..length)?).ok()?.to_owned();
        *bytes = &bytes[length..];
        names.push(name);
    }
    Some(names)
}

/// Which source arguments fill one parameter of the callee's entry.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ParameterSource {
    /// The argument at this index of the call's source-order arguments
    /// (positional values, then keyword values; the callee word excluded).
    Supplied(usize),
    /// Positive distance from the live positional defaults tuple's end (one is last).
    PositionalDefault(usize),
    /// The name at this index of the code's keyword-only names.
    KeywordOnlyDefault(usize),
    /// `*args`: a fresh tuple of the supplied positional arguments in this
    /// range, in order; empty when no positional argument is left over.
    VarPositional(std::ops::Range<usize>),
    /// `**kwargs`: a fresh dict of the supplied keyword arguments at these
    /// source-order indices, keyed by their names, in source order; empty
    /// when every keyword names a parameter. CPython builds a fresh dict per
    /// call as well, so the callee may keep or mutate it.
    VarKeyword(Vec<usize>),
}

/// Why a call cannot bind at compile time. The call keeps its keyword form
/// and the runtime binds it, raising CPython's `TypeError` where CPython
/// does, so every refusal is a performance diagnostic, never an error.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum BindingRefusal {
    /// A keyword names no parameter of a callee without `**kwargs`.
    UnknownKeyword(String),
    /// A keyword names a positional-only parameter of a callee without
    /// `**kwargs`.
    PositionalOnlyKeyword(String),
    /// A parameter is supplied both positionally and by keyword.
    Duplicate(String),
    /// More positional arguments than positional parameters, and no `*args`.
    Surplus,
    /// A parameter without a default is not supplied.
    Missing(String),
}

impl BindingRefusal {
    pub fn describe(&self) -> String {
        match self {
            Self::UnknownKeyword(name) => format!("keyword `{name}` names no parameter"),
            Self::PositionalOnlyKeyword(name) => {
                format!("keyword `{name}` names a positional-only parameter")
            }
            Self::Duplicate(name) => format!("parameter `{name}` is supplied twice"),
            Self::Surplus => "more positional arguments than parameters".into(),
            Self::Missing(name) => format!("parameter `{name}` is not supplied"),
        }
    }
}

/// Bind a call's source-order arguments to the callee's entry parameters,
/// as CPython's `_PyEval_MakeFrameVector` binds them.
///
/// Requires: `keywords` are the call's keyword identifiers in source order
/// and the call has no `*` or `**` argument; the call supplies `positional`
/// positional values before its keyword values.
///
/// Ensures: on success, one source per entry parameter in entry order
/// (positional, `*args`, keyword-only, `**kwargs`); every supplied argument
/// is used exactly once, so binding permutes evaluated operands or collects
/// them into a fresh `*args` tuple or `**kwargs` dict and never changes
/// evaluation order; a keyword that names no parameter, or names a
/// positional-only one, lands in `**kwargs` when the callee takes it; a
/// default fills only a trailing positional parameter. On refusal, the
/// reason, for the build diagnostic.
pub fn bind_static_call(
    signature: &PythonSignature,
    positional: usize,
    keywords: &KeywordNames,
) -> Result<Vec<ParameterSource>, BindingRefusal> {
    let positional_names = signature.positional.len();
    if positional > positional_names && !signature.var_positional {
        return Err(BindingRefusal::Surplus);
    }
    let keyword_only_base = positional_names + usize::from(signature.var_positional);
    let mut sources: Vec<Option<ParameterSource>> = vec![None; signature.parameter_count()];
    let bound_positional = positional.min(positional_names);
    for (index, source) in sources.iter_mut().enumerate().take(bound_positional) {
        *source = Some(ParameterSource::Supplied(index));
    }
    if signature.var_positional {
        sources[positional_names] =
            Some(ParameterSource::VarPositional(bound_positional..positional));
    }
    let mut extra_keywords = Vec::new();
    for (offset, name) in keywords.0.iter().enumerate() {
        let argument = positional + offset;
        let parameter = match signature.positional.iter().position(|p| p == name) {
            Some(index) if index >= signature.positional_only as usize => Some(index),
            Some(_) if !signature.var_keyword => {
                return Err(BindingRefusal::PositionalOnlyKeyword(name.clone()));
            }
            Some(_) => None,
            None => match signature.keyword_only.iter().position(|p| p == name) {
                Some(index) => Some(keyword_only_base + index),
                None if signature.var_keyword => None,
                None => return Err(BindingRefusal::UnknownKeyword(name.clone())),
            },
        };
        let Some(parameter) = parameter else {
            extra_keywords.push(argument);
            continue;
        };
        if sources[parameter].is_some() {
            return Err(BindingRefusal::Duplicate(name.clone()));
        }
        sources[parameter] = Some(ParameterSource::Supplied(argument));
    }
    if signature.var_keyword {
        let last = sources.len() - 1;
        sources[last] = Some(ParameterSource::VarKeyword(extra_keywords));
    }
    let first_default = positional_names - signature.positional_defaults as usize;
    sources
        .into_iter()
        .enumerate()
        .map(|(index, source)| match source {
            Some(source) => Ok(source),
            None if index < positional_names && index >= first_default => {
                Ok(ParameterSource::PositionalDefault(positional_names - index))
            }
            None if index < positional_names => {
                Err(BindingRefusal::Missing(signature.positional[index].clone()))
            }
            None => {
                // The `*args` and `**kwargs` slots are always filled above.
                let name = &signature.keyword_only[index - keyword_only_base];
                if signature.keyword_only_defaults.contains(name) {
                    Ok(ParameterSource::KeywordOnlyDefault(
                        index - keyword_only_base,
                    ))
                } else {
                    Err(BindingRefusal::Missing(name.clone()))
                }
            }
        })
        .collect()
}

impl TirOp {
    /// The parameter shape a function-creation op publishes (HF-670).
    pub fn python_signature(&self) -> Option<PythonSignature> {
        match self.attrs.get(PYTHON_SIGNATURE_ATTR)? {
            AttrValue::Bytes(bytes) => Some(
                PythonSignature::decode(bytes)
                    .unwrap_or_else(|| panic!("{:?}: malformed python signature", self.opcode)),
            ),
            other => panic!("{:?}: malformed python signature {other:?}", self.opcode),
        }
    }

    pub fn set_python_signature(&mut self, signature: Option<&PythonSignature>) {
        match signature {
            Some(signature) => {
                self.attrs.insert(
                    PYTHON_SIGNATURE_ATTR.into(),
                    AttrValue::Bytes(signature.encode()),
                );
            }
            None => {
                self.attrs.remove(PYTHON_SIGNATURE_ATTR);
            }
        }
    }

    /// The keyword identifiers of a `call_keywords` (HF-670).
    pub fn keyword_names(&self) -> Option<KeywordNames> {
        match self.attrs.get(KEYWORD_NAMES_ATTR)? {
            AttrValue::Bytes(bytes) => Some(
                KeywordNames::decode(bytes)
                    .unwrap_or_else(|| panic!("{:?}: malformed keyword names", self.opcode)),
            ),
            other => panic!("{:?}: malformed keyword names {other:?}", self.opcode),
        }
    }

    pub fn set_keyword_names(&mut self, names: Option<&KeywordNames>) {
        match names {
            Some(names) => {
                self.attrs
                    .insert(KEYWORD_NAMES_ATTR.into(), AttrValue::Bytes(names.encode()));
            }
            None => {
                self.attrs.remove(KEYWORD_NAMES_ATTR);
            }
        }
    }
}

#[cfg(test)]
mod tests;
