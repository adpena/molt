# Presubmit test strategy: the compiler oracle first

Status: design, 2026-11-07, for one Goldfish round. Owner: integrator (owner-directed
takeover, 2026-11-07).

## Problem (measured)

`tools/gate_yield.py` over 86 landing logs (11-06/07, 48.6 gate-hours):

| Area | Gate-hours | Share |
| --- | --- | --- |
| WASM end-to-end tests | 21.1 | 43% |
| Static/policy scanners (2,082 runs) | 8.9 | 18% |
| Proof-queue tests | 6.0 | 12% |
| Memory guard, retention, build-env probe, landing tooling | ~3.5 | ~7% |
| Differential programs against CPython | ~0 | ~0% |

The full receipt history: 1,382 gates, 235 gate-hours, 274 candidate failures, 6 flakes.
The differential corpus (1,061 basic, 2,099 stdlib, 19 proof-generated programs) runs only in
the nightly family (`nightly.differential.aggregate`, 16 shards). About 40% of presubmit tests
our own apparatus; one WASM test costs 131 s and 6.53 GB, most of it JIT-compiling an 89 MB
linked module that a 30-line program pulls in.

## Prior art

- Go `test/` (`// run`, `// errorcheck` programs), Rust compiletest, Zig behavior tests, LLVM
  lit + FileCheck, Cranelift filetests: the presubmit is a corpus of tiny hermetic
  program-to-expected-output tests that runs in minutes.
