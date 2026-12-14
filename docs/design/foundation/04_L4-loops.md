<!-- Foundation blueprint (architect swarm wf_18b24759-006, 2026-06-04). Arc: L4 loop-transform family: re-enable the 3 exception-gated passes + fix the range_devirt shape gap + L1 IV strength reduction -->

# Loop Optimization Re-Enablement and IV Strength Reduction — Architecture Blueprint

**Status (2026-11-17, HF-890).** `block_versioning`, `type_guard_hoist` and the TIR `TypeGuard` op
are deleted: nothing produced `TypeGuard`, so neither pass ever fired. Their sections below are
history. Design 78 (whole-program type flow) seeds proven facts instead of guards, and a context a
caller cannot prove gets a clone (its slice 3). The loop-unroll gate and IV strength reduction
parts of this blueprint remain HF-573's.

## 1. Problem Statement and Load-Bearing Nature

### The Production Regression

Commit `40bb0253b` (C2) made `CheckException` universal: every real function now carries at least one `CheckException` op. The `has_exception_handling` flag is set by `lower_from_simple.rs:319-330` on any function containing `TryStart | TryEnd | StateBlockStart | StateBlockEnd | CheckException`. This means `has_exception_handling == true` on virtually every non-trivial function.

Three loop optimization passes bail at the top on `has_exception_handling`:
- `loop_unroll.rs:250` — `find_unroll_candidates` returns empty
- `block_versioning.rs:378` — `run` returns early
- `type_guard_hoist.rs:90` — `run` returns early

Additionally `licm.rs:101-122` already solved this problem correctly: it does NOT bail wholesale on `has_exception_handling` and instead delegates the safety question to the per-op `is_hoistable` predicate (which gates on `opcode_is_pure_movable`, excluding `CheckException` and all exception-adjacent ops). The same design pattern is the correct fix for the other three passes.

The consequence: on every function in the standard compilation path, the three passes produce zero work. LICM already runs correctly. The perf gap is:
- No loop unrolling → tight counted loops (`for i in range(8):`) generate full loop overhead instead of straight-line code
- No block versioning → TypeGuard chains in loop successors are not specialized; unnecessary runtime type checks survive
- No type guard hoisting → loop-invariant `TypeGuard(%x, INT)` rechecked every iteration

### The range_devirt Non-Fire Issue

The blueprint's claim that `range_devirt=(0,0,0)` on real code indicates a separate problem: `range_devirt.rs` matches `IterNextUnboxed` in loop headers (`loop_roles`), but the frontend `for i in range(n):` may lower through a different shape depending on whether it arrives at TIR with a recognized `CallBuiltin("range")` + `GetIter` pair, or already as a direct `LoopHeader(ind_var)` 2-arg form from a different frontend path. The mismatch needs diagnosis before `loop_unroll` can fire even after the gate fix.

Specifically: `range_devirt.rs:152-158` only matches `IterNextUnboxed` (requiring `op.results.len() == 2`). It skips `ForIter`. The `_uses_unboxed` field at line 67 is dead — `ForIter` is in the enum comment but the match arm (line 157) is a bare `continue` for non-`IterNextUnboxed`. If the frontend emits `ForIter` instead of `IterNextUnboxed`, range_devirt silently skips it.

### The `block_versioning` and `type_guard_hoist` PredMap Hazard

Both passes use `am.get::<PredMap>(func)` which calls `dominators::build_pred_map` (full CFG including exception edges). With `CheckException` ops, this creates extra edges from every block containing a `CheckException` to its handler target. `block_versioning::find_loop_headers` uses `p.0 >= bid.0` back-edge detection on this augmented pred map — exception edges from high-numbered blocks to low-numbered handler blocks can create phantom "back-edges" that misidentify non-header blocks as loop headers, causing them to be skipped for versioning. Similarly `type_guard_hoist.rs:114` uses `p.0 >= bid.0` on the same full PredMap.

The fix: both passes must switch to a terminator-only predecessor map for back-edge detection. `dominators::build_pred_map_with(func, CfgEdgePolicy::TerminatorOnly)` already exists. A new `TerminatorOnlyPredMap` analysis needs to be registered in the `AnalysisManager`.

### The IV Strength Reduction Gap (L1)

`strength_reduction.rs:101-113` defers `FloorDiv` and `Mod` reductions because they require inserting a new `ConstInt` op — a block mutation. The comment says "deferred to Phase 3" (lines 104-110). The SCEV analysis (`scev.rs`) is already built and registered as an `AnalysisManager` analysis (S6). `AddRec` recurrences are already recognized for unit-step `for i in range(n):` loops. IV strength reduction (`i * stride` → `acc += stride` across back-edge) is entirely absent; `strength_reduction.rs` only performs scalar op simplification, not induction variable transformation.

This is load-bearing for the 5-year perf goals: every `for` loop with a body computing `i * stride` (array indexing, matrix strides, convolution offsets) re-multiplies each iteration instead of accumulating. It is also load-bearing for SIMD vectorization: a vector lane with a stride-multiply induction variable is a precondition for auto-vectorization recognizers.

---

## 2. Structurally Correct Design

### Design Principle

Follow the `licm.rs` model exactly: do NOT bail on `has_exception_handling`. Instead gate on `has_exception_handlers()` (the new predicate that excludes `CheckException`-only functions) for operations that are actually unsafe across handler boundaries. For the cases where the only hazard is the augmented-CFG pred map creating phantom back-edges, switch to the terminator-only pred map.

Every change is a narrowing of an over-conservative gate — it is conservative-correct by construction (the existing code is already correct in the regime where the gate fires; we only expand the regime where the pass runs).

### Design for Each Pass

**loop_unroll:** Gate `find_unroll_candidates` on `func.has_exception_handlers()` instead of `func.has_exception_handling`. A CheckException op in a loop body is NOT a hazard for unrolling: the unrolled clone of the `CheckException` op retains the same handler label (pointing at the fn-exit handler block), which is OUTSIDE the loop — correct. The only genuine hazard is a `TryStart`/`TryEnd` within the loop body (a `try` block inside the loop), which could mean a `CheckException` handler label inside a per-iteration scope. `has_exception_handlers()` catches exactly this case.

Additionally: `find_unroll_candidates` requires the loop to already be in the canonical `range_devirt` shape (header with 1 arg, comparison in header, Add in body). This requires `range_devirt` to have fired. See Phase 1 fix.

**block_versioning:** Two changes:
1. Gate on `func.has_exception_handlers()` instead of `func.has_exception_handling`
2. Replace `am.get::<PredMap>(func)` (line 382) with `am.get::<TerminatorOnlyPredMap>(func)` for the `find_loop_headers` call. The phase-2 predecessor rewiring (line 562) also reads `pred_map.get(&orig_bid)` — this must also use the terminator-only map so exception-edge predecessors are not incorrectly redirected to the specialized block.

The comment at lines 373-377 (the justification for why full PredMap == terminator-only PredMap when no exception handling) is no longer true. Delete the comment, replace the analysis used.

**type_guard_hoist:** Two changes:
1. Gate on `func.has_exception_handlers()` instead of `func.has_exception_handling`
2. Replace `am.get::<PredMap>(func)` (line 100) with `am.get::<TerminatorOnlyPredMap>(func)`. The back-edge detection at line 114 (`p.0 >= bid.0`) on the full pred map is the exact source of phantom back-edges from `CheckException → handler` arcs. With the terminator-only map, this detection is sound.

The comment at lines 94-98 (same justification, now false) must be deleted.

**New TerminatorOnlyPredMap analysis:** Register a new `AnalysisId::TerminatorOnlyPredMap` in `analysis/mod.rs`. Its `compute` calls `dominators::build_pred_map_with(func, CfgEdgePolicy::TerminatorOnly)`. It is CFG-sensitive, not ops-sensitive — same invalidation class as `PredMap`.

**range_devirt ForIter gap:** Add a match arm for `OpCode::ForIter` in `find_candidates` (line 153-158) that produces the `(elem_val, done_val)` pair. `ForIter` has a single result for the element value; the done flag is implicit in the CondBranch. Alternatively: confirm from the frontend whether real `for i in range(n):` ever produces `ForIter` vs `IterNextUnboxed`, and ensure the correct form is matched.

**IV Strength Reduction (L1):** Design a new TIR pass `passes/iv_strength_reduction.rs`. It runs AFTER `loop_unroll` and range_devirt in the pipeline, consuming `AnalysisManager::get::<ScalarEvolution>()`. For each loop, it identifies uses of the pattern `mul_result = Mul(iv, stride)` where `iv` is an `AddRec` over the loop and `stride` is loop-invariant. It transforms this by:
1. Computing the initial value `start * stride` and inserting it in the preheader as a new induction variable `acc0`
2. Adding `acc0` as a new block argument on the loop header
3. Replacing the `Mul(iv, stride)` use with `acc` (the current-iteration accumulator block arg)
4. Appending `acc_next = Add(acc, stride)` to the back-edge block (with `no_signed_wrap` if stride and IV are both proven bounded)
5. Threading `acc_next` as the block argument update on the back-edge terminator
6. Removing the original `Mul(iv, stride)` op if its result has no other uses

