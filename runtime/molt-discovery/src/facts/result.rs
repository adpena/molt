//! `StaticExpressionResult` (static_truth.py): what the analysis knows about
//! one expression's normal result.
//!
//! Python builds a frozen object per result and compares results by a
//! semantic key plus their item and element edges. Here every result is
//! hash-consed into [`Results`]: equal results share one [`ResultId`], so the
//! semantic comparison is an id comparison and a result copies as a `u32`.
//! The constructor ([`Results::make`]) applies `__post_init__`'s
//! normalizations, so every stored result is canonical.

use std::collections::BTreeSet;
use std::hash::{Hash, Hasher};
use std::rc::Rc;

use crate::catalog_generated::OTHER_IDENTITY;
use crate::tree::SourceKey;
use crate::value::Scalar;
use molt_python_identity::{IdentityMask, PythonIdentity};

use super::intern::{Id, Interner};

/// `ExpressionKind`: the exact builtin type of a normal result, if known.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, PartialOrd, Ord)]
#[repr(u8)]
pub enum Kind {
    Unknown,
    NoneType,
    Bool,
    Int,
    Float,
    Complex,
    Str,
    Bytes,
    Bytearray,
    Tuple,
    List,
    Set,
    Frozenset,
    Dict,
    Range,
    FileText,
    FileBytes,
}

impl Kind {
    /// The Python spelling of the `ExpressionKind` literal.
    pub fn name(self) -> &'static str {
        match self {
            Self::Unknown => "unknown",
            Self::NoneType => "NoneType",
            Self::Bool => "bool",
            Self::Int => "int",
            Self::Float => "float",
            Self::Complex => "complex",
            Self::Str => "str",
            Self::Bytes => "bytes",
            Self::Bytearray => "bytearray",
            Self::Tuple => "tuple",
            Self::List => "list",
            Self::Set => "set",
            Self::Frozenset => "frozenset",
            Self::Dict => "dict",
            Self::Range => "range",
            Self::FileText => "file_text",
            Self::FileBytes => "file_bytes",
        }
    }

    /// The kind of a scalar value (`type(value).__name__`).
    pub fn of_scalar(value: &Scalar) -> Self {
        match value {
            Scalar::None => Self::NoneType,
            Scalar::Bool(_) => Self::Bool,
            Scalar::Int(_) => Self::Int,
            Scalar::Float(_) => Self::Float,
            Scalar::Complex(..) => Self::Complex,
            Scalar::Str(_) => Self::Str,
            Scalar::Bytes(_) => Self::Bytes,
        }
    }

    /// `_EXACT_SCALAR_EXPRESSION_KINDS`.
    pub fn is_exact_scalar(self) -> bool {
        matches!(
            self,
            Self::NoneType
                | Self::Bool
                | Self::Int
                | Self::Float
                | Self::Complex
                | Self::Str
                | Self::Bytes
        )
    }

    /// `_MUTABLE_EXPRESSION_KINDS`.
    pub fn is_mutable(self) -> bool {
        matches!(self, Self::Bytearray | Self::List | Self::Set | Self::Dict)
    }

    /// `_STABLE_LEAF_EXPRESSION_KINDS`.
    fn is_stable_leaf(self) -> bool {
        self.is_exact_scalar() || self == Self::Range
    }

    /// `_PUBLICATION_RELEASE_STABLE_LEAF_KINDS`.
    fn is_publication_release_stable_leaf(self) -> bool {
        self.is_stable_leaf() || self == Self::Bytearray
    }
}

/// A set of [`Kind`]s (`frozenset[ExpressionKind]`).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub struct KindSet(u32);

impl KindSet {
    pub const EMPTY: Self = Self(0);

    pub fn of(kind: Kind) -> Self {
        Self(1 << kind as u8)
    }

    pub fn insert(&mut self, kind: Kind) {
        self.0 |= 1 << kind as u8;
    }

    pub fn contains(self, kind: Kind) -> bool {
        self.0 & (1 << kind as u8) != 0
    }

    pub fn is_empty(self) -> bool {
        self.0 == 0
    }

    pub fn len(self) -> u32 {
        self.0.count_ones()
    }

    pub fn union(self, other: Self) -> Self {
        Self(self.0 | other.0)
    }

    pub fn intersection(self, other: Self) -> Self {
        Self(self.0 & other.0)
    }