- Infrastructure code has few tests; expensive end-to-end and the OS/arch matrix run
  postsubmit on a farm (build.golang.org, Rust's bors builders); flakes are quarantined.
- Google TAP and Meta's predictive test selection select by dependency, order fail-fast, and
  demote costly tests that never catch a defect, from a per-test yield record.

## Target presubmit (budget: 10 minutes p90 per lane, owner decision 2026-11-05)

1. **Static gates first** (fail fast; already run by `consumer_gate run` before commit).
   **Each result runs once per tree:** a gate that the consumer gate's receipt ran on the
   exact tree (its static commands and its importer cohorts under `--skip-slow`;
   `consumer_gate.proven_gates`) is skipped by the `land` precheck. The queue's batch skips
   it too when the receipt is `exact`: the consumer gate's checkout held only that tree's
   files. A failed consumer run leaves a `status = "failure"` receipt that names the failed
   gates and tests and proves nothing; each run keeps its importer JUnit under the
   integration evidence store (`<tree>.consumer.d/junit.xml`), so its executed tests are
   counted like a landing's. Landing-built, Cargo and slow tests still run in the batch. A rebase onto a moved
   main is a new tree, so every gate runs again. Clippy and the lib tests a Rust change reaches
   (`commit = true` rules: `rust-clippy-changed`, `rust-test-changed`, `runtime-lib`) also run in the consumer gate
   before the commit and in the `land` try run, and its receipt proves them the same way
   (HF-937): the bounded bypass pushes on that receipt alone, and the runtime gate takes about
   3 minutes warm (188 s on a loaded host; 380 s cold with kache).
2. **Differential smoke per touched backend**: a fixed, coverage-chosen subset of the corpus
   (start: 150 basic + 100 stdlib programs) on native, plus WASM and LLVM when their crates
   or the shared frontend/midend change. Programs run against a cached runtime build
   (the existing product store) and share one compiled runtime per backend.
3. **First-hop importer tests** of the change (owner decision 2026-11-06), with apparatus
   tests narrowed (below).
4. Postsubmit on the farm: the full differential corpus, the OS/arch matrix, WASM end-to-end,
   data readers, and apparatus suites.

## Mechanisms

A. **WASM compiles once.** Ship the runtime and the prebuilt stdlib (HF-773's direction) as one
   precompiled module (`Module::serialize`/`.cwasm`, keyed by its bytes and engine config) and
   link each program's small module against it; tests then JIT only their own code. Meanwhile
   enable the Wasmtime cache for test runs (retries and unchanged programs across landings
   hit) with an explicit size bound, and shrink programs: target facts in import discovery
   (HF-226/HF-700), function-local imports as call-graph edges, whole-program dead-code
   elimination on the linked module.
B. **Differential smoke selection.** One declared subset per backend in `tools/proof_plan.toml`
   (typed, reviewed like any rule), chosen by measured coverage of op kinds and runtime entry
   points; `tools/gate_yield.py` tracks its yield. Selection by changed compiler component
   (frontend, midend, backend crate, runtime crate) widens the subset, never narrows it below
   the smoke floor.
C. **Apparatus tests narrow.** A suite whose subject is apparatus (proof queue, memory guard,
   retention, landing tooling, build-environment probe) runs in presubmit only when its own
   owned paths change; widely imported modules (`tools/proof_plan.py`, `tools/molt_dev.py`)
   stop selecting every suite that imports them by splitting the import (owners import the
   piece they use). Growth freezes: a new apparatus test needs a measured defect it would
   have caught. Tests of retired apparatus are deleted with it.
   Implemented 2026-11-13 in `direct_readers` (tools/test_dependency_graph.py), two rules:
   (1) a suite in `[[apparatus_suite]]` (tools/proof_plan.toml) is a presubmit importer only
   when a path it `owns`, the suite or its conftest changes; (2) a test that reaches a change
   only through harness setup (pytest plugins, autouse conftest fixtures) is a postsubmit
   reader, while the harness module's own importers still run in presubmit. Measured on the
   repository: a change to `src/molt/checkout_state.py` selected 988 importer test files and
   now selects 48 (a 1 h 42 min presubmit on 2026-11-13); a compiler change no longer runs
   `tests/test_molt_dev.py` (676-911 s in nearly every landing).
   A past failure moves a postsubmit data reader into presubmit only when
   the exact reported pytest case has an observed read of a changed input.
   Coarse file-level data edges retain their postsubmit coverage. Tests
   selected by their own changes or import edges keep those obligations.
D. **Scanners consolidate.** About 40 separate static scanners each re-read the tree. One
   shared pass parses each file once and feeds every check; checks that a type can enforce
   (op kinds, identities, attribute keys) become types and their scanners are deleted
   (AGENTS.md: a source-scraping audit is a bridge).
E. **Yield drives policy.** `tools/gate_yield.py` groups receipts by gate family (commit ids
   and per-run test lists removed, one normaliser: `gate_cost_key`). The rule: **a presubmit
   gate needs a recorded catch or a cost under 1 s per run.** A gate with neither moves to
   postsubmit by a reviewed `modes = ["postsubmit"]` change on its rule. Postsubmit failures
   revert within the hour, and a RED result orders the next landing (`landing_queue.md`, 6).
   The commit-attribution, ruff, rustfmt and encoding gates stay at presubmit regardless.

   2026-12-07 census (integration evidence store, 104 families, 76.7 gate-hours, 66 families
   and 13.8 gate-hours with no candidate failure). Moved to postsubmit:

   | Rule | Runs | Catches | s/run |
   | --- | --- | --- | --- |
   | `tir-midend` | 29 | 0 | 120 |
   | `backend-daemon-cache` | 17 | 0 | 110 |
   | `backend-ir-framing` (shares its command with daemon-cache) | 17 | 0 | 73 |
   | `wasm-host` | 13 | 0 | 69 |
   | `pending-call-source-authority` | 15 | 0 | 25 |

   None of these is `precheck = true`, so `land --fast` already waived them; the saving is
   queue-batch time only. Kept at presubmit, with the reason:

   - `runtime-lib` (59 runs, 0 catches, 135 s): it is molt-runtime's own changed-crate lib
     test (HF-937), the item-3 class, not a zero-yield scanner.
   - Rules with a curated pytest list (`runtime-wasm-signatures`, `native-callable-abi`,
     `native-launch-abi`, `python-effect-capability-authority`, `maintained-zlib-counters`,
     `backend-protocol-schema-authority`, `rust-toolchain`, `public-contract`): moving the
     rule moves a cohort whose own yield is unmeasured.
   - Fewer than 10 runs: `cpython-abi-authorities` (1), `cargo-lock-consistency` (7).
   - Recorded catches: `build-record-reader` (4), `runtime-regex`; always gates `typed_facts`
     (3), `perf_methodology` (3), `subprocess_guard_coverage` (2), `test_ownership` (1).

   Deleted from `always` (2026-12-07): the checks that repeat a `repair` step (`ruff format
   --check`, `check_rustfmt --changed`, `encoding_gate --check`), the two that repeat a rule's
   gate (`check_rust_toolchain` in `rust-toolchain`, `public_contract_gate` in
   `public-contract`) and `finding_coverage` and `check_subagent_contract`, which CI's
   repository-policy family still runs. None had a recorded catch.

   Moved to postsubmit (2026-12-07): an `always` entry may name its `modes`, as a rule does.
   The zero-catch `always` gates of 1 s or more run only at postsubmit: `generators.py check`
   (34.2 s a run), `structural_audit` (9.0), `check_generator_manifest` (4.6),
   `check_ratio_direction` (2.1), `check_runtime_symbol_owners` (1.5) and
   `check_github_actions` (1.1), 52.4 gate-s a landing. `generators.py check` repeats the
   repair step's `generators.py write --changed-since`; it uniquely catches only an undeclared
   generator input. `check_environment_registry` (5.2 s) stays: it has one recorded catch.
   Every other `always` gate costs under 1 s and stays. Postsubmit ran its always gates one by
   one with no receipt, so `gate_yield` counted none of their postsubmit catches; it now runs
   them as one executor block that lets every gate finish and records each in its receipt.

## Order

A (cache now, shared module next) and E are in progress; B next (smoke subset and runner);
C and D follow, each one lane, each landing its own deletion. Each step reports the presubmit
wall time and gate-hours before and after from the yield table.

## Invariants

- No defect class loses its only presubmit oracle without a postsubmit owner and a yield record.
- Selection widens on uncertainty: an unmapped changed path selects the full smoke floor.

## Goldfish round 1 (2026-11-07): applied; revised plan

1. WASM (was A). The differential harness runs WASM under `node wasm/run_wasm.js`
   (`tools/compat/backends.py:951-986`); only the pytest end-to-end tests use molt-wasm-host
   (`tests/wasm_linked_runner.py`). The runtime half of "compile once" exists: `--split-runtime`
   and the precompiled runtime module (`ModuleRole::Runtime`, `MOLT_WASM_PRECOMPILED_RUNTIME_PATH`,
   `runtime/molt-wasm-host/src/precompiled.rs`; `tests/test_wasm_split_runtime.py` proves a
   byte-identical runtime across programs). Revised: first measure the 131 s split
   (`MOLT_BUILD_DIAGNOSTICS`: build vs wasm-ld vs JIT); point the pytest WASM tests at the split
   runtime with its precompiled module cached in the product store keyed by runtime identity;
   keep one linked-mode cell; give the Wasmtime cache a custody-owned config. No shared stdlib
   module: it conflicts with closed-world dead-code elimination (HF-226, HF-700). Choosing one
   differential WASM host (molt-wasm-host vs node) precedes any WASM smoke.
2. Budget (was step 2). A warm native build of a small program costs 14.7 s
   (`docs/design/dev_jit_tier.md`); 250 programs would take ~20 minutes. Size the smoke as
   (budget - cold build) x workers / measured per-program cost, admit programs with molt_diff's
   `--deadline-s`, and take only programs with calibrated passing verdicts
   (`tools/suite_honesty/`, native 560 of 861 passing; WASM 7 rows).
3. Verdict reuse (new, first). Reuse a program's verdict keyed by (program source, compiler
   identity, runtime identity, oracle), as Go's test cache and Bazel's test-result cache do;
   a tools-only lane then reruns no program, and a compiler lane reruns only programs whose
   compiler identity changed. The product store and frontend build identity already compute
   these keys.
4. Selection (was B). Start with a fixed subset as a `[[rule]]` with `precheck = true` that calls
   molt_diff (no new runner); record used runtime symbols and op kinds during the nightly run;
   then choose the subset by set cover. Stdlib programs map to paths by the enforced naming
   (`re_*.py` for runtime-regex).
5. Invariant 2 is withdrawn: "unmapped path selects the smoke floor" would charge every tools
   lane 10+ minutes and conflicts with the owner's importers-only presubmit (landing_queue.md
   9.10). Selection keys on compiler-input identity instead (item 3); any remaining conflict
   goes to the owner.
