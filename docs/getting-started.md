# Getting Started

Start from a source checkout and compile a small program. Molt is under active
development; consult [current status](spec/STATUS.md) for compatibility limits.

## Prerequisites

- A [supported CPython compiler host](../packaging/INSTALL.md#requirements)
  (the repository pins its development host's exact CPython patch in `.python-version`)
- Rust via `rustup`, using the version pinned in `rust-toolchain.toml`
- `uv`
- A native C compiler and linker: a platform toolchain on macOS/Linux, or MSVC
  Build Tools with the Windows SDK on Windows. Run Windows builds from a shell
  with that toolchain available.
- On persistent Linux filesystems, udev with the filesystem's real, unique
  `/dev/disk/by-uuid` block-device mapping visible to the process. WSL and
  containers must expose this provider for developer tooling to establish
  [durable file custody](design/durable_file_identity.md). A missing or
  ambiguous mapping refuses with a diagnostic naming the prerequisite.

Platform details and pitfalls live in:

- [README.md](../README.md)
- [DEVELOPER_GUIDE.md](DEVELOPER_GUIDE.md)
- [OPERATIONS.md](OPERATIONS.md)

## Install

### Release packages

Installer and package-manager definitions live in
[packaging](../packaging/README.md). Templates in this repository do not by
themselves establish that a release is available or accepted for your target.
Follow the [binary installation guide](../packaging/INSTALL.md) for explicit
private-dependency setup. `molt doctor --json` reports the active source,
interpreter and competing PATH installations; it does not remove or repair them.
On macOS, its [first-execution check](OPERATIONS.md#macos-first-execution-delays)
reports timing and read-only Developer Tools information without changing settings.

### Local repo workflow

Clone the compiler with `git clone https://github.com/adpena/molt.git`.
Run `cd molt` to enter the checkout, then create its development environment:

```bash
uv sync --locked --group dev
```

This creates the source bootstrap environment. Run it without a
`UV_PROJECT_ENVIRONMENT` that selects a managed image. Managed development and
proof commands select immutable generations, with the project's default `dev`
and `bench` groups; see [checkout provisioning](ops/INTEGRATION.md#checkout-provisioning)
for selection, explicit external environments and updates.

The checkout also pins a python-build-standalone build and archive hashes
alongside the CPython source hashes in `config/cpython_stdlib_members.json`.
`molt doctor` checks the managed interpreter's `BUILD` marker and the pinned
standard library files. When the `pinned_python` check fails, stop other users
of that managed interpreter before running the explicit repair.

```bash
uv run --locked molt setup --install-pinned-python
uv run --locked molt doctor --json
```

Setup uses only the pinned archive catalog and verifies the result. It can
replace the shared uv installation for that patch release. It leaves PATH and
other releases alone. Setup without the flag only reports readiness.

The Linux x86-64 completion probe also uses Ubuntu's Fish and Zsh packages.
From a source checkout, the farm operator can inspect the named WSL guest
and explicitly install its pinned packages when the worker slots are idle.

```bash
uv run --locked molt doctor --completion-shells molt-gate
uv run --locked molt setup --install-completion-shells molt-gate
```

Setup checks the Ubuntu 24.04 amd64 package plan and downloaded versions
before installation. It refuses upgrades, removals and extra packages.

The compiler reads Python source from the exact upstream CPython revision
for its target. Install each target you use explicitly. For example, run
the following for the development and primary target releases.

```bash
uv run --locked molt setup --install-stdlib-sources 3.12.16
uv run --locked molt setup --install-stdlib-sources 3.15.2
```

Setup downloads only the listed files of the pinned revision: the Python
library and, for 3.12.16 and 3.15.2, the C headers and the admitted C modules.
Molt compiles no C module for a 3.12 target yet.
For 3.12.16 and 3.15.2 it also downloads CPython's parser and tokenizer C
text and five of its syntax tests: 13 and 24 files. They are reference for
the work on one syntax authority (HF-1416). Nothing in Molt reads them yet.
No build reads them, and they stay in their own directories.
It checks their Git blob IDs and SHA-256 digests before publication. The source
store is shared by checkouts under the same toolchain root. Doctor audits
each installed revision. Builds make no source downloads.

## Verify The Toolchain

```bash
uv run --locked molt doctor --json --strict
```

Resolve any reported toolchain errors before building. Exit code `0` means the
doctor checks passed; it does not prove program semantics or target parity.
The checked-in `.python-version` selects the development interpreter through uv;
no separately created Python environment is required for this bootstrap.

For an inventoried farm host, the same workflow is automated by
`python -B tools/trunk_loop.py provision --host NAME --commit COMMIT` from a
provisioned controller; `COMMIT` must be published on origin.
The implementation in `tools/trunk_loop.py::provision_script` owns the automated
sequence: check system prerequisites (git, curl and a C compiler), install the
pinned uv into its own versioned directory under the host's custody root and
rustup, both through their official installers, clone or fetch, check out
`COMMIT`, admit `rust-toolchain.toml`, synchronize the locked development
dependencies, then run the strict doctor command above. It never runs or
replaces the user's own uv, does not upgrade existing system tools, and never
discards local changes: Git refuses a checkout that would overwrite them.
Missing C tools are reported with installation guidance; system installation
remains an operator step, except on a WSL gate guest whose inventory record
approves `install_system_packages`. See [farm provisioning](design/trunk_loop.md#provision-before-testing)
for physical disk admission, Linux filesystem UUID prerequisites and the WSL
settings boundary.
The scheduler selects a Linux worker from the gate requirements and
live capacity. See the
[remote landing contract](design/trunk_loop.md#remote-landing-gates).
The Mac continues to own the queue, merge and push.

For the LLVM backend, follow the [pinned SDK contract](spec/areas/tooling/0001-toolchains.md#canonical-llvm-sdk-readiness);
default admission requires its managed installation and reports the bootstrap
command when that installation is absent.

## Build And Run Hello World

`uv sync` installs `molt` into the project environment; it does not add it to
your current shell's PATH. `uv run` selects that environment. `molt` is the
native launcher (`runtime/molt-launcher`), which `uv sync` builds with the
checkout's Rust toolchain and rebuilds when its sources change. Build and run in
one step:

```bash
uv run molt run examples/hello.py
```

The example prints `42`. The first build may compile the compiler backend and runtime. To produce an
optimized binary at an explicit path and run it directly on macOS/Linux:

```bash
uv run molt build examples/hello.py --release --output hello
./hello
```

On Windows (PowerShell):

```powershell
uv run molt build examples/hello.py --release --output hello.exe
.\hello.exe
```

Explicit `--output` paths above are relative to the project root. Without it,
use the output path reported by the build; do not assume a binary beside the
source file. Standalone means no host Python interpreter is required, not that
every binary is statically linked or independent of platform libraries.

File builds search the script directory first; `molt build --module pkg` starts
from the invocation directory. `molt build -P` (or nonempty `PYTHONSAFEPATH`)
omits that implicit search root; explicit `--lib-path` roots still apply.
See the [import contract](spec/areas/compat/contracts/import_system_contract.md#3-import-resolution)
for target-platform symlink rules and source ownership.

## Build And Run Profiles

`molt run` defaults to **`dev`** for iteration; `molt build` defaults to the
optimized **`release`** profile. A release-profile build is not release
acceptance or certification.

- The default is documented at both `molt run --help` and `molt build --help`.
- The verb does **not** lock the profile. Both verbs accept either profile, so
  you can always override with one additive flag:

```bash
uv run molt run examples/hello.py --release
uv run molt build examples/hello.py --profile dev
```

`--release` is shorthand for `--profile release`.

Dev builds optimize the hot runtime crates used by generated programs while
retaining debug assertions and overflow checks. Compiler iteration settings are
separate; [profile inheritance](agent/RUNTIME_ARTIFACT_CODEGEN_AUTHORITY_20260727.md#build-storage-and-profile-inheritance)
owns the effective policy.

Source-checkout WASM runtime builds default to nonincremental compilation for
both `dev` and `release`. Explicit iteration controls can select stable family
state; actual incrementality follows the captured Cargo plan. Explicit Cargo
targets and pinned sessions retain precedence, while generated session labels
do not isolate build state. See [build-time controls](OPERATIONS.md#build-time)
for opt-ins and proof/reproducibility constraints.

## Run From Memory (JIT Tier)

In a source checkout on macOS arm64, `molt run --tier jit` builds a JIT image
(`<name>_molt.jit`). The runner compiles called application functions and
specialized clones into memory. It uses the same compiled runtime and
standard library as a development AOT build.

```bash
uv run molt run examples/hello.py --tier jit
```

The first build prepares the runner and links the shared images. Later builds
reuse matching generations. Each start loads those images. A local body
compiles on first call and can reuse cached machine code across starts.
`aot` is the default. [Startup costs](cli-reference.md#molt-run)

The JIT
tier never falls back to an AOT build: a construct it cannot run, such as a
cross target, the LLVM backend, an installed (non-checkout) Molt or a host
other than aarch64 macOS, fails before the build starts with a message that
names it. Linux is unverified and Windows is unsupported; see
[design/dev_jit_tier.md](design/dev_jit_tier.md).

## Compare Against CPython

```bash
uv run molt compare examples/hello.py
```

This compares one program, not the whole verified subset. The compiler frontend
baseline is CPython 3.12+, including 3.15. Its interpreter and target semantics
are separate: `molt build --python-version` selects an admitted target policy
(default `3.15`, the only Tier 1 Python; explicit `3.12`, `3.13` and `3.14`
remain tested Tier 2). Complete 3.15 semantic qualification is tracked in
[V1-35](agent/V1_HANDOFF_FINDINGS.md); see
[the v0.1 claim](spec/PUBLIC_CLAIM_V0_1.md). Select the source
frontend with uv in the same command:

```bash
uv run molt build examples/hello.py                          # target 3.15
uv run --python 3.14 molt build examples/hello.py --python-version 3.14
```

The target comes from the explicit option, then `[tool.molt.build]`, then the
default target (3.15) when `project.requires-python` admits it, else the newest
admitted target it admits, then 3.15. Changing the host interpreter alone does not change that
policy. A frontend older than the target compiles every source it can parse:
CPython's grammar grows by addition, so such a source means the same under the
target. Source that uses newer syntax needs a frontend at least as new as the
target, and the build error names the command.
`molt compare` requests the pinned CPython release by default. If you supply an
interpreter path, its major and minor must match the selected target. Record
the exact interpreter version when sharing a comparison.
The compiler build continues under the invoking frontend. Numeric `--python`
selections retain their explicit target shorthand; interpreter paths do not
silently select a different guest target.
The oracle uses a fresh empty bytecode read namespace with writes disabled;
ordinary site and environment behavior is retained. Its reported startup timing
is diagnostic and does not compare matched warm image caches or qualify release
performance. See the [compare contract](cli-reference.md#molt-compare).
Differential tooling selects its own frontend. `python tests/molt_diff.py
--python-version 3.14 <test.py>` runs the oracle and the compiler on the target's
pinned CPython release (a dotted patch such as `3.14.9` is exact). The harness
interpreter compiles when it is that release; otherwise the harness compiles
under a managed image of the release, published once per checkout. A missing
release stops the run before any test and names its `uv python install`
command; every target cell needs each target minor's pinned release
(`src/molt/_python_release_generated.py`) installed with `uv python install`
([design](design/target_frontend_selection.md)).
Compiled programs require no host or fallback Python. See
[compatibility](spec/areas/compat/README.md) for version- and target-scoped proof.

## Benchmark A Script

```bash
uv run molt bench --script examples/hello.py
```

## Alternate Entry Point

The module entry point is the process the installed `molt` launcher runs
(`python -P -m molt.cli`):

```bash
uv run python -m molt.cli run examples/hello.py
```

## Common Pitfalls

Reassigning a class's `__bases__` raises `TypeError` in a compiled program.
Declare the intended base in the class definition so the compiler can determine
its layout and method resolution order. See the [dynamic execution contract](spec/areas/compat/contracts/dynamic_execution_policy_contract.md).

- For a Python/toolchain failure, retain the exact version, platform, command,
  and diagnostic; do not assume a failure on one version applies to all builds.
- WASM linked builds need the [WASM toolchain](spec/areas/tooling/0001-toolchains.md).
  `molt run --target wasm` uses the bundled linked-module runner on Node.js,
  not Wasmtime. A native build does not verify the WASM cell.
- After changing `uv.lock` or dependency groups, run any command through
  `tools/venv_exec.py`: it syncs the shared environment of the new lock once,
  for every worktree ([checkout provisioning](ops/INTEGRATION.md#checkout-provisioning)).

## Where To Go Next

- Current state: [spec/STATUS.md](spec/STATUS.md)
- Roadmap: [../ROADMAP.md](../ROADMAP.md)
- Benchmarking: [BENCHMARKING.md](BENCHMARKING.md)
- Developer guide: [DEVELOPER_GUIDE.md](DEVELOPER_GUIDE.md)
