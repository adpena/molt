# Testing and verification

Use one of four oracles for each claim. Choose the smallest existing input
that would distinguish the correct result from a plausible defect. Run it
through the product. A second test must distinguish a second defect.

| Question | Oracle | Evidence to keep |
| --- | --- | --- |
| What does this Python program do? | Pinned CPython differential | Source, inputs, interpreter, cell, observable difference |
| Did this compilation preserve behavior? | Checked IR verifier and per-pass translation validation | First invalid IR edge or failed refinement, with the pass and input |
| Does a rule hold over the specified domain? | Lean for semantics and state transitions | Theorem and assumptions, or invariant, bounds and counterexample trace |
| Did the product get faster without losing correctness? | [Performance scoreboard](../../../../tools/PERF_AUTHORITY.md) | Matched correct products, workloads, counters, time and resource costs |

This is the selection policy. [The matrix](0008_MINIMUM_MUST_PASS_MATRIX.md)
owns required cells. [The ledger](../../../agent/V1_HANDOFF_FINDINGS.md)
owns defects, blockers and qualification. [The plan](../../../../tools/proof_plan.toml)
binds actions to cells. A policy change alone removes no obligation.
Keep current gates in force until their replacement catches the same defect
and the plan, fixtures, callers and documentation change together.

## Landing test selection

For a change, trace the fact it can invalidate to its first consumer. Use
the tracked dependency graph, including data, generated inputs and build
features. Include the changed programs themselves, a witness for each affected
behavior and a distinct case that could expose an overfit fix. For a shared
pipeline change include every affected backend. An unknown selection edge
requires resolving the dependency or widening the selection. An empty,
uncollected or unsupported selection cannot certify a change.

The target presubmit builds affected products once, runs static checks
(including ty and Clippy), reached Rust unit tests and the change-selected
differential sample. Aim for ten minutes at p90. The full corpus, broad
importer and platform coverage, formal checks and performance measurements
belong after submission. Release qualification still requires the applicable
matrix. Run every selected obligation on the actual candidate. A timeout,
partial run or failure on the base leaves a required action unsatisfied.

Use the same runner and keyed actions for a local check, precheck and landing.
Only an authorized landing publishes. The current paths still differ.
`tools/consumer_gate.py run -- PATHS` checks the prospective tree before
commit, including first-hop importers. `tools/molt_dev.py land --precheck-only`
can apply and commit repairs. The landing controller checks the actual merge.
Share completed work only under the [gate contract](../../../design/presubmit_test_strategy.md).
A changed tree after repair must pass again for every affected key.

The queue owns postsubmit for each landed head. Restore green within one hour
of a regression. Stop dependent landings, preserve the first failure, then
bisect the failing actions from the last proven green first parent. In
`tools/molt_dev_queue.py`, automatic reversion requires a reproducible head,
a confirmed bad commit, its passing parent, an unchanged upstream and a clean
revert. The culprit search is bounded by `CULPRIT_MAX_TESTS`. If the evidence
is ambiguous, the range lacks a green bound or the revert conflicts, alert
the integrator immediately for repair or a reviewed revert. A runner failure
requires repair of that runner. No retry converts it to product evidence.

## CPython differential

Keep one corpus. Use the differential tree, pinned CPython regrtest sources,
[adapted Monty cases](../../../../tests/harness/corpus/monty_compat/README.md),
Imre examples and the flagship applications. Keep upstream version, license,
inputs and required capabilities with each source. Admit new upstream material
through the owning setup and manifest. An approved source awaits qualification
until its examples run. A successful optimizer traversal is only one stage.

The target is one compiler process per selected corpus and cell. Compile
programs in memory using the product frontend and lowering. Share immutable
answers only when their dependencies, bindings, layouts and effects match.
Discard program-local state at each boundary. Run the generated programs
independently with fresh module state, streams and filesystem effects. Compare
individual answers in both isolation and changed order when testing reuse.
Preserve the first divergent program and the preceding order on a leak.