    pub fn is_subset(self, other: Self) -> bool {
        self.0 & !other.0 == 0
    }

    /// The kinds in declaration order.
    pub fn iter(self) -> impl Iterator<Item = Kind> {
        ALL_KINDS
            .into_iter()
            .filter(move |kind| self.contains(*kind))
    }
}

const ALL_KINDS: [Kind; 17] = [
    Kind::Unknown,
    Kind::NoneType,
    Kind::Bool,
    Kind::Int,
    Kind::Float,
    Kind::Complex,
    Kind::Str,
    Kind::Bytes,
    Kind::Bytearray,
    Kind::Tuple,
    Kind::List,
    Kind::Set,
    Kind::Frozenset,
    Kind::Dict,
    Kind::Range,
    Kind::FileText,
    Kind::FileBytes,
];

const EXACT_SCALAR_KINDS: KindSet = KindSet(
    1 << Kind::NoneType as u8
        | 1 << Kind::Bool as u8
        | 1 << Kind::Int as u8
        | 1 << Kind::Float as u8
        | 1 << Kind::Complex as u8
        | 1 << Kind::Str as u8
        | 1 << Kind::Bytes as u8,
);

/// `SourceDemandPhase`, generated from the identity catalog.
pub use crate::catalog_generated::DemandPhase;

/// `DeferredExecution`: source code a value may run later, and why.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct Deferred {
    pub source: SourceKey,
    pub phase: DemandPhase,
    pub argument_call: Option<SourceKey>,
}

/// `ClassCallProof` bits.
pub const DEFAULT_CONSTRUCTOR: u8 = 1;
pub const DEFAULT_INIT_SUBCLASS: u8 = 2;
/// The value is a class the runtime itself defines: its metaclass is `type`
/// and it inherits `object.__init_subclass__`.
pub const NATIVE_CLASS: u8 = 4;
/// The value's type is a [`NATIVE_CLASS`].
pub const NATIVE_INSTANCE: u8 = 8;
/// The proofs a write to the class may end. Python code can write neither a
/// native class nor the type of a native value.
pub const MUTABLE_CLASS_PROOFS: u8 = DEFAULT_CONSTRUCTOR | DEFAULT_INIT_SUBCLASS;

pub type KeySet = Id<Box<[SourceKey]>>;
pub type DeferredSet = Id<Box<[Deferred]>>;
pub type Items = Id<Rc<[Item]>>;
pub type ResultId = Id<ResultData>;

/// The most members a closed string set keeps. A larger join is unknown, so
/// one value climbs at most this many steps in a loop.
const MAX_CLOSED_STRINGS: usize = 32;

/// The exact strings a value with no one known `value` may be (HF-1306).
///
/// `Closed` is complete: the value is an exact `str` equal to one member on
/// every path. `Witnessed` is not: a contextual activation saw its members,
/// and the value may be anything else. Witnesses add graph roots. They never
/// name what a computed name selects.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub(crate) enum StringSpellings {
    Unknown,
    Closed(Id<Box<[crate::PythonString]>>),
    Witnessed(Id<Box<[crate::PythonString]>>),
    Saturated,
}

/// `ExpressionSequenceItem`.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct Item {
    pub result: ResultId,
    pub expanded: bool,
}

/// A scalar keyed by `literal_identity_key`: same type and value, floats by
/// bits (the semantic key of `StaticExpressionResult.value`).
#[derive(Clone, Debug)]
pub struct LiteralKey(pub Scalar);

impl PartialEq for LiteralKey {
    fn eq(&self, other: &Self) -> bool {
        self.0.same_literal(&other.0)
    }
}
impl Eq for LiteralKey {}
impl Hash for LiteralKey {
    fn hash<H: Hasher>(&self, state: &mut H) {
        match &self.0 {
            Scalar::None => 0u8.hash(state),
            Scalar::Bool(value) => (1u8, value).hash(state),
            Scalar::Int(value) => (2u8, value).hash(state),
            Scalar::Float(value) => (3u8, value.to_bits()).hash(state),
            Scalar::Complex(real, imag) => (4u8, real.to_bits(), imag.to_bits()).hash(state),
            Scalar::Str(value) => (5u8, value).hash(state),
            Scalar::Bytes(value) => (6u8, value).hash(state),
        }
    }
}

