# Differential Test Index

Last updated: 2026-12-02

This directory is the canonical home for Molt differential tests.

## Lanes

- `tests/differential/basic/`: core language and builtin semantics.
- `tests/differential/stdlib/`: stdlib module and submodule semantics.
- `tests/differential/pyperformance/`: targeted pyperformance smoke inputs.

## Running

Use canonical artifact roots before long sweeps. The run context exports the
artifact root, Cargo target, caches and scratch; scratch never lands in the
checkout:

```bash
eval "$(python3 tools/run_context_env.py --format posix)"
# The mandatory memory guard and adaptive memory limits are default-on.
# Optional native /usr/bin/time RSS profiling uses MOLT_DIFF_MEASURE_RSS=1;
# see docs/OPERATIONS.md for metric scope and proof-custody limits.
```

Example targeted run:

```bash
UV_NO_SYNC=1 uv run python3 -u tests/molt_diff.py \
  tests/differential/stdlib/re_parity.py \
  tests/differential/basic/dataclasses_parity.py \
  --python-version 3.12 \
  --build-profile dev \
  --jobs 1 \
  --live
```

## Fresh Evidence

- 2026-12-02 HF-682 V4d, macOS arm64, CPython 3.15.2. The dev candidate passed all seven
  files and 20 backend comparisons on Cranelift, LLVM and Wasm. `literal_cells_threads.py`
  selected Cranelift and LLVM because Wasm has no threads. The other cases were
  `literal_cells.py`, `memory_error_sized.py`, `release_through_field_finalizer.py`,
  `virtual_container_frame_observers.py`, `virtual_object_escapes.py` and
  `gc_collection_at_poll.py`. The memory guard closed with no test failures and
  a 3.94 GB peak process-tree RSS.
- 2026-03-19 targeted recovery:
  - serializer blocker fixed for persisted module-analysis caches with `bytes` defaults;
  - targeted builtins-symbol differential cases now pass:
    - `builtins_symbol_open_5fc7e38b.py`
    - `builtins_symbol_property_269fe373.py`
    - `builtins_symbol_compile_36d0981b.py`
  - focused regressions now pass:
    - historical `re_match_metadata.py` (now the metadata group in
      `tests/differential/stdlib/re_parity.py`)
    - `tests/differential/basic/dataclasses_frozen_instance_error.py`
  - original parity regressions now pass:
    - `tests/differential/stdlib/re_parity.py`
    - `tests/differential/basic/dataclasses_parity.py`
  - evidence artifacts:
    - `logs/diff-targeted-builtins/`
    - `tmp/diff-targeted-builtins/summary.json`
    - `logs/diff-regressions-green3/`
    - `tmp/diff-regressions-green3/summary.json`
    - `logs/diff-parity-rerun/`
    - `tmp/diff-parity-rerun/summary.json`

## Open Operational Risk

- Full-suite differential throughput remains expensive on this host. Recent targeted reruns show build RSS peaks above 6 GB for some parity cases, so broad sweeps should continue to use RSS measurement, canonical temp roots, and low parallelism when triaging.
