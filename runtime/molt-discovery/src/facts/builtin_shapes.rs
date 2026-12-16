//! Normal-result shapes and invocation effects of calls to exact builtins
//! (`python_builtin_shapes.py`, `builtin_call_shape`).
//!
//! A shape describes a call's normal result independently of whether
//! invoking it is callback-free; an exact output kind is not permission to
//! elide evaluation or dispatch.

use crate::catalog_generated::{BuiltinShape, DictLookup, OTHER_IDENTITY};
use crate::effects_generated::{
    PYTHON_EFFECT_ALLOCATES, PYTHON_EFFECT_EXECUTES_ARBITRARY_PYTHON,
    PYTHON_EFFECT_INVOKES_ITERATION_CALLBACK, PYTHON_EFFECT_RAISES,
    PYTHON_EFFECT_READS_OBJECT_STATE, PythonEffectMask,
};
use crate::value::{PyInt, Scalar};
use molt_python_identity::PythonIdentity;

use super::result::{Kind, ResultId, Results};

/// One argument of a call as the shape sees it.
#[derive(Clone, Copy, Debug)]
pub struct Argument<'a> {
    /// `None` for a positional argument; the keyword otherwise (`Some(None)`
    /// for `**mapping`).
    pub keyword: Option<Option<&'a str>>,
    /// A `*iterable` positional argument.
    pub starred: bool,
    pub result: ResultId,
}

/// A set of call-argument positions (`frozenset[int]` of argument
/// indices): the listed positions below 64, and every position from
/// `from` on (`range(from, len(arguments))`).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct ArgumentSet {
    bits: u64,
    from: Option<usize>,
}

impl ArgumentSet {
    pub const EMPTY: Self = Self {
        bits: 0,
        from: None,
    };
    /// Every argument.
    pub const ALL: Self = Self::starting_at(0);

    /// Every argument from `first` on.
    pub const fn starting_at(first: usize) -> Self {
        Self {
            bits: 0,
            from: Some(first),
        }
    }

    /// Exactly the positions `indices` (each below 64).
    pub fn of(indices: &[usize]) -> Self {
        let mut bits = 0;
        for &index in indices {
            assert!(index < 64, "an explicit argument position is below 64");
            bits |= 1 << index;
        }
        Self { bits, from: None }
    }

    pub fn contains(self, index: usize) -> bool {
        (index < 64 && self.bits & (1 << index) != 0)
            || self.from.is_some_and(|first| index >= first)
    }

    pub fn union(self, other: Self) -> Self {
        Self {
            bits: self.bits | other.bits,
            from: match (self.from, other.from) {
                (Some(left), Some(right)) => Some(left.min(right)),
                (left, right) => left.or(right),
            },
        }
    }
}

/// `BuiltinCallShape`.
#[derive(Clone, Copy, Debug)]
pub struct CallShape {
    pub result: ResultId,
    pub invocation_effects: PythonEffectMask,
    pub specialization_valid: bool,
    /// The arguments the result roots: releasing them runs no Python.
    pub retained: ArgumentSet,
}

const SCALAR_KINDS: [Kind; 7] = [
    Kind::NoneType,
    Kind::Bool,
    Kind::Int,
    Kind::Float,
    Kind::Complex,
    Kind::Str,
    Kind::Bytes,
];
const CONTAINER_KINDS: [Kind; 7] = [
    Kind::Bytearray,
    Kind::Tuple,
    Kind::List,
    Kind::Set,
    Kind::Frozenset,
    Kind::Dict,
    Kind::Range,
];

fn scalar_kind(kind: Kind) -> bool {
    SCALAR_KINDS.contains(&kind)
}

fn scalar_or_container(kind: Kind) -> bool {
    scalar_kind(kind) || CONTAINER_KINDS.contains(&kind)
}

/// `_REFERENCE_FREE_KINDS`.
fn reference_free(kind: Kind) -> bool {
    scalar_kind(kind) || matches!(kind, Kind::Bytearray | Kind::Range)
}

fn fresh(kind: Kind) -> bool {
    matches!(kind, Kind::Bytearray | Kind::List | Kind::Set | Kind::Dict)
}

/// The result kind a shape builtin constructs (`len` returns `int`).
fn constructed_kind(shape: BuiltinShape) -> Kind {
    match shape {
        BuiltinShape::Bool => Kind::Bool,
        BuiltinShape::Int | BuiltinShape::Len => Kind::Int,
        BuiltinShape::Float => Kind::Float,
        BuiltinShape::Complex => Kind::Complex,
        BuiltinShape::Str => Kind::Str,
        BuiltinShape::Bytes => Kind::Bytes,
        BuiltinShape::Bytearray => Kind::Bytearray,
        BuiltinShape::Tuple => Kind::Tuple,
        BuiltinShape::List => Kind::List,
        BuiltinShape::Set => Kind::Set,
        BuiltinShape::Frozenset => Kind::Frozenset,
        BuiltinShape::Dict => Kind::Dict,
        BuiltinShape::Range => Kind::Range,
        BuiltinShape::Open => Kind::Unknown,
    }
}

/// `_normal_result` arguments.
struct Normal {
    kind: Kind,
    truth: Option<bool>,
    items: Option<super::result::Items>,
    release_may_call: bool,
    fresh_container: bool,
    length: Option<u64>,
    element: Option<ResultId>,
    publication_release_stable: Option<bool>,
}

impl Normal {
    fn of(kind: Kind) -> Self {
        Normal {
            kind,
            truth: None,
            items: None,
            release_may_call: true,
            fresh_container: false,
            length: None,
            element: None,
            publication_release_stable: None,
        }
    }

    fn make(self, results: &mut Results) -> ResultId {
        let mut fields = results.fields();
        fields.truth = self.truth;
        fields.kind = self.kind;
        fields.evaluation_required = true;
        fields.items = self.items;
        fields.release_may_call = self.release_may_call;
        fields.fresh_container = self.fresh_container;
        fields.length = self.length;
        fields.element = self.element;
        fields.publication_release_stable = self.publication_release_stable;
        fields.identities = PythonIdentity::INERT_VALUE.mask();
        results.make(fields)
    }
}

/// `_empty_container`.
fn empty_container(results: &mut Results, kind: Kind) -> ResultId {
    let items = results.intern_items(Vec::new());
    Normal {
        truth: Some(false),
        items: Some(items),
        release_may_call: false,
        fresh_container: fresh(kind),
        length: Some(0),
        ..Normal::of(kind)
    }
    .make(results)
}

/// `_known_scalar_conversion`: a same-kind constructor keeps the exact value.
fn known_scalar_conversion(
    results: &mut Results,
    shape: BuiltinShape,
    argument: ResultId,
) -> Option<ResultId> {
    let data = results.get(argument);
    let value = data.value.as_ref()?.0.clone();
    let kind = constructed_kind(shape);
    if data.kind != kind
        || !matches!(
            shape,
            BuiltinShape::Bool
                | BuiltinShape::Int
                | BuiltinShape::Float
                | BuiltinShape::Complex
                | BuiltinShape::Str
                | BuiltinShape::Bytes
        )
    {
        return None;
    }
    Some(results.scalar(value, true))
}