/// One canonical result: the fields of `StaticExpressionResult` after
/// `__post_init__`. Build it with [`Results::make`].
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub struct ResultData {
    pub truth: Option<bool>,
    /// `value` when `value_known`.
    pub value: Option<LiteralKey>,
    pub(crate) strings: StringSpellings,
    pub kind: Kind,
    pub scalar_kinds: KindSet,
    pub evaluation_required: bool,
    pub items: Option<Items>,
    pub release_may_call: bool,
    pub fresh_container: bool,
    pub length: Option<u64>,
    pub element: Option<ResultId>,
    pub identities: IdentityMask,
    pub exposes_module_globals: bool,
    pub source_origins: KeySet,
    pub exposed_source_origins: KeySet,
    pub deferred: DeferredSet,
    pub exposed_deferred: DeferredSet,
    pub deferred_complete: bool,
    pub attribute_hooks: Option<DeferredSet>,
    pub instance_attribute_hooks: Option<DeferredSet>,
    pub class_call_proofs: u8,
    pub publication_release_stable: bool,
    pub recursively_stable: bool,
    /// A cut child (HF-1042): the summary of a subtree truncated at
    /// [`MAX_RESULT_HEIGHT`]. It stores no `element` or `items`; iterating or
    /// indexing it yields itself, and it carries every identity and
    /// provenance fact of the subtree it replaced.
    pub cut: bool,
}

/// The constructor arguments of `StaticExpressionResult`. `Default` is
/// `StaticExpressionResult()` (the unknown result).
#[derive(Clone, Debug)]
pub struct Fields {
    pub truth: Option<bool>,
    pub value: Option<Scalar>,
    pub(crate) strings: StringSpellings,
    pub kind: Kind,
    pub evaluation_required: bool,
    pub items: Option<Items>,
    pub release_may_call: bool,
    pub fresh_container: bool,
    pub length: Option<u64>,
    pub element: Option<ResultId>,
    pub identities: IdentityMask,
    pub exposes_module_globals: bool,
    pub source_origins: KeySet,
    pub exposed_source_origins: KeySet,
    pub deferred: DeferredSet,
    pub exposed_deferred: DeferredSet,
    pub deferred_complete: bool,
    pub attribute_hooks: Option<DeferredSet>,
    pub instance_attribute_hooks: Option<DeferredSet>,
    pub class_call_proofs: u8,
    pub scalar_kinds: KindSet,
    /// `_publication_release_stable`: `None` derives it from the graph.
    pub publication_release_stable: Option<bool>,
    /// Only [`Results::cut_of`] creates a cut; `fields_of` carries it so a
    /// rebuilt cut stays one. See [`ResultData::cut`].
    pub(crate) cut: bool,
}

/// One analysis's results and the sets they reference.
#[derive(Clone)]
pub struct Results {
    results: Interner<ResultData>,
    /// Structural height of each result, by `ResultId` index: 0 without
    /// children, else 1 + the tallest `element` or item. Derived from the
    /// children, so it lives beside the arena and stays out of hashing.
    heights: Vec<u8>,
    key_sets: Interner<Box<[SourceKey]>>,
    deferred_sets: Interner<Box<[Deferred]>>,
    items: Interner<Rc<[Item]>>,
    string_sets: Interner<Box<[crate::PythonString]>>,
    contextual_string_witnesses: bool,
    pub empty_keys: KeySet,
    pub empty_deferred: DeferredSet,
    pub unknown: ResultId,
}

impl Default for Results {
    fn default() -> Self {
        Self::new()
    }
}

impl Results {
    pub fn new() -> Self {
        let mut key_sets = Interner::default();
        let mut deferred_sets = Interner::default();
        let empty_keys = key_sets.intern(Box::default());
        let empty_deferred = deferred_sets.intern(Box::default());
        let mut results = Self {
            results: Interner::default(),
            heights: Vec::new(),
            key_sets,
            deferred_sets,
            items: Interner::default(),
            string_sets: Interner::default(),
            contextual_string_witnesses: false,
            empty_keys,
            empty_deferred,
            unknown: Id::placeholder(),
        };
        let fields = results.fields();
        results.unknown = results.make(fields);
        results
    }

