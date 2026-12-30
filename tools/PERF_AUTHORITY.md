# Performance Authority

Molt has one citable performance authority:

```text
tools/perf_scoreboard.py --set core --backend native --backend llvm \
  --profile release-fast --samples 5 --warmup 2 --repeat 5 \
  --classify --require-quiescent --quiescence-wait-s 180 \
  --quiescence-poll-s 15
```

That gate owns the release-fast performance contract because it records cold
and warm timings, native+LLVM backend parity, repeat-CI classification,
quiescence, provenance, and stale-tree status. It is the only lane allowed to
publish `authoritative=true`.

`--no-gate` permits diagnostic measurement of a coordinate absent from the
cold-start budget policy. Before timing, the board records that missing
coordinate and becomes non-authoritative; its cells have no cold-budget ceiling.
A present malformed budget or unreadable policy still refuses measurement.
Ordinary gate runs require an approved budget for every selected coordinate.

`--build-timeout` is a diagnostic per-build budget (including hot-only builds),
separate from the guest execution limit `--timeout`. Its default is
`bench.DEFAULT_BATCH_BUILD_TIMEOUT_S`; explicit overrides are retained in the
ordinary scoreboard producer invocation, or the hot-only per-cell build budget.
Both the canonical-command check and actual release
producer-argv admission refuse this diagnostic flag. Build timeouts and guard
or infrastructure failures retain their first outcome without a blind retry;
positive transport-state recovery remains bounded by the existing producer.

## Build timing boundaries

Report toolchain production and application compilation separately. Production
covers building, packaging and qualifying the compiler, runtime and shipped
tool products. Application measurements use an identified installed compiler
and runtime and report outer command wall time for a fresh application cache,
a representative edit and an unchanged repeat. Record the workload, profile,
backend, target, artifact state and cache state with each sample.

For a source-tree command that bootstraps tool products inline, report the
actual elapsed command time and identify any measured producer phases inside
it. Measure the application-only path with resident products. Give internal
phase durations and outer command wall time their own labels. An edit or
unchanged sample names the cache tier it exercised.

## Instruction signal on main

