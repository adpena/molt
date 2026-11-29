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