    /// `StaticExpressionResult()`'s arguments, ready to override.
    pub fn fields(&self) -> Fields {
        Fields {
            truth: None,
            value: None,
            strings: StringSpellings::Unknown,
            kind: Kind::Unknown,
            evaluation_required: true,
            items: None,
            release_may_call: true,
            fresh_container: false,
            length: None,
            element: None,
            identities: OTHER_IDENTITY,
            exposes_module_globals: false,
            source_origins: self.empty_keys,
            exposed_source_origins: self.empty_keys,
            deferred: self.empty_deferred,
            exposed_deferred: self.empty_deferred,
            deferred_complete: false,
            attribute_hooks: None,
            instance_attribute_hooks: None,
            class_call_proofs: 0,
            scalar_kinds: KindSet::EMPTY,
            publication_release_stable: None,
            cut: false,
        }
    }

    /// The arguments that rebuild `result` (`dataclasses.replace` source).
    pub fn fields_of(&self, result: ResultId) -> Fields {
        let data = self.get(result);
        Fields {
            truth: data.truth,
            value: data.value.as_ref().map(|key| key.0.clone()),
            strings: data.strings,
            kind: data.kind,
            evaluation_required: data.evaluation_required,
            items: data.items,
            release_may_call: data.release_may_call,
            fresh_container: data.fresh_container,
            length: data.length,
            element: data.element,
            identities: data.identities,
            exposes_module_globals: data.exposes_module_globals,
            source_origins: data.source_origins,
            exposed_source_origins: data.exposed_source_origins,
            deferred: data.deferred,
            exposed_deferred: data.exposed_deferred,
            deferred_complete: data.deferred_complete,
            attribute_hooks: data.attribute_hooks,
            instance_attribute_hooks: data.instance_attribute_hooks,
            class_call_proofs: data.class_call_proofs,
            scalar_kinds: data.scalar_kinds,
            publication_release_stable: Some(data.publication_release_stable),
            cut: data.cut,
        }
    }

    pub fn get(&self, result: ResultId) -> &ResultData {
        self.results.get(result)
    }

    pub(crate) fn enable_contextual_string_witnesses(&mut self) {
        self.contextual_string_witnesses = true;
    }

    pub(crate) fn string_witnesses(&self, result: ResultId) -> &[crate::PythonString] {
        let data = self.get(result);
        if let Some(LiteralKey(Scalar::Str(text))) = &data.value {
            return std::slice::from_ref(text);
        }
        match data.strings {
            StringSpellings::Closed(set) | StringSpellings::Witnessed(set) => {
                self.string_sets.get(set)
            }
            StringSpellings::Unknown | StringSpellings::Saturated => &[],
        }
    }

    /// Every string the value may be, or `None` when it may be another value.
    /// A literal is its one-element set.
    pub(crate) fn closed_strings(&self, result: ResultId) -> Option<&[crate::PythonString]> {
        let data = self.get(result);
        if let Some(LiteralKey(Scalar::Str(text))) = &data.value {
            return Some(std::slice::from_ref(text));
        }
        match data.strings {
            StringSpellings::Closed(set) => Some(self.string_sets.get(set)),
            _ => None,
        }
    }

    /// The union of closed alternatives, up to the bound. One unknown
    /// alternative makes the value unknown.
    fn join_closed_strings(&mut self, values: &[ResultId]) -> Option<StringSpellings> {
        let mut strings = BTreeSet::new();
        for &value in values {
            strings.extend(self.closed_strings(value)?.iter().cloned());
            if strings.len() > MAX_CLOSED_STRINGS {
                return None;
            }
        }
        Some(StringSpellings::Closed(
            self.string_sets.intern(strings.into_iter().collect()),
        ))
    }

    /// The strings of a control-flow join. When it is not closed, accumulate
    /// bounded possible spellings like `join_python_static_values` during
    /// contextual activation. Saturation is absorbing across joins.
    pub(crate) fn join_strings(&mut self, values: &[ResultId]) -> StringSpellings {
        const MAX_WITNESSES: usize = 8;
        if let Some(closed) = self.join_closed_strings(values) {
            return closed;
        }
        if !self.contextual_string_witnesses {
            return StringSpellings::Unknown;
        }
        let mut strings = BTreeSet::new();
        for &value in values {
            if self.get(value).strings == StringSpellings::Saturated {
                return StringSpellings::Saturated;
            }
            strings.extend(self.string_witnesses(value).iter().cloned());
            if strings.len() > MAX_WITNESSES {
                return StringSpellings::Saturated;
            }
        }
        if strings.is_empty() {
            StringSpellings::Unknown
        } else {
            StringSpellings::Witnessed(self.string_sets.intern(strings.into_iter().collect()))
        }
    }

