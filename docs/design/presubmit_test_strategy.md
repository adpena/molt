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
At that measurement the differential corpus (1,061 basic, 2,099 stdlib, 19 proof-generated
programs) ran only in the nightly family (`nightly.differential.aggregate`, 16 shards). About 40% of presubmit tests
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

- Gyori et al., ISSRE 2018: class-level regression test selection runs 7.8% to 17.4% of what
  project-level selection runs. Google, "Regression Test Selection at Scale" (2026, abstract
  only): 2,000 tests, 0.9% of the cost, catch 40% of failing commits.
- Measured here, 2026-12-13, one 97-gate precheck of 3,310 s: Cargo, clippy and Rust tests
  1,646.9 s (50%), pytest 1,088.5 s (33%), native differentials 323.1 s (10%), static and
  other 251.0 s (8%). A faster product compile moves only the 10%.
- Measured 2026-12-14 on main 3ca2927048 (`tools/test_dependency_graph.py`, whole-module
  `select`): 382 source files each select all 937 test files. The trivial test
  `tests/test_exact_json.py` depends on 3,050 files. Its harness roots (root conftest
  setup scopes and the memory-guard plugins) name about 40 modules. Most of them, and the
  test's own imports, reach the same 112-file closure that holds `dx`, `checkout_state`,
  `custody_layout`, `temporary_artifacts` and `toolchain_identity`. The test's own path is
  `toolchain_identity` → `file_hashing` → `source_admission._read_git` → `process_guard`
  → `cargo_execution_policy` → all of `host_capacity` → `dx.control_state_dir`. A harness
  leaf alone therefore narrows only `cli/syntax_facts` (a 374-file closure) among the seven
  hubs measured; the other six need that import path cut as well.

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
   (`commit = true` rules: `rust-clippy-changed`, `runtime-lib`, `rust-test-changed`) also run
   in the consumer gate before the commit (HF-937). The receipt does not prove them: the
   consumer gate records each pass under the gate key a landing of the same tree computes
   (`molt_dev_gates.gate_key`), and the landing reuses that pass or runs the gate. The runtime
   gate takes about 3 minutes warm (188 s on a loaded host; 380 s cold with kache); the
   changed-crate lib tests took 507 to 657 s on molt-linux on 2026-12-10.
2. **Differential smoke per touched backend**: a fixed, coverage-chosen subset of the corpus
   (start: 150 basic + 100 stdlib programs) on native, plus WASM and LLVM when their crates
   or the shared frontend/midend change. Programs run against a cached runtime build
   (the existing product store) and share one compiled runtime per backend.
3. **First-hop importer tests** of the change (owner decision 2026-11-06), with apparatus
   tests narrowed (below).
4. Postsubmit on the farm: the full differential corpus, the OS/arch matrix, WASM end-to-end,
   data readers, and apparatus suites.

### Importer execution progress, 2026-12-14

Changing the root test fixture selected 854 local importer files. With
4 GiB charged to each worker only 5 fit. One process group twice reached
its 1,800 s deadline before JUnit publication, the second time at 97%.
Use the landing's 40-file shards ordered by declared memory. Each borrows
its own worker share, closes and records its pass before the next starts.
A retry can reuse each matching shard with its JUnit. The consumer receipt
still requires all admitted files. Explicit pytest arguments keep their
original collection and prove no canonical cohort.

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
   The driver, lane and provisioning suites share Git setup through
   `tests/integration_driver_fixture.py`. Its edits and driver changes run the
   full `dev-tooling` group. Editing a member test selects that file and its
   readers through the graph. A member test must never import another suite
   for shared setup or trigger the whole group by membership alone.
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

   None of these is `precheck = true`, so `land --fast` already deferred them. The saving is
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
8. Farm post-submit owns the full native corpus through `native-differential-corpus`
   (572d4aadb3). The earlier green tree 46aa4d0cf4 never ran this gate.
   A resolved failure fails the command even if the same program failed earlier.
   The [keyed reader](foundation/25_op_kind_registry.md) protects prior passes
   at landing. Only a passing selection advances [last green](landing_queue.md).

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
  `pyproject.toml`, `-p` plugins, generator provenance). An exact anchored path or literal
  under a repository root keeps its edge when missing. The absent blob id `-` makes deletion
  and recreation change the key and select the reader in postsubmit.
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

