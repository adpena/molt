//! Unified target plan / `TargetTransformInfo` (Tier-0 substrate **S2**).
//!
//! Before this module existed, every profitability threshold in the TIR
//! pipeline and the SimpleIR inliner was a free-floating magic constant: the
//! inline budget (`30`), the PGO-hot inline budget (`80`), the PGO-hot call
//! threshold (`1000`), the unroll trip cap (`8`) and body cap (`20`), the
//! branchless-count rewrite (applied unconditionally). Each lived next to the
//! pass that read it, so there was no single, target-aware, tunable source of
//! truth — and no way to make a decision depend on the actual backend (native
//! Cranelift / WASM / LLVM) or build profile.
//!
//! [`TargetInfo`] is that single source of truth for both optimization policy
//! and target-proven semantic support. It is consulted by every profitability
//! decision and by pre-source target admission. Pass orchestration owns one and
//! threads `&TargetInfo` through lowering and optimization; source backends use
//! the same plan instead of reconstructing capability booleans.
//!
//! ## Behavior-preserving defaults (the firewall)
//!
//! S2 is a *refactor*: it deletes the magic constants and replaces each with a
//! `tti.*` query, but the default field values reproduce the exact prior
//! literals so that today's decisions are bit-for-bit unchanged. The
//! [`TargetInfo::native_release_fast`] constructor is the behavioral baseline —
//! every field equals the constant it replaced (inline `30`, hot-inline `80`,
//! hot-call `1000`, unroll trip `8` / body `20`,
//! branchless rewrite profitable). The
//! [`tests::native_release_fast_reproduces_legacy_literals`] firewall test pins
//! this; it must stay green forever.
//!
//! ## PGO hook (reserved)
//!
//! [`ProfileData`] is the profile-guided-optimization hook. It is plumbed
//! through the query API ([`TargetInfo::inline_budget`],
//! [`TargetInfo::is_pgo_hot`]) so a future Tier-5 W1 PGO pass can populate it
//! with real counter data, but no profiling exists yet: it is always `None` in
//! the constructors here. The SimpleIR inliner already consumed a separate
//! `SimpleIR::profile` field for its hot-function set; S2 does not change that
//! wiring — `ProfileData` is the *cost-model-side* reservation for when the
//! TIR pipeline grows PGO-directed decisions.

/// Which backend the cost model is targeting. Distinct backends have distinct
/// instruction-selection capabilities and microarchitectural costs, so a
/// profitability decision can legitimately differ per target. A wasm32 program
/// compiles through LLVM (`TargetKind::Llvm`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum TargetKind {
    /// Native code via the Cranelift backend.
    NativeCranelift,
    /// Native code via the LLVM backend.
    Llvm,
}

impl TargetKind {
    pub const fn as_str(self) -> &'static str {
        crate::tir::op_kinds_generated::simpleir_target_name(self)
    }
}

/// No current target realizes raw boxed `StackAlloc` with a complete header,
/// payload extent, and frame-owned lifetime. Use heap `Alloc` until that
/// contract exists; neither heap fallback nor a naked machine alloca is valid.
pub const BOXED_STACK_ALLOCATION_UNSUPPORTED: &str =
    "raw stack_alloc has no supported boxed frame allocation contract; use owned alloc";

/// The build profile (optimization aggressiveness). Mirrors the cargo profiles
/// the project ships (`release-fast`, `dev-fast`, `debug-with-asserts`); a more
/// aggressive profile spends more compile time chasing runtime speed.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum BuildProfile {
    /// `release-fast` — the production profile; maximal runtime speed.
    ReleaseFast,
    /// `dev-fast` — fast incremental builds with most optimizations on.
    DevFast,
    /// `debug-with-asserts` — debug build with assertions enabled.
    DebugWithAsserts,
}

/// Profile-guided-optimization data. **Reserved for Tier-5 W1** — no profiling
/// pipeline populates this yet, so it is always `None` in every constructor
/// here. It exists so the cost-model query API (`inline_budget`, `is_pgo_hot`)
/// already has the shape a future PGO pass will fill in, rather than bolting it
/// on later.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ProfileData {
    /// Names of functions a profile run found to be "hot" (executed above the
    /// hot-call threshold). Empty until PGO lands.
    pub hot_functions: std::collections::BTreeSet<String>,
}

