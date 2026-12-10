use std::fmt;

use super::op_kinds_generated::{
    ProofKind, SIMPLEIR_RUNTIME_REQUIREMENT_MASK_BITS, SimpleIrRuntimeRequirementBits,
    SimpleIrRuntimeRequirements,
};

/// Boolean facts carried by operations through optimization and relifting.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[repr(u32)]
pub enum TirOpFlag {
    /// The instance class defines `__del__`, so the last release must run it.
    DefinesDel = SIMPLEIR_RUNTIME_REQUIREMENT_MASK_BITS,
    /// The result is a named local with an owning scope boundary.
    BoundLocal,
    /// A closure store releases an owned frame slot.
    FrameSlotRelease,
    /// The callee receives the caller’s execution context.
    PassesExecutionContext,
    /// The signed result fits in i64 without wrapping.
    NoSignedWrap,
    /// The exception observation carries the checked call's physical result.
    CheckedInvocation,
    /// A Copy projects the physical call result on its success continuation.
    CheckedCallResult,
    /// The guarded callee or method member is the proven compiled target.
    ProvenTarget,
    /// The iterator of a next call was produced by itertools.tee.
    InlineTeeStep,
    /// This unboxed iterator step may inline the sequence-iterator fast path.
    InlineIterStep,
}

impl TirOpFlag {
    const fn mask(self) -> u64 {
        1 << self as u32
    }
}

/// Closed execution and ownership facts. The lower word retains the generated
/// runtime requirement domain. The upper word packs `TirOpFlag` values and
/// independent flag proofs in disjoint ranges.
#[derive(Clone, Copy, Default, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(try_from = "u64", into = "u64")]
pub struct TirOpFlags(u64);

const _: () = assert!(TirOpFlags::FLAG_MASK & TirOpFlags::PROOF_MASK == 0);

impl TirOpFlags {
    const REQUIREMENT_STORAGE: u64 = u32::MAX as u64;
    const FLAG_MASK: u64 = TirOpFlag::DefinesDel.mask()
        | TirOpFlag::BoundLocal.mask()
        | TirOpFlag::FrameSlotRelease.mask()
        | TirOpFlag::PassesExecutionContext.mask()
        | TirOpFlag::NoSignedWrap.mask()
        | TirOpFlag::CheckedInvocation.mask()
        | TirOpFlag::CheckedCallResult.mask()
        | TirOpFlag::ProvenTarget.mask()
        | TirOpFlag::InlineTeeStep.mask()
        | TirOpFlag::InlineIterStep.mask();

    const PROOF_SHIFT: u32 = 48;
    const PROOF_MASK: u64 = Self::proof_mask(ProofKind::Nothrow)
        | Self::proof_mask(ProofKind::CallbackFree)
        | Self::proof_mask(ProofKind::InlineInt)
        | Self::proof_mask(ProofKind::I64Exact)
        | Self::proof_mask(ProofKind::ReleaseUnobservable)
        | Self::proof_mask(ProofKind::BoundsChecked);

    const fn proof_mask(kind: ProofKind) -> u64 {
        match kind {
            ProofKind::Nothrow
            | ProofKind::CallbackFree
            | ProofKind::InlineInt
            | ProofKind::I64Exact
            | ProofKind::ReleaseUnobservable
            | ProofKind::BoundsChecked => 1 << (Self::PROOF_SHIFT + kind as u32),
            ProofKind::ExactResult | ProofKind::ExactResultRange => 0,
        }
    }

    pub(crate) const fn contains_proof(self, kind: ProofKind) -> bool {
        self.0 & Self::proof_mask(kind) != 0
    }

    pub(crate) fn set_proof(&mut self, kind: ProofKind, enabled: bool) {
        let mask = Self::proof_mask(kind);
        assert_ne!(mask, 0, "proof {kind:?} requires typed evidence");
        if enabled {
            self.0 |= mask;
        } else {
            self.0 &= !mask;
        }
    }

    pub const fn is_empty(&self) -> bool {
        self.0 == 0
    }

    pub const fn contains(self, flag: TirOpFlag) -> bool {
        self.0 & flag.mask() != 0
    }

    pub fn set(&mut self, flag: TirOpFlag, enabled: bool) {
        if enabled {
            self.0 |= flag.mask();
        } else {
            self.0 &= !flag.mask();
        }
    }

    pub const fn requirements(self) -> SimpleIrRuntimeRequirements {
        match SimpleIrRuntimeRequirements::from_bits(self.0 as SimpleIrRuntimeRequirementBits) {
            Some(requirements) => requirements,
            None => unreachable!(),
        }
    }

    pub fn set_requirements(&mut self, requirements: SimpleIrRuntimeRequirements) {
        self.0 = (self.0 & !Self::REQUIREMENT_STORAGE) | u64::from(requirements.bits());
    }
}

const _: () = assert!(TirOpFlags::FLAG_MASK & TirOpFlags::PROOF_MASK == 0);

impl TryFrom<u64> for TirOpFlags {
    type Error = &'static str;

    fn try_from(bits: u64) -> Result<Self, Self::Error> {
        let reserved = !(Self::FLAG_MASK | Self::REQUIREMENT_STORAGE | Self::PROOF_MASK);
        if bits & reserved != 0
            || SimpleIrRuntimeRequirements::from_bits(bits as SimpleIrRuntimeRequirementBits)
                .is_none()
        {
            return Err("unknown typed TIR operation flag");
        }
        Ok(Self(bits))
    }
}

impl From<TirOpFlags> for u64 {
    fn from(flags: TirOpFlags) -> Self {
        flags.0
    }
}

impl fmt::Debug for TirOpFlags {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let mut flags = f.debug_set();
        for flag in [
            TirOpFlag::DefinesDel,
            TirOpFlag::BoundLocal,
            TirOpFlag::FrameSlotRelease,
            TirOpFlag::PassesExecutionContext,
            TirOpFlag::NoSignedWrap,
            TirOpFlag::CheckedInvocation,
            TirOpFlag::CheckedCallResult,
            TirOpFlag::ProvenTarget,
            TirOpFlag::InlineTeeStep,
            TirOpFlag::InlineIterStep,
        ] {
            if self.contains(flag) {
                flags.entry(&flag);
            }
        }
        for &kind in ProofKind::ALL {
            if self.contains_proof(kind) {
                flags.entry(&kind);
            }
        }
        let requirements = self.requirements();
        if !requirements.is_empty() {
            flags.entry(&requirements);
        }
        flags.finish()
    }
}
