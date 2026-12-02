# Molt CLI Reference

Molt is a Python compiler that produces native binaries and WebAssembly modules.
It follows the same design principles as `cargo`, `go`, and `uv`: fast, predictable, and minimal configuration.

## Quick Start

```bash
# Build and run a Python file
molt run app.py

# Build an optimized binary
molt build app.py --release

# Build a split-runtime Worker locally
molt deploy cloudflare app.py --dry-run
```

---

## Command Reference

### Core Commands

#### `molt build`

Compile a Python file to a native binary, WASM module, or MLIR text.

```bash
molt build app.py                        # Build with default settings
molt build app.py --release              # Optimized release build
molt build app.py --target wasm          # Build for WebAssembly
molt build app.py --target mlir          # Emit MLIR text (requires LLVM 22)
molt build app.py --python-version 3.14  # Compile with explicit target semantics
molt build --module mypackage            # Build a package by module name
molt build app.py --output dist/app      # Custom output path
molt build app.py --platform cloudflare   # Platform-optimized build
```

When no CLI file or `--module` is supplied, `molt build` can resolve the entry
from project configuration: `[tool.molt.build] entry-file = "app.py"` or
`entry-module = "pkg"`. CLI entry selectors override configured selectors.

| Flag | Description |
|------|-------------|
| `--target TARGET` | Build target: `native` (default), `wasm`, `mlir`, or a target triple (e.g. `aarch64-unknown-linux-gnu`). |
| `--release` | Optimized release build (alias for `--build-profile release`). |
| `--module MODULE` | Entry module name. Uses `pkg.__main__` when present. |
| `--python-version VERSION` | Target Python semantics: `3.12`, `3.13`, `3.14` or `3.15`. Defaults from `[tool.molt.build] python-version`, then the default target `3.15` when `project.requires-python` admits it (else the newest target it admits), then `3.15`. |
| `--output PATH` | Output path for the artifact. Default final wasm/object outputs land under `dist/` when omitted. |
| `--out-dir DIR` | Output directory for final artifacts. |
| `--build-profile {dev,release}` | Select the program and runtime build profile. The default for `build` is `release`. |
| `--platform {cloudflare,browser,wasi,fastly}` | Select deployment optimization defaults. |
| `--profile PROFILE` | Accepts a build profile or a legacy deployment platform name. |
| `--rebuild` | Disable build cache (alias for `--no-cache`). |
| `--json` | Emit JSON output for tooling integration. |
| `--verbose` | Emit verbose diagnostics. |

<details>
<summary>Advanced flags (hidden from <code>--help</code> by default)</summary>