/// The unified target plan. One instance describes exact runtime semantics,
/// latencies, cache hierarchy, and profitability thresholds for a
/// `(target, profile)` pair. Admission, lowering, and passes consult it
/// instead of reconstructing target policy.
///
/// Cost fields document the legacy constants they subsume; the
/// [`TargetInfo::native_release_fast`] constructor preserves those literals as
/// a behavioral firewall while also carrying the target's semantic contract.
///
/// Every shipped backend consumes final TIR and lowers the same SimpleIR
/// shapes (global slot sites, method sites, `list_reverse_slice`, cold Origin
/// frame locations), so those are not per-target choices (HF-821, HF-830).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TargetInfo {
    /// Backend this cost model targets.
    pub target: TargetKind,
    /// Build profile (optimization aggressiveness).
    pub profile: BuildProfile,

    /// Generated runtime/object-model requirement bits the target proves exact.
    pub supported_runtime_semantics: crate::tir::op_kinds_generated::SimpleIrRuntimeRequirements,

    // -- Latency / overhead model (abstract cost units) --------------------
    /// Cost of an integer binary op (add/sub/and/…). The unit baseline `1`.
    pub int_binop_cost: u32,
    /// Penalty (in the same units) of a mispredicted conditional branch.
    /// Drives [`TargetInfo::is_profitable_branchless_rewrite`]: a positive
    /// penalty means converting an unpredictable branch to branchless code
    /// (e.g. branchless boolean counting) pays off. Native cores have a deep
    /// pipeline (high penalty); WASM is interpreted/JITed by the host engine
    /// with a shallower model (lower penalty) but a branch still costs.
    pub branch_mispredict_cost: u32,
    /// Cost of a (non-inlined) function call: argument marshalling, the call/
    /// return, and the lost cross-call optimization. Feeds future inline ROI.
    pub call_overhead: u32,

    // -- Inlining thresholds (subsume passes.rs inline constants) ----------
    /// Max callee op count to inline by default. **Subsumes `INLINE_OP_LIMIT`
    /// (30).** Overridable per-build via `MOLT_INLINE_LIMIT`.
    pub inline_op_limit: usize,
    /// Larger op budget for PGO-hot callees. **Subsumes
    /// `PGO_HOT_INLINE_OP_LIMIT` (80).**
    pub inline_hot_op_limit: usize,
    /// Call-count above which a function is "hot" for inlining. **Subsumes
    /// `_PGO_HOT_CALL_THRESHOLD` (1000).** Consumed when `profile_data` is
    /// populated (Tier-5 W1).
    pub pgo_hot_call_threshold: u64,

    // -- Loop unrolling (subsume loop_unroll.rs constants) -----------------
    /// Max constant trip count to fully unroll. **Subsumes
    /// `MAX_UNROLL_TRIP_COUNT` (8).**
    pub unroll_max_trip: i64,
    /// Max loop-body op count to unroll (anti-bloat). **Subsumes
    /// `MAX_UNROLL_OPS` (20).**
    pub unroll_max_body: usize,

    // -- Global knobs ------------------------------------------------------
    /// When `true`, prefer code size over speed (e.g. WASM payload size).
    /// Reserved as a future gate on size-increasing transforms; not yet read
    /// by any pass (so it never changes a decision today).
    pub optimize_for_size: bool,

    /// PGO data (reserved; always `None` until Tier-5 W1).
    pub profile_data: Option<ProfileData>,
}

impl TargetInfo {
    fn runtime_semantics_for(
        target: TargetKind,
    ) -> crate::tir::op_kinds_generated::SimpleIrRuntimeRequirements {
        crate::tir::op_kinds_generated::simpleir_target_runtime_requirements(target)
    }

    // ----------------------------------------------------------------------
    // Constructors
    // ----------------------------------------------------------------------

    /// The behavioral firewall baseline: native Cranelift, `release-fast`, with
    /// every field set to the exact magic constant S2 deleted. Every pipeline
    /// decision made with this `TargetInfo` is bit-for-bit identical to the
    /// pre-S2 behavior. Used by tests, utility/roundtrip paths, and as the seed
    /// the target-aware constructors refine.
    pub fn native_release_fast() -> TargetInfo {
        TargetInfo {
            target: TargetKind::NativeCranelift,
            profile: BuildProfile::ReleaseFast,
            supported_runtime_semantics: Self::runtime_semantics_for(TargetKind::NativeCranelift),

            // Latency model. The branch-mispredict penalty being positive
            // makes `is_profitable_branchless_rewrite` return `true`, exactly
            // reproducing the prior unconditional branchless-count rewrite.
            int_binop_cost: 1,
            branch_mispredict_cost: 15,
            call_overhead: 10,

            // Inlining — the deleted passes.rs literals.
            inline_op_limit: 30,
            inline_hot_op_limit: 80,
            pgo_hot_call_threshold: 1000,

            // Unrolling — the deleted loop_unroll.rs literals.
            unroll_max_trip: 8,
            unroll_max_body: 20,

            optimize_for_size: false,
            profile_data: None,
        }
    }