    pub fn keys(&self, set: KeySet) -> &[SourceKey] {
        self.key_sets.get(set)
    }

    pub fn deferred_set(&self, set: DeferredSet) -> &[Deferred] {
        self.deferred_sets.get(set)
    }

    pub fn item_list(&self, items: Items) -> Rc<[Item]> {
        Rc::clone(self.items.get(items))
    }

    pub fn intern_keys(&mut self, mut keys: Vec<SourceKey>) -> KeySet {
        keys.sort_unstable();
        keys.dedup();
        self.key_sets.intern(keys.into_boxed_slice())
    }

    pub fn intern_deferred(&mut self, mut deferred: Vec<Deferred>) -> DeferredSet {
        deferred.sort_unstable_by_key(deferred_order);
        deferred.dedup();
        self.deferred_sets.intern(deferred.into_boxed_slice())
    }

    pub fn intern_items(&mut self, items: Vec<Item>) -> Items {
        self.items
            .find(items.as_slice())
            .unwrap_or_else(|| self.items.intern(items.into()))
    }

    pub fn union_keys(&mut self, left: KeySet, right: KeySet) -> KeySet {
        if left == right || self.keys(right).is_empty() {
            return left;
        }
        if self.keys(left).is_empty() {
            return right;
        }
        let mut keys = self.keys(left).to_vec();
        keys.extend_from_slice(self.keys(right));
        self.intern_keys(keys)
    }

    pub fn union_deferred(&mut self, left: DeferredSet, right: DeferredSet) -> DeferredSet {
        if left == right || self.deferred_set(right).is_empty() {
            return left;
        }
        if self.deferred_set(left).is_empty() {
            return right;
        }
        let mut deferred = self.deferred_set(left).to_vec();
        deferred.extend_from_slice(self.deferred_set(right));
        self.intern_deferred(deferred)
    }

