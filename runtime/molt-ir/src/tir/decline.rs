//! Typed declines: why a reader left a proven fact unused at one site.
//!
//! A reader that holds a fact and refuses to act on it records one
//! [`Decline`] on the function it read. The function owns one store, keyed by
//! (reader, callee or site, reason), so a refusal shows once however often the
//! reader runs. The TIR printer prints the store, the pass-delta record
//! carries the declines each pass adds, and cached TIR keeps them. A new
//! reader adds a variant here; it never keeps a second counter.

use molt_python_identity::PythonIdentity;
use serde::{Deserialize, Deserializer, Serialize, Serializer};

/// The source operation a decline is about: the SimpleIR op index the TIR op
/// came from, when the lift recorded one.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize)]
pub struct DeclineSite(pub Option<u32>);

impl DeclineSite {
    pub fn of(op: &super::ops::TirOp) -> Self {
        Self(
            op.source_op_index()
                .and_then(|index| u32::try_from(index).ok()),
        )
    }
}

/// One refusal by one reader.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum Decline {
    /// The builtin binder (`call_binding::bind_builtin_load_calls`).
    Bind(BindDecline),
    /// Range loop devirtualization (`range_devirt`).
    RangeLoop(RangeLoopDecline),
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
    /// The step is not a one-iterator, two-result loop step.
    Step(StepLoopRefusal),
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
    IteratorShared,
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