    /// LLVM `release-fast` target semantics.
    pub fn llvm_release_fast() -> TargetInfo {
        TargetInfo {
            target: TargetKind::Llvm,
            supported_runtime_semantics: Self::runtime_semantics_for(TargetKind::Llvm),
            ..TargetInfo::native_release_fast()
        }
    }

    /// Attach PGO profile data (Tier-5 W1 hook). Consumed by
    /// [`TargetInfo::inline_budget`] and [`TargetInfo::is_pgo_hot`]. No
    /// profiling pipeline calls this yet.
    pub fn with_profile_data(mut self, data: ProfileData) -> TargetInfo {
        self.profile_data = Some(data);
        self
    }

    // ----------------------------------------------------------------------
    // Query API — the surface passes call instead of reading constants.
    // ----------------------------------------------------------------------

    /// The inline op budget for the callee named `name`. PGO-hot callees (per
    /// `profile_data`) get the larger [`Self::inline_hot_op_limit`]; everyone
    /// else gets [`Self::inline_op_limit`]. With no profile data (the only case
    /// today) this is always the base limit — identical to the prior behavior
    /// where the hot budget applied only to `SimpleIR::profile.hot_functions`.
    pub fn inline_budget(&self, name: &str) -> usize {
        if self.is_pgo_hot(name) {
            self.inline_op_limit.max(self.inline_hot_op_limit)
        } else {
            self.inline_op_limit
        }
    }

    /// The base inline op budget (no PGO). Mirrors what the inliner used as its
    /// `MOLT_INLINE_LIMIT`-overridable default.
    pub fn base_inline_op_limit(&self) -> usize {
        self.inline_op_limit
    }

    /// The PGO-hot inline op budget — the larger budget granted to hot callees.
    pub fn hot_inline_op_limit(&self) -> usize {
        self.inline_hot_op_limit
    }

    /// Whether a loop with this constant `trip` count and `body` op count
    /// should be fully unrolled. Subsumes the two `loop_unroll.rs` constant
    /// checks: positive trip ≤ [`Self::unroll_max_trip`] and body ≤
    /// [`Self::unroll_max_body`].
    pub fn should_unroll(&self, trip: i64, body: usize) -> bool {
        trip > 0 && trip <= self.unroll_max_trip && body <= self.unroll_max_body
    }

    /// Max constant trip count eligible for full unrolling.
    pub fn unroll_max_trip(&self) -> i64 {
        self.unroll_max_trip
    }

    /// Max loop-body op count eligible for full unrolling.
    pub fn unroll_max_body(&self) -> usize {
        self.unroll_max_body
    }

    /// Whether converting an unpredictable conditional branch into branchless
    /// code (the branchless boolean-counting rewrite) pays off on this target.
    /// True iff the branch-misprediction penalty is positive — which it is on
    /// every target we emit for, so this reproduces the prior *unconditional*
    /// branchless-count rewrite while making the decision explicit and tunable.
    pub fn is_profitable_branchless_rewrite(&self) -> bool {
        self.branch_mispredict_cost > 0
    }

    /// Whether this target has the canonical runtime observer that services
    /// pending calls and the eval breaker at generated Python safepoints.
    /// Targets without that runtime boundary must not receive compiler-created
    /// polls; an explicit poll in input IR remains a hard capability error.
    pub const fn supports_pending_call_eval_breaker_poll(&self) -> bool {
        self.supported_runtime_semantics.contains(
            crate::tir::op_kinds_generated::SimpleIrRuntimeRequirements::PENDING_CALL_EVAL_BREAKER,
        )
    }

    /// Whether `name` is a PGO-hot function per the attached profile data.
    /// Always `false` until PGO lands (no `profile_data` is populated).
    pub fn is_pgo_hot(&self, name: &str) -> bool {
        self.profile_data
            .as_ref()
            .is_some_and(|p| p.hot_functions.contains(name))
    }
}

