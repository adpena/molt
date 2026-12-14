# Molt agent contract

Molt is an early-stage Python AOT compiler. Start with what limits a real application.
Fix the shared invariant or missing fact that removes the most work. Reason from first principles within
these contracts. Follow explicit user direction, prefer live evidence to stale prose and
repair guidance in scope. Read only what the decision needs. `CLAUDE.md` imports `@AGENTS.md`.

## Finish the assigned outcome

Questions and reviews authorize inspection. For changes, choose the design and make
the necessary cross-layer edits, migrations, deletions and repairs without routine
approval. Verify the result. Identify the outcome and integrator. Workers deliver the
agreed result and evidence at the assigned stop condition. The integrator carries
authorized work through landing and retirement.

**Never defer or demote work for size or duration** (owner, non-negotiable). Start even
multi-day work now in measured, landable slices. Continue across slices and recover from
interruptions using durable source and proof state. Change a failing approach. Isolate
steps requiring user input, scope changes or further authority and finish independent
work. Ask before substituting a different outcome. Fix encountered defects in scope.
For any left, including pre-existing ones, secure an owner and same-day slot through
the integrator.

**Only the owner waives a finding** (owner, 2026-12-13). A finding ends as fixed in the
change, proven wrong with evidence, or decided by the owner with a measured size. A ledger
row, pin, bridge or deferral never discharges one.

**Bind the assignment.** Confirm branch, HEAD and dirty paths with
`git -C <checkout> status --short --branch` and `git -C <checkout> rev-parse HEAD` using
the assigned absolute checkout. Check owned paths, applicable nested instructions and
relevant claims or receipts. For unassigned work or repository-wide reconciliation,
inspect all registered worktrees with
`uv run --no-project python -B tools/venv_exec.py python tools/agent_coordination.py context`.
Reconcile history, WIP, donors and handoffs before replacement. Verify source, owner
and live commands. Messages, memory, age, paths and worktrees grant no lock or write
permission. Resolve overlap or doubt with the integrator.

**When choosing V1 work**, rank by distance to the flagship demos in the published
`docs/agent/V1_HANDOFF_FINDINGS.md`. Applications steer and kernels verify. Only this
ledger owns V1 priority, burndown, blockers and qualification. Update it when those facts
change. Other roadmaps link there. Check owner, evidence and closure before rescheduling.

## Compiler invariants

- **Targets.** Molt emits standalone native and WASM programs without host Python or
  interpreter fallback. Cranelift leads development and JIT. LLVM leads release and emits
  WASM. GPU is experimental. Share optimization and ABI semantics. Isolate target choices
  in lowering. Keep host assumptions out of target semantics and shared infrastructure,
  including tools and tests.
- **Python.** `docs/spec/areas/compat/contracts/verified_subset_contract.md` owns behavior.
  `docs/spec/areas/compat/contracts/dynamic_execution_policy_contract.md` (0216) owns exclusions.
  No source `eval`/`exec`, arbitrary runtime monkeypatching or reflection defeating static
  reasoning. `compile` only validates parsing. Preserve scoped mutation and introspection.
  Gaps, failures and cost never narrow the subset. Expansion needs evidence and explicit
  user approval before implementation, even for packages or benchmarks.
- **Providers.** Compile pinned CPython stdlib sources with only subset-required patches.
  Never rewrite Python in Python. C providers use qualified source-built extensions or
  Rust intrinsics with thin Python glue. Preserve whole-program reachability. Use sealed
  summaries and qualified generic objects on demand. Justify specialization, cross-module
  inlining and image initialization with proof and measurement. See “Closed-world stdlib” in
  `docs/spec/areas/compat/plans/stdlib_lowering_plan.md`. Support upstream packages via
  reusable primitives, package/import custody, source-built extensions and correct C-API/ABI.
  No substitutes for NumPy, SciPy or other packages. Maintain provenance-pinned forks and
  patches only for upstream defects.
