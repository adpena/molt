/-
  Decision model for runtime/molt-runtime/src/async_rt/channels/capabilities.rs.
  The runtime freezes the selected tier and its resolved grants at initialization.
  A grant name is extensible. The built-in tiers, operation requirements and
  target coordinates are supplied by runtime/host_capabilities.toml and its
  generated consumers. This module models decisions after resolution.
  Separate uses of tier status in module search and FFI bridge selection
  are outside the membership and generated-operation predicates below.
-/

set_option autoImplicit false

namespace MoltTIR.Runtime

abbrev Capability := String

/-- Membership in one resolved runtime grant set. -/
structure CapabilitySet where
  member : Capability → Bool

def CapabilitySet.empty : CapabilitySet := ⟨fun _ => false⟩

def CapabilitySet.insert (s : CapabilitySet) (c : Capability) : CapabilitySet :=
  ⟨fun name => name == c || s.member name⟩

def CapabilitySet.subset (s₁ s₂ : CapabilitySet) : Prop :=
  ∀ name, s₁.member name = true → s₂.member name = true

structure RuntimeConfig where
  maximumBuiltinTierSelected : Bool
  grantedCaps : CapabilitySet

/-- The Boolean examined by has_capability for one frozen runtime. -/
def hasCapability (cfg : RuntimeConfig) (name : Capability) : Bool :=
  cfg.grantedCaps.member name

def HasCapability (cfg : RuntimeConfig) (name : Capability) : Prop :=
  hasCapability cfg name = true

instance (cfg : RuntimeConfig) (name : Capability) : Decidable (HasCapability cfg name) :=
  inferInstanceAs (Decidable (hasCapability cfg name = true))

/-- Tier expansion happens before this query. Its status bit cannot add a grant. -/
theorem capability_iff_membership (cfg : RuntimeConfig) (name : Capability) :
    HasCapability cfg name ↔ cfg.grantedCaps.member name = true := Iff.rfl

theorem tier_selection_preserves_resolved_answer (grants : CapabilitySet)
    (name : Capability) :
    hasCapability ⟨true, grants⟩ name = hasCapability ⟨false, grants⟩ name := rfl

theorem no_caps_grants_nothing (selected : Bool) (name : Capability) :
    ¬HasCapability ⟨selected, CapabilitySet.empty⟩ name := by
  simp [HasCapability, hasCapability, CapabilitySet.empty]

theorem capability_subset_preserved (earlier later : RuntimeConfig)
    (incl : earlier.grantedCaps.subset later.grantedCaps) (name : Capability)
    (granted : HasCapability earlier name) : HasCapability later name :=
  incl name granted

theorem insert_is_superset (grants : CapabilitySet) (extra : Capability) :
    grants.subset (grants.insert extra) := by
  intro name member
  simp [CapabilitySet.insert, member]

/-- Result of checking target support and all generated and call-specific
    requirements. Audit events, diagnostics and target selection are separate. -/
def operationAllowed (cfg : RuntimeConfig) (supported : Bool)
    (required extra : List Capability) : Bool :=
  supported && (required ++ extra).all (hasCapability cfg)

theorem operation_allowed_iff (cfg : RuntimeConfig) (supported : Bool)
    (required extra : List Capability) :
    operationAllowed cfg supported required extra = true ↔
      supported = true ∧ ∀ name ∈ required ++ extra, HasCapability cfg name := by
  simp only [operationAllowed, Bool.and_eq_true, List.all_eq_true, HasCapability]

theorem unsupported_operation_denied (cfg : RuntimeConfig) (required extra : List Capability) :
    operationAllowed cfg false required extra = false := rfl

/-- A missing name stays missing even at the maximum built-in tier. -/
theorem full_tier_missing_grant (grants : CapabilitySet) (name : Capability)
    (absent : grants.member name = false) :
    hasCapability ⟨true, grants⟩ name = false := absent

/-- A runtime keeps its frozen configuration. A later executable can receive a
    different configuration when it reuses code from the same cache entry. -/
theorem same_frozen_grants_same_answer (first second : RuntimeConfig)
    (same : first.grantedCaps = second.grantedCaps) (name : Capability) :
    hasCapability first name = hasCapability second name := by
  simp [hasCapability, same]

end MoltTIR.Runtime