/// `_plain_arguments`: positional and keyword results, or `None` when a
/// `*` or `**` expansion hides the argument list.
fn plain_arguments<'a>(arguments: &'a [Argument<'a>]) -> Option<&'a [Argument<'a>]> {
    let hidden = arguments
        .iter()
        .any(|argument| argument.starred || argument.keyword == Some(None));
    (!hidden).then_some(arguments)
}

fn positional<'a>(arguments: &'a [Argument<'a>]) -> Vec<Argument<'a>> {
    arguments
        .iter()
        .copied()
        .filter(|argument| argument.keyword.is_none())
        .collect()
}

fn keyword_count(arguments: &[Argument<'_>]) -> usize {
    arguments
        .iter()
        .filter(|argument| argument.keyword.is_some())
        .count()
}

/// `_range_result`.
fn range_result(results: &mut Results, positional: &[Argument<'_>], keywords: usize) -> ResultId {
    let opaque = |results: &mut Results| {
        Normal {
            release_may_call: false,
            ..Normal::of(Kind::Range)
        }
        .make(results)
    };
    if keywords != 0 || !(1..=3).contains(&positional.len()) {
        return opaque(results);
    }
    let mut values = Vec::with_capacity(3);
    for argument in positional {
        let data = results.get(argument.result);
        let value = match (&data.kind, data.value.as_ref().map(|key| &key.0)) {
            (Kind::Bool, Some(Scalar::Bool(flag))) => i128::from(*flag),
            (Kind::Int, Some(Scalar::Int(PyInt::Small(value)))) => i128::from(*value),
            _ => return opaque(results),
        };
        values.push(value);
    }
    let (start, stop, step) = match values.as_slice() {
        [stop] => (0, *stop, 1),
        [start, stop] => (*start, *stop, 1),
        [start, stop, step] => (*start, *stop, *step),
        _ => unreachable!("one to three arguments"),
    };
    if step == 0 {
        return opaque(results);
    }
    let nonempty = if step > 0 { start < stop } else { start > stop };
    let cardinality = if !nonempty {
        0
    } else if step > 0 {
        1 + (stop - 1 - start) / step
    } else {
        1 + (start - 1 - stop) / -step
    };
    Normal {
        truth: Some(nonempty),
        release_may_call: false,
        // `len` is bounded by Py_ssize_t: keep only the range portable to
        // 32- and 64-bit targets.
        length: (cardinality < (1 << 31)).then_some(cardinality as u64),
        ..Normal::of(Kind::Range)
    }
    .make(results)
}

/// `_result_shape`.
fn result_shape(
    results: &mut Results,
    shape: BuiltinShape,
    arguments: Option<&[Argument<'_>]>,
) -> ResultId {
    let kind = constructed_kind(shape);
    let Some(arguments) = arguments else {
        return Normal {
            release_may_call: !reference_free(kind),
            fresh_container: fresh(kind),
            ..Normal::of(kind)
        }
        .make(results);
    };
    let positional = positional(arguments);
    let keywords = keyword_count(arguments);
    if shape == BuiltinShape::Len {
        if positional.len() == 1
            && keywords == 0
            && let Some(length) = results.get(positional[0].result).length
        {
            return results.scalar(Scalar::Int(PyInt::Small(length as i64)), true);
        }
        return Normal {
            release_may_call: false,
            ..Normal::of(Kind::Int)
        }
        .make(results);
    }
    if shape == BuiltinShape::Range {
        return range_result(results, &positional, keywords);
    }
    if positional.is_empty() && keywords == 0 {
        let value = match shape {
            BuiltinShape::Bool => Some(Scalar::Bool(false)),
            BuiltinShape::Int => Some(Scalar::Int(PyInt::Small(0))),
            BuiltinShape::Float => Some(Scalar::Float(0.0)),
            BuiltinShape::Complex => Some(Scalar::Complex(0.0, 0.0)),
            BuiltinShape::Str => Some(Scalar::Str("".into())),
            BuiltinShape::Bytes => Some(Scalar::Bytes(Box::default())),
            _ => None,
        };
        return match value {
            Some(value) => results.scalar(value, true),
            None => empty_container(results, kind),
        };
    }
    if positional.len() == 1 && keywords == 0 {
        let argument = positional[0].result;
        if let Some(converted) = known_scalar_conversion(results, shape, argument) {
            return converted;
        }
        let data = results.get(argument).clone();
        if shape == BuiltinShape::Bool
            && let Some(truth) = data.truth
        {
            return results.scalar(Scalar::Bool(truth), true);
        }
        let copies = matches!(
            shape,
            BuiltinShape::Tuple | BuiltinShape::List | BuiltinShape::Set | BuiltinShape::Frozenset
        );
        if copies
            && matches!(
                data.kind,
                Kind::Tuple
                    | Kind::List
                    | Kind::Set
                    | Kind::Frozenset
                    | Kind::Dict
                    | Kind::Str
                    | Kind::Bytes
                    | Kind::Bytearray
                    | Kind::Range
            )
        {
            let ordered = matches!(shape, BuiltinShape::Tuple | BuiltinShape::List)
                && matches!(data.kind, Kind::Tuple | Kind::List);
            let element = results.iterable_element(argument);
            return Normal {
                truth: data.truth,
                items: if ordered { data.items } else { None },
                release_may_call: data.release_may_call,
                fresh_container: matches!(shape, BuiltinShape::List | BuiltinShape::Set),
                length: if matches!(shape, BuiltinShape::Tuple | BuiltinShape::List) {
                    data.length
                } else if data.truth == Some(false) {
                    Some(0)
                } else {
                    None
                },
                element,
                publication_release_stable: (shape == BuiltinShape::Tuple
                    && data.kind == Kind::Tuple
                    && data.items.is_none())
                .then_some(data.publication_release_stable),
                ..Normal::of(kind)
            }
            .make(results);
        }
        if copies {
            let element = results.iterable_element(argument);
            let element = element.map(|element| results.without_value_facts(element));
            return Normal {
                fresh_container: matches!(shape, BuiltinShape::List | BuiltinShape::Set),
                element,
                ..Normal::of(kind)
            }
            .make(results);
        }
    }
    if shape == BuiltinShape::Dict && positional.is_empty() {
        let release_may_call = arguments
            .iter()
            .any(|argument| results.get(argument.result).release_may_call);
        return Normal {
            truth: Some(keywords != 0),
            release_may_call,
            fresh_container: true,
            length: Some(keywords as u64),
            ..Normal::of(Kind::Dict)
        }
        .make(results);
    }
    Normal {
        release_may_call: !reference_free(kind),
        fresh_container: fresh(kind),
        ..Normal::of(kind)
    }
    .make(results)
}

/// `_callback_free_invocation`.
fn callback_free(
    results: &Results,
    shape: BuiltinShape,
    arguments: Option<&[Argument<'_>]>,
) -> bool {
    let Some(arguments) = arguments else {
        return false;
    };
    let positional = positional(arguments);
    let keywords: Vec<Argument<'_>> = arguments
        .iter()
        .copied()
        .filter(|argument| argument.keyword.is_some())
        .collect();
    let kind = |argument: &Argument<'_>| results.get(argument.result).kind;
    if shape == BuiltinShape::Len {
        return positional.len() == 1
            && keywords.is_empty()
            && scalar_or_container(kind(&positional[0]));
    }
    if shape == BuiltinShape::Range {
        return keywords.is_empty()
            && (1..=3).contains(&positional.len())
            && positional
                .iter()
                .all(|argument| matches!(kind(argument), Kind::Bool | Kind::Int));
    }
    if positional.is_empty() && keywords.is_empty() {
        return true;
    }
    if shape == BuiltinShape::Dict && positional.is_empty() {
        return true;
    }
    if shape == BuiltinShape::Dict
        && positional.len() == 1
        && keywords.is_empty()
        && kind(&positional[0]) == Kind::Dict
    {
        return true;
    }
    let text = |kind: Kind| matches!(kind, Kind::Str | Kind::Bytes | Kind::Bytearray);
    let integral = |kind: Kind| matches!(kind, Kind::Bool | Kind::Int);
    if shape == BuiltinShape::Int
        && positional.len() == 2
        && keywords.is_empty()
        && text(kind(&positional[0]))
        && integral(kind(&positional[1]))
    {
        return true;
    }
    if shape == BuiltinShape::Int
        && positional.len() == 1
        && keywords.len() == 1
        && keywords[0].keyword == Some(Some("base"))
        && text(kind(&positional[0]))
        && integral(kind(&keywords[0]))
    {
        return true;
    }
    if shape == BuiltinShape::Complex
        && positional.len() == 2
        && keywords.is_empty()
        && positional
            .iter()
            .all(|argument| matches!(kind(argument), Kind::Bool | Kind::Int | Kind::Float))
    {
        return true;
    }
    if positional.len() == 1 && keywords.is_empty() {
        let argument = kind(&positional[0]);
        let accepted = match shape {
            BuiltinShape::Bool => scalar_or_container(argument),
            BuiltinShape::Int | BuiltinShape::Float | BuiltinShape::Complex => matches!(
                argument,
                Kind::Bool
                    | Kind::Int
                    | Kind::Float
                    | Kind::Complex
                    | Kind::Str
                    | Kind::Bytes
                    | Kind::Bytearray
            ),
            BuiltinShape::Str => {
                scalar_kind(argument) || matches!(argument, Kind::Bytearray | Kind::Range)
            }
            BuiltinShape::Bytes | BuiltinShape::Bytearray => {
                matches!(
                    argument,
                    Kind::Bool | Kind::Int | Kind::Bytes | Kind::Bytearray | Kind::Range
                )
            }
            BuiltinShape::Tuple | BuiltinShape::List => scalar_or_container(argument),
            BuiltinShape::Set | BuiltinShape::Frozenset => results
                .get(positional[0].result)
                .items
                .is_some_and(|items| {
                    results
                        .item_list(items)
                        .iter()
                        .all(|item| scalar_kind(results.get(item.result).kind))
                }),
            _ => false,
        };
        if accepted {
            return true;
        }
    }
    false
}

/// `_invocation_effects`.
fn invocation_effects(
    results: &Results,
    shape: BuiltinShape,
    arguments: Option<&[Argument<'_>]>,
) -> PythonEffectMask {
    let mut effects = PYTHON_EFFECT_RAISES;
    if shape != BuiltinShape::Len {
        effects |= PYTHON_EFFECT_ALLOCATES;
    }
    if callback_free(results, shape, arguments) {
        return effects;
    }
    effects | PYTHON_EFFECT_EXECUTES_ARBITRARY_PYTHON | PYTHON_EFFECT_INVOKES_ITERATION_CALLBACK
}

/// `_text_result_may_be_strict_subclass`.
fn text_may_be_subclass(results: &Results, arguments: Option<&[Argument<'_>]>) -> bool {
    let Some(arguments) = arguments else {
        return true;
    };
    let positional = positional(arguments);
    let keywords = keyword_count(arguments);
    if positional.len() == 1 && keywords == 0 {
        return results.get(positional[0].result).kind == Kind::Unknown;
    }
    if matches!(positional.len(), 2 | 3) && keywords == 0 {
        // Dynamic codecs can return strict str and bytes subclasses.
        return true;
    }
    !positional.is_empty()
        && arguments
            .iter()
            .any(|argument| matches!(argument.keyword, Some(Some("encoding" | "errors"))))
}

/// `builtin_call_shape`: the normal result and invocation effects of a call
/// to an exact shape builtin.
pub fn builtin_call_shape(
    results: &mut Results,
    shape: BuiltinShape,
    arguments: &[Argument<'_>],
) -> CallShape {
    if shape == BuiltinShape::Open {
        return builtin_open_shape(results, arguments);
    }
    let plain = plain_arguments(arguments);
    let (minimum, maximum) = match shape {
        BuiltinShape::Bool | BuiltinShape::Float => (0, 1),
        BuiltinShape::Int | BuiltinShape::Complex => (0, 2),
        BuiltinShape::Str | BuiltinShape::Bytes | BuiltinShape::Bytearray => (0, 3),
        BuiltinShape::Tuple
        | BuiltinShape::List
        | BuiltinShape::Set
        | BuiltinShape::Frozenset
        | BuiltinShape::Dict => (0, 1),
        BuiltinShape::Range => (1, 3),
        BuiltinShape::Len => (1, 1),
        BuiltinShape::Open => unreachable!("open has its own shape"),
    };
    let positional_count = arguments
        .iter()
        .filter(|argument| argument.keyword.is_none())
        .count();
    let specialization_valid = plain.is_some()
        && keyword_count(arguments) == 0
        && (minimum..=maximum).contains(&positional_count);
    let invocation_effects = invocation_effects(results, shape, plain);
    let mut result = result_shape(results, shape, plain);
    if matches!(
        shape,
        BuiltinShape::Tuple
            | BuiltinShape::List
            | BuiltinShape::Set
            | BuiltinShape::Frozenset
            | BuiltinShape::Dict
    ) {
        // Constructor provenance includes inputs whose contents the result
        // graph cannot retain.
        let mut fields = results.fields_of(result);
        for argument in arguments {
            let data = results.get(argument.result).clone();
            fields.exposed_deferred =
                results.union_deferred(fields.exposed_deferred, data.exposed_deferred);
            fields.exposes_module_globals |= data.exposes_module_globals;
        }
        result = results.make(fields);
    }
    if matches!(shape, BuiltinShape::Str | BuiltinShape::Bytes)
        && text_may_be_subclass(results, plain)
    {
        // `__str__` and `__bytes__` may return strict subclasses.
        result = results.unknown;
    }
    // A copied tuple or list roots every referent of its argument.
    let retained = if specialization_valid
        && matches!(shape, BuiltinShape::Tuple | BuiltinShape::List)
        && arguments.len() == 1
        && matches!(
            results.get(arguments[0].result).kind,
            Kind::Tuple | Kind::List
        ) {
        ArgumentSet::of(&[0])
    } else {
        ArgumentSet::EMPTY
    };
    CallShape {
        result,
        invocation_effects,
        specialization_valid,
        retained,
    }
}

/// `_builtin_open_shape`.
fn builtin_open_shape(results: &mut Results, arguments: &[Argument<'_>]) -> CallShape {
    let effects = PYTHON_EFFECT_ALLOCATES
        | PYTHON_EFFECT_READS_OBJECT_STATE
        | PYTHON_EFFECT_EXECUTES_ARBITRARY_PYTHON
        | PYTHON_EFFECT_RAISES;
    let unknown = CallShape {
        result: results.unknown,
        invocation_effects: effects,
        specialization_valid: false,
        retained: ArgumentSet::EMPTY,
    };
    let Some(plain) = plain_arguments(arguments) else {
        return unknown;
    };
    let positional = positional(plain);
    let keyword = |name: &str| {
        plain
            .iter()
            .find(|argument| argument.keyword == Some(Some(name)))
            .map(|argument| argument.result)
    };
    let file = positional
        .first()
        .map(|argument| argument.result)
        .or_else(|| keyword("file"));
    if file.is_none() {
        return unknown;
    }
    let mode_result = positional
        .get(1)
        .map(|argument| argument.result)
        .or_else(|| keyword("mode"));
    let mode: Option<String> = match mode_result {
        None => Some("r".into()),
        Some(result) => {
            let data = results.get(result);
            match (&data.kind, data.value.as_ref().map(|key| &key.0)) {
                (Kind::Str, Some(Scalar::Str(mode))) => mode.as_utf8().map(str::to_owned),
                _ => None,
            }
        }
    };
    let result = match mode {
        Some(mode) => {
            let mut fields = results.fields();
            fields.kind = if mode.contains('b') {
                Kind::FileBytes
            } else {
                Kind::FileText
            };
            fields.evaluation_required = true;
            fields.release_may_call = true;
            fields.identities = OTHER_IDENTITY;
            results.make(fields)
        }
        None => results.unknown,
    };
    // `open` always emits its audit event, so its shape is independent of
    // callback freedom.
    CallShape {
        result,
        invocation_effects: effects,
        specialization_valid: false,
        retained: ArgumentSet::EMPTY,
    }
}

/// `BuiltinMethodCallShape`: the normal result and receiver lifetime of a
/// call to an exact builtin method.
#[derive(Clone, Copy, Debug)]
pub struct MethodShape {
    pub result: ResultId,
    pub invocation_effects: PythonEffectMask,
    pub argument_effects: PythonEffectMask,
    /// The receiver after the call, when the call proves it.
    pub receiver_after: Option<ResultId>,
    pub specialization_valid: bool,
    /// The arguments the receiver stores: their release runs no Python.
    pub retained: ArgumentSet,
}

/// `_RELEASE_CALLBACK_EFFECTS`.
const RELEASE_CALLBACK_EFFECTS: PythonEffectMask =
    crate::effects_generated::PYTHON_EFFECT_RELEASES_REFERENCE
        | crate::effects_generated::PYTHON_EFFECT_RUNS_FINALIZER
        | crate::effects_generated::PYTHON_EFFECT_RUNS_WEAKREF_CALLBACK;

/// Retained split facts are bounded in items and copied text.
const MAX_SPLIT_FACT_ITEMS: usize = 32;
const MAX_TEXT_FACT_LENGTH: usize = 4096;

/// `_joined_element_result`.
fn joined_element(
    results: &mut Results,
    receiver: ResultId,
    incoming: Option<ResultId>,
) -> Option<ResultId> {
    let current = results.iterable_element(receiver);
    if results.get(receiver).truth == Some(false) {
        return incoming;
    }
    if current.is_none() && incoming.is_none() {
        return None;
    }
    let unknown = results.unknown;
    Some(results.join(&[current.unwrap_or(unknown), incoming.unwrap_or(unknown)]))
}

/// `_receiver_with_element`.
fn receiver_with_element(
    results: &mut Results,
    receiver: ResultId,
    element: Option<ResultId>,
    release_may_call: bool,
) -> ResultId {
    let data = results.get(receiver).clone();
    let mut fields = results.fields();
    fields.kind = data.kind;
    fields.evaluation_required = data.evaluation_required;
    fields.release_may_call = release_may_call;
    fields.element = element;
    fields.publication_release_stable = Some(data.publication_release_stable);
    fields.identities = data.identities;
    fields.exposes_module_globals = data.exposes_module_globals;
    fields.exposed_deferred = data.exposed_deferred;
    results.make(fields)
}

fn safe_comparison_kind(kind: Kind) -> bool {
    scalar_kind(kind) || kind == Kind::Range
}

/// `_comparison_callback_free`.
fn comparison_callback_free(
    results: &mut Results,
    receiver: ResultId,
    argument: Option<ResultId>,
) -> bool {
    let element = results.iterable_element(receiver);
    match (element, argument) {
        (Some(element), Some(argument)) => {
            safe_comparison_kind(results.get(element).kind)
                && safe_comparison_kind(results.get(argument).kind)
        }
        _ => false,
    }
}

/// `_dict_lookup_callback_free`.
fn dict_lookup_callback_free(
    results: &mut Results,
    receiver: ResultId,
    key: Option<ResultId>,
) -> bool {
    let Some(key) = key else {
        return false;
    };
    if !safe_comparison_kind(results.get(key).kind) {
        return false;
    }
    let element = results.iterable_element(receiver);
    results.get(receiver).truth == Some(false)
        || element.is_some_and(|element| safe_comparison_kind(results.get(element).kind))
}

/// `_index_callback_free`.
fn index_callback_free(results: &Results, result: Option<ResultId>) -> bool {
    result.is_some_and(|result| matches!(results.get(result).kind, Kind::Bool | Kind::Int))
}

/// `_iteration_callback_free`.
fn iteration_callback_free(results: &Results, result: ResultId) -> bool {
    matches!(
        results.get(result).kind,
        Kind::Str
            | Kind::Bytes
            | Kind::Bytearray
            | Kind::Tuple
            | Kind::List
            | Kind::Set
            | Kind::Frozenset
            | Kind::Dict
            | Kind::Range
    )
}

/// `_buffer_argument_callback_free`: buffer acquisition cannot reach PEP 688
/// hooks.
fn buffer_argument_callback_free(
    results: &mut Results,
    result: ResultId,
    tuple_items: bool,
) -> bool {
    let kind = results.get(result).kind;
    if kind == Kind::Unknown {
        return false;
    }
    if !tuple_items || kind != Kind::Tuple {
        return true;
    }
    let element = results.iterable_element(result);
    results.get(result).truth == Some(false)
        || element.is_some_and(|element| results.get(element).kind != Kind::Unknown)
}

/// `_split_items`: the parts of a static `str.split`/`bytes.split`.
fn split_items(
    results: &mut Results,
    receiver: ResultId,
    separator: Option<ResultId>,
    maxsplit: Option<ResultId>,
) -> Option<super::result::Items> {
    let text = results.get(receiver).value.as_ref()?.0.clone();
    let delimiter = match separator {
        Some(separator) => match &results.get(separator).value.as_ref()?.0 {
            Scalar::None => None,
            value => Some(value.clone()),
        },
        None => None,
    };
    let count: i64 = match maxsplit {
        Some(maxsplit) => match &results.get(maxsplit).value.as_ref()?.0 {
            Scalar::Int(PyInt::Small(value)) => *value,
            Scalar::Bool(flag) => i64::from(*flag),
            _ => return None,
        },
        None => -1,
    };
    // Keep the ssize_t conversion and its errors at run time on every target.
    if !(-(1i64 << 31)..(1i64 << 31)).contains(&count) {
        return None;
    }
    let limit = MAX_SPLIT_FACT_ITEMS;
    let bounded = if count < 0 {
        limit
    } else {
        (count as usize).min(limit)
    };
    let parts: Vec<Scalar> = match (&text, &delimiter) {
        (Scalar::Str(text), None) => {
            if text.len() > MAX_TEXT_FACT_LENGTH {
                return None;
            }
            python_whitespace_split(text, bounded)
                .into_iter()
                .map(Scalar::Str)
                .collect()
        }
        (Scalar::Str(text), Some(Scalar::Str(delimiter))) => {
            if text.len() > MAX_TEXT_FACT_LENGTH || delimiter.is_empty() {
                return None;
            }
            bytes_split(
                text.as_surrogatepass_bytes(),
                delimiter.as_surrogatepass_bytes(),
                bounded,
            )
            .into_iter()
            .map(|part| {
                Scalar::Str(
                    crate::PythonString::from_utf8_surrogatepass(part)
                        .expect("a complete encoded delimiter bounds Python code points"),
                )
            })
            .collect()
        }
        (Scalar::Bytes(text), None) => {
            if text.len() > MAX_TEXT_FACT_LENGTH {
                return None;
            }
            bytes_whitespace_split(text, bounded)
                .into_iter()
                .map(|part| Scalar::Bytes(part.into()))
                .collect()
        }
        (Scalar::Bytes(text), Some(Scalar::Bytes(delimiter))) => {
            if text.len() > MAX_TEXT_FACT_LENGTH || delimiter.is_empty() {
                return None;
            }
            bytes_split(text, delimiter, bounded)
                .into_iter()
                .map(|part| Scalar::Bytes(part.into()))
                .collect()
        }
        _ => return None,
    };
    if parts.len() > limit {
        return None;
    }
    let items = parts
        .into_iter()
        .map(|part| super::result::Item {
            result: results.scalar(part, false),
            expanded: false,
        })
        .collect();
    Some(results.intern_items(items))
}

/// `str.isspace` for one character: Unicode whitespace plus the four
/// information separators U+001C..U+001F that Python also counts.
fn python_space(point: u32) -> bool {
    char::from_u32(point).is_some_and(|c| c.is_whitespace() || ('\u{1c}'..='\u{1f}').contains(&c))
}

/// `str.split(None, maxsplit)`: runs of Unicode whitespace separate parts.
fn python_whitespace_split(
    text: &crate::PythonString,
    maxsplit: usize,
) -> Vec<crate::PythonString> {
    let bytes = text.as_surrogatepass_bytes();
    let mut points = text.code_point_ranges().peekable();
    let mut parts = Vec::new();
    loop {
        while points.next_if(|&(_, point)| python_space(point)).is_some() {}
        let Some((first, _)) = points.peek() else {
            break;
        };
        let start = first.start;
        let end = if parts.len() == maxsplit {
            bytes.len()
        } else {
            points
                .find(|&(_, point)| python_space(point))
                .map_or(bytes.len(), |(range, _)| range.start)
        };
        parts.push(
            crate::PythonString::from_utf8_surrogatepass(&bytes[start..end])
                .expect("whitespace bounds Python code points"),
        );
        if end == bytes.len() {
            break;
        }
    }
    parts
}

/// `bytes.split(None, maxsplit)`: runs of ASCII whitespace separate parts.
fn bytes_whitespace_split(text: &[u8], maxsplit: usize) -> Vec<Vec<u8>> {
    let space = |byte: &u8| matches!(byte, b' ' | b'\t' | b'\n' | b'\r' | 0x0b | 0x0c);
    let mut parts = Vec::new();
    let mut start = 0;
    while start < text.len() && space(&text[start]) {
        start += 1;
    }
    while start < text.len() {
        if parts.len() == maxsplit {
            parts.push(text[start..].to_vec());
            return parts;
        }
        let mut end = start;
        while end < text.len() && !space(&text[end]) {
            end += 1;
        }
        parts.push(text[start..end].to_vec());
        start = end;
        while start < text.len() && space(&text[start]) {
            start += 1;
        }
    }
    parts
}

/// `bytes.split(sep, maxsplit)`.
fn bytes_split<'a>(text: &'a [u8], delimiter: &[u8], maxsplit: usize) -> Vec<&'a [u8]> {
    let mut parts = Vec::new();
    let mut start = 0;
    let mut index = 0;
    while index + delimiter.len() <= text.len() && parts.len() < maxsplit {
        if &text[index..index + delimiter.len()] == delimiter {
            parts.push(&text[start..index]);
            index += delimiter.len();
            start = index;
        } else {
            index += 1;
        }
    }
    parts.push(&text[start..]);
    parts
}

/// `builtin_method_call_shape`: classify a call of an exact builtin method
/// (`receiver.method(...)`), or `None` when the receiver kind or method has
/// no catalogued shape.
pub fn builtin_method_call_shape(
    results: &mut Results,
    receiver: ResultId,
    method: &str,
    arguments: &[Argument<'_>],
) -> Option<MethodShape> {
    use crate::effects_generated::{
        PYTHON_EFFECT_INVOKES_COMPARISON_CALLBACK as COMPARISON,
        PYTHON_EFFECT_WRITES_OBJECT_STATE as WRITES,
    };
    if arguments
        .iter()
        .any(|argument| argument.starred || argument.keyword == Some(None))
    {
        return None;
    }
    let positional: Vec<ResultId> = arguments
        .iter()
        .filter(|argument| argument.keyword.is_none())
        .map(|argument| argument.result)
        .collect();
    let keywords: Vec<(&str, ResultId)> = arguments
        .iter()
        .filter_map(|argument| match argument.keyword {
            Some(Some(name)) => Some((name, argument.result)),
            _ => None,
        })
        .collect();
    let keyword = |name: &str| {
        keywords
            .iter()
            .find(|(key, _)| *key == name)
            .map(|(_, value)| *value)
    };
    let no_keywords = keywords.is_empty();
    let inert_none = results.scalar(Scalar::None, true);
    let inert_int = Normal {
        release_may_call: false,
        ..Normal::of(Kind::Int)
    }
    .make(results);
    let inert_bool = Normal {
        release_may_call: false,
        ..Normal::of(Kind::Bool)
    }
    .make(results);
    let base = PYTHON_EFFECT_READS_OBJECT_STATE | PYTHON_EFFECT_RAISES;
    let shape = |results: &mut Results,
                 result: ResultId,
                 effects: PythonEffectMask,
                 receiver_after: Option<ResultId>,
                 valid: bool,
                 publishes: bool|
     -> MethodShape {
        if !valid {
            return MethodShape {
                result: results.unknown,
                invocation_effects: base,
                argument_effects: base,
                receiver_after: None,
                specialization_valid: false,
                retained: ArgumentSet::EMPTY,
            };
        }
        MethodShape {
            result,
            invocation_effects: effects,
            argument_effects: if publishes {
                effects
            } else {
                effects & !WRITES
            },
            receiver_after,
            specialization_valid: true,
            retained: ArgumentSet::EMPTY,
        }
    };
    let receiver_data = results.get(receiver).clone();
    let first = positional.first().copied();
    match receiver_data.kind {
        Kind::List => match method {
            "append" => {
                let valid = positional.len() == 1 && no_keywords;
                let after = first.map(|incoming| {
                    let element = joined_element(results, receiver, Some(incoming));
                    let release =
                        receiver_data.release_may_call || results.get(incoming).release_may_call;
                    receiver_with_element(results, receiver, element, release)
                });
                let mut appended = shape(
                    results,
                    inert_none,
                    base | PYTHON_EFFECT_ALLOCATES | WRITES,
                    after,
                    valid,
                    true,
                );
                if valid {
                    appended.retained = ArgumentSet::of(&[0]);
                }
                return Some(appended);
            }
            "insert" => {
                let valid = positional.len() == 2 && no_keywords;
                let callback_free = !positional.is_empty() && index_callback_free(results, first);
                let mut effects = base | WRITES | PYTHON_EFFECT_ALLOCATES;
                if !callback_free {
                    effects |= PYTHON_EFFECT_EXECUTES_ARBITRARY_PYTHON;
                }
                let incoming = positional.get(1).copied();
                let after = match (callback_free, incoming) {
                    (true, Some(incoming)) => {
                        let element = joined_element(results, receiver, Some(incoming));
                        let release = receiver_data.release_may_call
                            || results.get(incoming).release_may_call;
                        Some(receiver_with_element(results, receiver, element, release))
                    }
                    _ => None,
                };
                let mut inserted = shape(results, inert_none, effects, after, valid, true);
                if valid {
                    inserted.retained = ArgumentSet::of(&[1]);
                }
                return Some(inserted);
            }
            "extend" => {
                let valid = positional.len() == 1 && no_keywords;
                let source = first.unwrap_or(results.unknown);
                let incoming = results.iterable_element(source);
                let callback_free = iteration_callback_free(results, source);
                let mut effects = base | PYTHON_EFFECT_ALLOCATES | WRITES;
                if !callback_free {
                    effects |= PYTHON_EFFECT_EXECUTES_ARBITRARY_PYTHON
                        | PYTHON_EFFECT_INVOKES_ITERATION_CALLBACK;
                }
                let after = if callback_free {
                    let element = joined_element(results, receiver, incoming);
                    let release = receiver_data.release_may_call
                        || results.get(source).truth != Some(false)
                            && incoming
                                .is_none_or(|incoming| results.get(incoming).release_may_call);
                    Some(receiver_with_element(results, receiver, element, release))
                } else {
                    None
                };
                return Some(shape(results, inert_none, effects, after, valid, false));
            }
            "remove" => {
                let valid = positional.len() == 1 && no_keywords;
                let safe =
                    !positional.is_empty() && comparison_callback_free(results, receiver, first);
                let element = results.iterable_element(receiver);
                let release_safe = receiver_data.truth == Some(false)
                    || element.is_some_and(|element| !results.get(element).release_may_call);
                let mut effects = base | WRITES;
                if !safe {
                    effects |= PYTHON_EFFECT_EXECUTES_ARBITRARY_PYTHON | COMPARISON;
                }
                if !release_safe {
                    effects |= RELEASE_CALLBACK_EFFECTS;
                }
                let after = (safe && release_safe).then(|| {
                    receiver_with_element(
                        results,
                        receiver,
                        element,
                        receiver_data.release_may_call,
                    )
                });
                return Some(shape(results, inert_none, effects, after, valid, false));
            }
            "count" | "index" => {
                let valid = no_keywords
                    && if method == "count" {
                        positional.len() == 1
                    } else {
                        (1..=3).contains(&positional.len())
                    };
                let mut safe =
                    !positional.is_empty() && comparison_callback_free(results, receiver, first);
                if method == "index" {
                    safe &= positional[1.min(positional.len())..]
                        .iter()
                        .all(|bound| index_callback_free(results, Some(*bound)));
                }
                let mut effects = base;
                if !safe {
                    effects |= PYTHON_EFFECT_EXECUTES_ARBITRARY_PYTHON | COMPARISON;
                }
                return Some(shape(results, inert_int, effects, None, valid, false));
            }
            "pop" => {
                let valid = positional.len() <= 1 && no_keywords;
                let callback_free = positional.is_empty() || index_callback_free(results, first);
                let element = results
                    .iterable_element(receiver)
                    .unwrap_or(results.unknown);
                let mut effects = base | WRITES;
                if !callback_free {
                    effects |= PYTHON_EFFECT_EXECUTES_ARBITRARY_PYTHON;
                }
                let result = if callback_free {
                    results.for_publication(element)
                } else {
                    results.without_value_facts(element)
                };
                let after = callback_free.then(|| {
                    let element = results.iterable_element(receiver);
                    receiver_with_element(
                        results,
                        receiver,
                        element,
                        receiver_data.release_may_call,
                    )
                });
                return Some(shape(results, result, effects, after, valid, false));
            }
            "clear" => {
                let valid = positional.is_empty() && no_keywords;
                let element = results.iterable_element(receiver);
                let release_safe = receiver_data.truth == Some(false)
                    || element.is_some_and(|element| !results.get(element).release_may_call);
                let mut effects = base | WRITES;
                if !release_safe {
                    effects |= RELEASE_CALLBACK_EFFECTS;
                }
                let after =
                    release_safe.then(|| receiver_with_element(results, receiver, None, false));
                return Some(shape(results, inert_none, effects, after, valid, false));
            }
            "reverse" => {
                let valid = positional.is_empty() && no_keywords;
                let element = results.iterable_element(receiver);
                let after = receiver_with_element(
                    results,
                    receiver,
                    element,
                    receiver_data.release_may_call,
                );
                return Some(shape(
                    results,
                    inert_none,
                    base | WRITES,
                    Some(after),
                    valid,
                    false,
                ));
            }
            _ => {}
        },
        Kind::Dict => {
            let key = first;
            let safe = dict_lookup_callback_free(results, receiver, key);
            if let Some(lookup) = DictLookup::from_source(method)
                && let Some(key) = key
            {
                let valid = no_keywords && (1..=2).contains(&positional.len());
                let mutates = lookup != DictLookup::Get;
                let mut effects = base;
                if mutates {
                    effects |= WRITES;
                }
                if !safe {
                    effects |= PYTHON_EFFECT_EXECUTES_ARBITRARY_PYTHON | COMPARISON;
                }
                let element = results.iterable_element(receiver);
                if lookup == DictLookup::Pop
                    && receiver_data.truth != Some(false)
                    && element.is_none_or(|element| results.get(element).release_may_call)
                {
                    effects |= RELEASE_CALLBACK_EFFECTS;
                }
                let default = positional.get(1).copied().unwrap_or(inert_none);
                let published = results.for_publication(default);
                let result = if receiver_data.truth == Some(false) && safe {
                    published
                } else {
                    let unknown = results.unknown;
                    let joined = results.join(&[published, unknown]);
                    let default_data = results.get(default).clone();
                    let mut fields = results.fields_of(joined);
                    fields.deferred = results
                        .union_deferred(receiver_data.exposed_deferred, default_data.deferred);
                    fields.exposes_module_globals =
                        receiver_data.exposes_module_globals || default_data.exposes_module_globals;
                    results.make(fields)
                };
                let mut after = None;
                if mutates && safe && effects & RELEASE_CALLBACK_EFFECTS == 0 {
                    let element = if lookup == DictLookup::Setdefault {
                        joined_element(results, receiver, Some(key))
                    } else {
                        element
                    };
                    let release = receiver_data.release_may_call
                        || lookup == DictLookup::Setdefault
                            && (results.get(key).release_may_call
                                || results.get(default).release_may_call);
                    let mut made = receiver_with_element(results, receiver, element, release);
                    if lookup == DictLookup::Setdefault {
                        let default_data = results.get(default).clone();
                        let mut fields = results.fields_of(made);
                        fields.exposed_deferred = results
                            .union_deferred(fields.exposed_deferred, default_data.exposed_deferred);
                        fields.exposes_module_globals |= default_data.exposes_module_globals;
                        made = results.make(fields);
                    }
                    after = Some(made);
                }
                let mut selected = shape(
                    results,
                    result,
                    effects,
                    after,
                    valid,
                    lookup == DictLookup::Setdefault,
                );
                // Setting a key of an empty dictionary roots both operands.
                if valid
                    && lookup == DictLookup::Setdefault
                    && receiver_data.truth == Some(false)
                    && safe
                {
                    selected.retained = ArgumentSet::ALL;
                }
                return Some(selected);
            }
            if matches!(method, "keys" | "values" | "items") {
                let valid = positional.is_empty() && no_keywords;
                let unknown = results.unknown;
                return Some(shape(results, unknown, base, None, valid, false));
            }
        }
        Kind::Tuple if matches!(method, "count" | "index") => {
            let valid = no_keywords
                && if method == "count" {
                    positional.len() == 1
                } else {
                    (1..=3).contains(&positional.len())
                };
            let mut callback_free =
                !positional.is_empty() && comparison_callback_free(results, receiver, first);
            if method == "index" {
                callback_free &= positional[1.min(positional.len())..]
                    .iter()
                    .all(|bound| index_callback_free(results, Some(*bound)));
            }
            let mut effects = base;
            if !callback_free {
                effects |= PYTHON_EFFECT_EXECUTES_ARBITRARY_PYTHON | COMPARISON;
            }
            return Some(shape(results, inert_int, effects, None, valid, false));
        }
        Kind::Str | Kind::Bytes | Kind::Bytearray => {
            let text_kind = receiver_data.kind;
            let binary = matches!(text_kind, Kind::Bytes | Kind::Bytearray);
            match method {
                "split" => {
                    let valid_keywords = keywords
                        .iter()
                        .all(|(name, _)| matches!(*name, "sep" | "maxsplit"));
                    let duplicates = !positional.is_empty() && keyword("sep").is_some()
                        || positional.len() > 1 && keyword("maxsplit").is_some();
                    let valid = positional.len() <= 2 && valid_keywords && !duplicates;
                    let maxsplit = positional.get(1).copied().or_else(|| keyword("maxsplit"));
                    let separator = first.or_else(|| keyword("sep"));
                    let mut effects = base | PYTHON_EFFECT_ALLOCATES;
                    if binary
                        && let Some(separator) = separator
                        && !buffer_argument_callback_free(results, separator, false)
                    {
                        effects |= PYTHON_EFFECT_EXECUTES_ARBITRARY_PYTHON;
                    }
                    if maxsplit.is_some() && !index_callback_free(results, maxsplit) {
                        effects |= PYTHON_EFFECT_EXECUTES_ARBITRARY_PYTHON;
                    }
                    let element = Normal {
                        release_may_call: false,
                        ..Normal::of(text_kind)
                    }
                    .make(results);
                    let items = if valid {
                        split_items(results, receiver, separator, maxsplit)
                    } else {
                        None
                    };
                    let length = items.map(|items| results.item_list(items).len() as u64);
                    let result = Normal {
                        items,
                        length,
                        truth: length.map(|length| length != 0),
                        release_may_call: results.get(element).release_may_call,
                        fresh_container: true,
                        element: Some(element),
                        ..Normal::of(Kind::List)
                    }
                    .make(results);
                    return Some(shape(results, result, effects, None, valid, false));
                }
                "strip" | "lstrip" | "rstrip" if text_kind == Kind::Str => {
                    let valid = no_keywords && positional.len() <= 1;
                    let mut result = Normal {
                        release_may_call: false,
                        ..Normal::of(Kind::Str)
                    }
                    .make(results);
                    let text = receiver_data.value.as_ref().map(|key| key.0.clone());
                    let characters = match first {
                        Some(first) => results
                            .get(first)
                            .value
                            .as_ref()
                            .map(|key| Some(key.0.clone())),
                        None => Some(None),
                    };
                    if valid
                        && let Some(Scalar::Str(text)) = text
                        && text.len() <= MAX_TEXT_FACT_LENGTH
                        && let Some(characters) = characters
                    {
                        let set: Option<Vec<u32>> = match &characters {
                            None => None,
                            Some(Scalar::Str(chars)) if chars.len() <= MAX_TEXT_FACT_LENGTH => {
                                Some(chars.code_points().collect())
                            }
                            Some(Scalar::None) => None,
                            Some(_) => {
                                return Some(shape(
                                    results,
                                    result,
                                    base | PYTHON_EFFECT_ALLOCATES,
                                    None,
                                    valid,
                                    false,
                                ));
                            }
                        };
                        let mut retained = text.code_point_ranges().filter_map(|(range, point)| {
                            let remove = match &set {
                                None => python_space(point),
                                Some(set) => set.contains(&point),
                            };
                            (!remove).then_some(range)
                        });
                        let bytes = text.as_surrogatepass_bytes();
                        let trimmed = retained.next().map_or(&[][..], |first| {
                            let start = if method == "rstrip" { 0 } else { first.start };
                            let end = if method == "lstrip" {
                                bytes.len()
                            } else {
                                retained.last().unwrap_or(first).end
                            };
                            &bytes[start..end]
                        });
                        let trimmed = crate::PythonString::from_utf8_surrogatepass(trimmed)
                            .expect("trim boundaries are Python code points");
                        result = results.scalar(Scalar::Str(trimmed), true);
                    }
                    return Some(shape(
                        results,
                        result,
                        base | PYTHON_EFFECT_ALLOCATES,
                        None,
                        valid,
                        false,
                    ));
                }
                "find" | "count" => {
                    let valid = no_keywords && (1..=3).contains(&positional.len());
                    let mut callback_free = !positional.is_empty()
                        && positional[1.min(positional.len())..]
                            .iter()
                            .all(|bound| index_callback_free(results, Some(*bound)));
                    if binary
                        && let Some(first) = first
                        && !buffer_argument_callback_free(results, first, false)
                    {
                        callback_free = false;
                    }
                    let mut effects = base;
                    if !callback_free {
                        effects |= PYTHON_EFFECT_EXECUTES_ARBITRARY_PYTHON;
                    }
                    return Some(shape(results, inert_int, effects, None, valid, false));
                }
                "startswith" | "endswith" => {
                    let valid = no_keywords && (1..=3).contains(&positional.len());
                    let mut callback_free = !positional.is_empty()
                        && positional[1.min(positional.len())..]
                            .iter()
                            .all(|bound| index_callback_free(results, Some(*bound)));
                    if binary
                        && let Some(first) = first
                        && !buffer_argument_callback_free(results, first, true)
                    {
                        callback_free = false;
                    }
                    let mut effects = base;
                    if !callback_free {
                        effects |= PYTHON_EFFECT_EXECUTES_ARBITRARY_PYTHON;
                    }
                    return Some(shape(results, inert_bool, effects, None, valid, false));
                }
                "replace" => {
                    let valid = no_keywords && (2..=3).contains(&positional.len());
                    let mut callback_free = positional.len() < 3
                        || index_callback_free(results, positional.get(2).copied());
                    if binary
                        && positional.iter().take(2).any(|argument| {
                            !buffer_argument_callback_free(results, *argument, false)
                        })
                    {
                        callback_free = false;
                    }
                    let mut effects = base | PYTHON_EFFECT_ALLOCATES;
                    if !callback_free {
                        effects |= PYTHON_EFFECT_EXECUTES_ARBITRARY_PYTHON;
                    }
                    let result = Normal {
                        release_may_call: false,
                        ..Normal::of(text_kind)
                    }
                    .make(results);
                    return Some(shape(results, result, effects, None, valid, false));
                }
                "join" => {
                    let valid = positional.len() == 1 && no_keywords;
                    let source = first.unwrap_or(results.unknown);
                    let incoming = results.iterable_element(source);
                    let iteration_free = iteration_callback_free(results, source);
                    let element_free = incoming.is_some_and(|incoming| {
                        if text_kind == Kind::Str {
                            results.get(incoming).kind == Kind::Str
                        } else {
                            buffer_argument_callback_free(results, incoming, false)
                        }
                    });
                    let mut effects = base | PYTHON_EFFECT_ALLOCATES;
                    if !(iteration_free && element_free) {
                        effects |= PYTHON_EFFECT_EXECUTES_ARBITRARY_PYTHON;
                        if !iteration_free {
                            effects |= PYTHON_EFFECT_INVOKES_ITERATION_CALLBACK;
                        }
                    }
                    let result = Normal {
                        release_may_call: false,
                        ..Normal::of(text_kind)
                    }
                    .make(results);
                    return Some(shape(results, result, effects, None, valid, false));
                }
                _ => {}
            }
        }
        _ => {}
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::PythonString;

    #[test]
    fn surrogate_strings_fold_split_and_strip_by_python_code_point() {
        let text = |points| Scalar::Str(PythonString::from_code_points(points));
        let points = |value: &Scalar| match value {
            Scalar::Str(text) => text.code_points().collect::<Vec<_>>(),
            _ => panic!("expected a known string, got {value:?}"),
        };
        let mut results = Results::new();
        let source = results.scalar(text(&[0xd800, 0x7c, 0xfffd]), false);
        let separator = results.scalar(Scalar::Str("|".into()), false);
        let parts = split_items(&mut results, source, Some(separator), None).unwrap();
        let values: Vec<_> = results
            .item_list(parts)
            .iter()
            .map(|part| points(&results.get(part.result).value.as_ref().unwrap().0))
            .collect();
        assert_eq!(values, [vec![0xd800], vec![0xfffd]]);

        let source = results.scalar(text(&[0x20, 0xd800, 0x1e, 0xfffd, 0x20]), false);
        let maxsplit = results.scalar(Scalar::Int(PyInt::Small(1)), false);
        let parts = split_items(&mut results, source, None, Some(maxsplit)).unwrap();
        let values: Vec<_> = results
            .item_list(parts)
            .iter()
            .map(|part| points(&results.get(part.result).value.as_ref().unwrap().0))
            .collect();
        assert_eq!(values, [vec![0xd800], vec![0xfffd, 0x20]]);

        let source = results.scalar(text(&[0xd800, 0xfffd, 0xdfff]), false);
        let remove = results.scalar(text(&[0xd800, 0xdfff]), false);
        for (method, expected) in [
            ("strip", &[0xfffd][..]),
            ("lstrip", &[0xfffd, 0xdfff]),
            ("rstrip", &[0xd800, 0xfffd]),
        ] {
            let shape = builtin_method_call_shape(
                &mut results,
                source,
                method,
                &[Argument {
                    keyword: None,
                    starred: false,
                    result: remove,
                }],
            )
            .unwrap();
            assert_eq!(
                points(&results.get(shape.result).value.as_ref().unwrap().0),
                expected
            );
        }
    }
}