- **Support.** Preserve deterministic CPython behavior by default and design for free
  threading without a GIL. Qualify capability, correctness and performance by OS, architecture,
  ABI, Python version, concurrency, backend, profile and optimization level. Reject
  unsupported cells early with useful diagnostics.

## One architecture

**One authority per fact, transition, owner, protocol or table. Incomplete migration
blocks landing.** Follow the invariant beyond the initial search within authorized scope.
Trace producers, readers and backend, profile and platform siblings.
Before expensive validation of shared defaults or protocols, inventory consumers
and search for obsolete contracts. Migrate all callers, legacy tools,
fixtures, examples, docs, build/install/release paths and target cells together. Preserve
genuine semantic differences. Delete replaced code, dead consumers and obsolete projections.
No internal compatibility lanes, shims, duplicate registries, speculative fallbacks or
unfinished migrations hidden by aliases, adapters or permissive validators. Exercise real
consumers. Change the source or generator and regenerate projections together.

- **Typed identity.** One source generates closed types enforced by rustc and `ty`.
  Use typed state machines and prove rewrites against the formal model. See
  `docs/design/foundation/typed_identity_state_machines.md`. Carry runtime entries,
  callees, globals, attributes and representations as typed IDs, slots, offsets or guarded
  code addresses. Strings serve reflection and messages. Reduce spelled identities.
  New Rust adds none. Apply “Typed facts at the gate” in `docs/design/presubmit_test_strategy.md`
  to facts and signatures. Admit source, toolchain, environment and invocation once.
  Preserve types through preparation, execution and reporting. Defer probes, acquisition
  and materialization until the selected operation needs them.
- **Operations.** One late-TIR body per operation over primitives every backend lowers.
  Inline and fold against site facts. Shrink the set of `molt-codegen-abi` emitter families.
  A new family requires a named primitive that TIR cannot express and one shared generator.
  Backends only select instructions. Migrate duplicate lowering and build each backend
  with its feature enabled.
- **Data flow.** Carry facts on typed SSA values one way to codegen. No name keys,
  re-lifting, shape re-derivation or second optimizer for the same facts. Diagnose lost
  facts on refusal. Never silently degrade to generic runtime work. Prove storage, bounds
  and ownership across the widest valid shared IR region. Identify invalidating edges
  and preserve exact continuation, committed effects and observable frame state.
- **Registration.** Every registration needs a proven producer, including test filters
  in the selected crate and features. Retire consumers with the last producer.
  `tools/op_kinds/census.py` owns op-kind proof.
- **No special cases.** Refuse a fix keyed on one name, one syntactic shape or one program,
  for correctness as for speed. Name the general mechanism and the fact it carries. The only
  partial form is that mechanism with fewer sources wired. An open class stays red with a
  ledger row. Never close it with a case, a tolerance or a workaround. The Python pipeline's
  behaviour is evidence, not specification. Distill its contract and never port its cases.
- **Lifetime.** Nothing is created without its end. Every piece of state (bytes, refs,
  branches, worktrees, tests, rows, records) gets an owner, a bound and an ending event when
  it is created. The writer enforces the bound. Never police what is left over with floors,
  counts, scans or sweeps. Every claim carries the independent check that produced it.

For architecture and performance decisions, reuse matching research, code, history and
WIP. Investigate open questions in proportion to risk. Consider relevant AOT designs
first (GraalVM Native Image, Go, mypyc, Codon, MLIR/LLVM, Cranelift, rustc), dynamic
systems where static proof fails. Record sources, licenses, invariants, alternatives
and measured tradeoffs in the owning design. Prefer the simplest coherent architecture.
Challenge precedent with bounded experiments. Abstractions must remove duplication,
expose invariants or enable measured gains.

## Performance is correctness

