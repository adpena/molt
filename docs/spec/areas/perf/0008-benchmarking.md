# Molt Benchmark Plan

## 1. Methodology
- **Baselines**. Record the exact CPython oracle and target Python minor using the
  [verified subset contract](../compat/contracts/verified_subset_contract.md).
  The current targets are Python 3.12 through 3.15. Compare optional PyPy,
  Codon, Imre, Nuitka and Pyodide in their supported coordinates when the same
  workload and observable result can be established. Use independently written
  C references for primitive cells with equivalent operations.
- **Environment**:
    - macOS arm64 (M1/M2/M3)
    - Linux x86_64 (Ubuntu 22.04)
- **Metrics**:
    - **Wall clock time**: Total execution time.
    - **CPU Cycles / Instructions**: Using `perf` (Linux) or `instruments` (macOS).
    - **Peak RSS**: Max memory usage.
    - **Startup Time**: Time to first instruction.
    - **Binary Size**: Stripped native executable size.

## 2. Benchmark Suites

### A. Micro-benchmarks
- `fib`: Recursive Fibonacci (integer math + function calls).
- `list_ops`: Repeated appending and sorting (collection overhead).
- `string_concat`: Building large strings (memory allocation + UTF-8).
- `dict_lookup`: Hot-path dictionary access.
- `sum_ints`: Reduction over 10M ints (vectorization target).
- `dot_ints`: Dot product over 10M ints (vectorization + memory bandwidth).
- `bytes_find`: Scan 100MB bytes for sentinel (SIMD scan target).

### B. Service Benchmarks
- `structured_parse`: Parsing 10MB of nested MsgPack/CBOR (serialization cost; JSON tracked for compatibility).
- `http_hello`: Minimal async HTTP server (concurrency + I/O).
- `db_hydration`: Mapping 10,000 DB rows to objects (ORM-like overhead).

### C. Pipeline Benchmarks
- `data_transform`: Filter/Map/Reduce on 1M records.
- `uuid_gen`: Generating and formatting 1M UUIDs.
- `log_scan`: Line-by-line parse + reduce (loop hot path, branch-heavy).

## 3. Reporting
- Automated generation of Markdown tables and graphs in `docs/benchmarks/`.
- Regression alerts in CI.
- `tools/bench.py` writes JSON results under `bench/results/` and supports baseline comparisons via `bench/baseline.json`.
- `tools/bench.py --script <path>` (or `molt bench --script <path>`) benchmarks a custom script outside the curated suite.
- `tools/bench.py` runs warmup iterations (default 1, or 0 for `--smoke`) and records Molt compile time in `molt_build_s` separate from `molt_time_s` run time.
- `tools/bench_individual.py` follows the same warm-throughput default
  (`--warmup 1`) for focused local slices and records discarded warmup samples
  separately from measured samples. Use `--warmup 0` only when deliberately
  labeling a cold-first-run measurement. `--isolate-daemon` is
  current-session/explicit-socket scoped, preserves foreign-session backend
  daemons, and records daemon custody events under
  `<lane scratch>/bench/daemon_custody.jsonl` (`molt.dx.scratch_root`).
- `tools/bench_wasm.py` uses the same warmup defaults and records wasm compile time in `molt_wasm_build_s`.
- `tools/bench_report.py` combines native and WASM benchmark JSON into the detailed report at `docs/benchmarks/bench_summary.md` and can also refresh the concise generated benchmark summary block in `docs/spec/STATUS.md`.
- Install optional benchmark deps with `uv sync --group bench --python 3.12`.
- Capture CPython version baselines by running the harness under each interpreter:
  `uv run python3 tools/bench.py --json-out bench/results/bench_py312.json`,
  `uv run --python 3.13 python3 tools/bench.py --json-out bench/results/bench_py313.json`,
  `uv run --python 3.14 python3 tools/bench.py --json-out bench/results/bench_py314.json`.


## 4. Generated-code quality

Use the [performance authority](../../../../tools/PERF_AUTHORITY.md) for measured
results and the [corpus catalog](../../../design/foundation/69_benchmark_corpus_union_and_dynamic_calibration.md)
for workload and oracle custody. The generated-code protocol extends these
owners. Compiler self-build, application compilation and guest execution have
separate clocks.

### Start from a real regression

Compare the existing supported corpus with pinned CPython before promoting
wider ecosystem performance claims. Rank each workload by relative guest
slowdown and by absolute guest CPU used above the baseline. Investigate both
lists. Keep startup and steady-state results separate. Treat an uncertain
result as unresolved and retain the unsupported and incorrect cells in the
coverage record. Test structural changes on another workload that exercises
the same mechanism and retain the rest of the corpus as regression coverage.

Use the pinned SQLGlot parse, transform and emit application as the first
end-to-end witness. Keep the complete output oracle. Capture cold application
compilation with admitted producer binaries, an unchanged request, a small
provider edit and a fresh build of that edit. Include a signature change and a
binding withdrawal in the affected-call control. Compare the artifacts and
observable guest behavior with the fresh build. Record actual planner and
emitter executions as well as artifact reuse, so a cache hit cannot hide
recomputed upstream work. Repeat an accepted change on the existing ETL
workload and a held-out application from another workload family. A rejected
application remains in coverage with its recorded outcome.