    /// `StaticExpressionResult(...)`: normalize like `__post_init__`, then
    /// intern.
    ///
    /// Panics where Python raises `ValueError`: scalar alternatives outside
    /// the exact scalar kinds, or conflicting with a singleton kind. Both are
    /// analysis defects, never source properties.
    pub fn make(&mut self, mut fields: Fields) -> ResultId {
        assert!(
            !fields.cut || fields.element.is_none() && fields.items.is_none(),
            "a cut child stores no element or items"
        );
        let mut height = self.children_height(fields.element, fields.items);
        if height > MAX_RESULT_HEIGHT {
            // Keep the top levels and cut each subtree at the boundary.
            // Children are already within the bound, so only the boundary
            // layer is rebuilt.
            let below = MAX_RESULT_HEIGHT - 1;
            fields.element = fields.element.map(|child| self.truncate(child, below));
            fields.items = fields.items.map(|items| {
                let truncated: Vec<Item> = self
                    .item_list(items)
                    .iter()
                    .map(|item| Item {
                        result: self.truncate(item.result, below),
                        expanded: item.expanded,
                    })
                    .collect();
                self.intern_items(truncated)
            });
            height = self.children_height(fields.element, fields.items);
            debug_assert!(height <= MAX_RESULT_HEIGHT);
        }
        let mut kind = fields.kind;
        let mut scalar_kinds = fields.scalar_kinds;
        assert!(
            scalar_kinds.is_subset(EXACT_SCALAR_KINDS),
            "scalar alternatives must be exact builtin scalar kinds"
        );
        if kind.is_exact_scalar() {
            assert!(
                scalar_kinds.is_empty() || scalar_kinds == KindSet::of(kind),
                "singleton kind conflicts with scalar alternatives"
            );
            scalar_kinds = KindSet::of(kind);
        } else if kind != Kind::Unknown {
            assert!(
                scalar_kinds.is_empty(),
                "non-scalar kind cannot carry scalar alternatives"
            );
        } else if scalar_kinds.len() == 1 {
            kind = scalar_kinds.iter().next().expect("one kind");
        }
        let items = fields.items.map(|items| self.item_list(items));
        let has_items = items.as_ref().is_some_and(|items| !items.is_empty());
        let (exposed_source_origins, exposed_deferred) = if !has_items && fields.element.is_none() {
            (
                self.union_keys(fields.exposed_source_origins, fields.source_origins),
                self.union_deferred(fields.exposed_deferred, fields.deferred),
            )
        } else {
            let mut keys = self.keys(fields.exposed_source_origins).to_vec();
            keys.extend_from_slice(self.keys(fields.source_origins));
            let mut deferred = self.deferred_set(fields.exposed_deferred).to_vec();
            deferred.extend_from_slice(self.deferred_set(fields.deferred));
            let children = items
                .iter()
                .flat_map(|items| items.iter().map(|item| item.result))
                .chain(fields.element);
            for child in children {
                let child = self.get(child);
                let (child_keys, child_deferred) =
                    (child.exposed_source_origins, child.exposed_deferred);
                keys.extend_from_slice(self.keys(child_keys));
                deferred.extend_from_slice(self.deferred_set(child_deferred));
            }
            (self.intern_keys(keys), self.intern_deferred(deferred))
        };
        let child_exposes = |results: &Self| {
            items
                .iter()
                .flat_map(|items| items.iter())
                .any(|item| results.get(item.result).exposes_module_globals)
                || fields
                    .element
                    .is_some_and(|element| results.get(element).exposes_module_globals)
        };
        let exposes_module_globals = fields.exposes_module_globals
            || fields.identities.intersects(GLOBAL_NAMESPACE_IDENTITIES)
            || child_exposes(self);
        let tuple_like = matches!(kind, Kind::Tuple | Kind::Frozenset);
        let recursively_stable = !scalar_kinds.is_empty()
            || kind.is_stable_leaf()
            || tuple_like
                && items.as_ref().is_some_and(|items| {
                    items
                        .iter()
                        .all(|item| self.get(item.result).recursively_stable)
                });
        let publication_release_stable = fields.publication_release_stable.unwrap_or_else(|| {
            !fields.release_may_call
                && (!scalar_kinds.is_empty()
                    || kind.is_publication_release_stable_leaf()
                    || tuple_like
                        && items.as_ref().is_some_and(|items| {
                            items
                                .iter()
                                .all(|item| self.get(item.result).publication_release_stable)
                        }))
        });
        let data = ResultData {
            truth: fields.truth,
            value: fields.value.map(LiteralKey),
            strings: fields.strings,
            kind,
            scalar_kinds,
            evaluation_required: fields.evaluation_required,
            items: fields.items,
            release_may_call: fields.release_may_call,
            fresh_container: fields.fresh_container,
            length: fields.length,
            element: fields.element,
            identities: fields.identities,
            exposes_module_globals,
            source_origins: fields.source_origins,
            exposed_source_origins,
            deferred: fields.deferred,
            exposed_deferred,
            deferred_complete: fields.deferred_complete,
            attribute_hooks: fields.attribute_hooks,
            instance_attribute_hooks: fields.instance_attribute_hooks,
            class_call_proofs: fields.class_call_proofs,
            publication_release_stable,
            recursively_stable,
            cut: fields.cut,
        };
        let id = self.results.intern(data);
        if id.index() == self.heights.len() {
            self.heights.push(height);
        }
        id
    }

    /// 0 without children, else 1 + the tallest child.
    fn children_height(&self, element: Option<ResultId>, items: Option<Items>) -> u8 {
        let element = element.map(|child| self.heights[child.index()]);
        let items = items.and_then(|items| {
            self.items
                .get(items)
                .iter()
                .map(|item| self.heights[item.result.index()])
                .max()
        });
        element.max(items).map_or(0, |tallest| tallest + 1)
    }

    /// `result` with every subtree below `depth` levels replaced by its cut.
    fn truncate(&mut self, result: ResultId, depth: u8) -> ResultId {
        if self.heights[result.index()] <= depth {
            return result;
        }
        if depth == 0 {
            return self.cut_of(&[result]);
        }
        let mut fields = self.fields_of(result);
        fields.element = fields.element.map(|child| self.truncate(child, depth - 1));
        fields.items = fields.items.map(|items| {
            let truncated: Vec<Item> = self
                .item_list(items)
                .iter()
                .map(|item| Item {
                    result: self.truncate(item.result, depth - 1),
                    expanded: item.expanded,
                })
                .collect();
            self.intern_items(truncated)
        });
        self.make(fields)
    }