### Gate keys (built 2026-12-10)

The per-file cache above is replaced by one key per gate (`tools/gate_result_cache.py`). The
per-file records, the `tests.result_cache` plugin and the `--molt-result-keys` option are
deleted. Owner, 2026-12-10: "KeyGate design should not be that complex to design and
implement."

- **Key.** SHA-256 over the schema, the interpreter (path, version, platform), the gate's argv, its declared
  toolchains with the runtime's fingerprints, its Cargo target access and backend profile,
  the mode, the host class (OS, arch) and the Git object ids of its declared inputs.
- **Declared inputs.** A presubmit pytest gate whose targets the dependency graph knows
  declares their closures plus the compiler surface above. Every other gate, and every
  postsubmit gate, declares the commit's root tree. Postsubmit stays the oracle for the
  narrower keys. It reuses only a pass of the identical tree on a retry after a stop.
  For a group of files, union the requested roots before walking the graph. Visit each
  reachable node once, include transitive data reads, then expand the combined directory
  set once. A directory matches descendants at a slash boundary. This preserves shared
  and cyclic dependencies without repeating a whole-tree scan for each file.
- **Records.** A gate that passes in its own run writes one record per key, with its stdout
  and JUnit (`<cache>/molt.gate-result.v1/<kk>/<key>.json`), and its receipt record names
  the key (`result_key`). A lookup is one open. Only passes are written; a failure, memory
  stop, cancellation or inconclusive run writes nothing. The backend prebuild is never
  reused: its product is the built backend, not a verdict.
- **Check.** The finder is untrusted. The executor recomputes the key from the current
  commit and accepts a record only when its stored key is equal and its logs exist. It prints
  `gate reused <key> from <record>`.
- **Consumer gate.** The importer session of an exact tree uses the same key and records
  (`consumer_gate._importer_key`). Its commit gates run in the toolchains the landing admits
  (`GateConfig.prepare`) and are keyed by `molt_dev_gates.gate_key` in presubmit mode, so a
  landing of the same tree on the same host class finds their passes. The tree-keyed
  consumer receipt (`consumer_gate.proven_gates`) still proves static gates and importer
  cohorts; it no longer proves a commit gate.
- **Changed-crate cells (2026-12-15).** The mode selects the required evidence.
  Each Cargo test cell has one record keyed by its argv, toolchains, Rust compiler,
  host, interpreter and Git inputs. The inputs include local Cargo packages and
  their declared build inputs. On 15 December, 66 manifests added two missing
  roots, `include/` and `LICENSE`, covering five declarations.
  The executor records the actual tree only on a successful execution. Presubmit
  can reuse a surface match. Postsubmit requires both the surface match and the
  exact executed root. Reuse never updates that root. An uncommitted worker can
  prove the indexed tree only if the checkout matches it. An unverified tree
  runs with no reuse. The selector still runs independently over the full
  postsubmit range.
  On `molt-gate`, tree `392e8712bc25c90d29fd0644dc684ecbd1ae1269` ran 10 identical
  commands twice (8 dev-fast, 2 release-fast). Landing gate 049 took 704.958068 s
  and postsubmit gate 084 took 1223.424941 s. Both reported 8186 passes, 13 ignored
  and 0 failures. Each batch declared 21474836480 bytes. Free space fell by
  9443246080 and 8290250752 bytes across the whole device. Neither delta measures
  private writes. A reused cell requires no Cargo target. A batch with unresolved
  cells still reserves build space.
- **Finer sound key (not built).** Cargo's dep-info files (`target/**/*.d`) list every file a
  unit read, with its `rerun-if-changed` and `rerun-if-env-changed` inputs. Recorded with their
  blob ids after a pass and checked by stat, they would key a cell by what it read.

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