[The Rust corpus path](../../../../runtime/molt-backend/src/backend_process/owner_scans/corpus.rs)
already shares one compiler session through optimization. The
[pipeline measurement](../../../design/rust_compiler_pipeline.md) at
`ed332abf18` covered 3,547 differential inputs with three source refusals.
Extending that path through linking, execution and comparison remains work.
Until then `tests/molt_diff.py` and `tools/cpython_regrtest.py` own their
existing comparisons. Do not count an input that failed to compile as executed.
The [landing queue design](../../../design/landing_queue.md) owns the jobs, the
memory grant and the clock of the changed-program comparison.

Bind the exact target minor and patch, independent oracle interpreter,
OS, architecture, ABI, backend, build profile and capabilities. Resolve target
versions from `src/molt/target_python.py` and regrtest revisions from
`config/cpython_regrtest_sources.toml`. Check the guest installation and
pinned source identities before classifying a version difference. Treat host,
compiler frontend, compiled target and oracle as separate identities.

Compare exit status, stdout and stderr, exceptions including ordering and
cause, mutations, object identity relationships and external effects visible
to the program. Expose hidden effects through the same Python observer on both
sides. Control seeds, locale, time, paths and resources where relevant.
Preserve byte differences. Require evidence for any permitted normalization.
Check cold and reused builds when the defect concerns reuse. For guards,
exercise a hit and an invalidation with effects on both sides of the guard.

### Verified-Subset Scope Policy For Too-Dynamic Cases

No `eval`/`exec` of a text that the build did not compile. The
[dynamic execution contract](../compat/contracts/dynamic_execution_policy_contract.md)
and [verified subset](../compat/contracts/verified_subset_contract.md) decide
scope. Cost, missing lowering or a failing run cannot narrow it.
`tools/compat/test_policy.py` projects the existing source declarations.
Out-of-scope expectations must have an explicit policy basis and a resolved
scope. Unexpected success fails the expectation. A resolved expected failure
outside the requested scope still blocks verification. Remove obsolete
expectations when support lands. Never silence an in-scope difference.

## Checked compilation

Run verification on every program in checked builds. Reject invalid control
flow, undefined uses, broken dominance, inconsistent representations and
unbalanced ownership at the earliest boundary that knows the invariant.
For each pass, relate the before and after state at normal and exceptional
exits, suspension, cleanup and guard failure. Preserve already committed
effects, traceback and continuation. Carry a witness for every assumption.

The governing condition is observational refinement. For each admitted
starting state every transformed trace must be allowed by the source, with
equal results and effects for deterministic programs. Preserve divergence
where observable. A well-formed graph can still return the wrong value.
A timeout or an unsupported proof obligation remains unknown. Minimize a
counterexample against the original input before retaining it.

The [pass manager](../../../../runtime/molt-passes/src/tir/pass_manager.rs)
and [validator](../../../../runtime/molt-passes/src/tir/translation_validator.rs)
currently check a narrower fact when enabled. A surviving value may gain
representation proof but cannot silently lose it. This leaves effects,
deleted operations and general semantic equivalence to prove. Extend the
shared validator with the missing relation. Retire a per-case compiler test
only after the checker rejects its known wrong transformation.

## Formal claims and performance

[Lean](../../../../formal/lean) is the sole formal oracle. Put formal work
on a change's critical path only when it edits a modeled definition. Run
broader checks after submission. Keep each premise in the theorem that
uses it. Record the trusted base once in the
[axiom inventory](../../../../formal/lean/AXIOM_INVENTORY.md). State what
remains outside the proof, including the mapping from the implementation
to the model. Retain counterexamples for discarded assumptions.

