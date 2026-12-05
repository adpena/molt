# Benchmarking & Performance Gates

Molt is performance-obsessed. Every major change must be validated against our benchmark suite.

## Version Policy
Benchmarks target **Python 3.12+** semantics, including 3.15. Record
version-dependent behavior against the declared target. The wall-time reference
follows the canonical guest release; the harness interpreter is independent.

## Runtime CPU Kernel Fast-Path Matrix

The hot Python-object tensor kernels in `runtime/molt-gpu-runtime/src/` must not
have silent performance coverage gaps. Current contract:

| Target | Fast path | Scope | Verification |
| --- | --- | --- | --- |
| `aarch64` native | NEON direct-store helpers plus scalar unaligned asm loads/stores | `linear_rows_f32`, `linear_split_last_dim_f32`, `linear_squared_relu_gate_interleaved_f32` | `cargo test -p molt-gpu-runtime --no-default-features --features cpu-backend --lib tensor_runtime::tests::` plus native workload sample |
| `x86_64` native | SSE unaligned 4-lane helpers | `linear_rows_f32`, `linear_split_last_dim_f32`, `linear_squared_relu_gate_interleaved_f32` | `cargo check -p molt-gpu-runtime --target x86_64-unknown-linux-gnu --no-default-features --features cpu-backend,webgpu-backend` or the relevant host target |
| `wasm32` with `simd128` | `wasm32` SIMD128 unaligned 4-lane helpers | `linear_rows_f32`, `linear_split_last_dim_f32`, `linear_squared_relu_gate_interleaved_f32` | `cargo check -p molt-gpu-runtime --target wasm32-unknown-unknown --no-default-features --features wasm-device` with the SIMD-enabled target config used by the lane |
| Other targets | Scalar fallback only | Same semantics, lower throughput | Explicitly treat as a perf gap until a target-specific fast path lands |

Rules:
- Do not assume a fast path is active unless the target/feature lane above is
  actually compiled and verified.
- When adding a new target-specific kernel lane, update this matrix in the same
  change.
- If a benchmark or profile result comes from a scalar fallback lane, say so
  explicitly in the artifact note rather than implying parity with optimized
  native targets.

The instruction suite compares Molt, CPython and Imre on shared core and stdlib
workloads. Cells with an equivalent C program also report the native reference. See the [Imre comparison instructions](../tools/PERF_AUTHORITY.md).

Use `tools/perf_scoreboard.py instructions native-abi --help` for source-built C extension, callback, embedding and outbound ctypes benchmarks. The [native boundary fixtures](../bench/native_abi/README.md) describe the calls, reference programs and failure controls.

## Split Runtime Contract

For `--target wasm --split-runtime`, the packaging contract is:
- `output.wasm` is the raw rewritten app module emitted before split packaging.
- `app.wasm` must be smaller than `output.wasm`; it is expected to go through
  split-app deforestation (`_post_link_optimize`) plus the canonical wasm-opt
  policy when enabled. Optimizer failure is a build failure, not a cached
  baseline result.
- `molt_runtime.wasm` must be tree-shaken against the canonical shared-runtime
  export surface, not the app import subset, so the CDN-cached runtime stays
  byte-identical across apps. Per-app shrinkage belongs in `app.wasm`.
- Runtime structural cleanup is content-addressed by the runtime and canonical
  export contract. Cargo/LLVM runtime generation owns current shared-runtime
  body optimization; app linking never re-runs Binaryen over that
  app-independent full export graph. Any future Binaryen runtime policy belongs
  in runtime-generation custody.
- If any of those assumptions stop holding, treat it as a real regression in
  the split-runtime pipeline rather than “normal wasm variance”.

Split-runtime pytest selectors that read generated worker/VFS artifacts are
not necessarily cheap static tests: `split_build_a` performs a real
`molt build --target wasm --split-runtime` fixture. On 2026-07-07,
`tests/test_wasm_split_runtime.py::TestWorkerJsContent::test_worker_imports_split_vfs_adapter`
plus `test_worker_exposes_vfs_host_imports` took 334.30s and skipped, producing
no runtime acceptance evidence. Treat these selectors as build-backed proof:
run them through `tools/proof_queue.py` with the wasm/browser contention family
when they are needed, and prefer direct source/static checks only when the test
does not instantiate the split build fixture.

## Running Benchmarks

Start with the existing scoreboard's metadata-only plan:

```bash
uv run --no-project python tools/venv_exec.py python tools/perf_scoreboard.py --plan
```