Optimize across IR layers, linking, memory management and all shipped backends and profiles.
Use the relevant stage in `docs/design/foundation/call_anatomy.md` to analyze, prioritize
or claim gains in generated code. For compiler latency use the pipeline plan below.
Expose the mechanism with a failure or benchmark and check a distinct case. Noise,
timeouts and missing data warrant admission checks or diagnosis. They establish neither
slowdown nor cause.

**Compiler throughput.** Target 1,000× on the named product cells. Use
`docs/design/rust_compiler_pipeline.md` and the active ledger integration row. Keep
the primary lane on the largest measured end-to-end cost. First identify remaining
wall time and owner, the dependency forcing work and where the normal product will skip it.
Prerequisites need a named consumer and work removed. Milestones require matched cold
and ready product receipts, a held-out workload and counters showing work ceased.
Report ports, line counts, cache hits and isolated pass gains as implementation evidence.

Prioritize compile/edit/rebuild latency over self-build time without losing correctness,
conformance or generated speed. Aim for Cargo/Go/uv millisecond unchanged rebuilds.
Schedule independent misses in the preparation graph within shared Cargo slots and memory. Carry
verified compiler/runtime/object/link identities. Key reuse across edits on actual
dependencies and typed bindings, effects, layouts and bodies. Separate waits, admission
and execution. Compare affected costs before and after, from latency, throughput, startup,
link time and code/artifact size to syscalls, flushes, locks, I/O, spawns, serialization,
allocation, peak live and process-tree memory, caches, atomics, contention and failure atomicity.

**Compiled programs.** CPython is semantic oracle and performance floor. Preserve observables
with representative whole-program time and memory evidence. No benchmark tricks, weakened
oracles or unbounded memory. The goal is equivalent C (`clang -O2`), counted in instructions
per loop iteration, by what the site proves (owner, 2026-12-14):

| Site | Bar |
| --- | --- |
| Proven types, ranges and ownership | Equal to C |
| Guarded, one check per loop | Within 1.2× |
| Whole-program facts C lacks (no aliasing, known layouts, direct calls) | Faster than naive C |
| Unproven dynamic code | Faster than a warmed tracing JIT, with no warm-up |

Every gap to C at a proven site names the Python observable that pays for it. An unnamed
gap is a defect. 2× C is the outer limit, never a place to stop. Progress outside a bar
may land with the ledger row open.

- A benchmark exposes cost. Rank mechanisms by frequency in real programs (owner, 2026-11-30).
  A shape-specific mechanism lands only if a census of pinned CPython Lib and the program
  corpus finds the shape, or as a client of a general mechanism whose real clients come
  first. Record counts in the design.
- Target and immutable whole-program facts are constants. Emit instructions, fixed-offset
  loads or direct compiled calls at proven sites without runtime lookup, checking or binding.
  Guards, caches and site records need a possible writer named in diagnostics. Carry execution
  context, inline fast paths and keep residual runtime work cold. Cheaper runtime entries help
  only unproven sites. Measure retired instructions and executed runtime calls per iteration
  before and after. Static sites include cold paths. Measure emitted hot paths before moving
  checks into backends.
- Time exact uv-managed CPython with `-I -S -B` independently of the harness per
  `docs/BENCHMARKING.md`. Attribution requires source, per-module profile and interleaved
  A/B to agree. Recover purpose and measured Molt/CPython value before deletion. Fast paths
  need general replacements. Recover speed by proven or guarded bindings and inlining,
  never name matching.
  Use typed platform/architecture capability plans without retry or fallback detection.

## Prove the changed claim once

Use an independent oracle for a plausible defect, family-wide for family claims.
Prefer differentials to implementation pins. No mirrors, mock-only success or quotas.
Extend existing authorities in `docs/spec/areas/testing/0007-testing.md`.
**Add a test only for a named defect nothing else catches. Prefer deleting one to adding
one** (owner, 2026-12-07). Every test file belongs to a cell that runs it. Give load-bearing
changes adversarial review and follow up on findings. Read-only work has no proof quota.
Prose and scratch need no new tests or apparatus.