6. Apparatus (was C). `test_dependency_graph` already holds function-level nodes for name
   imports; prototype hunk-to-function selection and measure it before splitting modules;
   narrow the rule globs that match `tools/proof_plan.py` and `tools/molt_dev.py`.
7. Yield (was E). Key records per test and per phase (try run vs batch), attribute failures
   per test (not per `--maxfail=1` cohort), and exempt gates that also run before commit.
8. Postsubmit owner of the full corpus: the nightly family plus bisection.

## Test result cache (owner approval 2026-11-30)

Owner direction 2026-11-30: "Your recommendations are approved": a content-keyed test result
cache, build-once artifacts, one host scheduler, then coverage-based selection.

### Problem (measured 2026-11-30)

Local landings took 732-7,921 s; the HF-938 stack selected 110 gates and its precheck ran out
of its 5,400 s budget after 68 passed, and a reland recomputes every one of them. Most of a
landing's tests read nothing the landing changed: a ledger row or a tools edit reruns compiler
cohorts whose inputs are byte-identical.

### Mechanism

A passing pytest file is recorded under a key that names everything its outcome can depend on;
a later presubmit that computes the same key reuses the pass and does not run the file.

- **Key.** SHA-256 over: the cache schema; the request-key authority's environment, interpreter
  and host identity (`molt.build_record.request_key`, as `observation_context` uses); the pytest
  options of the cohort; and the Git blob ids of the file's transitive dependency closure in
  `tools/test_dependency_graph` (imports, data paths, conftest and fixture closure,
  `pyproject.toml`, `-p` plugins, generator provenance), the same relation postsubmit selection
  already trusts.
