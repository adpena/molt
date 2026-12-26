# Cargo input authority

Git-admitted source identities and file coverage (HF-590), crate-declared
inputs and observed environment dependencies (HF-300, HF-302, HF-371) are
implemented. Host-tool publication also binds local Cargo units to their
admitted source generation (HF-1046). The complete consumed-file record
remains open.

## Problem

Molt builds four artifacts with Cargo: the native runtime staticlib, the WASM
runtime pair, the WASM CPython-ABI staticlib and the backend compiler (the proof
supervisor is a fifth). The standalone browser SIMD producer
(`tools/build_browser_simd.py`) also reuses the Cargo transcript boundary, but
publishes a static asset without a compiler/runtime generation receipt. Its
ordinary Cargo Fresh behavior cannot establish consumed-byte attestation either;
include it when applying the complete file-input policy to source-built assets.
To decide whether a stored compiler/runtime build is current,
Molt selects crate roots from Cargo manifests and reads crate-declared
build inputs through `molt.cargo_workspace.crate_build_inputs`. The proof
supervisor and compiler closures share that reader.
`molt.source_admission` alone determines their file membership: Git-admitted
files below directory roots and explicitly declared file inputs. The older
recursive walks were wrong in both directions:

- **It missed inputs.** The native runtime identity omitted `include/molt/molt.h` and the
  23 `include/molt/shared` headers that build scripts compile the C API shims
  against, `runtime/wasm_table_layout.inc`, and four sibling-crate files that
  `molt-runtime/src/builtins/mod.rs` compiles through `#[path]` in lanes whose
  feature closure leaves those crates out. These files now belong to the
  canonical source roots, so their changes invalidate that identity.
- **It counted products.** Tools write products inside crate roots. Ignored
  products, caches, crash stages and persistent publication locks no longer
  enter source identities. Lock files remain in place for inode-based flock
  custody; unlinking them would allow competing holders on different inodes.
- **Its environment is a fixed allowlist.** It misses variables that change the
  bytes Cargo builds: `COMPILER_PATH` and `GCC_EXEC_PREFIX` (declared by the
  `cc` crate in every native lane), and, by the review, `LIBSQLITE3_FLAGS`,
  `SQLITE_MAX_*`, `LZMA_API_STATIC`, `ISLE_SOURCE_DIR` and objc2's
  `UNSAFE_OBJC2_ALLOW_CLASS_OVERRIDE` (HF-302).

## Prior art