The design uses IR semantics in Lean and derives obligations from contracts.
The [TIR reference interpreter](../../../../runtime/molt-passes/src/tir/semantics/reference.rs)
is the executable specification. Compare admitted before and after states
with it. Two refusals cannot prove a rewrite. Generate shared constants
from one source. For example, `tools/gen_wasm_abi.py` emits Rust boxing
definitions and Lean `NanBoxFacts` from `runtime/runtime_abi.toml`.
A text match cannot prove correspondence. Use [Lake](https://lean-lang.org/doc/reference/latest/Build-Tools-and-Distribution/Lake/)
to build the proofs and [inspect theorem dependencies](https://lean-lang.org/doc/reference/latest/Axioms/).
The design follows the small trusted base and contract approach of
[Rattle](https://github.com/anthropics/rattle) and uses
[Anneal](https://github.com/google/anneal) for the bounded Rust-to-Lean
trial. Both are Apache-2.0 projects. A trial on one primitive has that
primitive's scope. Whole-compiler verification remains open.

### Judging a sealed compiler image

Give the Unix [boxed interpreter](../../../../runtime/molt-runtime/src/tir_reference.rs)
the exact file from the producer. The first field of a replay request is the
subject. `{"final": {"path": path, "digest": digest}}` is the TIR that the
object is made from, with `late_tir.digest` of the build reply. The judge
computes the digest again from the file, runs no pass, and decodes and verifies
a body when the program first enters it. `{"source": path}` is the document
before TIR, and the program runs after each pass. Never translate a program
through JSON to judge it. A missing body, trailing bytes, another digest or a
format mismatch refuses that observation. The next request in the stream must still run.
The row of a program has the seconds that the judge used in each phase, the
number of functions and the steps of the execution (`effort`). The judge also
names each phase when it begins.
A program that uses all its time gets the outcome `limit` and names the phase
that did not end. The worker then starts a new judge for its next program. A judge that breaks the protocol
stops the admission of programs.

`tests/molt_diff.py --tir-reference` builds each program with
one call of `molt-backend --build`. The call writes the TIR that the judge
reads and links the guest that runs. The final TIR is the one that the object
of the guest is made from. The gates build with a `dev` compiler, whose debug
assertions check the pass contracts on each program. The judge links the
pinned C modules of the toolchain and calls their initializers, as the guest
does. A judge without one of them names its symbol and refuses. No Python stage
lowers a program, and no other compiler builds the guest. This mode is native
only.

`tests/molt_diff.py --image-route` makes the same build without the judge and
compares the guest with CPython as each test asks. Such a build writes no TIR.
It links the objects of the compiled library, which the toolchain step makes
once for a compiler, a target and a pinned Lib, so a program compiles only its
own modules. Use it to run many programs and to find what the route refuses.
The guest gets the `--build-profile` of the run. This mode proves the image
route. It is no verdict on a compiler that a user still runs.

The selection includes the flagship programs. CPython, the guest and the judge
get the same arguments and package directories, and the row records the
arguments. The sample always keeps a program that the list names on its own.

Each selected program has one typed `image` row in `item_results`. Its `end` is
one member of `ImageEnd` (`tools/compat/image_route.py`): for example `equal`,
`different`, `refused`, `build_timeout` or `not_run`. The end alone decides the
status of the program (`ImageEnd.status`). `image.ends` of the summary
counts them, and the counts add up to the selected programs. A source that
CPython and Molt reject alike ends as `source_rejected`. With two different
errors it ends as `different`. Neither counts as a refusal. `image.refusals` has, for each refusal kind, the `refused` programs that
it stops (`programs`) and those that nothing else stops (`only`).
`image.failures` has the `failed` programs for each stage that the compiler
names. The compiler refuses only the content of a program. An error of the
request, the toolchain or the host ends as `failed`. `reached` of the row
names the last stage that the program entered:
`none`, `admit`, `image_bind`, `seal`, `published` or `judged`. The compiler's
reply stays in the row unchanged, with every refusal. `image.stages` counts
programs and modules for each stage. A refused program is uncalibrated, and the run is red. It is never
an expected failure. A guest that ran and gave another output than CPython
fails, even if the judge refused.

A source that CPython rejects at compilation has no program to judge. The
compiler must reject it too, with the same exception type and message. Its
outcome is `rejected`. If CPython accepts the source, the run stays red.

Replay inputs carry the program name in `argv0` and optional trailing
arguments in `args`, an ordered array of strings. Supply the same operands
to CPython and the linked program. Each observation replaces the whole
argument vector, including empty arguments. Omitting `args` resets it to
the program name alone. Only pass-by-pass inspection runs the
passes in the judge.

For a three-way comparison, supply both the pinned CPython observation
and the guest's exit code and raw streams to final replay. Require a positive
observation count, the expected output fingerprint, no difference, refusal
or limit, and a matching compiled result. Change each expected stream
independently to check that the judge distinguishes a compiler disagreement
from a bad oracle. TIR agreement alone can coexist with a wrong native result.

The judge takes the legal miss of `SequenceIterStep`. The runtime step on the
miss edge must advance the iterator exactly once and observe exhaustion.
Include a loop that appends during iteration. The inline hit needs its own
code generation evidence.

Quint is frozen. Delete apparatus models and their trace generator.
Leave product models unchanged until their owning areas migrate to Lean.
Never add a second specification or take a frozen model as new acceptance.

Use `tools/perf_scoreboard.py` and [benchmarking](../../../BENCHMARKING.md)
for performance. Verify answers first. Compare matched cold and ready runs,
interleave alternatives, include a held-out workload and explain changes in
instructions, memory and elapsed time. Separate preparation, admission waits,
compilation and execution. Show where work ceased. Report unsupported counters
and missing measurements explicitly. A guard timeout measures a bound.

## Test quality and agent-written tests

Before adding a test, reproduce the defect, look for an existing witness
and name the wrong answer that would escape it. Prefer adding a program or
an observation to the corpus. A Rust unit test may isolate a checked
invariant or a primitive used by multiple callers. Keep its assertion
independent of the implementation. A passing fixture that never reaches the
operation carries no evidence.

Prove tooling through actual use. For example, change one declared dependency,
observe the real cache miss and show that an unrelated action still reuses its
pass. A pure function may warrant a millisecond test for a named defect that
use cannot reliably isolate. Do not build nested repositories, drivers,
mock executions or new reporting tools just to test the proof machinery.

Retire by failure class. Inspect the original defect, all readers and open
ledger references first. Preserve a test guarding an open row for the owner
and report its path, row and size. A missing literal reference does not clear
a semantic dependency. Check each candidate against its historical bad case.

- Replace implementation mirrors, mock-only successes and pipeline or SimpleIR
  pins with a checked invariant or a differential for any surviving behavior.
  Remove an obsolete pin only after proving its mechanism has no live consumer.
- Replace end-to-end tests of tooling with evidence from the operation itself.
  Keep an independent check for failure, cancellation and lost evidence.
- Merge duplicate actions only for identical obligations and admitted inputs.
  Inspect expensive plan rows without recent catches for unique coverage.
  Remove dead rows together with their final producer, tests and callers.
- Compare selected actions and elapsed and cumulative gate seconds for a
  fixed change before and after each deletion. Keep host, workload, policy
  and cache state explicit. A reduction in source lines cannot prove speedup.

### Findings and fixture custody

Name a finding by its ledger key. `tests/findings` reads the open and fixed
keys from the ledger at import. Check both
static citations and runtime readers. Existing finding records in pytest,
differential metadata and regrtest have one meaning. Only the documented
assertion, exit and output or versioned failure reason can identify that
defect. A different failure, an unexpected pass, a timeout or a lost worker
requires investigation. No expectation authorizes a waiver. Run
`tools/finding_coverage.py --check` to check family, lane and program
membership. On repair, prove the original behavior, remove the expectation
and update the ledger and generated identities together.

Keep tests read-only against the real checkout. Use owned scratch for
hypotheses, generated data and isolated mutations. Resolve tools from the
declared cell before executing a fixture. Restore scoped state including
working directory, process environment and runtime ownership on every exit.
Preserve diagnostic bundles for failed runs separately from reusable proof.

## Execution acceptance and deadline controls

Establish readiness from the first real execution. A new native or LLVM
image may consume unused cold build time within its backend reservation
and the absolute case deadline. Clip the reservation before availability
checks and compilation. Keep finite run caps even with an unbounded build.
CPython and existing WASM hosts keep ordinary execution caps.
`MOLT_DIFF_BUILD_TIMEOUT` and `MOLT_DIFF_TIMEOUT` govern different stages.
Measure cold and warm paths separately. No extra warm-up, reset or retry
can supply missing evidence.

Timeout controls require a fresh readiness marker from the same image.
An early startup failure cannot prove that a loop was stopped. Exercise
guest VM interruption with a WASM loop and its VM diagnostic. For native
process cleanup, confirm child readiness, terminate and reap that child,
then verify captured output and closure. Keep resource admission and
cleanup diagnostics separate from the semantic result.

## Proof executor failure and candidate binding

Bind actual HEAD and immutable Git tree before scheduling and after each
partition. Match any supplied `GITHUB_SHA`. Retain the initial candidate
on drift. Boundary checks cannot detect every transient change.
A failed partition blocks its transitive dependents. Continue unrelated
work only within the executor's capacity and custody rules. Preserve the
failure in the enclosing receipt.

Use `GuardedCommand` cancellation and its sticky request file. The guard
retains exclusive custody through descendant, Windows Job and scratch
closure. Each closure progress event renews the five-second observation
window. Expiry reports an infrastructure failure. It never authorizes
killing the guard. Drain classified sibling outcomes on interruption.
Quarantine only proven compiler-owned incremental state. Incomplete
process inventories, unknown wrappers and unexpanded arguments cannot
authorize recovery. Never repeat recovery in the executor.

Attribute memory trips by PID and birth, preserving identified descendants
and reporting missing samples. Require a valid parent birth no later than
its child's. Keep admitted identities across reparenting. A batch request
can claim only descendants admitted under that server during that request.
Earlier daemons and PID reuse remain suite evidence. Preserve startup,
request and closure failures without resubmission.

For `MOLT_STAGE_AUDIT=wasm`, distinguish function emission, module
finalization and the returned byte count. Include validation, stripping
and relocations before reporting final size. An interrupted stage has no
closing event. Resolve audit selection once and keep observer work lazy.

## Baseline and first decisions

At `66329b9e7c`, the 90 UTC dates from 2026-09-21 through 2026-12-19
were inspected up to the collection cutoff. The census covers tracked
test and support files, Rust files containing tests, Lean and Quint,
the 426 array sections of the proof plan and 26 top-level actions. The
7,600-line plan also includes shared declarations and comments. Rust lines
include implementation in mixed files. The tooling group is `tests/tools`
plus `tests/test_molt_dev.py`. Categories describe the first matching signal.
Mock use and file reads are review hints, never deletion criteria.

| Group | Rows | Lines | Timed rows | Median s | Observed s | Fix witnesses | Open links |
| --- | ---: | ---: | ---: | ---: | ---: | ---: | ---: |
| Differential and imported corpus | 4,031 | 286,434 | 0 | — | — | 10 | 231 |
| Other differential clients | 16 | 45,812 | 13 | 17.21 | 49,657 | 0 | 7 |
| Tooling | 214 | 188,867 | 209 | 2.81 | 1,138,933 | 2 | 53 |
| Lane and plan tests | 2 | 15,914 | 2 | 402.38 | 278,614 | 0 | 2 |
| Mock use | 344 | 314,418 | 327 | 2.57 | 766,603 | 3 | 90 |
| Source reads | 86 | 38,481 | 76 | 1.11 | 104,634 | 0 | 28 |
| Rust | 1,035 | 902,465 | 0 | — | — | 0 | 229 |
| Formal | 135 | 33,589 | 0 | — | — | 0 | 3 |
| Benchmarks | 79 | 2,532 | 0 | — | — | 0 | 2 |
| Support and other | 487 | 80,801 | 241 | 0.24 | 188,349 | 0 | 86 |
| Plan sections | 426 | 7,032 | 38 | 10.70 | 141,715 | 0 | 128 |
| Always and repair actions | 26 | 26 | 20 | 0.59 | 25,758 | 0 | 0 |

The median is the median of per-row medians. A file observation sums its
non-skipped case times in one JUnit report. An action observation uses
reported duration matched by ID or normalized invocation. Of 23,068 terminal
commands, 11,397 matched. The 9,397 reports can include subsets, retries and
parallel work. File and action totals overlap. Dashes mean no attributable
duration. These totals cannot predict wall time or savings on another head.

The review joined consumer and integration failures, 2,709 failed CI runs
and reachable fix history. A witness needs a documented failing behavior
and a product change that corrected it. Counts are confirmed minima. A red
workflow, a retry or a test edited beside a fix is insufficient. Examples
include the package context differential (`d07857bb17`), a lost loop spill
(`c1e0d4727b`) and a split runtime ABI mismatch (`f9ac39b734`). A witness
can identify one repaired defect while another difference remains.
The claim tests caught a helper crash (`ecf0b04bd4`). Both the claim and
driver suites caught the same failed lock handoff across exec on
`0388a6cf5b` (fixed by `819fd90d42`).
Open links count rows with at least one conservative name or finding match.
A protected oracle requires an open row naming that test as a regression,
oracle or closure condition. Co-edit history alone does not establish that.

Start with costly tooling uses. `test_molt_dev.py` alone accounted for
433,836 case seconds and `tests/tools/test_proof_queue.py` for 135,901.
Both have open links. History adds a separate check. For example,
`290f7c2c29` ties `test_nightly_sharding.py` to the HF-93 timeout defect
even though the ledger does not name that file. Review the behavior before
removing any test in a similarly linked file. The census also exposed a
dispatch defect. Six retained apparatus
claims blocked independent owner-directed HF-1148 despite three engine
claims. [Dispatch](../../../ops/INTEGRATION.md) checks recorded row custody.

## Prior art and limits

- [LLVM lit](https://llvm.org/docs/TestingGuide.html) and
  [FileCheck](https://llvm.org/docs/CommandGuide/FileCheck.html) make small
  regression inputs cheap. Reserve textual checks for a real textual contract.
  [LLVM buildbots](https://llvm.org/docs/DeveloperPolicy.html) inform rapid
  repair after submission. [rustc compiletest](https://rustc-dev-guide.rust-lang.org/tests/compiletest.html)
  and [bors rollups](https://forge.rust-lang.org/release/rollups.html)
  separate case semantics from batched integration. Go's former `test/run.go`
  model lives in [cmd/internal/testdir](https://go.dev/src/cmd/internal/testdir/testdir_test.go).
  Keep directives with inputs and one executor for the set.
- [Google TAP](https://research.google/pubs/taming-google-scale-continuous-testing/),
  [test sizes](https://abseil.io/resources/swe-book/html/ch11.html),
  [unit tests](https://abseil.io/resources/swe-book/html/ch12.html),
  [doubles](https://abseil.io/resources/swe-book/html/ch13.html),
  [larger tests](https://abseil.io/resources/swe-book/html/ch14.html) and
  [Chromium CQ](https://chromium.googlesource.com/chromium/src/%2B/refs/heads/main/docs/infra/cq.md)
  motivate affected-test selection with broad asynchronous coverage. A cheap
  fake cannot certify real tool availability or publication.
- [Csmith](https://www.flux.utah.edu/paper/yang-pldi11),
  [EMI](https://www.cs.ucdavis.edu/~su/publications/emi.pdf) and
  [YARPGen](https://users.cs.utah.edu/~regehr/yarpgen-oopsla20.pdf) motivate
  defined, reproducible generated programs and transformations equivalent on
  the tested input. Preserve seeds and reduce disagreements. Use
  [CPython regrtest](https://devguide.python.org/testing/run-write-tests/)
  for upstream behavior, including resource and isolation requirements.
- [Pnueli, Siegel and Singerman](https://weizmann.elsevierpure.com/en/publications/translation-validation-2/)
  and [Necula](https://doi.org/10.1145/349299.349314) motivate checking each
  translation. [Alive2](https://doi.org/10.1145/3453483.3454030) illustrates
  bounded refinement for LLVM. Python observation and lifetime rules require
  their own relation. [CompCert](https://compcert.org/motivations.html)
  illustrates semantic preservation over a stated language and proof boundary.

These are design references. No external checker or paper implementation is
vendored here. Preserve PSF terms for CPython sources, MIT notices for Monty
and the selected Apache-2.0 terms and notices for dual-licensed Imre material.
Check example-specific terms before importing a corpus.