## Whole-selection gating (owner direction 2026-12-07; design; built: the backend prebuild)

The owner set this scope: "optimize not just to the test level, but across the whole
corpus or selection." The unit is the selected set and the queue of stacks. Per-file keys
stay the first slice. Every number below comes from existing receipts, gate_yield,
landing results, or read-only runs of `tools/test_dependency_graph.py` at 98c5eccdc6.

### 0. The existing graph, measured

`tools/test_dependency_graph.py` (2,498 lines) is the selection authority. It reads
imports, path literals, conftest and fixture edges, generator edges and function-level
source nodes, and it caches its facts by blob id. This page proposes no second graph.

1. **Why 677 tests run for a one-file change to consumer_gate.py.** The selection unit is
   the test file, and one large file dominates. The graph selects 2 importer files:
   tests/test_molt_dev.py (about 570 items, 244 s in landing adc37cd733) and
   tests/tools/test_consumer_gate.py.
   - The change touched one definition, `run`.
   - The refinement closes over callers. The `if __name__ == "__main__"` block calls
     `main`, which calls `run`, so the module node becomes touched (`changed_nodes`,
     test_dependency_graph.py:1584).
   - Both tests depend on the module node only. The graph records
     `import tools.consumer_gate` but not the attribute calls made through it: both files
     show "module-node only".

   So the edge that pulls them is a plain import edge on a module node, made "touched" by
   the `__main__` guard. It is not path literals or conftest. The trunk_loop change
   selected 3 files and 243 items the same way. There are two causes, so two cuts:
   (a) record `module.attr` uses as definition edges;
   (b) treat the `__main__` block as an entry point, not as a caller that touches the
   module node.
   Test functions are not nodes either: roots are per test file (`direct_readers`,
   :1633), so a 570-item file runs whole.
2. **Why 0 of 899 files reuse after a rebase.** The cache key (`file_key` in the former
   test_result_cache.py, now `tools/gate_result_cache.py`) covers two things:
   - the whole compiler surface: every blob under `src/`, `runtime/`, `vendor/rust/` and
     `config/`, plus the lock files;
   - `graph.dependencies(test)`, a transitive closure in which a directory read expands
     to every blob under that directory (:1783-1803). The median closure is 387 files.
     tests/tools/test_cross_run_memory_guard.py reaches 5,414.

   A rebase over any `src/` commit changes the surface digest, so every key changes. The
   cache is also local only: the farm neither reads nor writes it.
3. **What the graph costs.** Cold, with no fact cache: 8.94 s. Cache fill: 2.34 s. Warm:
   1.68 s. Of the warm time, parsing takes 0.0005 s and graph assembly takes 1.54 s
   (`graph_seconds`). Each process that selects loads the graph once: consumer gate,
   precheck, landing, postsubmit.
   Ruff's `analyze graph` (0.23 s, 2,311 files) would replace only the import scan,
   which the blob-id cache already skips. So Ruff saves cold parse time (about 7 s per
   new set of blobs), not the warm 1.5 s.
4. **Function nodes.** They exist for source definitions, and presubmit uses them through
   `changed_nodes` to narrow a changed module (HF-623). They do not cut the dx.py hub,
   because that hub is a harness edge. All 972 test files reach the same three dx.py
   definitions at their first hop, through the root conftest:
   `backend_daemon_socket_dir`, `project_cargo_target_dir` and `storage_write_check`.
   Only 26 test files use more of dx.py. Test files use 23 of dx.py's 114 top-level
   definitions, in 22 distinct use-sets.

### 1. Build once per selection

A corpus worker keeps its compiler, shared inputs and live caches. After
each build response it closes the capture buffers and collects unreachable
compiler cycles before reading the next request. The one-shot compiler
relies on exit for that work. On Lima, CPython 3.15.2 retained 5,606,144
unreachable objects over four builds (a54bc040). The first collection took
6.566 s. The next two took 0.427 and 0.254 s.