- **Compiler surface.** Every key also covers the blob ids of every tracked file under `src/`,
  `runtime/`, `vendor/rust/` and `config/`, plus `Cargo.lock`, `Cargo.toml`,
  `rust-toolchain.toml`, `.python-version` and `uv.lock`: most expensive files spawn the compiler,
  whose reads the recorder cannot see. Narrowing this to files whose observation shows no child
  process is the next step, once observations survive host-code changes.
- **Records.** One record per key: the file, the passing node ids, duration and the run that
  produced it, published atomically under the artifact root's cache (`molt.file_publication`),
  recency-evicted like observations. Only a whole-file pass is recorded; a failure, skip-only,
  xfail-strict mismatch or incomplete run records nothing. A recorded pass is never a reason to
  skip a file that a landing changed itself, or a red main's failing test.
- **Use.** Presubmit graph cohorts drop files whose current key has a record, and the landing
  prints each reused file with its key, so a reviewer sees what was not executed. Rule-owned
  commands keep their declared invocations and are not filtered. When presubmit runs on the
  farm, Primary keeps every selected test and omits its local result-key file from the command.
  Postsubmit and release qualification never read the cache: they run everything, so a wrong key
  is found within one post-submit.

### Invariants

- A key changes whenever any file the graph says the test can read changes, or the compiler
  surface changes, or the environment authority changes. The environment key includes the working directory variable, so a pass is reused by relands in the same checkout (the 2026-11-30 case: a reland recomputed 68 passing gates), not yet across checkouts.
- Only passes are reused; red is always rerun.
- Postsubmit is the independent oracle for the cache: a post-submit failure of a file a presubmit
  reused names the missed input; the key is extended before the cache is used again.

### Prior art

Bazel's action and test result cache (content-keyed, hermetic actions), Buck2's
`--skip-cached-tests`, pytest-testmon (dependency-keyed), Go's `go test` cache (keyed on the
package's build inputs plus the files and environment variables the test read).

## Gate result reuse across a rebase (approved 2026-12-08)

### Problem (measured 2026-12-07)

