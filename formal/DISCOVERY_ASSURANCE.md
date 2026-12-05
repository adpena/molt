# Discovery replay: proof and evidence boundary (HF-938)

**Claim proved in Lean.** For any graph, take the reachable vertices of the
previous graph and discard those inside an affected region. If old roots and
outgoing edges survive outside that region, and that region is forward-closed
in the old graph, then reachability from the new roots plus the retained
vertices in the new graph equals a clean solve from the new roots. A region
closed over the union of old and new edges is sufficient. This is a theorem
about positive reachability over resolved edges, not an equivalence proof
between the Rust resolver and Python.

- [Lean proof](lean/MoltPython/Discovery/Reachability.lean):
  `rederive_eq_clean` proves the reuse property, and `replay_iff_fresh`
  characterizes a complete, rooted result. Root coverage and closure exclude
  missing imports. Rooted derivations exclude stale, mutually supporting cycles.
- [Quint replay](quint/molt_discovery_replay.qnt): three vertices, root and edge
  edits, with a separate simple-path oracle. The pinned trace removes both
  supports for a cycle, restores one, and then changes an edge.
- [Quint premises](quint/molt_discovery_premises.qnt): two ordered package
  portions, no import hooks, one child. It compares identity (not just presence)
  and models changed positive and negative resolution observations.

## Run the independent reference checker

The Lean kernel checks `checkedReceipt_exact`: accepting the receipt implies
that the row IDs equal the reachable set of the supplied graph. The checker
rejects missing roots, missing closure, duplicate rows and unsupported parent
edges. Row order makes the parent rank implicit. This list-based checker is
intended for independent evidence and review, not for the fast path.

From `formal/lean`:

```sh
lake build discovery_receipt
printf '%s\n' '{"version":1,"roots":[0],"edges":[[0,1],[1,0]]}' > graph.json
printf '%s\n' '{"version":1,"rows":[{"node":0,"parent":null},{"node":1,"parent":0}]}' > receipt.json
.lake/build/bin/discovery_receipt graph.json receipt.json
python3 ../tests/check_discovery_receipt_cli.py .lake/build/bin/discovery_receipt
python3 ../tests/check_discovery_receipt_cpython.py .lake/build/bin/discovery_receipt
```

The second command runs the checker against edges observed in fresh CPython
processes for eleven controlled fixture runs. It records the exact fixture
source before and after execution and checks positive and negative observations
separately, including the regular package initializer loaded when child
resolution fails. The traces are fixture oracles, not a static import oracle
for arbitrary Python or a run of Molt's Rust discovery. The order-only
control requires different request digests for identical source bytes and
cross-rejects old receipts in both directions. The diamond control shows why
the independent edge comparison is necessary: removing an edge that is not
used by a parent witness can leave the reachable set unchanged.

The formal proof plan builds the native checker explicitly and runs both
fixture scripts before completing the existing Lean baseline gate.

The graph is separate, trusted input. The checker does not authenticate the
graph or receipt, prove the producer found every import, or implement a
production wire format. Do not pass the producer's sole copy of a graph as
independent evidence. Use an independently obtained snapshot and resolved
edges; the checker compares reachability on that input only. A regulated
wire format must also bind canonical bytes and the snapshot identity.

## Check the inner value solver's finite-height obligation

The [solve-budget lemmas](lean/MoltPython/Discovery/SolveBudget.lean) are
separate from graph reachability. A successful bounded checked solve is at
a fixed point. A finite bound on a semantic state rank and a strict rank
increase for every unequal sweep are sufficient for completion. Budget
includes one final unchanged sweep. A monotone transfer also preserves the
invariant that the starting state is below any chosen reference fixed
point; only reuse seeds that actually satisfy that premise.

Neither monotonicity, a bound of 64, nor completeness of the Rust solver's
dependencies follows from the presence of joins. This model does not prove
those properties for result identities, memo clearing or deferred effects.
The executable ring is a synthetic counterexample to treating a fixed
cap as universally sufficient, not a reproduction of a product failure.

From `formal/lean`:

```sh
lake build +MoltPython.Discovery.SolveBudget
lake env lean --run ../tests/DiscoverySolveBudgetSmoke.lean
```

### Keep deferred rows from the settled sweep

`discard_provisional_projections` proves that an eager projection and one
run only after the unchanged sweep return exactly the same state and ordered
rows, or both refuse. `settled_projection_same_solve` identifies the state
part with the existing checked solver. The theorem requires that the
projection cannot change live solver inputs and no subsequent sweep reads
the projected rows. It does not justify skipping transfer functions or
reusing a stale expression cache.