This requires block-mutation API support: inserting an op at the end of a block (before the terminator) and appending block arguments to a header and its predecessors. This mutation is already done by `range_devirt.rs` in `apply_transform` — the pattern is established.

---

## 3. Component Design

### 3.1 New Analysis: `TerminatorOnlyPredMap`

**File:** `/Users/adpena/Projects/molt/runtime/molt-passes/src/tir/analysis/mod.rs`

Add to `AnalysisId` enum:
```rust
/// Predecessor map over terminator edges ONLY (no implicit exception edges).
/// Used by back-edge detection in block_versioning and type_guard_hoist to
/// avoid phantom back-edges from CheckException -> handler arcs.
TerminatorOnlyPredMap,
```

Add to `AnalysisId::ALL` array (currently 10 entries; add as entry 11).

Add marker type and `impl Analysis`:
```rust
pub struct TerminatorOnlyPredMap;
impl Analysis for TerminatorOnlyPredMap {
    type Result = HashMap<BlockId, Vec<BlockId>>;
    const ID: AnalysisId = AnalysisId::TerminatorOnlyPredMap;
    const CFG_SENSITIVE: bool = true;
    const OPS_SENSITIVE: bool = false;
    fn compute(func: &TirFunction) -> Self::Result {
        dominators::build_pred_map_with(func, CfgEdgePolicy::TerminatorOnly)
    }
}
```

Update `cfg_sensitive` and `ops_sensitive` match functions at the bottom of `mod.rs` to include the new variant.

Update `assert_analyses_fresh` in `pass_manager.rs` macro invocation to include `TerminatorOnlyPredMap`.

### 3.2 Gate Fix: `loop_unroll.rs`

**File:** `/Users/adpena/Projects/molt/runtime/molt-passes/src/tir/passes/loop_unroll.rs`

Line 250: Replace `if func.has_exception_handling {` with `if func.has_exception_handlers() {`

Update the doc comment at line 14: change "No exception handling in the function." to "No real exception handler regions (TryStart/TryEnd/StateBlock) in the function. Functions that only contain CheckException observation ops — which merely forward a pending exception to the function-exit path — are eligible for unrolling because CheckException is a transparent pass-through, not a handler."

Add `CheckException` safety note to the soundness documentation at lines 1-52, explaining why duplicated `CheckException` ops in unrolled bodies are safe: they all point at the same fn-exit handler block, which is outside the loop and correctly models the "exception propagates immediately to caller" semantics.

### 3.3 Gate + PredMap Fix: `block_versioning.rs`

**File:** `/Users/adpena/Projects/molt/runtime/molt-passes/src/tir/passes/block_versioning.rs`

Add import: `use crate::tir::analysis::TerminatorOnlyPredMap;`

Line 378: Replace `if func.has_exception_handling {` with `if func.has_exception_handlers() {`

Lines 373-377: Delete the stale comment about full-CFG == terminator-only when no exception handling (now false).

Line 382: Replace `let pred_map = am.get::<PredMap>(func).clone();` with `let pred_map = am.get::<TerminatorOnlyPredMap>(func).clone();`

This one substitution fixes both uses of `pred_map` in the pass (`find_loop_headers` call at line 383 and the predecessor rewiring at line 562).

### 3.4 Gate + PredMap Fix: `type_guard_hoist.rs`

**File:** `/Users/adpena/Projects/molt/runtime/molt-passes/src/tir/passes/type_guard_hoist.rs`

Add import: `use crate::tir::analysis::TerminatorOnlyPredMap;`

Line 90: Replace `if func.has_exception_handling {` with `if func.has_exception_handlers() {`

Lines 94-98: Delete the stale comment.

Line 100: Replace `let pred_map = am.get::<PredMap>(func).clone();` with `let pred_map = am.get::<TerminatorOnlyPredMap>(func).clone();`

### 3.5 range_devirt ForIter Gap

**File:** `/Users/adpena/Projects/molt/runtime/molt-passes/src/tir/passes/range_devirt.rs`

In `find_candidates`, the match at lines 153-158:

```rust
let (uses_unboxed, elem_val, done_val) = match op.opcode {
    OpCode::IterNextUnboxed if op.results.len() == 2 && !op.operands.is_empty() => {
        (true, op.results[0], op.results[1])
    }
    _ => continue,
};
```

