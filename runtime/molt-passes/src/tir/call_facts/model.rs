//! Call-site fact model: confidence lattice, typed target facts, inline
//! eligibility, and the per-call-site fact record.
//!
//! The parent `call_facts` module owns construction, caching, and analysis.
//! This module owns only the portable data model consumed by those paths.

use crate::repr::Repr;

/// Identifier for a runtime guard that conditions a [`FactValue::Guarded`] fact
/// (for example, a class-version or type guard). Phase 3 populates these; Phase
/// 1 never emits `Guarded`, but the lattice variant exists so consumers can
/// fail closed on guarded facts before the guard machinery is live.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct GuardId(pub u32);

/// Observed-confidence weight for a [`FactValue::Profiled`] fact (0-255, scaled
/// from a profile observation). Phase 1 never emits `Profiled`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct Confidence(pub u8);

/// Confidence lattice for one call-site fact.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FactValue {
    /// Statically established; no runtime check required.
    Proven,
    /// True under the named runtime guard. Phase 3.
    Guarded(GuardId),
    /// Observed at the given confidence; needs a guard to exploit soundly.
    /// Phase 3.
    Profiled(Confidence),
    /// Fail-closed default; assume the hazard holds.
    Unknown,
    /// Proven not to hold.
    False,
}

impl FactValue {
    /// True iff this is the statically-proven rung.
    #[inline]
    pub fn is_proven(self) -> bool {
        matches!(self, FactValue::Proven)
    }

    /// Encode a definitely-true or definitely-false static fact onto the
    /// lattice. A producer that merely lacks proof must emit
    /// [`FactValue::Unknown`] explicitly, not `False`.
    #[inline]
    pub fn from_decided(b: bool) -> FactValue {
        if b {
            FactValue::Proven
        } else {
            FactValue::False
        }
    }
}

/// The resolved target of a call site as a typed variant, never a decoded raw
/// marker bit.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum CallTargetFact {
    /// A statically-resolved direct call to a function defined in this module.
    StaticDirect {
        /// The callee, a function with a body in this module.
        callee: molt_ir::FunctionId,
    },
    /// A dynamic, extern, runtime-helper, or otherwise unresolved target.
    Opaque,
}

impl CallTargetFact {
    /// The resolved callee iff this is [`CallTargetFact::StaticDirect`].
    #[inline]
    pub fn static_callee(&self) -> Option<molt_ir::FunctionId> {
        match self {
            CallTargetFact::StaticDirect { callee } => Some(*callee),
            CallTargetFact::Opaque => None,
        }
    }

    /// True iff the target is statically resolved.
    #[inline]
    pub fn is_static_direct(&self) -> bool {
        matches!(self, CallTargetFact::StaticDirect { .. })
    }
}

/// Why a frame-entering callee's frame cannot be described at its observer
/// points (`inliner::sync_frame`), so no splice can keep it observable
/// (docs/design/foundation/spliced_frames.md 4.5).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FrameStateRefusal {
    /// The callee's frame is inherited from its caller.
    Inherited,
    /// A program-wide writer may rebind the frame's locals (HF-901).
    FrameLocalsExposed,
    /// A generator or coroutine body.
    StateMachine,
    /// An exception handler region.
    Handlers,
    /// A codegen partition body.
    CodegenPartition,
    /// The entry is not one well-formed `trace_enter_slot`.
    EntryMarker,
    /// A home is stored out of its shape or not as a plain copy.
    HomeStore,
    /// A home store boxes a heap integer that may fail.
    HeapIntHome,
    /// A `frame_home_load` reads a home back.
    HomeLoad,
    /// A `frame_home_clear` (`del` of a local).
    HomeClear,
    /// A `frame_home_take`.
    HomeTake,
    /// A cell home (`frame_home_cell`).
    HomeCell,
    /// A private cell home (`frame_home_private_cell`).
    HomePrivateCell,
    /// A `frame_locals_set`.
    LocalsSet,
    /// A `frame_context_set`.
    ContextSet,
    /// A direct frame runtime call (`molt_frame_*`).
    FrameRuntime,
    /// The body already holds a spliced frame state.
    NestedSplice,
    /// An observer runs where a home's binding is unknown: paths disagree
    /// and no block parameter carries it, or the binding analysis did not
    /// settle.
    UnknownBinding,
    /// An observer runs, after the frame published a location, where no
    /// single location reaches.
    UnknownLocation,
    /// A live frame leaves through a terminator or observes there.
    LiveExit,
    /// A state dispatch terminator.
    StateDispatch,
    /// Frame entry and exit do not pair along every path.
    Liveness,
}

