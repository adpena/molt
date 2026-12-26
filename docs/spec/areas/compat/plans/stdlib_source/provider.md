# Pinned upstream CPython stdlib source provider

- **Author** Alejandro Peña
- **Date** 2026-11-21
- **Status** Approved with the integrator's November 21 decisions
- **Status 2026-12-16** HF-1166. The release inventory in
  `config/cpython_stdlib_members.json` admits 69 encoding sources each for
  3.12.16 and 3.13.18, and 70 each for 3.14.10 and 3.15.2. All four also
  admit `selectors.py` (d586105c56). These are source counts. They do not
  certify the runtime behavior of the full import closure.

Linux run `8f82ebee` at `f37ec83cbc` verified selection of the upstream
root, relative path and SHA-256 for all 282 release records. The 3.15.2
discovery comparison found 648 exact matches in 806 names. The remaining
names comprise 101 E4 provider differences, six test-only exclusions, one
intentional absence, five package-data namespaces and 45 unavailable
names under HF-1166. The latter are 39 Python files and six descendant
namespaces. The previous report labeled that category HF-855, which
tracks the asyncio rewrite.

## Current source custody

The member receipts in `config/cpython_stdlib_members.json` bind each file to
its exact release, revision, Git blob and SHA-256. On a pin update, verify the
new files against the pinned Lib tree and update the receipts. Run
`tools/gen_stdlib_members.py --write` to project the resolver inventory and
Rust admission table. The generator rejects an overlay for an admitted file.
`tools/gen_codecs.py` uses the same receipts for the default release.

