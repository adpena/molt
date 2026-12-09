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

use crate::deterministic_hash::{HashMap, HashSet};
use crate::tir::names::{TirNameId, TirNameInterner};
use crate::tir::op_kinds_generated::{kind_to_opcode_table, opcode_canonical_kind_table};
use crate::tir::ops::TirOp;

/// Operand words before the values handed to a keyword call.
pub(crate) fn keyword_call_callee_words(kind: crate::OpKind) -> Option<usize> {
    match kind {
        crate::OpKind::CallKeywords => Some(1),
        crate::OpKind::CallLoadedMethod => Some(2),
        _ => None,
    }
}

/// A def's parameter shape, built once by the frontend from its
/// `ast.arguments` (`molt.compiler_analysis.python_signature`).
#[derive(Debug, Clone, PartialEq, Eq, serde::Deserialize, serde::Serialize)]
#[serde(deny_unknown_fields)]
pub struct PythonSignature<N = String> {
    /// Positional-only names, then positional-or-keyword names.
    pub positional: Vec<N>,
    /// How many leading `positional` names are positional-only.
    pub positional_only: u32,
    /// Keyword-only names, in source order.
    pub keyword_only: Vec<N>,
    /// How many trailing `positional` names have defaults.
    pub positional_defaults: u32,
    /// The keyword-only names that have defaults, in source order.
    pub keyword_only_defaults: Vec<N>,
    pub var_positional: bool,
    pub var_keyword: bool,
}

impl<N> PythonSignature<N> {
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

    pub fn map_names<M>(&self, mut map: impl FnMut(&N) -> M) -> PythonSignature<M> {
        PythonSignature {
            positional: self.positional.iter().map(&mut map).collect(),
            positional_only: self.positional_only,
            keyword_only: self.keyword_only.iter().map(&mut map).collect(),
            positional_defaults: self.positional_defaults,
            keyword_only_defaults: self.keyword_only_defaults.iter().map(map).collect(),
            var_positional: self.var_positional,
            var_keyword: self.var_keyword,
        }
    }
}

impl<N: Ord> PythonSignature<N> {
    /// Counts fit their lists, keyword defaults name keyword-only parameters,
    /// and every parameter has a unique name.
    pub fn is_well_formed(&self) -> bool {
        let mut keywords: Vec<_> = self.keyword_only.iter().collect();
        keywords.sort_unstable();
        let unique_names = names_are_unique(self.positional.iter().chain(&self.keyword_only));
        unique_names
            && self.positional_only as usize <= self.positional.len()
            && self.positional_defaults as usize <= self.positional.len()
            && self
                .keyword_only_defaults
                .iter()
                .all(|name| keywords.binary_search(&name).is_ok())
    }
}

/// A keyword call's identifiers in source order. Its final `len()` arguments
/// are their values.
#[derive(Debug, Clone, PartialEq, Eq, serde::Deserialize, serde::Serialize)]
#[serde(transparent)]
pub struct KeywordNames<N = String>(pub Vec<N>);

impl<N> KeywordNames<N> {
    pub fn len(&self) -> usize {
        self.0.len()
    }

    pub fn is_empty(&self) -> bool {
        self.0.is_empty()
    }

    pub fn map_names<M>(&self, map: impl FnMut(&N) -> M) -> KeywordNames<M> {
        KeywordNames(self.0.iter().map(map).collect())
    }
}

impl<N: Ord> KeywordNames<N> {
    /// CPython disallows repeated explicit keyword arguments.
    pub fn is_well_formed(&self) -> bool {
        !self.is_empty() && names_are_unique(self.0.iter())
    }
}