`tools/perf_instructions.py` measures main's head in instructions retired
(HF-222, HF-616): wall time measures host load, and the per-process count does
not move under parallel load (0.0024%). It is a watch, not a landing gate: no
landing waits for, reads or is slowed by it (LNT's land, watch, revert).

**The per-landing signal (HF-222 F1).** Every postsubmit runner start
(`molt_dev_queue._postsubmit`, which runs after every fast and queued landing)
calls `instruction_signal.request` (`tools/instruction_signal.py`, which imports
nothing that measures, because a pinned controller copy has no `bench/`; any
failure of the request only warns). It launches `instruction_signal.py signal`
detached
and never waits: the detached supervisor admits one live worker, so a request
while one runs is already served. The worker fetches origin/main, checks the
instruction sandbox (`custody_layout.instruction_sandbox_path`, the landing
sandbox's sibling) out detached at the tip, and runs the tip's own
`instructions run --host macmini --tier hourly` from it. When main moved during
the run, it measures the newest tip next; skipped heads fall inside the next
verdict's suspect range. A host or instrument stop writes no record.

The macmini cell (Intel i5-8500B, macOS 15.8.3, `x86_64-apple-darwin`) counts
binaries this host cross-builds: `ri_instructions` from `/usr/bin/time -l`, one
unrecorded launch (the first launch of a new binary pays a launch scan), then
5 counted launches, with an RSS bound of 2 GiB. One counted process runs on
the mini at a time across every run and checkout: each count holds the mini's
own `lockf` on `<remote_dir>/count.lock`. Its
repeat spread is 0.016% on a 9.36 G run. The store is
`storage_path(<repo>, "benchmark-evidence") / "instructions" / <repository
key>` on this host (the key is the repository's Git common directory, as the
landing queue keys its receipts, so a test repository or another clone never
shares main's series):
`records/` (write once), `verdicts/` and `cbar/`. `molt_dev.py queue status`
prints the newest verdict line.

**The C-bar view.** Primitives that declare a C body (`Primitive.c_loop`; the
six benchmark loops `generator_chain`, `itertools_tee`, `gc_pressure`,
`descriptor_property`, `exception_heavy`, `struct_point`, and `loop`) count
three subjects per axis: Molt per backend, C (`clang -O2`) and the counting
host's managed CPython 3.12.16, all as `(I(K)-I(0))/ops`. Molt builds
these cells for the Tier 1 target (`--python-version 3.15`,
`target_python_policy.DEFAULT_TARGET_PYTHON_SHORT_VERSION`; methodology v181):
a 3.12 target exposes every generator's frame and refuses fusion, so
`generator_chain` read 1,807 instead of 27 per element. Other primitives keep
the oracle's 3.12. Axes are
`<program>/<subject>/<phase>`. C and CPython axes are references: recorded,
projected, never RED. `instructions cbar` prints the newest view
(`cbar/<identity>.md`), regenerated from each record; the repository keeps no
copy. Both Molt backends are measured: the pinned LLVM SDK targets AArch64
and X86 on every host (HF-988), so LLVM cross-builds `x86_64-apple-darwin` as
Cranelift does (the `loop` cell: 10.0 instructions per iteration on LLVM, 20.0
on Cranelift). wasm32 is not measured.

**Compiler instructions.** The hourly edit of orders ETL also supplies
the actual filesystem request to the local Rust compiler. Count
`molt-backend --corpus` directly on that input. On macOS the shell's
retired instruction count misses its waited children. A control that
increased a child's count from 103 million to 1,176 million left the
shell near 25 million in both runs. The `compiler/frontend` axis covers
source admission through fragment verification. Its scope records the
local target and counter separately from the generated program's host.
It starts a new series when the edit, coverage, operation count or
diagnostics change. A partial fragment does not establish conformance.

**Compile latency (HF-222 F2).** A full hourly run also builds
`tests/benchmarks/bench_etl_orders.py` through `tools/dx_build_timer.py`
(native, dev profile, `MOLT_BACKEND_DAEMON=0` so the backend's work is inside
the waited tree) with a fresh application cache (`cold`), unchanged (`warm`)
and after a one-line body edit (`edit`). The axis is the build tree's CPU
seconds (`child_cpu_seconds`), 6 runs: run 1 is kept as `first` (it rebuilds
the host's shared stdlib objects when the tip changed them; 345 CPU s against
21 s for later cold runs on 2026-11-29) and runs 2-6 are the samples. A
compile axis is reported NEW until two records measured it; then its bound is
2 x the cross-record spread of medians (`compile_bounds`). Measured under host
load 22: cold 21.7, warm 0.25, edit 3.5 CPU s; the cells cost about 11 minutes
of wall time. Beside them, `compile_etl_orders_daemon/cranelift/{warm,edit}`
build through the backend daemon, the user's edit loop (HF-908); the daemon's
work is outside the waited tree, so these axes are wall seconds.

**Declared regressions.** A commit names an expected regression with a trailer
`Perf-Regression: <program>/<subject>/<phase> <reason>`. A regressed axis that
a suspect declares is DECLARED, not RED; a malformed trailer is listed in the
verdict.

**The farm driver.** The farm cell keeps its own identity (counter and target
differ) and is issued by hand while molt-gate is repaired (its WSL disk
refuses to attach, 2026-11-28):

```text
uv run --no-project python tools/venv_exec.py python tools/trunk_loop.py run \
  --host molt-gate --commit HEAD --cell performance.instructions --if-idle
```

**One run.** The cell (`[[scheduled_family]] instruction_signal`, executor
`farm`) runs `perf_scoreboard.py instructions run --tier hourly|nightly`. The
registry `workloads()` holds the empty witness and the 16 primitives hourly
(33 axes), and nightly the 62 core benchmarks plus the applications with an
execution recipe in `bench/corpus/registry.toml`. An hourly run must fit 10
minutes through trunk_loop's real path; on molt-gate the path costs 287 s and
a compiler change rebuilds the runtime crates in 229 s, so the full 79-program
set took 875 s cold and only the primitives fit (measured 2026-11-10, recorded
in the tool's tier comment). Each workload builds once
(release, native `release-output`), at most `compile_max_slots` at once
(`resource_pressure`, 8 slots of 2 GB), longest first by the base record's
seconds (`shard_partition.lpt_shards`), and runs 5 times per axis: primitives at
N=0 (startup) and N=K (per-op slope `(I(K)-I(0))/ops`), benchmarks whole.
Loop/control work stays in the slope; `reduce_ex` and `new_and_update` execute
K/10 operations and recursion K/100 depth-100 traversals. CPython 3.12.16
(`-I -S -B`) runs each external-reference workload once for output only.
A short launch can finish between RSS samples. Instruction evidence requires
closed descendants, both captured streams and a valid elapsed time. Guard limits
remain in force. A missing peak cannot qualify a memory measurement.
The channel-throughput and pointer-registry intrinsic workloads use their
declared exact output oracle. `compat.comparison.
compare_outputs` (exact stdout, stderr and exit) decides `OUTPUT_DIFFERS` after
successful reference admission and execution. A failed CPython reference run
records the workload's axes as `REFERENCE_FAILED` and the run continues; a guard
failure or an absent intrinsic oracle stops measurement; raw capture preserves line endings and
invalid UTF-8 through lossless decoding. The
measured program's exit, signal or timeout is rerun once and then
`RUN_FAILED`. A compile error or compiler crash is `BUILD_FAILED`; a build the
host stops (capacity refusal, timeout, memory limit, guard failure) and any
counter or toolchain failure stop the run, so a host fault is never RED.

**Records and the store.** The farm store is the one authority:
`storage_path(<checkout>, "benchmark-evidence") / "instructions"` on `molt-gate`.
`records/<commit>.<identity>.json` is written once. The run identity is the
SHA-256 of the instrument (`perf_instructions.INSTRUMENT`: this tool and the
`tools/` modules it imports to measure, plus the public build-request grammar,
configuration and deployment-default authorities it uses), the native target triple, the counter,
the selected profiles and the tier; an axis compares only under one admitted
workload identity (`bench_evidence`, `molt.benchmark-workload/2`). A second run
for the same (commit, identity) answers from the stored record.

The semantic reference uses the existing exact CPython instruction pin through
managed-only admission and `-I -S -B`, independently of the tool harness and the
wall-time suite's canonical guest default. Its launch and randomized-hash
protocol joins the instrument identity. Current instruction records also retain
the observed managed oracle; store writes, direct reads and identity listings
recompute the digest and reject absent or inconsistent reference evidence.
Historical records are not relabeled. Read-only status performs no interpreter
discovery or installation.

**Verdict.** The base is the nearest first-parent ancestor with a record of the
same identity, within 500 commits. Per axis, on Molt's median count, RED needs
a change beyond max(3 x the calibrated bound, 2 x the head's spread, 1%); the
bound comes from the first record that measured the axis (2 x its largest
deviation from the median, rounded up to 0.001). An axis the base measured and
the head could not (`BUILD_FAILED`, `RUN_FAILED`, `OUTPUT_DIFFERS`) is LOST, which
is RED. A `REFERENCE_FAILED` axis is a missing measurement, not a compiler fault: it
stays unmeasured, is not RED, names no suspect, and the summary counts it. A base
axis left `REFERENCE_FAILED` compares from the nearest older record in head's
window that measured it (base and creep), so a regression cannot hide behind a
failed oracle. Each compared row names its `base_commit`; a RED row's suspects
are the commits after that row's base commit. A head whose every Molt axis lost
only its CPython reference is `unarmed`, never `green`; a compiler failure still
counts as measured, so it is LOST and RED. The oracle runs before the subject, so a subject failing on the same
missing input is not charged with it. `verdict.json` (`molt.perf-verdict.v1`) is `green`, `red` or `unarmed`
(no base); a RED verdict names `suspects` and `revert_commands` as postsubmit
does. It also compares with the record nearest 7 days earlier (creep, reported,
not a status). The cell exits 0 whenever it wrote a verdict, so trunk_loop's
`FAILURE` means an infrastructure stop, never RED.

**Reader.** `perf_scoreboard.py instructions status` lists recent first-parent
commits of main with their stored signal verdict or collected farm verdict,
`INCONCLUSIVE` (a collected run without one) or `NOT_MEASURED` (no run). trunk_loop carries each command's
declared evidence in the cell's stage archive, so `collect` brings the record
and verdict to `<artifact root>/evidence/trunk-loop/<commit>/molt-gate/`.

**Imre comparison.** On an hourly or nightly instruction run, pass
`--imre /path/to/imre /path/to/libimre_runtime.a` to include the Imre native
compiler. Use the runtime archive for the counting target. The driver compiles
the same Python source with optimization level 3, gives each executable the same
iteration counts, and checks every sample against managed CPython. The record
includes compiler and runtime digests, compiler version, executable size, and
any build, execution or output failure. Imre axes are informational. The C
reference supplies the instructions-per-iteration denominator when a matched C body
exists. With this option the suite also counts CPython for eligible workloads
without C bodies. Molt-intrinsic workloads retain their declared semantic oracle.
The nightly tier includes separately timed stdlib workloads for ordered search,
heap replacement, deque operations, packed binary buffers, regular expressions,
checksums, hashing, Unicode normalization, calendar conversion, decimal rounding,
and binary-to-text codecs. Use `--tier nightly --programs stdlib_bisect
stdlib_struct_buffer bench_csv_parse` to select a subset. `--build-timeout` controls
compiler builds independently of the guest execution timeout.
A locally installed comparison toolchain is sufficient. For example:

```sh
uv run --no-project python tools/venv_exec.py python tools/perf_instructions.py measure \
  --programs exception_heavy loop --out-dir /path/to/new-results \
  --imre /path/to/imre /path/to/libimre_runtime.a
```

**Lane A/B.** `instructions measure --out-dir DIR [--programs ...] [--host
macmini]` counts without a store or a verdict and prints the C-bar view. `run --store DIR --programs ...` writes a partial
record to a scratch store only.

On macOS the counter is `/usr/bin/time -l`'s `ri_instructions`, including user
and kernel work ([Apple source](https://github.com/apple-oss-distributions/shell_cmds/blob/main/time/time.c)).
Linux uses `perf stat`'s `instructions:u`, backed by `perf_event_open`, when a
PMU and unprivileged access are declared by the host. Otherwise auto-selection
requires Callgrind and explicitly labels its `Ir` instruction-read model.
The counter is part of the run identity; hardware and model counts never mix.
See [Linux perf access controls](https://www.kernel.org/doc/html/latest/admin-guide/perf-security.html)
and [Callgrind's event format](https://valgrind.org/docs/manual/cl-format.html).
An unavailable selected counter refuses before compilation; measurement failure
never retries using another counter. `--counter` makes selection explicit.

## Scoreboard methodology

Schema v8 records the selected coordinate matrix before the first build and
keeps it through incremental checkpoints, rebuilds and compatible merges.
Coverage derives selected, attempted, parity-qualified, measured and
release-qualified counts from that plan and its actual observations; missing
coordinates remain `not_run`. Partial boards cannot be authoritative, and
complete boards cannot omit selected coordinates. Legacy boards retain their
original schema and cannot gain an invented plan or timing scope by rebuilding.

`perf_scoreboard.py --plan` resolves canonical metadata without acquisition,
oracle/Node probes or compilation. Its compact output is the agent entry point;
`--plan-format json` emits the complete machine-readable plan. This is selection
evidence only, not capability or performance qualification. The
[suite roadmap](../docs/design/foundation/69_benchmark_corpus_union_and_dynamic_calibration.md#benchmark-suite-delivery-roadmap)
owns the development sequence; the V1 ledger owns release status.

The typed `process_timing_scope` records a fresh process for every sample,
first invocation, repeated processes after discarded launches, uncontrolled
cache state, and an observational first-minus-repeat delta. Historic field
names `cold_*`, `warm_*` and `startup_tax_ms` remain, with unchanged arithmetic
and budget values. They establish neither cold-cache isolation, isolated startup
cost nor in-process steady state. Contention can bias either timed comparator;
stable classifications require quiescence in both directions.

Methodology v36 moves the instruction axis to `tools/perf_instructions.py`
(farm records against the nearest measured ancestor, CPython for output only,
no committed ratchet) and retires the board-vs-history chain (`perf_history`,
`perf_board`, `perf_regression`, the plane gate), which never armed (HF-222).
Methodology v22 to v35 recorded the primitive ratchet's history.

Methodology v17 classifies failed executions from their actual semantic guest
stderr instead of host diagnostics. Failed raw captures retain bounded diagnostic
text and byte identity through cleanup. Failure classifications can therefore
change; earlier reports retain their original class and are not upgraded from
host-warning text. This establishes no new accepted performance measurement.

Methodology v16 adds complete declared application inputs and invocation through
the existing benchmark producers. Workload v2 distinguishes a local Python
source closure from a sealed project: package/resources, data, configuration,
provenance and full semantic oracle bind to one source-package seal. Logical
entry identity stays independent of its physical execution root. References
use declared package roots and cwd, and guest parity includes complete stdout,
semantic stderr and every existing warmup/sample. Failed sealed references and
unresolved cleanup cannot produce affirmative performance evidence. Schema-v7
boards require this contract; earlier boards retain their original comparison
class and cannot be upgraded by relabelling or regenerating summaries.

Stock `bench_parse_msgpack` admits a compatible MessagePack wheel from
`uv.lock` for its selected CPython interpreter. Workload evidence carries the
wheel filename, size, digest, package seal and observed runtime closure.
Only the isolated CPython child receives that package root and requires its
native decoder. The compiler and guest retain their original source inputs.

Core workloads that exercise Molt-only intrinsics use their declared output
contract on every launch. Release admission requires stable, quiescent repeated
measurements and a matching output receipt. CPython speedups apply to workloads
with an admitted CPython reference.

`--set applications` is an explicit diagnostic selection, currently HTML5lib
and a modern SQLGlot/TPC-H variant. Catalog membership and successful CPython
oracle generation do not establish Molt execution, package conformance or
performance acceptance. These cells remain unqualified; the release authority
below remains the core native+LLVM gate. See the [application portfolio](../bench/corpus/README.md)
and [workload contract](../docs/design/foundation/64_perf_scoreboards_and_harness.md#admitted-benchmark-source-generations).

Methodology v15 includes closed callable provenance and generated import-call
argument/result contracts in workload admission and transformation analysis.
These can change qualification and selected compiled source, so earlier boards
retain their recorded comparison class. Historical measurements are not
relabelled by refreshing summaries or the content lock.

Methodology v12 removes the inactive frontend codec option from benchmark setup
and cache partitions. Batch request admission, pipe writes and response waiting
share one deadline through the existing compiler service. These can change cold
build measurements or failure verdicts; v11 boards retain their original
comparison class. This version change makes no performance-equivalence claim.
The [frontend and transport contract](../docs/design/foundation/66_compat_cpython_parity.md)
owns those boundaries.

Methodology v11 includes current WASM deployment admission and typed resolver/OS
error domains. The runner refuses incompatible manifests before loading modules
and preserves resolver-versus-OS failure outcomes. These change execution
verdicts, so v10 boards remain historical in their original comparison class.

Methodology v10 separates requested profile labels from the build producer's
observed compiler/runtime selections. Baseline and trend comparisons refuse
missing or different observations, including historical records labelled
`release-fast` from a logical `release` request. This changes comparison verdicts,
so v9 boards remain historical in their original methodology class. It does not
change the canonical scoreboard's declared lanes or prove loaded-byte admission.

Methodology v9 preserves the selected immutable Python image and bytecode policy
during conformance/benchmark setup. This can change measured build startup;
v8 boards remain historical and are not a comparable baseline.

Noncanonical benchmark provenance records `requested_profile` as a request
label. It does not infer a physical compiler or runtime profile. Each regular
benchmark cell retains the CLI producer's `build_observation.selected_profiles`
(backend, target, guest request, runtime Cargo profile and compiler Cargo profile).
Reports show missing historical observations as `unbound`; baseline comparisons
require matching observed coordinates and timing settings. Historical files are
not rewritten or upgraded from logical labels. Native logical `release` normally
selects `release-output`; the canonical scoreboard pins `release-fast` explicitly
through the shared release-lane authority. Publication observation still does
not prove loaded compiler/runtime bytes, and these records remain noncanonical.
The legacy `bench/harness.py` retains raw timings and status checks but does not
capture a build observation. It explicitly refuses baseline timing comparisons;
its request label cannot supply missing physical selection evidence.
Molt metrics in `bench_diff.py` and `bench_dashboard.py` reuse the shared
observation policy.
Standalone producers without a retained observation remain unbound, including
historical and current `bench_wasm.py` records. Their raw measurements remain
readable, but cannot authorize cross-run Molt timing comparisons. External-only
metrics in `bench_diff.py` retain their independent success/profile rules, but
require equal admitted source workloads, like every other cross-run metric.
Fresh `bench_individual.py` and `bench/harness.py` CPython records carry this
same source identity; their missing Molt build observations remain unbound.

The canonical scoreboard accepts `--emit-wasm-phases` to attribute WASM costs
after its ordinary cold/warm process measurements. For example, select
`--backend wasm --profile release-output --benchmark tests/benchmarks/bench_etl_orders.py
--emit-wasm-phases`. Each WASM cell's `wasm_phases` object records separate guarded
fresh Node processes, checked against the accepted guest stdout and stderr, with
the same artifact, admitted workload and selected Node host. Missing/malformed
probe evidence, failed processes and output differences are excluded from phase
statistics and retained as diagnostic failures. These processes never enter
acceptance timing samples, output-parity counts, speedups or verdicts.

The phase sample count follows `--samples`; it is independent of `--repeat`.
The Node preload probe reports asset preparation, engine compilation,
instantiation/ABI checks, host bootstrap, runtime entry/admission, guest entry,
execution return and host disposal. Linked
and split deployments expose their applicable phases; split runtime compilation
and instantiation share one interval. Runtime entry/admission includes runtime
lifecycle initialization and attaching execution custody, bounded by the real
execution ABI before its callback. Guest entry is the generated `molt_main`
call, including module initialization and the Python body; it does not isolate
the workload body from module setup. Execution return includes status checks
and release of execution custody. Diagnostic payload schema 2 records this
guest scope. Schema-1 receipts retain their original scope labels verbatim;
reading them does not upgrade their attribution or add missing entry phases.
These are warm-file fresh-process diagnostics, with no
filesystem-cache eviction or persistent-instance execution implied. The normal
WASM `warm_molt_s` remains a repeated fresh-process measurement including Node
launch, module creation, guest execution and host cleanup; it is not guest time.

Methodology v8 binds source and ancestry to original Git objects, ignoring
replacement refs and legacy grafts. Performance freshness resolves the current
`origin/main` rather than retaining a process-lifetime ref or ancestry verdict.
These checks follow [Git's replacement semantics](https://git-scm.com/docs/git-replace)
and apply to development/release evidence, with no work in emitted programs.
The null-device graft source is portable across Git hosts. Its specific deprecation advice is disabled through [Git’s per-process configuration protocol](https://git-scm.com/docs/git-config#Documentation/git-config.txt-GITCONFIGCOUNT), preserving inherited settings and all other diagnostics.
Historical boards retain their recorded methodology; this correction does not
authenticate missing compiler/runtime execution identities or full-matrix evidence.

Methodology v7 routes benchmark build targets through the compiler's admitted
target authority. Exact WASI and freestanding targets retain their distinct
deployment rules. This can change selected builds or admission outcomes, so v6
boards remain a separate comparison class.

Methodology v6 includes complete typed build requests, validation before compiler
service startup and lazy benchmark-service creation. The first batch build's
timing now includes that startup, and invalid requests retain build-admission failure classification.
These can move recorded build numbers or verdicts, so v5 boards remain historical.
Request transport and compiler option admission retain their compiler-source owners;
concrete compiler/runtime/deployment identities remain separately recorded.

Methodology v5 includes environment-name semantics and the complete typed
invocation-environment migration in its content lock. These can change sample
execution or selection and therefore start a new comparability class; existing
v4 boards remain historical. The v4 declaration of host-tool names and their
classifier remains in the lock. Both POSIX discovery and Windows classification include the
standalone WASM inspector when determining quiescence. This can change authority
decisions, so earlier methodology versions remain separate comparison classes.

The gate's `release-fast` label selects the public CLI's `--build-profile release`
while its shared profile selection explicitly pins the `release-fast` guest/runtime
and independently built `release` host compiler. Compiler lookup uses that host
coordinate and the platform's executable suffix. Measurement records selected
compiler content from build publication observations rather than relying on a
pre-build path probe. These observations prove selection and publication; they
are not loaded-daemon attestation. An authoritative receipt must bind the backend
that actually ran, including its profile, feature set and runtime identity, and
fail closed when that execution identity is absent. Profile declarations and
source-checkout measurements do not qualify the installed release matrix.

WASM scoreboard execution records one admitted Node plan per invocation in
schema-v7 board and cell `execution_host` facts. The path names the exact selected
executable; comparability uses engine kind, observed version, byte size and
SHA-256 rather than its installation path or basename. A different engine image
or version splits history and refuses merging. Missing historical observations
are unqualified; no legacy board is relabelled by rebuilding a summary.

This follows [pyperf's runtime metadata model](https://pyperf.readthedocs.io/en/latest/api.html#metadata),
which records executable, implementation and version. Molt adds canonical content
identity because a version string cannot distinguish locally rebuilt engines.
Admission hashes once and probes once for a WASM invocation, then reuses the typed
plan across cells. Native-only invocations do neither. Pre-build and surrounding
sample metadata fences detect observed replacement without repeated image reads:
POSIX uses `lstat`, Windows queries ChangeTime through a handle. Their cost is
constant per boundary and independent of image size; the initial read scales
with image bytes. No added work runs inside the guest, and ordinary Node consumers
retain their existing lightweight resolver. This is observed execution-host
identity, not loaded-byte attestation or installed-release qualification.

LLVM is required by E2 and the verified-subset policy. The production compiler
feature set includes LLVM through the admitted, pinned static SDK path. That
build policy is not a six-host execution or performance result. Installed
availability requires the compiler features/profile and exact physical runtime
cell; acceptance still requires the actual logical backend/profile products.
`config/release_acceptance_matrix.toml`, read by `molt.release_lanes`, owns those
lanes for runtime production, installed consumers and performance selection.
A native-only pass cannot replace LLVM evidence. The canonical command and
its acceptance requirements remain unchanged.

`tools/release_exit_gate.py` treats every `status: pass` criterion as a typed
receipt, not a generic file attachment. E1 must include a
`pact-witness-acceptance` receipt with a real `candidate_outputs.npz` path and a
`pact witness acceptance PASS` verdict. E2 must include a canonical
`cpython_floor_scoreboard` JSON artifact that is schema-valid, `authoritative:
true`, fresh under `DEFAULT_STALE_DAYS`, on `origin/main` ancestry, and has
`summary.gate_fails == false`. The receipt command must be the canonical
native+LLVM release-fast gate above (`--set core`, `--backend native`,
`--backend llvm`, `--samples 5`, `--warmup 2`, `--repeat 5`, `--classify`,
`--require-quiescent`, `--quiescence-wait-s 180`, and
`--quiescence-poll-s 15`) and the scoreboard itself must contain classified
release-fast cells for both native and LLVM across the full canonical core suite
(`bench_suites.BENCHMARKS`), with backend binary identity receipts for both
backends. E3 must include the exact source-bound verified-subset receipt closure
for every required CPython-version, OS, architecture, backend and guest-profile
coordinate. The policy requires LLVM, native and WASM with `dev` and `release`
guest profiles.
Each receipt binds the coordinate-specific test projection, raw/resolved/backend
outcomes, reference interpreter, host, toolchain, and CI execution identity.

The same release gate treats E4 `status: pass` as typed structural evidence, not
a generic JSON attachment. E4 must include the canonicalization contract JSON,
the structural-audit JSON, the degrade-to-slow gate report, and a fail-closed
gate receipt. The two metric artifacts are compared against their checked-in
baselines and fail closed on any regression; the poison receipt must contain the
`fail-closed gate: OK` verdict.

The development proof-supervisor bootstrap shares one repository-observer scope
across setup probes and one Cargo generation producer across direct and queued
consumers. A same-machine Windows development comparison observed unchanged
warm selection at 14.2–14.5 seconds before the closure (two samples), versus
5.4–6.0 seconds afterward (four unprofiled samples). Each selection reported
zero compiled and 41 fresh Cargo artifacts. Bounded source and local-dependency
edits with original mtimes rebuilt only owning local crates and dependents;
registry artifacts stayed fresh. These are development bootstrap observations,
not installed-user compile latency or E2 performance acceptance.

## Finding the limiter

Correctness and CPython conformance come first. Among conforming implementations,
compiled user-program execution performance is the primary optimization objective:
latency, throughput and the resource costs that determine them. Developer-loop
latency supports that objective by shortening implementation and diagnosis. Use
the existing build phase diagnostics
to attribute the current limiter, and compare the same unchanged
or edited workload before and after each load-bearing change. Use
`tools/dx_build_timer.py` for build-loop measurements and
`MOLT_CLI_PROFILE` for attribution; keep instrumented timings separate from
uninstrumented latency. The timer defaults to `--molt-measurement latency`, with
ordinary CLI flags and one explicit output; native requests remain eligible for
build-record cutoff. `--molt-measurement attribution` requests JSON, cache reports
and diagnostics, which disable that cutoff. Latency refuses inherited profiling
or diagnostics rather than silently measuring an instrumented path. Classify a
new failure before repeating an expensive proof.

Molt timer trials copy one source into an isolated project and use a fresh guest
cache, retaining configured compiler/runtime locations. They measure cold and
the first unchanged build; a warm label does not prove a record hit, particularly
under the fixed racy-window policy. `--molt-edited-source` adds an explicit source
pair's edit phase; the tool never rewrites arbitrary input as a synthetic edit.
Receipts retain mode, actual source bytes/digests, command, streams and exactly
the selected artifact's digest and byte size. Attribution observations stay
unavailable in latency mode, and neither mode proves guest execution correctness.
Historical instrumented receipts retain their original comparison class.

A bounded macOS arm64/CPython 3.12.15 observation of native `dev` builds of
`bench_calls.py`, in the same retained project/cache/output, found metadata-only
import-root probes reporting shared parent-directory contents. That false input
refused every record under unrelated scratch churn: three unchanged builds took
2.350–2.362 s. Reporting the exact positive lookup instead restores reuse.
Twenty subsequent ordinary CLI observations on the matched source have p50
281 ms and nearest-rank p95 290 ms; 19 explicitly report unchanged inputs.
Restoring that source immediately before the 2.599 s prime triggered the fixed
two-second racy-window refusal. The first observation therefore rebuilt in
2.327 s and remains in those statistics. A real function-body edit rebuilt in
2.541 s, the next unchanged build took 2.334 s after the same racy refusal,
and the following cutoff took 283 ms. Original and edited executables match the
same interpreter's output. These are bounded compiler-latency observations,
not a runtime speedup, cross-platform qualification, E2 acceptance, or proof of
the 100 ms no-change and one-second edit targets. HF-250 remains open.

Consumed-source records now remove the next redundant compile after that exact
body edit. Scoped read receipts bind actual immutable source bytes to each
recording, and checksum rows verify them on every replay, including equal-token
and aged inputs. Weak custody/audit reads and namespace generations retain the
conservative racy policy. The generated backend IR namespace is projected through
its producer's single root authority, while explicit source facts inside it stay
inputs. On the same retained native-dev workload, the immediate post-edit
unchanged build is 321 ms instead of 2.334 s; all 20 unchanged observations hit,
with p50 314 ms, nearest-rank p95 333 ms and maximum 341 ms. This has a measured
cost: the earlier steady p50 was 281 ms, and the body compile is 2.978 s against
the prior 2.541 s. The compiler-source prime costs 6.378 s separately. The binary
matches CPython and its previous size/digest. This proves avoided repeated work;
it does not prove faster edited compilation. No cross-platform/WASM result or
world-class budget is claimed, and HF-250 stays open.

The native build-identity ownership proof uses the existing `dev-fast` host
compiler profile, also admitted by the developer daemon proofs, instead of
creating a separate `release-fast` compiler generation. Guest `--profile dev`,
all nine AOT builds in three concurrent groups, shared artifact/cache placement,
CPython comparisons and daemon-custody assertions remain unchanged. Each build
checks its resolved compiler and guest profile in the public CLI's
`observed_toolchain`; this is a producer selection, not loaded-daemon attestation.
This follows [Cargo's profile tradeoff](https://doc.rust-lang.org/cargo/reference/profiles.html):
reuse the development profile for this ownership contract, retaining separate
shipping qualification. A macOS arm64/CPython 3.12.15 isolated baseline takes
88.39 s, including 51.05 s preparing `release-fast`. Initial `dev-fast`
preparation still costs 49.66 s. Once prepared, the unchanged nine-build proof
takes 15.88 s with no Cargo build; all nine emitted programs match CPython and
their guards close. Those are different artifact states, not a cold-versus-warm
speedup claim. Cold preparation, other hosts and whole-gate budgets remain open.

The shared `regalloc2` move planner uses one maintained source for native
Cranelift and the Wasmtime host (pin and invariants:
[`MOLT_PATCHES.md`](../vendor/rust/regalloc2/MOLT_PATCHES.md)). A captured
212,627-byte WASM workload exposed 1,664,708,150 incoming-parameter comparisons
and 40,826,978,304 usable-capacity units at nonempty source-map clears. A
range-local monotone cursor reduced the comparisons to 18,967,661; typed vreg
stamps remove per-vreg clears. An instrumented allocator replay changed from
17.67 to 15.04 seconds with identical ordered allocations, offsets, edits,
spill-slot counts and debug locations.

One subsequent uninstrumented macOS arm64 `dev-fast` host precompile/serialize
pair took 28.24 seconds before and 26.67 seconds after. Both produced the same
36,371,064-byte serialized module (SHA-256
`b325859c3d4e1f987ec91df04a51f7942b7986300cefdf9272ce26c71a52f345`).
Direct-child rusage peaks were 3.374 and 3.372 GiB respectively; this does not
establish a material memory reduction.
This is one captured-workload component pair, not a repeated-sample, public CLI,
installed compiler or cross-platform latency qualification. The complete symbolic
checker on the large input exceeded its 90-second diagnostic budget; exact
output differential and focused independent unit oracles are the executed claims.
The source cache initializes lazily and uses bounded `O(blocks)` storage; sparse
large graphs can use more storage than the old sparse map. Stable managed slots
retain the dependency build across lanes. Keep cold dependency rebuild cost,
compiler execution latency and ordinary edit-to-test latency separate.

Repository audit tests now share one streaming import-policy observation and
leave full-tree subprocess acceptance to the existing mandatory source-policy
gate. The copied-default scan-record oracle uses a real isolated inventory,
including Python and shell findings, exact cold/warm equality and a rejected
source mutation. One serial macOS arm64 comparison reduced the selected test
bundle from 21.05 to 8.58 seconds guarded wall time. The restructured bundle
retains all three import policies and adds missing-position controls; full-source
acceptance executes separately in the mandatory gate. This is one test-cost
comparison, not a whole-integration, compiler-latency or cross-platform result.
The per-file snippet index removes repeated source-prefix extraction; its
initial same-node macro comparison alone established no material improvement.

A measured allocator landing spent 277.31 seconds in changed-package Clippy
selection and execution; the Python cohorts already overlapped that work. The
old root-manifest/local-patch rule selected all ten declared Clippy cells. The
shared locked dependency projection now selects five unchanged cells for that
same change, omitting unrelated runtime and WASI checks that consumed over 100
seconds in the recorded run. This is verified selection reduction, not a measured
new end-to-end gate speedup. No Cargo feature sets are merged and no additional
Cargo writers contend for the shared target. Both base and current dependency
closures participate; unknown identities retain full coverage. This follows
[Cargo's locked package graph](https://doc.rust-lang.org/cargo/reference/resolver.html)
and the [rustc incremental model](https://rustc-dev-guide.rust-lang.org/queries/incremental-compilation-in-detail.html):
make dependencies explicit and avoid work whose inputs cannot have changed.

That selector landing also exposed a 759-test development-driver cohort taking
149.39 seconds: changing the leaf selector selected lane-claim, checkout and
landing simulations. The proof plan now assigns selector and source-closure
leaves their own test owners. The selector cohort contains its 49 owning tests;
shared authorities still select the union of consumer tests. The source-closure
producer now explicitly selects its own oracles, named backend-cache and compiler
identity consumers, and the selector consumer, closing missing producer triggers. Test-only source-closure edits no longer
compile zlib, while provider edits keep both compiled gates and source oracles.
These are verified obligation changes, not an end-to-end latency comparison.

Managed Python images now publish under the schema-v9 `cpython-source-only.v2`
policy. Their ordinary bytecode read namespace is physical and empty, and every
child disables bytecode writes before startup. The retired three-variant eager
cache producer and its derivation memo are gone. Publication and admission still
verify dependency inputs, source contents, executable images and the empty
namespace's final membership fence. Borrowed Python environments retain their
ordinary cache validation. The [image contract](../docs/ops/INTEGRATION.md)
owns these boundaries; timing the removed eager builder does not measure the
current image policy.

The retired schema-v7 Python image publisher derived three ordinary bytecode variants per
source. One publication action retained trusted derivation hashes for its fresh
receiver capture, eliminating duplicate compilation while preserving full input
and output reads. It also retained CPython-derived destinations and created each
parent directory once. Two alternating before/after pairs on macOS arm64 over
3,383 real sources and 10,149 byte-identical caches measured publication plus
fresh source/cache inventory and verification at median 16.28 seconds before and
10.19 seconds after (37% lower). Median process peak memory rose from 155.3 to
156.4 MiB; source/code buffers remained bounded to one module and the action table
scaled with cache variants. This component excludes full environment/runtime
inventory, dependency installation and process startup; it does not measure the
entire dev loop. Cold publication also removed one child and JSON round trip.
These historical schema-v7 measurements do not qualify the current source-only policy.

Automatic checkout retention uses the existing detached supervisor and immutable
controller source, retaining source and interpreter use through terminal
publication. A recent daily stamp costs one observation and a small immutable
epoch value, with no process or inventory. Due status and attempt identity come
from that same observation. Due dispatch reuses the controller's existing source
publisher without fetching or installing dependencies; discovery and deletion
continue under the existing daily and per-root locks after command return.

One source command previously spent 46.73 seconds after its 11.26-second guard
in synchronous daily collection. A controlled macOS arm64 fixture now returns
while its collector is independently blocked, removes the originating lane, then
executes actual eligible-root reclamation and retains both GC and pressure logs.
Dispatch with a new source projection took 4.95 seconds; reuse from the surviving
pinned controller took 0.47 seconds in that fixture. A separate source-only
publication of 2,095 files / 37.54 MB took 1.43 seconds. These are component
observations, not paired whole-compiler latency measurements. Background I/O
remains, failed startup can still wait for custody closure, and environment
admission is a separate cost. The [retention contract](../docs/design/foundation/56_dx_buildspeed_tooling.md#26-checkout-state-retention-hf-313)
owns policy, startup and failure boundaries.

WASM policy separates typed build intent, target placement, effective captured
Cargo incrementality and shared publication. The ordinary nonincremental default
is retained: one controlled `dev-fast`, micro-runtime WASM source edit took
32.31 seconds without incrementality versus 34.14 seconds with it (Cargo compile
17.98 versus 21.17 seconds), with retained incremental state verified. Both paths
used isolated targets and suppressed shared publication, so this is a component
comparison, not ordinary default-loop or cross-platform qualification. Explicit
iteration controls remain available; only bound nonincremental products may
publish to the shared cache. [Cargo profiles](https://doc.rust-lang.org/cargo/reference/profiles.html#incremental)
own effective settings after canonical Cargo environment normalization.

Local filtered pytest cohorts now carry their own typed prerequisite selection.
On the retained 39-command assembly-policy aperture, all commands and collection
requests remain identical; only the 34-test Python GPU frontend selector loses
its inherited Rust/Cargo requirements. That session occupied 6.05 seconds in the
previous Cargo chain and can now overlap the real writer. This is a verified
classification and dependency reduction, not a new end-to-end timing comparison.
Unfiltered consumers that build native fixtures keep their prerequisites, and
writer serialization, pytest-session limits and memory envelopes are unchanged.

Explicit unfiltered cohorts use `all = true` with nonempty targets in the same
`pytest_select` authority as filtered cohorts. A complete-file consumer that
executes Cargo keeps its Cargo prerequisite even when its surrounding CI rule
requires only Python. The leaf and shared-input rules name the same cohort, so
the existing command identity deduplicates their combined selection. Ordinary
`pytest = []` still means no work; an empty explicit cohort is invalid.

Test fixture edits select their owning consumer without requalifying unrelated
producers. WASM single-compile fixtures retain their runtime/Cargo owner;
native-link benchmark fixtures retain the complete benchmark test file. Native
transfer leaves select transfer, Nightly bundle and Nightly preparation tests.
Changes to shared frontend, extension, CI and transfer authorities still select
their consumer union. This follows [LLVM's individual regression tests](https://llvm.org/docs/TestingGuide.html#unit-and-regression-tests)
and [Cargo's package and target selection](https://doc.rust-lang.org/cargo/commands/cargo-check.html):
the dependency boundary determines the work. Selection reduction alone does not
establish an end-to-end latency improvement.

Integration source fences obtain HEAD and cleanliness in one fresh porcelain-v2
status observation. Closed one-reference symbolic-ref queries and tree reads use
the existing metadata path, preserving managed-state leases and keeping mutations,
pager launches and recorded-output executions guarded. Two alternating before/after
pairs of the real queue-bisection test on macOS arm64 kept all 42 source fences and
five gate executions while reducing Git commands from 334 to 292. Median test-call
time was 10.43 seconds before and 9.41 seconds after; process wall time was 14.03
and 12.31 seconds. These two-sample medians are observations of one local workflow,
not full compiler-loop, cross-platform or release performance qualification.
A separate warmed metadata replay over 20 branch/tree reads measured median 0.659
seconds before and 0.236 seconds after, with exact known outputs in both paths.
Freshness and source mutation refusal remain part of correctness; command-count
reduction does not authorize a cached HEAD or worktree verdict.

`tools/opt_explorer.py` explains a number before anyone optimizes it. It never
publishes a performance result.

- `anatomy prog.py` builds `prog.py` with symbols and reports, for every
  compiled function and every natural loop, the instruction count, the branches
  and the calls by callee. Supply LLVM objdump and an admitted native facts
  scanner, or select a diagnostic backend with `--native-facts-scanner PATH`.
  The [call view](../docs/design/optimization_evidence_registry.md#linked-call-identity)
  requires a thin linked ARM64 or x86-64 Mach-O or ELF image. Only an
  adjacent definition within one block can establish an ARM64 register
  target. `observed` spans can include alignment. `symbol` spans cover a
  declared extent. Both count static sites.
- `profile prog.py --callers SYMBOL` samples one run with macOS
  `/usr/bin/sample` and splits self time into cost buckets: compiled code,
  runtime entry, reference counting, allocation, attribute access, call
  dispatch, exceptions, other runtime and system libraries. It lists the
  hottest symbols, demangled, and the direct callers of a symbol.

`tools/sample_profile.py` is the one parser of `sample` reports; the scoreboard
and the explorer both read through it. A claimed optimization names its limiter
from these outputs, then shows the change in the canonical gate above.

The [generated-code quality protocol](../docs/spec/areas/perf/0008-benchmarking.md#4-generated-code-quality)
uses these same measurements for application-first attribution, independent
effect checks and offline search. Its first application is the admitted SQLGlot
workload. Keep search and diagnostic observations in their existing non-canonical
lanes until the measured product meets the required acceptance scope.

## v1.0 Acceptance Scope

The existing core gate is necessary, not sufficient, for v1.0. A native/LLVM
core pass does not certify WASM, ecosystem workloads, frontend/build latency,
memory, temporary disk usage, or binary size. Missing target coverage and stale
measurements remain release gaps; they are not implicit passes. The current
startup budget has null ceilings, and the cold-start table leaves the shipped
`release-output` runtime unseeded and has no WASM cell. Existing native/LLVM
baseline ceilings still apply; the missing numeric product budgets must be
declared and measured through this authority.

The scoreboard executes linked WASM through its compiler-declared deployment
manifest and the public Node runner, without ambient engine flags or warning
suppression. Its optional guest-stderr capture retains exact guest bytes and
keeps Node diagnostics separately in the cell log. Each WASI instance owns its
capture descriptor until guest close/renumber or host teardown; ordinary runs
allocate no capture. Child launch-to-exit timing excludes guard cleanup, but
includes fresh-engine startup, compilation and instantiation. Warm samples are
filesystem/host-warmed process invocations. Historical measurements with forced
engine settings or combined stderr retain their original scope. The methodology
version separates the new measurement boundary from those earlier boards.

The shared run observation derives semantic stderr and its diagnostic tail from
the same guest capture; host warnings remain separate. Failed runs retain bounded
semantic text in the existing failure payload and cell log before scratch cleanup.
When original byte captures are available, one immutable SHA-256/byte-length pair
identifies each complete failed capture independently of the truncated text.
Empty bytes are known; unavailable or already normalized text has no original-byte
identity. A digest identifies available captured bytes; completion and descendant
closure remain separate guard requirements. Parity-only failures do not acquire
byte identity from a different run.
This is diagnostic evidence, not authenticated release admission. It adds one
linear hash per known failed stream, no stream hashing on successful samples, and
one decode per stream. It retains no extra binary or unbounded output archive.
Historical host-warning-only reports do not establish the guest error text.

Component diagnostics must retain their pipeline scope. Shared exceptional
cleanup factoring reduced a preserved module-metadata entry from 52,161 to
1,425 post-insertion TIR operations. The entry has 741 source operations and
1,232 signature-only siblings. Three serial samples per production compiler,
on the same host with the same native input and archive-callable binding, gave
guarded median compile times of 82.359 s before and 31.532 s after. Maximum
sampled compiler RSS fell from 2,208,509,952 to 97,107,968 bytes; the native object
fell from 3,695,361 to 128,893 bytes. CLIF output was disabled for timing.

These are development component measurements, not the public full-module
pipeline, installed-user latency, linked artifact size or E2 acceptance.
The cleanup compiler checkpoint's public native and linked-WASM ownership
stdout matches the independent CPython 3.12 oracle with Python absent from PATH.
Native stderr matches; the public Node WASI host warning is preserved separately
in the WASM assessment. The subsequent production SSA verifier repair uses
shared executable program-point dominance, also used by DropInsertion's split
continuation remapper. Focused correctness checks and public native/linked-WASM
stdout replay pass on this integrated change. Native stderr matches; the public
Node host warning is retained and independent WASM guest-stderr attribution
remains open. No performance gain is claimed for the verifier/remapper repair.
Native immutable-value transport now uses shared definition/execution facts and
the actual emitted values; mutable joins and stack/frame/resume custody retain
explicit transport. Liveness and transport share canonical name IDs with sparse
per-operation sets. A separate CLIF diagnostic reduced explicit block
parameters from 154,957 to 8 across the same 1,396 blocks. Three alternating quiet samples per retained
production compiler, on the same input and archive-callable binding, measured
28.390 s before and 28.890 s after. Maximum sampled compiler RSS was
96,759,808 and 96,473,088 bytes respectively; both produced the same
128,893-byte native object, byte for byte. These results establish the
representation reduction, not a compile-latency, executable-size or material
memory improvement. Focused liveness and native codegen checks pass, along with
public native/linked-WASM stdout replay of the transport implementation against
CPython 3.12 with
Python absent from guest PATH. Native guest stderr matches the oracle;
independent WASM guest-stderr attribution and the wider declared matrix remain
open.
These remain development component results, with CLIF output disabled for
comparison timings. Public-build cold/warm/edit measurements must include actual
module discovery, lowering, linking, delivered bytes and memory.

WASM dispatch planning projects the final executable graph rather than admitting
every physical block as an ordinary dynamic target. A paired macOS arm64 component
diagnostic compiled the same retained 2,365-operation locale dictionary function
through the production mandatory TIR/WASM pipeline. Its emitted table narrowed
from 5,898 to 1,179 targets; the other 72,724 decoded instructions and all 8,499
ordered runtime calls were identical. The dispatcher loop and forward scopes
remained because final ownership cleanup introduced backward transfers.

Single compile-only observations with the same retained Wasmtime host and default
engine policy measured translation at 93.293 s before and 8.292 s after. The
baseline exceeded the unchanged 180 s bound before codegen completed; the changed
module completed in 113.276 s, including 103.693 s for the function's compilation,
with 4.965 GiB peak sampled/direct-child RSS. The timeout is censored, not a finite
whole-compile speedup. These are unlinked component observations with diagnostic
logging, not linked-module execution, installed-user latency, quiescent medians
or full-module/release acceptance.

Replacing per-literal WASM anchor locals with one invocation-owned scratch region
further reduced this same component from 4,488 to 3,546 locals and from 246,843 to
228,793 bytes. Its 944 anchors occupy 7,552 checked bytes. The other 91 function
bodies, all non-code sections, constructor inputs and the 1,179-target dispatch
table remain identical. With the same retained host, cache-disabled engine policy,
diagnostic logging and 180 s bound, single compile-only observations measured
113.276 s before and 28.575 s after: function translation fell from 8.292 to
4.625 s and compilation from 103.693 to 22.627 s. Peak sampled/direct-child RSS
fell from 4.965 to 3.396 GiB; serialized native artifacts shrank from 41,569,600
to 36,371,200 bytes. The earlier receipt does not retain exhaustive ambient
environment or numeric guard limits, so these are development observations rather
than a fully controlled benchmark or canonical performance score.

This accepts a compile-latency/runtime-allocation trade: a literal-bearing
invocation or poll performs one resource-accounted allocation/free pair, uses
8 bytes per anchor plus allocator overhead and linear initialization/cleanup
traffic, and can fail resource admission. A function without anchors allocates
nothing for this storage. A historical one-anchor, two-million-call Node
diagnostic measured literal process-wall medians of 5.340 and 5.447 s. Every sample
started a fresh process, and the after-sample spread exceeded the estimated
control-adjusted signal; it establishes neither isolated allocator latency nor a
current runtime regression percentage. Cold/steady runtime, retained memory,
concurrency, linked-module execution and the wider release matrix remain
unqualified. Ownership and failure cleanup follow
`docs/spec/areas/compiler/0190_LOWERING_RULES.md`.

Direct literal constructor operands remove the remaining per-output raw pointer
and length staging from both WASM emitters. On the same component this reduces
declared locals from 3,546 to 1,190 and module bytes from 228,793 to 212,627,
without another runtime allocation or call. Existing Wasmtime pass telemetry
identified register allocation as the remaining dominant cost: 20.008 s of
22.253 s of function compilation before the deletion. The corresponding single
instrumented observations took 28.001 s before and 30.197 s after, with register
allocation at 22.002 s afterward. This establishes a smaller representation and
removal of staging, not a compile-latency improvement. Further work must target
the measured limiter and whole edit-to-result latency.

Build-Python capture now binds inventory rows within the shared stable-file
transaction and batches capture and final verification. An isolated Windows
CPython 3.12 capture diagnostic reduced scheduled futures from 5,382 to 169 and
`lstat` calls from 24,961 to 19,491. These are profiled operation counts, not an
end-to-end latency claim. The representative public native and linked-WASM
ExceptionGroup executions match the CPython oracle with Python absent from the
guest PATH. Warm source-checkout timing samples had materially different host
load before and after the change and establish no compile-latency improvement.
Comparable cold/warm/edit and installed-user measurements remain required.

Build diagnostics use one terminal snapshot after artifact finalization and
publication, including cache-hit link admission and requested artifact analysis.
Their `build_preamble_to_terminal_result` interval excludes interpreter startup,
compiler identity enrichment and diagnostic serialization/publication; the outer
process measurement remains the compile-latency authority. Sequential phases may
be summed; overlapping attribution aggregates must not be summed. A reporting
failure preserves the primary build failure, or returns nonzero after a successful
artifact publication while retaining that artifact. This instrumentation change
does not establish a product speedup.

The shared native object/archive cache decoder now uses native Unicode scanning
and reuses lexical validation within each payload. A Windows CPython 3.12
development diagnostic of the same 4,781-member cached archive measured
1.141 s before and 0.178 s after (median of five samples after two warmups).
Every decoded member table round-tripped to the original payload; sampled
process-tree RSS increased from 148,635,648 to 150,257,664 bytes. This measures
cache decoding, excluding JSON I/O and artifact/toolchain custody. The public
native and linked-WASM ExceptionGroup authority executions still match the
independent CPython oracle, with empty guest/runner stderr and Python absent
from guest PATH. These observations establish a component improvement, not a
whole-build, installed-user, generated-program, or release-performance claim.

Runtime source/tooling admission now uses one live tree index per resolver and
bounded file batches across native, shared/relocatable WASM and standalone WASM
ABI builds. On identical copied source/tooling bytes (1,195 files), a Windows
CPython 3.12 component diagnostic reduced scheduled futures from 2,390 to 96.
Sequential samples under host load observed median capture time of 0.888 s
before and 0.763 s after (five samples after two warmups), with identical source
and publication summaries. These are development component observations,
excluding Python/toolchain capture, archives, lowering and linking. They do not
establish quiescent or installed-user compile latency. Fresh post-build and
final-link observations retain membership and byte-change detection; no tree
index is reused across those boundaries.

Direct dictionary snapshot materialization shares the canonical list backing
authority and avoids the temporary view used by the view-to-list path. Seven
alternating correctness-checked component samples on Windows x86_64, using the
same `dev-fast` runtime test executable and 32 repetitions per sample, observed:

| Entries / operation | View-to-list median | Direct median |
| --- | ---: | ---: |
| 64 keys | 10.597 us | 4.425 us |
| 64 values | 10.709 us | 4.456 us |
| 64 items | 246.463 us | 196.078 us |
| 4096 keys | 64.456 us | 42.809 us |
| 4096 values | 66.316 us | 43.034 us |
| 4096 items | 15,040.913 us | 12,097.359 us |

Separate allocation diagnostics observed one fewer runtime object per direct
snapshot: keys/values allocate one instead of two, and items allocate `N + 1`
instead of `N + 2`. Timing disabled profiling; allocation diagnostics enabled
it. These are paired implementation paths on one source, not historical
before/after builds. Quiescence was not established, and the object counters
exclude native buffers and process memory. They establish neither whole-program
nor installed-user nor release performance. The fixture is
`c_api::tests::dictionary_snapshot_materialization_components`.

Relocatable WASM runtime metadata admission now performs one `wasm-ld -r`
preflight on the custodied immutable input; the pipeline consumes that same
admitted input without repeating the preflight. Five alternating serial pairs
on a 60,578,040-byte development runtime with LLVM 22.1.8 measured median
component time of 1.801794 s for two invocations and 0.899768 s for one,
eliminating 0.902026 s. Input, linker and output content identities were equal.
This measures the removed admission work, excludes the rest of linking and
compilation, and establishes no installed-user or whole-build speedup.

Source-build Python admission retains the observed interpreter for one build
operation, checks fresh startup selection at the next boundary, and closes
through the existing guarded-command custody. Five alternating Windows
component pairs measured 6.022947 s for two complete captures versus 5.602407 s
for retained admission, fresh selection, verification and closure: 0.420540 s
removed. The semantic identity was equal. This excludes guest compilation and
does not establish public-build, installed-user or cross-platform latency.
Installed distributions use shipped runtime cells and bypass build-Python and
Cargo preparation; their admission cost needs separate measurement.

Installed runtime admission now carries captured generations through callable
binding, layout, hydration and final-link custody, with lazy member facts and
one WASM acceptance report. Five serial Windows CPython 3.12 component samples
on identical frozen development artifacts measured native admission medians
of 1.300023 s before and 0.726186 s after, and WASM admission medians of
0.959667 s before and 0.788988 s after. Semantic outputs matched. Maximum
process-tree job commit fell from 176,267,264 to 136,699,904 bytes. Instrumented
reads fell from 803,451,895 to 404,583,523 bytes and from 25,259 to 12,701 calls;
these counters exclude mmap page traffic and metadata syscalls. The WASM
component covers pair read, binding and split layout; it does not cover the
complete non-split export/structural admission path. These are development
component measurements, not public CLI latency, installed qualification,
generated-program speedups or release performance. The full public-build and
installed-user comparisons remain required.

Each claimed workload and target needs reproducible correctness-checked
measurements, explicit resource/latency budgets, and input-size scaling. Extend
the existing scoreboard and typed release receipts when a dimension is missing;
do not create a second performance authority. Profile outliers and resolve
known budget violations or pathological scaling before release. Aggregate
speedups cannot cancel a failing workload, target, or resource budget.

For v1.0, every individual canonical benchmark at every required target,
backend, profile, and reference-CPython version coordinate must statistically
demonstrate a speedup greater than 1.0 against matched CPython. A point estimate
or aggregate is insufficient: noisy or inconclusive measurements and unmeasured
coordinates remain acceptance blockers. Keep the declared workload and target
coverage intact; do not remove benchmarks, narrow the verified subset, or count
skips as wins. Report runtime, build latency, startup, and memory separately.

The semantic acceptance matrix retains CPython 3.12, 3.13, 3.14, and 3.15 across the
declared verified subset. Asyncio, threading, multiprocessing, stdlib, and
advertised third-party package coverage require coordinate-bound correctness
evidence before their performance results can establish release acceptance.


A retained Windows native attribute workload measured 46.485 s before and
43.031 s after the integrated class-storage changes (median, seven fresh-process
samples after two warmups per artifact). Every sample matched its independent
CPython 3.12 output with empty stderr and Python absent from guest PATH. Both
artifacts used the development guest/runtime profile and the same workload;
compilation is excluded. The 7.4% wall-time reduction is a development comparison
of integrated source checkpoints, not attribution to one change, current-source
qualification, a release-profile result, or E2 acceptance.

Megafunctions are structural review triggers: isolate semantic responsibilities
and ownership, remove repeated analysis, and measure compiler and generated-code
costs. Splitting lines into wrappers is not acceptance; neither is faster
compilation that changes observable semantics, duplicates authority, or moves
the cost into runtime memory or code size.

## Non-Canonical Lanes

`tools/bench.py` and `bench/harness.py` still measure useful development
signals, but their JSON outputs are not the perf contract. They must stamp a
top-level `provenance` object from `tools/perf_authority.py` with:

- `authoritative: false`
- `source: "non-canonical"`
- `lane`: the emitting tool path
- `requested_profile`: the request label, never an inferred physical profile
- `canonical_gate`: the full `tools/perf_scoreboard.py --set core --backend native --backend llvm --profile release-fast --samples 5 --warmup 2 --repeat 5 --classify --require-quiescent --quiescence-wait-s 180 --quiescence-poll-s 15` command

These lanes are for debugging, triage, and local comparison. Do not cite them as
release performance evidence.

## Ratio Rule

All non-canonical lanes must compute speedup through
`perf_authority.safe_speedup(cpython_time, molt_time)`.

`safe_speedup` returns `None` whenever either timing is missing, non-finite, or
non-positive. A build failure, daemon crash, runaway, or missing `molt_time`
must render as `n/a`, never as a finite regression or win.

The direction is fixed:

```text
speedup = cpython_time / molt_time
```

Values greater than `1.0` mean Molt is faster. The inverse field
`molt_cpython_ratio` must remain `molt_time / cpython_time`.

## Freshness Rule

Historical markdown snapshots are routing context, not current evidence. A perf
document whose recorded `git_rev` is not on `origin/main`, or whose generated
timestamp is stale relative to `perf_authority.DEFAULT_STALE_DAYS`, must be
treated as non-authoritative and point readers back to the canonical gate.

Checked-in root `bench/scoreboard/*.json` CPython-floor boards are current
evidence only when they are schema-valid, generated at the current `origin/main`
tip, `authoritative: true`, fresh, and `summary.gate_fails == false`. Any older,
red, non-authoritative, or schema-legacy board must carry the structured
`perf_authority` stale metadata; then it is only a historical fixture and cannot
serve as E2 proof.

See also:

- `docs/perf/SCOREBOARD.md`
- `docs/design/foundation/64_perf_scoreboards_and_harness.md`
- `docs/agent/CODEGEN_RUNTIME_OPT_CATALOG.md` — the codegen + runtime hot-path lever
  catalog (Agner-grounded), tagged LANDED/OPEN + determinism-safety. This authority
  covers build-time + publication; that one covers the emitted-code / runtime surface
  (loops, dependency chains, int/float division, NaN-box bit-tricks, SIMD, memory
  layout). Opt-matrix rung selection should read both.

## Witness Iteration Build Profile (2026-07-11)

Its attestation failed the Variant-II audit below and was withdrawn (HF-188); the
measurements here are dated history, not a citable perf claim.
The measured aperture is the real `pact-witness-acceptance` build through the
current runtime frontier. The acceptance run currently fails after codegen in
WASM import stripping, so replay is not measurable in this revision; build-path
numbers remain valid and queue-custodied.

| Rank | Phase | Cold / miss path | Warm incremental path | Inherent floor | Ranked waste |
|---:|---|---:|---:|---:|---:|
| 1 | Frontend graph + analysis + lowering | 390-604s across same-machine diagnostics; 0-24% lowering hits | 467.6s avoidable before this landing; unique output path changed all contexts | Reuse unchanged 145 module lowerings; lower only changed modules | 467.6s eliminated (61.3% wall, 2.59x) |
| 2 | Backend prepare/codegen | 198-410s, including first population of thousands of functions | 295.0s total build to the current import-strip frontier; only 12 uncached TIR functions in the steady sample | Rebuild the changed runtime/compiler cone and changed functions | Next target: function/object cache misses plus import-strip frontier |
| 3 | Runtime wasm cargo compile | 23.9-265.5s historical; 124.7s recent cold sample | Target/shared reuse is fingerprint-controlled; final patched sample did not rebuild runtime | One changed runtime crate compile | Audit configured vs effective runtime-wasm hydrate hit rate |
| 4 | Runtime reloc link | 3.831193s median warm isolated relink for the 69.5MB runtime; target-staticlib reuse previously linked before cache lookup | 1.287784s exact-cache hydrate median after cache-first ordering | One relink on a true cache miss | 2.543410s eliminated (66.39%, 2.975x) |
| 5 | Seal / validate | Isolated NumPy 2.5.1 seal validation was 1.441451s median across five fresh processes; 1.182s cumulative was repeated relocation-root discovery across 132 objects | 0.869927s median after one resolver precomputes manifest relocation roots once | Hash each source once; discover relocation roots once per manifest | 0.571524s eliminated (39.65%, 1.657x) |
| 6 | Replay / parity | Not reached: current frontier is WASM import stripping | Not reached | One replay | Outside this build-time landing |

Root cause: the synthetic `_molt_native_runtime_python_imports.py` entry lived
under each queue run's unique output directory but was named against source roots.
That turned `tmp/pact_witness_acceptance_queue/runs/<run>/build/...` into seven
namespace pseudo-modules. Because `known_modules` is a lowering-context input,
every run invalidated the whole module set: `O(M)` relowering for output-path
churn. The synthetic artifact root is now the first module-naming root, so the
entry keeps its stable logical module name and output-directory churn invalidates
zero contexts. The regression test uses an acceptance-shaped nested output path
and rejects any `tmp.acceptance` module admission.

## WASM Publication Strip (2026-07-11)

Its attestation failed the Variant-II audit below and was withdrawn (HF-188); the
measurements here are dated history, not a citable perf claim.
This aperture removes publication-only custom sections without touching code or
data reachability. Final artifacts run the export-contract rewrite first, then
the canonical strip, then link validation.

| Artifact contract | Before | After | Removed | Reduction |
|---|---:|---:|---:|---:|
| app final (`output.wasm`) | 34,442,899 B | 25,819,855 B | 8,623,044 B | 25.0358% |
| deploy runtime final (`molt_runtime.wasm`) | 41,915,494 B | 18,812,380 B | 23,103,114 B | 55.1183% |
| relink runtime cache input (`molt_runtime_reloc.wasm`) | 78,546,783 B | 42,089,702 B | 36,457,081 B | 46.4145% |

The reloc-runtime decision is structural: relink consumers read the `linking`
symbol table and code/data/element relocation sections, but not DWARF, debug
relocations, or the `name` section. Those debug families are stripped before
cache publication while the real relink authority remains intact. The live
`C:/Molt` inventory contained 81 content-addressed reloc runtimes totaling
4.442 GiB; applying the measured ratio projects 2.380 GiB retained and 2.062
GiB reclaimed.

The former dual-profile smell is closed by making one source-attested pair
pointer the live contract for shared and reloc runtime publication. The atomic
pointer binds the full source/config/toolchain identity to two immutable,
content-named members. Fixed filenames are derived consumer projections, never
validation authority; cache hydration validates and copies only the immutable
members and rechecks their staged hashes before advancing the destination
pointer.

Task #22 retains the code/data optimization frontier. Its measured map is
20,032,474 B code, 5,275,490 B data, 416,470 B exports, and 52,230 B elements.
This landing intentionally does not tree-shake those sections.

### WASM startup metadata scan

`tools/opt_matrix_r1_wasm_metadata_attestation.json` records the A12-citable
release differential for the Node pre-instantiation metadata path. A single
`parseWasmMetadata` section walk now produces both import descriptors and
export function signatures; the superseded second full-module walk is deleted
from `run_wasm.js`. Seven serial fresh-process samples on a 9,720,086 B
final-form release runtime improved the median from 36.3275 ms to 22.6561 ms
(1.6034x), with metadata parity and a 77,664,256 B maximum RSS ceiling.

### Exact runtime-WASM shared-cache hydrate

`tools/opt_matrix_r2_runtime_wasm_hydrate_attestation.json` records the
A12-citable release differential for an exact-identity shared runtime cache hit.
The cache source retains full structural/export validation before hydration;
the superseded second validation of the byte-identical atomic-copy destination
is deleted. Seven serial alternating samples on a real 45,871,431 B release
runtime improved the median from 1,111.2847 ms to 554.2158 ms (2.0051x), with
byte identity, corrupt-source rejection, copy-failure rejection, and a
144,908,288 B maximum RSS ceiling.

### Linked WASM metadata materialization

`tools/opt_matrix_r5_linked_metadata_attestation.json` records the A12-citable
release differential for linked Node startup. Linked execution needs import
descriptors but does not consume app export function signatures, so
`parseWasmMetadata` now skips the function and export payloads in linked mode
while direct-link and auto-split mode retain the full shared parser contract.
Seven serial alternating samples on the 9,720,086 B release runtime improved
the median from 10.6805 ms to 3.0449 ms (3.5077x), preserved all 90 function
imports, skipped 4,409 unused linked exports, and stayed below a 65,130,496 B
maximum RSS ceiling.

### Native multi-byte reverse search

`tools/opt_matrix_r4_bytes_rfind_attestation.json` records the A12-citable
release differential for repeated multi-byte `bytes.rfind` calls. The shared
bytes/string/bytearray reverse-search primitive now uses `memmem::rfind`
directly; the superseded forward `find_iter` enumeration that visited every
match only to retain the last index is deleted. Three serial release samples
on 200 searches of a 10,000,000-byte overlapping haystack improved the median
from 5,062 ms to 266 ms (19.0301x), preserved exact output semantics, and
reduced observed peak RSS from 64 MiB to 40 MiB.

## Variant-II Landing Acceptance

`tools/powerplay_acceptance.py` is the acceptance authority for perf landings.
A citable landing requires a positive serial differential on the real authority,
a release profile, at least three samples, held-bench never-regress evidence,
and a recorded memory-ceiling run. An attestation is checked in only when it
passes this audit. Five July 2026 attestations (perf goals r3, r4, r5, the
witness iteration and the WASM publication strip) failed it on dev-profile,
proxy or single-run evidence and were withdrawn (HF-188). The four
`tools/opt_matrix_r*_attestation.json` records pass it.

### OPT-MATRIX-R7 WASM release memory floor

- Aperture: host RSS for the real 9,720,086 B release runtime, separated into Node/V8 baseline, artifact plus metadata residency, exact imported linear memory, and module compilation.
- Profile: seven serial fresh processes measured medians of 38,072,320 B baseline, 61,435,904 B artifact/metadata, 61,882,368 B artifact plus the exact 48-page memory, and 73,060,352 B compiled module RSS.
- Linear-memory fact: both Node and browser hosts allocate from the parsed WASM import minimum. The 48 pages reserve 3,145,728 virtual bytes but add only 446,464 B committed RSS over the identical artifact/metadata phase.
- Verdict: DOCUMENTED-BLOCKED. No Molt-owned committed linear-memory allocation clears the 1 MiB or 10% admission threshold. The measurable RSS is artifact and V8-code driven, so its structural removal belongs to Task #22/Binaryen tree shaking rather than a fake initial-page reduction.
- Unblock contract: remeasure after the reserved `wasmld-toolchain` authority lands, or identify one removable committed allocation above the admission floor; browser-specific claims require Chromium process-tree RSS on the real release artifact.
- Evidence: `tools/opt_matrix_r7_wasm_memory_profile.json` and `tools/opt_matrix_r7_wasm_memory_blocker.json`.

### Backlog gain per validation cost

The ranking helper reads this intentionally small table; it does not create a
second backlog system. Gain and cost are relative planning estimates.

| Item | Expected gain | Validation cost |
| runtime-wasm cache authority | 8 | 2 |
| witness lowering-context stability | 10 | 4 |
| seal relocation-root reuse | 4 | 2 |

## Linux sealed release replay provider

`tools/release/consumer_replay.py` owns one post-uninstall native/WASM replay
contract. Its Linux provider is `SealedRootTransport` in `tools/cross_run.py`:
a system-manager-owned import and ephemeral execution root, using the existing
Linux proof supervisor for actual guest executable identity and complete process
receipts. It does not provision Docker, a new VM, a scheduler, or an end-user
dependency. Generic Docker cross-platform smoke transport is a separate producer.

The initial reviewed provider source coordinate is systemd `259.5-0ubuntu3.4` on native
Linux aarch64 or x86_64. The installed Ubuntu security package includes the
fixes in [USN-8626-1](https://ubuntu.com/security/notices/USN-8626-1)
(published 2026-08-10); no package install or seven-day age exception is needed
for that recorded coordinate. Package versions are provenance, not a permanent
single-patch admission gate. Every invocation must supply the required effective
API properties; unsupported settings fail without retry or fallback. Recheck the
runner before dispatch. A VM name does not establish its ISA. The host kernel,
system manager and root-owned control tools form the trusted execution base.
Recorded tool hashes identify selected files, not the manager's loaded image;
they must never be projected as compiler/runtime used-byte admission. macOS
remains ineligible for this Linux execution-root contract.

The orchestrator validates the exact sealed tar and sends its captured bytes
through a write/grow/shrink/seal-locked memfd. The manager opens that descriptor
while its owner keeps it alive; a constrained, bounded tar service imports into
a fresh root-owned runtime directory. Exact payload inventory, archive binding,
root ownership and permissions are checked before execution. Each guest service
uses `RootEphemeral=yes`, a read-only root, private PID/user/network/IPC/mount
namespaces, no capabilities, no-new-privileges, and bounded noexec tmpfs scratch.
No host root or host executable bind is admitted. Guest stdin is null; only the
owned stdout/stderr capture descriptors cross the manager boundary.

This follows systemd's maintained [execution sandbox contract](https://www.freedesktop.org/software/systemd/man/259/systemd.exec.html)
and [transient service interface](https://www.freedesktop.org/software/systemd/man/259/systemd-run.html).
The [v259.5 executor](https://github.com/systemd/systemd/blob/v259.5/src/core/exec-invoke.c)
implements the ephemeral directory snapshot with a copy fallback on ext4.
The [service lifecycle](https://github.com/systemd/systemd/blob/v259.5/src/core/service.c)
implements `ExitType=cgroup`: main-process exit alone is insufficient. No custom
namespace, capability-drop or privileged Python helper replaces these owners.

The receiver requires the retained typed D-Bus Unit and Service observations,
including empty properties; omitted fields do not mean default isolation. It
checks the exact supervisor argv, transient invocation, resource configuration,
terminal cgroup-owned state, successful blocking stop job, and invocation-bound
retirement. The existing supervisor receipt verifier independently checks actual
guest image bytes, policy, stdout and complete process closure. An uncertain
creation/stop retains the imported source and nonce-bound intent for recovery;
a failed lookup is never proof that a delayed creation cannot arrive.

Cold cost is bounded archive capture plus one import, one snapshot and two
inventory passes per guest, selected-tool hashes, and manager control queries.
Archive input is capped at 1 GiB. Import has 2 GiB memory, no swap, one CPU and
16 tasks; guest services have 1 GiB memory, no swap, one CPU and 64 tasks.
Scratch totals 96 MiB and captured streams are bounded to 16 MiB each. Existing
cross-run guards own control clients and captures. These are development proof
costs; emitted programs receive no added work. Actual latency and peak memory
remain a real-run measurement obligation.

A successful Python protocol fixture is not kernel isolation, native/WASM product
success, performance admission, or authenticated H0. Acceptance still requires
an explicitly authorized real Linux run of the exact provider postimage, existing
supervisor generation and installed native/WASM subjects, followed by retained
receipt replay and independent archive/identity/omission rejection. This provider
prerequisite does not close the missing consumed compiler/runtime identity
producer or H0 signing producer, change thresholds, or shrink the release matrix.

The same provider has a typed compilation projection with explicit memory,
workspace and runtime budgets. It gives compiler scratch a writable noexec `/work`; imported
compiler, frontend, toolchain and installed runtime inputs remain read-only.
The compilation projection leaves captured `/tmp` installation paths read-only
instead of masking them with replay's disposable `/tmp` mount; `TMPDIR` points
to `/work/tmp`.
Preparation and import are shared across the declared cells of one installed
frontend coordinate. Each invocation has a fresh workspace and independent
supervisor policy, journal and output export. Replay retains its original fixed
limits. Compilation stdout carries the release ZIP export and is bounded by its
workspace budget and the existing ZIP32 archive limit; stderr retains the 16 MiB
supervisor transport bound. Both streams are checked again after pipe completion.

Raw linker reproducers and the final-link publication receipt are checked before
compiler/runtime content can be joined to actual supervisor-observed images.
The controller and cell configuration are themselves reconstructed from source;
sealing an arbitrary controller cannot authorize a caller-written summary.
These source mechanisms do not remove the current performance and full-release
refusals: installed caller coverage, measurement/artifact binding, real kernel
execution and authenticated H0 still require their owning producers and receivers.

Native admission capture also retains the C driver dependency report. Its
header paths are preparation selections, not consumed-byte claims. The canonical
Make parser retains lexical and resolved coordinates: installed roots copy the
selected contents at the lexical header names, while existing extension/Cython
content closures continue to deduplicate resolved files. Selected driver bytes
must already belong to the admitted toolchain root and join the native journal.
CRT objects and link libraries are copied from the LLD reproducer buffers. The
fresh supervised build still supplies the actual link-consumption evidence.

The shared `bench_evidence.METRIC_POLICIES` declaration binds each Molt metric's
success gates and native/WASM lane. Comparison admits the observed target
through the compiler's target authority; an identical wrong-lane observation
does not qualify, and a mixed native/WASM metric cell cannot share one build
observation. A new Molt metric requires a declared policy. Exact native triples
and all admitted WASM/WASI intents preserve their target distinctions; no
runtime profile is inferred from a metric name or target.

The current methodology governs the shared comparison policy and each comparison
verdict owner (`bench_reporting`, `bench_diff`, `bench_dashboard`,
`perf_instructions` and the legacy harness), including the target-admission
dependencies. They are not unlocked report-formatting mechanics. The canonical
bump must run after final formatting, and historical versions remain separate.

Scoreboard workload facts use the [admitted source-generation contract](../docs/design/foundation/64_perf_scoreboards_and_harness.md#admitted-benchmark-source-generations). The full release matrix retains each canonical benchmark's entry digest from its existing source-authority capture as `benchmark_sha256`; a measured workload must name that exact entry and digest. Cross-cell consistency does not substitute for this matrix binding. This is source-record consistency, not loaded-byte attestation.


Regular native and WASM benchmark JSON producers carry the same admitted local
Python-source workload record as the scoreboard. Their source generations stay
held through measurement and close before the atomic result replacement. Shared
baseline, diff, dashboard and trend comparisons require equal valid workloads,
including comparisons of external-runtime-only metrics; matching names or
profiles cannot substitute for source identity. Historical records and separate
legacy harness formats without that contract remain displayable but cannot be
compared under this policy. This does not attest loaded bytes or undeclared data,
and does not upgrade noncanonical benchmark provenance or missing build-profile
observations. Source checks run outside each measured child interval and still
have controller/descriptor/IO costs that must be measured separately.

The legacy harness keeps its status-only baseline decision on its existing
`results[suite][name]` records. Source-bound flat `benchmarks` keys serve metric
readers; they do not replace or re-key that status coordinate. Thus old harness
status evidence remains useful without assigning it a workload identity or
qualifying its unbound Molt timing observations.



Input collections are validated before matching benchmark keys, so a renamed
historical basename cannot disappear from an acceptance gate as an empty match.
Baseline and threshold gates refuse zero actual comparable measurement pairs;
ordinary added/removed reports remain available without a performance verdict.
Current producers consume their admitted Molt/run argument lists. WASM and the
individual runner reject nonempty guest run arguments, which their current APIs
do not execute; the legacy harness additionally checks its actual Molt command
tail against the admitted list before either runtime starts. These refusals do
not add a new argument parser or silently change the executed program.

`opt_explorer` cost buckets are callable-name hints for inspection, not proof of
allocation, runtime admission or the cause of a slowdown. The tool demangles all
sampled symbols in one batch before attribution, independently of the displayed
top-symbol limit. Generic arguments and signature types describe an
instantiation, so their names do not select a cost bucket. In particular,
`LocalKey<Vec<FrameEntry>>::with` is TLS work, and `Vec<FrameEntry>::len` is not an
allocation. Unreadable or unbalanced callable names remain explicitly unresolved;
the raw sampled symbols and call tree remain available for attribution. Replaying
a retained report qualifies this analysis change without rerunning its workload
or upgrading the original measurement's source/image, quiescence or profile
qualification. Rust's [v0 symbol contract](https://doc.rust-lang.org/rustc/symbol-mangling/v0.html)
distinguishes the entity path from generic parameters; demangled presentation is
not a stable source or ABI identity.