The `ForIter` op emits a single result for the element (the done flag is implicit in the CondBranch structure — when `ForIter` is in a header and the header's CondBranch is on the implicit termination). Diagnosis: grep for how `ForIter` is emitted in the frontend vs `IterNextUnboxed`. If `ForIter` has 1 result and relies on a separate done-flag value from the CondBranch condition, the devirt transformation is different enough that it should be treated as a separate `for_iter_devirt` pattern (already handled by `iter_devirt.rs`). The priority fix is to ensure that after `iter_devirt` runs, the result is in the `IterNextUnboxed` shape that `range_devirt` recognizes — or alternatively, that `range_devirt` runs after `iter_devirt` in the pipeline and the `ForIter` → `IterNextUnboxed` normalization happens first.

Current pipeline order (`pass_manager.rs:290-293`): `range_devirt` runs before `iter_devirt`. This is the ordering bug: `iter_devirt` may produce the canonical `IterNextUnboxed` shape that `range_devirt` needs, but it runs second. Swap the order to: `iter_devirt` first, then `range_devirt`. This is a pipeline reordering change in `build_default_pipeline`.

### 3.6 IV Strength Reduction Pass

**File:** `/Users/adpena/Projects/molt/runtime/molt-passes/src/tir/passes/iv_strength_reduction.rs` (new)

```rust
pub fn run(func: &mut TirFunction, am: &mut AnalysisManager) -> PassStats
```

Algorithm:
1. `if func.loop_roles.is_empty() { return stats; }` — fast path
2. Consume `am.get::<ScalarEvolution>(func)` and `am.get::<LoopForest>(func)`
3. For each loop header (from LoopForest, innermost first):
   a. For each `Mul(iv_candidate, stride_candidate)` op in the loop body:
      - Look up `iv_candidate` in the SCEV result: must be `AddRec { start, step, loop_header }` for THIS loop's header
      - `stride_candidate` must be `Invariant` (loop-invariant, confirmed by DefMap: defined outside the loop)
      - stride must be known (either `Constant` or `Invariant` SCEV form)
   b. If candidate found:
      - Resolve `start_val` and `stride_val` as SSA `ValueId`s (they may be ConstInt or loop-invariant values)
      - Compute `acc0 = start_val * stride_val` (either fold constant or emit a `Mul` in preheader)
      - Add `acc` as a new block argument to the loop header
      - Thread `acc0` from the preheader edge
      - In the loop body: find the back-edge increment block, append `acc_next = Add(acc, stride_val)` before the branch, thread `acc_next` on the back-edge
      - Replace all uses of the `Mul` result with `acc` (the current header block arg)
      - DCE the `Mul` op if result is now dead

**Block-mutation contract:** This pass creates new block args on the header and modifies predecessor terminators — it is `Mutates::Cfg` and must be registered as such in `build_default_pipeline`.

**Pipeline placement:** After `loop_unroll` (unrolling may eliminate loops entirely; run SR only on surviving loops), before `canonicalize` (so SCCP can fold the now-constant `acc` values in unrolled bodies). Insert between `loop_unroll` and `canonicalize` in `build_default_pipeline`.

**Registration in `mod.rs`:** Add `pub mod iv_strength_reduction;`

**Registration in `pass_manager.rs`:**
```rust
pass("iv_strength_reduction", Cfg, |f, am, _tti| {
    passes::iv_strength_reduction::run(f, am)
}),
```

---

## 4. Soundness Argument

### loop_unroll with CheckException

A `CheckException` op with attribute `value: <label>` carries an implicit CFG edge to the handler block. When the loop body is unrolled (cloned N times into a landing block), each clone of a `CheckException` in the body retains the SAME label value. The handler block is by construction outside the loop (it is the fn-exit handler block at the function level). Therefore:

- No iteration of the unrolled body can route to a mid-loop handler — there is none
- Each `CheckException` clone correctly propagates to the function-exit handler if an exception is raised
- The unrolled code has the same observable exception semantics as the original loop

This is provably sound: `has_exception_handlers()` is true only if there is a `TryStart`/`TryEnd` (a `try:` block) or `StateBlockStart`/`StateBlockEnd` (a generator state region) in the function. A function with only `CheckException` ops (no real handler) is safe to unroll because the exception-exit edge always exits the function entirely — it never re-enters the loop.

Adversarial case that MUST remain blocked: a `try:` block INSIDE a loop iteration — e.g., `for i in range(4): try: risky(i) except: handle(i)`. Here `TryStart`/`TryEnd` appear inside the loop body, `has_exception_handlers()` returns `true`, and unrolling is correctly refused.

### block_versioning and type_guard_hoist with TerminatorOnlyPredMap

Back-edge detection by `p.0 >= bid.0` is sound ONLY on the terminator-only CFG. A `CheckException` op creates an exception edge from its block to the handler block. Handler blocks typically have LOW `BlockId` values (they are allocated early during lowering). A block with a high `BlockId` containing `CheckException` creates an apparent "back-edge" `p.0 >= bid.0` to the handler — but this is NOT a loop back-edge, it is an exception arc.

Using `TerminatorOnlyPredMap` eliminates these phantom arcs. The back-edge detection then sees only genuine loop back-edges (block B with `Branch` or `CondBranch` targeting a lower-numbered header H), which is the correct structural invariant.

The `has_exception_handlers()` gate remains necessary: a TypeGuard inside a genuine `try` block has different semantics when hoisted out of the loop (if the exception handler RESETS a type assumption, hoisting the guard changes when the type check runs). The terminator-only pred map alone is not sufficient — you also need to not be inside a handler region.

**LICM already solved this:** `licm.rs:95-122` explains the design. It does not bail on `has_exception_handling` and instead trusts `is_hoistable` (which excludes all exception-adjacent ops). This arc applies the same insight to block_versioning and type_guard_hoist.

### IV Strength Reduction

The SCEV analysis already enforces the critical soundness rules (`scev.rs:39-56`):
- `AddRec` only created when `no_signed_wrap` attr is present (set by `range_devirt` for unit-step increments, `range_devirt.rs:475`)
- Degree-2 recurrences → `Unknown` (prevents the loop-IV accumulator OOM hazard, bug #15)

The IV-SR pass only transforms when SCEV returns a sound `AddRec`. The new accumulator induction variable `acc += stride` is a new `AddRec` over the loop. It may wrap if `stride` is large and the trip count is large — `no_signed_wrap` should be set on the new `Add(acc, stride)` only if `stride` is a small bounded constant (same logic `range_devirt` applies: safe for unit stride, not for unbounded stride). For non-constant or large stride, emit without `no_signed_wrap` and let SCEV classify the new IV as `Unknown` conservatively.

---

## 5. Legacy This Arc Deletes

### Stale Comments

- `block_versioning.rs:373-377`: the comment "Because the pass only proceeds when `has_exception_handling == false`, the cached full-CFG `PredMap` has no exception edges and coincides with the terminator-only predecessor relation" — this was the justification for the original bail-out. With the gate changed and the pred map switched, the comment is not only stale but actively misleading. DELETE.

- `type_guard_hoist.rs:94-98`: identical justification comment. DELETE.

### No Dual Paths

There is no legacy code path to delete for the gate changes — the passes simply had dead code branches (`if func.has_exception_handling { return; }`). The "legacy" being replaced is the incorrect over-conservative gate, replaced by the structurally correct narrower gate.

For IV-SR: `strength_reduction.rs:101-113` contains the deferred `FloorDiv`/`Mod` comments ("deferred to Phase 3"). After IV-SR lands and the block-mutation API is proven in production, `Phase 3` of `strength_reduction.rs` (the `//` and `%` power-of-two cases) should also be completed — those two `continue` cases become functional rewrites. This is a follow-on cleanup, not part of this arc.

---

## 6. Test Plan

### Rust Unit Tests

**loop_unroll.rs** — add to the existing `#[cfg(test)]` module:

Test name: `test_unroll_survives_check_exception_body`
Setup: Use `build_test_loop(0, 4, 1, 1)` (from the existing helper at line 1215), then add a `CheckException` op to the body block using `with_exception_label(99)` and add the matching `func.label_id_map` entry. Set `func.has_exception_handling = true` (which will be true in practice). Assert `stats.ops_added > 0` — the loop IS unrolled despite `has_exception_handling == true`, because `has_exception_handlers()` returns false.

Test name: `test_unroll_bails_try_in_body`
Setup: Build same loop, add a `TryStart` op to the body block. Assert `stats.ops_added == 0` — correctly refused.

**block_versioning.rs** — add:

Test name: `test_block_versioning_fires_with_check_exception`
Build a function with a TypeGuard on an int-producing value, no TryStart/TryEnd, but with `has_exception_handling = true` (set by adding a `CheckException` op). Assert `stats.values_changed > 0`.

Test name: `test_block_versioning_false_backedge_from_check_exception`
Build a function where `CheckException` creates an exception edge from a high-ID block to a low-ID block that would formerly be misidentified as a loop header. Assert that the non-loop block containing a TypeGuard IS versioned (would have been skipped due to phantom loop-header misidentification with the old full PredMap).

**type_guard_hoist.rs** — add:

Test name: `test_type_guard_hoist_fires_with_check_exception`
Build a loop function with `has_exception_handling = true` (no TryStart), loop-invariant TypeGuard in body. Assert `stats.ops_added > 0`.

**analysis/mod.rs** — add:

Test name: `test_terminator_only_pred_map_excludes_exception_edges`
Build a function with a `CheckException` op with `value: 5` and an entry in `label_id_map` mapping to block B5. Assert `TerminatorOnlyPredMap` result does NOT contain B5 as a predecessor of the handler block, while `PredMap` does.

### Differential Test Shapes (Python snippets)

All tests must be verified against CPython 3.12, 3.13, 3.14 on all backends (native, WASM, LLVM).

**Shape 1 — Counted loop with CheckException, no try block:**
```python
def sum_range(n):
    total = 0
    for i in range(n):
        total += i
    return total


assert sum_range(4) == 6
assert sum_range(0) == 0
assert sum_range(1) == 0
```
Expected: loop_unroll fires (trip count 4 ≤ cap), SCCP folds to constant. Post-unroll TIR should have no loop blocks.

**Shape 2 — Loop with try block inside (unroll must NOT fire):**
```python
def safe_sum(items):
    total = 0
    for i in range(4):
        try:
            total += items[i]
        except IndexError:
            pass
    return total


assert safe_sum([1, 2, 3, 4]) == 10
assert safe_sum([1]) == 1
```
Expected: loop_unroll does NOT fire. Function runs correctly.

**Shape 3 — TypeGuard hoisting across CheckException:**
```python
def typed_loop(x, n):
    result = 0
    for i in range(n):
        if isinstance(x, int):
            result += x + i
    return result


assert typed_loop(5, 4) == 26
assert typed_loop("s", 4) == 0
```
Expected: `isinstance` → TypeGuard, hoisted to preheader. `stats.ops_added > 0` in type_guard_hoist.

**Shape 4 — Adversarial: exception mid-unroll (CheckException in unrolled body must propagate correctly):**
```python
def raising_range(n, bad):
    total = 0
    for i in range(n):
        if i == bad:
            raise ValueError(f"bad {i}")
        total += i
    return total


try:
    raising_range(4, 2)
    assert False
except ValueError as e:
    assert "bad 2" in str(e)
assert raising_range(4, 99) == 6
```
Expected: if unrolled, the unrolled copy for iteration i=2 raises, propagates to function exit via CheckException, CPython-identical behavior.

**Shape 5 — BigInt correctness across loop (must not regress):**
```python
def sum_large(n):
    total = 0
    for i in range(n):
        total += i
    return total


assert sum_large(4) == 6
# 1<<60 should stay bigint-correct even if IV strength reduction fires
x = 1 << 60
result = sum_large(2)  # small trip, exercises unroll path
assert result == 1
```

**Shape 6 — IV strength reduction: stride multiply:**
```python
def stride_sum(n, stride):
    total = 0
    for i in range(n):
        total += i * stride
    return total


assert stride_sum(5, 3) == 30  # 0+3+6+9+12
assert stride_sum(4, 0) == 0
assert stride_sum(1, 7) == 0
```
Expected: `i * stride` converted to accumulator increment pattern. Perf gate: stride_sum on large n must be measurably faster than a naive multiply-each-iteration loop.

**Shape 7 — Block versioning with CheckException:**
```python
def versioned_add(x, y):
    if isinstance(x, int) and isinstance(y, int):
        return x + y
    return 0


assert versioned_add(3, 4) == 7
assert versioned_add(3, "s") == 0
assert versioned_add(1 << 60, 1) == (1 << 60) + 1  # BigInt path
```

**Shape 8 — range_devirt fires correctly (regression guard):**
```python
def counted_loop(n):
    s = 0
    for i in range(n):
        s += i
    return s


assert counted_loop(100) == 4950
assert counted_loop(0) == 0
assert counted_loop(1) == 0
```
Verify with `TIR_OPT_STATS=1` that `range_devirt: 1 values_changed` is in the output.

---

## 7. Perf-Gate Plan

For each shape, measure on each `(target, profile)` pair: `(native, release-fast)`, `(native, dev-fast)`, `(wasm, release-fast)`, `(llvm, release-fast)`.

**Benchmark: sum_range / sum N=8 iterations**
- Baseline (pre-fix): full loop overhead, 8 iterations, ~N × loop overhead
- Post-fix: straight-line unrolled code, SCCP folds to single ConstInt
- Expected: ≥2× speedup on native release-fast for trip_count ≤ 8
- Perf gate: result must be FASTER than CPython 3.12 on same workload

**Benchmark: stride_sum / N=10_000_000 iterations with constant stride**
- Baseline: Mul each iteration
- Post-fix: Add each iteration (1 ALU op vs 2)
- Expected: ≥10% faster for large N
- Gate: must maintain ≥1× CPython baseline

**Benchmark: typed_loop / TypeGuard in loop N=1_000_000**
- Baseline: TypeGuard executed N times
- Post-fix: TypeGuard executed 1 time (hoisted to preheader)
- Expected: 5-10% faster on pure compute-heavy loops
- Gate: ≥CPython

**Measurement tooling:** `tools/safe_run.py --rss-mb 2048 --timeout 30 -- python3 -m molt bench <file>`. Use `MOLT_SESSION_ID=bench-loop` to isolate. Use `TIR_OPT_STATS=1` to verify pass fire counts. Run 3 times, report median.

---

## 8. Risk, Rollback, and Dependency Notes

### Blocked By

None for Phase 1 (gate fixes + TerminatorOnlyPredMap). These are conservative narrowing changes on existing passes.

IV strength reduction (Phase 3) depends on:
- SCEV being registered and producing correct `AddRec` for the target loop shape (LANDED, S6)
- LoopForest analysis producing correct natural-loop bodies (LANDED, S1)
- Phase 1 (gate fixes, so the downstream loops are actually being processed)

### Unblocks

Phase 1 unblocks:
- Branchless count optimization firing on more functions (it already bails independently on `has_exception_handling` — this should be audited separately)
- Effective loop unrolling → SCCP folding → smaller code for counted loops
- Block versioning → eliminates runtime TypeGuard overhead in hot paths

Phase 3 (IV-SR) unblocks:
- Auto-vectorization recognizers (vectorize.rs) which need stride-uniform loop IVs
- Loop tiling / polyhedral analysis (polyhedral.rs) which reasons about array access patterns

### Miscompile Risks

**Risk 1 (loop_unroll):** A loop body that calls a function which may raise, and the caller function has no `TryStart` but the callee does. `has_exception_handlers()` checks the CALLER function only. This is correct: the callee's exceptions propagate via the return path, not via a handler block in the caller. The `CheckException` in the caller's unrolled body correctly propagates. Risk is LOW, already handled by the existing model.

**Risk 2 (block_versioning TerminatorOnlyPredMap):** If a handler block (reachable only via exception edge) contains a TypeGuard that should NOT be versioned, the terminator-only pred map causes it to be misidentified as having no predecessors (it has no terminator predecessors). The versioning candidate search would find it has no "any_proves" predecessors and skip it anyway. Risk is LOW — exception-only-reachable blocks would simply not get versioned.

**Risk 3 (IV-SR + BigInt):** If the IV is `MaybeBigInt` (not `RawI64Safe`), SCEV returns `Unknown` (cannot form `AddRec` without `no_signed_wrap`). IV-SR correctly skips it. The `i * stride` stays as-is. No miscompile. Explicitly verify with the `apply(f, 1<<60, 7)` shape from `representation_plan.rs`.

### Rollback

Each phase is an independent change. Rollback by reverting the specific pass file + analysis/mod.rs for TerminatorOnlyPredMap. No cross-pass state sharing means one broken pass doesn't corrupt another.

---

## 9. Phased Landing Sequence

### Phase 1: TerminatorOnlyPredMap + Gate Fixes (one atomic commit)

**Complete structural piece. Delivers: all three passes fire on CheckException-bearing functions.**

Tasks (in order, all in one commit):

- [ ] `/Users/adpena/Projects/molt/runtime/molt-passes/src/tir/analysis/mod.rs`: Add `TerminatorOnlyPredMap` variant to `AnalysisId`, add to `AnalysisId::ALL`, implement `Analysis` for `TerminatorOnlyPredMap`, update `cfg_sensitive`/`ops_sensitive` match arms
- [ ] `/Users/adpena/Projects/molt/runtime/molt-passes/src/tir/pass_manager.rs`: Add `TerminatorOnlyPredMap` to the `check!` macro in `assert_analyses_fresh` import list + macro body
- [ ] `/Users/adpena/Projects/molt/runtime/molt-passes/src/tir/passes/loop_unroll.rs` line 250: `has_exception_handling` → `has_exception_handlers()`; update doc comment at line 14
- [ ] `/Users/adpena/Projects/molt/runtime/molt-passes/src/tir/passes/block_versioning.rs` line 378: gate change; line 382: switch to `TerminatorOnlyPredMap`; delete stale comment lines 373-377; add import
- [ ] `/Users/adpena/Projects/molt/runtime/molt-passes/src/tir/passes/type_guard_hoist.rs` line 90: gate change; line 100: switch to `TerminatorOnlyPredMap`; delete stale comment lines 94-98; add import
- [ ] Add unit tests for all three passes as described in Section 6
- [ ] `cargo test -p molt-backend` — all tests green, zero new warnings
- [ ] Run differential shapes 1, 2, 3, 4, 7 on native backend
- [ ] Verify `TIR_OPT_STATS=1` shows loop_unroll/block_versioning/type_guard_hoist non-zero on shapes 1/3/7

### Phase 2: range_devirt Ordering Fix (one atomic commit)

**Complete structural piece. Delivers: range_devirt fires on real for-loops; counted loop unrolling becomes effective.**

Tasks:

- [ ] Investigate via `TIR_OPT_STATS=1` + `MOLT_DUMP_IR=1` on `for i in range(4): pass` whether `iter_devirt` fires first and produces `IterNextUnboxed`, or whether the frontend already emits `IterNextUnboxed` directly
- [ ] If iter_devirt produces the shape needed by range_devirt: swap pipeline order in `/Users/adpena/Projects/molt/runtime/molt-passes/src/tir/pass_manager.rs:290-293` to `iter_devirt` before `range_devirt`
- [ ] If frontend already emits `IterNextUnboxed`: diagnose why `range_devirt` does not find the pattern; the issue may be that `GetIter` is not emitted (frontend uses a different shape) — add the missing match arm or alternative detection path
- [ ] Run differential shape 8 to confirm `range_devirt: 1 values_changed`
- [ ] Run shape 1 to confirm loop_unroll fires end-to-end
- [ ] All tests green

### Phase 3: IV Strength Reduction Pass (one atomic commit)

**Complete structural piece. Delivers: `i * stride` → accumulator IV for all loops with constant-step SCEV AddRec IVs.**

Tasks:

- [ ] Create `/Users/adpena/Projects/molt/runtime/molt-passes/src/tir/passes/iv_strength_reduction.rs` with `pub fn run(func: &mut TirFunction, am: &mut AnalysisManager) -> PassStats`
- [ ] Add `pub mod iv_strength_reduction;` to `/Users/adpena/Projects/molt/runtime/molt-passes/src/tir/passes/mod.rs`
- [ ] Register in `build_default_pipeline` after `loop_unroll`, before `canonicalize`, as `Mutates::Cfg`
- [ ] Implement the transform as described in Section 3.6
- [ ] Unit tests: `test_iv_sr_constant_stride`, `test_iv_sr_loop_invariant_stride`, `test_iv_sr_bigint_skip` (MaybeBigInt IV → no transform)
- [ ] Differential shapes 5 and 6
- [ ] Perf gate: stride_sum(10_000_000, 3) must show improvement in `TIR_OPT_STATS` (iv_strength_reduction: N values_changed) and wall-clock measurement ≥ CPython
- [ ] `cargo test -p molt-backend` — all green, zero new warnings

### Phase 4: strength_reduction.rs Phase 3 Completion (one atomic commit)

**Complete structural piece. Delivers: `x // 2^k` → `x >> k` and `x % 2^k` → `x & (2^k-1)`.**

Tasks:

- [ ] Add block-level op-insertion helper (or reuse the pattern from `range_devirt::apply_transform` which inserts a `ConstInt` op inline) to `strength_reduction.rs`
- [ ] Implement `FloorDiv` → `Shr` and `Mod` → `BitAnd` reductions in `strength_reduction::run` (lines 101-110)
- [ ] Remove the "deferred to Phase 3" comments
- [ ] Tests: `test_floordiv_power_of_two`, `test_mod_power_of_two`, `test_floordiv_non_power_of_two_unchanged`
- [ ] Differential: `assert 100 // 4 == 25`, `assert 100 % 8 == 4`, `assert 7 // 3 == 2` (non-power, unchanged)
- [ ] All tests green

---

## Critical Implementation Notes

**On the `AnalysisId::ALL` array:** The `assert_analyses_fresh` function in `pass_manager.rs` iterates `AnalysisId::ALL` and calls a `check!` macro for each. When adding `TerminatorOnlyPredMap`, the `check!` macro body (around `pass_manager.rs:376`) also needs a new arm for `AnalysisId::TerminatorOnlyPredMap => check!(TerminatorOnlyPredMap)`. Without this, the debug self-check silently skips the new analysis.

**On `loop_unroll` and the header-1-arg requirement:** After Phase 2 fixes range_devirt firing, the loop shape will have exactly 1 block arg (the induction variable). The unroller's requirement at `loop_unroll.rs:271` (`header_block.args.len() != 1`) remains correct and unchanged.

**On the unrolled body's `CheckException` ops:** The shared operation clone preserves the typed exception label on each `CheckException`. This is correct: all clones point at the same handler label, which resolves to the same handler block outside the loop. No remapping needed.

**On Phase 3 IV-SR and Mutates::Cfg:** Adding block arguments to the loop header changes the block structure (block args are part of the block definition), so the pass is `Mutates::Cfg`. The `AnalysisManager::invalidate_cfg` will be called after it runs, clearing LoopForest, PredMap, ImmediateDoms, etc. This is correct — the loop structure is preserved but the AnalysisManager treats the function as potentially restructured.

---

## CORRECTION — empirically verified 2026-06-04 (native codegen, `MOLT_DUMP_IR`)

**The L4 gate fix is correct and sound but COMPLETELY INERT on real code. The
three passes fire 0 times BEFORE and AFTER `has_exception_handling →
has_exception_handlers()`. The premise (here and in the baton) that "the
exception gate is THE blocker disabling these passes on real code" is
INCOMPLETE — the passes were already inert for reasons INDEPENDENT of, and
predating, the exception gate.** This was found by implementing the full gate fix
(+ `TerminatorOnlyPredMap`), confirming 889 lib tests + 0 warnings, then dumping
real probes and measuring per-pass stats — all `(0,0,0)`. The implementation was
reverted (not landed) because shipping an inert prod-codegen change that implies
"loop opts re-enabled" would be false, and the block_versioning/type_guard_hoist
observation path is untested (nothing makes them fire).

Root causes, independent of the gate (these are the REAL L4 prerequisites):

1. **block_versioning + type_guard_hoist: NO `TypeGuard` ops are generated.** A
   polymorphic loop (`for x in items: total += x.value`) produces **zero**
   `TypeGuard` ops in the TIR (`grep TypeGuard` = 0, pre and post pipeline).
   Both passes exist solely to specialize/hoist `TypeGuard` ops; with none
   emitted by `type_refine` for real polymorphic-dispatch patterns, they have no
   candidates regardless of the gate. **Real prerequisite: emit `TypeGuard` ops
   for polymorphic attribute/method/operator dispatch** (in `type_refine` or the
   frontend lowering), so SBBV/guard-hoist have something to specialize.

2. **loop_unroll: TOTAL shape mismatch.** The detector requires a *canonical*
   loop — a **1-arg header** (the IV only) whose **terminator is the `CondBranch`
   with the comparison in the header**. Real `for i in range(N)` lowers to the
   OPPOSITE: a **multi-arg header** (IV + every loop-carried value, e.g. an
   accumulator `acc`) ending in a plain `Branch` to a **separate cond block** that
   holds the `Lt`. `range_devirt` does NOT canonicalize this — it only converts
   *iterator* loops (`IterNextUnboxed`), and the frontend already emits a
   **counted** loop (no `IterNextUnboxed`/`ForIter`/`GetIter` to match), so
   `range_devirt = (0,0,0)`. loop_unroll therefore fires on ~no real counted loop.
   (Both the integrated-program "swap iter_devirt before range_devirt" and this
   blueprint's "match `ForIter`" hypotheses are wrong: there is no iterator op in
   the loop at all.) **Real prerequisite: loop-shape canonicalization** (rewrite
   the frontend's `multi-arg-header → Branch → separate-cond-block` counted loop
   into the `1-arg-header + comparison-in-header` form) **AND generalize the
   detector to multi-arg headers** (thread loop-carried values through each
   unrolled iteration). This is a real, miscompile-sensitive structural arc, not
   a gate flip.

**Corrected L4 dependency order:** (a) `TypeGuard`-op generation for polymorphic
dispatch → unblocks block_versioning + type_guard_hoist; (b) loop-shape
canonicalization + multi-arg-header unroll generalization → unblocks loop_unroll;
(c) THEN the `has_exception_handlers()` gate fix + `TerminatorOnlyPredMap`, landed
WITH (a)/(b) so the passes are non-inert and the observation path is exercised by
real differential tests (the exception-mid-loop soundness case). The gate fix is a
~30-line change trivially re-applied as the last step of (c).

## 10. Closed-world loop analysis: the end state (2026-12-13)

**Status: design, not built.** This section replaces every loop fusion that the
front half recognized by syntax: the split-count kernel, the bounded bytearray
fill, the counted `while`, the sum, product, minimum and maximum reductions and
the dictionary-get increment. A census of pinned CPython 3.15.2 `Lib` (612
files), SQLGlot 30.24.0 and Django 6.1.2 found 0 to 5 sites of each shape; the
general forms have 90 to 1,252 Lib sites. One TIR analysis owns loop facts. It
proves them from closed-world premises, so the fast loop carries no guard.

The analysis extends the scalar evolution and value-range analyses that
already exist. It adds no second optimizer for the same facts. Sections 1-9
above stay HF-573's history; this section owns the end state.

### 10.1 What exists, what is defective, what this replaces

What exists in `runtime/molt-passes/src/tir/passes` (keep and extend):

| Pass or analysis | Role today |
| --- | --- |
| `scev` (`ScevExpr`, `TripCount` in `molt-ir/src/tir/numeric_facts.rs:443-492`) | Affine `AddRec {start, +, step}` per header argument. Refuses a degree-2 recurrence (soundness rule 3) and any increment without `NoSignedWrap` (rule 1). |
| `value_range` | Intervals from SCEV, edge-scoped guard narrowing, container lengths and `len(c)` symbols. |
| `counted_loop` | The one `CountedLoop` descriptor for `for i in range(...)`. |
| `range_devirt`, `iter_devirt` | Remove the iterator protocol from `range` and exact-list loops. |
| `bce` | Thin consumer: marks `ProofKind::BoundsChecked` from value-range queries. |
| `checked_int_loops` | HF-857: loop versioning with exact transfer for exact-int accumulators. |
| `loop_unroll`, `licm`, `strength_reduction`, `branchless_count`, `poll_strip_mining` | Consumers of the facts above. |

**Firing census (2026-12-13).** "Keep and extend" assumed these passes act on
real IR. Most do not. One farm build per program (Cranelift, Python front end,
main `2eee884196`) counted, per pass, the functions it changed:

| Program | Functions | With loop roles | `range_devirt` | `iter_devirt` | `bce` | `checked_int_loops` | `licm` |
| --- | ---: | ---: | ---: | ---: | ---: | ---: | ---: |
| `bench_range_iter.py` | 146 | 6 | 0 | 0 | 0 | 1 | 2 |
| `bench_sum_list.py` | 146 | 6 | 0 | 0 | 0 | 0 | 3 |
| `list_length_writer_during_iter.py` | 156 | 15 | 0 | 0 | 0 | 2 | 12 |
| `sqlglot_pipeline.py` | 1,354 | 85 | 0 | 0 | 0 | 9 | 48 |

The TIR dumps give the reasons:

- `for i in range(n)` arrives already counted: the front end's
  `LoopIndexStart`/`LoopIndexNext` fusion emits an `i64` header argument with
  `lt` and `add`. `range_devirt` has nothing left to do.
- `for x in xs: total += x` arrives as the `vec_sum` carrier, and
<<<<<<< ours
  `[i for i in range(n)]` as `list_from_range`. No loop remains. These
  benchmark-shaped fusions pre-empt the general passes.
=======
  `[i for i in range(n)]` as `list_from_range`. No loop remains.
>>>>>>> theirs
- A plain `for x in xs:` loop fails `iter_devirt`'s candidate check three
  ways. The iterator is a `Copy` carrier with origin `iter`, not `GetIter`.
  `IterNextUnboxed` sits in the block after the `LoopHeader`, followed by a
  `check_exception`, and the `CondBranch` on its `done` result comes three
  blocks later. The list comes from a `list_new` carrier, not `BuildList`.
- So `bce` sees no devirtualized index and no symbolic length.
<<<<<<< ours
- No pass test noticed, because each builds the shape its pass expects.
  The reference oracle's fired check now owns this
  ([25_op_kind_registry.md](25_op_kind_registry.md), "What the fired check
  found on day zero").
=======
>>>>>>> theirs

On main, the Rust front half lowers `for` only in stateful bodies, so every
loop above came from the Python front end. The Rust `for_loop` on the
front-half lane emits the same `Iter` carrier, with no `check_exception`
between `IterNext` and the break (read from source, not built). The
expected counts in 10.5 therefore assume slice 1 first makes the IR reach
these passes: one iterator protocol shape from both front ends, and the
front-half fusions retired.

What is defective or dead:

- **Length facts ignore position (HF-204).** `value_range/lengths.rs` records
  a `BuildList` length and a `len(c)` symbol once per function. A later `pop`
  does not end either fact. `bce` had no length-writer check, so the first
  loop shape it fired on could make an unchecked read out of bounds. Fixed
  as premise 4's mechanism: the value range names its witness and `bce`
  checks it against MemorySSA (`length_writer.rs`; the census shows no
  live client yet).
- **`iter_devirt` reads the length once.** It replaces `GetIter` with one
  `len` in the setup block (`iter_devirt/transform.rs:18-24`) and admits any
  exact list defined outside the loop. CPython's list iterator reads the
  length at every step. A body that appends or pops changes the trip count in
  CPython and not in Molt. This is HF-204's defect in a second producer.
  Fixed: the setup-block length stays only when no MemorySSA def in the loop
  body may write container storage; otherwise the header reads `len` before
  each comparison. The census shows the pass does not fire today, so the fix
  is pinned by a TIR test, not a differential.
- **The fact depends on the representation.** SCEV rule 1 forms an `AddRec`
  only from an increment flagged `NoSignedWrap`. A Python `int` add never
  wraps, so the recurrence is exact over the integers whatever the carrier.
  The flag answers a different question: does the value fit `i64`?
- **IV strength reduction (section 3.6) was never built.**
- **`vectorize.rs` is deleted.** `05_L2-simd.md` still cites it as live.

What this replaces:

- The front-half fusions: `LoopIndexStart`/`LoopIndexNext`, `VecSum`,
  `VecProd`, `VecMin`, `VecMax`, `BytearrayFillRange`, `DictStrIntInc`,
  `StringSplitWsDictInc`, `StringSplitSepDictInc` and `OrdAt`. Each is a
  syntactic recognizer in `runtime/molt-backend/src/source_bodies/loops.rs`,
  `source_bodies.rs` or `source_bodies/calls.rs`, with a Python twin and a
  backend lowering in `molt-backend-native/src/codegen_ssa` or the generated
  runtime-call map.
- The position-blind tables in `value_range/lengths.rs` and the once-read
  length in `iter_devirt`.
- The `NoSignedWrap` precondition on `AddRec`.

### 10.2 Facts and lattices

All three facts live in one cached analysis, `LoopFacts`, keyed on the loop
forest. `scev` and `value_range` become its two halves; no consumer reads a
copy.

**Chains of recurrences.** Each exact-int SSA value in a loop gets a chain
of recurrences (CR) over that loop, after Bachmann, Wang and Zima:
`{φ0, ⊙1, φ1, ..., ⊙k, φk}` with each `⊙` in `{+, *}`. `{s, +, c}` is an
affine induction variable. `total += i` over `{0, +, 1}` is
`{t0, +, 0, +, 1}`, a degree-2 polynomial. `x *= 2` is `{x0, *, 2}`. In a
nest, a coefficient may itself be a CR of an outer loop (multivariate CRs,
Kislenkov, Mitrofanov and Zima). The algebra (CR addition, multiplication by
an invariant, CR times CR) follows van Engelen's rules.

The per-value lattice is `⊥ < Constant < Invariant(v) < CR(k) < ⊤`, with
length `k` capped at 3. The fixpoint initializes header arguments to `⊥`,
evaluates blocks of each loop in reverse postorder, inner loops first, and
joins at headers: equal forms stay; any two different forms, a form longer
than 3, or a coefficient that varies in the loop go to `⊤`.

Termination: every transfer function is monotone, and a value changes at most
twice (`⊥` to one form, that form to `⊤`), because a join of two distinct
forms goes straight to `⊤`. The worklist therefore runs at most `2·V` value
changes, and each change revisits only that value's users.

Soundness: the CR is a fact about mathematical integers. It needs only that
each operand is an exact `int` (or `bool`, whose `+` and `*` return exact
`int`) and that each operator is the builtin one (10.3). It does not need
`NoSignedWrap`. Whether the value fits `i64` is a separate range question
(premise 5), answered from the CR and the trip count.

**Reductions.** A reduction is a header argument `r` with one preheader
incoming `r0` and, on every back edge, `r' = r ⊕ x`, where the loop uses `r`
only as the left operand of that `⊕`. The operator comes from one closed
table:

| `⊕` on exact operands | Associative | Commutative | Kind |
| --- | --- | --- | --- |
| `int +`, `int *` | yes, exact over Z | yes | `Reassociable` |
| `min`, `max` on `int` | yes | yes | `Reassociable` |
| `min`, `max` on `float` | no: NaN order decides | no | `Ordered` |
| `float +`, `float *` | no | yes | `Ordered` |
| `str +` | yes | no | `Ordered` |
| `d[k] += 1`, `d[k] = d.get(k, 0) + 1` with exact `str` or `int` keys | per key | yes | `Histogram` |

The lattice per header argument is `⊥ < Reduction{op, kind} < ⊤`, joined like
the CR lattice and with the same termination argument. A scalar loop needs
neither associativity nor commutativity to keep the accumulator raw. A
`Reassociable` kind also licenses interleaved accumulators and the SIMD
widening that `05_L2-simd.md` owns. `Ordered` forbids both. Histograms follow
Ginsbach and O'Boyle's general reductions.

**Inequality graph for bounds.** After Bodík, Gupta and Sarkar (ABCD): the
nodes are exact-int SSA values and length versions; an edge `a → b` with
weight `c` states `b ≤ a + c`. Sources of edges: edge-scoped guards (an `Lt`
true edge gives `i ≤ n - 1` in the dominated region), CR monotonicity with
the trip count, and `0 ≤ len@v ≤ isize::MAX`. The query `i < len(c)` is a
demand-driven shortest-path test from `len(c)@v` to `i` with weight at most
`-1`. The graph replaces `value_range`'s `symbolic_lt_bound` and `len_of`
maps, which are its one-edge special case.

A **length version** `len(c)@v` is an SSA name for the length of container
`c` at a program point. Each possible length write to `c` begins a new
version (10.6). A fact about `len(c)@v` holds only where `v` reaches. This is
HF-204's position-aware length.

### 10.3 Closed-world premises: proof, not guard

Each fact is a proof because a whole-program premise names every possible
writer. When a writer exists, the pass refuses the fact and records a typed
`LoopFactRefusal` (one closed enum, spelled like `InlineWhyNot` in
`call_facts/model.rs:170`). The fact graph reports it at the loop's source
site in this form:

```text
loop-facts: refused <fact> for <value> at <file>:<line>: <refusal> (<writer> at <file>:<line>)
```

| # | Premise | Fact it licenses | Possible writer: the pass refuses | `LoopFactRefusal` |
| --- | --- | --- | --- | --- |
| 1 | `range`, `len`, `enumerate`, `zip`, `sum`, `min`, `max`, `ord` reach the loop through a proven builtin load (the `IdentityMask` in `molt-python-identity`; `call_binding/builtin_loads.rs`) | The trip count, the element source and the reduction operator | A store to the module global of that name, `builtins.<name> = ...`, `del`, or a `globals()` mapping write that discovery records for the name | `BuiltinRebound` |
| 2 | Each operand has an exact type from typed SSA (`exact_result_proof`): `int`, `bool`, `float`, `str`, `list`, `bytearray`, `dict` | Operator meaning, element type, no Python callback | A type fact that joins a subclass or a user class; the refusal names the producer of the inexact fact | `InexactOperand` |
| 3 | Builtin operators are fixed. CPython itself rejects attribute stores on builtin types; spec 0216 excludes runtime monkeypatching of user classes | `⊕` is the table row, not a dispatch | For a user class only: a store to the class dictionary of a dunder the loop uses (`C.__add__ = f`, `setattr(C, ...)`) that reaches the class | `OperatorWriter` |
| 4 | No other writer changes the container's length between the length read and the use: the container does not escape to a call whose effect summary may write it, to a global, a cell, a heap object or another thread | `len(c)@v` holds in the loop; a bounds check hoists | A length-writing op on `c` or an alias in the loop (`append`, `extend`, `insert`, `pop`, `remove`, `clear`, `del c[...]`, a slice store, in-place `+=` or `*=`); a call with a may-write summary; publication to a thread-visible location. `str`, `bytes` and `tuple` have no length writer | `LengthWriter`, `Published` |
| 5 | The IV stays in `i64` with no per-iteration check: from the CR `{s, +, k}` and the trip count, the analysis computes the last body value and the final failed-guard value `last + k` in `i128`; both lie in `i64` | A raw `i64` carrier with plain `add` | No writer: the refusal names the producer of an unbounded `start`, `stop` or `step` (for example `int(text)`). The loop then takes one preheader test or `checked_int_loops` versioning, never a check per iteration | `UnboundedBound` |
| 6 | No frame-local writer reaches a frame of this function: no `frame.f_locals` store (a write-through proxy since PEP 667), no `sys.settrace` or `sys.monitoring` registration whose callback can write locals. The whole-program frame-locals writer fact of HF-901 is the one authority; this pass reads it | The IV and accumulator live only in SSA inside the loop | A reachable `f_locals` store or trace or monitoring registration, by call-graph reachability to this function | `FrameWriter` |

Exactness (premise 2) comes only from a proof. An annotation admits
overriding subclasses and never gives it. Today's sources are the exact
scalar solver and builtin-sequence allocation sites: alias analysis maps
the root of each allocation whose generated intrinsic result type is a
`list` or `tuple` to that exact type (`BuildList` today;
`op_semantics::code_free_container_read` reads the map). Future sources:
`BuildTuple` once it has a tuple result-type fact, constructor calls with a
proven builtin binding (`list(...)`, `tuple(...)` through premise 1), and
comprehension results.

Premise 4 is checked against MemorySSA, the one authority for which write
a read sees (`length_writer.rs`). A length fact proved at a witness (the
allocation or the `len` read) holds at an access when the version the access
observes is defined at the witness or before it on every path:
1. A writer between them is a MemorySSA def that the access observes, or it
   reaches the access through a phi.
2. A def or phi that is at the witness or before it on every path has
   nothing of that kind below it before the access.
3. So the observed version reaches back to the witness only when no writer
   intervenes. The witness writes no length, so its own version is safe.

Premise 5 is where `len`-derived bounds pay: `range(len(xs))` has
`0 ≤ stop ≤ isize::MAX < i64::MAX`, so no test exists at all. Today
`iter_devirt` uses this argument for its own `+1` counter
(`iter_devirt/transform.rs:131-143`).

### 10.4 Transformations as late-TIR bodies

Each transformation emits late TIR over primitives that every backend already
lowers: block arguments, `Add`, `Lt`, `CondBranch`, `Index` and `StoreIndex`
carrying `BoundsChecked`, `IsInlineInt`, `UnboxInlineInt`, `CheckedAdd` and
the exact-transfer edges of `checked_int_loops`. None adds an emitter family.

**Counted loop.** The `range_devirt` shape, with the IV as a raw `i64` header
argument when premise 5 holds:

```text
preheader:  br H(s_raw, acc0, ...)
H(iv, acc, ...):  c = Lt(iv, stop_raw); cond_br c, Body, Exit
Body:  ...; iv' = Add(iv, k); br H(iv', acc', ...)
```

The IV is boxed only where a use needs a Python object. `LoopIndexStart` and
`LoopIndexNext` have no remaining producer and leave the op table. The counted
`while i < n:` loop is the same shape; no recognizer for it exists.

**Reduction.** The accumulator becomes a raw `i64` or `f64` header argument.
It is boxed once on each loop exit and on each exception edge where it is
live (10.6). For an exact-int `+` without a proven range, the update is
`CheckedAdd` with exact transfer, which `checked_int_loops` already emits.
`sum(xs)` over an exact `list` is the `iter_devirt` loop plus this
reduction, inlined from the builtin's late-TIR body; `VecSum` and its
siblings have no remaining producer.

**Bounded fill.** `for i in range(a, b): buf[i] = v` with `buf` an exact
`bytearray` or `list`, `v` invariant and premise 4: the hoisted bounds check
below proves every store, and the body becomes one unchecked `StoreIndex`.
LLVM's loop-idiom pass turns that loop into `memset`. Cranelift keeps the
loop. TIR has no bulk-store primitive. Decision 1 rules on adding one.

**Hoisted bounds check.** For `Index(c, f)` or `StoreIndex(c, f, x)` where `f`
is `{a, +, k}` over a counted loop with trip count `n` and `len(c)@v` is
invariant in the loop: the preheader computes the first and last index in
`i128` and tests `0 ≤ min ∧ max < len(c)@v`. The test is exact (if and only
if every access is in bounds), has no effect and cannot raise. On success the
fast loop runs with every access marked `BoundsChecked`. On failure the
original loop runs unchanged and raises `IndexError` at the first
out-of-bounds iteration, or wraps a negative index as Python does. The
versioning reuses `region_clone` and the shared SSA updater, as
`checked_int_loops` does.

### 10.5 Clients in census order

The census (pinned CPython 3.15.2 `Lib` without tests, SQLGlot 30.24.0,
Django 6.1.2, and the 96 micro-benchmarks in `bench/` and
`tests/benchmarks/`) counts general forms, not the fused shapes:

| Client | Lib | SQLGlot | Django | Bench | Fact |
| --- | ---: | ---: | ---: | ---: | --- |
| `for ... in range(...)` | 197 | 11 | 39 | 46 | CR, premise 5 |
| `for` with an accumulator | 90 | 10 | 39 | 37 | Reduction |
| Augmented assignment to a name (any site) | 1,252 | 89 | 326 | 175 | CR or reduction when in a loop |
| Subscript augmented assignment (`d[k] += 1`) | 96 | 13 | 22 | 11 | Histogram |
| Affine `while` | 18 | 3 | 3 | 69 | CR |
| `d[k] = d.get(k, 0) + 1` | 4 | 0 | 1 | 0 | Histogram |
| `ord(s[i])` | 4 | 0 | 0 | 3 | CR index into immutable `str` |
| `sum(...)` of a loop (benchmark free rider) | 5 | 0 | 0 | 8 | Reduction |
| Bounded `bytearray` fill (free rider) | 0 | 0 | 0 | 2 | Hoisted bounds check |
| `split()` count (free rider) | 0 | 0 | 0 | 0 | Histogram over a split loop |

Expected retired instructions per iteration on arm64, from the instruction
sequence each body lowers to; slice proofs measure them. The C reference is
`clang -O2` on the same loop with the same per-iteration work (clang replaces
a pure sum by its closed form; so does this design when no observer exists,
by CR final-value replacement, and both then cost 0 per iteration).

| Loop | Today | Target body | Target | C | Ratio |
| --- | --- | --- | ---: | ---: | ---: |
| `for i in range(n): total += i` | `LoopIndexStart`/`LoopIndexNext` fusion, already counted; 361 (`call_anatomy.md` 2.3); branchy body 2.09G/30M ≈ 70 on LLVM (stage 6) | `add`, `add`, `cmp`, `b.lt`; poll amortized by `poll_strip_mining` | 4-5 | 4 | ≤1.25 |
| `for x in xs: total += x`, exact `list[int]` | `vec_sum` carrier (front-end fusion); a loop with any other body takes the generic iterator | `ldr`, tag test (2), unbox, `adds`, `b.vs`, index `add`, `cmp`, `b.lt` | 9 | 4 | 2.25 |
| `ord(s[i])` over ASCII `str` | `OrdAt` fusion | `ldrb`, `add`, `add`, `cmp`, `b.lt` | 5 | 4 | 1.25 |
| `d[k] += 1`, exact `str` key | two hash lookups | one find-or-insert, cached hash | ≈ 25 | ≈ 15-20 | ≤1.7 |
| bounded fill, `bytearray` | `BytearrayFillRange` | `strb`, `add`, `cmp`, `b.lt` (LLVM: `memset`) | 4 (LLVM ≈ 0.1/byte) | ≈ 0.1/byte | over the bar on Cranelift |

The "Today" column is what the front-end fusions and the generic iterator
<<<<<<< ours
cost, corrected 2026-12-13 to the shapes the census observed. No row reaches `range_devirt`, `iter_devirt` or `bce` today (10.1
=======
cost. No row reaches `range_devirt`, `iter_devirt` or `bce` today (10.1
>>>>>>> theirs
census), so every target assumes slice 1 makes the IR reach them first.

Two rows miss the bar and stay open in the ledger. The list sum pays the tag
test until a list storage fact proves every element an inline int; that fact
belongs to the list layout owner, not to this analysis. The Cranelift fill
misses until decision 1 is ruled.

### 10.6 Invalidation, exception order and frame state

What ends a fact:

- **A length version ends** at any op from premise 4's writer list on `c` or
  on a value that may alias `c`, at any call whose effect summary may write a
  container reachable from its arguments, and at publication. After
  publication, every read of the length is its own version: another thread
  or an opaque call may write it. A finalizer cannot reach an unpublished
  container, so releases inside the loop do not end the version
  (`finalizer_loop_append_release.py` is the differential that watches this).
- **A CR ends** at a header argument with a second distinct incoming value,
  including re-entry through an exception edge (`value_range/tests.rs`
  already checks that bypass and re-entry license no hull), and at a
  premise-6 writer. The cold slow loop of `checked_int_loops` is irreducible
  and gets no facts.
- **A reduction ends** when the loop uses the accumulator anywhere except the
  update. The value keeps its CR or checked carrier.

How a transformed loop keeps exception order and frame state:

- No transformation reorders, adds or removes an op that can raise. Every
  `CheckException`, call and store keeps its place.
- A raw IV or accumulator crosses an exception edge as a raw value and is
  boxed at the landing, before the handler or the traceback can read it.
  Python ints are exact, so the boxed value equals the value CPython holds
  after the same number of updates. The frame home for `i` and `total` is
  written on those edges and at loop exit only; `frame_home_loop_observation.py`
  checks the observable state.
- The hoisted bounds check is exact and effect-free. When it fails, the
  unmodified loop runs, every earlier iteration's effects happen, and the
  first out-of-bounds access raises at its own source line.
- Interleaved accumulators (`Reassociable` only) give the same final value
  over Z. Each partial sum keeps its exact transfer, so a bigint result is
  exact. Floats are never reassociated.

### 10.7 Slices

Each slice lands alone, deletes what it replaces in the same change, and
proves itself with a differential family plus instructions retired on named
programs, interleaved against its base per `docs/BENCHMARKING.md`.

1. **Length versions and the inequality graph (closes HF-204's length part).**
   Replace `value_range/lengths.rs`'s tables and `symbolic_lt_bound`/`len_of`
   with length versions and the graph. `iter_devirt` admits a list only when
   no length writer is in the loop; otherwise it reads `len` at each step, as
   CPython does. The IR verifier rederives each `BoundsChecked` fact (HF-204's
   end condition). Proof: `iterator_mutation_during_iter.py`,
   `list_slice_lifecycle.py`, `finalizer_loop_append_release.py`, and
   HF-204's `xs[n - 1]` after `xs.pop()` only if no existing case catches
   it; instructions on `bench_sum_list.py` and `bench_range_iter.py`.
   Deletes: the position-blind tables. No Python twin owns this.
2. **Chains of recurrences over Z and premise 5.** `ScevExpr` becomes the CR
   form; `NoSignedWrap` leaves the fact and stays a representation flag;
   counted `for` and `while` loops get raw IVs with no per-iteration check.
   Proof: `builtins_symbol_range_4d55af37.py`, `counted_loop_unroll.py`,
   `counted_loop_unroll_exception.py`, `checked_loop_unproven_bound.py`
   (premise 5 refused), `callback_frame_locals_writer.py` (premise 6), plus range bounds near `i64::MAX` and negative steps if no
   case covers them; instructions on `bench_sum.py`,
   `bench_deeply_nested_loop.py` and `bench_loop_invariant_shift.py`.
   Deletes: `LoopIndexStart`/`LoopIndexNext` and their lowering, the
   counted-loop arms of `source_bodies/loops.rs`, and the counted-loop parts
   of `src/molt/frontend/lowering/loop_lowering.py` and
   `src/molt/frontend/visitors/statement_control_flow.py`.
3. **Reductions and histograms.** The reduction fact, raw accumulators with
   edge boxing, `sum`/`min`/`max`/`prod` as late-TIR bodies over the
   `iter_devirt` loop, and histogram updates as one find-or-insert runtime
   call. Proof: `builtin_reductions.py`, `fused_loop_semantics.py`,
   `checked_loop_inline_bound.py`, plus bigint overflow mid-sum, NaN
   order for float `min`/`max` and an accumulator read in a handler if no
   case covers them; instructions on `bench_sum_list.py` and
   `bench_counter_words.py`. Deletes: `VecSum`, `VecProd`, `VecMin`,
   `VecMax`, `DictStrIntInc`, `StringSplitWsDictInc`, `StringSplitSepDictInc`
   with their op rows and lowering, the reduction and split arms of
   `source_bodies/loops.rs` and `source_bodies.rs`,
   `src/molt/frontend/visitors/call_reductions.py`, and the dict-increment
   parts of `statement_assignments.py` and
   `serialization_collection_ops.py`.
4. **Hoisted bounds checks and bounded fill.** Loop versioning on the exact
   preheader test; `ord(s[i])` as `Index` plus `ord` on an exact `str`.
   Proof: `bytes_bytearray_ops.py`, `builtin_chr_ord.py`,
   `checked_loop_short_ascii.py`, plus an out-of-bounds index at iteration
   `k` after visible effects if no case covers it; instructions on the
   bench fill and `ord` programs. Deletes: `BytearrayFillRange` and `OrdAt`
   with their lowering, the remaining arms of `source_bodies/loops.rs` and
   `source_bodies/calls.rs`, `serialization_loop_string_async_ops.py`, and
   the `ord` part of `call_dispatch_builtin_scalar.py`.

### 10.8 Sources, prior art and rejected alternatives

| Source | Use here | License or access |
| --- | --- | --- |
| Bachmann, Wang, Zima, "Chains of Recurrences: a Method to Expedite the Evaluation of Closed-form Functions", ISSAC 1994, 242-249 | The CR form | Paper; ideas only |
| Zima, "Simplification and Optimization Transformations of Chains of Recurrences", ISSAC 1995, 42-50; Kislenkov, Mitrofanov, Zima, ISSAC 1998 | CR simplification; multivariate CRs | Paper |
| van Engelen, "Efficient Symbolic Analysis for Optimizing Compilers", CC 2001, LNCS 2027, 118-132 | CR algebra for induction variables | Paper |
| Gerlek, Stoltz, Wolfe, "Beyond Induction Variables", TOPLAS 17(1), 1995, 85-122 | SSA-driven sequence classes (polynomial, geometric, periodic, wrap-around) | Paper; title, venue, volume, pages 85-122 and DOI 10.1145/200994.201003 verified; Gerlek as author and Wolfe as adviser verified through Gerlek's thesis; Stoltz as co-author not verified |
| LLVM `ScalarEvolution.cpp` and `LoopIdiomRecognize` | Reference implementation; cites the CR papers | Apache-2.0 with LLVM exception; ideas only, no code copied |
| Pottenger, Eigenmann, "Idiom Recognition in the Polaris Parallelizing Compiler", ICS 1995, 444-448 | Reduction and induction recognition by pattern | Paper |
| Ginsbach, O'Boyle, "Discovery and Exploitation of General Reductions: a Constraint Based Approach", CGO 2017, 269-280 | General and histogram reductions | Paper |
| Bodík, Gupta, Sarkar, "ABCD: Eliminating Array Bounds Checks on Demand", PLDI 2000, 321-333 | The inequality graph and demand-driven query | Paper |
| Würthinger, Wimmer, Mössenböck, PPPJ 2007; Science of Computer Programming 74, 2009 | Bounds-check elimination with loop hoisting, backed by deoptimization | Paper |
| Alive2, PLDI 2021 | Bounded translation validation; it checks loops only to an unroll bound | Paper; tool MIT |

Work from 2023-2026 I found, and what each must speculate that Molt proves:

- **Codon** (CC 2023) compiles a static Python dialect. Its `int` is 64-bit
  and wraps, so it gains the raw IV by changing semantics. Molt keeps exact
  ints and proves the range (premise 5) or versions with exact transfer.
- **mypyc** native `i64` wraps without a check; its `int` is arbitrary
  precision and pays a tagged check per operation. Molt proves the fit from
  the CR and trip count, or checks once per loop.
- **LPython** (SciPy 2024) runs loop unrolling and vectorization as
  ASR-to-ASR passes over type-annotated code. It assumes annotations; Molt's
  types come from whole-program typed SSA.
- **Static basic-block versioning for AOT Scheme** (ECOOP 2024) removes type
  and bounds checks by versioning blocks on runtime types, with a version
  limit. Molt's closed world proves most of those types, so a version exists
  only where a writer exists.
- **Concrete type inference with ML and SMT** (OOPSLA 2023) and **Ductape**
  (SAS 2025) infer types for AOT compilation of dynamic programs; neither
  claims a closed world for builtins or operators.
- **JIT systems** (HotSpot, PyPy, V8) guard builtin identity, operator
  meaning and container length, and deoptimize on a miss. Molt names each
  possible writer instead (10.3), so the fast loop carries no guard, and a
  refusal is a compile-time diagnostic, not a runtime exit.
- **Verified scalar evolution:** my search found no mechanized proof of CR
  or SCEV algebra. Trivet (arXiv 2609.19583) validates LLVM rewrites in Lean
  but gives no unbounded guarantee for loops. Molt's route is HF-1029's: the
  IR verifier rederives each check-removing fact, and the checked profile
  runs each fact's witness. The CR rewrite rules belong in
  `formal/lean/MoltTIR` next to the TIR model.

Rejected alternatives:

- **Polyhedral model (Polly, Pluto).** It handles affine nests with static
  control. Python loops carry calls, exceptions and dynamic containers;
  the census finds almost no affine array nests outside NumPy, which ships
  its own kernels.
- **AST or syntax idioms (the deleted fusions).** Each fires on one spelling
  and has 0-5 Lib sites. The general facts cover the 90-1,252 sites of the
  same mechanisms, on every backend, and keep one authority.
- **Runtime speculation with deoptimization.** It needs guards, side exits
  and frame reconstruction on a miss. The closed world already names every
  writer; where one exists, exact versioning (`checked_int_loops`, the
  hoisted check) keeps a correct slow path without speculation.

### 10.9 Decisions (ruled 2026-12-13, integrator)

1. **No bulk-fill primitive.** Bounded fill stays a loop of unchecked
   `StoreIndex`. The census finds 0 Lib, SQLGlot or Django sites and 2
   benchmark sites. LLVM turns the loop into `memset`. The Cranelift miss of
   the 2x bar on long fills is a measured row in the ledger, not a reason for
   a new emitter family.
2. **A published container's length is a fresh version at every read.** Its
   loops keep per-access bounds checks. The future premise that would lift
   this is a lock or ownership fact: a proof that the loop holds the
   container's critical section, or owns the container exclusively, for the
   whole loop. No such fact exists today.
3. **Frame-local writers refuse only reachable functions.** Premise 6 refuses
   a function only when a frame-locals writer can reach one of its frames
   through the call graph. HF-901's whole-program fact is the one authority.