Start generated-code attribution at the expensive application region. Connect
the source site to its typed IR facts, actual runtime calls, optimized symbols,
and target instructions with the existing fact graph, optimization remarks and
`tools/opt_explorer.py`. Use a reduced kernel to isolate the candidate cause
and reproduce its effect in the application. Measure retained dispatch,
boxing, allocations, reference-count traffic, exception paths and ABI
transitions where they explain the cost. CPU scheduling models such as
`llvm-mca` can explain a supported native loop. Test the conclusion with
actual target execution. [Top-down differential analysis](https://arxiv.org/abs/2608.09530) ·
[LLVM optimization remarks](https://llvm.org/docs/Remarks.html) ·
[LLVM machine-code analyzer](https://llvm.org/docs/CommandGuide/llvm-mca.html) ·
[LLVM whole-program test suite](https://llvm.org/docs/TestSuiteGuide.html)

For an image-size regression, use the shipped link inputs and the normal link
plan to produce a linker map. Compare file-backed sections before attributing
the measured image to the diagnostic relink. Record any differences in signing
or image metadata separately. Trace large retained ranges to their live roots,
including callable tables, initializers and runtime APIs. Track code and data
separately from total image bytes. Test the small image and a guest that uses
each affected capability. A static call site or retained symbol alone gives no
estimate of its executed cost.

For an independent binary check, use the [Zerolang controls and limits](../../../design/optimization_evidence_registry.md#zerolang-as-an-independent-reader).
Match the exact linked bytes first. Check that every mapped instruction
falls within its subject and that mapped and unmapped weights sum to the
recorded total before ranking sites. Change placement alone to challenge
an apparent speedup. Change one callee contract while retaining the caller
bytes to challenge attribution reuse. A reader limit leaves that observation
unresolved. Never discard the application or score its reduced case in its
place.

### Check semantics and measure outcomes

- Bind every observation to workload inputs, target and ABI, compiler and runtime
  digests, flags, backend, artifact and runner. Compare Cranelift and LLVM on native,
  and the same linked Wasm module under each selected engine. Wasm bytecode
  size, engine compilation, startup and guest execution are different costs.
- Compare exit, complete output and relevant persistent state or effect traces
  before scoring speed. Check strengthened assumptions with a positive and an
  independently falsifying witness. For an invalidated premise, check the
  compatible path or the expected source-located refusal. Separate unsupported
  and unrun coordinates from passing observations.
- Retain time-to-ready, repeated work after initialization, CPU or cycles,
  retired instructions, peak memory and code size where available. Use startup
  and per-operation slopes only for cases that validate the scale and work
  count. Include input sizes and shapes that exercise normal paths, saturation
  and semantic boundaries. Publish raw timings with order and uncertainty. Alternate paired arms
  on a quiet worker and repeat at independent process, build or host levels
  according to where variance arises. Check workload-family and worst-cell
  behavior alongside aggregate results. [Rigorous Benchmarking in Reasonable Time](https://kar.kent.ac.uk/33611/45/p63-kaliber.pdf) ·
  [pyperf measurement procedure](https://pyperf.readthedocs.io/en/latest/run_benchmark.html)
- Use existing typed TIR checks and Lean validation for source-level obligations,
  then validate supported LLVM rewrites with Alive2 where the representation
  fits its model. Run native and Wasm differential cases for frontend,
  runtime, ABI and observable-effect behavior. Preserve unverifiable or bounded
  outcomes in the receipt. [Alive2](https://web.ist.utl.pt/nuno.lopes/pubs/alive2-pldi21.pdf)

### Search for missed optimizations offline

Start from measured application regions and record the smallest candidate
change. Use the existing compiler fuzzer and differential corpus for typed
generation and premise mutations, including overloads, exception order,
finalizers, generators, import edits and C/FFI reentry. A metamorphic case
declares the preserved observations and first checks that relation with the
independent oracle. Keep semantic failures and conforming performance outliers
as separate outcomes. Reduce and replay an interesting case before promotion
to a regression fixture. LLVM IR cases can use `llvm-reduce` with an
interestingness check that retains the actual failure or performance delta.
[Optimization-guided metamorphic testing](https://arxiv.org/abs/2504.04321) ·
[WarpGen](https://arxiv.org/abs/2412.20100) ·
[LLVM reduction tool](https://llvm.org/docs/CommandGuide/llvm-reduce.html)

Let models propose inputs, rewrites, layouts or heuristics and rank the next
experiment by expected value and measurement cost. Start with existing
heuristics, a bounded deterministic search and a profile-guided baseline.
Compare model proposals at the same experiment budget, with package-family
and target holdouts and all related mutations kept with their seed. Record
model and data versions, coverage, uncertainty, failures and end-to-end
effects. Ship only checked transformations or deterministic, auditable
policies that improve held-out products within stated budgets. Semantic
admission and cache invalidation still read the same typed assumptions.
[MLGO](https://arxiv.org/abs/2101.04808) ·
[CompilerGym](https://arxiv.org/abs/2109.08267) ·
[Magellan](https://arxiv.org/abs/2601.21096) ·
[CIRBench](https://proceedings.mlr.press/v306/yang26m.html) ·
[LLM-assisted missed-optimization testing](https://arxiv.org/abs/2501.00655) ·
[Fuzz4All source and artifact](https://github.com/fuzz4all/fuzz4all)
