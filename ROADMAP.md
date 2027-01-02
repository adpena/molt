# Molt Roadmap

This is Molt's one forward plan. It states direction and order, not current
state. Current support lives in [STATUS.md](docs/spec/STATUS.md) and its
generated matrices. Open findings, release blockers and the burn-down order
live in the [findings ledger](docs/agent/V1_HANDOFF_FINDINGS.md). Live code,
executable tests and generated evidence win when prose drifts.

## Product contract

- Molt compiles a verified subset of Python ahead of time into standalone
  native and WASM programs. The
  [verified-subset contract](docs/spec/areas/compat/contracts/verified_subset_contract.md)
  owns the intended semantics.
- The target is full CPython `>=3.12` parity for that subset, with
  deterministic behavior by default.
- Compiled programs never use a host Python interpreter. There is no
  host-CPython fallback, now or as a future compatibility path.
- Unrestricted `exec`/`eval`/`compile`, runtime monkeypatching and unrestricted
  reflection stay outside the subset. The
  [dynamic-execution policy](docs/spec/areas/compat/contracts/dynamic_execution_policy_contract.md)
  owns that boundary and its expansion gates.
- Ecosystem support comes from compiler and runtime primitives, package
  custody, source-built extensions and a correct C-API/ABI. Molt does not
  reimplement NumPy, SciPy or other upstream packages.

## First Release Milestone

v0.1 is the planned preview under the current acceptance contract (owner decision 2026-11-05). The
[public claim](docs/spec/PUBLIC_CLAIM_V0_1.md) defines the two flagship
witnesses and links the Tier 1 cells and generated known-issues list.