For runtime libtests, separate construction from execution as in
[nextest archives](https://nexte.st/docs/ci-features/archiving/). Apply the
input distinction in [Build Systems à la Carte](https://www.microsoft.com/en-us/research/publication/build-systems-la-carte/).
The host store keys a build by exact Git tree, Cargo invocation, configuration,
selectors and compiler fingerprints. Cargo's observed environment selects the
variant. The consumer can reuse its staged tree if all files match.
Unverified worktrees build privately. Every reader verifies file digests,
Cargo target and feature evidence and the ABI before discovery. A hit provides
no test verdict. Allocation observers and semantic tests retain separate builds.

Consumer and landing share the test dependency graph. A direct import names
the defining object through re-exports and inherited methods. A lazy package's
type declaration can name that object without making every type-only import
a runtime dependency. Ordinary calls across modules remain transitive.
Gate 28 on 7ceb947971 missed five failures by stopping at the package.
On an exact
checkout, importer selection reuses the graph of the proposed Git tree. A checkout
with additional changes needs a live graph. A fixture name stored as module data
does not request the fixture. Explicit requests, fixture dependencies and dynamic
lookup still count. Unknown dynamic requests include every possible fixture.

The syntax producer has an enforcement point. The autouse `_host_syntax_facts_gate`
rejects access unless the test requests `host_syntax_facts`. A pytest selection can
omit the backend prebuild only when every file is behind that guard and no fixture
closure reaches the producer. Unresolved selections and explicit `backend = true`
consumers keep the build. This changes no test obligation. Local canonical importers
use the presubmit backend profile, as farm and landing importers do. The importer
pass key binds that profile and the admitted toolchain fingerprints. Postsubmit retains its own profile.

Keep cold compilation outside test timeouts. In December 2026 workers waited
624–753 seconds for one cold build under a 600 second timeout. Remove the remaining
prebuild only when product admission can schedule the cold producer separately and
the build records show a single writer per identity across workers. Measure distinct
builds from those records and elapsed time from receipts. Overlapping fixture waits
are not additive.

#### Compiler request lifetime

On Lima, CPython 3.15.2 run `57c1b067`
traced 27,674 unreachable objects after `async_generator_finalization.py`.
The local `AssignCollector` class in `frontend/lowering/analysis_collect_static.py`
owns an MRO tuple containing the class. Its initializer captures `outer`,
keeping the `SimpleTIRGenerator` and its operations and values alive. Separately,
`compiler_analysis/python_imports.py` creates a recursive `flow_statements`
closure whose cell points back to the function and retains import states.
Both graphs expire when the worker finishes writing the response, including
an error response. This is why e8a7223f31 collects at that boundary. Removing
either edge alone would leave the other graph. Replay `779d3505` finished
79 programs with a 5,712,101,376-byte tree peak, 78 passes and 1 oracle failure.
The Rust front end can borrow visitor inputs and pass state to recursive
functions explicitly. Drop the request graph on return and remove the
collection with the Python worker.

### 2. One schedule for the set

Landing adc37cd733 had a 2,805 s wall, a 909 s gate sum and a 244 s longest gate. On two
farm slots the ideal is about max(244, 909/2) = 455 s. So about 2,350 s of the wall is
not gate work: queue waits, staging (the 95 s breakdown) and orphan collection (71 s on
2026-12-08).

Ordering by expected time to first failure helps only a red landing. Since 12-01, 58 of
218 finished landings failed. Cohorts already shard by measured duration. Most of the
gain here comes from removing the non-gate wall, which the landing-path table owns.
Prior art: TAP's failure-ordered scheduling, and Graham's LPT rule (already in
pytest_capacity_plugin).

### 3. Subsumption across the corpus

gate_yield measures gates, not tests. Over 88.1 gate-hours:
- crate-tests-changed: 20.8 h (23.7%) over 148 runs, 5 candidate catches;
- clippy-changed: 12.4 h, 25 catches;
- `generators.py check`, `structural_audit.py --check` and
  `check_generator_manifest.py --check`: 258 runs each, 0 catches.

No record ties a catch to a test, so test-level subsumption ("caught nothing that
another selected test did not also catch") cannot be computed from today's data.
Gate-level candidates for post-submit:
- the zero-catch static gates (under 1 s each, so they save little);
- by cost, crate-tests-changed: 506 s per run and 0 code catches in 148 runs (its 5
  recorded catches were disk-floor refusals). The owner moved it to post-submit on
  2026-12-07. That experiment ended after 67 red lib tests landed on
  2026-12-10. The current `rust-test-changed` rule requires them before commit.

### 4. Selection by what a test reads

The mechanism exists: the graph's first hop, the function-level refinement, and the
observed-inputs recorder (`ObservedTestInputs`, `TestInputRecorder`). It lacks three
things:
- test-function roots;
- `module.attr` use edges;
- an entry-point rule for `__main__`.
The 677 against 238 contrast is file size: test_molt_dev.py against three small files.

### 5. Across stacks: batch, bisect on failure

Since 12-01, 160 landings landed and 58 failed: 27%, an upper bound because some
failures are infrastructure. At 27% per stack:
- a 2-stack batch passes 53% of the time, and bisection costs about 1.7 candidate runs
  per 2 stacks, about 15% fewer runs;
- a 3-stack batch passes 39% of the time, and the gain falls.
Batching pays only after the failure rate drops. Prior art: bors and merge-queue
batching, and rustc's rollups, which batch only pre-reviewed, low-risk PRs. That is the
same precondition.

### 6. Reuse the compiler's own machinery

- **Ruff, the owner's simplest candidate.** It fits the import scan only.
  - The pinned 0.17.1 warns that "`ruff analyze graph` is experimental" even with
    `--no-preview`.
  - The newest release at least 7 days old is 0.17.6 (2026-11-19), so the pin is five
    patch releases behind the newest-at-7-days rule. Whether 0.17.6 drops the warning
    is unchecked, because checking needs a download.
  - Against the graph, Ruff's per-test closure differs for all 972 tests, in both
    directions. The graph holds .py files that Ruff lacks: directory reads, path literals
    and conftests (956 conftest entries). Ruff holds files the graph lacks for 843
    tests: TYPE_CHECKING imports, which the graph excludes by design.
  - With `--detect-string-imports` Ruff finds 2,316 files and 12,695 edges.

  So Ruff can feed the import edges. The harness, path and generator edges stay, and the
  warm cost does not change (see 0.3).
- **molt-discovery: does not fit as the driver.** It admits target-minor source under
  the verified subset, for programs being compiled (lib.rs:1-8; filesystem.rs search
  paths). The repo's tools and tests are not such programs. It does fit as the parser
  source: molt-discovery re-exports `ruff_python_ast`, which the workspace already
  builds.
- **molt-build-record: fits for the keys.** It already owns request keys. Measured on the
  Mac with an empty target: 3.36 s cold build, 0.40 s rebuild after a touch, 132 MB.
- **The HF-1076 solver: fits in form, not in need.** Selection is reachability over
  (changed inputs → readers), which is a monotone set client. But it is one backward
  search over a static graph, with nothing to iterate to a fixed point. It is not worth
  the coupling as a second client until the graph gains a real fixpoint. Fixture
  parameter closure is the nearest candidate.
- **rustc dep-info: fits for crate units**, as the reuse draft says.
- **Must not be built:** a second Python graph, a Python key authority, a selection
  database. The graph's facts move to Rust; nothing new appears beside them.

**Hubs.** Test files reached through Ruff's graph, by file-level transitive closure:
dx.py reaches 807-810. A count of 859 also includes helper files.
The top 25 non-test modules each reach 807-837 test files. They are all low-level
`src/molt` modules, such as target_python_policy, file_publication and
process_environment. Splitting any one of them changes little, because the reach runs
through strongly connected components:
- 119 files, 114 of them in src/molt/cli: the Python CLI. The Rust CLI port deletes it
  this month, so do not split it.
- 65 files containing dx.py: 40 in src/molt and 25 in tools, because tools and src/molt
  import each other. Breaking the src → tools edges is the cut that removes the most
  reach.

At presubmit, the dx.py hub is the three harness definitions named in 0.4. Moving them
into the module the conftest needs removes dx.py from the first hop of 946 of 972 test
files.

**Language for the moved parts: Rust.**
- Rust reuses the parser crates the workspace already builds, and molt-build-record's
  key code.
- A small crate builds in 3.4 s cold and 0.4 s warm.
- Zig's cost: a second toolchain to pin and provision on every farm host. Zig also has no
  Python parser, so the import, fixture and path scans would be rewritten on a new
  parser.
- The graph's scans are Python AST visitors (`_FactCollector`, :776). Ruff's AST in Rust
  is the nearest port.

**What moves and what goes:**
- The scan (`_FactCollector`, `scan_source`) moves to Rust, on `ruff_python_ast`.
- Graph assembly and `direct_readers` move with it: this is the 1.54 s.
- Keys move to molt-build-record.
- The compiler-surface digest is deleted, replaced by the reuse draft's spawn closure.
- The observation recorder stays a pytest plugin, because it observes Python.

### Ranking by gate-seconds saved per landing

1. **Non-gate wall (section 2):** about 2,350 s on adc37cd733. The landing-path table and
   its commits own this.
2. **Reuse after rebase (reuse draft):** up to 4,453 farm gate-seconds on a rebased
   landing. It needs the surface digest gone and farm records.
3. **Selection precision (sections 0.1 and 4):** 244 s whenever a module node pulls
   test_molt_dev.py. The three-definition harness move for dx.py goes with it.
4. **Gate-level subsumption (section 3):** up to 506 s per landing that selects
   crate-tests-changed. This historical estimate predates the return to commit gates.
5. **Build once (section 1):** the backend prebuild landed (6dc1516a1c); the rest is
   unmeasured, and the shared store covers it.
6. **Batching (section 5):** about 15% fewer runs at today's failure rate.

## Approved landing design (owner 2026-12-08)

### Gate keys across landing stages (HF-623, 2026-12-17)

The approved keyed action applies at commit, precheck, batch and postsubmit.
The commit hook checks the prospective tree. That check authorizes the
commit only. A gate pass belongs to its admitted execution cell, command,
effective profile, tools, environment and input objects. The backend
prebuild and Cargo product groups supply mutable files. Their producer in
`molt_dev_gates` owns availability. A pass alone cannot deliver those files.
The queue owns postsubmit selection and verdicts, including data readers.

Select tests once through `DependencyGraph.direct_readers`. On 8ee20c6f
over b02b705db the early consumer pass spent 276 s treating imported data
as script execution. The graph selected two importers. Postsubmit selected
all 13 potential readers, including test_molt_dev in the Linux repository
tests. Selection establishes coverage obligations only.

Resolve source scope at the gate's existing read boundary. A missing
declaration must name the input and stop admission. Directory identities
cover dynamic traversals. Diff readers need both sides and history readers
need the actual log range. A sparse copy failed this test. Omitting a
registry root yielded an empty iterator and copying the namespace gate
inputs took 0.97 s for a 0.31 s gate. Hidden subprocess file and environment
reads remain outside this check. This is not a hermetic sandbox.

#### Gate outcomes (HF-1311)

One closed enum names the outcome of each selected action. The executor
classifies the evidence once. Readers use that decision through publication.

| Evidence at the boundary | Outcome | Effect |
| --- | --- | --- |
| Admission lacks an input, capacity or proof of closure | Refused(reason) | Stop and name the missing evidence |
| The host cannot be reached | Unreached(host) | Report that observation once |
| The executor omits work after a stop | Skipped | Leave that obligation unsatisfied |
| The owner stops work, including at the budget | Cancelled(by) | Preserve completed proofs and stop |
| A closed command reports failure | Failed(evidence) | Keep its diagnostics and block |
| A closed command succeeds for its admitted inputs | Passed(key) | Only this exact key may satisfy another selection |

A cancellation request alone cannot erase a completed result. Unresolved
cleanup blocks publication. Each outcome is terminal for that execution.
A selection passes only with a pass for every required key. Missing evidence
cannot excuse a gate. A lease begins unobserved.
The starter acquires it before publishing the run. While held, only the
starter can direct collection. Closing the handle releases it, including
when the OS closes it on process death. The detached owner blocks on that
release before reading the starter's final record. A missing lease proves
nothing. The collector takes its own exclusive lease for any remaining work.
The run owns remote retirement and reports its errors separately. A cleanup
error cannot replace a test verdict. The queue admits no partial precheck.

#### Admitting gate declarations (HF-1310, pending)

Land the pinned controller reader before changing the plan. Resolve each
command's declaration from its plan row or the selector's data contract.
A rule name, scheduling class or unknown pytest node supplies no scope.
Refuse the command and name the missing input before lookup. Never execute
candidate code to obtain a declaration. Use Git identities for files and
traversed directories, both sides for a diff, and the actual log range for
history. A pass needs the same admitted tools, effective profile, execution
cell, environment and command at every stage. Check each selected key at
the hook, including remote executions in their own cell. Keep the last two
distinct passes per normalized command in the result writer. An absent
pass cannot authorize a commit. Product consumers still require the actual
outputs. File and environment reads inside opaque children remain unverified.

### Implementation progress on 2026-12-14

The first 62bbc7be56 farm sweep took 9,499.8 s on Linux arm64.
Its 3,472 outcomes left 3,459 keyed, 6 matching compile rejections without a link and
7 skipped. Of the keyed results, 2,745 passed and 714 failed before pins.
The nine top-level directories missed 16 of Nightly’s 3,399 programs
among the keyed results. Physical recursion selects 3,538 programs and
includes all 3,399. The farm post-submit uses its existing 43,200 s
service deadline. The 5,400 s fast-landing deadline cannot cover this run.
See [keyed results](foundation/25_op_kind_registry.md) for publication.

At 291afbab35, molt-linux ran all 3,538 programs in 11,194 s. The old
format reported 3,525 keys, 2,904 raw passes, 621 failures, 6 unkeyed
passes and 7 skips. After policy, 2,939 passed, 587 mismatched and 5
unexpectedly passed. One raw failure was an operator stop of the proxy
tunnel after 4,436 s waiting for a client that never connected. Post-submit
now takes the differential timeout from the same scheduled family as
Nightly. The native harness uses its 300 s run allowance and 600 s build
allowance to bound a cold first execution. The old keys hashed a missing
link observation. They measure outcomes only and cannot seed the base.

On 717d32d242, `consumer_gate` selects changed tests and first-hop readers,
separates data readers, and records exact-tree evidence. The plan runs
`check_typed_facts` for changed lines. Signature checks block and identity
annotations remain advisory. `gate_result_cache` hashes declared Git inputs
and execution facts. Rebase reuse is possible for the same narrow key.
`recorded_pass` checks schema, key and log existence. It cannot prove
the log contents, undeclared reads or completeness of the selected set.
Check the declared inputs and resulting artifacts independently before
reuse. Whole-tree post-submit and changed-crate cells remain the oracle
for narrower keys. Keep one checker for consumer, queue and replay.

`PRECHECK_BUDGET` is 600 s and `FAST_LANDING_BUDGET` is 5,400 s.
The 805 s repair of 717d32d242 included 507.5 s of LLVM replay and
152.5 s for the critical stdlib audit. It establishes neither the compiler
p90 nor ten consecutive landings without idle waits. The backend prebuild
is shared. Remaining work includes scheduling the whole selection,
eliminating overlapping cohorts, moving tests with median ≥60 s to
post-submit and proving complete toolchain coverage. Keep one witness per
distinct defect. All 6 unkeyed passes were match-pattern inputs
that both compilers rejected. The native row reported a failed build
with exit 2 in each case. These outcomes have no link identity. Keep
them in the full log and require a key on every executed program. The
7 skips cover 4 Windows programs, 1 WASM program and 2 explicit skips. A candidate must supply a final outcome for
every selected program. An unkeyed failure or expected-failure pin cannot
prove a comparison. The next complete farm run must show the new selection
and monotone publication in use before removing any shard.

**Required behavior.** Every gate is a keyed action. Its receipt binds all
declared inputs and reuse requires an exact match. Treat any undeclared input
as a failure. A small listed checker decides independently of the untrusted
finder. The approved design pairs thin presubmit with automatic postsubmit
reversion of a culprit.

**Current enforcement.** [Gate keys](#gate-keys-built-2026-12-10) and pass
records support reuse for keyed actions. Detection of undeclared reads and
independent checking are incomplete. A green receipt alone cannot prove every
read was declared. Reject known omissions even when a key matches. The queue
can revert a confirmed culprit when failures reproduce locally, the parent passes,
main stays put and the revert applies. See the [running queue](../ops/INTEGRATION.md#the-landing-queue-land-queue-run).

## Exit condition and apparatus freeze (owner directive 2026-11-07)

The [standing freeze](../../AGENTS.md#development-apparatus) already applies.
New apparatus requires a measured defect it catches. These targets govern when
dedicated apparatus work ends. They do not postpone the freeze.

The apparatus work ends when all four hold; the integrator owns it until then.

1. The common path works on the supported host (macOS arm64): edit, `uv run --no-project python -B tools/venv_exec.py python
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

Landing-path exit (owner 2026-12-08). Work on the landing, gates, farm and queue ends when
all four hold:

1. Over ten landings: zero waits in which no gate runs, and zero hand cancels.
2. No run fails for a missing toolchain.
3. A tooling change lands in under 600 s.
4. Every landed commit gets a post-submit verdict.

Use [direct integration](../ops/INTEGRATION.md#direct-integration-for-a-small-apparatus-fix)
for small known fixes. After exit, return capacity to the compiler and limit
apparatus changes to deletion or repair of demonstrated defects.

## Typed facts at the gate (owner 2026-11-08)

Owner rule: "No fact should ever be carried as loose strings or untyped values, except where
absolutely necessary or optimal." Prose rules read at session start did not hold, so the rule is
mechanical. `tools/check_typed_facts.py` runs in the `always` static gates on the lines a change
adds (prior art: reviewdog `filter-mode=added`, Tricorder's diff-scoped analysis):

- **Blocking** (ruff): an unannotated parameter or return (ANN001, ANN002, ANN003, ANN201, ANN202),
  `Any` in a signature (ANN401), a `type: ignore` without a rule code (PGH003).
- **Blocking** (`TYPED-BOX-ABI`) guards generated boxing and layout declarations.
  Following the [Rust Reference on associated items](https://doc.rust-lang.org/reference/items/associated-items.html)
  (MIT/Apache-2.0), inherent members are keyed by declaring type and name. A bare
  member name would conflate independent tables. Free ABI names and wire values
  remain protected in every scope.
- **Advisory** (AST): an identity-shaped name (`kind`, `role`, `mode`, `state`, `status`, `tier`,
  `surface` and similar) annotated as plain `str`, and `Any` in a variable annotation.

Files `ty` does not check (`[tool.ty.src] exclude`) and generator outputs are skipped. The backlog
the rule leaves (2026-11-08, ruff on `src/molt`: 311 `Any` in signatures, 690 unannotated
parameters, 128 missing returns) burns down through a `gate_flip` per rule family.
Select `--sections typed` for the optional `TYPED_FACTS` reminder or
`--sections egm,typed` for a design that needs both blocks. The static gate
applies independently of the brief. A write-time hook waits for the pipeline
redesign (HF-810): it must resolve the edited file's own checkout and run that checkout's launcher,
since lanes edit slots, not the primary checkout.