| Flag | Description |
|------|-------------|
| `--type-hints {ignore,trust,check}` | Apply type annotations to guide lowering. |
| `--type-facts PATH` | Path to type facts JSON from `molt check`. |
| `--pgo-profile PATH` | Path to PGO profile artifact for optimization hints. |
| `--pgo-collect` | Instrument the binary to collect PGO counters at runtime. |
| `--emit {bin,obj,wasm,jit}` | Select artifact format. `jit` publishes a JIT image (`<name>_molt.jit`) for the development JIT tier instead of an executable; see `molt run --tier`. A JIT image runs only from the checkout that built it, and it expires (see "JIT tier costs and expiry"); ship `bin`. |
| `--linked / --no-linked` | Emit linked WASM artifact alongside output. |
| `--split-runtime` | Produce separate runtime and app WASM modules. |
| `--wasm-opt-level {O1,O2,O3,O4,Os,Oz,bounded}` | Post-link optimization for monolithic Wasm. Use `bounded` for a short, fixed pass sequence when build latency matters. Release deployment profiles select their shipping policy by default. |
| `--precompile` | Have `molt-wasm-host` publish source-bound precompiled containers for faster startup. |
| `--snapshot` | Generate a non-restorable `molt.snapshot.json` metadata template; live runtime state and pause/resume are not supported. |
| `--portable` | Use baseline ISA (no host-specific CPU features). |
| `--deterministic / --no-deterministic` | Require deterministic inputs (lockfiles). |
| `--build-profile {dev,release}` | Profile for the generated program and its runtime. The host compiler has an independent profile selected by `MOLT_BACKEND_PROFILE`. |
| `--stdlib-profile {auto,micro,edge,standard,server,full}` | Runtime stdlib intent. `auto` is the default and selects the smallest concrete tier whose Cargo feature ceiling covers the reached intrinsic set; named tiers are explicit ceilings. |
| `--wasm-profile {auto,full,pure}` | WASM import profile (`auto` plans imports from observed IR). |
| `--progress {auto,plain,off}` | Show terminal status, plain phase lines, or no status; also supported by `molt run`. |
| `--headless` | Use plain status lines without terminal control codes; also supported by `molt run`. |
| `--quiet` | Hide build status and success messages while retaining errors and guest output; also supported by `molt run`. |
| `--cache / --no-cache` | Enable/disable build cache. |
| `--cache-dir DIR` | Override build cache directory. |
| `--trusted / --no-trusted` | Select the finite generated maximum built-in capability tier. |
| `--capabilities SPEC` | Capability profiles/tokens or path to manifest. |
| `--sysroot PATH` | Sysroot path for native cross-compilation. |
| `--lib-path DIR` | Additional Python package search directories (repeatable). |
| `--include-module MODULE` | Compile MODULE and its imports although no static import reaches it, for code that imports it by a runtime name (repeatable; adds to `[tool.molt.build] include-modules`). An include module that does not resolve fails the build. |
| `--emit-ir PATH` | Write lowered IR JSON to a file. |
| `--diagnostics / --no-diagnostics` | Enable compile diagnostics. |
| `--diagnostics-file PATH` | Path for diagnostics JSON output. |
| `--diagnostics-verbosity {summary,default,full}` | Stderr diagnostics detail level. |
| `--respect-pythonpath / --no-respect-pythonpath` | Include PYTHONPATH entries as module roots. |
| `-P / --safe-path` | Omit the implicit script-directory or invocation-cwd import root. Nonempty `PYTHONSAFEPATH` also selects this build-time policy; explicit roots remain available. |
| `--runtime-feedback PATH` | Path to runtime feedback artifact for hot-function hints. |

##### Diagnostics

Diagnostics JSON includes `binary_image_closure`, the same closure plan used by
lowering and wrapper-cache manifests. `known_modules` is the full admitted
runtime closure; `compile_modules` is the set actually lowered into the binary.
It also includes `binary_image_analysis`, a compact cross-layer evidence
envelope for source/AST metrics, module schedule hashes, lowering configuration,
backend IR/TIR-input shape, and final artifact/link facts when available. Its
frontend `source_identity` section carries the SourceSite digest family:
source hashes, span-derived AST site digests, binary-image roles, and one
semantic identity digest for joining IR/TIR/backend evidence back to parsed
source without embedding raw source text. The backend IR section also reports
`source_sites`: attributed-op coverage, line hot spots, and a stable digest over
the actual lowered op stream's `source_line` / column carrier, so backend and
artifact evidence can join to the same source-site authority without rewalking
the AST. The same backend section includes `allocation_ownership`, a source-
attributed event projection over heap/stack allocation roots, refcount retain/
release ops, heap-exposure ops, arena eligibility, and finalizer-sensitive
results. The allocation/refcount categories come from the generated
`op_kinds.toml` authority, with frontend `borrow`/`release` aliases
canonicalized to `inc_ref`/`dec_ref` before analysis, so the diagnostic envelope
is evidence over existing IR/TIR facts rather than a private CLI classifier.

</details>

#### `molt factgraph`

Compile an entry module through the frontend and TIR module pipeline, then write
the selected function's fact graph JSON. Schema v3 records `source_site` on
producers, consumers, and facts, includes `source_file` when frontend source
identity is available, records `event_id` on event facts, and emits generated
allocation/ownership facts for heap/stack roots, refcount balance, heap
exposure, arena eligibility, finalizer sensitivity, and explicit release
boundaries.