Version 1.0 is the stable release for real-world use. Its compatibility and
support promises require evidence of generated-program performance, user-code
compilation latency, correctness, conformance and security. The
[findings ledger](docs/agent/V1_HANDOFF_FINDINGS.md) owns blocker status and
execution order. Release acceptance follows the
[packaging authority](packaging/PACKAGING.md) and the
[performance acceptance scope](tools/PERF_AUTHORITY.md#v10-acceptance-scope).

### Engineering sequence for Version 1.0

Advance the closed-world compiler and the installed release proof together.
The [findings ledger](docs/agent/V1_HANDOFF_FINDINGS.md#active-integration)
owns the current work and evidence.

- **Build one usable program model.** Track callable identity, argument binding,
  possible writers, object layout, lifetime and observable effects through typed
  SSA. Start demand at executable and escaping roots. Reuse each proven context
  for reachability, specialization, inlining and shared lowering. Apply the same
  model to application and stdlib code, so a proven call, field access or
  allocation can execute directly and unreachable code can leave the image.
  Use independent CPython controls for mutation, exceptions, identity, lifetime
  and extension boundaries. Measure emitted code against the C reference.
  Carry the [same provider and argument facts](docs/design/discovery_value_flow.md#call-operands-and-provider-demand-hf-981-2026-12-27)
  through import discovery, binding and emission. [Expanded import names](docs/design/discovery_value_flow.md#wide-calls-and-expanded-import-names-hf-1445)
  now survive forwarded packs. [Keyword projections](docs/design/discovery_value_flow.md#sparse-keyword-projections-hf-1445)
  follow actual dictionary writes and preserve per-key diagnostics.
  [Expanded import arguments](docs/design/discovery_value_flow.md#expanded-import-arguments-hf-1445)
  now follow fixed tuple positions through Rust image construction. Prove
  package context and the effects of callbacks and later writes before
  removing dependencies from forwarded calls.
  See [whole-program type flow](docs/design/foundation/78_whole_program_type_flow.md)
  and [call anatomy](docs/design/foundation/call_anatomy.md).
- **Switch the frontend once.** The [Rust pipeline](docs/design/rust_compiler_pipeline.md#the-switch-adopted-2026-12-23)
  must carry hello and the flagship workloads through whole-image binding,
  sealing and judgment. Require the same reachable modules, bodies,
  [native calls](docs/design/discovery_value_flow.md#native-calls-through-open-values-hf-1445)
  and refusals under different work orders. Compare [computed module names](docs/design/discovery_value_flow.md#computed-module-names-hf-1445)
  with CPython requests. Both Rust orders can miss the same provider.
  The isolated one-field import reaches all eight Spark providers.
  Require the unchanged SQLGlot driver to reach them through splitting,
  unpacking and stripping. [Demand for formatted strings](docs/design/discovery_value_flow.md#demand-for-formatted-strings-hf-1445)
  now controls when the solver assembles exact names.
  [Metaclass method binding](docs/design/discovery_value_flow.md#metaclass-method-binding-hf-1445)
  now keeps the class at each method read. Follow the actual decorator
  provider and the retained function through the SQLGlot loader.
  [Caller-specific results](docs/design/discovery_value_flow.md#caller-specific-results-hf-1445)
  preserve the selected provider through copies and one-field formats.
  [Shared discovery work](docs/design/discovery_value_flow.md#shared-discovery-work-hf-1445)
  reduces repeated set scans and records the first process exposure.
  Prove which values escape before narrowing process effects. Complete
  JSON, functools and SQLGlot discovery in both work
  orders. Check peak memory at completion, then measure cold
  builds and edits through the product entry point.
  [Copy cycle discovery](docs/design/discovery_value_flow.md#copy-cycles-in-a-region-hf-1445)
  now checks endpoint order before building a region graph. Measure
  the cost through the product entry point when it consumes these facts.
  [Ordered tuple assignment](docs/design/discovery_value_flow.md#ordered-tuple-assignment-hf-1445)
  preserves immutable positions and starred middles.
  [Ordered operands](docs/design/discovery_value_flow.md#ordered-operands-in-sequence-displays-hf-1445)
  now preserve positions through literal spreads and immediate list
  unpacking. All 48 reads through list names or aliases in the display
  matrix still included extra providers. Prove which
  [mutable writes](docs/design/discovery_value_flow.md#mutable-reads-between-writes-hf-1445)
  reach each read. Unpacking between stores can miss the prior value
  in both work orders. Extend caller results through helpers and captures.
  Reject extra providers while retaining imports and other effects
  from calls whose results go unused.
  [Indexed global writes](docs/design/discovery_value_flow.md#indexed-global-writes-hf-1445)
  now share one source per name. [Sharing repeated set deliveries](docs/design/discovery_value_flow.md#sharing-repeated-set-deliveries-hf-1445)
  reduced set capacity from 2.49 GB to 1.70 GB at matched work on
  Flask. [Ranked insertion](docs/design/discovery_value_flow.md#ranked-insertion-in-sparse-sets-hf-1445)
  then cut word movement by 31% on the same unfinished prefix.
  [Ordered copy destinations](docs/design/discovery_value_flow.md#ordered-copy-destinations-hf-1445)
  cut peak allocations during binding by 19.6–26.3 MB on functools
  and SQLGlot. In twelve optimized SQLGlot backend pairs, median
  wall time fell 7.75%, CPU time 7.64% and peak memory 5.23%.
  The development build was slower. Both builds refused the image.
  Writes through arbitrary frames' locals accounted for
  62% of word movement on that unfinished Flask prefix.
  [Independent delivery histories](docs/design/discovery_value_flow.md#independent-delivery-histories-hf-1445)
  then cut set capacity from 1.70 GB to 1.15 GB and word movement
  by 10.1% at the same checkpoint. SQLGlot timing was mixed.
  Preserve later writes and the order in which readers see them.
  Finish Flask within budget and check product time and peak memory
  on both schedules before switching frontends.
  Check [direct and retained binding](docs/design/discovery_value_flow.md#binding-a-complete-image-in-place)
  against the same facts after a provider changes, disappears or returns.
  Keep [Rust initializer ownership and whole-image admission](docs/design/rust_compiler_pipeline.md#rust-initializer-ownership-and-image-admission-hf-981-hf-1487-2026-12-27)
  separate in qualification. Check owners against the admitted plan and
  per-module work against the bodies delivered to assembly. Reject a return
  to Python lowering on the Rust workloads. For relative imports, distinguish
  a known package write from proof that no other writer can change the
  target. Require the linked guest to follow CPython when a write
  to `__package__` changes the target and when that edit is reversed.
  Keep [source-located refusals](docs/design/discovery_value_flow.md#import-cause-storage-and-order)
  for unknown writers. Require zero root refusals and successful publication
  on hello and the flagships before retiring Python lowering.
- **Reuse the work that survives an edit.** Keep the dependencies of a semantic
  summary, optimized body, target object and linked product explicit. Changing a
  callee's body invalidates callers that inline it. A caller that reads only an
  unchanged return or effect summary keeps that analysis. Carry these identities
  through installed builds, worktrees and CI. Measure cold builds, representative
  leaf edits and the immediate unchanged rebuild independently of the runtime
  performance of the resulting programs. Count [early refusals, decoded
  bodies and unopened hits](docs/design/discovery_value_flow.md#reuse-before-body-decoding)
  separately. Verify when the backend reuses an
  object, compare its bytes with a fresh build and require an observable edit
  to change the linked result. Track peak memory, working set and encoded
  size separately from elapsed time. See the [compiler throughput milestones](docs/design/rust_compiler_pipeline.md#throughput-milestones),
  [build early cutoff](docs/design/build_early_cutoff.md),
  [Rust edit feedback experiment](docs/design/build_early_cutoff.md#carnage-and-local-rust-edit-feedback) and
  [performance measurement](tools/PERF_AUTHORITY.md#finding-the-limiter).
- **Qualify [disposable builders](docs/design/storage_authority.md#disposable-builders-no-resident-state-on-a-farm-host-2026-12-11).**
  Compare restored, warm and cold runs for heavy compiler builds and a full
  landing before retiring warm farm targets. Include overlapping builds,
  shared Cargo gates and [session scratch](docs/design/host_capacity.md#storage)
  in the same admission decision (HF-1047, HF-1113–1115).
- **Exercise the real release path early.** Drive one representative standalone
  native workload and one Wasm workload through the installed compiler, runtime
  selection, link/publication, execution and authenticated evidence receiver.
  Prove that the receiver rejects omitted or substituted evidence. Extend that
  same path across the declared matrix, with source-bound measures of runtime,
  build latency, resource use and artifact size. This is the route to the
  [phase exit](docs/design/CENTURY_SYSTEMS_PLAN.md#5-horizons-and-machine-checkable-phase-exits), alongside
  closure of the compatibility and security obligations.

### Compiler performance and delivery order

First reach CPython parity across the existing supported benchmark corpus and
turn the measured losses into verified gains. Continue the Rust frontend and
CLI migration alongside this work. Use SQLGlot as the first installed
application witness and keep CPU, memory, standalone execution and an ordinary
edit in its acceptance results. Use the remaining slower cells to identify
shared compiler or runtime work before changing individual libraries.

Complete CPython 3.15 standard-library coverage next. NumPy, pandas and Flask
remain P0 delivery targets and run throughout as stock integration witnesses
for missing semantics, performance and extension interoperability. Qualify
those workloads through the installed product as their dependencies close.
See the [application coverage and template boundary](docs/design/foundation/69_benchmark_corpus_union_and_dynamic_calibration.md#p0-delivery-workloads)
and the [generated-code quality protocol](docs/spec/areas/perf/0008-benchmarking.md#4-generated-code-quality).

Use the same typed assumptions to [avoid reopening unchanged bodies](docs/design/discovery_value_flow.md#reuse-before-body-decoding)
and explain the code left in a hot path. Check [linked code identity](docs/design/optimization_evidence_registry.md#zerolang-as-an-independent-reader)
on the first measured regression before adding profiling infrastructure.
Keep external readers optional and off the build path.

Move closed-world [constant construction into linked data](docs/design/rust_compiler_pipeline.md#constants-are-image-data)
under HF-856. Preserve identity and collector visibility across isolates,
then compare cold startup before retiring the bootstrap builders.

### Typed identity comes first

String-literal identity is absolute poison. Op kinds, exceptions, classes,
decorators and attribute keys come from one declarative source that generates
closed types, so the compiler rejects a stale consumer. The order:

1. The closed `OpKind` in Rust (step 4a, landed). See the
   [op-kind registry](docs/design/foundation/25_op_kind_registry.md).
2. Python `Literal` op kinds checked under `ty` (step 4b, in progress).
3. The generated runtime-call contract (HF-485). It shares each op's meaning
   and facts across backends. Each backend may specialize how it realizes an
   op only behind a declared precondition, checked against the runtime-call
   reference.

### Backends

| Tier | Backends | Rule |
| --- | --- | --- |
| P0 | Native (Cranelift by default, LLVM opt-in), WASM (LLVM's wasm32 target), LLVM, JIT | Release cells come from these backends. |
Every backend compiles against the same closed typed contract: it implements
an op or returns a typed refusal before it produces an artifact. The general
MLIR backend retired on 2026-12-06 (HF-830); MLIR re-enters only for Lane 2
buffer kernels, behind the gate in
[spec 0513](docs/spec/areas/perf/0513_GPU_PARALLELISM_AND_MLIR.md#when-mlir-is-relevant-owner-question-2026-12-06).

### Guardrails

- Farm jobs carry the planner's resource and target effects into placement.
  Respect live leases across controller changes and bound overtaking in
  both queues. Close a recorded refusal so the next repair can run.
  Recheck disk room when the next numbered slot opens.
- No import-system redesign lands unless the `test_importlib` cell and the
  import finding tests stay green.
- A correctness or performance claim names its exact cell: Python version,
  OS, architecture, backend, profile and optimization level.
- A compiler pass never trades observable behavior for speed. Speed comes from
  proven facts on typed SSA values, not from name-matched lowering.

## After v1.0

These are directions, not a schedule. Each one has an owning design document.

- **Broader compatibility.** Grow the verified subset through the
  [type coverage matrix](docs/spec/areas/compat/surfaces/language/type_coverage_matrix.md),
  the [stdlib surface matrix](docs/spec/areas/compat/surfaces/stdlib/stdlib_surface_matrix.md)
  and the [compatibility indexes](docs/spec/areas/compat/README.md).
  Portable extensions grow through the
  [libmolt ABI contract](docs/spec/areas/compat/contracts/libmolt_extension_abi_contract.md).
- **Generated-code speed.** Hold CPython as the floor on every claimed cell,
  then approach PyPy on dynamic code and Codon on static code. The
  [compression ladder](docs/design/foundation/65_perf_compression_ladder.md)
  retires one class of slowness per rung, on the
  [semantic fact plane](docs/design/foundation/59_semantic_fact_plane.md).
- **Footprint.** Ratchet cold start toward 50 ms and binary size toward 2 MB
  through [binary size](docs/design/foundation/61_binary_size_and_output_optimization.md)
  and [cold start](docs/design/foundation/62_startup_cold_start.md).
- **GPU and ML.** Extend the tinygrad-conformant primitive stack through the
  [GPU primitive architecture](docs/architecture/gpu-primitive-stack.md) and
  the [tinygrad/DFlash contract](docs/design/foundation/67_compat_tinygrad_dflash.md).
  Unsupported dialect paths stay fail-closed.
- **Concurrency.** Design for free-threaded and GIL-less execution while the
  default stays deterministic, per the
  [concurrency contract](docs/spec/areas/runtime/0026_CONCURRENCY_AND_GIL.md).
- **Execution lanes.** An interpreter lane (Monty) or a protobuf audit format
  (Buffa) stays research until it proves parity. Neither may grant host
  authority; the [capability system](docs/CAPABILITIES.md) owns that rule.

The long-horizon engineering plan, its horizons and its machine-checked phase
exits live in the [century systems plan](docs/design/CENTURY_SYSTEMS_PLAN.md).
The product vision lives in [the vision spec](docs/spec/areas/core/0000-vision.md).

## Where each fact lives

| Fact | Authority |
| --- | --- |
| What works today | [STATUS.md](docs/spec/STATUS.md) and its generated matrices |
| Open findings, blockers, burn-down order | [Findings ledger](docs/agent/V1_HANDOFF_FINDINGS.md) |
| Release acceptance and shipped cells | [Packaging authority](packaging/PACKAGING.md) |
| Performance claims and budgets | [Performance authority](tools/PERF_AUTHORITY.md) |
| Long-horizon plan and phase exits | [Century systems plan](docs/design/CENTURY_SYSTEMS_PLAN.md) |
| Documentation map | [Canonical reading list](docs/CANONICALS.md) |
