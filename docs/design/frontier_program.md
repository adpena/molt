# Frontier program: two critical paths to 1000x

Status: decided 2026-11-28 by the integrator, under the owner's grant of architecture decisions,
and revised the same day after three Goldfish reviews (design, zoom-out, implementation readiness).
The V1 ledger (`docs/agent/V1_HANDOFF_FINDINGS.md`) owns every row's state, class and work order:
its edge tables alone order the work, and `lane list` ranks ready rows by their longest open chain.
This document owns only the targets and the reasoning; it restates no order.

## Targets

The owner's goal is 1000x where the physics allows it, and never less than the C bar.

| Path | Measured today (2026-11-28) | Reference that shows the target is reachable | Target |
|---|---|---|---|
| Build: cold discovery and binding analysis, SQLGlot (181 modules, 84,549 lines) | 686 s wall, 677 s CPU, macOS arm64 | Pyrefly 1.5.0 checks the same sources with full inference in 0.16-0.25 s wall, ~1.05 s CPU | at most 0.69 s (1000x), then an edit's discovery at most 30 ms |
| Runtime: instructions per loop iteration on the worst cells | `bench_itertools_tee` 1,399; `bench_gc_pressure` 8,164; `bench_exception_heavy` 2,731; `bench_generator_chain` 262; `bench_descriptor_property` 62 (LLVM native release) | the same loops in clang -O2: 14.3; 476; 318; 7.9; 3.8 | within 2x of C per cell (the C bar); 1000x is available where today's gap is that large |

`--backend auto` selects Cranelift for native builds (HF-889), so every runtime lever states its
effect per backend (Cranelift, LLVM native, LLVM wasm32); an LLVM-only lever does not reach the
default build.

## The two critical paths

