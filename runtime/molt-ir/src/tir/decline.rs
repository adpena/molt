//! Typed declines: why a reader left a proven fact unused at one site.
//!
//! A reader that holds a fact and refuses to act on it records one
//! [`Decline`] on the function it read. The function owns one store, keyed by
//! (reader, callee or site, reason), so a refusal shows once however often the
//! reader runs. The TIR printer prints the store, the pass-delta record
//! carries the declines each pass adds, and cached TIR keeps them. A new
//! reader adds a variant here; it never keeps a second counter.

use molt_python_identity::PythonIdentity;
use molt_python_text::source_key::{SourceKey, SourceKind};
use serde::{Deserialize, Deserializer, Serialize, Serializer};

/// Where a decline happened, keyed by Python source so it joins with every
/// other source-keyed observation (`ClassFactDecline`, the front half's
/// facts). An op a pass synthesizes inherits the key of the op it came from
/// (`TirOp::inherit_source_from`).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum DeclineSite {
    /// The op's source key, as far as the op carries it.
    Source(PartialSourceKey),
    /// The op has no source origin. The key is the declaration of the
    /// function that owns the store.
    FunctionDeclaration,
}

impl DeclineSite {
    pub fn of(op: &super::ops::TirOp) -> Self {
        op.source_site().map_or(Self::FunctionDeclaration, |site| {
            Self::Source(PartialSourceKey {
                line: site.line,
                col: site.col,
                end_line: None,
                end_col: site.end_col,
                kind: None,
            })
        })
    }
}

/// A [`SourceKey`] built from what a TIR op carries today: its line and
/// columns. The end line and node class are absent until every TIR op
/// carries a full `SourceKey`. An absent field is `None`, never a zero, and
/// a join goes through [`PartialSourceKey::exact`], so a partial key cannot
/// match a full one by accident.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct PartialSourceKey {
    pub line: u32,
    pub col: Option<u32>,
    pub end_line: Option<u32>,
    pub end_col: Option<u32>,
    #[serde(serialize_with = "serialize_kind")]
    #[serde(deserialize_with = "deserialize_kind")]
    pub kind: Option<SourceKind>,
}

impl PartialSourceKey {
    /// The full key, or `None` while any field is absent.
    pub fn exact(self) -> Option<SourceKey> {
        Some(SourceKey {
            line: self.line,
            col: self.col?,
            end_line: self.end_line?,
            end_col: self.end_col?,
            kind: self.kind?,
        })
    }
}

/// One refusal by one reader.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum Decline {
    /// The builtin binder (`call_binding::bind_builtin_load_calls`).
    Bind(BindDecline),
    /// Range loop devirtualization (`range_devirt`).
    RangeLoop(RangeLoopDecline),
    CheckedIntLoop {
        site: DeclineSite,
        /// Distinct natural loops can share a source expression.
        header: super::blocks::BlockId,
        reason: CheckedIntLoopRefusal,
    },
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum CheckedIntLoopRefusal {
    JoinOfActivationPlaces,
}

/// A call through a proven builtin load that the binder left generic.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct BindDecline {
    pub site: DeclineSite,
    #[serde(serialize_with = "serialize_identity")]
    #[serde(deserialize_with = "deserialize_identity")]
    pub callee: PythonIdentity,
    pub reason: BindRefusal,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum BindRefusal {
    /// The call keeps a SimpleIR variable name for its result.
    NamedResult,
    /// The call does not produce exactly one result.
    ResultCount,
    /// The builtin has neither a positional runtime entry nor a class
    /// signature for this arity.
    Arity { arguments: u8 },
    /// The call transfers two or more mortal arguments; their teardown
    /// order needs the original call.
    MortalTransfers,
    /// The positional layout needs an argument the call does not supply.
    LayoutArguments,
    /// A class overload names an argument the call does not supply, or a
    /// conversion has no exception check to copy.
    ClassOperands,
}