The candidate instance is the Rust binding-release projection in
[`solve_values` and `binding_releases`](https://github.com/adpena/molt/blob/5c3a9aadfab472e7eb08108f8549ed73851067e9/runtime/molt-discovery/src/closed_world/transfer/values.rs#L52-L72):
it reads settled resolutions and appends deferred demand rows. An unstable
sweep's rows are cleared at the start of the following sweep; the final
sweep still projects them in the original order. Nested scopes and
initializer callback checks must be audited separately. The Lean theorem
does not certify that cross-language audit. In a local exact-source
comparison, both versions agree on 44 successful source scans across four
Python targets and hit the existing budget panic on the same four slow cases.
A separate local Rust regression checks both loop replacement and explicit
deletion at four target minors. The candidate preserves all eight release
rows; removing the final projection loses all eight. These are discovery
host tests, not compiled Python guest equivalence, a production speedup,
a cutoff fix, or a merged Rust change.

### Resume bounded work without publishing partial facts

`resume_chunks_eq_one_shot` proves that splitting a budget over two chunks
does not change the result when both chunks use exactly the same complete
transfer state and sweep. `publish_chunk_eq_settled_projection` hides all
pending cursors, including a paused oscillation, and preserves the exact
state and ordered output of the final unchanged sweep. The executable smoke
covers all 343 partitions of five budgets around the existing cutoff and
checks that restarting from the original seed is not resuming.

A pending cursor is not a cache hit or an externally serializable Rust
feature. A product design must preserve the current scope and phase,
the identity/result arena, class and activation dependencies, relevant
policy reads, and all other live transfer inputs. Persisting only SSA
read epochs or reusing a cursor across changed inputs does not satisfy
the theorem. It neither supplies a bound on real convergence nor replaces
the current failure path. In particular, no provisional scan, deferred
demand, or reusable archive may be published when solving pauses or fails.

## Make the theorem apply to the product

The next evidence is a versioned receipt from the actual Rust discovery entry
point, checked against the same frozen input snapshot by a small independent
checker. Start with the positive graph fragment. Do not silently extend this
claim to dynamic import behavior, conditional binding, filesystem aliasing,
artifact linking, or runtime equivalence.

1. Bind the receipt to the source snapshot, entry roots, ordered search roots,
   resolver/schema version, relevant configuration and graph/result identities.
   Check both positive and negative resolver observations. A hash can bind
   evidence but cannot prove that the compiler observed all relevant inputs.
2. Check root inclusion and closure against complete, independently established
   edges. A certificate consisting only of a solver's own reported edges cannot
   show completeness. Reject missing observations or decline reuse. Prevent a
   filesystem change between validation and publication from certifying another
   snapshot.
3. Require every non-root result to name a parent and a natural-number rank
   strictly greater than its parent's rank. Check the parent edge and membership.
   The descending chain must end at a root. This certificate check can be linear
   in the graph size given adjacency and membership indexes. For the fast path,
   measure or amortize receipt construction and checks; do not add a mandatory
   second whole-graph scan to claim that discovery did less work.
4. Exercise the real entry point against an independent clean solve and fresh
   CPython processes where the supported semantics overlap. Keep negative
   controls for the last-support deletion, deletion with alternate support,
   a stale miss after file creation, and a package winner changing without any
   module source edit. Attribute test and proof claims to an exact source,
   invocation, toolchain, bounds, assumptions, and result. A passing model is
   not evidence of an executed product path.

For a regulated deployment, first choose the intended use, supported target and
applicable assurance requirements. Preserve the assumptions, trusted code,
release configuration, reproducible check receipts, tool versions, and
requirement-to-evidence traceability. The theorem and models do not establish
tool qualification, compliance, or certification.

## Research that informs the design

- [Hammer et al., Incremental Computation with Names](https://arxiv.org/abs/1503.07792):
  use from-scratch consistency as the observable obligation for reuse.
- [Hu, Motik, and Horrocks, Optimised Maintenance of Datalog Materialisations](https://arxiv.org/abs/1711.03987):
  recursive deletion calls for rederivation or a sound equivalent, not just
  counting apparent supporters. This is prior art, not a model of Python imports.
- [Bhat et al., Verifying Peephole Rewriting in SSA Compiler IRs](https://arxiv.org/abs/2407.03685):
  for the next optimizer bridge, prove or validate a rewrite against the real
  typed IR and make the preconditions explicit. Python effects and exception
  edges still need a Molt-specific model.
- [CompCert C](https://compcert.org/compcert-C.html) is a reference for stating a
  semantic preservation claim and precisely marking its boundary, not a reason
  to port the existing proofs to Rocq. Use TLA+/TLC when publication, crash
  recovery, or concurrent cache readers need interleaving or liveness checks.

## Daemon resident archive custody

The [finite Quint model](quint/molt_resident_archive.qnt) covers the
separate in-memory archive index, not the content-addressed disk
cache or Python semantics. One atomic publication can install a module
and a function key for the same archive: a cache hit promotes the
generation, replacing a key detaches only that alias, eviction removes
all its remaining aliases, and a retained reader still returns the
generation it started with. When joint admission exceeds the bound,
the individually eligible function key takes precedence (identical
keys are deduplicated); a wholly oversized replacement retires its
keys without evicting unrelated work.

The model checks a small, equal-cost key space and synthetic ownership
charges, not exact Rust allocation bytes or process RSS. It does not
include function body entries that share the Rust resident budget,
multiple threads, source-admission identity, or persistence. Rust
counterparts: [archive index transitions](https://github.com/adpena/molt/blob/bee2b730831203868292da9c68bd6e9ea7e3da2f/runtime/molt-backend/src/backend_process/daemon/cache/state.rs)
and [shared resident owner](https://github.com/adpena/molt/blob/bee2b730831203868292da9c68bd6e9ea7e3da2f/runtime/molt-passes/src/resident_cache.rs).

### Partial daemon body admission

The resident archive model also checks sparse program-body leases. A
complete request pins each needed resident generation in program order,
including repeated body positions, before publishing uploaded bodies that
can evict archive aliases. A partial request publishes its uploaded
bodies for reuse but returns missing positions and no resident decode plan.
A retry may then upload just the missing digest. The finite tests keep
missing-position order, retry seeding and pinned lease lifetime separate;
they do not prove retry liveness under memory pressure, actual decoding
cost or filesystem behavior.

This matches the current [daemon admission](https://github.com/adpena/molt/blob/164da120ccafcc0138ea27abbc8a57e2f245477b/runtime/molt-backend/src/backend_process/daemon/cache/shared.rs#L99-L126)
and [document assembly](https://github.com/adpena/molt/blob/164da120ccafcc0138ea27abbc8a57e2f245477b/runtime/molt-backend/src/backend_process/daemon/compile/document.rs#L31-L60).
Residency does not erase a program's target, source identity or digest
validation. Model results are not compiled product receipts.