**Build path.** The compiler pipeline moves from Python to Rust, phase by phase
(`rust_compiler_pipeline.md`): discovery and binding analysis (HF-938), then frontend lowering
(HF-981), then the no-change check (HF-250), then the driver (HF-982). Python cannot reach the target: at one fixpoint per unit the
discovery floor is about 70 s. Each phase closes the rows that touch it (that document's "Each
migration closes debt"). The edit loop (HF-371, HF-634, HF-908) has one owner, this path; its
mechanism is the development JIT session's incremental patching (`dev_jit_tier.md`), which can
proceed in the Rust JIT before the driver moves.

**Runtime path.** Compiled code stops entering the runtime at proven sites: whole-program type
flow and specialization (HF-847), the native calling convention (HF-670: a local call costs 2,669
instructions against CPython's 339), inlining of callees that can raise (stage 7, HF-773 and HF-824,
Cranelift through HF-821), and scalar replacement (HF-682, after the memory-SSA capture facts of
HF-555 and HF-201). Facts that remove a safety check, including the immediate and immortal word facts
that let refcounting be skipped, pass the independent checker of HF-204 before any optimization
consumes them; refcount elimination by borrow inference and reuse (design 27, refreshed and owned by
its own row) follows that checker.

## Experiments that remove whole classes of work

**Edit the application plan by difference.** SQLGlot's recorded native provider
edits took a median 31.26 s in the archive candidate, against 34.84 s in its
public control. All three edited binaries matched between arms. A 1,000-fold
reduction against that control requires a complete ready edit in about 35 ms.
Carry the existing `LocalFunctionSummary`, ordered job identities and relocation
dependencies to their consumers. For an edit with a small verified effect, open
body and object bytes only for the affected units. Test lookup, planning, link
and publication separately, then time the ordinary CLI. Compare unchanged,
changed and restored products with a fresh build. Include provider removal, a
previously absent binding and a relocation-only change. A hash hit by itself
does not establish that the compiler skipped work.

**Specialize a region across the runtime boundary.** The archived ETL LLVM
binary still calls string splitting, generic attribute lookup and boxed
arithmetic in its application function. It is a development build and gives no
release instruction count. In a separate CPython 3.15.2 source experiment,
moving parse and record construction outside the repeated loop removed 47,200
row parses at 800 rows. Exact output matched at 193, 800 and 1,803 rows. Median
800-row CPU time was 22.89 ms before and 2.55 ms after. A row replacement between
iterations made the same motion produce a different result. This is a source
control for an optimization opportunity. It leaves the compiler and benchmark
unchanged.

Start with the existing SSA split-field deforestation, call binding, and
runtime effect and release-observer facts. The [span producer](../../runtime/molt-runtime/src/object/ops_string_split.rs)
already returns start, end and character count together. Each field search
starts at the beginning. Check which searches reach the hot loop before
sharing a scan across increasing indices. Preserve live
inputs, exception order, callbacks, and observable releases. Use the existing
runtime call census in an instrumented build and measure uninstrumented native
and linked Wasm products separately. Keep the pinned CPython result and an
independently written C control for the admitted kernel. A proof that permits
the region rewrite must reject the row-replacement control. Any decoder that
assumes digits also needs a value-range proof. The original arithmetic parser
accepts `0A` and returns 17, so preserve that recurrence or reject the
specialization for this input.

Use stronger independently checked facts as an experimental input. Remove
each premise in turn and observe where the generated code changes. If a stronger
fact fails to improve the ordinary product, inspect where it was lost and
whether another pass or back end blocks the gain. Keep searches for schedules,
representations and rewrites outside the production critical path. Only the
existing semantic validators can admit their results.
[Partial evaluation](https://arxiv.org/abs/2411.10559) ·
[Optimization inconsistencies under stronger facts](https://doi.org/10.1145/3656404)

## P0 generated-code and edit outcomes

Use the [generated-code quality protocol](../spec/areas/perf/0008-benchmarking.md#4-generated-code-quality)
with the existing benchmark, proof and release owners. Start with installed
SQLGlot and use the Rust migration to eliminate duplicated discovery, lowering
and planning work surfaced by its edits.

The first guest milestone is to beat the pinned CPython baseline across the
existing supported corpus. Rank relative regressions and absolute guest CPU
loss separately. Follow the same semantic work through target instructions,
runtime and ABI boundaries to typed IR and the compiler decision that kept
them. Validate every proposed structural change on a second workload that
exercises the same premise. Run the frontend and CLI migration in parallel,
then use CPython 3.15 standard-library coverage as the next delivery boundary.

1. **Plan from changed facts.** Use one typed assumption to select a
   specialization, track its consumers and admit the reused artifact. Measure an
   irrelevant provider edit, an altered signature, a withdrawn binding and
   a restored binding against fresh native and linked Wasm builds. Count work
   skipped before planner and emitter dispatch.
2. **Price compatibility at the actual site.** Join retained runtime calls to
   their source facts and observed cost. Profile the generic path and the guarded
   alternative on the same inputs. Keep release, callback, exception and ABI
   obligations in scope when a runtime transition disappears.
3. **Exercise upgrade and recovery.** Run old and new compiler/runtime images
   through the existing product and proof custody checks. Test stale artifacts,
   partial publication, worker loss and rollback. Require rejected stale
   generations, intact usable outputs and fresh-build equivalence after recovery.
   Bind semantic proof and measurement receipts to the producer images that ran.

Before timing the installed products, check each measurement against a known
failure mode.

- **Edits.** The [HF-908 archive test](../../runtime/molt-backend/src/backend_process/shared_stdlib_cache/prepare/addressed/tests.rs)
  sends only a new caller. Its unchanged callee moves to another row. Match
  the callee's contract to fresh preparation and reopen it on a split-limit
  change. This case runs in the `molt-backend` binary tests. Report
  [unopened sources](discovery_value_flow.md#reuse-before-body-decoding),
  missing providers refused before the function header, verified TIR
  restores, terminal bodies retained without decoding, fresh buffers
  forwarded to the archive and emission jobs separately. Require identical worker
  input on a fresh build and an edit, including under wire budget pressure.
- **Call cost.** Check [linked call identity](optimization_evidence_registry.md#linked-call-identity)
  with recursive samples and a branch into a register call. Count executed
  transitions per iteration independently of static sites and sample weight.
  Resolve the HF-1336 import failure before timing ETL.
- **Recovery.** The [HF-250 reader test](../../runtime/molt-build-record/src/reader.rs)
  stages a publication beside a secondary product during validation. Check
  refusal without renewing the record and recovery once the journal clears.
  Invalidate prior attribution when a stub changes even if the calling
  instruction stays byte-identical.

These outcomes use the existing HF-847, HF-938, HF-981, HF-982, HF-908 and V1-07
acceptance authorities. The ledger still coordinates their existing dependencies.

## Supporting levers, ordered by measured share, never as hard prerequisites

- **Instruction oracle.** The hourly and nightly instruction signal exists (HF-459 fixed, HF-222).
  The residual is HF-616 (the scoreboard's own counter), HF-222 follow-ups F1 (trigger per landing)
  and F2 (cold hourly headroom), HF-185's sharded completion, and compile-latency, peak-memory and
  size axes. Its output is acceptance evidence at landing; release-blocking rows never wait on it.
- **Fuzzing.** `tools/fuzz_compiler.py` is the one generator (HF-95, HF-210): per-landing budget,
  oracle minors 3.15 and 3.12, divergences minimized into differential cases. Evidence at landing.
- **Verified rewriting.** HF-204, HF-214, HF-799, HF-800 and HF-835. The first slice, HF-204's narrow
  checker, needs no formal model; full rewrite checking (HF-800) waits for the model to build in CI
  (HF-63, HF-66). Rule synthesis waits for a reviewed design.
- **Startup and the image heap.** Family W (HF-673, HF-507, HF-856, HF-737, HF-747, HF-750) with the
  wasm size budget (HF-869) as a constraint and HF-226, HF-181 and HF-628 as prerequisites. Slice 0
  is done (2026-11-29, HF-673): startup is 62.6M instructions on macOS arm64 against CPython's 94M
  and C's 12M. It splits into pre-main 20.4M, runtime init 12.8M, module bodies 11.9M and teardown
  19.5M, and about 16M is reachable. The `empty` startup axis is armed in the instruction signal.
  Work follows measured share: teardown (HF-747), static heap literals (HF-856), builtin classes as
  image data, then pre-main. An image object is immortal only when its finalization is unobservable;
  build-time strings carry no cached hash.
- **Runtime library LTO** (HF-979): only for runtime library bodies the late TIR stage never expands,
  after a release-build census shows unproven-site calls hold a measured share, and after the
  attached execution context (HF-198 stage 2). Fast-path meaning stays in `molt-codegen-abi`.
- **Free-threading** (HF-980, with HF-57, HF-314, HF-484 and HF-568): every design states its
  dependence on the interpreter lock and its replacement under biased reference counting or
  per-object locks (`call_anatomy.md` 4.6); HF-205's bit-31 custody window is a known violation.

## Not levers

Real programs (SQLGlot and the other application benchmarks) are judged by build and run time with
CPython output parity, not by the per-iteration C bar; they join the oracle's nightly tier when their
builds fit its budget. Agent process rules live in `docs/ops/MULTI_AGENT_COORDINATION.md`; this
program sets no count quota.
