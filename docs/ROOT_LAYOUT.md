# Root Layout Contract

This document defines the intended repo-root surface for Molt.

## Goal

The repository root should look like a production OSS project:

- obvious entrypoints
- obvious source/workspace directories
- obvious canonical artifact roots
- no loose scratch files, generated outputs, or one-off engineering debris

## Keep At Root

Root is reserved for:

- top-level manifests and lockfiles
  - `Cargo.toml`, `Cargo.lock`
  - `pyproject.toml`, `uv.lock`
  - `setup.py` (places the native `molt` launcher's Cargo target for the build backend)
- top-level project docs
  - `README.md`
  - `AGENTS.md`
  - `LICENSE`
  - `ROADMAP.md` (the one forward plan)
  - `SUPPORTED.md` (thin pointer doc only)
- repo config
  - `.gitignore`
  - `.github/`
  - `.cargo/`
  - other small root-scoped config files
- canonical source/workspace directories
  - `src/`, `runtime/`, `tests/`, `tools/`, `docs/`, `examples/`, `demo/`, `bench/`, `ops/`, `packaging/`, `vendor/`, `include/`, `formal/`, `fuzz/`, `wasm/`
- canonical artifact roots already documented by repo policy
  - `target/`, `tmp/`, `logs/`, `build/`, `dist/`

## Do Not Keep At Root

The following do not belong at root:

- generated outputs such as `output.o`, `manifest.json`, `worker.js`, coverage `.profraw`, ad hoc JSON outputs
- personal tool blobs or editor-specific exports
- one-off patch files and patch-application scripts
- session notes and historical scratch documents
- a second roadmap, or a dated plan or session document (`YYYY-MM-DD-*plan*.md`)
- local denial/test output files

## Canonical Homes

- WASM runner: `wasm/run_wasm.js`
- Rust workspace members live under `runtime/` and are listed in the root [Cargo manifest](../Cargo.toml).
- Shared utility scripts: `tools/scripts/`
- Benchmark results: `bench/results/`
- Logs and operational traces: `logs/`
- Ephemeral scratch outputs: `tmp/`
- Cargo/build artifacts: `target/`
- Build staging artifacts: `build/`
- Internal notes, agent memory, archived artifacts, and one-off patch bundles: outside the repo in a local archive location

## Review Rule

This layout separates local artifact locations from publishable source. `logs/`,
`tmp/`, process/guard traces, agent handoffs, and one-off investigation plans must
not be tracked or force-added. Preserve their useful evidence outside the source
checkout or in ignored local artifacts. A directory being a canonical artifact
home does not make its contents public repository material.

Public documentation should serve users or contributors: setup, supported
contracts, architecture and design rationale, testing, maintained benchmarks,
security, and releases. Fold durable conclusions into those owning documents or
regressions instead of adding session reports and duplicate status files.
Curated benchmark data and test fixtures may be tracked when a maintained
consumer requires them; raw per-run logs and machine-specific state may not.

`tools/check_public_source_boundary.py` enforces this boundary in the always-run
static gates of every landing, and the `public-source-boundary` pre-commit hook
runs the same tool (HF-768). It refuses tracked files under the local artifact
roots, raw benchmark logs and guard traces, and machine-local settings. Its
`ROOT_ENTRIES` set is the one list of entries the root may hold; a new root
entry is an edit of that set, reviewed with the change that needs it. Ignored
files must not be force-added to bypass this boundary. This path check
supplements review of a document's purpose; it does not classify maintained
specifications as scratch.

Automatic artifact roots for a checkout nested inside another Git checkout must
sit outside every enclosing source checkout. `molt.custody_layout` owns that
boundary and the shared Git metadata reader; safe external worktrees retain
their existing roots. Explicit artifact and execution-root selections keep
their declared semantics. Supervisor stores refuse any overlap with a source
checkout or receipt custody, including an enclosing checkout. Changing placement
does not adopt or retire artifacts at a previous address.

If a new file is about to land in root, ask:

1. Is it a stable project entrypoint, manifest, or top-level doc?
2. Is it a stable canonical directory?
3. Is root explicitly the documented home for this artifact class?

If the answer to all three is no, it should not be in root.