- **Cargo** fingerprints each unit from rustc's dep-info (files and
  `# env-dep:` variables) and the build script's `rerun-if-changed` and
  `rerun-if-env-changed` lines, compared by mtime. A build script that prints
  neither reruns when any file of its package changes. A directory named by
  `rerun-if-changed` is watched recursively, its own mtimes included.
  ([fingerprint](https://doc.rust-lang.org/stable/nightly-rustc/cargo/compiler/fingerprint/index.html),
  [build scripts](https://doc.rust-lang.org/cargo/reference/build-scripts.html#rerun-if-changed))
- **Ninja** reads the depfile the compiler wrote during the previous build into
  its deps log and decides by stat alone.
- **rustc** incremental verification (`-Zincremental-verify-ich`) recomputes a
  reused result and fails on a mismatch.
  Its [red-green query algorithm](https://rustc-dev-guide.rust-lang.org/queries/incremental-compilation-in-detail.html#improving-accuracy-the-red-green-algorithm)
  separates an input change from an observable result change, preserving
  downstream results when recomputation gives the same fingerprint.

[Observed inputs and content identity](observed_inputs.md) owns the content
identity, observed-input, two-level key and reuse rules. This document owns what
a Cargo build reads and how its receipts carry it.

## Design

### What a build read (`molt.cli.cargo_build_reads`)

The authority is the build's own per-unit outputs, which Cargo reports in its
JSON messages:

1. For each local `compiler-artifact` unit, the rustc dep-info beside its
   outputs (`<crate>.d` or `<crate>-<metadata>.d`): its files and its
   `# env-dep:` variables.
   Cargo 1.100.0 gives every unit its own directory,
   `<build-dir>/[<triple>/]<profile>/build/<package>/<unit hash>/`, with rustc
   outputs and dep-info in `out/` and the build-script run in `run/`. Cargo
   reports every output it does not uplift in such an `out/`. For a root
   artifact reported only uplifted, the reader searches the `out/` of every unit
   of that package under the build roots this build's other units name, and binds a candidate's populated
   rustc output rules to the primary outputs in Cargo's
   [`compiler-artifact` message](https://doc.rust-lang.org/cargo/reference/external-tools.html#compiler-artifact).
   Several feature or profile units can share `OUT_DIR`; its recorded value
   narrows candidates when present. Actual output identity establishes the
   binding, including units that do not read `OUT_DIR`. Unhashed and hashed
   records share this candidate pool and the same output/ambiguity checks;
   an unhashed name alone does not establish identity. The combined WASM
   producer reports final archives/modules under the target root while its
   unhashed per-unit dep-info lives in the resource-selected build directory.
2. For each `build-script-executed` message, the script's captured stdout
   (`run/stdout` in the unit that owns its `out_dir`): the `rerun-if-changed` paths (relative to the package root)
   and the `rerun-if-env-changed` names. A script that declares neither counts
   its whole package, including an obligation to cover future additions there.
3. Registry and git units currently contribute their variables; Cargo.lock
   identifies the requested source archives, not the bytes of a mutable unpacked
   source tree. Complete file attestation must bind those consumed bytes too.

The build-directory layout is not a stable Cargo interface
([build cache](https://doc.rust-lang.org/cargo/reference/build-cache.html)).
JSON messages carry every output path, but not a build script's stdout or the
unit behind an uplifted root artifact. `_unit_directory` and
`_build_script_stdout` hold that whole dependency, a build in another layout
fails closed, and a real-Cargo test (`tests/cli/test_cargo_build_reads.py`)
fails when a toolchain moves it.

The uplifted dep-info beside a final artifact is not enough: Cargo's
`output_depinfo` recurses only through local dependencies, so a local package
that only registry crates reach (`vendor/rust/zlib-rs`) is missing, and it holds
no variables.

Paths under the build's target and build directories are outputs of build
scripts; paths under a toolchain root the plan identity covers are left to it.
Any other path outside the workspace means the build read another workspace's
sources (the wrong-source execution V1-01 reproduced with shared Cargo
intermediates), and it is refused. The dep-info grammar is Cargo's: only spaces
are escaped, and a token that ends in a backslash joins the next one.
[Cargo's parser](https://doc.rust-lang.org/stable/nightly-rustc/src/cargo/compiler/fingerprint/dep_info.rs.html#386-460)
decodes backslash, newline and carriage-return escapes in both environment
names and values; malformed escapes and dangling dependency joins refuse
publication. Candidate selection uses the same decoder. File URI authorities
remain part of UNC package roots. Build-script lines use Cargo's whitespace
trimming before directive recognition.

### Declared build inputs

A crate declares the files outside its root that its build script,
`include_str!` or `#[path]` modules read, in `[package.metadata.molt]
build-inputs`, relative to the crate as `cargo:rerun-if-changed` paths are.
The closure walker adds them for every crate it reaches, so the fact lives
beside the code that reads it and every product that builds the crate keys it.
Before this, the extras were hand-listed per product, and the JIT runner's key
missed `src/molt/backend_environment.json`, which `molt-ir`'s build embeds
(HF-371 review). A declared input that does not exist, or that escapes the
source root, is refused. Only the workspace's `Cargo.toml` and `Cargo.lock`
stay caller inputs.

### The coverage guard

Native runtime, backend compiler and JIT runner publication refuse a build with
a file or watched directory outside their identity roots
(`cargo_build_reads.uncovered_build_inputs`); the refusal names the paths and
the declaration that would cover them. Covering only a directory's present files is
insufficient: adding its first header could otherwise leave the identity
unchanged. The parser is itself part of the runtime tooling identity.

Directory containment (`paths_outside`) normalizes declared roots at the existing
`realpath` boundary, then build one operation-local immutable hash index.
It checks each directory and ancestor against that index, using
the host's `Path` equality and hashing for drive/case semantics. It preserves
exact-root, descendant and watched-directory coverage, rejects sibling prefixes,
and adds no filesystem observation, process spawn or persistent cache. Every
Cargo publication consumer uses this same coverage owner. File coverage now
materializes the Git-admitted file union and checks exact membership (HF-590).
That enumeration adds one Git query across all directory roots of the check;
explicit ignored file reads can no longer pass through ancestor containment.

For N observed inputs, R roots and maximum path depth D, the index stores R root
entries and queries perform at most N(D+1) hash-membership probes, instead of
N times R path-containment checks. Normalization and initial root hashing still
scale with root path bytes. Each query constructs and hashes at most D ancestor
paths, so its copying/hashing cost includes their component and byte lengths;
the probe count is not a linear-time claim for arbitrary path lengths. A fixed
1,000-input/256-root fixture with half its paths
uncovered took median 2.336 seconds before and 25.654 milliseconds after over
three uninstrumented observations per revision on macOS arm64/CPython 3.12.15.
Traced peak memory rose from 179,108 to 194,528 bytes in separate observations.
These are helper costs, not a full-build speedup or platform qualification.
Independent operation-count controls reject the former root scan in both read
admission and publication without timing thresholds. The original Cargo
transcript, watched-directory, publication refusal and source-stability oracles
remain in force; this changes membership lookup, not what the build must prove.

The existing native build owner has these transitions:

```text
planned -> Cargo completed -> input coverage established -> published -> admitted
                    |                   |                     |
                    +-------------------+---------------------+-> failure
```

Coverage failure cannot reach generation publication. Publication retains its
existing input-stability fence and atomic generation owner. Adoption validates
the current source/tooling identity; there is no second cache registry or new
guest check. The guard runs only after Cargo and reads bounded dep-info and
build-script outputs under the existing stable direct-file reader. Populated
rules must agree on their source reads. Directory declarations also enumerate
their current files.

For uplifted outputs, owned open handles establish same-file identity without
hashing. Copied outputs first require equal size, then the existing streamed
SHA-256 identity; Cargo's final output stays open throughout selection, and its
digest is computed at most once per selection. Every primary Cargo filename must
have a populated rustc output rule of its role with matching identity. An absent
linked-output rule cannot bind through matching metadata alone. External debug
and DLL import/export files follow
[Cargo's auxiliary/debug classifications](https://doc.rust-lang.org/stable/nightly-rustc/src/cargo/compiler/build_context/target_info.rs.html#428-553);
dep-info itself cannot bind a unit. Binary targets use Cargo's explicit
`executable` field, so dotted executable names keep their primary role. These
reads use the shared POSIX change-time fences and Windows write/delete exclusion.
Missing retired candidate outputs do not
match; unreadable, indirect or changing evidence refuses publication.

First match every primary output by same-file identity. An older unit whose
separate files happen to contain the same bytes cannot compete with that direct
binding. Compare copied outputs by content when no candidate owns the complete
set by identity. If several candidates qualify at the same level, their
normalized source path sets and exact environment facts must agree. The sorted
dep-info pathname then selects deterministic evidence for that single read
closure. A lone `OUT_DIR` match still needs positive output identity.

The cold copied-output cost is one final-artifact hash plus one hash for each
same-size candidate output, with bounded streaming buffers and no persistent
artifact digest cache. Different-size candidates cost metadata reads only. Direct
per-unit paths and same-file outputs need no content hash. This runs during Cargo
materialization; adoption of an already published generation and emitted guest
programs acquire no additional work. Its cost scales with inspected records,
compared artifact bytes and watched directory contents.

The file coverage guard covers native runtime publication; it does not
establish actual used bytes or release acceptance. Environment observation is a
separate part of the same reader, used by every source Cargo artifact owner.
The canonical tree identity includes directory names from its existing traversal,
so even an empty subdirectory addition invalidates the recorded source tree.
This adds directory labels to the index, with no extra traversal or file hash.
Cross-platform and native stdlib-lane execution qualification remains separate;
current bounded checks and remaining target cells belong to the V1 findings ledger.

### Observed environment inputs

`CargoEnvironmentInputs` owns the immutable observation. It records the host's
`NameRule`, a positive local-unit count and sorted unique variable names with
SHA-256 value digests; absence is `null`, distinct from the digest of an empty
value. Values never enter the receipt in plaintext. Windows names use the shared
nonexpanding fold; POSIX names remain exact. The invocation owner passes the
frozen effective `ProcessEnvironment`, after Cargo configuration and execution
policy, to both Cargo and the reader. No ambient environment default is allowed.

The reader requires Cargo's complete successful JSON transcript, including its
terminal `build-finished` message. Cargo JSON, dep-info and script readers use
LF/CRLF boundaries, preserving literal Unicode separators inside data.
Malformed JSON candidates, duplicate terminal
messages and records after completion refuse before publication; tool text is
not mistaken for protocol data. The execution boundary retains full stdout,
separately from bounded diagnostic excerpts.

The reader preserves unit ownership before collecting ambient names. A
`rerun-if-env-changed` declaration observes the Cargo invocation environment,
even when a script emits `rustc-env` for the same name. Rustc's generated values
come from that package's `build-script-executed.env` and actual `OUT_DIR`.
An `OUT_DIR` read selects its corresponding script context; conflicting relevant
contexts refuse publication. Cargo's closed crate-variable set is derived from
the unit's manifest and target metadata. Unknown `CARGO_*` names remain ordinary
ambient dependencies. Missing dep-info, stale ambient facts and ambiguous or
unproven unit-owned values refuse with package, target and variable diagnostics.
There is no blanket prefix exclusion. Command-injected variables that need
unavailable ownership context, including `CARGO_PRIMARY_PACKAGE` and
`CARGO_BIN_EXE_*`, are not claimed until that context is established.

These rules follow Cargo's distinction between
[invocation environment changes](https://doc.rust-lang.org/cargo/reference/build-scripts.html#rerun-if-env-changed),
[crate environment variables](https://doc.rust-lang.org/cargo/reference/environment-variables.html#environment-variables-cargo-sets-for-crates)
and [generated build-script output](https://doc.rust-lang.org/cargo/reference/external-tools.html#build-script-output).
The command owner also supplies the dep-info base explicitly: the repository
workspace for runtime/backend and the isolated supervisor workspace for its
crate. The allowed source fence can be wider than that relative-path base.

The one observation is embedded in each source-build receipt: the native
link envelope (schema 7), WASM pair envelope (v6), CPython-ABI/backend artifact
fingerprint, and supervisor generation inputs. The native and WASM envelopes
contain one canonical product and mandatory exact `CargoEnvironmentInputs`.
Native selection binds its complete envelope by hash;
codegen carries that original archive and manifest through final link. WASM and
backend source hydration, selected and raw-output reuse, transfer and final
admission verify the exact carried observation under the current frozen inputs.
A mismatch enters the normal explicit build/no-build policy. Metadata refresh
preserves the admitted observation and cannot replace or erase it. Missing or
older observation schemas never authorize source reuse.

Native source codegen shares one `NativeArtifactCapture` between generation
admission and callable-symbol inspection. The owner opens and hashes the archive,
admits its complete member and environment records, and passes a one-shot live
capture to the symbol consumer. Consumption closes the handle and completes its
mutation/path fences before symbol-facts cache or selection-receipt publication.
A detached digest and a warm symbol cache never authorize skipping the current
content read. Standalone symbol inspection uses the same capture owner.

This follows the ownership principle in
[LLVM's `OwningBinary`](https://llvm.org/doxygen/Binary_8h_source.html): retain
the backing storage with the binary reader. Molt retains a bounded stream and
its existing POSIX fences rather than copying the complete archive into memory.
It removes one O(archive bytes) read/hash from a source-codegen admission while
holding one descriptor and constant-size owner state through that action.
Cold scratch capture closes before rename. This preserves
[Windows sharing exclusions until handle closure](https://learn.microsoft.com/en-us/windows/win32/api/fileapi/nf-fileapi-createfilew);
POSIX mutation fences remain observations rather than an atomic snapshot.

A completed readiness future has already closed its earlier admission. Codegen
therefore freshly admits that exact generation against its original member
records; it cannot reselect a newer generation or trust an expired handle.
Installed runtime cells retain their separate package admission. Neither path
stores a descriptor in runtime state. Consumer failures remain distinct from
store corruption, and failed closing fences publish no symbol-facts cache entry.

A plan identity describes how to build; this result record describes what was
read. A changed environment need not change output bytes. Application cache
identity remains derived from admitted result bytes, following rustc's red-green
principle, rather than acquiring an environment digest that invalidates equal
results. Native and WASM installed artifacts contain only the canonical product:
the build identity, actual final member identities and required link semantics.
Their strict product readers reject a source envelope; strict source readers
reject a bare product. Source hydration and transfer preserve the full envelope.
An expected WASM pair also carries its explicit source-build or installed-product
role through final linking. Its v3 wire format stores one family and two compact
member references, using the same identity authority as product manifests. Both
members share one recursively frozen family after decoding; family/member digest
checks remain mandatory. This removes the duplicated family serialization and
parse allocation without introducing a second identity rule.
Installed admission requires the signed cell and
actual members, without consulting a consumer's ambient variables or requiring
Cargo. An installed product can never authorize source-cache reuse.

This separation follows [rustc's red-green result comparison](https://rustc-dev-guide.rust-lang.org/queries/incremental-compilation-in-detail.html#improving-accuracy-the-red-green-algorithm).
The Molt product/envelope schemas apply it.

On Darwin, the hosted compiler's Cargo plan admits its Apple SDK before
computing the build identity. A native compiler build uses the SDK even when
the caller has not explicitly requested a C fixture compiler. The existing
SDK selector honors the selected environment and captures its settings. When
the same SDK was already projected for a C fixture, both consumers use the
same compiler product and Cargo intermediates. An SDK change still changes
the input seal.

Cargo build scripts may read `CARGO_ENCODED_RUSTFLAGS` as data. Equal canonical
flags do not establish equal script output, so an observation change still
refuses source reuse even when independently built final bytes happen to match.
One exception is owned: the physical source of Molt's own remaps (the checkout
to `/molt/source`, the Cargo build directory to `/molt/build`;
`molt.rust_toolchain.location_free_rust_flags`). That source names where a
checkout lives; the remap takes it out of rustc's output and cc-rs's matching
prefix maps, and the build identity binds the mapping by logical root. Observed
raw, it gave every checkout of one commit its own product store variant and its
own runtime compile (HF-473, 2026-11-15). Every other token, including a user
remap, is observed exactly (`molt.cargo-environment-inputs.v2`).

Release production exports the admitted product under the existing cell
publication transaction. The public inventory and cell identities are v3.
Before its temporary source build retires, it captures the exact source envelope
and writes one private `runtime-build-observations.json`, binding each delivered
cell ID to its raw observations and original envelope SHA-256/size. This record
is evidence only; it supplies no source-cache admission. Candidate v7 retains
both independent observation files, while comparing public product inventories
and actual members for reproducibility. These private records are excluded from
the delivered archive and wheel. Different raw observations do not themselves
mean the delivered products differ.

Warm source reuse retains the same observation checks, member fences, leases and
process count. Product export serializes each metadata payload once in place of
copying its source envelope; it adds no archive or WASM member hash pass. Private
release evidence adds one bounded envelope read per cell and one JSON file per
generation. No second member registry or raw-value normalizer is introduced.

Capture runs once after successful Cargo execution, using the reader's existing
unit evidence. Warm verification hashes only the recorded present values:
O(names + value bytes), no process spawn, directory walk, artifact copy or new
sidecar. Build scripts and compiler tooling bear this cost; emitted user binaries
perform no observation or verification work. This is a correctness and cost
contract, not a measured Molt build speedup. Platform execution and release
qualification remain explicit in the V1 findings ledger.

### Host-tool publication (HF-1046)

The backend, JIT runner, WASM facts tool and IR verifier share
`_admit_backend_binary`. Cargo's [compiler-artifact
message](https://doc.rust-lang.org/cargo/reference/external-tools.html#compiler-artifact)
can report a recompiled binary even when a dependency reused stale objects.
A preserved-mtime edit of the dependency plus an ordinary edit of the binary
reproduced this with Cargo 1.100. The executable printed the new label and
the old value. A content hash of that executable alone would faithfully
identify the wrong bytes.

The same `AdmittedSourceFiles` supplies the compiler input report, metadata
digest and content hash. A manifest can explicitly name a Git-ignored input.
A clean checkout therefore cannot authorize a host compiler hit. The test
`test_clean_git_cannot_mask_an_explicit_compiler_input` edits such a file
without changing its size, mtime or Git status. It requires a new source
identity and checks that unchanged files avoid a second content hash.
Cargo admission already captures the selected rustc. The CLI's independent
version probe and persistent version cache have been removed.

On a store miss, `CompilerSourceGeneration.cargo_inputs` derives
`HostToolCargoInputs` from the existing live source fence. Each
`CompilerPackageInput` binds a package directory and its declared external
reads to a `MOLT_CARGO_INPUT_<PACKAGE>` variable. The selected package covers
the whole closure because the backend build script derives the discovery
producer identity across crates. Each owned Rust unit reads its package
variable with `option_env!`. Build scripts also declare the variable in their
captured rerun instructions. [Cargo tracks both forms of environment
input](https://doc.rust-lang.org/cargo/reference/build-scripts.html#rerun-if-env-changed).
For vendored path dependencies the existing [intermediate build
directory](https://doc.rust-lang.org/cargo/reference/build-cache.html)
selects their combined generation, preserving the pinned upstream sources.

The local invalidation digest includes the admitted bytes and the live file
versions. The selected package also binds the path of its local Cargo
receipt. Switching from the old combined memo invalidates the selected
unit once, without accepting a shared hit as proof of local compilation.
On 2026-12-14 a pytest session and the next LLVM gate shared a target
but had independent artifact roots. Cargo reported Fresh without a matching
prior on all 53 programs in both attempts. Changing memo authority now
rebuilds the selected package while its dependencies stay reusable.
The path never enters the portable identity or authorizes an executable. This prevents the next attempt from reusing intermediate objects
compiled during an observed A → B → A write that failed the first build's
source fence. A vendor replacement can therefore cost an entire intermediate
graph even across checkouts of identical content. These version tokens and
derived variables stay out of the portable product identity and ambient
environment receipt. The immutable product hit skips this work altogether.

Before publication, `cargo_build_reads` checks each reported local unit's
manifest, target source, bound dep-info and boolean freshness, including
generated-script evidence. It verifies the package variable or vendor
partition and the corresponding source coverage. A unit with directly
named dep-info needs no sibling enumeration. Exactly one binary must match
the requested package, target and output. Its `executable_fresh` controls
admission under the opened executable's identity.

* A recompiled binary must have a new output generation.
* A Fresh binary requires a prior successful admission for the same semantic
  source and toolchain, observed environment, and executable bytes. The
  checkout keeps the same serialized receipt bytes published for its
  verified local build, scoped to the Cargo plan fingerprint so distinct CPU
  policies can coexist. A newly compiled and probed executable commits its
  local proof before publishing the selectable store receipt. If the local
  write fails, fix the storage error and rebuild the selected package.
  A missing or mismatched prior refuses Fresh publication.
  A shared hit refreshes only the source metadata used to avoid hashing.
  Neither checkout record selects an executable.

`test_cargo_publication_cannot_relabel_a_stale_leaf` runs the real offline
Cargo path through publication and executes the result. On macOS arm64 the
old path returned 17 after the leaf changed to 29. The corrected path returned
29, observed changes in a build script's external input and a vendor source,
recovered after a transient write and refusal, and reused an all-Fresh
native executable after a baseline product hit and store replacement.
The combined memo had refused this last promotion. The recovered bytes
matched the original native executable and the subsequent hit skipped Cargo. This fixture does
not establish Windows same-ChangeTime behavior, authenticate mutable unpacked
registry or git sources, or capture arbitrary undeclared build-script reads.

### Complete file input record (remaining work)

The record replaces the guessed roots. It holds, for one build of one
artifact:

- every file the build read, with size and SHA-256;
- each watched directory's sorted recursive listing, so an added header that
  shadows another is seen;
- the implemented environment observation described above;
- a lower bound the plan supplies, not the record: Cargo.lock, the root
  `Cargo.toml` (workspace edition, inherited features, `[patch]`), every local
  package's manifest and at least one dep-info file per local unit. An empty
  record is refused.

The plan identity is the record's first key level and these inputs are its
second. The receipt names which files and variables to check; it never vouches
for their bytes. This is a proposed cost
reduction, not a measured implementation win. Windows must retain content
verification where its metadata does not support the existing cache contract.

The migration must establish these prerequisites before replacing tree identities:

- **Per-unit provenance.** Preserve the bound dep-info path, package/target/output
  identity, Cargo's `fresh` fact and build-script directory declarations before
  flattening paths. Host-tool publication checks these facts live. A durable
  record for each actual unit and selected root remains open. The manifest graph
  supplies a conservative local-package lower bound; declared optional, dev and
  target dependencies are not proof that Cargo compiled those units.
- **Consumed bytes, including bootstrap.** Hashing current sources after Cargo
  succeeds cannot attest bytes consumed by a Fresh artifact. A prior trusted
  per-unit content record must match the current inputs and output; without one,
  bootstrap reuse refuses or needs proven rebuilding. A change-time predating
  the build does not close that gap. Cargo's mtime freshness is not a content
  proof.
  `MOLT_CARGO_INPUT_*` covers the proof supervisor, artifact publisher and
  owned host-tool path packages. Other runtime and external units still need
  their own evidence. Nightly checksum freshness remains outside the stable
  toolchain contract.
- **Complete source custody.** Bind actual registry/git source bytes or establish
  authenticated immutable source custody; Cargo.lock alone does not attest a
  modified unpacked cache. Preserve watched empty directories and recursive
  listings. Apply lexical alias fences before resolving paths, since `realpath`
  erases the evidence. Retain stable-file handle protections and the one content
  identity; add no second digest registry.
- **A stable build interval.** A post-build Git inventory proves current source
  bytes, not which bytes a previously Fresh unit consumed. A frozen checkpoint
  or equivalent proven input-stability boundary must cover compilation and
  publication; a release inventory cannot substitute for that boundary.

These are remaining requirements, not implemented guarantees. The existing
coverage guard and environment observation remain in force while the complete
producer, adopter, cached verifier and release replay migration is open.

`MOLT_VERIFY_CARGO_INPUTS=1` hashes every recorded input on each check and
fails on a stat-cache disagreement, as rustc's `-Zincremental-verify-ich` does.

## Retired by the record

- The crate-root walk as an identity source (`_crate_source_paths`,
  `runtime_source_roots`, the source part of `RuntimeTreeIndex` captures) and
  the crate-declared build inputs.
- The backend source walks and the walk inside `CompilerSourceGeneration`.
The fixed build-script environment allowlists are already retired by the
observed environment migration. Typed Cargo/rustc, C-tool and configuration
selectors remain with their existing plan owners.

Link fingerprints walk link inputs, which are artifacts; they are unchanged.

## Migration

Each slice is one contract, migrated whole with its consumers and tests:

1. **Coverage guard (implemented)**: `cargo_build_reads`, native runtime,
   backend compiler and JIT runner publication, and crate-declared build
   inputs in place of the hand-listed extras.
2. **Environment observation (implemented).** Native runtime, WASM pair,
   CPython ABI, backend and proof supervisor produce and consume the same typed
   record in their existing receipts. Source admission re-verifies; installed
   admission does not consult source inputs. Codegen pins receipt facts through
   final link. No second optimizer, cache registry or end-user check is added.
3. **Complete file record (open).** Replace the guessed file roots across all
   these producers and consumers, preserving coverage, input-stability fences,
   no-build policy, transfer, installed and release contracts. The runtime
   family/member identities, backend compiler identity, output pipeline, phase
   timing, cache layout and release source-tree verification must migrate as one
   contract. The record does not supply its own coverage proof, and changed
   inputs producing equal bytes must preserve downstream output identity.

## Host compiler remap identity

Host compiler admission uses `molt.compiler-cargo-build.v2`. The shared typed
`RustPathRemap` parser splits FROM and TO at the final equals sign, as
[rustc specifies](https://doc.rust-lang.org/rustc/remap-source-paths.html).
The [pinned rustc implementation](https://raw.githubusercontent.com/rust-lang/rust/58cf8f9c35b355199727627d07ae34a4e2846d67/compiler/rustc_span/src/source_map.rs)
uses `Path::strip_prefix` and joins the remainder to TO; a sibling such as
`source-dependency` does not match the `source` component. Only an absolute
FROM under a declared logical root becomes a root label plus its exact suffix. TO, mapping order, remap scope, case, quotes and
`..` stay semantic inputs. Literal text resembling a logical-root token stays
literal. Cargo arguments, dependency-wide Rust flags, final-crate Rust flags
and linker arguments retain distinct scopes. Non-remap host spans remain exact,
including cfg values containing paths and response-looking text. Unknown FROM
paths stay literal host inputs; the portable runtime consumer retains its
strict unknown-absolute-path refusal through this same parser.

Equivalent source and build-root relocation can therefore reuse host product
admission without erasing selected SDK bytes, C environment, Cargo
configuration, toolchain resources or observed build inputs. Candidate source
is external to other checkouts; it cannot acquire an extra primary Cargo config
through its parent directory. This follows Cargo's
[hierarchical configuration search](https://doc.rust-lang.org/cargo/reference/config.html#hierarchical-structure).
The sandbox placement and remap projection correct distinct causes; differences
in real selected configuration or SDK resources must still invalidate reuse.
No portable runtime identity schema changes in this extraction. Old host v1
keys miss naturally; no compatibility reader is retained.

The hot projection is linear in flag spans and searches the small declared
root set only for actual remaps. It performs no filesystem resolution, probes,
process launches or extra reads. Sandbox selection reads enclosing Git metadata
and reuses the queue's existing primary discovery; it adds no per-gate process.

## Development fixture cost

Custody-only tool fixtures use independent copies of one small native image,
owned lazily by the pytest session through `tests/executable_test_support.py`.
They retain the real executable and SDK identity validators; tests of tool
behavior still supply actual tools or explicit subprocess protocol fixtures.
An existing-only or empty image batch never requests the donor, and mutating
one copy must leave both its siblings and the donor unchanged. The lightweight
session binder does not import runtime construction or launch a compiler.

The measured macOS arm64 trade is one 93 ms guarded Rust invocation to build a
462,024-byte image instead of repeatedly copying and hashing the 18,084,128-byte
interpreter. Across three alternating observations per input, synthetic SDK
construction (seven independent images, receipt construction and real install
validation) took medians of 6.9 ms and 56.8 ms respectively. Those are fixture
costs, not compiler or guest performance results. Windows uses its existing
small native interpreter launcher; Linux uses the same lazy compiled donor
policy. Platform execution qualification remains explicit. No fixture code or
development verification enters emitted programs.

## Review history

2026-10-17, adversarial review of the first draft, which read the uplifted
dep-info beside the final artifact. It found: local packages that only registry
crates reach are missing there; environment inputs are missing everywhere;
Cargo's mtime freshness can disagree with a content record; a record must not
choose its own coverage; directories need their listings; the root manifest is
an input; racy rows make release identities timing-dependent; and the
make-style grammar misreads Cargo's on Windows. The design above answers each.
Real builds then found what the drafts had not: Cargo reports a build script
and a root staticlib only as uplifted copies, and molt-runtime compiles
sibling-crate files through `#[path]`.

## Source membership (HF-590)

`molt.source_admission.repository_source_paths` is the shared Git inventory
parser, moved from development tooling into the compiler package. Runtime
native/WASM/CPython-ABI identities, publication executor identity and release
source-tree replay, backend source keys and metadata, build input reports,
`CompilerSourceGeneration`, frontend semantic keys, link fingerprints and
latest-source timestamps consume `admitted_source_files`. Link products and
other explicit file roots remain declared inputs even when Git ignores them.
The old bytecode exclusion predicates and recursive identity walks are retired.

A directory declaration admits `git ls-files --cached --others
--exclude-standard` under its literal root. Thus tracked dot files and new
unignored source files count; ignored debris and empty directory labels do not.
Directories in identity and generation records derive from admitted files.
Directory replacement custody remains fenced, while timestamps changed only
by debris cannot abort an otherwise stable compiler build. File custody and
content checks retain their existing stable-reader authority.

Frontend semantic producers use `follow_file_symlinks=True`: CPython imports a
file symlink's target bytes while retaining the link path as `__file__`. Git's
symlink blob contains only link text, so it cannot key those producer bytes.
Both explicit file roots and Git-admitted file members retain their lexical
labels and hash their targets. Directory aliases cannot expand the admitted
inventory. Runtime and publication consumers require direct regular-file
custody and retain alias refusal; admission does not weaken their byte readers.

One live Git query captures all directory roots of an identity together. The
NUL-framed parser memo is scoped by checkout, HEAD and index stat **and the
current inventory bytes**. HEAD/index alone cannot detect untracked additions,
ignore-rule edits or global exclude changes; there is no time-based inventory
cache. Git errors refuse admission rather than selecting archive behavior.
Outside Git, directory admission uses Cargo's dot-file rule. Installed compiler
admission continues to use its sealed release inventory. This follows the
[Cargo package input rule](https://doc.rust-lang.org/cargo/reference/manifest.html#the-exclude-and-include-fields).

`uncovered_build_inputs` checks actual dep-info file reads against the admitted
file union, not merely containment under a directory. An ignored `include!`
therefore refuses publication until it is explicitly declared or admitted.
Directory watches and Cargo's implicit whole-package watch enumerate admitted
files; they are not claims that a script read every ignored lock's bytes.
An explicit ignored file reported by rustc or a build script remains a read
and is refused. Watched roots still require declared root coverage.

Runtime member and family schemas are v6; artifact source fingerprints are
version 5, backend source metadata carries schema 6 and cache source trees are
v4. Older schemas cannot authorize reuse. Complete consumed-byte attestation
and previously Fresh Cargo unit provenance remain the separate open contract
above; source admission alone does not establish them.