/// A loop over a `next` step that range devirtualization left generic.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct RangeLoopDecline {
    pub site: DeclineSite,
    pub reason: RangeLoopRefusal,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum RangeLoopRefusal {
    /// The step forms no step loop (`refusal`); `iterable` says what the
    /// step iterates, so a census can keep the range loops alone.
    Step {
        iterable: IterableKind,
        refusal: StepLoopRefusal,
    },
    /// The iterable has no producing operation.
    IterableUnproduced,
    /// The iterable is neither a range constructor nor a uniform tuple of
    /// range constructors.
    IterableNotRange,
    /// The range step is not a constant.
    StepNotConstant,
    /// The range step is the constant zero; `range_new` raises.
    ZeroStep,
    /// A tuple of ranges whose members differ or leave the inline window.
    TupleBoundsNotUniform,
    /// The tuple's index is not an exact integer.
    TupleIndexNotExact,
    /// The loop header is the function's entry block.
    HeaderIsEntry,
}

/// What a refused step iterates, read from its iterator's one constructor.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum IterableKind {
    /// A range constructor.
    RangeConstructor,
    /// An item selected from a fresh tuple (a uniform tuple of ranges is the
    /// case range devirtualization reads).
    TupleSelection,
    /// Some other producing operation.
    NotRange,
    /// The iterable has no producing operation.
    Unproduced,
    /// The step's iterator is not the result of one iterator constructor.
    NoConstructor,
}

/// Why `iterator_loop::StepLoopFacts::step_loop` found no step loop.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum StepLoopRefusal {
    /// The step does not read one iterator into an item and a done flag.
    Shape,
    /// The step polls async work.
    AsyncWorkPoll,
    /// The step is in no loop.
    NotInLoop,
    /// The loop header has no latch.
    NoLatch,
    /// Something other than the test's branch reads the done flag.
    DoneReadElsewhere,
    /// The test block does not end in a branch on the done flag that leaves
    /// the loop and continues in a block only the test enters.
    TestShape,
    /// The step does not run once on every iteration.
    NotEveryIteration,
    /// The item is read where the step may not have produced one.
    ItemOutsideStep,
    /// The iterator is not one constructor outside the loop.
    IteratorNotConstructed,
    /// Something other than the step advances or reads the iterator.
    IteratorShared(IteratorReader),
}

/// The first reader, in value and use order, that shares a step's iterator.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum IteratorReader {
    /// An operation that neither forwards nor only observes the iterator.
    Op(super::ops::OpCode),
    /// A block terminator.
    Terminator,
    /// An edge that passes the iterator to a missing block argument.
    UnboundEdge,
    /// The step reads the iterator more than once.
    StepTwice,
}

/// The function's declines, each once.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Declines(Vec<Decline>);

impl Declines {
    /// Record `decline` unless the store already holds it.
    pub fn record(&mut self, decline: Decline) {
        if !self.0.contains(&decline) {
            self.0.push(decline);
        }
    }

    pub fn as_slice(&self) -> &[Decline] {
        &self.0
    }

    pub fn len(&self) -> usize {
        self.0.len()
    }

    pub fn is_empty(&self) -> bool {
        self.0.is_empty()
    }
}

fn serialize_identity<S: Serializer>(
    identity: &PythonIdentity,
    serializer: S,
) -> Result<S::Ok, S::Error> {
    serializer.serialize_u16(*identity as u16)
}

fn deserialize_identity<'de, D: Deserializer<'de>>(
    deserializer: D,
) -> Result<PythonIdentity, D::Error> {
    let raw = u16::deserialize(deserializer)?;
    PythonIdentity::ALL
        .get(usize::from(raw))
        .copied()
        .filter(|identity| *identity as u16 == raw)
        .ok_or_else(|| serde::de::Error::custom(format!("unknown Python identity {raw}")))
}

fn serialize_kind<S: Serializer>(
    kind: &Option<SourceKind>,
    serializer: S,
) -> Result<S::Ok, S::Error> {
    kind.map(SourceKind::as_str).serialize(serializer)
}

fn deserialize_kind<'de, D: Deserializer<'de>>(
    deserializer: D,
) -> Result<Option<SourceKind>, D::Error> {
    Option::<String>::deserialize(deserializer)?
        .map(|name| {
            SourceKind::from_name(&name)
                .ok_or_else(|| serde::de::Error::custom(format!("unknown source class {name}")))
        })
        .transpose()
}