The precheck of 939b26bda4 (base bbfe0ffb4f) passed 83 gates in 4,501 s. 15 static gates ran
on the Mac. 59 ran on molt-gate (run 20261207T221128Z-3aa940): 56 pytest cohorts took 4,197
gate-seconds, clippy-changed 228 s and crate-tests-changed 7 s. The stack was then rebased
(tip 058e0d7f55), and the landing ran all 83 gates again. It reused nothing, for four reasons:

1. The test result cache above is local only. A farm run neither reads nor records it, and
   every gate host is now the farm.
2. Every key covers the whole compiler surface. Between the two bases exactly one surface path
   changed, `runtime/molt-tir/src/tir/tests_roundtrip.rs`, a TIR test module. That one file
   invalidated every record.
3. Rule-owned commands (clippy-changed, crate tests) are never reused. They select crates by a
   diff against the base, and the base changes in a rebase.
4. The 56 farm cohorts (8-60 files each) produce JUnit, but no records.

A replay of the keys with the existing graph code (`load_graph` at both commits, the run's
JUnit for 899 files and 13,196 test-seconds) gives:

| Key | Files reused | Share of test-seconds |
| --- | --- | --- |
| Today's key (closure + whole compiler surface) | 0 of 899 | 0% |
| Closure key (graph closure; spawn closure below for files that spawn Molt or Cargo) | 891 of 899 | 95.9% (12,655 s), about 4,025 of the 4,197 gate-seconds |

A second cost sits beside this one: a farm slot whose target last held other Rust rebuilds the
release `molt-backend` before the first syntax-facts test, about 190 s per run, because every
slot has its own product store (`dx.product_store_dir`). The shared host product store removes
it for every run, reused or not, so it lands first.

### Mechanism

There is one reuse authority, keyed per execution unit. The executor that ran the unit
records it (Mac or farm), the landing receipt carries the record, and the next selection reads
it.

| Unit | Key inputs (SHA-256 over the schema and these) |
| --- | --- |
| pytest file | executing cell (OS, arch, the admitted toolchain fingerprints in `provision.json`); cohort options; Git blob ids of the file's closure in `tools/test_dependency_graph`; spawn closure (below) |
| clippy, one crate | cell; clippy, rustc and cargo fingerprints; `Cargo.lock`, `rust-toolchain.toml`, `.cargo/config.toml`; the crate's rustc dep-info closure for its selected features and target; the gate's RUSTFLAGS and lint configuration |
| crate tests, one crate | the clippy inputs, plus the test target's dep-info closure and the crate's declared fixture paths |
| static gate | not reused: the 15 static gates take about one minute in total |

- **Spawn closure.** A file that spawns Molt or Cargo (seen in its recorded observation) keys
  on the files rustc read to build the spawned binaries: the union of the non-test dep-info
  (`.d`) files Cargo writes for the CLI and backend builds, plus `src/molt`. A file with no
  spawn observation keys on its graph closure alone. This replaces the whole compiler surface.
- **Test-only modules.** rustc reads every file a `mod` declaration names, whatever `cfg`
  the file's items carry. The non-test `libmolt_tir-*.rmeta` dep-info on molt-gate lists
  `tests_roundtrip.rs`, because `runtime/molt-tir/src/tir/mod.rs` declares
  `pub mod tests_roundtrip;` without `#[cfg(test)]` and the file holds only a
  `#[cfg(test)] mod tests`. So the file is in the binary's closure, and today it would still
  invalidate the spawn key. The unit stays the file. The declaration changes:
  a test-only module is declared `#[cfg(test)] mod`, so the non-test build never reads it. A
  census of the 1,623 module files that `runtime/` declares without a `cfg` finds two whose
  whole body is `#[cfg(test)]`: `molt-tir/src/tir/tests_roundtrip.rs` and
  `molt-backend-native/src/llvm_backend/lowering/numeric_ops.rs`. Both declarations change
  in the first slice.
- **Farm records.** The farm executor writes each whole-file pass (from JUnit) and each crate
  pass, with its key, into `receipt.json`. Primary admits them at collection, after
  `admit_result` binds the source, tree and request. Records are per cell: a molt-gate record
  never satisfies a molt-linux or Mac selection.