fn names_are_unique<'a, N: Ord + 'a>(names: impl Iterator<Item = &'a N>) -> bool {
    let mut names: Vec<_> = names.collect();
    names.sort_unstable();
    names.windows(2).all(|pair| pair[0] != pair[1])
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
pub enum BindingRefusal<N = TirNameId> {
    /// A keyword names no parameter of a callee without `**kwargs`.
    UnknownKeyword(N),
    /// A keyword names a positional-only parameter of a callee without
    /// `**kwargs`.
    PositionalOnlyKeyword(N),
    /// A parameter is supplied both positionally and by keyword.
    Duplicate(N),
    /// More positional arguments than positional parameters, and no `*args`.
    Surplus,
    /// A parameter without a default is not supplied.
    Missing(N),
}

impl BindingRefusal {
    pub fn describe(&self, names: &TirNameInterner) -> String {
        match self {
            Self::UnknownKeyword(name) => {
                format!("keyword `{}` names no parameter", names.resolve(*name))
            }
            Self::PositionalOnlyKeyword(name) => {
                format!(
                    "keyword `{}` names a positional-only parameter",
                    names.resolve(*name)
                )
            }
            Self::Duplicate(name) => {
                format!("parameter `{}` is supplied twice", names.resolve(*name))
            }
            Self::Surplus => "more positional arguments than parameters".into(),
            Self::Missing(name) => format!("parameter `{}` is not supplied", names.resolve(*name)),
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
    signature: &PythonSignature<TirNameId>,
    positional: usize,
    keywords: &[TirNameId],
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
    let mut by_name = HashMap::default();
    if !keywords.is_empty() {
        by_name.extend(
            signature
                .positional
                .iter()
                .copied()
                .enumerate()
                .map(|(index, name)| (name, index)),
        );
        by_name.extend(
            signature
                .keyword_only
                .iter()
                .copied()
                .enumerate()
                .map(|(index, name)| (name, keyword_only_base + index)),
        );
    }
    for (offset, &name) in keywords.iter().enumerate() {
        let argument = positional + offset;
        let parameter = match by_name.get(&name).copied() {
            Some(index) if index >= signature.positional_only as usize => Some(index),
            Some(_) if !signature.var_keyword => {
                return Err(BindingRefusal::PositionalOnlyKeyword(name));
            }
            None if !signature.var_keyword => return Err(BindingRefusal::UnknownKeyword(name)),
            _ => None,
        };
        let Some(parameter) = parameter else {
            extra_keywords.push(argument);
            continue;
        };
        if sources[parameter].is_some() {
            return Err(BindingRefusal::Duplicate(name));
        }
        sources[parameter] = Some(ParameterSource::Supplied(argument));
    }
    if signature.var_keyword {
        let last = sources.len() - 1;
        sources[last] = Some(ParameterSource::VarKeyword(extra_keywords));
    }
    let first_default = positional_names - signature.positional_defaults as usize;
    let keyword_defaults: HashSet<_> = signature.keyword_only_defaults.iter().copied().collect();
    sources
        .into_iter()
        .enumerate()
        .map(|(index, source)| match source {
            Some(source) => Ok(source),
            None if index < positional_names && index >= first_default => {
                Ok(ParameterSource::PositionalDefault(positional_names - index))
            }
            None if index < positional_names => {
                Err(BindingRefusal::Missing(signature.positional[index]))
            }
            None => {
                // The `*args` and `**kwargs` slots are always filled above.
                let name = &signature.keyword_only[index - keyword_only_base];
                if keyword_defaults.contains(name) {
                    Ok(ParameterSource::KeywordOnlyDefault(
                        index - keyword_only_base,
                    ))
                } else {
                    Err(BindingRefusal::Missing(*name))
                }
            }
        })
        .collect()
}

impl TirOp {
    /// The parameter shape a function creation or proven reference publishes.
    pub fn python_signature(&self) -> Option<&PythonSignature<TirNameId>> {
        self.routing().python_signature.as_deref()
    }

    pub fn set_python_signature(&mut self, signature: Option<&PythonSignature<TirNameId>>) {
        self.update_routing(|routing| routing.python_signature = signature.cloned().map(Box::new));
    }

    /// Keyword identifiers in the order of their corresponding operands.
    pub fn keyword_names(&self) -> Option<&KeywordNames<TirNameId>> {
        self.routing().keyword_names.as_deref()
    }

    /// The callable prefix of a TIR keyword call, including the loaded receiver when present.
    pub fn keyword_call_callee_words(&self) -> Option<usize> {
        self.origin
            .filter(|kind| kind_to_opcode_table(*kind) == Some(self.opcode))
            .or_else(|| opcode_canonical_kind_table(self.opcode))
            .and_then(keyword_call_callee_words)
    }

    pub fn set_keyword_names(&mut self, names: Option<KeywordNames<TirNameId>>) {
        self.update_routing(|routing| routing.keyword_names = names.map(Box::new));
    }
}

#[cfg(test)]
mod tests;