/// Compiler arena placement requires an owner-lifetime proof, not a boolean hint.
pub const COMPILER_ARENA_PLACEMENT_UNSUPPORTED: &str =
    "compiler arena placement has no proved owner lifetime";

#[cfg(test)]
mod tests {
    use super::*;

    /// THE BEHAVIORAL FIREWALL. Every field of the native `release-fast`
    /// baseline must equal the exact magic constant S2 deleted. If any of these
    /// drifts, a pipeline decision silently changes — the #1 risk of this
    /// refactor. This test must stay green forever.
    #[test]
    fn native_release_fast_reproduces_legacy_literals() {
        let t = TargetInfo::native_release_fast();

        // Identity.
        assert_eq!(t.target, TargetKind::NativeCranelift);
        assert_eq!(t.profile, BuildProfile::ReleaseFast);

        // passes.rs inline constants.
        assert_eq!(t.inline_op_limit, 30, "INLINE_OP_LIMIT");
        assert_eq!(t.inline_hot_op_limit, 80, "PGO_HOT_INLINE_OP_LIMIT");
        assert_eq!(t.pgo_hot_call_threshold, 1000, "_PGO_HOT_CALL_THRESHOLD");

        // loop_unroll.rs constants.
        assert_eq!(t.unroll_max_trip, 8, "MAX_UNROLL_TRIP_COUNT");
        assert_eq!(t.unroll_max_body, 20, "MAX_UNROLL_OPS");

        // branchless_count: was applied unconditionally → must stay profitable.
        assert!(
            t.is_profitable_branchless_rewrite(),
            "branchless rewrite was unconditional pre-S2"
        );

        // PGO is reserved/empty.
        assert!(t.profile_data.is_none(), "PGO data must be reserved/None");
    }

    /// The query API reproduces the exact legacy decisions on the baseline.
    #[test]
    fn query_api_matches_legacy_decisions() {
        let t = TargetInfo::native_release_fast();

        // Inline budget: no profile data → base limit for every name.
        assert_eq!(t.inline_budget("anything"), 30);
        assert!(!t.is_pgo_hot("anything"));

        // Unroll: legacy was `trip > 0 && trip <= 8 && body <= 20`.
        assert!(t.should_unroll(8, 20));
        assert!(t.should_unroll(1, 0));
        assert!(!t.should_unroll(9, 1)); // trip too high
        assert!(!t.should_unroll(0, 1)); // non-positive trip
        assert!(!t.should_unroll(-3, 1)); // negative trip
        assert!(!t.should_unroll(4, 21)); // body too big
        assert_eq!(t.unroll_max_trip(), 8);
        assert_eq!(t.unroll_max_body(), 20);
    }

    #[test]
    fn pending_call_eval_breaker_poll_capability_matches_runtime_boundaries() {
        assert!(TargetInfo::native_release_fast().supports_pending_call_eval_breaker_poll());
        assert!(TargetInfo::llvm_release_fast().supports_pending_call_eval_breaker_poll());
    }

    #[test]
    fn generated_target_profiles_are_the_complete_runtime_capability_authority() {
        use crate::tir::op_kinds_generated::SimpleIrRuntimeRequirements as Requirement;

        assert_eq!(
            TargetInfo::native_release_fast().supported_runtime_semantics,
            Requirement::ALL,
            "a new runtime role must trigger an explicit native support audit"
        );
        assert_eq!(TargetKind::NativeCranelift.as_str(), "native");
        assert_eq!(TargetKind::Llvm.as_str(), "llvm");
    }

    /// PGO hook: when (someday) populated, hot callees get the larger budget;
    /// the mechanism is correct even though no pass populates it yet.
    #[test]
    fn pgo_hook_grants_hot_budget() {
        let mut hot = std::collections::BTreeSet::new();
        hot.insert("hot_fn".to_string());
        let t =
            TargetInfo::native_release_fast().with_profile_data(ProfileData { hot_functions: hot });

        assert!(t.is_pgo_hot("hot_fn"));
        assert!(!t.is_pgo_hot("cold_fn"));
        assert_eq!(t.inline_budget("hot_fn"), 80); // max(30, 80)
        assert_eq!(t.inline_budget("cold_fn"), 30);
    }
}