    /// The cut child that summarizes `results` and everything they contain
    /// (HF-1042): unknown kind and exact facts, every possible value symbol
    /// beside `OTHER`, and every provenance fact. It is above each result it
    /// replaces in every field's order, so cutting is a widening, and the
    /// cut of a cut adds nothing (idempotent).
    pub(crate) fn cut_of(&mut self, results: &[ResultId]) -> ResultId {
        if let [single] = results
            && self.get(*single).cut
        {
            return *single;
        }
        let mut identities = OTHER_IDENTITY;
        let mut keys = Vec::new();
        let mut deferred = Vec::new();
        let mut exposes_module_globals = false;
        let mut pending = results.to_vec();
        let mut seen = BTreeSet::new();
        while let Some(result) = pending.pop() {
            if !seen.insert(result.index()) {
                continue;
            }
            let data = self.get(result);
            identities |= data.identities & !super::truth::non_symbol_identities();
            // `make` folds each child's exposed sets into its container's, so
            // the subtree's provenance is the root's own and exposed sets.
            keys.extend_from_slice(self.keys(data.source_origins));
            keys.extend_from_slice(self.keys(data.exposed_source_origins));
            deferred.extend_from_slice(self.deferred_set(data.deferred));
            deferred.extend_from_slice(self.deferred_set(data.exposed_deferred));
            exposes_module_globals |= data.exposes_module_globals;
            pending.extend(data.element);
            if let Some(items) = data.items {
                pending.extend(self.items.get(items).iter().map(|item| item.result));
            }
        }
        let mut fields = self.fields();
        fields.identities = identities;
        fields.strings = StringSpellings::Saturated;
        fields.source_origins = self.intern_keys(keys);
        fields.deferred = self.intern_deferred(deferred);
        fields.exposes_module_globals = exposes_module_globals;
        fields.cut = true;
        self.make(fields)
    }

    /// `StaticExpressionResult.scalar(value, evaluation_required=...)`.
    pub fn scalar(&mut self, value: Scalar, evaluation_required: bool) -> ResultId {
        let mut fields = self.fields();
        fields.truth = Some(value.truth());
        fields.kind = Kind::of_scalar(&value);
        fields.evaluation_required = evaluation_required;
        fields.release_may_call = false;
        fields.length = value.sequence_len();
        fields.identities = if matches!(value, Scalar::Bool(false)) {
            PythonIdentity::STATIC_FALSE.mask()
        } else {
            PythonIdentity::INERT_VALUE.mask()
        };
        fields.value = Some(value);
        self.make(fields)
    }

    /// `dataclasses.replace(result, evaluation_required=...)`.
    pub fn with_evaluation(&mut self, result: ResultId, evaluation_required: bool) -> ResultId {
        if self.get(result).evaluation_required == evaluation_required {
            return result;
        }
        let mut fields = self.fields_of(result);
        fields.evaluation_required = evaluation_required;
        self.make(fields)
    }
}

/// The tallest result `make` builds (HF-1042). A loop that nests a value in
/// itself (`x = (x,)`) adds one level per fixpoint round; past this height
/// the boundary subtrees become cut children, so the lattice has finite
/// height and `solve_values` converges. It must stay well under that
/// solver's round budget.
///
/// Census (2026-12-05, every top-level function, no cut): CPython 3.12.16
/// Lib, 4,551 functions and 1,230,666 results: heights 0-3 hold 99.87% and
/// the tallest real result is 4 (29 results); the rest is the self-nesting
/// chains of `gettext.py` and `os.py` growing one level per round. Molt's
/// stdlib, 2,988 functions and 781,447 results: tallest 2. Eight is twice
/// the observed maximum.
pub(crate) const MAX_RESULT_HEIGHT: u8 = 8;

/// Values that expose the current module's global namespace.
const GLOBAL_NAMESPACE_IDENTITIES: IdentityMask = PythonIdentity::CURRENT_GLOBALS
    .mask()
    .union(PythonIdentity::CURRENT_MODULE.mask());

fn deferred_order(item: &Deferred) -> (SourceKey, DemandPhase, Option<SourceKey>) {
    (item.source, item.phase, item.argument_call)
}

impl<T> Id<T> {
    /// An id that names nothing, replaced before first use.
    fn placeholder() -> Self {
        Id::from_index(u32::MAX)
    }
}