- **Proof selection.** One owner selects affected obligations under `tools/proof_plan.toml`
  and `docs/agent/PROOF_QUEUE.md`. Inspect receipts first. Reuse only matching source,
  tools, environment, workload and artifacts with proven process closure. Reconcile upstream
  before long proofs and freeze inputs through receipt generation. Repeat or widen only
  for changed inputs, new failure or uncovered obligations. Once development evidence suffices,
  continue to handoff or landing. Mandatory landing and release gates run once.
- **Execution.** Verify actual child prerequisites and validate mutations at their canonical
  boundary. Reuse compatible producers and selectors. Avoid unrelated suites, cold targets
  and competing Cargo writers. Measure before changing concurrency or coverage. On failure
  stop dependent batches, retain evidence and classify product, harness, artifact drift or
  unknown before retry. Resolve silence with live process, log, artifact or guard evidence.
- **Commit and handoff.** Before each commit run `tools/consumer_gate.py run -- PATHS`
  in the selected environment. It selects static gates, reached Rust lib tests and
  first-hop importers (`-n auto --skip-slow`). Mark median ≥60 s tests `@pytest.mark.slow`
  for postsubmit. For landing-ready handoff run
  `tools/molt_dev.py land --repo <checkout> --precheck-only` and changed tests in the
  runner's plain environment outside lane `env.sh`. Precheck can commit repairs but
  queues nothing.
- **Integration.** Follow `docs/ops/INTEGRATION.md` and `tools/molt_dev.py` for managed
  lanes, landing and automatic retirement. Integrators using receipt reuse or bounded
  pre-commit must name remaining obligations. Run required gates on the actual merge
  candidate. CI qualifies releases. Keep trunk green with few lanes, short presubmit,
  separate release gates and reverts within an hour.
- **Completion.** Review scoped diffs, projections, diagnostics, failure paths, resources
  and cleanup. Report what changed and what the evidence supports. Include identities,
  affected siblings, exceptions, failures, unknowns, unverified cells and obligations
  relevant to the claim. Distinguish implementation, verified cells and release acceptance.
  Report submission, publication and retirement separately as observed. Align affected
  README/onboarding, contracts, ledger and status with canonical matrices.

## Development apparatus

Add process only for measured bottlenecks. The apparatus freeze bars new runners, receipts,
ledgers, scanners, dashboards or generated projections without a measured defect they catch.
Delete apparatus with its last consumer. Instrument only to shorten decisions or remove
measured recurring costs. Move recurring probes into the owning tool and retire scratch
copies. `docs/design/presubmit_test_strategy.md` owns exit criteria.

Prove landing, gate, farm and queue fixes by use (owner, 2026-12-08). For small fixes with
known cause, implement, gate and land the same hour via the direct integration path, together
in one batch. Bisect a red batch. No census or design blocks this. Compiler stacks keep full landing. Explain
every landing step over 1 s. A seconds-long file scan is a defect. Eliminate it, key on
changes or use a walker already in the lock files. Each gate is a keyed action whose receipt
binds all declared inputs. Treat any undeclared input as a failure. A small listed checker
decides independently of the untrusted finder.

## Shared machine and ownership

- **Git.** Bind every mutation to absolute checkout, expected branch and HEAD and exact
  owned paths. Inspect scoped diffs before staging, commit and landing. Never stage, reset,
  clean, overwrite or revert unrelated work. Destructive Git and broad cleanup require
  explicit authorization and verified targets. Protect people, credentials and external
  systems. Require authority for destructive, irreversible or privileged steps. Push,
  publish, message, file issues or mutate external systems only with user authorization
  or as an explicit requested workflow step. No AI attribution in commits or PRs
  (`tools/check_commit_attribution.py`).