impl FrameStateRefusal {
    /// Stable diagnostic spelling owned by the typed refusal.
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Inherited => "FrameState(Inherited)",
            Self::FrameLocalsExposed => "FrameState(FrameLocalsExposed)",
            Self::StateMachine => "FrameState(StateMachine)",
            Self::Handlers => "FrameState(Handlers)",
            Self::CodegenPartition => "FrameState(CodegenPartition)",
            Self::EntryMarker => "FrameState(EntryMarker)",
            Self::HomeStore => "FrameState(HomeStore)",
            Self::HeapIntHome => "FrameState(HeapIntHome)",
            Self::HomeLoad => "FrameState(HomeLoad)",
            Self::HomeClear => "FrameState(HomeClear)",
            Self::HomeTake => "FrameState(HomeTake)",
            Self::HomeCell => "FrameState(HomeCell)",
            Self::HomePrivateCell => "FrameState(HomePrivateCell)",
            Self::LocalsSet => "FrameState(LocalsSet)",
            Self::ContextSet => "FrameState(ContextSet)",
            Self::FrameRuntime => "FrameState(FrameRuntime)",
            Self::NestedSplice => "FrameState(NestedSplice)",
            Self::UnknownBinding => "FrameState(UnknownBinding)",
            Self::UnknownLocation => "FrameState(UnknownLocation)",
            Self::LiveExit => "FrameState(LiveExit)",
            Self::StateDispatch => "FrameState(StateDispatch)",
            Self::Liveness => "FrameState(Liveness)",
        }
    }
}

/// Why a callee is not eligible to inline.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum InlineWhyNot {
    /// The callee enters a frame that this site's splice cannot keep
    /// observable, although its frame state is describable.
    ExecutionContext,
    /// Splicing would erase a transition between Python and native poll policies.
    ExecutionKindBoundary,
    /// The callee enters a frame whose state no splice can describe.
    FrameState(FrameStateRefusal),
    CodegenPartition,
    Recursive,
    HasHandlers,
    Generator,
    EntryHasPredecessor,
    Closure,
    UnownedParameterRelease,
    OverBudget,
}

impl InlineWhyNot {
    pub(crate) fn execution_kind_boundary(
        caller: molt_ir::ir::ExecutionKind,
        callee: molt_ir::ir::ExecutionKind,
    ) -> Option<Self> {
        (caller != callee).then_some(Self::ExecutionKindBoundary)
    }

    /// Stable diagnostic spelling owned by the typed rejection reason.
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::ExecutionContext => "ExecutionContext",
            Self::ExecutionKindBoundary => "ExecutionKindBoundary",
            Self::FrameState(refusal) => refusal.as_str(),
            Self::CodegenPartition => "CodegenPartition",
            Self::Recursive => "Recursive",
            Self::HasHandlers => "HasHandlers",
            Self::Generator => "Generator",
            Self::EntryHasPredecessor => "EntryHasPredecessor",
            Self::Closure => "Closure",
            Self::UnownedParameterRelease => "UnownedParameterRelease",
            Self::OverBudget => "OverBudget",
        }
    }
}

/// Whether a callee may be inlined, and if not, the typed reason.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum InlineEligibility {
    Eligible,
    WhyNot(InlineWhyNot),
    /// The target is not a statically-resolved module-defined callee.
    Unknown,
}

impl InlineEligibility {
    /// True iff the callee is eligible to inline.
    #[inline]
    pub fn is_eligible(self) -> bool {
        matches!(self, InlineEligibility::Eligible)
    }

    /// The typed why-not reason, if excluded for a concrete gate.
    #[inline]
    pub fn why_not(self) -> Option<InlineWhyNot> {
        match self {
            InlineEligibility::WhyNot(r) => Some(r),
            InlineEligibility::Eligible | InlineEligibility::Unknown => None,
        }
    }
}

/// The fact record attached to one call-bearing op.
#[derive(Debug, Clone, PartialEq)]
pub struct CallFacts {
    /// The typed call target. Never a raw marker bit.
    pub target: CallTargetFact,
    /// Conservative carrier for a known semantic result type, else `None`.
    /// `Some(DynBox)` is a known type requiring a boxed carrier, not raw proof.
    pub typed_return: Option<Repr>,
    /// The callee makes no further call of any kind.
    pub leaf: FactValue,
    /// The call provably cannot raise on this edge.
    pub no_throw: FactValue,
    /// The call performs no heap allocation: the resolved callee's summary
    /// (`FunctionSummary::no_alloc`, design 79, fact 2).
    pub no_alloc: FactValue,
    /// Per call operand, `Proven` when it binds a parameter the resolved
    /// callee cannot retain (`FunctionSummary::noncapturing_parameters`).
    pub args_noescape: Box<[FactValue]>,
    /// Inline eligibility plus the typed why-not reason.
    pub inlinable: InlineEligibility,
}

impl CallFacts {
    /// The fully fail-closed record.
    pub fn unknown() -> CallFacts {
        CallFacts {
            target: CallTargetFact::Opaque,
            typed_return: None,
            leaf: FactValue::Unknown,
            no_throw: FactValue::Unknown,
            no_alloc: FactValue::Unknown,
            args_noescape: Box::default(),
            inlinable: InlineEligibility::Unknown,
        }
    }
}
