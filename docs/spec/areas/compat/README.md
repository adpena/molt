# Compatibility Architecture (CPython 3.12+)

**Status:** Active
**Owner:** frontend + runtime + stdlib + tooling
**Purpose:** Canonical architecture for tracking Molt compatibility against CPython 3.12+ across language, stdlib, C-API, native targets, and wasm targets.

## Non-Negotiable Governance

- This directory is the canonical compatibility truth for Molt.
- Compatibility claims must be organized by CPython architecture surface, not ad-hoc feature buckets.
- All major compatibility claims must include reproducible evidence (differential tests and/or generator output).
- No dual truth: if a file is generated, humans do not hand-edit semantic status in that file.
- Native and wasm compatibility must be tracked as first-class dimensions, not hidden in prose notes.
- Test version-specific behavior on each affected minor from 3.12 through 3.15.
  [Target policy](../../../../src/molt/target_python_policy.py) requires 3.15 for qualification.
  Evidence on an earlier minor qualifies only the case that ran.
- Implemented or generated API coverage is not execution acceptance. Completed
  matrix cells identify the source revision, Python version, target OS and
  architecture, backend, profile, capabilities, and replayable evidence. Missing
  evidence remains unverified; it must not inherit a sibling cell's result.
- Third-party ecosystem compatibility is a primitives/wiring/integration
  program, not a package-by-package reimplementation program. Source-recompiled
  extensions must compile against Molt's ABI, link Molt runtime symbols, stage
  through Molt import/package custody, and execute only the reachable object and
  symbol closure for the user's program.
- NumPy/SciPy-style support claims require more than C-API scan green: package
  build, link, import, runtime execution, deterministic parity, binary closure,
  and performance/size evidence must move together for the claimed surface.
- Tinygrad compatibility means exact upstream API and semantic fidelity over
  Molt's shared tensor/GPU primitives. Molt-owned GPU code may be the
  implementation substrate, but it must not drift from tinygrad's public
  behavior.

## CPython Reference Inputs

Use the [pinned releases](../../../../config/cpython_regrtest_sources.toml) and
the corresponding Python language, library and C API references. Record the
exact patch release and compare the affected behavior with that interpreter.
A local documentation mirror is optional.

[Setup](../../../getting-started.md) installs the selected sources on request.
The [source plan](plans/stdlib_source/design.md) distinguishes compiler inputs,
reference text and test inputs. A reference pin establishes provenance.
Execution claims require the corresponding native or Wasm result.

## Directory Taxonomy
- `contracts/`: normative contracts and policy boundaries.
- `surfaces/language/`: language-level compatibility (syntax, semantics, PEP coverage).
- `surfaces/stdlib/`: stdlib API/behavior/intrinsics coverage and platform availability.
- `surfaces/c_api/`: `libmolt` C-API contract and symbol coverage.
- `surfaces/ecosystem/`: third-party package claims, including whether evidence
  is only scan/source-shape green or reaches build/link/import/runtime parity.
- `plans/`: execution programs and lowering plans.

## Canonical Status Model
Use this status vocabulary in all newly authored coverage matrices:
- `missing`: no intentional implementation.
- `api_shape_only`: import/name shape exists but behavior is not implemented.
- `behavior_partial`: behavior implemented for a meaningful subset; gaps documented.
- `behavior_full`: behavior matches targeted CPython version policy for supported semantics.
- `intentional_divergence`: explicit project-policy divergence.

Track these dimensions when relevant:

- `py312`, `py313`, `py314`
- `native`
- `wasm_wasi`
- `wasm_browser`
- `linux`, `macos`, `windows`
- architecture, backend, runtime profile, and capabilities

## Generated vs Hand-Edited Files
Generated files (do not hand-edit semantic data):
- `surfaces/stdlib/stdlib_intrinsics_audit.generated.md`
- `surfaces/stdlib/asyncio_surface.generated.md`
- `surfaces/language/core_language_pep_coverage.generated.md`
- `surfaces/language/generator_api_coverage.generated.md`
- `surfaces/stdlib/stdlib_platform_availability.generated.md`
- `surfaces/ecosystem/ecosystem_compat_matrix.generated.md`

Hand-edited control files:
- `surfaces/stdlib/stdlib_surface_matrix.md`
- `surfaces/language/type_coverage_matrix.md`
- `surfaces/language/syntactic_features_matrix.md`
- `surfaces/language/semantic_behavior_matrix.md`
- `surfaces/c_api/libmolt_c_api_surface.md`
- `surfaces/c_api/c_api_symbol_matrix.md`
- `plans/stdlib_lowering_plan.md`
- `plans/tkinter_lowering_plan.md`
- all files under `contracts/`

## Required Update Workflow

Update the authority for the changed contract and regenerate its affected
projections; do not run unrelated generators for a prose-only change. For
stdlib/version coverage changes, the existing commands are:

1. Refresh stdlib union baseline and source indexes when their inputs change (after a
   CPython pin moves in `config/cpython_regrtest_sources.toml`, run
   `uv run --no-project python -B tools/venv_exec.py python tools/gen_stdlib_module_union.py --refresh-sources` first):
   - `uv run --no-project python -B tools/venv_exec.py python tools/gen_stdlib_module_union.py --write`
   - `uv run --no-project python -B tools/venv_exec.py python tools/gen_stdlib_members.py --write`
2. Refresh stdlib intrinsic audit doc:
   - `uv run --no-project python -B tools/venv_exec.py python tools/check_stdlib_intrinsics.py --update-doc`
3. Refresh CPython availability matrix:
   - `uv run --no-project python -B tools/venv_exec.py python tools/gen_compat_platform_availability.py --write`
4. Re-run compatibility gates:
   - `uv run --no-project python -B tools/venv_exec.py python tools/check_stdlib_intrinsics.py`
   - `uv run --no-project python -B tools/venv_exec.py python tools/check_stdlib_intrinsics.py --critical-allowlist`
   - `uv run --no-project python -B tools/venv_exec.py python tools/check_dynamic_policy.py`
   - `uv run --no-project python -B tools/venv_exec.py python tools/check_differential_suite_layout.py`
5. Sync affected public claims in the same change, starting with onboarding:
   - `README.md`
   - `docs/getting-started.md`
   - `docs/spec/STATUS.md`
   - `ROADMAP.md`
   - `docs/spec/README.md`
   - `docs/INDEX.md`

Keep README concise and link to these authorities instead of copying matrices.
Historical receipts and machine-specific proof state belong in operational
evidence, not in the public quickstart. Do not promote diagnostic-only or
dirty-source results into release or cross-target acceptance claims.

## Canonical Indexes
- Language surface index: `docs/spec/areas/compat/surfaces/language/language_surface_matrix.md`
- Stdlib surface index: `docs/spec/areas/compat/surfaces/stdlib/stdlib_surface_index.md`
- C-API surface index: `docs/spec/areas/compat/surfaces/c_api/c_api_surface_index.md`
- Dynamic execution/reflection policy contract: `docs/spec/areas/compat/contracts/dynamic_execution_policy_contract.md`
- Execution plan: `docs/spec/areas/compat/plans/stdlib_lowering_plan.md`
- Tkinter execution plan: `docs/spec/areas/compat/plans/tkinter_lowering_plan.md`