The default compact view lists the derived inventory, selected dimensions and
benchmark keys once. Add `--plan-format json` for the complete coordinate plan.
`--set`, `--benchmark`, `--backend`, `--profile` and `--shard` select the same
snapshot used by measurement. Planning performs no package acquisition, oracle
or Node probe, directory creation or build; it refuses inventory drift instead
of silently activating discovered files. The
[suite roadmap](design/foundation/69_benchmark_corpus_union_and_dynamic_calibration.md#benchmark-suite-delivery-roadmap)
gives the dependency order and closure criteria.

Current-schema boards retain `planned_cells` and `run_state`. Their derived
`coverage` separates selected, attempted, parity-qualified, measured and
release-qualified cells; `not_run` names every selected coordinate without an
observation. An initial partial checkpoint precedes the first build. Rebuilding
or merging preserves the declared scope; it cannot upgrade an old board to
current evidence. Catalog intentions, primary runnable suites, application
recipes and friend-runner lanes retain distinct denominators.

Inspect a retained current-schema board without starting a workload:

```bash
uv run --no-project python tools/venv_exec.py python tools/perf_scoreboard.py --signals /path/to/board.json
```

The default is a ranked eight-item evidence inbox with omitted counts. Use
`--signals-format json` for typed machine records, `--signal-limit N` to bound
output and `--expected-source SHA` to require the recorded source. Items carry
coordinates, confidence, evidence/log pointers and next diagnostic actions.
Correctness mismatches, build/runtime diagnostic leads, qualified performance
losses, measurement problems and missing coverage remain distinct. The header
names the retained snapshot and methodology; it does not verify current main.
The snapshot carries `run_state`. For partial checkpoints, every action first
requires inspecting the existing run owner or confirming closure before
scheduling; a partial file alone proves neither liveness nor abandonment.
Historical schemas are refused rather than upgraded. See the
[signal contract](design/foundation/69_benchmark_corpus_union_and_dynamic_calibration.md#optimization-and-correctness-signals)
for admission thresholds and the optimization/correctness response loop.

Every ordinary timing sample starts a fresh process. Legacy `cold_*` fields
mean first invocation, `warm_*` means repeated processes after discarded
launches, and `startup_tax_ms` is the observational first-minus-repeat delta.
Cache state is uncontrolled. These observations do not isolate startup or
measure in-process steady state. Stable wins and losses require quiescence;
attribution fields remain hypotheses requiring independent profiles.

Build and guest-execution limits are separate: `--build-timeout SECONDS`
bounds each benchmark or hot-only profiling build request. Cleanup can finish
after the request deadline. Failure elapsed time is sampled where the failure
is observed: it can include lower-level cleanup but excludes later restart or
owner cleanup. It is not a strict wall-clock limit for the whole command.
`--timeout SECONDS` bounds normal
measurement guests; hot-only sizing and sampler attachment use their own
internal limits. The canonical build default comes from
`bench.DEFAULT_BATCH_BUILD_TIMEOUT_S` (600 seconds). An explicit build budget is
a diagnostic option, recorded in ordinary scoreboard producer argv and the
hot-only per-cell build budget, and refused by release
admission. Timeouts, guard violations and infrastructure failures return their
first failure without an automatic rebuild; protocol-desynchronization recovery
retains its existing bounded retry. Do not treat `--no-gate` exit zero as a
successful cell: inspect its verdict, output parity, coverage and signals.

Shared `bench.prepare_molt_binary` build requests use the public CLI's configuration resolver for both
direct and persistent compilation. The admitted workload's `source_cwd` owns
the project root; otherwise an explicit captured `MOLT_PROJECT_ROOT` is preserved
(including generated instruction workloads), then the benchmark checkout is the
default. The harness binds that absolute root into the request environment and
child cwd, including persistent-server startup; relative entry paths use the same root. An external `--benchmark`
entry alone does not select another project's configuration. Sealed application
recipes therefore retain their declared stdlib profile, modules, library paths
and capability configuration. Public flag/environment/project precedence applies;
the harness explicitly owns target, build profile, cache, trust and linking.
Recipe flags remain limited to the existing Python-version, type-hint, backend,
stdlib-profile and capability options. Configured primary/link/IR output redirects
or alternate emit modes fail request admission before either compiler path starts.
Malformed configuration values or table shapes become retained request failures.
Configuration must remain stable between controller admission and the direct
CLI's own read; sealed workload custody enforces this for applications. Other
compiler validation still occurs at its owning boundary. This changes the
methodology class; old application observations are not corrected in place.

Primary benchmark CPython references use the existing physical interpreter
resolver's exact managed-only policy. The default is the canonical guest release;
the development interpreter remains independent. Scoreboard `--cpython` accepts
an exact release or managed executable; a minor selects its canonical guest pin.
An explicit executable retains its observed patch. Discovery refuses missing
managed releases, virtual environments and host ABI mismatches, with no system
fallback, environment sync or download. A missing install names the exact
`uv python install RELEASE` prerequisite. Provision before measuring.

The physical command uses `-I -S -B`: no ambient import path, user/global site
startup or bytecode writes. Local and sealed dependencies use only admitted
explicit roots, with unchanged cwd, arguments, native extension checks and golden
output. Inherited `PYTHON*` and macOS `__PYVENV_LAUNCHER__` are removed.
[`-I` ignores `PYTHONHASHSEED`](https://docs.python.org/3/using/cmdline.html#cmdoption-I);
hashing is randomized, and repeated exact output parity must remain stable.
The instruction comparator retains its separate exact release pin and uses this
same launch protocol. Optional PyPy and dependency-managed friend suites retain
their own declared protocols; they do not acquire CPython qualification.

Schema 9 boards require the managed lookup, exact requested/observed release,
physical command, launch policy, host ABI and matching guest minor. Removing all
modern host fields cannot downgrade validation. Rebuild/merge preserve recorded
identity without rediscovery. CPython-dependent diagnostic metrics also require
successful reference sampling and per-entry oracle evidence; missing or old
protocols remain unqualified. Instruction records bind their protocol and verify
their identity digest on every store path. These are measurement prerequisites;
quiet current-source timing and installed performance acceptance remain owned by
the [V1 ledger](agent/V1_HANDOFF_FINDINGS.md).

Automatic baseline lookup selects the newest completed snapshot with the same
admitted oracle, executable bytes and loaded runtime closure. Explicit baselines
receive the same check before regression or dimensional-win claims. Cross-file
native/WASM ratios also require the same admitted workload, including source,
arguments and seals. Independent times remain visible when a join is refused.
Startup headlines require successful complete sample sets, not positive partial
statistics. The audit runner shares one workload hold and exact output parity
across its reference and guest samples. The individual runner emits only the
canonical `molt_speedup`; the retired `speedup` alias cannot enter numeric diffs.

Automatic and explicit baseline consumers require a valid, completed snapshot;
a diagnostic merge of partial inputs remains partial even after every selected
coordinate has an observation. Its filename does not establish closure. Default
`--no-gate --allow-nonauthoritative` merge outputs use `.diagnostic.json` so they
preserve an ordinary board at the same revision; explicit `--out` names are
caller-owned destinations.

For declared real-application inputs and honest qualification limits, use the
[application portfolio](../bench/corpus/README.md#declared-application-diagnostics).
`--set applications` on the existing scoreboard and `--applications` on sibling
runners select the same sealed package/data/oracle recipes. These diagnostics
are distinct from the release core. Intentional eval/exec policy failures remain
visible without a score; unimplemented behavior inside the verified subset stays
a correctness obligation. Full semantic output and guest stderr must qualify
before runtime measurements are accepted.


Maintainer and agent benchmark/profiling runs should use the canonical selected
environment: `uv run --no-project python tools/venv_exec.py python ...`.
Harness internals must reuse `sys.executable` for nested Molt builds and helper
tools instead of launching another `uv run`; otherwise a warm benchmark loop can
still pay project-env setup and extra launcher/process churn.

The citable release performance authority is the canonical scoreboard, not the
developer harness:

```bash
uv run --no-project python tools/venv_exec.py python tools/perf_scoreboard.py \
  --set core --backend native --backend llvm --profile release-fast \
  --samples 5 --warmup 2 --repeat 5 --classify --require-quiescent
```

Run it on a quiet host for release measurement; no workflow runs it. Main's
head is watched in instructions retired by `tools/perf_instructions.py` on the
farm (`tools/PERF_AUTHORITY.md`). Use `tools/bench.py` for
native triage and `tools/bench_wasm.py` for WASM triage; their JSON and Markdown
outputs are non-canonical evidence and must not be cited as PR/release
performance authority.

WASM triage measures one admitted build attempt. A deadline, lock failure, or
invalid manifest-bound output is a recorded failure; the harness does not retry
with weaker optimization settings, switch build-state directories to bypass
locks, or replace failed output before reporting it. Diagnose the retained
failure evidence before starting another explicitly configured measurement.

`tools/bench_suites.py` is also the complete local benchmark inventory: every
`tests/benchmarks/bench_*.py` file belongs to exactly one primary runnable suite
or to the typed `EXCLUDED_BENCHMARKS` table with a category and reason. The smoke
tuple is only a subset alias of the core suite. Diagnostic/profile-epoch and
external-driver scripts are not silently treated as outer-wall-time benchmarks.

For each runnable scoreboard cell, exact stdout, user stderr, and exit status
are compared through `tools.compat.comparison` across the cold observation,
all existing warmup runs, and all timed warm samples. Runtime profiler/leak
modes are disabled for this user-output boundary. The board stores only hashes,
stability axes, and the first mismatch sample identity. Missing or failed
evidence is `RUN_ERROR`; a
faster wrong or unstable output can never be GREEN. Historical schema-v3/v4 boards
remain historical and cannot be rebuilt or merged into the current schema
without remeasurement.
A WASM scoreboard invocation admits one Node executable before benchmark builds:
its exact resolved path, version, byte size and SHA-256 accompany the board and
every WASM cell as `execution_host`. Cells reuse that plan; native-only boards
perform no Node selection, probe or hashing and emit a null execution host.
Direct `measure_cell` callers admit the same plan before building when they have
not supplied one. A missing or replaced image refuses measurement; selection
never silently changes between cells. History and merge compare version and
content, independent of installation path or executable basename. Missing legacy
engine facts remain unqualified. These are host observations, not proof of the
bytes loaded by the operating system; release admission holds still apply.

Scoreboard measurements consume the shared guard's typed process result directly.
Guest output cannot supply elapsed time, RSS, exit classification or closure
metadata. The optional WASM capture binds the original regular file before
truncation and after descendant closure, preserving exact guest bytes separately
from retained Node diagnostics. The typed guard result owns measurement.
Compare sealed outputs on the first successful child with complete captured
streams and closed descendants, including when RSS sampling misses the child.
The scoreboard still requires an attributable peak for each resource-qualified
sample, and the guard enforces its limits throughout execution.
To exercise single-module linking, add `--linked` (requires `wasm-ld` and
`wasm-tools`).
Use `tools/bench_individual.py` for focused native micro-benchmark slices. It
reuses the backend daemon by default so build timings represent the normal
warm developer path; pass `--isolate-daemon` only when explicitly measuring
cold daemon startup or investigating daemon crash isolation. Isolated cleanup is
scoped to the current `MOLT_SESSION_ID` or explicit backend socket, preserves
foreign-session daemons, and records daemon custody events in
`<lane scratch>/bench/daemon_custody.jsonl` (`molt.dx.scratch_root`).
`tools/bench.py` and `tools/bench_wasm.py` also prune backend daemons only
through `src/molt/backend_daemon_custody.py` after canonicalizing their session
environment, so concurrent benchmark agents keep their own warm daemon/cache
state instead of matching loose sockets or PIDs.
Both runners reuse Molt build caches by default. Pass
`--no-molt-build-cache` only for an intentional cold/no-cache rebuild study; it
is not the default throughput mode.
For performance parity work, prefer linked WASM artifacts (`tools/bench_wasm.py --linked`)
and use the linked runner path by default.
If you build standalone WASM artifacts for perf validation, use
`uv run --no-project python tools/venv_exec.py python -B -m molt.cli build --target wasm --require-linked`
to ensure only linked output is produced.
Use `tools/bench_wasm.py --require-linked` to fail fast when linking is unavailable.
For targeted wasm failure triage, use benchmark filtering plus control-runner checks:

```bash
uv run --no-project python tools/venv_exec.py python -B tools/bench_wasm.py \
  --bench bench_async_await \
  --bench bench_channel_throughput \
  --runner node \
  --control-runner wasmtime \
  --node-max-old-space-mb 8192 \
  --samples 1 \
  --warmup 0 \
  --require-linked
```

This emits `molt_wasm_failure_*` fields and `molt_wasm_control_*` fields per
failed benchmark in JSON outputs for quick node-vs-wasmtime classification.
It also records wasm import-surface metrics per benchmark
(`molt_wasm_import_count`, `molt_wasm_function_import_count`,
`molt_wasm_function_imports_per_kb`) to track call-surface density over time.

## Compiled GPU Kernel Backend Lanes

Compiled `@gpu.kernel` now has three distinct execution states:

- default compiled lane: runtime-owned sequential launch semantics
- explicit native Metal lane: real backend execution on macOS
- wasm lanes: correct compiled launch semantics, but still not real GPU backend dispatch

Native Metal is opt-in and must be enabled at both build time and run time:

```bash
MOLT_RUNTIME_GPU_METAL=1 \
MOLT_GPU_BACKEND=metal \
MOLT_TRACE_GPU_BACKEND=1 \
molt run --profile dev path/to/kernel_smoke.py
```

Current acceptance proof:
- [tests/test_gpu_kernel_compiled.py](../tests/test_gpu_kernel_compiled.py)
  - compiled native kernel correctness
  - compiled native kernel with explicit Metal backend
- [tests/test_wasm_split_runtime.py](../tests/test_wasm_split_runtime.py)
  - compiled split-runtime wasm kernel correctness

Rule:
- If `MOLT_GPU_BACKEND=metal` is requested and the runtime was not built with
  `MOLT_RUNTIME_GPU_METAL=1`, that is a real configuration error and must
  raise. Do not silently fall back to the sequential launcher.

Native WebGPU is also opt-in:

```bash
MOLT_RUNTIME_GPU_WEBGPU=1 \
MOLT_GPU_BACKEND=webgpu \
MOLT_TRACE_GPU_BACKEND=1 \
molt run --profile dev path/to/kernel_smoke.py
```

Current native compiled-kernel backend proofs:
- Metal: real backend dispatch on macOS
- WebGPU: real `wgpu` backend dispatch on native desktop
- WASM split-runtime/browser host: real browser-host WebGPU dispatch is available
  through the shared `wasm/browser_gpu_dispatch.js` authority used by
  `wasm/browser_host.js` and `wasm/browser_embed.js` when
  `MOLT_GPU_BACKEND=webgpu` is present in the WASI env and the host provides
  either:
  - `gpuKernelDispatcher`, or
  - the default worker-backed WebGPU dispatcher (`wasm/browser_gpu_worker.js`)

Browser WebGPU rules:
- The browser host contract is worker-oriented. A synchronous compiled kernel
  launch cannot run on the page main thread and still wait for WebGPU readback
  correctly.
- `loadMoltWasm({...})` may inject `env` entries into WASI boot, which is the
  canonical way to request `MOLT_GPU_BACKEND=webgpu` on browser-hosted wasm.
- Deterministic host proof:
  - [tests/test_wasm_browser_gpu_host.py](../tests/test_wasm_browser_gpu_host.py)
    - compiled browser-host wasm kernel correctness
    - browser-host WebGPU dispatcher usage

```bash
# Basic run
uv run --no-project python tools/venv_exec.py python -B tools/bench.py

# One-off script (CLI wrapper or direct harness)
molt bench --script path/to/script.py
uv run --no-project python tools/venv_exec.py python -B tools/bench.py --script path/to/script.py

# Record triage results to JSON (not PR/release authority)
uv run --no-project python tools/venv_exec.py python -B tools/bench.py --json-out bench/results/my_change.json

# Isolated dynamic-builtin micro-slices (not part of core KPI suite)
uv run --no-project python tools/venv_exec.py python -B tools/bench.py --dynamic-builtin-only \
  --json-out bench/results/dynamic_builtins.json

# Increase warmup runs (default: 1, or 0 for --smoke)
uv run --no-project python tools/venv_exec.py python -B tools/bench.py --warmup 2

# Comparison vs CPython
uv run --no-project python tools/venv_exec.py python -B tools/bench.py --compare cpython
```

Without `--json-out`, `tools/bench.py` writes each run under a unique directory
in the DX-admitted `MOLT_EXT_ROOT/bench/results/`. The JSON, default Markdown
summary, failure details and default guard sidecars share that run directory.
Explicit inherited command-profile and daemon-cleanup paths remain supported;
`custody_artifacts` records the actual admitted paths. Output admission resolves
existing symlinks and rejects source-checkout destinations under source-only
custody, including explicit `MOLT_BENCH_TMP_ROOT`. Codon and Nuitka build in fresh
exclusive directories under admitted benchmark scratch, using the shared temporary
directory owner and its allocation-identity check before cleanup. Constructing a benchmark
or perfscore environment does not create a report directory.

`--json-out` and `--summary-out` select explicit destinations. A verified hosted
CI source-only checkout rejects report destinations inside the checkout before
benchmark execution; choose its admitted artifact storage instead. The local
explicit-output examples above apply to writable development checkouts.

Comparisons read the file selected by `--baseline`; the tracked benchmark baseline
is `bench/baseline.json`. The existing default destination for `--update-baseline`
is `bench/results/baseline.json`, and `--baseline` can select a different update
destination. Reading a baseline from the source checkout is supported.
Updating one in a source-only checkout requires an explicit `--baseline` outside
the checkout; the tool refuses the source write before benchmark execution.

### C-extension trampoline attestation

Use `tools/benchmark_cext_trampoline.py` when changing C-extension ingress,
execution custody, or C-API object bridge allocation. The tool builds one release
test executable with the allocation probe, binds its path, size, and SHA-256,
then launches that exact binary directly in independent processes. The tool
measures both sealed admitted calls and the nested checked boundary used by
WASM slot 22. Each process publishes all 120 raw equal-work paired sub-blocks,
balanced as ABBA+BAAB quartets within the process, plus its arithmetic mean
process estimate. The starting orientation alternates between processes.
The gate is a one-sided 95% Student-t upper confidence bound over independent
process log ratios from 31 predeclared fresh processes per candidate; the
default threshold is 1%, and neither candidate may
allocate more than the baseline in any process. No median or outlier filtering
is used. Full per-process stdout/stderr and RSS evidence are retained beside the
JSON receipt.
On supported platforms the Python orchestrator and memory guard are confined to
the complement of one logical CPU after the build. Each timed Rust child moves
itself onto that isolated CPU, establishes its requested priority, then queries
and verifies its actual PID, affinity, and priority before warmup. Every sample
records that child-side contract and the orchestrator rejects any mismatch with
the guard's direct-child custody record.
Strict sampling is currently admitted on Windows and Linux when at least two
logical CPUs are available. Other platforms write a schema-versioned
`not-admitted` receipt and exit with status 2 before building; they are never
reported as a failed or noisy performance sample.

```bash
uv run --no-project python tools/venv_exec.py python -B tools/benchmark_cext_trampoline.py \
  --out bench/results/cext_trampoline.json
```

## Native Baselines (Optional)

`tools/bench.py` compares Molt against optional baseline lanes using the same
benchmark scripts:

- **PyPy**: auto-probed via `uv run --python pypy@3.11` (skipped if unavailable).
- **Codon**: install `codon` and ensure it is on PATH.
- **Nuitka**: install `nuitka` (or pass `--nuitka-cmd "python -m nuitka"`).
- **Pyodide**: provide a runner prefix with `--pyodide-cmd` or `MOLT_BENCH_PYODIDE_CMD`.

Disable any baseline with `--no-pypy`, `--no-codon`, `--no-nuitka`, and
`--no-pyodide`, respectively.
Use `--no-cpython` when you want a direct Molt-vs-friend comparison lane without
paying the CPython runtime cost.
Use `--runtime-timeout-sec <seconds>` to cap per-process runtime for long suites
and keep partial runs bounded/reproducible.

Native benchmark JSON keeps raw timing arrays (`*_samples_s`) alongside the
existing mean fields. A lane only contributes samples when every measured run
succeeds; partial failures leave the mean null and the sample array empty for
that attempted lane. When CPython is enabled, Molt native timings are also gated
by exact stdout/stderr parity against the stable CPython sample output. The
artifact records hash-only `molt_output_parity` evidence rather than raw output,
sets `molt_ok=false`, nulls Molt speedup/ratio fields on mismatch, writes the
JSON evidence, and exits nonzero before any baseline update.

Native Molt rows carry the same phase-aware failure contract used by friend
suite Molt runners. `molt_status` is `pass` for clean rows; failed rows set
`molt_failure_phase` (`build`, `run`, or `parity`), `molt_failure_status`, and a
nested `molt_failure` object with `detail`, `message`, `returncode`,
`timed_out`, `elapsed_s`, `signal`, `guard_violation`, and cleaned orphan
process groups. Guard-owned failures retain canonical statuses such as
`timeout`, `signal_exit`, and `rss_limit_exceeded`; Molt-specific stderr
signatures refine non-guard failures into details such as
`backend_daemon_empty_response`, `backend_daemon_died_in_flight`, and
`molt_runtime_invalid_object_header_before_dec_ref`. A `molt.cli run` failure
that reports backend-daemon compile failure is classified as build phase even
when the enclosing friend-suite command was a run command.
`tools/bench.py` also emits a sibling Markdown summary plus bounded
`molt_failure_details` in `results.json` and
`molt_failure_details.jsonl`/`*_molt_failure_details.jsonl`. The JSON
`custody_artifacts` block references the summary, failure-detail sidecar,
guard command profile, repo-process sentinel, and backend-daemon cleanup JSONL
so daemon crashes and RSS-guard kills remain evidence-producing runs.

Hot-only `tools/perf_scoreboard.py --sample-hot-only` receipts are attribution
evidence, not speedup gates. If the looped profiling binary fails during the
size phase, the JSON refusal now preserves bounded `size_stdout_tail` and
`size_stderr_tail` fields plus `size_status`/`size_exit_code`; use those fields
to diagnose the failed binary before rerunning or moving any performance claim.

Benchmarks that directly exercise Molt runtime intrinsics without an external
reference implementation are explicitly Molt-only in `tools/bench_metadata.py`.
Those rows must record `reference_runtime="molt"` and skip CPython/PyPy/Codon/
Nuitka/Pyodide baseline lanes instead of relying on host-Python fallbacks.
When an external reference script exists, update that metadata in the same
change that adds the reference lane.

## Combined Native + WASM Report

After writing the benchmark JSON artifacts, generate the canonical combined
report and refresh the `STATUS.md` benchmark block from the checked-in manifest:

```bash
uv run --no-project python tools/venv_exec.py python -B tools/bench_report.py \
  --manifest bench/results/docs_manifest.json \
  --update-status-doc
```

The manifest is the single source of truth for which benchmark artifacts feed
the published docs:
- detailed generated report: `docs/benchmarks/bench_summary.md`
- concise generated summary block: `docs/spec/STATUS.md`

Check freshness without rewriting:

```bash
uv run --no-project python tools/venv_exec.py python -B tools/bench_report.py \
  --manifest bench/results/docs_manifest.json \
  --check \
  --update-status-doc
```

README should link to status and benchmark docs, not own generated benchmark data.

## Benchmark Artifact Diffing

Use `tools/bench_diff.py` to compare two benchmark artifacts and highlight
regressions/improvements per metric:

```bash
uv run --no-project python tools/venv_exec.py python -B tools/bench_diff.py \
  bench/results/cluster12_codon_subset_after_stats_coerce_fastpath.json \
  bench/results/cluster13b_codon_subset_samples5_after_setdefault_empty_list_lowering.json \
  --top 10 \
  --json-out bench/results/bench_diff_latest.json
```

Notes:
- By default, it diffs all shared numeric metrics.
- Runtime-gated metrics are comparable only when the matching `*_ok` gate is
  true in both artifacts. Failed native Molt rows do not contribute
  `molt_time_s`, speedup, or ratio diffs; failed WASM rows do not contribute
  `molt_wasm_time_s` diffs.
- It skips all-zero metrics unless `--include-zero-only-metrics` is passed.
- Use `--metrics` to constrain analysis (for example `--metrics molt_time_s molt_codon_ratio`).
- Use `--fail-regression-count`, `--fail-regression-pct`, and
  `--fail-regression-abs` to make regressions fail with exit code `2` in CI/swarms.
- Manual perf validation can run this gate against `bench/results/baseline.json` for
  `molt_cpython_ratio`, `molt_time_s`, and `molt_build_s`.

## Friend-Owned Suite Benchmarking

For apples-to-apples validation against friend priorities, use the
friend manifest harness:

```bash
uv run --no-project python tools/venv_exec.py python -B tools/bench_friends.py \
  --manifest bench/friends/manifest.toml \
  --include-disabled \
  --dry-run
```

Then enable and run pinned suites:

```bash
uv run --no-project python tools/venv_exec.py python -B tools/bench_friends.py \
  --manifest bench/friends/manifest.toml \
  --suite codon_benchmarks \
  --checkout \
  --fetch \
  --update-doc
```

PyPerformance lane (uses `molt run --profile dev` for the Molt runner):

```bash
uv run --no-project python tools/venv_exec.py python -B tools/bench_friends.py \
  --manifest bench/friends/manifest.toml \
  --suite pyperformance_benchmarks \
  --checkout \
  --fetch
```

Upstream tinygrad lane:

```bash
uv run --no-project python tools/venv_exec.py python -B tools/bench_friends.py \
  --manifest bench/friends/manifest.toml \
  --suite tinygrad_off_the_shelf \
  --dry-run
```

To run against an already-pinned local checkout without editing the manifest,
override both the suite root and the expected ref:

```bash
uv run --no-project python tools/venv_exec.py python -B tools/bench_friends.py \
  --manifest bench/friends/manifest.toml \
  --suite tinygrad_off_the_shelf \
  --suite-root tinygrad_off_the_shelf=/path/to/tinygrad \
  --repo-ref tinygrad_off_the_shelf=<commit-sha> \
  --no-checkout
```

The manifest pins `tinygrad_off_the_shelf` to immutable upstream commit
`a83710396c991272241e40da94489747c2393851` and enables the suite for the real
CPython adapter plus upstream-owned tinygrad contract. The `tinygrad` runner
executes `CHECK_OOB=0 DEV=CPU TYPED=1 python test/test_tiny.py` through
`uv run --isolated --no-project --with typeguard` because the pinned upstream
package imports its typeguard hook at module import time; runner-local
`PYTHONPATH={suite_root}` and `PYTHONDONTWRITEBYTECODE=1` let
`test/test_tiny.py` import the checked-out package without installing or
modifying it, so source custody stays clean.
Suite-wide `XDG_CACHE_HOME` and `CACHEDB` resolve under the run `output_root`,
so upstream tinygrad cache writes are evidence artifacts rather than pinned
checkout mutations. The
CPython runner executes
`tools/tinygrad_off_shelf_adapter.py` against the checked-out upstream package
through the same isolated no-project `typeguard` dependency and bytecode-write
ban; the adapter is only a public-API workload driver. The Molt runner is executable by
default and uses the project interpreter token
(`{project_python} -m molt.cli run`) while forwarding the required full-stdlib
build profile with `--build-arg=--stdlib-profile --build-arg=full`; do not
replace it with ambient `molt` from `PATH` or a micro-profile build.
`{python}` remains the harness/base interpreter token for isolated friend
commands such as `uv run --python {python}`; Molt CLI runners use
`{project_python}` so repo-installed dependencies are present under
`PYTHONNOUSERSITE=1`. Earlier guarded evidence reached
`molt-backend --daemon` and then tripped the process RSS guard at 12.005 GB after
435.5s (`tmp/memory_guard/friends_tinygrad_molt_sqlite_profile.json`), proving
that blocker was backend-daemon compile memory before adapter workload execution.
Native TIR optimization now processes uncached user functions in bounded
op/count batches and applies/cache-writes each batch immediately; the next Molt
runner proof (`bench/results/friends/20260612T184515Z/`) reached that bounded
path and reduced single-backend RSS before failing on aggregate process-tree RSS
from overlapping daemon plus hidden one-shot fallback. CLI daemon failure now fails closed after
full-request admission instead of restarting the daemon or launching that hidden
second backend compile. The follow-up Molt runner proof
(`bench/results/friends/20260612T203111Z/`,
`tmp/memory_guard/friends_tinygrad_molt_daemon_custody.json`) no longer trips
the outer memory guard (`violation=null`, no orphaned process groups, 4.92 GB
peak process-tree RSS); it fails closed with `Backend daemon compile failed:
backend daemon died while request was in flight`. A later guarded Molt-only rerun
(`bench/results/friends/20260612T205850Z/`) used 10 GB process / 18 GB aggregate
bench caps, recorded no memory violation, preserved host/control-plane process
groups in `memory_guard/bench_friends_sentinel.jsonl`, and failed after 208.19s
with `Backend daemon compile failed: backend daemon returned empty response`.
The 21:12 guard sidecar
(`tmp/memory_guard/friends_tinygrad_molt_daemon_harness_custody.json`) records a
separate daemon compile-memory event: the suite sentinel terminated only the
Molt-owned `molt-backend --daemon` process group when the daemon reached the 12
GB process RSS cap. Native application-object batching now consumes the same
`MOLT_BACKEND_BATCH_OP_BUDGET` authority as stdlib batching, and the production
self-spawn worker path is covered by
`cargo test -p molt-backend --test native_batch_worker_spawn`
(`tmp/memory_guard/cargo_test_native_batch_worker_spawn_cleanup_diag_20260615.json`):
the real `molt-backend` binary compiles two live functions as two materialized
batches through `--native-batch-job-file`. Daemon-off proof
now builds the full-stdlib adapter and reaches runtime execution under guard;
a 2026-06-15 list-workloads smoke
(`tmp/memory_guard/tinygrad_importlib_module_from_spec_smoke.json`) timed out
after 900s with `violation=null`, no orphaned process groups, 3.75 GB peak
process-tree RSS, and Cargo incremental quarantine while compiling the
full-stdlib tinygrad adapter. The active backend IR was 49 MB with 5,845
functions and 866,671 ops, so this is cold build/compiler-throughput evidence
before adapter workload enumeration, not a tinygrad semantic failure. Direct
guarded backend replays of that IR
(`tmp/memory_guard/tinygrad_backend_replay_indexed_20260615.json` and
`tmp/memory_guard/tinygrad_backend_replay_indexed_scratch_20260615.json`) both
detected 1,469 leaf functions and failed closed before object emission because
`MOLT_RUNTIME_INTRINSIC_SYMBOLS` was absent; their 0.891 GB and 0.887 GB peak
RSS receipts are backend compile-memory evidence only. A later lazy-index
guarded list-workloads retry
(`tmp/memory_guard/tinygrad_adapter_list_workloads_lazy_index_20260615.json`)
still timed out in the full-stdlib adapter build after 1200s with
`violation=null`, no orphaned process groups, 1.34 GB peak process RSS, and
2.28 GB peak process-tree RSS; the post-run sentinel receipt
(`tmp/memory_guard/process_sentinel_after_lazy_index_20260615.json`) returned 0
with no incident or orphaned process groups. The older 1.985 GB invalid-header
receipt is now historical after the importlib bootstrap export, list-clear
detach, namedtuple return-boundary ownership, defaultdict factory-handle
ownership, and Python-origin carrier cleanup fixes. Direct rebuilt-adapter
evidence covered the then-four default public-API workloads.
The current CPython adapter source now enumerates five default public-API
workloads, including `attention_core`, and the pinned upstream CPython probe
exits cleanly for all five. The official `tinygrad_off_the_shelf` Molt friend
runner with clean pinned source custody reached upstream tinygrad's lazy pattern
compiler at `tinygrad/uop/upat.py:167`, where `upat_compile` calls
`exec(code_str, globs, namespace)`. Unrestricted `exec()` is outside Molt's
verified AOT subset; historical artifact:
`bench/results/friends/2026-06-20-tinygrad-origin-fix-rerun/`. The friend
manifest now runs `tools/tinygrad_upat_static_exec_registry.py` as a prepare
step, writes the generated `_molt_tinygrad_upat_static_exec_registry` module
under the run output root, admits that module beside upstream `tinygrad` in the
Molt static-package lane, and configures
`tools/tinygrad_off_shelf_adapter.py` to install the registry as the
package-scoped `tinygrad.uop.upat.exec` global. Unknown matcher source strings
still fail closed through the generated registry. Fresh 2026-06-23 guarded
evidence (`bench/results/friends/20260623T131504Z-tinygrad-molt-fixed-env/`)
now materializes the static registry, preserves clean pinned source custody,
builds and links the Molt native binary under the sanitized Windows harness
environment, and fails at runtime with `TypeError: 'str' object is not
callable` from `<molt-builtin>` line 12. Do not treat `UPAT_COMPILE=0` as a
completion bypass. A
source-custody CPython probe of the pinned `attention_core` workload with
`UPAT_COMPILE=0` also returned 1 before Molt was involved: it got past
`upat_compile` but failed in upstream tinygrad's interpreted matcher with
`NameError: name 'do_substitute' is not defined` from
`tinygrad/codegen/simplify.py:57` via `tinygrad/uop/ops.py:1346`
`universal_match`. Therefore `UPAT_COMPILE=0` is not a usable Molt diagnostic
lane for this pinned attention workload and must not be used as completion
evidence. Do not patch, vendor, or translate tinygrad sources for this lane.
Its output is intended to drive GPU primitive, typed runtime upload/readback,
MLIR/MIL lowering, and profiler work.

NumPy off-the-shelf lane:

```bash
uv run --no-project python tools/venv_exec.py python -B tools/bench_friends.py \
  --manifest bench/friends/manifest.toml \
  --suite numpy_off_the_shelf \
  --dry-run
```

`numpy_off_the_shelf` is enabled and pinned to upstream NumPy commit
`5e1d03ffac5f2c0a9c39bfcaa9fc853b2b83151e` (the peeled `v2.5.1` commit). The
suite is classified as `c_api_probe`, because the green lane is source C-API
missing-symbol evidence rather than unchanged NumPy runtime execution through
Molt.
`source_audit` runner verifies pinned source-tree custody, the `cpython` runner
executes an isolated `numpy==2.5.1` baseline through
`tools/numpy_off_shelf_adapter.py`, the `c_api_scan` runner executes
`molt extension scan --source {suite_root}/numpy --fail-on-missing`, and the
`molt` runner attempts the same public workloads through
`MOLT_EXTERNAL_STATIC_PACKAGES=numpy`, explicit `module.extension.exec`
capability, and all-loaded-`numpy.*` module-origin custody. Its purpose is to
prove NumPy C-API scan closure first, then separately drive off-the-shelf NumPy
source build/import/runtime through Molt-owned headers and source-recompiled
native extension package custody. Build admission fails closed if the admitted
NumPy source tree has no package-local native/static artifact candidates, keeps
native-backed package initializers from expanding into broad source closure, and
then validates reachable `.so`/`.pyd`/`.molt.wasm`/`.o`/`.a` artifacts through
sidecar manifests before backend dispatch. The validated artifact/manifest
hashes are fingerprinted in graph, wrapper, and backend object-cache inputs;
native builds also publish validated artifacts, sidecars, package `__init__.py`
files, and runtime shim candidates under a deterministic
`external_static_packages/<plan-digest>/` runtime root and inject that staged
root into generated native binaries before runtime startup. The NumPy C-API
scan layer is green under `c_api_scan` at 447 scanned source files, 1,258
required symbols, 1,258 supported, zero missing, and zero fail-fast; the
workload lane remains red until the source-recompiled package build and no-host
NumPy runtime load proof pass.
Do not satisfy it through CPython wheel fallback, ambient host Python imports,
or patched NumPy sources.
`molt extension scan` reports each required C-API token as `runtime_backed`,
`source_compile_only`, `fail_fast`, or `missing`; `--fail-on-missing` fails for
both missing and fail-fast symbols so header stubs cannot overclaim NumPy C-API
support.
For `source = "git"` suites, `tools/bench_friends.py` now records source
custody in `results.json`: requested ref, resolved commit, checked-out `HEAD`,
ref verification, clean-tree status, and whether `--suite-root` overrode the
manifest checkout path. Git custody is checked both before admission and after
suite execution; a mismatch, dirty checkout, ignored checkout artifact, or
runner-created source-tree artifact is a hard failure. Runners that declare
`json_stdout = true` must emit valid JSON; the harness preserves the raw
payloads and folds per-workload `elapsed_s` values into runner
`structured_median_s` fields plus flattened suite metrics only for runners with
`role = "workload"`. Custody and scan roles remain suite-failing when non-green,
but never feed speedup math.

SciPy off-the-shelf C-API lane:

```bash
uv run --no-project python tools/venv_exec.py python -B tools/bench_friends.py \
  --manifest bench/friends/manifest.toml \
  --suite scipy_off_the_shelf \
  --runner c_api_scan
```

`scipy_off_the_shelf` is enabled and pinned to upstream SciPy commit
`54ef5423f2e4376230ec3bfda6912a07a50958e3` (the peeled `v1.18.0` commit). Its
`c_api_scan` runner executes `molt extension scan --source {suite_root}/scipy
--fail-on-missing` with non-build tests, docs, benchmarks, and build directories
excluded. The suite is classified as `c_api_probe`. This is the SciPy
missing-symbol/source-scan closure lane, green at 592 scanned source files, 321
required symbols, 321 supported, zero missing, and zero fail-fast; it is not a
runtime workload lane and does not overclaim unchanged SciPy package execution
through Molt. Admitting SciPy source through `MOLT_EXTERNAL_STATIC_PACKAGES`
without package-local native/static artifact candidates is expected to fail
before module-graph discovery; a C-API scan pass alone is not package build,
link, import, or runtime execution support.

Artifacts:
- machine-readable: `results.json`
- human summary: `summary.md`
- bounded Molt failure index: `molt_failure_details.jsonl` and the
  `molt_failure_details` block in `results.json`
- published summary: `docs/benchmarks/friend_summary.md` (`--update-doc`)
- memory custody: `memory_guard/bench_friends_sentinel.jsonl`,
  `memory_guard/backend_daemon_cleanup.jsonl`, and serialized
  `memory_guard_incidents` in `results.json`
- daemon/log custody references: the `custody_artifacts` block in
  `results.json` points at the guard command profile, sentinel JSONL, backend
  daemon cleanup JSONL, summary, and failure-detail sidecar.

Rules:
- Pin friend repos to immutable `repo_ref` values before enabling suites.
- Clean stale friend checkout caches with `molt clean --apply` or
  `tools/dev.py clean-artifacts --apply`; `bench/friends/repos/` is canonical
  ignored artifact state, not durable evidence.
- Record compile and run phases separately when friends compile ahead of run.
- Classify cases as `runs_unmodified`, `requires_adapter`, `c_api_probe`, or
  `unsupported_by_molt`.
- Use explicit runner lanes (`pypy`, `codon`, `nuitka`, `pyodide`, `tinygrad`,
  `numpy`, or another manifest-declared runner name); invalid runner names are
  rejected rather than silently ignored. `friend` is kept only as a legacy
  generic lane.
- Treat interrupted runs and RSS sentinel trips as evidence-producing runs when
  the suite can finalize an artifact; emergency-writer tests cover partial
  JSON/markdown snapshots, while real sentinel trips may leave only bounded
  sidecar receipts plus identity-verified backend-daemon cleanup logs. Guarded
  commands with `--summary-json` write a `status: "running"` summary before child
  launch, so a hard-killed guard parent still leaves repro command, resolved
  limits, guard process identity, and host/control-plane samples at the requested
  summary path.

## Binary Size & Cold-Start (Optional)

See `docs/spec/areas/perf/0604_BINARY_SIZE_AND_COLD_START.md` for required metrics.
Common tools:
- `cargo bloat -p molt-runtime --release`
- `cargo llvm-lines -p molt-runtime`
- `llvm-size <binary>` (native size)
- `twiggy top output.wasm` (WASM size drivers)
- `wasm-opt -Oz -o output.opt.wasm output.wasm`
- `wasm-tools strip output.opt.wasm -o output.stripped.wasm`
- `gzip -k output.wasm` / `brotli -f output.wasm` (compressed size)

### Cold start vs steady state

The throughput table (`tools/bench.py`) reports **warm steady-state**: each
runtime is warmed (`--warmup`, default 1) on the exact artifact path the
measured runs reuse, so on macOS the warmup primes the `amfid`/provenance cache
for the binary's cdhash and the page cache for the same bytes. The `MoltRun`
number is therefore post-warmup, same-cdhash, and `bench.py` now records
**mean (headline) + min (best-achievable) + variance** for every runtime
unconditionally (hyperfine norm), not only under `--super`. Best-case
regressions are visible in `runtime_stats` without a special flag.

**Cold start and binary size** come from the dedicated matrix tool
`tools/output_startup_size_audit.py`, never from the throughput table (mixing a
cold molt launch against a warm CPython launch would be unfair). Per matrix case
(`native`/`wasm`/`mlir` × profile × backend) it records:

- `same_path`: warm steady-state startup (provenance + page cache warm).
- `page_cache_cold`: a fresh-copy load. NOTE: `shutil.copy2` preserves the bytes
  and thus the **cdhash**, so on macOS this is page-cache-cold but
  provenance-WARM — it does not pay the amfid tax.
- `cold_first_sighting`: the genuine TRUE-cold sample — the single first run of a
  freshly built artifact, recorded before any other run touches its cdhash, so
  it pays the one-time `amfid`/`syspolicyd` validation tax (~100-280ms on macOS,
  OS-side/IPC-bound, 0 CPU, cached per cdhash thereafter). This is only genuinely
  cold when the build did not prime the binary; the audit invokes `molt build`
  without `--prime` (off by default for ordinary builds), so the artifact is
  unprimed.
- process baselines: `cpython` and a tiny `c_baseline` for reference.

The one-time macOS amfid tax is unavoidable on the first launch of a given
cdhash; it can be moved to build time with `molt build --prime`. Notarization
fixes Gatekeeper *trust*, not launch *speed*.

Run the audit and feed it into the report:

```bash
uv run --no-project python tools/venv_exec.py python -B tools/output_startup_size_audit.py \
  --json-out /path/to/output_startup_size_audit.json --json
uv run --no-project python tools/venv_exec.py python -B tools/bench_report.py \
  --manifest bench/results/docs_manifest.json \
  --startup-audit /path/to/output_startup_size_audit.json \
  --update-status-doc
```

`bench_report.py` renders a **Cold Start & Binary Size** section (warm min/median,
page-cache-cold, cold first-sighting, CPython/C baselines, budget verdict) and
emits a one-line `Startup/size:` summary into the `STATUS.md` generated block.

Sources for the macOS amfid/provenance facts: The Eclectic Light Company,
"Checking code can take longer now" (first-launch ~0.192s Ventura / ~0.303s
Sequoia, warm amfid ~0.003s once hashes are cached); hyperfine reports
Mean/Min/Max/σ by default and uses `--warmup` to prime caches.

## Performance Gates

We enforce strict "Performance Gates" in CI. If a PR causes a regression beyond these limits, it will be blocked.

| Category | Gate (Max Regression) | Examples |
| --- | --- | --- |
| Vector Reductions | 5% | `sum`, `min`, `max` on lists |
| String Kernels | 7% | `find`, `split`, `replace` |
| Matrix/Buffer | 5% | `matmul`, buffer access |
| General Loops | 10% | CSV parsing, deep loops |

## Lock-Sensitive Benchmarks

When changing the GIL, pointer registry, handle resolution, scheduler locks, or
other runtime synchronization, run a targeted subset in addition to the full
suite. Prioritize workloads that stress attribute access/descriptor dispatch,
struct/shape access, container ops, deep loops, and channel throughput.
Validate native + WASM parity for the same cases.

## Optimization Swarm Gate Bundle

For optimization swarm execution, each landing must attach one reproducible
gate bundle (no exceptions):

- perf delta evidence:
  - benchmark JSON + `tools/bench_diff.py` output for touched lanes
  - compile throughput evidence from `tools/compile_progress.py` and/or
    `tools/throughput_matrix.py`
- correctness evidence:
  - differential parity run with `MOLT_DIFF_MEASURE_RSS=1`
  - default adaptive process/tree/global RSS guard plus adaptive child rlimit
  - memory-guard teardown must stay scoped to the guarded root process group
    plus exact tracked escaped PIDs; never widen a violation into killpg of
    child-reported process groups
  - guard-trip diagnostics must include incident-only repro context without
    writing success artifacts by default
- lowering evidence:
  - `uv run --no-project python tools/venv_exec.py python -B tools/check_stdlib_intrinsics.py`
  - `uv run --no-project python tools/venv_exec.py python -B tools/check_core_lane_lowering.py`
- documentation sync evidence:
  - same-change updates for optimization status docs
    (`docs/spec/STATUS.md`, `tools/PERF_AUTHORITY.md`,
    `docs/benchmarks/optimization_progress.md`)

## How to Interpret Results

- **Speedup (x.xx)**: Molt is X times faster than CPython. (e.g., 10.0x = Molt is 10x faster).
- **Regression (< 1.0x)**: Molt is slower than CPython. This is generally unacceptable for Tier 0 constructs.
- **MoltRun = warm steady-state**: the run-time number is measured after warmup on
  the same artifact path (same cdhash), so it excludes the one-time macOS amfid
  cold-start tax. Cold-start is reported separately by the startup/size audit
  (see "Cold start vs steady state"), never folded into this throughput number.
- **min + σ are always recorded**: every runtime's `runtime_stats` carries
  `mean_s` (headline), `min_s` (best-achievable, hyperfine norm), and
  `variance_s`, regardless of `--super`, so best-case regressions surface without
  a special flag.
- **Super Bench (`--super`)**: Runs 10 samples and additionally emits
  `super_stats` (raw successful sample arrays + variance) for the verbose table.
  Use this for final release validation or when results are noisy.
- **Molt build vs run time**: `molt_build_s` captures compile time; `molt_time_s` is run time only for fair runtime comparisons.
- **WASM build vs run time**: `molt_wasm_build_s` captures wasm compile time; `molt_wasm_time_s` is run time only and is `null` unless every measured WASM sample succeeds with a positive finite duration.
- **WASM import density**: use `molt_wasm_function_imports_per_kb` and related
  import-count fields to monitor runtime call-surface pressure.

## Profiles

Use `molt profile <script.py>` to generate flamegraphs and identify bottlenecks in the compiler or runtime.

### Runtime Feedback (`MOLT_PROFILE`)

For runtime attribution work, emit machine-readable counters from compiled runs:

```bash
PYTHONPATH=src \
MOLT_PROFILE=1 \
uv run --no-project python tools/venv_exec.py python -B -m molt.cli run --profile dev --trusted \
  bench/friends/repos/codon_benchmarks/bench/codon/sum.py
```

Notes:
- One versioned `molt_profile_json {...}` schema is emitted on the runtime
  diagnostics channel — stderr by default, so the profiler can scrape it from a
  captured log. Schema v4 has exact counter maps for allocation/deallocation/live
  gauges, exception bytes, typed-aux sidecars, and GC registry pressure. Runtime
  RSS is an explicit source-tagged snapshot: Linux uses `/proc/self/status`, macOS
  uses `mach_task_basic_info`, Windows uses `GetProcessMemoryInfo`, and targets
  without a process RSS authority publish `available=false` with null values.
  Zero is therefore a measurement, never an unavailable sentinel. The profiler
  also records guarded process-tree peak RSS on every host. All consumers reject
  truncated, extended, or unversioned process payloads; there is no legacy JSON
  interpretation path.
- Steady-state microbenchmarks must use the canonical profiling epoch intrinsics,
  `molt_profile_epoch_reset(label)` and `molt_profile_epoch_dump()`. Reset captures
  a baseline without zeroing the process-lifetime leak counters; dump consumes the
  epoch and emits `molt_profile_epoch_json` schema v3. Its exact `delta` sections
  contain every monotonic runtime counter, while `gauges` retain signed
  start/end/delta triples and `memory` retains source-tagged RSS snapshots. Any
  impossible monotonic decrease sets `claimable=false`, records start/end under
  `counter_regressions`, and makes that counter's delta null rather than silently
  certifying zero work. Unavailable RSS endpoints likewise produce a null RSS
  delta. This is the authority for claims
  such as "one million cache hits allocate zero objects and zero bytes";
  subtracting a separate startup run is not accepted evidence.
- `tools/profile.py --molt-profile --summary` parses every labeled epoch and
  reports per-label medians and drift. Native artifacts retain the exact nested
  counter schema as `delta_sections` alongside normalized summary counters, so
  flattening cannot discard a future same-named metric. Completed epochs remain
  reportable even when a process-exit profile line is missing; the missing
  lifetime fields stay null rather than erasing the phase evidence. Place epoch
  boundaries after imports, warmup, and before reporting/printing.
- `MOLT_PROFILE=1 tools/bench_wasm.py --json-out <path>` preserves the same
  per-sample epoch payloads under `molt_wasm_profile_samples`, with one indexed
  record per successful timed sample. Missing diagnostics remain explicit as a
  null process profile and empty epoch list, so native and WASM claims use one
  counter/gauge schema rather than target-specific subtraction.
- The diagnostics channel is out-of-band: it carries `molt_profile_json`
  and the `MOLT_ASSERT_NO_LEAK` leak report, neither of which is program output.
  Set `MOLT_DIAGNOSTICS_FILE=<path>` to redirect the whole channel to a file
  instead of stderr. The differential harness (`tests/molt_diff.py`) sets this
  per run so runtime diagnostics never pollute the stderr it compares for
  exception-signature parity — this is what lets the `MOLT_ASSERT_NO_LEAK`
  memory-safety profile and the differential parity gate run together. The
  standalone `safe_run.py` leak-assert workflow leaves it unset, keeping the leak
  report on stderr for the developer.
- For file-driven Codon cases, pass explicit input paths:
  - `word_count.py <input_file>`
  - `taq.py <input_file>`
- Keep these runs in `--profile dev` for iterative optimization loops; use `--profile release` for publication-grade benchmark reports.

### Native-Arch Perf Profile (Opt-In)

For production-grade native benchmark runs, enable the native-arch profile:

```bash
MOLT_PERF_PROFILE=native-arch \
uv run --no-project python tools/venv_exec.py python -B tools/bench.py --compare codon
```

For a `--target native` build, Molt compiles the native runtime and the backend
compiler with `-C target-cpu=native`. Each Cargo plan appends the flag to the
Rust flags Cargo selects; Molt never writes `RUSTFLAGS`. The compiler
fingerprint and the runtime build identity bind the flag, so native-arch and
baseline outputs never share a cache entry. Another target keeps the baseline
CPU and warns. Any value other than `native-arch` is an error. Installed Molt
ships baseline binaries and rejects the profile. The output runs only on CPUs
like the build host.

## Compile Throughput Tuning

- Bootstrap a consistent throughput environment first:
  - `uv run --no-project python tools/venv_exec.py python -B -m molt.cli dx env`
  - or run the command directly under the same facts:
    `uv run --no-project python tools/venv_exec.py python -B -m molt.cli dx run -- <command>`
  - shell activation remains available with
    `uv run --no-project python tools/venv_exec.py python -B -m molt.cli dx env --format posix`
    or `--format powershell`; `tools/throughput_env.sh --apply` is a POSIX
    compatibility wrapper over that resolver and still runs cache prune policy.
- Every OS has one automatic artifact authority: the checkout's custody root
  (`<root>` for a `<root>/molt-src` checkout or `<root>/worktrees/<name>`,
  for example `C:\Molt` or `~/Molt`). Volume names, labels, and free-space
  ranking never select or promote a drive. Another volume is an explicit
  `MOLT_EXTERNAL_ARTIFACT_ROOTS` choice for non-custodial build output; toolchains
  and named package inputs stay under the custody root.
- `tools/bench.py` treats explicit canonical artifact env vars as authoritative
  after conformance setup. `MOLT_EXT_ROOT`, `CARGO_TARGET_DIR`,
  `MOLT_DIFF_CARGO_TARGET_DIR`, `MOLT_CACHE`, `MOLT_DIFF_ROOT`,
  `MOLT_DIFF_TMPDIR`, `UV_CACHE_DIR`, `TMPDIR`, `CARGO_INCREMENTAL`, and
  `MOLT_SESSION_ID` are preserved independently when set; only unset keys are
  derived from the selected artifact root.
- Local runs leave `CARGO_INCREMENTAL` unset. The Cargo profile then builds workspace crates incrementally, and kache caches every crate, incremental units included.
- Prefer `molt build --build-profile dev` for build-only iteration loops, and `--profile dev` for `molt run/compare/diff/test`; reserve release profiles for release gates and perf publication.
- `--build-profile dev` routes build mode to Cargo `dev` by default; override with `MOLT_DEV_CARGO_PROFILE` when profiling alternative dev profiles.
- Compiler IR and backend cache payload identities do not depend on the host
  hash seed. The CLI never restarts Python to change the seed. Set ordinary
  `PYTHONHASHSEED` before the interpreter starts only to control a benchmark
  experiment.
- For whole-CLI `cProfile` captures, use process-specific output paths when
  you profile more than one interpreter. Report cache state and
  instrumentation overhead separately from normal build time.
- Rust compile caching is on by default (kache under a development artifact
  root; `MOLT_RUST_COMPILER_CACHE=off` disables it); `kache stats` reports hit rates.
- Keep backend daemon enabled for native compile loops (`MOLT_BACKEND_DAEMON=1`; default) so Cranelift initialization is amortized across builds.
- `tools/bench.py` and `tools/bench_wasm.py` pass cache-enabled Molt builds by
  default so benchmark sweeps reuse validated frontend/backend/runtime cache
  entries across concurrent agents. Use `--no-molt-build-cache` only when the
  measurement explicitly requires a no-cache compile.
- Shared cache entries are key-addressed and immutable on benchmark hot paths:
  backend rebuilds select new keys instead of deleting old shared stdlib/module
  objects, same-key compile publication is serialized by the resolved cache
  root's `locks/` directory, Cargo/runtime rebuild locks are shared by resolved
  build-state root, and persisted JSON/text/byte/file/archive cache, state,
  diagnostics, deployment, and package sidecars publish through unique atomic
  temp siblings. WASM runtime rebuilds use Cargo-reported artifact provenance
  plus canonical artifact-content sidecars before hydrating candidate
  `.wasm`/`.a` outputs. Standalone WASM is identified by exact bytes; static
  archives are identified by their ordered member names and contents while
  derived ar/COFF symbol tables, long-name tables, header metadata, and local
  Molt rustc CGU discriminators are excluded. Concurrent warm target roots keep
  old candidates unless Cargo reports them for the current invocation or that
  content identity proves reuse.
- In multi-agent runs, share cache/target roots under one artifact root to improve reuse:
  - `MOLT_EXT_ROOT=/path/to/artifacts`
  - `MOLT_CACHE=$MOLT_EXT_ROOT/.molt_cache`
  - `CARGO_TARGET_DIR=$MOLT_EXT_ROOT/target`
- Keep diff runs on the same shared target:
  - `MOLT_DIFF_CARGO_TARGET_DIR=$CARGO_TARGET_DIR` (set automatically by
    `molt dx env` / `molt dx run`)
- One-file import/stdlib regression loops should use the first-class diff
  stdlib-profile flag and the persistent diff cache root:
  - `uv run --no-project python tools/venv_exec.py python -B -u tests/molt_diff.py --jobs 1 --stdlib-profile full --json tests/differential/stdlib/importlib_import_module_basic.py`
- Differential runs build through the same Cargo boundary as every Molt build, so they select the kache compiler cache.

### Suggested Throughput Baseline Command

```bash
export MOLT_SESSION_ID="bench-baseline"
eval "$(uv run --no-project python tools/venv_exec.py python -B tools/run_context_env.py --prefer-external-artifacts --dx --format posix)"
uv run --no-project python tools/venv_exec.py python -B -m molt.cli build examples/hello.py --build-profile dev --cache-report
```

### Python Source-Closure Cost

`tools/profile_python_source_closure.py` measures the source graph rooted at
`tools/wasm_link.py`. Run each case in a fresh interpreter under the existing
memory guard, with explicit `--cache-state cold|warm`,
`--instrumentation none|tracemalloc`, `--workers` and `--iterations`. Cold cases
require an absent graph cache in a fresh `MOLT_CACHE` and one batch; the tool
never clears an existing cache. Warm cases perform one untimed closure first.

The JSON receipt records captured source identity, batch latency and optional
allocation peaks. Concurrent batch time includes pool startup and shutdown.
Tracing starts after imports and resets its peak before each measured batch;
warmup-retained allocations remain visible. Use uninstrumented cases for latency
comparisons and separate traced cases for allocation analysis. The outer guard
owns process-tree RSS, including interpreter startup and warmup. Cold here means
an absent graph cache, not cold operating-system file pages.

### Throughput Matrix Harness

Use the dedicated matrix harness to compare single-agent vs concurrent throughput
across profile and wrapper modes:

```bash
export MOLT_SESSION_ID="throughput-matrix"
eval "$(uv run --no-project python tools/venv_exec.py python -B tools/run_context_env.py --prefer-external-artifacts --dx --format posix)"
uv run --no-project python tools/venv_exec.py python -B tools/throughput_matrix.py \
  --concurrency 2 \
  --timeout-sec 75 \
  --shared-target-dir "$CARGO_TARGET_DIR" \
  --run-diff \
  --diff-jobs 2 \
  --diff-timeout-sec 180
```

- Results are written to `matrix_results.json` under the chosen output root.
- Results include a machine-readable `gate_status` block (thresholds, observed
  counts, violations, pass/fail).
- Use `--fail-on-gate` to return exit code `2` when `gate_status.passed=false`.
- Default output root uses the active DX artifact root. Repo-local `$PWD`
  examples are local fallback/user-default examples, not heavy proof-lane
  guidance on constrained internal disks.
- Diff matrix runs always set `MOLT_DIFF_MEASURE_RSS=1` and inherit the adaptive
  child `RLIMIT_RSS` backstop on supported hosts. Pass
  `--diff-child-rlimit-gb <n>` only for a deliberate narrower-RSS investigation.
- Prefer the DX-selected shared target root, `C:\Molt` on this workstation. If
  an explicitly selected non-custodial output volume reports hard-link or cache
  publication failure, diagnose that output path; never reroute toolchain,
  package-seal, source, or worktree custody away from `C:\Molt`.

### Compile Progress Tracker

Use the compile progress suite to track the optimization initiative with stable
case definitions (cold/warm, cache-hit/no-cache, daemon on/off, and
`release-fast` iteration lanes):

```bash
uv run --no-project python tools/venv_exec.py python -B tools/compile_progress.py --clean-state
```

Add `--diagnostics` to collect per-case compiler phase timings/module reason
payloads automatically.

The diagnostic total runs from the build preamble through the terminal artifact
result, including native link reuse checks, finalization/publication and
requested artifact analysis. Its timing_scope field identifies this boundary.
It excludes interpreter startup, reporting and subsequent cleanup; compare it
with the runner's process wall time as a separate interval. Both embedded build
JSON and the diagnostics file use the same terminal snapshot. Use phase_sec for
sequential costs; phase_attribution contains overlapping aggregates and child
timings. See [diagnostic timing scope](cli-reference.md#diagnostics) for failure
and diagnostics-disabled behavior.

Requested diagnostics publication must succeed before a build is reported as
successful. A reporting failure preserves the valid artifact and yields a
nonzero result; an existing build failure keeps its primary error and code.

- Outputs:
  - `compile_progress.json` (machine-readable snapshot)
  - `compile_progress.md` (human summary table)
  - per-case logs under `logs/`
  - per-case diagnostics under `diagnostics/` when `--diagnostics` is set
  - snapshots are refreshed after every completed case to preserve partial
    progress if a long run is interrupted
- Optional compiler diagnostics (phase timings + module inclusion reasons):
  - `--diagnostics`
  - `--diagnostics-file <path>`
  - Example:
    `uv run --no-project python tools/venv_exec.py python -B -m molt.cli build --build-profile dev --no-cache --diagnostics --diagnostics-file build_diag.json examples/hello.py`
- Queue lanes (daemon warm queue, opt-in):
  - `--cases dev_queue_daemon_on dev_queue_daemon_off`
  - each queue case performs warmup runs before the measured attempt
- Release-iteration lanes (`MOLT_RELEASE_CARGO_PROFILE=release-fast`):
  - `--cases release_fast_cold release_fast_warm release_fast_nocache_warm`
- Contention controls (recommended on busy hosts):
  - `--max-retries 2 --retry-backoff-sec 2 --build-lock-timeout-sec 60`
  - timed-out attempts perform marker-scoped compiler cleanup before retrying
    (`cargo`/`rustc`/`kache` children only); backend daemons remain under
    identity custody so retry policy does not destroy warm concurrent state
  - `SIGTERM` exits (`rc=143`/`rc=-15`) are classified as retryable
  - add `--resume` for persistent-shell reruns so interrupted sweeps continue
    from already completed cases
- Default output root:
  - `$MOLT_EXT_ROOT/compile_progress_<timestamp>` when `MOLT_EXT_ROOT` is set
  - otherwise use a canonical repo-local output root via `--output-root`
- Progress board and KPI targets live in
  `docs/benchmarks/compile_progress.md`.

### Cross-Layer Analysis Capsule

Use `tools/analysis_capsule.py` when a performance or correctness question must
bridge frontend parsing/module closure, IR/TIR pass telemetry, compiler
allocation diagnostics, and final binary/startup evidence. Existing tools remain
the producers; the capsule is the coupled schema and cross-check gate.

```bash
uv run --no-project python tools/venv_exec.py python -B tools/analysis_capsule.py \
  --build-diagnostics bench/results/build_diag.json \
  --binary-size-json bench/results/binary_size.json \
  --startup-audit bench/results/output_startup_size_audit.json \
  --tir-fact-graph bench/results/fact_graph_app_main.json \
  --out bench/results/analysis_capsule.json
```

The capsule fails closed when the layers contradict each other, for example when
`compile_modules` contains a module outside the admitted binary-image
`known_modules` closure. Its TIR fact-graph summary surfaces schema-v3
`source_site_value_count`, file-qualified `source_site` records when frontend
source identity is available, and `allocation_ownership_fact_count`; its binary
image allocation/refcount summary consumes the generated `op_kinds.toml`
categories after frontend `borrow`/`release` aliases canonicalize to
`inc_ref`/`dec_ref`. Treat this as the preferred handoff artifact before turning
local AST, IR/TIR, allocation, or binary observations into roadmap or
performance claims.

### Cache Retention Policy

- `tools/throughput_env.sh --apply` runs `tools/molt_cache_prune.py` by default.
- Defaults:
  - `MOLT_CACHE`: `30G` max + `30` day age pruning.
- Override with env vars before running the script:
  - `MOLT_CACHE_MAX_GB=<n>`
  - `MOLT_CACHE_MAX_AGE_DAYS=<n>`
  - `MOLT_CACHE_PRUNE=0` to skip prune.

## Optimization Plan

Long-term or complex optimizations belong in their owning design: the
[performance compression ladder](design/foundation/65_perf_compression_ladder.md)
and its linked rung designs. Measured claims belong in the
[performance authority](../tools/PERF_AUTHORITY.md). Open findings belong in the
[findings ledger](agent/V1_HANDOFF_FINDINGS.md).

### Scoreboard WASM execution and artifact lifetime

The scoreboard uses `bench.prepare_molt_binary` for native, LLVM, and WASM
builds. Release-lane selection binds the guest, compiler, and runtime profiles
for direct and batch requests. WASM explicitly requests `--linked
--require-linked`; its execution image is `artifacts.linked_wasm` selected by
`artifacts.manifest`. The intermediate `output.wasm` and unrelated scratch files
never select a runnable image. The binary-size column counts the raw linked
module, including its linked runtime, in KiB; it is not a compressed deployment
bundle size or an amortized shared-runtime size.

One Node resolution per built artifact creates the canonical `wasm/run_wasm.js`
invocation. The same invocation is used for the first process, all warmups,
measured samples, and repeat passes. Each run starts a fresh Node process; “warm”
means warmed host/filesystem conditions, not a persistent V8 instance or retained
JIT module. Host Python import settings and ambient Node flags do not select guest
execution. Node warnings remain visible as host diagnostics. The runner directs
guest fd 2 to one owned capture file, reused serially by the measured-command
guard; exact guest stderr, stdout, and exit status participate in CPython parity.
Host stderr is retained in the cell log and does not become guest output.
Each WASI context owns an independent append descriptor to that admitted inode.
Guest close/renumber retires only that context's descriptor; host teardown retires
the remaining descriptors after shutdown. Split runtime/app instances cannot
retain a recycled descriptor from one another. This follows
[Node WASI's descriptor options](https://nodejs.org/api/wasi.html#new-wasioptions)
and [UVWASI's descriptor ownership](https://github.com/nodejs/node/blob/v22.21.1/deps/uvwasi/src/fd_table.c).
Linked capture retains one descriptor; split capture retains two and adds one
validated open. Ordinary public runs allocate neither capture descriptors nor
close/renumber wrappers. General subprocess redirection remains a separate
descriptor-ABI conformance obligation.


`OwnedTemporaryDirectory` owns benchmark outputs, generated profiling sources,
and native sampler output through their final consumers. Cleanup failures retain
the actual owners and original operation error; classified build failures remain
attached when cleanup itself fails. No successful timing or build transfers a
forgotten temporary directory. WASM cycle attribution is explicitly unavailable
through the native sampler; this does not block ordinary WASM timing/parity.

Costs are bounded by one manifest selection and Node probe per build, one empty
capture-file allocation per WASM artifact, and one capture truncation/read per
sample. The existing guard owns sampling and resource accounting. No guest
instruction, host-Python subprocess, recursive artifact scan, extra measurement
process, or warning filter is added. Runtime measurements and host/platform
qualification must still be established by the owning proof run; source checks
alone do not establish performance or release acceptance.

The mechanism comparison is explicit: [pyperf's architecture](https://pyperf.readthedocs.io/en/latest/run_benchmark.html#pyperf-architecture)
distinguishes worker processes from within-worker warmups and measured values.
This scoreboard measures fresh public process invocations and does not claim that
its warm phase reproduces pyperf's retained-worker semantics. [Wasmtime's fast
instantiation guidance](https://docs.wasmtime.dev/examples-fast-instantiation.html)
separates compilation, import resolution, and instance allocation. Those mechanisms
help explain engine startup costs, but do not authorize subtracting them from a
Node process measurement or introducing engine-specific tuning into this lane.