- **Crate units.** clippy-changed and crate-tests-changed split their selection into
  per-crate units, so a rebase that leaves a crate's closure unchanged reuses its pass.
- **Use.** Presubmit drops a unit whose current key has a record, and prints it with the key
  and the run that produced it.

### Soundness

A pytest file can also read what no closure sees (environment variables outside the cell
key, host files outside the repository, the network and the clock), so a reused pass is
honest only because post-submit never reuses and reruns every unit, and a post-submit failure
of a reused unit names the missing input, which joins the key before reuse resumes.

Only passes are reused, and red always reruns. A unit that the landing itself changed, and a
red main's failing test, always run.

### Decision: keys are computed in Rust

Key computation does real work: closure hashing over the test graph and rustc dep-info. New
real work goes to Rust, so `molt-build-record`, which already owns request keys, computes
every unit key. Python only reads and writes records. Order: the shared host product store
first, then the first reuse slice: pytest file keys in `molt-build-record`, farm records in
`receipt.json`, and the two `#[cfg(test)] mod` declarations. Crate units follow.

### Prior art

Bazel's action and test result cache (per-target keys, a remote cache shared across
executors); Buck2 `--skip-cached-tests`; Go's test cache; Cargo's per-unit fingerprints and
rustc dep-info, which key on the files rustc read, features, profile and RUSTFLAGS.

## Exit condition and apparatus freeze (owner directive 2026-11-07)

The apparatus work ends when all four hold; the integrator owns it until then.

1. The common path works on the supported host (macOS arm64): edit, `uv run python
   tools/consumer_gate.py run -- PATHS`, commit with pathspecs, `tools/molt_dev.py land --fast`
   lands a small compiler or runtime change on the first try. Shown 2026-11-07 by the marshal fix
   (b00696d2fd: 30 gates, 624 s, first try).
2. CI returns real verdicts: the proof executor runs in the synced environment (3be76b90fb), and
   `main` CI failures are product failures, not provisioning.
3. One environment mechanism (`docs/design/one_environment.md`, stages 1-3).
4. The fixed small landing suite: WASM end-to-end in postsubmit
   except one linked cell, a calibrated CPython differential smoke in presubmit, first-hop
   importers selected by changed function, and `tools/gate_yield.py` showing presubmit p90 at or
   under 10 minutes for compiler lanes.

After that the apparatus is frozen: no new runner, receipt, ledger, scanner, dashboard or
generated projection; a change to the apparatus deletes something or fixes a demonstrated
defect. Capacity goes to the compiler.

## Typed facts at the gate (owner 2026-11-08)

Owner rule: "No fact should ever be carried as loose strings or untyped values, except where
absolutely necessary or optimal." Prose rules read at session start did not hold, so the rule is
mechanical. `tools/check_typed_facts.py` runs in the `always` static gates on the lines a change
adds (prior art: reviewdog `filter-mode=added`, Tricorder's diff-scoped analysis):

- **Blocking** (ruff): an unannotated parameter or return (ANN001, ANN002, ANN003, ANN201, ANN202),
  `Any` in a signature (ANN401), a `type: ignore` without a rule code (PGH003).
- **Advisory** (AST): an identity-shaped name (`kind`, `role`, `mode`, `state`, `status`, `tier`,
  `surface` and similar) annotated as plain `str`, and `Any` in a variable annotation.

Files `ty` does not check (`[tool.ty.src] exclude`) and generator outputs are skipped. The backlog
the rule leaves (2026-11-08, ruff on `src/molt`: 311 `Any` in signatures, 690 unannotated
parameters, 128 missing returns) burns down through a `gate_flip` per rule family. `TYPED_FACTS`
in `tools/subagent_contract.py` puts the same check in every brief and design review
(`dispatch_prompt.py --sections typed`, and in `egm`). A write-time hook waits for the pipeline
redesign (HF-810): it must resolve the edited file's own checkout and run that checkout's launcher,
since lanes edit slots, not the primary checkout.