The command resolves the revision directory provisioned by
`molt setup --install-stdlib-sources RELEASE` (HF-1341).
For the release that the C-API bridge serves, the same command also fetches the
pinned `Include/` headers and each admitted `Modules/` file into a directory
beside `Lib`, named by the hash of their receipts. `molt.cpython_private_header`
projects a module's private names from those headers. It refuses the headers of
another minor version, because a private entry has one shape per version.
Protocol 51 carries that release and root. Only Rust selects members. A root
requires exactly one declaration for the target release and cannot appear in
unrestricted search. After alias resolution the filesystem host uses the same
generated row for the module's search scope, relative path, digest and runtime
imports. It checks the release before provider queries and verifies the bytes
of each reached member before syntax reuse. Scan authority and frontend
source leases check subsequent reads. The Python projection serves audits.
The graph retains the physical path for custody and uses the virtual stdlib
origin for emitted code. No sources in this cohort require patches.
- **Architecture** [Closed-world stdlib](../stdlib_lowering_plan.md#closed-world-stdlib-architecture)

## Problem and outcome

The 2026-11-09 audit found 142 rewrites of CPython Python modules and 261 stubs.
The lane brief counts 148,507 lines in 950 files under `src/molt/stdlib`.
HF-972 shows the cost of a second implementation. On macOS arm64 at
`5651b5bd63`, `os_path_more.py` differed from isolated CPython 3.15.2 on native
and LLVM. A single-component join called a subclass's slice method. A component
was finalized after the next component's `__fspath__` call. The basic email
witness matched on both backends. HF-820 remains open for the standard library
as a whole. HF-945 concerns the separate `http.client.HTTPMessage` facade and
its relationship to `email.message.Message`.

An application build reaches a migrated module through its ordinary import.
The compiler reads that module's exact CPython source from uv's installed Lib,
verifies the expected bytes and compiles them as part of the program. Native
and WASM outputs run independently of the build host's Python. The installed
compiler ships the selected source catalog, provenance and patches. A missing or altered
Lib input produces a build diagnostic that names the module, exact release and
remedy. Application rebuilds reuse the existing source analysis and artifact
records.

Part 1 owns Python target admission and the 3.15 default. This design covers
compile-time source custody and the first two migrations. The existing
[asyncio design](design.md) owns Task and Future. Every
language behavior remains governed by the verified-subset contract.

## Source identity and selection

The semantic target supplies `TargetPythonVersion` and its exact
`PythonInterpreterRequest` through `target_release_request`. The existing
CPython source pins and generated release facts supply the release and upstream
Git commit. The named setup action fetches only the listed Lib files at
that revision. It checks Git blob IDs and SHA-256 before publishing the
revision directory atomically. `molt.stdlib_sources.upstream_lib` binds the
directory for discovery. A missing root names the provisioning command.
The uv interpreter is provisioned separately for execution and comparison.
A standalone distribution may patch upstream files, including `ssl.py`.
Its inventory remains an independent input to the interpreter check.

The first Tier 1 acceptance cell is 3.15.2. Each supported release uses
its own revision and the same catalog format. Builds verify selected bytes
on demand. Doctor audits the entire inventory.

The installed catalog selects upstream Python source wherever the compiler
ships no Python implementation of that module. Removing a qualified cohort
of overlay files transfers ownership on regeneration. Existing compiler-owned
bootstrap sources, runtime shims and incomplete rewrites stay visible in the
source audit. The CPython header, Lib tree and target policy distinguish Python
bodies from native and builtin interfaces and determine release availability.
Runtime qualification and source availability have independent evidence.

The resolver applies its current application import and alias precedence.
Once it selects a stdlib family, the catalog chooses one supplier for each
member. Package-location discovery, star imports and module-name reconstruction
use that same selection. Existing import-topology probes record the package and
symlink bindings. For a catalog-owned source, a missing file, path escape,
different file kind or digest mismatch invalidates the build. A name absent
from the selected release's catalog remains absent. An overlay package may
contain an upstream child, and an upstream package may retain an overlay child.
Namespace discovery uses the same selected child names as source lookup.

Source audits run under a frontend capable of parsing the requested release.
When the compiler refuses a language feature, the audit groups source members
by its syntax family and records the line. A release-built summary archive
records parser or subset deferrals by target, module and content digest.
An ordinary import still parses and admits its reached source in the request's
frontend. CPython 3.15 lazy import timing is part of the intended import contract.
An import statement with `is_lazy=1` reaches the compiler's PEP 810 refusal
until the runtime and lowering preserve that timing.


Migrate through the build operation's `_ModuleResolutionCache` and its
existing resolution and source-role methods. Preserve the graph discovery
interface and its reserved paths. The source graph receives the actual file.
The artifact uses the existing virtual `/__molt__/stdlib/` origin derived
from the catalog-relative path. Reuse that origin for object and registry
metadata, traceback names and package locations. The source store prefix
belongs to build-input validation. User modules and compiler-internal modules
keep their existing source authorities.

## Patch format and provenance

Use one versioned TOML manifest in `config/cpython_stdlib_patches/`. It keys a
file record by exact CPython release and safe `Lib`-relative path. Each record
binds the pinned upstream commit, original SHA-256, result SHA-256 and an ordered
list of replacements. A replacement carries its canonical `VerifiedSubsetRule`,
byte offset in the original file, expected original bytes and replacement bytes.
The wire representation uses lowercase hex for byte fields. The generator rejects
overlapping or repeated offsets, out-of-bounds ranges, duplicate release/path
records, and unknown rules. It compares preimages against the pinned Git file
and verifies the complete result before publishing the projection. The
compile-time reader checks the selected upstream Lib file against the same preimage.
It copies verified spans and replaces each range in ascending offset order,
then checks the result digest. A release change requires an explicit rebase
against its new original bytes.

Keep the original file's encoding and newline conventions unless the cited
rule requires changing them. A patch contains the minimal change for one
subset construct. Valid CPython semantics that Molt mishandles belong to a
compiler or runtime fix. The first two migrations have zero approved patches.
Patches and provenance retain the upstream license and the change notices
required by the [Python license](https://docs.python.org/3/license.html).

Feed unmodified files directly through `PythonSourceSnapshot`. For a patched
file, materialize verified bytes atomically at the existing source-artifact
boundary under a content-addressed key. Place the file at its original
Lib-relative path so package and source-file shape remain intact. Report and
validate the original input and patch identities when the staged output is
read. Bind the expected compiled digest to the source lease when the graph
admits the module. The snapshot and lease that actually feed the frontend must
enforce that digest through scan replay and worker reopening. Checking the path
once in the resolver would leave a race with a later read. Use the existing
file identity and publication mechanisms. A failed verification leaves the
previous valid generation intact. Interned module identity, source role and
emitted origin derive from the catalog in either case.

## Summaries and rebuilds

Preserve the cache's existing separation of namespace syntax, initializer
requests and compiled artifacts. The source snapshot supplies the exact
consumed digest. Cache admission binds that digest to the exact source release,
original digest and patch identity through the build's source closure. Keep
the existing target platform, semantic target, parser, role, producer schema
and namespace premise in the cache keys that already use them. Include the
catalog and patch manifest fingerprints in the tooling and release capture
inputs. Absolute store paths validate local custody and stay out of reusable
analysis identities and emitted artifacts. A changed pin, source, patch,
provider or topology relationship invalidates every affected consumer.

Installed summary generation uses the same catalog, source leases and record
codec as live builds. It emits metadata for each provisioned release cell from
the same source bytes that a live build could admit. Release verification
exercises each mandatory installed cell. Development and installed compilers
can populate the existing per-module caches on first use. Reuse the existing
build input-report and wrapper validation protocol on a no-change build. If
that protocol cannot attest the revision selector binding, reselect it before
reusing its prior result. Measure the selection on the warm path as part of
qualification. GraalVM Native Image packages build inputs beside their owners.
Here the compiler package carries metadata while setup owns the installed source.
[Native Image build configuration](https://www.graalvm.org/latest/reference-manual/native-image/overview/BuildConfiguration/)

## Family migrations and evidence

1. Deliver the provider with `posixpath`, its `genericpath` dependency and
   the POSIX branch of `os.path`. Import the real path module in `os` and
   publish the public alias through an existing import authority. One module
   initializer and one namespace serve both names. Review explicit
   `import os.path`, `from os.path import ...`, `from os import path` and
   `sys.modules` as separate consumers. Select the branch from the target
   platform. The candidate selects pinned `ntpath` on Windows. The published
   path family retains `_Path` until the performance condition below is met.
   Windows needs qualification on that platform. Move `os.unlink` and
   `os.rmdir` to their existing intrinsics before removing their old class
   delegates. Thin `posix` glue binds the CPython C accelerators to Rust.
2. Deliver the whole `email` package family, including private helpers and
   MIME subpackages. Delete its overlay package in the same change. Trace
   `email.message.Message` through parsers, generators, policy, MIME and
   HTTP consumers. Keep HF-820 open for remaining families and HF-945 open
   until the HTTP facade, inheritance and header paths have their own proof.
   Delete the replaced definitions and retire their generators, scanner
   projections and fakes when their last consumers leave.
3. For each slice run the appropriate source-isolation and ordinary CLI
   witnesses, independent CPython differentials and the change-selected
   gates. Record qualified cells and remaining obligations in the V1 ledger.

The November 21 capture recorded Git blob and SHA-256 receipts for three
path modules in each of the four exact releases. Before the policy and
lease changes, five macOS path differentials matched isolated CPython 3.15.2
on native and LLVM after the shared concatenation identity fix. Native
`os.path.isabs` also matched the three older target releases. A single
matched warm rebuild pair measured 12.77 s before and 7.36 s after.

The runtime cutover remains held. Across three interleaved native dev pairs
the 200,000-join workload grew from 12.51B to 58.78B median instructions.
The earlier profiles show repeated method lookup and argument binding inside
`posixpath.join`. The joined compiler candidate `d836cfddea` returned
5,900,000 and retired 65,065,416,997 instructions on the same workload. This
run explicitly selected the dev host compiler. The earlier builds used its
default profile. A matched instruction comparison remains required before
retiring the published path implementation.

The source index covers all 29 upstream Python email files per release,
including the MIME subpackage. The joined native guest matched CPython 3.15.2
on message, MIME, parser, encoding and policy behavior. Each upstream Lib
includes `email/architecture.rst`. The index records its Git blob and SHA-256,
and a requested resource is verified against its package and relative name.
Ordinary imports read Python source on demand. HF-383 tracks transport of
resource bytes in native and WASM artifacts. Full package parity, Windows and
WASM remain open.

The 70 single-byte character-map modules in `encodings` use the same source
selection as email. The 3.12 through 3.15 pins each supply the original file
and its verified digest. The native codec-table generator reads that selection
too, so retiring an overlay preserves the existing byte tables and aliases.
The codec registry may compute a module name at run time. A build can admit
that exact leaf with `--include-module encodings.cp1252` or the equivalent
project configuration. Importing the parent package grants no additional
dynamic import roots.

The runtime owns `_codecs`: `builtins/codec_registry.rs` holds the search
functions, the codec cache and the error handlers of one runtime, and
`object/text_codec.rs` holds one scanner for each codec. `str.encode`,
`bytes.decode` and every `_codecs` function use them. The module has each name
of CPython's method table for the target version. The six Windows names
(`mbcs_`, `oem_` and `code_page_` encode and decode) are open: they need the
Win32 code-page conversions. A text file resolves only the built-in error
handlers, because a registered one would run Python while the file is held.

The two public character-map callables belong to the runtime `_codecs`
module instance. Upstream Python binds those functions on its `Codec` class
with CPython's nonbinding builtin behavior. The shared Rust operations resolve
a registered error callback on the first unmappable input, retain it through
that operation and release the registry lock before calling Python.

On Windows the current `_winapi` stub raises `RuntimeError` during optional
attribute lookup, while pinned `ntpath` catches `ImportError` around its
`LCMapStringEx` import. Windows qualification must exercise that binding.

## Alternatives and failure modes

- Vendored full Lib snapshots would simplify offline compiler installation and
  cross-OS file discovery. They duplicate source storage and release packaging,
  and the owner selected uv's installed Lib. Publish compact receipts, require
  the exact install for the reached families and fail on missing files.
- Searching the host interpreter's `sys.path` is short to implement. It admits
  ambient packages, may execute module bodies and gives the host minor power
  over the target. Resolve the exact installed release independently and
  restrict source reads to catalog records beneath its Lib.
- A composed directory with symlinks for every module would preserve a
  single-root resolver. It adds a writable tree, changes file and package
  identity, and complicates Windows custody and concurrent builds. Keep
  ownership in the resolver. Only a patched file needs materialization.
- Letting source selection fall back to Molt's retired rewrite would retain
  imports on machines without the pin. It would also leave two behaviors
  under one target. The ownership check and explicit missing-source diagnostic
  keep the failure visible at build time.

The highest risks are unavailable files in the upstream source store,
escape through a symlink, a warm cache accepting stale source, target branches
that fail to fold, and removal of a measured fast path. Falsify those cases
with real filesystem fixtures, isolated CPython and compile/run receipts. The
earlier design's memory envelope still applies to any selected asyncio cells.

## Verification and acceptance

- Resolve the CPython source root for 3.15.2 using the real discovery boundary. Cover
  wrong revision or patch, missing and externally linked file, malformed
  patch, moved Lib, changed source with unchanged timestamps, and concurrent
  selection or patch publication. Fail closed before issuing a usable artifact.
  Change only the provider or source for a warmed build and verify invalidation.
- Compare `tests/differential/stdlib/os_path_*.py`, the email cases and
  the touched siblings with CPython 3.15.2 `-I` on native and LLVM. Run the
  affected WASM cell and record any unqualified platforms or older releases.
  The path witness checks reference identity, alias identity, callback order,
  bytes and exceptions. The email witness checks the actual package, private
  dependencies and public Message behavior. Compare the existing exact-path
  fast path before and after under the owning performance procedure.
- Run the same cold and no-change build workloads before and after, with
  matched toolchain, source selection and output layout. Record wall time,
  source scan and backend reuse, and peak process-tree memory. Warm behavior
  must stay within the prior measured variation. The current probe provides
  no estimate for that comparison.
- Use the existing generator checks for one owner, complete package closure
  and license/provenance consistency. Run the change-selected consumer gate
  and plain-environment landing precheck before landing each implementation
  slice. Document source availability, tests and release qualification
  separately.

## Binding skeleton

The structural invariants are part of the review contract. The signatures
below follow the brief's skeleton-coding approach. [Skeleton Coding](https://arxiv.org/abs/2610.38214)

1. **Exact release**. An admitted source selection carries one exact CPython
   release and the bound upstream Lib root. Target and source release agree for a
   migrated family.
2. **Single owner**. A module ID has one source owner per release. The
   generator derives upstream ownership from the complete pinned source index
   and sealed overlay inventory, and rejects missing pinned source receipts.
3. **Verified bytes**. The original digest refers to the captured CPython Git
   file. The compiled digest describes the actual bytes consumed, including
   any exact patch chain. Inputs stay bound through publication.
4. **Stable build identities**. Package identity, logical origin and
   reusable cache identity depend on the declared provider and source
   provenance. Filesystem paths attest local source custody.
5. **Contained lookup**. Package resolution uses an admitted root and verified
   relative paths. The compiler imports no selected module into its host process.

```python
# Existing TargetPythonVersion, PythonSourceSnapshot, PythonImportTopology and
# generated VerifiedSubsetRule are reused. The catalog generates the closed
# StdlibModuleId and StdlibSourceKind types.
SourceDigest = NewType("SourceDigest", str)
PatchDigest = NewType("PatchDigest", str)


@dataclass(frozen=True, slots=True)
class UpstreamLib:
    release: TargetPythonVersion
    root: Path


@dataclass(frozen=True, slots=True)
class SourceRecord:
    module: StdlibModuleId
    kind: StdlibSourceKind
    relative: PurePosixPath
    upstream_digest: SourceDigest
    compiled_digest: SourceDigest
    patch_digest: PatchDigest | None


@dataclass(frozen=True, slots=True)
class Replacement:
    rule: VerifiedSubsetRule
    offset: int
    expected: bytes
    replacement: bytes


@dataclass(frozen=True, slots=True)
class SubsetPatch:
    upstream: SourceRecord
    replacements: tuple[Replacement, ...]


@dataclass(frozen=True, slots=True)
class StdlibSourceSelection:
    target: TargetPythonVersion
    lib: UpstreamLib
    overlay: Path


def upstream_lib(checkout: Path, release: str) -> Path:
    """Bind a revision-addressed CPython Lib under I1 and I5.

    Requires: release is resolved through the admitted release facts.
    Ensures: the exact revision resolves to a contained Lib directory.
    Raises: RuntimeError on missing or unsafe installation.
    """
    ...


def select_stdlib_source(
    target: TargetPythonVersion, compiler_root: Path
) -> StdlibSourceSelection:
    """Bind compiler source ownership and physical source roots under I1–I2.

    Requires: compiler_root is the selected compiler source authority.
    Ensures: one source selection for this operation, with its exact release.
    Raises: StdlibSourceError naming the unavailable release or catalog input.
    """
    ...


def module_source(
    selection: StdlibSourceSelection,
    module: StdlibModuleId,
    topology: PythonImportTopology,
) -> Path:
    """Return the verified source path for a catalog module under I2–I5.

    Requires: normal import resolution selected stdlib custody.
    Ensures: the contained source or the verified patched artifact feeds the
    existing snapshot and has the catalog's package shape and logical origin.
    Raises: StdlibSourceError for missing, unsafe, mismatched or unavailable input.
    """
    ...


def apply_subset_patch(source: PythonSourceSnapshot, patch: SubsetPatch) -> bytes:
    """Return CPython bytes with ordered exact replacements under I3.

    Requires: patch matches one release, source path and admitted subset rule.
    Ensures: preimage, each range and the whole result match the recorded bytes.
    Raises: StdlibSourceError before publication on any mismatch.
    """
    ...
```

The skeleton uses typed identities for module, source role, release, rule and
digest. Paths and arbitrary import spellings are open data at filesystem and
resolver boundaries. Source text, OS command arguments and diagnostics are
open data. JSON and TOML keys stay at serialization boundaries.

## GoldfishContext

| Boundary | Owners and consumers to reconcile |
| --- | --- |
| Release, interpreter and source provisioning | `config/cpython_regrtest_sources.toml`, `config/cpython_stdlib_snapshot.json`, `src/molt/_python_release_generated.py`, `src/molt/{target_python,python_interpreter,python_environment_identity,stdlib_sources,uv_environment}.py`, `docs/design/one_environment.md`, `tests/test_uv_environment.py`, `tests/test_target_python_oracle.py`, `tests/tools/test_uv_project_env.py`. Review `UV`, `UV_PYTHON_INSTALL_DIR`, the default uv data directory inputs and executable search in the existing environment and wrapper fingerprints. The design adds zero new environment variables. |
| Catalog, patch records and projections | Full source receipts in `config/cpython_stdlib_snapshot.json`, `config/cpython_stdlib_patches/manifest.toml` and `src/molt/stdlib_source.py`. Extend `tools/gen_stdlib_module_union.py` and its `tools/generator_manifest.toml` entry to generate the installed catalog. Reconcile `config/verified_subset.toml`, `src/molt/verified_subset.py`, `tools/stdlib_module_union.py`, `tools/gen_stdlib_members.py`, `tools/check_stdlib_intrinsics.py`, `tools/check_stdlib_intrinsic_surface.py`, `tools/stdlib_full_coverage_manifest.py`, `src/molt/stdlib_intrinsic_policy.py`, and the generated coverage audit. Update the real source and snapshot fixtures in `tests/tools/test_gen_stdlib_module_union_memory_guard.py`, `tests/test_generator_manifest.py`, `tests/test_check_stdlib_intrinsics.py` and `tests/test_stdlib_stubs.py`. |
| Import and metadata | `src/molt/cli/{build_inputs,models,module_resolution,python_import_topology,module_graph,module_stdlib_policy,module_import_scanner,frontend_pipeline,backend_ir,wrapper_build}.py`, `src/molt/logical_source_paths.py`. Include the wrapper and direct builds, installed and repository compilers, package location and star-import completion. `static_module_cells.py` and `src/molt/compiler_analysis/python_binding_flow.py` are read-only consumers. Reconcile existing resolution, source-root, namespace, graph, snapshot and logical-origin fixtures in `tests/cli/`. |
| Capture, cache and bundle | `src/molt/cli/{module_source,module_graph_cache,module_cache,cache_keys,cache_fingerprints,backend_cache_setup,python_source_closure}.py`, `src/molt/{input_report,artifact_publication}.py`, `src/molt/cli/python_source_closure.toml` and its generated closure projections, `pyproject.toml`, `tools/release/{compiler_payload,execution_root,verify_consumer}.py`. Check every installed-bundle and capture list, wrapper-cache fingerprint role, source record decoder and fake. Extend `tests/cli/test_{cli_cache_fingerprint,cli_module_frontend_shared_cache,frontend_source_snapshot_authority,installed_compiler}.py` and owning release consumer fixtures. |
| Path family | `src/molt/stdlib/{os,posix,posixpath,genericpath,ntpath,nt,_winapi}.py`, the existing runtime path parser and text/bytes concatenation authorities, capability and intrinsic manifests and generated ABI/name projections when their declared interfaces change. Read `pathlib`, `linecache` and `glob` as siblings of path intrinsics before retirement. Cover the published stdlib surface matrix and every `os_path_*.py` witness. |
| Email family | `src/molt/stdlib/email/` including MIME and private children, `src/molt/stdlib/http/client.py` and `src/molt/stdlib/urllib/response.py` as consumers. Review the `email_*.py` and `cpython312plus_api_gap_*email*.py` differentials and the HTTP handle/Message witnesses. |
| Proof and public contract | `tools/proof_plan.toml`, `tools/gen_proof_plan.py`, its generated workflow and JSON, `tools/gen_diff_lanes.py`, `tests/differential/stdlib/TESTS.txt`, `tests/molt_diff.py`, `tools/consumer_gate.py`, and `tools/molt_dev.py`. Update only the owning selectors for changed authorities. Reconcile `README.md`, `docs/getting-started.md`, `docs/agent/V1_HANDOFF_FINDINGS.md` and the existing coverage and lowering docs as each implementation cell qualifies. |

The integrator approved the exact Tier 2 source rows and Windows `ntpath`
ownership on November 21. The review directed the empty-operand identity fix
to the shared string and bytes concatenation authority. Retire the old join
fast path after a matching or improved A/B measurement.

### Release membership

For pin r, the SDK exclusions are the union of pinned stdlib root names minus the roots for r. A surviving package can publish a child without a separate file, as collections publishes abc. Compute that difference once during generation. A missing SDK candidate removes only the SDK root, preserving project search and explicit aliases. Testing overlay file existence alone admits deleted packages.
The [CPython path finder](https://github.com/python/cpython/blob/main/Lib/importlib/_bootstrap_external.py) (PSF-2.0) and [import execution study](https://arxiv.org/abs/2609.14791) informed the distinction between availability and execution. The [PLDI saturation talk](https://www.youtube.com/watch?v=cJ7ldLgQJ0E) on GraalVM (GPL-2.0 with Classpath exception) motivates bounding the domain. No code was copied.

The UTF entry points share the typed encoder and count source code points. UTF-7 emits six-bit groups from UTF-16 units, leaving 0, 2 or 4 bits after each unit. A trailing direct byte decides shift termination. Fixed codecs bypass alias search and a second validation encode.
[CPython Unicode API](https://github.com/python/cpython/blob/main/Include/unicodeobject.h) and [multibyte codec](https://github.com/python/cpython/blob/main/Modules/cjkcodecs/multibytecodec.c) (PSF-2.0) define byte order and shared type identity. [SIMD transcoding](https://arxiv.org/abs/2109.10433) and [Meneide’s talk](https://www.youtube.com/watch?v=RnVWON7JmQ0) inform the unit boundary. We retained the existing string storage and avoided a UTF-16 staging buffer. No performance claim.

A pinned ordinary child is admissible only if normal resolution selected its SDK parent. Registry aliases use the same generated release difference after selecting the provider role. A user-owned body may share the spelling of a removed module. Runtime imports declared by an admitted source must point to other verified members of the same release.