```bash
molt factgraph app.py molt_main --output tmp/facts/molt_main.json
molt factgraph --module pkg.app entry --output tmp/facts/entry.json --target wasm
molt factgraph app.py hot_loop --output tmp/facts/hot_loop.json --target llvm
```

| Flag | Description |
|------|-------------|
| `--module MODULE` | Entry module name. Uses `pkg.__main__` when present. |
| `--output PATH` | Required fact graph JSON artifact path. Relative paths resolve from the project root. |
| `--target {native,wasm,llvm}` | Target semantics used by the TIR pipeline. |
| `--backend {auto,cranelift,llvm}` | Native backend fact selection; `--target llvm` selects the LLVM backend. |
| `--profile {dev,release}` | Build profile for TIR optimization. |
| `--type-hints {ignore,trust,check}` | Apply type annotations to guide lowering and specialization. |
| `--python-version VERSION` | Target Python semantics: `3.12`, `3.13`, `3.14` or `3.15` (default `3.15`). |
| `--capabilities SPEC` | Capability profiles/tokens or path to manifest. |
| `--trusted / --no-trusted` | Select the finite generated maximum built-in capability tier. |
| `--json` | Emit JSON command status for tooling. |
| `--verbose` | Emit verbose backend diagnostics. |

With `--json`, command status reports `target` as the requested factgraph
target, `backend` as the effective native backend fact lane, and
`pipeline_target` as the canonical build target used internally.

#### `molt run`

For repeated Wasm edits, pass `--wasm-opt-level bounded --build-arg=--split-runtime`
to reuse application objects and execute the app against a separate runtime.
The resulting deployment includes both Wasm modules. The default release run
builds a linked artifact with the release optimizer policy.

Execute native programs directly or run Wasm with the bundled Node host. Selecting MLIR emits compiler IR for inspection.

`molt run` defaults to the fast `dev` profile while `molt build` defaults to the optimized `release` profile — the same convention as `cargo run` / `cargo build --release`. The verb does not lock the profile: pass `--profile dev|release` (or `--release`) to either command to override.

```bash
molt run app.py                          # Build and run natively
molt run app.py --release                # Optimized build and run
molt run app.py --target wasm            # Build and run with the Node host shim
molt run app.py --target mlir            # Build and emit MLIR text
molt run app.py --tier jit               # Run with in-memory application code
molt run app.py -- --arg1 val            # Pass args to your script
molt run --module mypackage              # Run a package
```

The Node runner reads the deployment manifest. By default the compiler builds
one linked module. Passing `--build-arg=--split-runtime` selects a separate app
and runtime. Combining split output with a required monolithic link, or passing
a different build target, fails before compilation. Script arguments after `--` reach the WASI guest.
Set `MOLT_NODE_BIN` to select a Node executable explicitly; otherwise Molt
uses its provisioned pinned Node when available, then Node on `PATH`.

| Flag | Description |
|------|-------------|
| `--target TARGET` | Build target: `native`, `wasm`, `mlir`, or a target triple. |
| `--release` | Optimized release build. |
| `--tier {aot,jit}` | How to run a native program. `aot` (default) builds an executable and runs it. `jit` builds a JIT image and runs it in the `molt-jit` runner, which compiles called application functions and specialized clones into memory and loads the same compiled stdlib as development AOT. The JIT tier runs only in a source checkout on aarch64 macOS (the verified cell), with the Cranelift code generator and no external native package artifacts; any other request fails before the frontend runs and never falls back to `aot`. `[tool.molt.run] tier` sets the default. |
| `--module MODULE` | Entry module name. |
| `--profile {dev,release}` | Build profile (default: `dev`). |
| `--python-version VERSION` | Target Python semantics for the build side. `molt run` forwards it to `molt build` and records it in wrapper cache manifests. |
| `--rebuild` | Disable build cache. |
| `--timing` | Emit timing summary (compile + run). |
| `--capabilities SPEC` | Capability profiles or manifest path. |
| `--trusted / --no-trusted` | Select the finite generated maximum built-in capability tier. |
| `--build-arg ARG` | Extra args passed to `molt build` (repeatable). |