- **WIP.** The integrator harvests work without a live worker, proves and lands or folds
  it into main and retires it the same day. Land or distill before moving. An archive ref
  is debt with a zero target. Every kept ref needs an owner and a retirement test. Retirement requires
  two source/history/current-owner passes, one independent when available. Identify useful,
  satisfied and superseded changes. Index unresolved work for recovery with owner and
  question. Keep claim, exact commit and proof receipt in existing coordination records.
  Archives, age and cache-like names grant no deletion authority.
- **Processes.** Stop only live-proved Molt-owned children or workers. Never stop Codex,
  Claude, app/renderer/server helpers, MCP/plugins, shell hosts, Git pollers, ancestors or
  ambiguous control processes. Preserve evidence and repair custody. Test observers use
  `tests/process_guard_common.py`.
- **Environment.** Use and repair project launchers under `.python-version` and `uv.lock`
  (`docs/design/one_environment.md`). No bare `python3` or `--python` override. Record exact
  frontend (CPython 3.12+, including 3.15) and guest/CLI versions separately per
  `docs/getting-started.md`. Pin oracles, own extra environments, never switch active
  project-scoped uv minors and close readers before mutation. Dependencies, toolchains
  and Actions use the newest release ≥7 days old. Advisory fixes require dated exemptions.
- **Setup.** Install and configure only through `molt setup` and `molt doctor` with
  transparent, explicit user opt-in per named command (owner, 2026-12-08). No silent
  downloads, installs or system changes.

## Dispatched work

Only integrators dispatch. Workers never delegate. A worker holds at most two open or enrolled
Changes; branch kinds, names and the cap are owned by `docs/design/landing_queue.md` §4a. Keep an owner
on the highest-impact compiler path. Delegate independent work or review when it shortens
that path after startup, build-slot and memory costs. Batch reads and proofs, avoid tiny
assignments, duplicate proofs and overlapping writers and respect concurrency limits.
The parent owns architecture and integration. One owner per ledger family, no copied facts.

Honor the operator’s model and effort on dispatch and resume. Workers are Codex
`gpt-6.3-astra` (owner, 2026-12-11): `medium` by default and `high` for more complex
or foundational work, one worker at a time. No Claude subagents. Never use `ultra`.
Claude follows the same evidence and custody rules.

Use validated `DispatchBounds` via `tools/dispatch_prompt.py` and existing coordination
records. `docs/ops/MULTI_AGENT_COORDINATION.md` owns brief review, budgets, proof families,
parent-controlled expansion, stop conditions, class sweeps, interpreter custody and closure.
The integrator runs Goldfish design review under `DESIGN_REVIEW` in
`tools/subagent_contract.py`. Apply its one-line and already-reviewed exceptions.
Workers close owned commands through the existing custody mechanism.

## Where to look

| Decision | Authority |
| --- | --- |
| Architecture and specs | `docs/CANONICALS.md`, `docs/INDEX.md`, `docs/spec/README.md` |
| Live coordination and Pact | `docs/agent/ORCHESTRATION.md` |
| TIR generation | `runtime/molt-ir/src/tir/op_kinds.toml`, `tools/gen_op_kinds.py` |
| Runtime and ABI | `runtime/molt-runtime/src/intrinsics/manifest.pyi`, `runtime/runtime_abi.toml` |
| CI and JUnit | `tools/ci_triage.py RUN_ID` or `tools/ci_triage.py --junit FILE` |
| Benchmark planning and triage | `tools/perf_scoreboard.py --plan` or `--signals` |
| Loop costs | `tools/opt_explorer.py`, `tools/PERF_AUTHORITY.md` |
| Build profiling | “Build time” in `docs/OPERATIONS.md` (`MOLT_BUILD_DIAGNOSTICS`, `MOLT_BUILD_DIAGNOSTICS_FILE`, `MOLT_CLI_PROFILE`) |

Keep raw proof logs private and per-run logs, plans and handoffs outside tracked source
(`docs/ROOT_LAYOUT.md`). Put procedures and history in runbooks and designs, durable
conclusions in public contracts.
