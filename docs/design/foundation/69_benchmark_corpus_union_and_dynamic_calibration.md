> 2026-11-21 status: the Luau and Rust-source targets and the direct WASM backend named in this
> design are deleted. Shipped backends are Cranelift and LLVM; WASM builds through LLVM wasm32.
> Current authorities: `docs/design/foundation/call_anatomy.md` and `78_whole_program_type_flow.md`.

<!-- Foundation blueprint 69. The benchmark-corpus union + dynamic calibration arc:
make molt's perf gate measure a union of ALL external suites + CPython's own
regression suite + real-world code (tougher than any one), beat CPython on EVERY
backend/target/profile/arch/OS/version and approach-or-beat Codon/PyPy, and calibrate
+ measure everything (time AND memory AND footprint) dynamically per-host.
Authored 2026-06-24. Governed by DESIGN_DOCTRINE.md + the Performance Constitution
(CLAUDE.md). Feeds doc 64 (scoreboards), doc 65 (compression ladder), doc 66 (parity
oracle); stdlib sourcing/collaboration is recorded in the Monty assessment. -->

# 69 — Benchmark Corpus Union + Dynamic Calibration

## Benchmark-suite delivery roadmap

Scope: suite selection, workload/measurement contracts, result coverage and
related documentation. Compiler/runtime optimizations and new scheduling or
dashboard infrastructure are separate work. The
[V1 findings ledger](../../agent/V1_HANDOFF_FINDINGS.md) alone owns current
release status; this section defines dependencies and closure evidence.

Use typed metadata from the existing suite, application and friend authorities.
Discover files to detect inventory drift; never silently admit a new file into
the release core. Resolve one immutable selection per invocation. Acquisition
and tool probes are lazy: a metadata plan does neither. Retain each completed
coordinate in the existing incremental checkpoint instead of replacing missing
evidence with a timing or a skip reason.

| Order | Outcome and existing owner | Automated contract | Closure evidence |
|---|---|---|---|
| 1 | Selection and coverage: `bench_suites`, scoreboard, `perf_schema` | Derive plans from canonical metadata; reject missing/duplicate/unowned files; persist the selected coordinate matrix before building. Derive unrun coordinates and coverage on every checkpoint, rebuild and merge. | Metadata-only plan has no runtime/acquisition/build effects; an interruption before the first cell retains the entire plan; partial + continuation preserves exact coverage and refuses duplicate observations. |
| 2 | Trustworthy release baseline: scoreboard and `PERF_AUTHORITY` | Pin source, workload, compiler/runtime, oracle, profile and execution host. Reuse admitted products, serialize timing on a quiet host, preserve raw samples and require repeated comparisons. | Complete selected matrix, closed guards, exact output parity, stable repeated results and all current release-eligibility checks. A partial, stale or exploratory run cannot close this outcome. |
| 3 | Real applications and external suites: corpus recipes and `bench_friends` | Activate one complete existing recipe/lane at a time after source/data/invocation and an independent output oracle are bound. Keep intended catalog, executable script and friend-runner counts separate. | Full application output/state parity and measured native/WASM cells under the declared protocol. Reference-only runs, imports, catalog membership and skips remain missing coverage. Intentional AOT-policy refusals retain no score. |
| 4 | Discriminating workload coverage: existing benchmark drivers and instruction workloads | Extend declared inputs across small/large scales and semantic boundaries. Exercise direct/cross-module calls, escaping/non-escaping objects, layouts, loops, exceptions, generators and async; use applicable matched C/AOT controls and held-out inputs. | Input-bound identities, complete output parity and comparable results across scales. Inspect instructions/runtime calls separately for attribution. No compiler benchmark-name special cases or weakened Python semantics. |
| 5 | AOT product dimensions: existing compile-progress, startup, process guard and artifact producers | Select shipping target/profile coordinates from their current authorities. Keep installed application cold/edit/unchanged compilation, first-process latency, startup-to-ready, steady work, memory and artifact size separate. | Actual receipts for each named dimension, cache state and target. No first-minus-repeat startup isolation, fresh-process steady-state claim, estimated tails from a handful of samples or instrumented timing promoted to latency acceptance. |
| 6 | Continuous regression response: existing instruction signal and trunk loop | Run the existing hourly/nightly families through their declared host/lock/resource admission. Compare only compatible identities; report unmeasured/lost axes and suspected changes. Broader release timing remains a separate quiet-host run. | Repeated collected records arm the comparison; a seeded regression or lost workload is visible and actionable. A configured command or absent record is not operational coverage. |

Outcomes 1–2 establish trustworthy suite evidence. Application and workload
coverage can progress independently once that evidence contract is available;
product-dimension producers keep their own prerequisites. Outcome 6 reuses the
existing execution/retention owners rather than adding another scheduler.
Each future tranche must be independently executable, parity-qualified and
measured before it expands a release claim. Acquisition is outside timing;
reference reuse requires matching complete identities. Do not widen every
development check into a full platform matrix.

### Agent entry points

From the assigned checkout, inspect the current plan before provisioning:

```bash
uv run --no-project python tools/venv_exec.py python tools/perf_scoreboard.py --plan
uv run --no-project python tools/venv_exec.py python tools/perf_scoreboard.py --set applications --plan --plan-format json
uv run --no-project python tools/venv_exec.py python tools/perf_scoreboard.py --set core --shard 0/4 --plan
```

The compact plan is for agent decisions; JSON is the complete machine contract.
Both derive from the same selection that measurement consumes. An explicit
benchmark list narrows that invocation, not the canonical release denominator.
Shard coordinates retain the original set/membership contract through merge.
Do not treat a plan as acquisition, support, a successful run or a measurement.

Run the canonical command in [the performance authority](../../../tools/PERF_AUTHORITY.md)
for release evidence. Use existing `--rebuild-summary` or `--merge` only on
compatible current-schema observations; neither operation invents measurements,
upgrades historical evidence or changes its selected scope. Unrun coordinates
remain explicit and prevent release qualification.
Unsharded partial merges require both `--no-gate` and
`--allow-nonauthoritative` and retain nonauthority. Shard merges still require
every declared shard and member exactly once; incomplete shard checkpoints
remain diagnostic observations.

Design references: [LLVM test-suite](https://llvm.org/docs/TestSuiteGuide.html)
separates small kernels, whole programs, output checking, execution, compilation
and size; [pyperf](https://pyperf.readthedocs.io/en/stable/run_benchmark.html)
distinguishes worker processes, discarded warmups and timed values;
[ASV](https://asv.readthedocs.io/en/stable/writing_benchmarks.html) keeps
parameterized inputs and setup outside the timed operation. Reuse those
principles through Molt's existing producers; suite registration alone inherits
none of their measurement guarantees.

### Optimization and correctness signals

Use the existing scoreboard as a compact evidence inbox before choosing a fix:

```bash
uv run --no-project python tools/venv_exec.py python tools/perf_scoreboard.py --signals /path/to/board.json
uv run --no-project python tools/venv_exec.py python tools/perf_scoreboard.py --signals /path/to/board.json --signals-format json --signal-limit 20
```

This read-only projection validates retained evidence without provisioning or
running a workload. It returns at most eight ranked items by default, with total
and omitted counts. Each item carries a typed kind, severity, confidence and
action, its coordinate, a concise finding and the retained JSON/log pointer.
The header names the source and methodology; `--expected-source` requires an
exact recorded source match. Snapshot evidence never proves live-main status. A partial projection carries
its `run_state` and directs every item, including a limit-one qualification
item, to inspect the existing run owner or confirm closure before scheduling.
It does not infer a process is live or dead from the checkpoint.

| Signal | Evidence boundary | Next useful work |
|---|---|---|
| Correctness mismatch | Checked, stable CPython comparison reports different observable output | Reproduce the admitted input and minimize a differential counterexample; preserve the oracle |
| Build/runtime diagnostic | A retained failure exists; reference, guard and policy refusals keep their own scope | Inspect the linked failure before assigning a product defect; never widen the verified subset for a benchmark |
| Qualified performance loss | Authoritative snapshot, coherent source/locked methodology, successful subjects and exact parity, quiet/stable observations, consistent repeated evidence and CI wholly below the CPython floor | Obtain an independent application profile, inspect generated work/runtime calls and compare interleaved changes before attributing a cause |
| Qualification gap | Exploratory, noisy, stale or internally insufficient measurement | Repair admission or repeat the selected coordinate on a quiet host |
| Coverage gap | A declared coordinate has no observation | Execute the missing selected cell; retain failure or parity evidence before timing |

Priority expresses evidence and observed loss, never estimated engineering gain.
Attribution metadata remains a hypothesis. A single board cannot establish a
change over time; historical regression/bisection needs matching source-tool-
workload-host/protocol comparison identities through the existing authorities.
Time, allocation, memory, size and compile/edit costs remain distinct dimensions.
Do not turn every quiet-host obligation into an inner development-loop gate.

The action loop is evidence → smallest useful reproduction/profile → shared
compiler/runtime correction → affected differential proof → compatible held-out
application measurement → retained receipt and ledger update. An automated
projection directs work; only observed proof closes a finding. The distinction
between unstable data and significant differences also follows
[pyperf's analysis interface](https://pyperf.readthedocs.io/en/stable/cli.html).

### Result analysis and data workloads

Keep retained scoreboard JSON and source-bound receipts as the evidence
authority. Query views and analytical exports are derived, reproducible
projections; they cannot qualify a stale, partial or incompatible observation.

| Tool/format | Preferred role | Admission and cost boundary |
|---|---|---|
| SQLite | Incremental local lookup/index over admitted receipt identities and typed coordinates | Ingest only new closed identities transactionally; rebuild the index from retained evidence. No parallel authority or per-sample database write. |
| Parquet | Typed columnar export for larger historical comparisons and sharing | Retain schema/methodology/source/tool/workload/target/profile identities and explicit null/missing states. Export sealed partitions incrementally, outside sample timing. |
| DuckDB | SQL exploration directly over retained JSON or derived Parquet | Push filters/projections before materialization; compare compatible coordinates only. Return compact summaries with evidence pointers, not full repeated board dumps. |

For application coverage, SQLite transactions/queries and DuckDB/Parquet
pipelines are useful candidate workloads through the existing recipe and
source-built extension authorities. Pin real inputs and full result/state
oracles; report native engine work separately from compiled Python
orchestration. Registration or a CPython-only run is not Molt qualification.

Admit an index/export implementation only for a measured recurring query or
retention cost; reuse existing producers and add no mandatory storage dependency
to planning or measurement. The current tranche changes no result-store format.
Primary references: [DuckDB JSON](https://duckdb.org/docs/data/json),
[Parquet pushdown](https://duckdb.org/docs/stable/data/parquet/overview), and
[SQLite JSON table functions](https://www.sqlite.org/json1.html).

## Executable portfolio and optimization order

Correctness, deterministic behavior and CPython conformance precede performance.
Compiled user-program execution is the primary performance objective; compiler,
developer-loop and gate latency remain explicit engineering objectives. Optimize
the full path a user experiences, using application evidence to select structural
work across frontend, typed IR, code generation, runtime, ABI, operating system,
linking and deployment. A faster diagnostic kernel does not establish an
application improvement.

The implementation currently falls short of this document's proposed union:

- `tools/bench_suites.py` supplies the runnable core, predominantly kernels,
  components and internally generated application proxies. The corpus catalog
  now also supplies explicit HTML5lib and SQLGlot application recipes through
  `tools/benchmark_applications.py`. Other catalog rows remain intent, not
  runnable, supported or measured coverage. The
  [69A catalog](69A_benchmark_corpus_catalog.md) is research intent, not the
  corpus.
- `bench/friends/manifest.toml` has explicit deferred Molt lanes, including
  pyperformance. Reference-only execution cannot qualify those lanes. Full/group
  pyperformance commands fail when a selected workload errors; explicit runner
  capability refusals retain skipped rows. Skips still mean missing coverage.
- The pyperformance adapter replaces upstream Runner process/calibration
  behavior. A fingerprint of `None` or a time-function marker proves no semantic
  output. Application qualification needs an independent observable oracle.
- The scoreboard's repeated "warm" samples start fresh processes. They measure
  fresh-process latency on a warmed host, including imports, initialization,
  input preparation and output. They do not measure in-process steady state;
  first-minus-later process latency does not isolate process startup.
- `tools/bench_evidence.py` admits either a local Python source closure or a
  complete declared project through the existing source-package seal. The
  sealed shape binds package/resources, data, project configuration, provenance,
  complete output oracle and invocation. Producers use its execution layout,
  environment and cwd; current comparison/history consumers require workload v2.
  This captures declared inputs, not arbitrary ambient reads or loaded bytes.
  Historical source-only receipts retain their original scope and schema.

Use one executable portfolio contract through the existing scoreboard and
friend runners. Application selection and acquisition now derive from the
existing catalog; the diagnostic core and friend-suite selections retain their
different existing protocols. Migrate each remaining family completely rather
than presenting the catalog as an implemented union. Each descriptor needs
workload kind (kernel, component, proxy or application), producer, immutable
sources/dependencies/data, scales, invocation, independent output oracle,
measurement protocol and applicability. Report intended, executable, attempted,
parity-qualified and measured coverage separately. Keep blocked and unrun cells
in the intended denominator; do not invent a skip reason from a slow or failing
execution. Do not gate or score the catalog as if it were already implemented.

The first application tranche uses unmodified html5lib 1.1 for complete-document
HTML5 parsing/serialization and SQLGlot 30.24.0 for TPC-H parse/transform/emit.
Package and dataset archives are size/digest pinned in the catalog. SQLGlot's
input comes from pyperformance 1.14.0; this modern package variant is distinct
from upstream's historical `sqlglot_v2` recipe, which pins SQLGlot 4.6.0. Do not
relabel or compare their results as the same workload.

Drivers emit complete trees/ASTs and generated SQL, never expected-output files
or timing-marker checksums. Explicit CPython oracle generation records full
expected stdout; each measured reference must match it before guest parity can
qualify timing. Upstream expected-case coverage remains a separate conformance
obligation. Current application qualification and remaining failures belong to
[V1-07](../../agent/V1_HANDOFF_FINDINGS.md).
The pinned HTML package imports `six`, whose source `exec` call encounters
Molt's intentional AOT policy boundary. Retain that diagnostic without a score;
do not patch the package, special-case its name or broaden eval/exec support.
Missing implementation inside the verified subset remains engineering debt.
A Flask application remains blocked until its server, request trace, database
and response/state oracle are qualified.

### Application driver ladder

This ladder is the authority for which applications drive compiler work and in
what order (owner decisions, 2026-12-06). The flagship witnesses of
[HF-784](../../agent/V1_HANDOFF_FINDINGS.md) take their order from it. Each rung
adds one named capability. A rung is runnable only when its driver has an
execution row: a `[benchmark.execution]` table in `bench/corpus/registry.toml`,
read by `tools/benchmark_applications.py`. Parity and measurement stay separate
states, as above.

| Rung | Drivers | Capability the rung adds | Runnable now |
| --- | --- | --- | --- |
| 1 | pyperformance pure-Python set | Whole programs over the core language and builtins | Friend lane only (`bench/friends/manifest.toml`); no execution row |
| 2 | SQLGlot; mypy as candidate (69A, interpreter/compiler workloads) | A large pure-Python package: deep recursion, megamorphic dispatch, allocation | SQLGlot yes; mypy no (`mypy_self_check` has no execution row) |
| 3 | stdlib CLI tools: `tomllib`, `json`, `argparse`, `re` | CPython's own stdlib source compiled as the program, with real files and arguments | No |
| 4 | sans-IO network: h11 and the stdlib HTTP server | Sockets, the HTTP protocol state machine and the server loop | No |
| 5 | small C extensions: markupsafe speedups, one JSON extension | Source-built extensions through the C-API | No |
| 6 | stock NumPy, then pandas | Large upstream extensions and data custody | No |
| 7 | Django, then Flask | A full web framework with templates, routing and a database | No |

Admission rule. A candidate joins a rung only after a census of its `exec`,
`eval`, `compile`, `FunctionType`/`CodeType` and computed-import call sites.
Each site gets one class: staged (source fixed at build time), static (a
literal the compiler can resolve), dynamic (source known only at run time),
import selection (a computed import that picks among known modules), parse
only (the source is validated, never run) or unclear. Record the counts here.

Census, reviewed 2026-12-06. Corpora: CPython 3.14.10 `Lib` without tests;
the Flask witness stack (flask 3.1.3, werkzeug 3.1.8, jinja2 3.1.6, click
8.4.2, itsdangerous 2.2.0, blinker 1.9.0, markupsafe 3.0.3); SQLGlot 30.24.0;
Django 6.1.2.

| Corpus | Sites | Staged | Static | Dynamic | Import selection | Parse only | Unclear |
| --- | ---: | ---: | ---: | ---: | ---: | ---: | ---: |
| CPython Lib | 119 | 5 | 6 | 73 | 23 | 3 | 9 |
| Flask stack | 20 | 4 | 0 | 14 | 2 | 0 | 0 |
| SQLGlot | 8 | 0 | 0 | 3 | 5 | 0 | 0 |
| Django | 47 | 0 | 0 | 20 | 27 | 0 | 0 |

Census limits. The census matches call sites by name. It does not catch
aliases, `getattr(builtins, "exec")`, or descriptor routes such as six's
`exec_`. Its counts are a floor.

- Flask is the last rung, not a gate. Werkzeug compiles generated code for
  every route at startup, and Jinja for every render: staged sites. The stack
  also has 14 dynamic sites under
  [contract 0216](../../spec/areas/compat/contracts/dynamic_execution_policy_contract.md).
  Jinja templates compile ahead of time (the static template witness below);
  scope does not grow past the verified subset for this rung.
- html5lib (the first application tranche) reaches `exec` through `six`. Its
  diagnostic stays, with no score.
- Unverified candidates, with no census and no execution row: tomli,
  packaging, sqlparse, mistune, Pygments, h2, wsproto, ujson or orjson, and
  regex.

### P0 delivery workloads

These are rungs 2, 6 and 7 of the [ladder](#application-driver-ladder); the
ladder owns their order. The first production application is the existing
SQLGlot workload. Require an
installed native and Wasm build with pinned dependencies and independent output,
ordinary cold and edited compilation, useful refusal diagnostics, and installed
artifact upgrade and recovery. The Python Developers Survey identifies NumPy and
pandas as commonly used data tools and shows substantial Flask use. These are
delivery targets with their own declared coordinates.
[PSF and JetBrains Python Developers Survey](https://lp.jetbrains.com/python-developers-survey-2024/)

| Workload | First deliverable | Compiler and runtime evidence |
|---|---|---|
| NumPy | A compiled numerical data-preparation CLI using the upstream package | Recreate the current-contract native extension seal. Check dtype and shape coercion, contiguous and strided views, ownership, exceptions, and explicit floating-point comparison rules. Measure Python orchestration separately from library kernels. |
| pandas with NumPy | The same CLI reads a real dataset, filters, joins, groups and writes a deterministic report | Check exact schema, nulls, ordering, output and failure behavior. Exercise NumPy and pandas extensions, and prove package and data custody with the installed compiler. Add Arrow or Parquet when the actual extension/deployment coordinate is admitted. |
| Flask with Jinja | An upstream Flask application with routing, JSON and a rendered HTML response | Qualify real HTTP status, headers, response bytes, escaping, error handling and shutdown. Use the stock pinned Flask stack to find compiler and stdlib defects. Run the ordinary runtime template path as a separate compatibility case. |

Use Jinja's existing `Environment.compile_templates` and `ModuleLoader` interfaces
for a deployment with a bounded template set. Configure the build from the
application's real Jinja environment. Admit the generated Python modules along
with the application. Supply them by an application-level loader integration
with stable names and pinned source, options, extensions and filters. Validate
the include and inheritance closure, resolved template identity, escaping,
undefined behavior and custom filters. Jinja can generate calls or imports
that still need compiler support. Compile the generated modules in Molt and
prove their closure before calling the result standalone.
[Flask and Jinja integration](https://jinja.palletsprojects.com/en/stable/integration/) ·
[Jinja compilation and loaders](https://jinja.palletsprojects.com/en/stable/api/#jinja2.Environment.compile_templates)

The static template witness and unmodified runtime-template compatibility
witness own different admission claims. If a template name or source can be
supplied dynamically, prove its bounded set or report a source-located refusal
under the existing dynamic-execution contract. Keep the optional application
integration outside Flask and Jinja. Generalize source/package admission,
generator and exception support, and standard-library fixes in their existing
owners. Preserve upstream packages and C-API/ABI-based interoperability.

SQLAlchemy with SQLite is an adjacent database witness for ordinary driver,
transaction and row behavior. Track async tests that need greenlet separately
under HF-612. Framework and Arrow interoperability candidates expand after
the P0 workloads reach the installed product. A benchmark claim identifies
which work ran in compiler-generated code and which work ran in an external
library. [SQLAlchemy engine tutorial](https://docs.sqlalchemy.org/en/20/tutorial/engine.html) ·
[NumPy C API](https://numpy.org/doc/stable/reference/c-api/) ·
[Arrow C data interface](https://arrow.apache.org/docs/format/CDataInterface.html)

This tranche is a starting point, not representative coverage of all Python:

| Dimension | Representative work and required evidence | Existing execution/measurement owner |
|---|---|---|
| Documents and developer tools | Real HTML/template inputs; SQL and source projects; complete output and diagnostics | Corpus/friend producers, scoreboard, `bench_evidence.py` |
| Services, storage and IO | Real HTTP request mixes, transactions, file/stream processing; response and persisted-state parity; backpressure and failure paths | Existing friend/application and process-custody runners |
| Scientific and ML programs | Unmodified source-built packages, actual arrays/models/checkpoints, numerical/accuracy oracle; separate native-library/device work from Python orchestration | NumPy/SciPy/tinygrad friend lanes; their C-ABI and device authorities |
| Runtime and generated code | Dispatch/inlining, typed operations, layouts, allocation/RC/GC and execution-context costs; threads/processes, contention, cancellation and correctness | Existing runtime profilers and typed IR/codegen tools; kernels remain attribution controls |
| Startup and deployment | Installed native/WASM artifacts, imports and data; startup-to-ready separately from steady work; cold/warm storage conditions | Build observations, admitted execution hosts and deployment tests |
| Memory and footprint | Peak process-tree memory, peak live heap, allocation/RC counts, code and package size; retained memory during sustained work | Existing process guard, profile epochs and artifact observations |
| Compilation and linking | Small and real multi-module programs; cold, unchanged and edited builds; phase time, rebuilt units, cache decisions, serialization/bytes and process count | `dx_build_timer`, CLI build diagnostics and backend/link telemetry |
| Edit/test and gates | Real edits and affected proof cells; dependency critical path, queue time, fixture/provisioning work, CPU/memory/IO budgets and unchanged reuse | Managed proof plan, gate receipts and landing queue |

For each workload, keep target OS/architecture/ABI, Python oracle, backend,
guest/compiler/runtime profiles and concurrency mode explicit. Native, LLVM and
WASM cells, shipped profiles and installed artifacts require their own evidence.
Record gaps without declaring untested cells unsupported. Compare matching Molt
baselines and applicable leading implementations only under equivalent semantics.

Measure fresh-process latency, startup-to-ready, steady-state throughput/tails,
memory, allocation, size and compiler/gate costs as distinct protocols. Retain
raw observations and quantify uncertainty; do not call a few samples a reliable
p95. Run profiling/instrumentation separately from latency acceptance. Select a
small diverse application set for changes that affect it, then schedule broader
qualification by actual obligations. Do not serialize every workload behind every
edit or duplicate producers and proof owners. Acquire/seal inputs once outside
sample intervals; reuse a reference only when its complete identities match.

Rank work by measured application impact, frequency and confidence, balanced
against engineering/proof cost. Fix shared causes through complete typed
contracts, and reassess the application critical path after landing. A release
finding closes only when its full named obligation is satisfied.

The design follows [pyperformance's whole-application emphasis](https://github.com/python/pyperformance),
[LLVM test-suite's whole programs, reference outputs and compile/size metrics](https://llvm.org/docs/TestSuiteGuide.html),
and [ASV's parameterized inputs and setup/timing separation](https://asv.readthedocs.io/en/stable/writing_benchmarks.html).
Use those practices through Molt's existing authorities; adding a second harness
would not fix missing application producers or oracles.

The remaining sections describe the target design, not completed qualification.

> **Faster than CPython on EVERY benchmark × backend × target × arch × OS × profile ×
> Python version; approaching or beating Codon and PyPy where their models apply.**
> Measure a UNION of every available suite + CPython's own regression suite +
> real-world code (tougher than any single one), each engine on ITS OWN suite with ITS
> OWN methodology, across all backends/profiles — and measure time AND memory AND
> footprint, calibrated dynamically per host. Cross-platform, cross-arch, and
> cross-version are the DEFAULT posture (version-gated), not opt-in lanes.

## 0. Posture — extend the mature subsystem, do NOT rebuild it

This is a *calibration + coverage + dimensioning* arc on top of substantial existing
tooling. The foundation to build on (verified 2026-06-24):

| Existing | Role | State / gap |
|---|---|---|
| `tools/bench.py` | warm multi-engine throughput (molt vs CPython/PyPy/Codon/Nuitka/Pyodide auto-probed); mean+min+variance | works; corpus = molt-authored micros |
| `tools/bench_friends.py` + `bench/friends/manifest.toml` | the "beat them on their OWN suite" harness; per-suite × per-runner lanes; git source-custody; `semantic_mode` | **framework exists; external suites STUBBED** |
| `tools/pyperformance_adapter.py` | pyperformance lane | **smoke subset only (`nbody,fannkuch`)** |
| `tools/perf_scoreboard.py` | warm/cold verdict board (benchmark×target×backend×profile) | swarm's ACTIVE lane (coordinate hooks) |
| `tools/perf_inner_repeat.py` | inner-loop repeat | stability primitive to extend (adaptive CI) |
| `tools/output_startup_size_audit.py` | cold-start matrix (same_path / page_cache_cold / cold_first_sighting) | sophisticated cold model already |
| `bench/scoreboard/cold_start_budget.json` | per (backend,profile) cold tax budget | **STATIC, macOS-seeded (380ms) — the Windows false-red root** |
| `tools/suite_honesty/` | down-only ratchet; `semantic_mode`; **per-(backend × CPython-version) dimensioning** | reuse the tier + version dimensioning for cross-engine + cross-version fairness |
| `safe_run.py` RSS poll | per-run peak RSS | **reads 0 on Windows — memory dimension broken there** |

Gaps this arc closes: corpus is molt micros not the standard suites; friend suites
disabled/unpinned/under-adapted; calibration is a static macOS constant not
host-dynamic; quiescence is Unix-only (false `UNSTABLE` on Windows); memory (RSS) is
unmeasured on Windows; boards are native/release-fast only, not the full
backend×target×profile×arch×OS×version matrix; no regrtest / real-world corpus.

## 1. The union corpus ("tougher than all")

**Canonical-benchmark registry** (`bench/corpus/registry.toml`, NEW): one entry per
*canonical* benchmark → `{id, source_suites[], category, parametrized sizes,
semantic_tier_by_engine, version_gates}`. Dedup across suites (nbody / fannkuch-redux
/ spectral-norm / mandelbrot recur in pyperformance + Codon + PyPy + Benchmarks Game →
ONE canonical entry tagged with every source). The union = **every suite's benchmarks
∪ molt-stress cases** (programs that broke molt — `bench_sum` large-int, resurrection,
exception-heavy, megamorphic dispatch). "Tougher than all" = superset coverage + the
hardest case per category + size parametrization (a win must hold across scales).

**Speed-suite sources** (each a `bench_friends` adapter): pyperformance (full ~60),
`pypy/benchmarks`, Codon numeric kernels (exaloop/codon), the Computer Language
Benchmarks Game (nbody, fannkuch-redux, spectral-norm, mandelbrot, fasta,
k-nucleotide, regex-redux, binary-trees, reverse-complement, pidigits), pyston, and
the existing molt micros. **Full external catalog: appendix A (corpus-research).**

**Correctness + stress corpora (first-class, beyond speed micros):**
- **CPython's own regression suite** — `Lib/test` run through `libregrtest`/`regrtest`.
  Simultaneously the ultimate **parity oracle** (the whole language + stdlib at scale,
  the exact tests CPython holds itself to) and a **stress corpus** (long-running,
  allocation-heavy, adversarial). molt must run it GREEN per Python version
  (version-gated) and, where timed, faster than CPython. Feeds the differential oracle
  (doc 66) + the memory/stress dimensions (§3a).
- **Real-world Python applications** — real packages/apps and their own test suites
  (web frameworks, data/scientific stacks, CLIs, async services). The workloads micros
  miss: large imports, real allocation patterns, breadth of stdlib, sustained load.

**Semantic tiers** — reuse `suite_honesty`'s vocabulary per engine: `runs_unmodified`
/ `requires_adapter` / `unsupported_by_molt`. CPython = universal oracle (all); Codon =
statically-compilable subset, semantics **non-drop-in** (mark, never a win/loss on
divergent cases); PyPy = pure-Python dynamic. A comparison is a win/loss ONLY where
both engines are semantically equivalent on that benchmark — otherwise "non-equivalent."

## 2. The adapter model (suite-agnostic) — extend `bench_friends`, don't fork it

Each external suite is ALREADY a `manifest.toml` entry with per-runner lanes. Make each
real: (1) **pin** an immutable `repo_ref` (pyperformance `1.14.0`; `pypy/benchmarks` +
`codon` need pinned commits — appendix A); (2) **adapt** — complete the thin adapter so
it maps the suite's benchmarks to molt-runnable + reference-runnable form and runs molt
AND the reference engine with the SUITE'S OWN methodology (pyperf for pyperformance; the
suite's own driver for pypy/codon), emitting cells into the unified scoreboard;
(3) **enable** with source custody (already enforced: pinned ref, clean-tree, no
runner-created artifacts). `pyperformance_adapter` exists (extend past smoke);
pypy/codon adapters follow the tinygrad/numpy adapter pattern already in tree.

**"Beat them on their own suite"** = molt's number > the reference engine's number on
the reference's OWN benchmark, with the reference's OWN methodology — the honest,
unimpeachable claim — only where semantics are equivalent.

## 3. Dynamic + sophisticated calibration (a first-class subsystem)

**NEW `tools/perf_calibration.py`** — calibration is its own module that
`perf_scoreboard.py` *consumes* (a thin hook), so the logic is not buried in the swarm's
active board file.
- **Host fingerprint** keys ALL calibration: `{os, arch, cpu_model, physical/logical
  cores, ram, freq governor/turbo, python_version}`. Persisted to
  `bench/scoreboard/host_calibration/<fingerprint>.json`. A budget from a different host
  is never silently applied.
- **Cold-start budget — per-host dynamic.** Replace the static macOS 380ms seed with a
  calibration step: measure the host's irreducible cold-start (minimal program, N cold
  runs via the `cold_first_sighting` model) → `budget_ms = host_floor + workload_margin`.
  v0 stays "current measured baseline" (council ruling A) — but PER HOST. Recalibrate on
  `--recalibrate` or fingerprint change. (Resolves the 6 Windows `FAIL_COLD_BUDGET` false
  reds: ~1000ms Windows first-run page-in is the host floor, not a regression; the
  footprint lever (doc 62) attacks the floor, the budget bounds regression from it.)
- **Cross-platform quiescence (sophisticated).** Replace `pgrep`/loadavg as the only
  authority (Unix-only; fail-closed → false `UNSTABLE` on Windows) with a
  cross-platform calibration probe. The first landing stays zero-dependency:
  stdlib/ctypes on Windows/macOS/Linux, competing-process detection everywhere, and
  explicit "uncertified" output when a host lacks a load primitive. Not binary
  fail-closed: report the measured contention; gate a *promotion to RED* on
  quiescence, never a measured WIN (load only slows molt — a win under load is
  conservative).
- **Adaptive sampling + CI (pyperf-grade).** Auto-calibrate inner-loop count to a target
  per-sample duration (extend `perf_inner_repeat`); adaptive repeats until the CI
  half-width < threshold (or a max cap); warmup detect+discard; outlier handling; report
  **median + CI + CV**. Resolve `UNSTABLE` by sampling more, not flagging. (No optimizing
  from a noisy red; classify GREEN/RED only when the CI clears the threshold.)

## 3a. The full matrix — every backend × target × arch × OS × profile × version × dimension

**The bar (non-negotiable).** molt must be **faster than CPython on EVERY benchmark in
the union, on EVERY backend (native / LLVM / WASM / Luau), EVERY target + arch (x86_64,
aarch64, wasm32), EVERY OS (Windows / macOS / Linux), and EVERY profile (dev-fast,
release-fast, release-output)** — and **approaching or beating Codon** (AOT static-subset
north star) and **PyPy** (dynamic reference) on the classes their models fit. No cell is
exempt; a single sub-1.00× CPython cell on any axis is a contract violation, not "later."

**Cross-platform, cross-arch, cross-version — BY DEFAULT (version-gated).** Matrix axes
explicitly include OS, arch, and Python version (3.12 / 3.13 / 3.14). Parity AND perf
expectations are **dimensioned and gated by Python version** — molt targets exact CPython
semantics per version; a 3.13/3.14-only behavior (or a removed 3.12 one) is an explicit
**version gate**, never a silent mismatch. Reuse `suite_honesty`'s per-version
dimensioning + the doc-66 oracle's version axis. A board cell is valid only for the
`(os, arch, python_version)` recorded in its provenance + host fingerprint (§3). Default
posture, not an opt-in lane.

**Multi-dimensional measurement (time AND memory AND everything).** Every cell records,
beyond wall-time:
- **time:** warm (steady-state engine) + cold (end-to-end), median + CI (§3).
- **memory:** **peak RSS** + **allocation count/bytes** + live-object high-water (the
  runtime's versioned `MOLT_PROFILE` feedback dealloc/alloc counters). Memory is a first-class **gated
  dimension** — a regression here is a `DIMENSIONAL` loss reported honestly, never hidden
  behind a warm-time win.
- **footprint:** binary size, compile time, cold-start tax (doc 61/62 levers).
- **stress:** sustained / large-input / long-running / memory-pressure variants (regrtest
  + real-world + sized stress cases) — molt must hold its lead under load, not just warm.

**Harden memory measurement cross-platform (a found gap).** The native board reported
`RSS = 0` on Windows — `safe_run.py`'s poll does not capture peak there. Fix in the
calibration subsystem (C4): uniform peak-RSS with Windows `GetProcessMemoryInfo` plus
a Job Object process-tree peak, `ru_maxrss` on macOS, `/proc/<pid>/status` `VmHWM` on
Linux, and the runtime's allocation counters. Memory measured identically on every
OS, or it is not a gate.

## 4. Integration into the five scoreboards + CI

The union feeds all five boards (doc 64) across the full matrix (§3a). Dynamic
calibration (§3) makes them cross-platform-trustworthy (no false reds; CI-backed
verdicts). CI (`tools/ci_gate.py`, swarm's lane) gates on the union with host-calibrated
budgets. Every cell carries: `benchmark → canonical id → source suite → backend → target
→ arch → os → profile → python_version → CPython/PyPy/Codon ratio (cold AND warm, median
+ CI) → peak RSS → allocs → size → compile → cold tax → semantic tier`.

## 5. Decomposition (executable, parallel, each a green measured landing)

**Calibration substrate (new module + thin coordinated hooks):**
- **C1** `perf_calibration.py`: host fingerprint + per-host cold-budget calibration; migrate `cold_start_budget.json` to host-keyed. *(coordinate the `perf_scoreboard.py` hook with the swarm.)*
- **C2** cross-platform quiescence via the calibration probe (replace the Unix-only
  probe; keep the first landing zero-dependency and fail-open as uncertified when a
  host cannot expose a load primitive).
- **C3** adaptive sampling + CI (extend `perf_inner_repeat`); board reports median+CI+CV.
- **C4** multi-dimensional measurement: uniform cross-platform peak-RSS (Windows
  process/job peak, macOS `ru_maxrss`, Linux `VmHWM`) + alloc counters +
  size/compile/cold per cell — fixes the Windows `RSS=0` gap; memory becomes a gate.
- **C5** the cross-`(os, arch, python_version)` matrix runner + version gating across native/LLVM/WASM/Luau × profiles (reuse `suite_honesty` version dims + the doc-66 oracle).

**Corpus union (extend `bench_friends`; mostly new adapters — non-colliding):**
- **R** the canonical-benchmark registry (`bench/corpus/registry.toml`) + dedup + semantic tiers + version gates.
- **S1** pyperformance: full adapter (past `nbody,fannkuch` smoke) + enable.
- **S2** `pypy/benchmarks`: pin + adapter + enable.
- **S3** Codon numeric kernels: pin + adapter + enable (mark non-equivalent semantics).
- **S4** Benchmarks Game kernels: vendor (permissive) + register.
- **S5** real-world application workloads + their test suites.
- **S6** regrtest corpus: CPython `Lib/test` via `libregrtest`, version-gated — parity-at-scale + stress (memory, long-running).

**Stdlib sourcing + collaboration:** the Monty (Pydantic) Rust-interpreter
reuse decision is recorded in
[`monty_stdlib_collaboration_assessment.md`](monty_stdlib_collaboration_assessment.md).

Sequencing: C1–C3 (calibration substrate) → C4 (memory/dimensions) → C5 (full matrix +
version gating) → S1 (pyperformance, CPython reference, already pinned) → S6 (regrtest —
the parity+stress backbone) → S2/S3 (PyPy/Codon references) → S4/S5. R grows as each
lands. **Every landing runs its cells across ALL backends × targets × profiles ×
(os,arch,version) — a native-only green is not a landing.**

## 6. Invariants (constitution + doctrine)

Quiescent, repeated, attributed, classified — every claim. Cold AND warm. Time AND
memory AND footprint. CI, not vibes. Faster than CPython on every cell of the full matrix;
non-equivalent semantic models marked non-equivalent, never a win/loss. One canonical
registry (no duplicate benchmark truth). Host-fingerprinted + version-gated (no cross-host
or cross-version bleed). A suite is "integrated" only when molt is measured against the
reference engine on the reference's own benchmarks with the reference's own methodology,
across the full matrix — and a "win" is claimed only where semantics are equivalent.

## Appendix A — corpus-research catalog
The complete external-suite landscape — full pyperformance v1.14.0 inventory (~120 IDs),
CLBG kernel roots, PyPy/Pyston/Codon suites, the NPBench/numba scientific tiers,
web/serialization/async axes, the hard/stress + ML (tinygrad/DFlash) corpus, per-suite
methodology, the cross-suite **dedup map**, the three **Codon-non-equivalent zones** (bignum,
Unicode, C-semantics numerics — never scored as wins/losses), and **pinned `repo_ref`s +
licenses** (all vendorable except PyPy per-benchmark and Codon current-Apache) — is
**[69A_benchmark_corpus_catalog.md](69A_benchmark_corpus_catalog.md)**. It seeds the registry
`R` and the adapters `S1`–`S6`.