`molt run` wrapper-cache identity includes the resolved binary image scope, the
full binary-image closure payload, target Python version, static import
modules, external static package/native artifact
custody, and the discovered source closure. A cache hit is valid only when those
facts and the output binary hash still match the manifest. A JIT build depends
on the backend that prepared its application, the runner and the runtime. A
cached launch renews the product-store entries for the runner, runtime, stdlib,
application data and runtime callable symbols. An evicted entry is a cache miss.

**JIT tier costs and expiry.** Program preparation links the stdlib archive
and its runtime generation once per image identity. Each process start loads
those images and stages stable entries for application functions and reachable specialized clones.
A local body's first call compiles it and applies process-specific relocations.
The function cache can reuse machine code across starts. On macOS the runner
turns off libc's large-block cache, which increases allocation time for programs
that churn large `malloc` blocks. `MallocLargeCache=1` preserves the cache. The [shared runtime design](design/dev_shared_runtime.md)
records measured startup costs.

A JIT image is a development artifact. Molt builds and cached launches renew
its linked images and runner. Standalone execution leaves their idle deadlines
unchanged. The product store can evict the entries after five idle days.
`molt cache evict` and removing the shared Cargo target directory can remove
them immediately. The shell reports a missing interpreter as exit 126.
A load failure or generation mismatch exits 125 and names the image.
Rebuild it with `molt build --emit jit`.


#### `molt test`

Use this command from a source checkout. In a binary installation it selects
the compiler-input tree. See the [installed command limits](../packaging/INSTALL.md#pip).

Discover and run test suites. Supports Molt's built-in dev suite, CPython differential tests, and pytest.

```bash
molt test                                # Run the default dev test suite
molt test --suite diff                   # Run differential tests vs CPython
molt test --suite pytest                 # Run tests with pytest
molt test tests/test_node_runtime.py             # Run a specific test file
molt test --suite diff --profile release # Diff tests with release builds
```

| Flag | Description |
|------|-------------|
| `--suite {dev,diff,pytest}` | Test suite to run (default: `dev`). |
| `--python-version VERSION` | Python version for diff suite (e.g. `3.13`). |
| `--profile {dev,release}` | Build profile for Molt builds in diff suite. |
| `--trusted / --no-trusted` | Select the finite generated maximum built-in capability tier. |

#### `molt bench`

Use this command from a source checkout. In a binary installation it selects
the compiler-input tree. See the [installed command limits](../packaging/INSTALL.md#pip).

Run performance benchmarks using the native or WASM harness.

```bash
molt bench                               # Run all benchmarks
molt bench --wasm                        # Run WASM benchmarks
molt bench --script tests/benchmarks/bench_sum.py         # Benchmark a custom script
molt bench -- --filter sort              # Pass args to bench tool
```

| Flag | Description |
|------|-------------|
| `--wasm` | Use the WASM bench harness. |
| `--script PATH` | Benchmark a custom script path (repeatable). |

#### `molt check`

Analyze a Python file or package and emit type facts without compiling.
Type facts can be fed into `molt build --type-facts` for guided specialization.

```bash
molt check src/app.py                    # Type-check a file
molt check src/                          # Type-check a package directory
molt check src/app.py --strict           # Emit strict-tier type facts
molt check src/app.py --output facts.json # Write facts to custom path
```

| Flag | Description |
|------|-------------|
| `--output PATH` | Output path for type facts JSON (default: `type_facts.json`). |
| `--strict` | Mark facts as trusted (strict tier). |
| `--deterministic / --no-deterministic` | Require deterministic inputs. |

#### `molt deploy`

Build and deploy to a target platform. Automatically sets the correct build target and optimization defaults.

```bash
molt deploy cloudflare app.py --dry-run  # Build locally
molt deploy cloudflare app.py            # Build and deploy with Wrangler
```

| Flag | Description |
|------|-------------|
| `--release` | Optimized release build. |
| `--build-profile {dev,release}` | Build profile (default: `release`). |
| `--output PATH` | Output path for the build artifact. |
| `--out-dir DIR` | Output directory for build artifacts. |
| `--wrangler-args ARGS` | Extra arguments passed to `wrangler deploy`. |
| `--dry-run` | Build only; do not run wrangler. |
| `--build-arg ARG` | Extra args passed to `molt build` (repeatable). |

The Cloudflare command builds a split-runtime Worker. The [Falcon release
requirement](spec/PUBLIC_CLAIM_V0_1.md#the-claim) specifies a linked model driver.

| Platform | Description |
|----------|-------------|
| `cloudflare` | Build as WASM with `--split-runtime`, deploy via wrangler. |

---

### Package Commands

#### `molt package`

Bundle a distributable `.moltpkg` package from a build artifact and manifest.

```bash
molt package output.wasm manifest.json
molt package output.wasm manifest.json --output dist/app.moltpkg
molt package output.wasm manifest.json --sign
```

#### `molt publish`

Publish a `.moltpkg` to a registry (local directory or remote HTTP).

```bash
molt publish dist/app.moltpkg
molt publish dist/app.moltpkg --registry https://registry.example.com
molt publish dist/app.moltpkg --dry-run
```

#### `molt deps`

Show dependency information for the current project.

```bash
molt deps
molt deps --include-dev
molt deps --json
```

#### `molt vendor`

Vendor pure-Python dependencies into the project.

```bash
molt vendor
molt vendor --dry-run
molt vendor --output vendor/
molt vendor --extras dev
```

---

### Toolchain Commands

#### `molt clean`

Use this command from a source checkout. In a binary installation it selects
the compiler-input tree. See the [installed command limits](../packaging/INSTALL.md#pip).

Dry-run or apply the canonical ignored artifact/cache cleanup allowlist. This
uses the same cleanup engine as `tools/artifact_cleanup.py` and
`tools/dev.py clean-artifacts`, so tracked files and stateful roots such as
`.venv/`, `.omx/`, `third_party/`, fuzz corpora, and test corpora are preserved.
With `--kill-processes`, cleanup may drain only live-proved Molt-owned build,
test, bench, backend-daemon, runtime-child, or guard-owned workers. It is never
Codex, Claude, app-server, renderer, node-repl, shell, Git, MCP/plugin, or
host-control-plane cleanup; ambiguous ownership fails closed.

```bash
molt clean                               # Dry-run ignored artifact/cache cleanup
molt clean --apply                       # Delete ignored artifacts from the canonical allowlist
molt clean --apply --kill-processes      # Drain live-proved Molt workers before deleting artifacts
molt clean --list-paths                  # Show default cleanup and excluded stateful roots
```

#### `molt cache prune`

Apply the build cache budget now: remove inactive entries older than
`MOLT_CACHE_MAX_AGE_DAYS` (default 30), then the least recently used entries
until the evictable bytes fit `MOLT_CACHE_MAX_GB` (default 30 GiB). Each
default build root (`MOLT_CACHE/build/<entry>-<identity>`, one per program,
target and profile) is one entry, last used when a build claims it. Entries in
use, durable state and protected legacy generations stay. Roots that older
builds left in `MOLT_HOME/build` are outside the budget; remove them by hand. A successful
`molt build` applies the same budget to the cache it used at most once a day,
as Go and Cargo trim their caches; `MOLT_CACHE_PRUNE=0` turns that off. The
report gives the bytes before, removed and remaining.

```bash
molt cache prune --dry-run               # Report what the budget would remove
molt cache prune                         # Apply MOLT_CACHE_MAX_GB / MOLT_CACHE_MAX_AGE_DAYS
molt cache prune --max-gb 10 --json      # A smaller budget, as JSON
molt cache prune --cache-dir PATH        # Another cache root (default: MOLT_CACHE)
```

#### `molt cache evict`

Remove one entry of the host's product store, the store of built native
runtimes, host tools and JIT runtime images (kinds `native-runtime`,
`host-tool` and `jit-runtime-image`) that every checkout of one artifact root
shares. A
build that finds a corrupt entry fails at stage `product-store` and names this
command with the entry's kind and identity. The command waits for a build of
that identity, moves the entry aside and deletes it, so no reader sees it
partial; the next build of those inputs rebuilds it. Deleting the directory by
hand gives readers no such guarantee.

```bash
molt cache evict native-runtime <identity>   # As the build failure names it
molt cache evict host-tool <identity> --json
```

#### `molt doctor`

Check that the Molt toolchain is installed and configured correctly.

```bash
molt doctor
molt doctor --strict                     # Non-zero exit on errors; DX warnings remain advisory
```

#### `molt config`

Show resolved Molt configuration for the current project.

```bash
molt config
molt config --json
molt config --file src/app.py
```

#### `molt completion`

Generate shell completions from the CLI parser’s visible commands, exact short
and long flags, and declared value choices. Nested commands and positional
words such as `install add` stay positional. Regenerate the script after
upgrading Molt.

Completion stops at forwarded arguments and `--`. It does not discover package
names or file paths, expand option abbreviations or short-flag clusters, or
complete values inside `--option=value`. Completed inline options remain
recognized: Bash restores arguments split by configured data word breaks,
including `=`, `:` and `@`, without changing other commands’ completion settings.
Bash matches the prefix before the cursor, including edits inside an existing
word. Fragments inside the current value do not receive Molt flag suggestions;
editing the option name before `=` still permits matching flags. Custom
word breaks inside option names are outside this projection.

```bash
molt completion --shell bash >> ~/.bashrc
molt completion --shell zsh >> ~/.zshrc
molt completion --shell fish > ~/.config/fish/completions/molt.fish
```

---

### Development Commands

#### `molt compare`

Build and run a Python file with both CPython and Molt, then compare output side by side.

```bash
molt compare app.py
molt compare --python 3.13 app.py
molt compare app.py -- --flag
```

Without `--python`, the oracle is selected for the effective guest target.
An explicit executable/command must report that same admitted guest minor;
mismatches fail before either workload runs. A numeric selector also selects
that guest minor unless `--build-arg --python-version=...` overrides it. Physical
requests retain an explicit patch; guest admission is 3.12–3.15. Resolution
uses the matching current interpreter, `uv python find`, the Windows `py` launcher
and versioned commands in deterministic order, verifying each candidate's identity.
The compiler frontend remains the invoking interpreter.

The oracle starts with `-B` and an owned fresh empty bytecode read namespace,
shared by interpreter discovery, identity probes and the reference payload until
process-tree closure is proven. Every metadata launch uses the core process
guard with an explicit policy. An uncertain timeout, cancellation or guard failure
aborts discovery, preserves the original guard error and receipt, and retains the
owned namespace with its path; a later child cannot authorize its cleanup. Its site and environment behavior is preserved;
it does not borrow the frontend's image cache. JSON records this launch policy in
`python_startup_policy`. The displayed CPython duration includes a cold reference
process and source imports. It is a diagnostic timing, not a canonical benchmark
or a matched-cache performance comparison. Put compare options before the file;
everything after it belongs to the script argument remainder.

#### `molt diff`

Run differential tests that compare Molt output against CPython.

```bash
molt diff
molt diff tests/differential/basic/
molt diff --python-version 3.13
```

#### `molt parity-run`

Run the entrypoint with CPython only (no Molt compilation). Useful for establishing baseline behavior.

```bash
molt parity-run app.py
molt parity-run --python 3.12 app.py
```

#### `molt profile`

Use this command from a source checkout. In a binary installation it selects
the compiler-input tree. See the [installed command limits](../packaging/INSTALL.md#pip).

Profile Molt benchmarks with detailed performance instrumentation.

```bash
molt profile
molt profile -- --filter hot_loop
```

#### `molt lint`

Use this command from a source checkout. In a binary installation it selects
the compiler-input tree. See the [installed command limits](../packaging/INSTALL.md#pip).

Run Molt-specific linting checks on the project.

```bash
molt lint
```

#### `molt extension`

Build and audit C extensions compiled against `libmolt`.

```bash
molt extension build                     # Build a C extension
molt extension build --target wasm       # Build a wasm32 static-link artifact
molt extension build --python-version 3.12  # Select the artifact's target Python
molt extension audit                     # Audit extension ABI compatibility
molt extension scan                      # Scan for C API usage
```

`molt extension build --python-version VERSION` passes the explicit target to the
shared target-Python resolver. Without it, the build uses the selected project's
`[tool.molt.extension]` version, then the default target `3.15` when
`project.requires-python` admits it (else the newest target it admits), then `3.15`.
The selected version is recorded as `target_python` in the extension manifest;
it is independent of the interpreter running the CLI.

`molt extension build --target wasm` emits a `.molt.wasm` static-link artifact
plus `extension_manifest.json` with `runtime_linkage = "static_link"`,
`artifact_kind = "wasm_relocatable_object"`, and object-closure symbol custody
for package admission and final WASM linking. Source-plan builds also include
`build.source_c_api_scan` and per-object C/API fields that distinguish
runtime-backed symbols, required NumPy/C-API source macros, package-defined
symbols, and package-generated token-paste helpers. `molt extension scan
--json` exposes the same primitive-class and `project_generated_*` boards so
preflight diagnostics match build-time admission.

`molt extension audit` can enforce public export custody before graph discovery:
use `--require-python-export numpy` for package-root owners and
`--require-callable-export scipy.ndimage.distance_transform_edt` for native
callable ABI owners. Missing entries fail immediately with the rebuild flag
needed to publish a manifest-symbol-owned artifact instead of letting stale
sidecars trigger broad import closure or fake Python call lowering.
For static-link package artifacts, combine those with
`--require-loader-kind libmolt_source`, `--require-runtime-linkage static_link`,
`--require-artifact-kind wasm_relocatable_object`, `--require-artifact-file`,
`--require-object-closure`, and `--require-checksum` to verify the sidecar
points at the exact `.molt.wasm` bytes and reachable object-closure board the
WASM linker will consume.

#### `molt verify`

Verify a package manifest and checksum.

```bash
molt verify --package dist/app.moltpkg
molt verify --manifest manifest.json --artifact output.wasm
molt verify --package dist/app.moltpkg --require-signature
```

---

## Configuration

Molt reads configuration from `pyproject.toml` under `[tool.molt]` or from a standalone `molt.toml`.

### `pyproject.toml`

```toml
[tool.molt]
# Default build target
target = "native"

# Default build profile
build-profile = "release"

# Capability profiles
capabilities = ["core", "fs", "net"]

# Deterministic builds (require lockfiles)
deterministic = true

[tool.molt.build]
# Build-specific overrides
target = "wasm"
python-version = "3.13"
release = true
type-hints = "trust"
split-runtime = true
stdlib-profile = "micro"
portable = false
# Modules imported only by a runtime name (importlib, plugin registries)
include-modules = ["myapp.plugins.csv_backend"]

[tool.molt.run]
# Run-specific overrides
trusted = true
timing = true
tier = "aot"  # or "jit"; see `molt run --tier`

[tool.molt.test]
# Test-specific overrides
suite = "diff"

[tool.molt.deploy]
# Deploy-specific overrides
build-profile = "release"

[tool.molt.publish]
# Registry configuration
registry = "https://registry.example.com"

[tool.molt.deps]
# Dependency tier classifications
tier_a = ["attrs", "click", "pydantic", "requests", "rich"]
tier_b = ["orjson", "polars"]
native_wheels = ["cbor2", "cryptography", "msgpack"]

[tool.molt.extension]
# C extension configuration
# Omit molt_c_api_version to use the selected SDK's current C-API major.
```

Target-Python custody has one resolution order: explicit `--python-version`,
then `[tool.molt.build] python-version`, then the default target `3.15` when
`project.requires-python` admits it (else the newest admitted target it admits),
then `3.15`, the only Tier 1 target. Backend cache variants,
frontend cache manifests, wrapper build manifests, runtime `sys.version_info`,
and translation-validation baselines all consume that resolved target. The selector
chooses a language major/minor line, including when a patch component is supplied.
Its reported patch and release fields come from that line's pinned CPython source
(`Include/patchlevel.h`), independently of the frontend or comparison interpreter.
`sys.version_info`, the leading version in `sys.version`, `sys.hexversion`, and
`sys.implementation` version fields share those facts. Source-release metadata is
not an assertion that every behavior of that patch has passed release qualification.

---

## Environment Variables

Every `MOLT_*` environment variable is registered in
`src/molt/environment_registry.toml`, and the reference page
[environment-variables.generated.md](environment-variables.generated.md) is
generated from it: name, kind, default, the module that reads it, and a
one-line summary, grouped by audience (user, developer, CI, internal). Guard
scopes and their `<STEM>_<SUFFIX>` families, and every retired name with its
replacement, are listed there too.

The `molt` CLI inspects the process environment on start. An unknown `MOLT_*`
name prints a warning with close matches; a retired name is an error that
names the replacement, because Molt keeps no aliases. On Windows the
inspection is case-insensitive, matching the platform; elsewhere a
lower-case spelling is reported as unread.

---

## Target Guide

Use `--target` to select the output target. Use `--backend` to select a native code generator.

### Native (default)

Produces a binary for the host platform. The default capability tier is `none`.
See the [capability guide](CAPABILITIES.md) for granting access to host resources.

```bash
molt build app.py                        # Host platform
molt build app.py --target aarch64-unknown-linux-gnu  # Cross-compile
molt build app.py --portable             # Baseline ISA for portability
```

**Cross-compilation** requires a sysroot (`--sysroot` or `MOLT_SYSROOT`) and optionally a cross-compiler (`MOLT_CROSS_CC`).

### WASM

Produces WebAssembly for a host that supplies the required imports. For a local
run, use `molt run app.py --target wasm` with the bundled Node host. For a
deployment, use the manifest and matching host assets.

```bash
molt build app.py --target wasm          # Standard WASM module
molt build app.py --target wasm --split-runtime  # Split runtime + app
molt build app.py --target wasm --platform cloudflare  # Cloudflare-optimized
molt build app.py --target wasm --linked --precompile  # Host-produced precompiled container
```

**Size optimization:**
- `--split-runtime` emits an independently optimized `app.wasm` plus one app-independent, CDN-cacheable `molt_runtime.wasm`; the shared runtime retains its canonical ABI and receives deterministic structural reachability cleanup.
- `--stdlib-profile micro` includes the core import surface, non-network scheduling, logging, collections, and tempfile/filesystem intrinsics.
- Dev builds run no post-link optimizer; `--wasm-opt-level O1` (single pass)
  or another level opts in. Release browser/edge profiles retain their `Oz` or
  `O3` shipping policy.
- `--wasm-opt-level bounded` runs reachability cleanup, instruction and block
  simplification, reordering, and memory packing once. Output may be larger
  than with `Oz`.
- Post-link optimization needs Binaryen's `wasm-opt`. An optimized build fails
  closed if the optimizer is missing, times out, or produces an invalid artifact;
  it never publishes a baseline artifact as optimized. Resolution order:
  `MOLT_WASM_OPT=<path>`, then `PATH`, then a `binaryen-*` release unpacked
  under `MOLT_TARGET_ROOT/toolchains/` (the same managed root as the WASI
  sysroot).

---

## Deployment Guide

### Cloudflare Workers

Start with a local split-runtime build. Inspect the generated `manifest.json`,
`app.wasm`, `molt_runtime.wasm` and Worker host assets in the reported output directory.

```bash
molt deploy cloudflare app.py --dry-run
```

To publish, configure Wrangler for your Cloudflare account and run
`molt deploy cloudflare app.py`. This invokes `wrangler deploy`. To select a
Wrangler environment, pass `--wrangler-args="--env production"`. The build
profile defaults to `release` for deployment.

---

## Global Flags

Every command supports these flags:

| Flag | Description |
|------|-------------|
| `--json` | Emit machine-readable JSON output. |
| `--verbose` | Emit verbose diagnostics to stderr. |
| `-h, --help` | Show help for the command. |
