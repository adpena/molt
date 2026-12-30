# Build early cutoff

Status: implemented, 2026-10-16 (HF-250); WASM product families 2026-10-29.
Owner: frontend build speed.

The frontend record store keys a settled import graph by its resolved program
inputs, stdlib policy, source-selection context, host interpreter and target.
The graph has its own publication point after the frontend settles topology
and validates the query closure. A codegen or link failure, an output-path
change or a refused binary record can therefore reuse the graph in a later
build. An ordinary replay reruns the typed queries of changed sources,
validates the current producer, roots, native selection and live semantic
topology, and uses the common import-plan assembler. A final binary record
hit returns before opening the graph. Exact link capture, fact graph,
audit-log requests and disabled-cache builds bypass graph replay and
publication. Local cache observations grant no release used-byte evidence.

The persisted query evidence stores a canonical semantic SHA for each observed
result, with shared resolution contexts and namespace premises. Live capture
retains its typed results. Replay computes actual results only for changed
sources and carries unchanged digest witnesses through the common source and
topology fences; it does not deserialize unchanged result bodies. Publication
refreshes the changed query generations in the admitted payload. An unchanged
replay renews the existing record without encoding or publishing it again. The
record remains bounded at 16 MiB.

Within one compile, persisted import scans share decoded records by their
exact bytes and typed admission. The memo charges 16 MiB across all entries,
including an allowance for each key. It keeps the most recently used records
within that budget, so large scan records can participate alongside small ones.
Each read still verifies its published bytes before admitting a decoded result.

Replay currently refuses changes to a source's recorded name universe, missing
body owners, incomplete source observers, native artifact plans, stale runtime
custody, changed query outputs, malformed/oversized blobs and changed positive or
negative import observations. The canonical solver handles a refused candidate.
The resolver records the paths, types, exact spellings and filtered name sets
it used.
Publication and lookup validate those facts through the same topology authority.
On POSIX, a replayed child lookup uses the parent's resolved path from the same
directory fence and reads the leaf kind once. The lexical lookup still uses the
filesystem's case and spelling rules. Links and special selectors resolve through
the full path. A dangling link remains an observed dependency even when the
recorded child is absent. Windows uses full path resolution.
An atomic editor save can therefore publish immediately when the selected
sources and import facts check out, even if the parent directory is recent.
The recorder scopes only the resolver's own scandir call to this evidence.
An independent open or listing, including one of the same directory, still
carries its own audit observation and generation boundary. Worker logs retain
their conservative metadata boundary when no in-process topology is available.

Wasm link and deployment tool keys bind the selected source paths and their
per-file digests, plus the topology when an unknown relative import needs
conservative coverage. Sources reached by dependency analysis keep their
captured bytes. Coverage-only sources use the existing stable file-digest
store and report their captured tokens to the build record. A source that
later enters dependency analysis must match that covered generation.

The compiler sends the lexical `wasm-ld` entrypoint and its resolved content
coordinate with the link request. The linker subprocess uses the existing
expected-input digest to validate that file and holds the executable identity
fence through linking. The build record retains the lexical lookup, and link
cache keys use the selected bytes independently of the transport path.

## Problem

A `molt build` whose inputs did not change still runs the whole pipeline to
compute the backend cache key from lowered IR. Measured on a warm checkout,
`super_comprehension_frame_ownership.py`, native, dev, backend cache hit:
32-44 s wall (`backend_prepare` 10-16 s, `module_graph` 7-9 s, the rest in
analysis, lowering, sealing and linking). Differential suites rerun unchanged
programs constantly.

## Prior art

[Observed inputs and content identity](observed_inputs.md) owns the content
identity, observed-input and reuse rules and their prior art. This document
owns what the build record reads and checks. The prior art below is specific
to those reads.

- Cargo: per-unit fingerprints plus rustc dep-info; a no-op build costs
  0.1-0.3 s.
- ninja: `.ninja_log` and depfiles; a no-op build stats each edge's inputs and
  outputs. `ninja -d explain` names the first changed input.
- [Cargo build directories](https://doc.rust-lang.org/cargo/reference/config.html#buildbuild-dir)
  separate intermediate graphs from final target outputs. Target rustflags
  alone cannot invalidate compiled host dependencies when `--target` is used.
- [PyO3 environment signatures](https://pyo3.rs/v0.29.3/building-and-distribution)
  connect interpreter environment changes to Cargo build-script invalidation.
- [Cargo compiler-query caching](https://doc.rust-lang.org/nightly/nightly-rustc/src/cargo/util/rustc.rs.html)
  keys the process request plus an additional dependency fingerprint. Molt's
  declared tool and resource closure must also survive preserved-mtime edits;
  reuse therefore goes through the existing file-content custody authority.
- [cc-rs metadata controls](https://docs.rs/cc/1.6.0/cc/struct.Build.html#method.cargo_metadata)
  can suppress environment dependency reporting as well as archive link output.
  Consumers that own archive linking must still invalidate C output inputs.
- [CPython bytecode validation](https://peps.python.org/pep-0552/)
  checks source metadata or its hash; it does not establish equality between
  cached code and current source. Both are build inputs; the cache binds
  by content digest, not by stat.
  [`source_from_cache`](https://docs.python.org/3/library/importlib.html#importlib.util.source_from_cache)
  owns the cache layout in the interpreter that observed the read, including
  its `sys.pycache_prefix`.

### Carnage and local Rust edit feedback

On 2026-12-29 we replayed Carnage's unmodified
[gate](https://github.com/stefanpenner/carnage/blob/19b585d58047d238d7ab10b63c84f36bcf780094/crates/carnage/src/gate.rs#L220-L254)
with Rust 1.100.0. Take first-parent diffs through `0abfa1cb87` since
2026-12-22 00:00 UTC, with rename detection off. Pass old and new Rust
blobs to `fingerprint_source` and `evaluate_gate`. Of 394 commits, 100
changed Rust. The 1,363 modified pairs yielded 174 body-only, 24 test-only,
six unchanged fingerprints and 1,159 fallbacks. Another 85 additions or
deletions changed the file set. Only eight commits cleared that file screen
for every Rust change, including one with no fingerprint change.

Test this as interactive advice on individual saves. These are committed
diffs, not a save trace or a timing result. Fallback can still
[scope downstream checks](https://github.com/stefanpenner/carnage/blob/19b585d58047d238d7ab10b63c84f36bcf780094/crates/carnage/src/daemon.rs#L1123-L1164).
[Capture](https://github.com/stefanpenner/carnage/blob/19b585d58047d238d7ab10b63c84f36bcf780094/crates/carnage/src/check.rs#L149-L177)
changes the target directory and clears compiler wrappers. Measure that
cost against warm managed Cargo with kache. Compare diagnostics against
an independent Cargo check including manifest, build script, generated
input and feature changes. A file classification cannot qualify a compiler
product or discharge a landing obligation.

Account for consumers outside Cargo. On the first call-view candidate
based on `0abfa1cb87`, the linked Wasm size test took 170 of 172 seconds
of importer pytest time. It imports the analyzer for its 20 MiB default,
then builds and optimizes `hello.py`. The [size budget design](foundation/61_binary_size_and_output_optimization.md#31-fact-sizebudget-typed-table--retires-scattered-magic-constant-budgets)
should give the budget its own input identity. Keep the linked check for
budget and product changes. Prove that changing a diagnostic reader alone
leaves both inputs unchanged before reusing that result.

## Design

**Request identity and authority.** The native launcher's generated
`KeyMaterial` owns request identity; the [native replay section](#the-native-launcher-answers-an-unchanged-build-hf-250)
owns its fields and launch coordinates. A record keeps the output selected by
the successful build, including its named destination and product family.
Configuration, source and lookup inputs bind that selection through the ledger.
The output path matters: building one program to two names or output directories
produced binaries that differed in 49 and 48 bytes (the linker signs under the
file name, and its debug map names object files under the output directory).

**The reporting and replay boundary.** `molt.input_report` supplies the leaf
reporting primitives, audit hook and worker observations. Lowering imports it;
the frontend semantic fingerprint classifies it as reporting. The Python
`molt.build_record` owns input collection, record publication and trimming.
`molt-launcher` owns the request key and the one record reader. Tests drive that
reader with the actual Python writer's records; no Python key or replay
implementation remains. Their shared types come from
`runtime/build_record_schema.toml`.

**Structured build results.** A successful `molt build --json` can publish its
already rendered report with the same typed record that admits input and output
generations. The launcher checks that the report names only recorded artifacts
and the selected consumer. It reports the build-record hit and omits diagnostic
streams and daemon activity from the original execution. Requests for fresh
diagnostics still execute. Internal consumers that call Python directly continue
through their existing driver path.

**Python startup.** [CPython's site hook](https://github.com/python/cpython/blob/v3.12.15/Lib/site.py)
runs before the user command. Molt's existing hook classifies test invocations
without initializing DX, temporary-artifact storage or toolchain identities.
Those dependencies load at their actual test consumers; there is no additional
import hook or cache. The leaf path functions remain bound before tests start:
pytest phase reporting must survive tests that replace the imported package.
Actual `-c`, `-m` and script controls exercise ordinary startup, while the owning
guard and package-isolation controls exercise test admission and publication.
This changes compiler/development startup only; emitted native and WASM programs
acquire no checks or work.

**Ledger.** One build records into one ledger. Only the first build of a
process records: process-global caches can serve a later build without a read
to report, whether or not the earlier build was eligible. Inputs reach the
ledger two ways. Repeated equal file, directory and lookup facts are accepted;
conflicting generations or outcomes refuse the record, including an absence
that becomes present and absent again. Later observations never erase a prior
conflict:

- Authorities report when they read: source snapshots (token from `fstat`
  before and after the read, plus the digest), the import topology (listed
  directories, lookups with their resolved target), runtime source trees,
  backend sources, Cargo resource custodies, Cargo configuration lookups,
  frontend data files behind process-global caches (on every use), project-root
  probes (including all four Molt source markers from their shared authority),
  lockfile gate inputs, rustup selection files, link tools, and the
  macOS `xcode-select` link. Every executable search on the native build
  path goes through `toolchain_identity.executable_candidates`, which reports
  each searched directory and the selected entry: a program added to an
  earlier directory, or a retargeted link, selects another executable.
- A `sys.addaudithook` observer sees readable file opens, directory listings
  and started programs. CPython raises every `open` event with integer flags:
  `FileIO` and `os.open` pass their `open(2)` flags, and the `fopen`-style
  producers (`_Py_fopen_obj`, `_Py_wfopen`, `readline`) pass 0, which counts
  as a read. An event without integer flags refuses the record.
  Read/write and append opens retain input dependencies.
  An open that creates a file (`O_CREAT|O_EXCL`, `O_TMPFILE`) or truncates one
  with write access reads nothing that existed before it, so it is no input:
  `tempfile` opens a guard's capture files that way, and their removal made the
  lease's parent a changing directory input that refused every record (HF-250).
  An exclusive create (`x` mode or `O_CREAT|O_EXCL`) is no input either,
  although it succeeds only on an absent name. A reader whose result depends
  on that outcome reports the name with `report_probe` before it creates.
  Audit events happen before their syscalls and never grant product ownership:
  failed writes and existing-directory `mkdir(exist_ok=True)` cannot erase a
  prior read or exclude the directory's children. Process-pool
  workers log their facts to a directory the recording process merges; a
  forked child drops the copied ledger and resets its reporting lock before
  logging its own facts. Recognized bytecode reads report both the actual
  cache file and its source in the observing interpreter, including workers
  with a different cache prefix. The audit hook never enters the import
  system: it starts no import and reads no file, because it runs mid-import
  and an import there sees a partially initialized module. It records each
  opened cache as a pending path only. The ledger binds every pending cache,
  and every executed module's `__cached__`, by its content digest before
  any consumer reads the facts (the recording close, observation resolution
  and the record write), after all imports finished: the file as it then stands, which
  is what ran or what the next build loads (written by this build or a
  sibling). An absent cache stays an absent lookup. A digest sees an in-flight
  change that a stat token cannot, so a digest-bound cache skips the
  stat-based refusals (lookup changed, input changed after the recording
  started); a different digest still refuses
  (HF-1117). The digests cost about 0.054 ms per cache (molt-linux, test
  recordings: 375 caches in 20.03 ms, 241 in 13.21 ms); a recording build
  pays it once, a reuse pays nothing, and `--verbose` prints the count and
  time. A cache path is an input only for a loader that uses it: a module's
  `__cached__` binds only when its loader's `get_code` is the standard
  source loader's. An input is a path whose state can change resolution or content; a
  directory's stat token is neither. For each module imported before the
  recording, whose lookups the hook never saw, the record probes by name the
  paths the path finder would have preferred: every form in earlier path
  entries, then in its own entry the package forms before the module forms,
  in the finder's loader suffix order (HF-1119). Windows prefixed caches discard the source
  drive ([CPython cache mapping](https://github.com/python/cpython/blob/v3.12.15/Lib/importlib/_bootstrap_external.py#L503-L524));
  the observer keeps their actual cache dependency and refuses record reuse
  when the source drive cannot be recovered. It never guesses a drive. They use the existing explicit file/probe
  reports so a consumed cache under a product root remains an input. Unmapped
  bytecode explicitly retains its actual file dependency across product roots
  without guessing a source.
  Reads under named product roots (the Molt
  cache, Cargo target and build state roots, the backend daemon's socket
  directory, the derived backend IR lease directory for both the project and
  compiler roots, the artifact root under the output directory, the memory guard's
  state root and its scratch generations, the Rust product store and the
  runtime WASM generation store) are not inputs. The two stores hold immutable
  generations selected by identities the recorded inputs derive; any checkout
  of the artifact root rewrites their retention ledgers. A
  source checkout, a user directory, the temporary directory and the shared
  scratch root are never excluded: projects live there too, and so do guard
  lease targets. The successfully
  published binary is excluded as one file with the receipt, journals, lock
  and stages its publication keeps beside it, preserving explicit input
  reports and every read under its parent directory. A failed lookup keeps
  its exact absence or error outcome. Missing intermediate components become
  probes through the nearest stat-able ancestor: its directory token (or file
  token for `ENOTDIR`) protects against an input subtree removed during the
  build. An existing path without a content-change token refuses the record.
  Only chains completed by this resolution are reused, so sibling lookups do
  not repeatedly traverse shared missing ancestors, and explicit probes never
  substitute for the generation boundary.
- A recorded build keeps its own transient files in a product root:
  `tempfile` points at a per-build directory under
  `<Molt cache>/build_records/.transient`, beside its workers' read logs, as
  Bazel gives each action a temporary directory in its output base. A file
  created and removed in an input directory changes that directory during the
  build, which the racy rule refuses. For the same reason an external artifact
  root proves it accepts child directories once and keeps the proof as a
  `.molt-artifact-root` marker. The existing `OwnedTemporaryDirectory` authority removes a
  completed build's allocation only while its directory identity still matches.
  Record retention never deletes execution scratch: a clock jump, an old
  directory or an exited parent cannot prove that descendant writers closed.
  Allocations left by an interrupted direct build stay preserved until an
  external owner establishes process-tree closure; no age-based reclaimer or
  alternate scratch lifecycle is introduced.

**Import lookup scope.** The Rust provider fence projects each held graph's
lookup premises into the same record on cold and retained requests.
Simple and dotted imports consult the same Ruff database. A module
filename or package directory requires its exact spelling. CPython checks
the package initializer by direct metadata, even in a directory with only
search permission. An absent earlier provider stays
absent in the record even if it appears between selection and publication.
The launcher checks the exact path before reusing the binary. When a
lookup resolves, the reader checks spelling against the parent directory
once per worker, so a case-only rename cannot keep the previous provider
alive on a case-insensitive volume. Absent paths need no enumeration when
the strict lookup still misses. If Ruff could
not list an admitted directory, the build cannot publish a reusable record
because restoring access can change the provider (HF-1534).

A successful `PythonImportTopology.probe` consumes the
selected path's resolved target and file type. Its existing exact probe report
captures those facts; it does not consume the other entries in the parent.
Internal directory observations and operation-local validation remain intact.
An actual enumeration reports its directory before reading entries. A negative
probe retains the nearest existing directory generation, including missing
ancestors and `ENOTDIR`, so a removed input subtree cannot grant a reusable
record. This follows Skyframe's separation of file lookup and directory listing
dependencies rather than excluding a shared temporary or user directory.

Positive metadata-only probes no longer add a parent stat/report or worker-log
entry. Listings retain one report per captured enumeration; negative lookups
retain ancestor traversal and generation reporting. No new cache, process,
serialization protocol, lock or emitted-program work is added. Actual record
reuse controls distinguish unrelated parent churn from negative/listing
generations, changed entry types and retargeted symlinks. The native macOS arm64
latency observation is documented in [PERF_AUTHORITY.md](../../tools/PERF_AUTHORITY.md);
it does not qualify other hosts, WASM, or the remaining racy-window policy.

**Captured inputs and isolated Python.** Cargo file custody reports the existing
handle-bound token and digest, including lexical and resolved tool names. An
indirect name also records its resolution: identical bytes at a different target
do not preserve a loader's context. Rustup selection records rejected candidates'
captured bytes as well as absent candidates. Installed-manifest, pinned-tool
and startup-gate classification retain their exact lookup outcomes.

The shared Python probe suffix carries the existing worker-log directory.
The isolated facade initializes that logger after its common capture imports,
preserving runtime identity. Its capture context reports ordered file identities
without another hash or tree walk; the existing enumeration reports directories,
and startup selection reports lexical lookups, including missing archives and
configuration files. An admission created outside the current recording cannot
justify a record: the record is refused while ordinary compilation and its live
custody continue. No new admission, restart or interpreter fallback is introduced.

On Windows, observer activation initializes its existing file-metadata API
before enabling either the sink or worker log. Importing `ctypes.wintypes`
while observing its own bytecode reads would otherwise recursively initialize
that API from a partial module. This is a one-time reporting setup cost;
ordinary imports and emitted binaries do not initialize the observer.

Product comparisons use the shared path identity authority after filesystem
resolution. Windows DOS/UNC and verbatim spellings compare in one namespace,
including case and component boundaries; the recorded input spellings remain
unchanged. Comparison keys are never opened, so unusual verbatim names retain
their identity. Root keys are computed once and each observation is resolved
once, with no additional filesystem traversal.

Windows directory tokens retain identity, type, modification time and NTFS
ChangeTime, with a zero length field. Consecutive live queries returned 4096
and 0 for unchanged directories: CPython's
[by-name and handle stat conversions](https://github.com/python/cpython/blob/v3.12.15/Python/fileutils.c#L1100-L1165)
obtain lengths from different Windows metadata structures. Directory allocation
length is not a namespace generation. Regular-file lengths remain exact, and
the existing timestamp race rule and namespace mutation controls still apply.

Record schema v7 rejects earlier records whose inputs or output selection could
be incomplete.
Reporting adds O(captured paths + visited directories + selectors) facts and
JSONL bytes through the existing flushed worker log, plus exact lookup probes.
An inactive recorder retains its existing cheap reporting branch. These are
compiler/development costs; emitted programs perform none of this work. This
repair establishes input completeness for these authorities, not a whole-build
speedup or release-wide performance qualification.

**Rust metadata.** One Cargo plan owns its metadata answers in one frozen
environment. Probe commands borrow the compiler and wrapper generations
already captured by the plan. Discovery and qualification replay fence those
same handles. Identical commands share a discovery answer; wrapped and unwrapped
roles are identical when no wrapper is selected. The existing flag parser and
resource custody retain provisional cfg inputs as well as the selected final
inputs, including the named candidate files in declared custom-target search
directories. [rustc's target lookup](https://doc.rust-lang.org/rustc/targets/custom.html#custom-target-lookup-path)
looks for `TARGET.json`; unrelated specifications and directory subtrees are not
inputs, and an implicit host question does not search for a custom target.
Discovery locates
the resources; one replay of each distinct question under their captured
generation must agree before the plan can be used. Compiler, wrapper and
resource fences surround qualification, and the plan retains those inputs for
its later verification. This covers declared tool inputs; arbitrary wrapper
filesystem or network reads are outside that contract.

There is no process-global metadata-answer cache. On the measured macOS Rust
1.99 toolchain, eight actual metadata queries cost about 117 ms, while a valid
no-change record bypasses all resolution. A prototype that safely retained
cross-plan answers added 188 source lines for roughly 0.1 s of miss-only savings.
Keeping ownership local removes its mutable global state and invalidation
protocol. Discovery and qualification use the same local memo, with one call
per distinct command in each phase. These are bounded mechanism measurements,
not cross-platform build-performance acceptance.

**Output selection.** Native binary records support default, absolute, relative
and directory destinations, including `--out-dir`. The actual output layout
reports its default name, project/out-dir context and selected coordinate through
the existing input ledger. The request key and recorded entry, configuration and
project/import topology bind that context. The writer verifies that side-effect-free path selection and records its
lookup outcomes. A native hit validates those outcomes and the published binary. It does not resolve or parse the entry again, guess a script stem, or
construct a second output-path policy. Package `__main__` naming stays with the
existing entry authority.

Absence and a regular file share the explicit-file selection branch, so the
first publication can record without mistaking its new binary for a changed
input. A destination becoming a directory, or a symlink redirecting an output
to another coordinate, invalidates the record. Output directories and artifact
claims are created only by the existing build layout, never by record checking.
This adds one small selection record and bounded path checks; the existing
source, tool, environment, output-token and racy-input checks remain unchanged.
Diagnostic requests still execute the pipeline because they require fresh
measurements; unsupported additional result families also retain that path.

**WASM product families.** Requests for the default `wasm` target,
including split deployment, record through the same output selector. The
deployment plan supplies every published role, including loader assets, target
features, optional bundle and optimizer evidence, and the final-link receipt.
The result owner reports this family as one typed `BuildProducts` fact with
its execution output. An explicit WASM linked-output name has a separate typed
layout role alongside the primary module. The record replays its directory/file
decision and resolved destination and requires the selected file among the
published products. An older plain record needs no named selector. Publication
and verified link reuse capture the installed
tokens under the existing output locks. A record is refused if any of those
files changes before the record is written. The record keeps each product's
token and requires every member unchanged on reuse. Each product's publication custody is a
product, resolved transitively by the staging-name authority: a stage issued
for one of its own stages (the LLVM wasm32 object is staged beside the module
and a copy is staged for that stage) and every path inside a staged directory
(the deployment generation is staged in one directory beside the manifest).
The structured result preserves the compiler identity and original emission
provenance of the raw module. When a required link selected the linked binary
as primary, the result also retains that binary's identity. Artifact labels,
consumer paths and split-bundle roots come from the verified publication.
The same artifact projection serves fresh results and replay. Precompile,
diagnostics and explicit link-input capture still execute their pipelines. Deployment source files,
tooling closure and admitted link inputs are reported on final-link reuse as
well as fresh links. The compiler's
stdlib archive is a derived link product, like the application object. Its
content keys and fences the final link, while the build record binds the inputs
that produce it. Fresh backend output, a restored cache artifact and a
synchronized output all carry structural validation to the link boundary.
The linker admits the direct application file with its current SHA and size.
Equal bytes reuse the backend's structural proof and the same observation
keys the link. A changed or indirect output refuses publication.
Compiler processes write Python bytecode caches as CPython does. The
record binds each cache the build loaded or wrote by its content (HF-1117),
so a cache the build itself wrote is a current input. The Wasm link tool
runs only on a final link miss. The child has no input observer, so it
uses a read-only, initially empty bytecode namespace in the private
deployment generation. Both link keys bind this import policy alongside
the source identity. The temporary path is independent of those keys.
The WASM path also
reports three other inputs:
wasm-opt's PATH search goes through `toolchain_identity.executable_candidates`;
`tools/wasm_allowed_imports.txt`, which only wasm-ld reads, is a producer-bound
link input, so it keys the final-link cache and the record and the link tool
verifies its bytes; and the runtime WASM generation store is a named product
root, since its members are immutable, selected by the identity the recorded
runtime inputs derive, and its retention ledger is rewritten on every use.
Measurements: [user_compile_latency.md](user_compile_latency.md).

**Refusals.** No record for targets other than native and the default `wasm`
target, for WASM precompile requests,
or for requests that request unrecorded additional products or measurements
(diagnostics, IR, native linked output, snapshots, audit logs), BOLT,
file-naming inputs whose loaders do not report (type facts, PGO profiles,
runtime feedback, capability manifests, sysroots, capability files), `ty`
under the trust policy, external static packages, and any ledger refusal,
racy input, or input that changed during the build. A failed record never
fails the build; `--verbose` prints why no record was written and why a
record did not match.

**Consumed source bytes.** `PythonSourceSnapshot` owns the immutable bytes
used by decoding, AST construction and source hashing. While recording, its
reader scopes a receipt to the one primary open, with before/after descriptor
and pathname generations and lexical selection checks. It preserves ordinary
source-open sharing; unavailable generation evidence refuses reuse without
preventing source parsing. Finite traversal reuses the captured-file iterator
and rejects growth beyond the admitted extent. Source hash consumers bypass
metadata-only memoization while recording. Resolution caches retain snapshots,
and graph validation compares captured content rather than detached text.

A receipt has a monotone process-local identity bound to its recording, process
and thread. Start and completion travel through the same worker fact protocol;
pending, unmatched, duplicate, aborted or crossed-lifetime receipts cannot
publish a reusable record. Only that receipt's primary open is covered. Raw
reads before or after it, another open and other threads remain independent
dependencies. Plain-fork children discard the inherited ledger and establish
their own reporting session while retaining worker-log custody.

Cached text, ASTs and digests report their snapshot's actual immutable buffer
once per recording, including an inherited snapshot used in a fork. The
acknowledgment and publication are atomic under the recording lifecycle lock.
Deduplication lives on the snapshot, with no global strong-owner registry that
would retain temporary source bytes or ASTs.

The ledger unions closed `FileEvidence` obligations: unbound audit reads,
custody captures and consumed bytes. A supplied digest alone is not consumed
proof. Changed generations and distinct digests under an equal token refuse
permanently; later equal observations cannot erase an earlier conflict. Every
consumed row has persistent checksum validation, including an initially old or
cached snapshot. Its checksum never ages into metadata-only trust. The explicit
input facts survive named product-root projection: generated MessagePack leases
are products, but an explicitly consumed source inside their namespace still
invalidates the build. `dx.backend_ir_lease_dir` is the single namespace used by
the producer and projection; transport, scratch selection and cleanup are unchanged.

The frontend admits cached lowerings before filling worker batches. In independent
module layers, only misses occupy slots, and a single remaining miss runs in the
compiler process with the same lowering payload and source-generation check.
The first batch with multiple misses starts the pool. Cyclic groups still
lower serially with each member's facts visible to the next. Each completed
lowering is published before layer integration. [Go's build action](https://go.dev/src/cmd/go/internal/work/exec.go)
similarly checks package dependencies and cached products before admitting work.

The installed manifest operation shares source inventory rows containing only
validated scalar data. The admitted raw manifest generation owns one canonical
release fingerprint, with the existing JSON encoding at the identity boundary.
Executable and runtime observations still validate live bytes or generation
fences. Source-tree enumeration derives portable child names from the admitted
directory prefix and compares closing directory generations. It derives the set
of expected directories from portable manifest names and walks each shared
parent prefix once. The verifier retains each observed directory path for the
closing fence. Hash-only captures consume the bounded extent of a fresh
handle and close it directly. Callers retaining a handle for later consumption
still get a rewind. The lifetime is
the compiler operation, as with [rustc's shared compilation data](https://rustc-dev-guide.rust-lang.org/memory.html).

Wasm runtime admission derives layout facts and any new typed linking obligations
from the same content-verified member bytes. The structural validator runs
while that direct-file observation is held, and the closing fence precedes
cache publication. Repeated admission still hashes each required member in
full. A cache hit streams that verification without allocating a full member
buffer. The output mode selects the members, so linked admission consumes only
the relocatable member while a deployment admission also consumes the shared
member.

Installed native runtime admission derives the whole-file release digest and
the canonical ordered archive-member digest from one bounded payload pass
under the same stable handle. Framing, indexes and padding enter only the
whole-file digest. Both original receipt comparisons remain in force. The
same handle stays open through callable projection admission, and the recorder
binds that read only after the closing mutation fences succeed. First
retention writes the archive to its private stage from the same payload
blocks. The candidate stays private until the signed source, staged closure
and native link facts are admitted. The directory transaction owns durability.
Staged and published member validation and later link reads keep their own
obligations, including the concurrent-winner path. The published archive,
manifest and callable projection enter the build record as consumed, signed
bytes. POSIX generation checks compare the full no-follow metadata token
without opening the file. Windows uses handle ChangeTime. Payload reads retain
their open-handle fences. Link success still requires checking the admitted
generation after the linker runs.

The native retention transaction reports its exclusively created, destination-bound
stage after it admits the public generation. The recorder projects raw observations
beneath that exact retired stage. A stage present at record time refuses reuse.
Explicitly reported inputs and separate reads of the retained members still bind
the record. The recorder also projects the selected checkout-owned scratch
directories. A volume-health probe consumes no entry names. An optional hot-state
binding records its exact absence or the bytes read from that path, so creating
unrelated siblings does not invalidate the build.

**Racy rule.** Except for files proven exclusively consumed as above,
`file_hashing.DIGEST_RACY_WINDOW_NS` (2 s) over
`content_change_time_ns` (ctime on POSIX, NTFS ChangeTime converted to
Unix-epoch nanoseconds on Windows; none fails closed), measured from the start
of the recording process
(`molt.process_birth`: `/proc/self/stat`, `proc_pidinfo`, `GetProcessTimes`).
A long-lived process, such as the batch build server, may hold bytes it read
long before its build began; weakly observed inputs changed since it started
refuse the record. Directory and negative-lookup protections remain intact.
An `rsync -a` keeps an old mtime but cannot keep ctime.

**Check.** The one Rust reader decodes exactly one v19 MessagePack value,
checks its schema and key, and validates published output and product tokens.
It refuses publication residue, then validates recorded directories, probes,
listings and files. A consumed source row checks current bytes through the
stable-file hash owner even when tokens match and after aging. A metadata row
with a changed token and a recorded digest falls back to a digest comparison.
Before returning a hit, the reader scans the distinct output and product
parents again in first-seen order for journals and stages, then rechecks
the file generations. This catches a transaction started during validation
even before any file has changed. Repeated roles for one path ID must agree
on its token. These checks describe the decision instant. The native
launcher retains its separate checks before execution. Malformed records, trailing bytes and retired epochs are misses.
There is no artifact copy or compatibility reader.

The reader validates every parent index, path length and the aggregate
expansion limit before any row lookup. It expands demanded paths into
per-worker storage. An exact, absolute, link-free parent walk can serve
sibling probes during the check. Each leaf still gets its own lookup.
The first observation runs before fan-out. Workers check contiguous ranges,
and the lowest changed row determines the miss. The caller participates.
A missing or unrepresentable record generation refuses reuse. After the
two product fences, native execution retains each product path ID once.

**Trimming.** A hit refreshes its record's mtime at most once an hour; records
unused for a week are deleted, at most once an hour.

## Measured

- On macOS arm64 with Rust 1.100.0, reissuing two historical dependency sets
  with the current writer gave direct median reader hits of 5.21 → 4.48 ms
  and 11.43 → 10.52 ms (32 interleaved samples per side). Missing historical
  paths were excluded. Process CPU and tail times increased in some cases.
  A separate 279-file record from actual compiler bytecode (8,052,811 bytes)
  cut cumulative allocator requests from 18,596,216 to 606,302 bytes.
  Direct hit medians were 3.32 → 3.20 ms across 80 samples per side. A
  same-size edit with preserved mtime missed on the exact path and restoring
  the bytes hit. These probes measure record admission alone.

- macOS arm64, CPython 3.12.15, native dev, matched `bench_calls.py` body edit
  and retained project/cache/output: the first unchanged build after the edit
  changes from 2.334 s to 321 ms. All 20 subsequent ordinary CLI observations
  explicitly hit the record: p50 314 ms, nearest-rank p95 333 ms, maximum 341 ms.
  Source-byte validation is a measured trade: prior steady cutoff p50 was
  281 ms, and this body compile takes 2.978 s against the earlier 2.541 s.
  The new compiler-source prime costs 6.378 s and is recorded separately.
  Emitted output matches CPython, with the same artifact size and digest as the
  previous source-pair result. These observations prove removal of a redundant
  post-edit build, not faster body compilation or the 100 ms/one-second targets.
  Other host/backend cells and WASM performance remain unverified.
- Recording adds bounded receipt/lifecycle state, serialized worker start/end
  events and consumed-byte facts, plus source hashing at publication/replay.
  Replay remains linear in recorded paths plus consumed source bytes; it hashes
  no additional tool/artifact bytes solely for this exception. Explicitly retained
  resolution caches now retain raw source bytes as well as decoded text. Temporary
  snapshots remain collectible. No new process, optimizer, disk cache or
  generated-program work is introduced.
- Sealed witness, macOS arm64, plain linked WASM release build, matched
  blocks against the base commit: an unchanged rebuild took 8.55 s
  (5.83-29.52 s, n=16) and now hits in 0.66 s (0.53-8.09 s, n=16; the miss was
  a shared product-store renewal, since fixed); native stayed at 0.37 s.
  Outputs are byte-identical. Details: [user_compile_latency.md](user_compile_latency.md).
- No-change rebuild through `python -m molt.cli`: 0.155 s, from 32-44 s.
  Before the dispatcher imported each command lazily it was 0.87-1.02 s, and
  copying the binary from a store on another volume cost 1.5 s more. Keying
  the C toolchain custody of an Apple SDK by its `SDKSettings.json` took it
  from 0.43 s to 0.155 s.
- LLVM builds join the record (2026-11-14): the LLVM backend's admitted SDK
  custody already reports every consumed header, library and `llvm-config`
  (6,668 of a record's 13,231 paths), so the refusal of non-default codegen
  backends was unneeded. A no-change LLVM rebuild of a three-line program took
  5.9-7.8 s and now hits in 0.42 s.
- The record holds 5,985 files, 397 directories and 767 probes: 1.3 MB of
  JSON. It held 75,312 files and 17,162 directories (26.5 MB) while the C
  toolchain custody listed all 69,329 files of the Xcode SDK.
- Edits to a runtime Rust source, a stdlib module, the intrinsics manifest,
  rustup settings, a Molt CLI module and the checkout's `.cargo/config.toml`,
  and a new `.cargo/config.toml` in an ancestor, each make the record miss.

## Limits

An unchanged-command record does not accelerate the first build of a different
program. The existing native stdlib content archive can serve an identical closed
job plan across programs. Its producer-owned v2 origin key now selects the exact
generation for bounded installed-consumer export; the
[retained-generation contract](../spec/areas/tooling/0001-toolchains.md#original-emission-and-retained-cache-generations)
owns this transport and its custody. Lowering-row distribution, context-sensitive
misses and actual installed first-build measurements remain separate obligations.

### External inputs and Cargo reuse

An input-record miss and a changed runtime identity do not themselves make
Cargo rebuild. A real dependency-free Cargo reproduction changed an external
header from 7 to 9: the recaptured toolchain identity changed, but Cargo reused
its build-script output and the binary still returned 7. The plan's before/after
resource checks both passed. Publication must not attach the new identity to
those old output bytes.

`RuntimeCargoPlan` therefore pins `CARGO_BUILD_BUILD_DIR` and the matching final
`--config build.build-dir` to a content-addressed intermediate directory. Its
key contains the existing captured executable/wrapper identities, Rust host
and target resources, C resources and output-bearing C environment, final-link
resources, and selected WASI SDK. LLVM's already admitted compiler SDK joins the
same resource custody before compiler identity capture. This covers compiled
host dependencies, target build scripts and nested CMake output through one
authority. The managed final `CARGO_TARGET_DIR` is also pinned through a final
`build.target-dir` override: earlier inline Cargo configuration cannot redirect
published outputs outside their admitted root.
The resolver requires Cargo 1.91 or newer, the version that stabilized
`build.build-dir`, using a guarded probe tied to the captured executable.
Older Cargo can ignore the configuration key, so successful execution alone
would not establish this capability.

The base is `CARGO_BUILD_BUILD_DIR` when explicitly supplied in the incoming
environment, otherwise the managed `CARGO_TARGET_DIR`. The plan retains that
base as `MOLT_CARGO_BUILD_DIR_BASE` when its environment is resolved again.
Molt owns and pins the intermediate layout; Cargo configuration cannot replace
the admitted generation in the child. Resource captures and their cached
content projections are reused: no second SDK enumeration or executable probe
is introduced to compute this key.

LLVM SDK verification, compiler admission and attestation share
host resource selection below the CLI. Header trees follow directory aliases and retain each
regular file's lexical name and resolved content. The live fence checks
directory listings and reselects aliases, including dangling paths that may
later acquire targets outside the listed tree. SDK library facts project the
same observed metadata as the content inventory. Verification and attestation
still check the selected file content. An earlier ten-pair macOS arm64 managed
SDK probe measured file selection alone at 49.9 ms from 61.0 ms and covered
6,113 paths before directory-alias coverage was added.

Rust source, job counts, output paths and unrelated Cargo
configuration bytes are excluded from this graph key. Ordinary source edits
retain Cargo's incremental graph; actual toolchain/resource changes pay for a
fresh graph and its disk storage. Old generations remain ordinary development
artifacts under the selected build root, subject to its cleanup and custody.
Python-generated tables use the captured interpreter digest as a separate
build-script environment signature, so interpreter drift invalidates their
generators without selecting a fresh graph for every Rust dependency.
Apple deployment controls belong to the same C input authority: with metadata
suppressed, a real explicit-host Cargo control otherwise reused a stale
build-script result after changing `MACOSX_DEPLOYMENT_TARGET`. The macOS, iOS,
watchOS, tvOS and visionOS controls are scalar inputs, not SDK search paths.
Effective generator selection is pinned to an absolute lexical entrypoint after
Cargo configuration merging and before identity capture. Relative selectors and
PATH entries retain their operation-directory meaning when build scripts run
from a crate directory; virtualenv aliases and directory-symlink traversal keep
their executable semantics.

Queued Cargo compilation captures this generator as a contextual prerequisite,
independently of the proof launcher's site-enabled interpreter. Command and
lane declarations identify runtime-generation work; reviewed
compiler-only operations avoid the generator inventory and its probes. An
undeclared compiling Cargo operation retains conservative generator custody.
The lease owns both final outputs and the intermediate base. Its runtime-WASI receipt
validates transport and canonical argv; the executing runtime driver resolves
and verifies the actual resource generation through `RuntimeCargoPlan`. Receipt
shape alone does not prove external resource freshness.

This is development/build-time work. It adds no checks, interpreter dependency,
storage or startup work to emitted programs. It establishes freshness of
captured inputs, not target-version Unicode semantics or native errno policy;
those remain V1-22/V1-23. Bare Cargo retains its documented dependency model.

- Inputs on a network filesystem whose clock is behind this host's can pass
  the racy rule; git, ninja, make and Cargo share this limit.
- A process that writes the output while the build that publishes it runs
  can leave a record of the wrong bytes, as with make and ninja.
- Process-pool workers keep the system temporary directory; no worker code
  creates temporary files today, and one that does refuses the record.
- The publication lists the output's directory for its own journals, so the
  audit hook's listing of that directory is custody. A reader that depends on
  the entries of the output's directory must report the listing explicitly, as
  the import topology does; explicit reports are never excluded.
- Read-back of a fresh product outside the named product roots and the declared
  output remains an input and may conservatively refuse the record. Such a
  producer must use existing product custody; audit events cannot prove it.
- The audit hook is a backstop for named-path reads, not a complete dependency
  protocol for arbitrary descriptor I/O. Integer-descriptor opens and directory
  listings carry no pathname; relative `os.open(..., dir_fd=...)` audit events
  omit their directory descriptor. A semantic reader using these forms needs
  explicit input authority before that path can claim early-cutoff coverage.

## Review history

The first prototype collected inputs at the end of the build; an adversarial
review found 13 gaps, which the read-time ledger closed. A second review found
six ways to serve a stale binary: excluding the custody root and the output's
parent dropped reads under the checkout (`.cargo/config.toml`); tokens taken
at record time could postdate the bytes a long-lived process held; forked
workers lost their reports; tool selection recorded only the resolved
program; stat probes raise no audit event; and an artifact store that shared
an inode with the output could be corrupted in place. Each has a regression
test. The review also showed the output name and directory change the binary,
which removed the artifact store.

The 2026-11-30 native migration review checked effective bundle arguments,
failed archive startup hooks, product and Git-family closing fences, capacity
selection, strict wire framing and nonblocking metadata reads. The source
contract below incorporates those repairs.

## The native launcher answers an unchanged build (HF-250)

`molt` is the native launcher `runtime/molt-launcher` in the checkout and in
platform wheels (setuptools-rust builds it into the environment's scripts
directory, in the Cargo target `molt.dx` selects). The environment launcher
checks the record before Python starts. Release bundles check it after live
bootstrap admission and before starting the final compiler:

- The key is the SHA-256 of `KeyMaterial`: the arguments that select the
  output, the working directory, the
  environment sorted by name bytes (without terminal-session names, the
  registry's output-neutral names and the handoff), the canonical launcher
  path and file generation, the launch mode, the selected interpreter, the
  admitted bundle generation where applicable, and uname with the CPU identity.
  Python never computes it. Configuration and consumed source/tool facts are
  recorded inputs. The launcher reads the `build` command line against the
  build grammar (`build_arguments.rs`, from a table that
  `tools/gen_environment_registry.py` renders out of the build parser). An
  option that changes nothing but printed text (`--quiet`, `--progress`,
  `--headless`: `BUILD_PRESENTATION_OPTIONS`) is not in the key, and its
  value must be one of the parser's choices. Every other option is keyed in
  one spelling, so `--out-dir=out` and `--out-dir out` are one request.
  `--verbose` is keyed: it selects the link policy. The record holds no
  presentation: the launcher reads `--quiet` from the request in front of
  it. The reader is strict. An abbreviated option, clustered short options,
  a value that starts with `-` or a value outside an option's choices gets
  no record, and Python parses the request. A different installation or a replaced launcher cannot reuse
  another generation's result while its old input files remain present.
- The record lives at `<compile cache>/build_records/v19/<xx>/<key>.rec`. The
  launcher projects `default_paths.user_state_location("compile-cache")`;
  Python writes only where its own selection names the same path. A family
  binding is admitted against its exact schema, durable volume/file identity,
  current writability, configured capacity and directory responsiveness before
  replay. Positive and negative Git selectors, binding observations and the selected root are
  fenced again before a hit. Native checks that cannot prove admission decline
  replay; the ordinary build retains DX's full diagnosis and capacity policy.
- The Python writer and Rust reader share the generated types from
  `runtime/build_record_schema.toml`. Its digest is in every record and key.
  The same generator projects publication names into a stdlib-only module,
  so publication and bare-CPython tools do not import the record codec.
  A record interns its paths and stores up to 16 MiB of products, files,
  directories, strict lookups and listings. Import listing rows come from the
  same directory read that validates the consumed import facts.
- Nothing that changes observed files runs inside a recording. The scheduler
  of the cache budget and of checkout maintenance reads the controller record
  and then touches it; inside the recording the ledger saw its own input
  change and refused the record, and the next unchanged build ran in full.
  Such work passes through `build_record.after_record`. The work belongs to
  the one scope that records. That scope ends when the record is written or
  given up, and each held item then runs once, in order. An error in one item
  does not stop the others; the first error is raised after the last. A build
  that records nothing, such as a library build, a refused request or a batch
  server request, runs the work at once in that request's environment.
- The check (`molt_launcher::record::check`) is the one reader. It verifies the
  output and product tokens, refuses a publication journal beside the primary
  output or any product,
  then checks input rows over up to eight threads; the lowest changed row
  names the miss, and later rows may be skipped on a miss. Output and product
  generations are fenced again at the decision. A record published more than
  a day ago is a miss, allowing the ordinary build to schedule maintenance.
  Age is the wall-clock difference from the stamp. A stamp later than now is
  a clock fact, not age: a clock that stepped back since the write (a VM host
  sync, NTP) keeps the record current. A stamp more than a day ahead is a
  wrong clock at write time and is a miss, or it would never come due
  (HF-1118).
  An environment-launcher hit returns the structured result or prints the
  success line when visible, renews the environment use stamp at most hourly
  when present, and starts no process.
  Record mtime renewal retains its admitted regular-file handle; use-stamp
  renewal opens nonblocking without following a symlink and fences identity.
  Replacing a pathname with a FIFO cannot block either renewal.
- A POSIX bundle build runs the embedded bootstrap to verify its release
  manifest and inputs, select the dependency environment, and complete
  `uv sync --check`. The launcher reads one size-bounded, schema-bound frame
  from its private channel and observes the bootstrap process. Replay requires
  a complete frame and a successful bootstrap exit. A descendant retaining a
  copy of the channel cannot extend admission or prevent an incomplete frame
  from being refused.
  The bootstrap stays read-only. The final POSIX compiler uses an explicit
  isolated bytecode prefix under the selected dependency environment. A
  record hit starts no final interpreter and creates no bytecode directory.
  The cache shares the environment's lifetime and trust boundary. Redirected
  roots are refused. Windows keeps read-only imports because a shared
  CPython prefix drops the drive letter. Binding hashes the cache at record
  capture. It cannot attest to a replacement between import and capture.
  The response carries the generation, final interpreter, arguments, working
  directory, and effective environment. The same Rust record reader then
  keys the effective compiler operands and coordinates, then checks the
  recorded dependencies.
- A keyed record miss execs the selected compiler Python with
  `MOLT_BUILD_RECORD_HANDOFF`: the key, the record path and the miss.
  `molt.cli.__main__` takes it before Molt starts a child. Python's own site
  hooks run earlier. The hook reports its source digest and search paths before
  and after setup. The request binds argv and environment, and the executed
  module ledger binds the guard and its imports. The guard must leave the process unchanged. An unobserved import or
  a failed selected hook refuses recording. Shadowed files are probes only. The
  launcher supplies the handoff only to the final compiler process. Python
  records the first configuration lookup and the resulting build in one ledger
  which refuses conflicting observations.
  The scope binds Python's startup paths and declarative site files. Unreviewed executable
  startup extensions and import archives require a full build because they
  can execute before recording begins. Admission refusals run the ordinary
  compiler without a record handoff. `--verbose` reports the reason for a
  miss or refusal.

`molt run` sends the selected file or module and the effective build arguments
to its installation's launcher. On a hit the structured response carries the
same consumer and product family the build reported under its publication
fence. On a miss the build resolves the entry, resolves imports and publishes
the product family. The wrapper checks that the requested native image, JIT
image or Wasm deployment belongs to that family before invoking it. It does
so with the build's publication facts alone. The compiler child starts with
the compiler's source path and caller-selected Python paths. The guest retains
the runtime's existing project search paths.

Direct Python builds, the batch server and source-only Python environments
without a native launcher run the full build. Windows takes the full build
path while the stat-token and realpath ports remain open under HF-1040.

Before the 2026-11-30 admission repairs, 20 interleaved unchanged builds per side
on macOS arm64 through editable-install
venv launchers used `--verbose`,
Cranelift dev, and CPython 3.12.16 as the baseline launcher interpreter. The
five-import program (`os`, `sys`, `json`, `re`, `collections`) went from
421.78 ms to 16.17 ms median wall time, from 728.54 ms to 24.74 ms p90, and
from 280.16 ms to 35.80 ms median CPU. The highest measured peak RSS fell from
49.10 MB to 6.37 MB. Load averages were 49.7 to 49.2. A separate kernel
process observation counted one exec in the baseline and zero in the
candidate, with zero forks in both. The candidate median exceeded the 10 ms
target by 6.17 ms under that load. These retained measurements do not qualify
the repaired launcher or release-bundle latency. An earlier 468,515-byte record had 4,047
runtime-source checks among 5,175 file checks and hashed 436,399 bytes in 44
checks. The final reader avoids following each non-link again during listings
and reuses its path buffer when walking a lookup's components.

## Sealed native image reuse (HF-908)

The Rust `--image` object path can now stop at the current provider image.
Resolve and seal on every invocation. The plan that supplies the lowerer also
supplies the key, including capture digests, module roles and paths, absent
and excluded names, entry, store and target version. External text decoders
without a bound capture, incomplete plans, relative stores and incompatible
emission modes take the ordinary path. This assumes lowering consumes only
the selected providers. If a solver answer influences a body, bind that
answer before admitting reuse.

The speculative lookup never constructs a compiler. The semantic request
binds raw native settings. Only a successful standalone build can record an
answer for them. For native tuning, the key also binds Cranelift's detected
host features. Invalid codegen settings must leave earlier source refusals
intact. A valid program still reaches ordinary codegen validation on a miss.

The existing [standalone object](discovery_value_flow.md#standalone-object-reuse-hf-908)
producer owns both compiler identity and object validity. A small record in
the same bounded store points to its object and carries four reporting counts.
Eviction of either entry requires ordinary work. A hit avoids lowering, program
assembly and the function walk. Both paths validate runtime inputs, stage
output, recheck the search and publish exclusively. Only successful publication
can create the record. The [independent reader](optimization_evidence_registry.md#zerolang-as-an-independent-reader)
still consumes actual addressed bodies. A native hit cannot answer a request
for those bodies. This implementation uses Molt's own types and store.

On Apple arm64, 40 interleaved warm pairs against `5cb6e5c54f` had a pooled
median of 118.02 → 69.63 ms and p90 of 127.35 → 73.96 ms from backend
process start to exit while other tests ran. Each program
had one priming run, one warmup and eight measured runs per arm with separate
managed stores. Both arms hit the object cache. Every object matched byte for
byte. Median peak RSS fell from 35,640 to 23,200 KiB. The new
restore phase includes checking
the loaded compiler and reading the object, about 41 ms on these inputs.

| Program | Median ms before → after | p90 ms before → after |
| --- | ---: | ---: |
| hello | 116.19 → 69.09 | 117.76 → 73.39 |
| imported function | 117.23 → 69.39 | 120.13 → 72.39 |
| loop | 117.45 → 69.19 | 121.37 → 73.16 |
| bench_fib | 119.07 → 68.46 | 124.93 → 77.25 |
| import chain | 126.71 → 72.64 | 134.37 → 74.06 |

These are small dev-fast backend runs. Compiler build, link and guest time
are excluded. Separately, twelve linked native executions matched CPython
3.15.2 on status, stdout and stderr, including provider replacement, removal,
package shadowing, recovery and damaged store entries. General CLI builds,
changed-image partial reuse, larger applications and Wasm remain open.

### Retain the verified compiler across independent image builds (HF-908)

A single `--image` request still ends at EOF and returns the original report.
A build owner can instead start `--image --stdio` on a host that can observe
its loaded compiler (macOS or GNU/Linux). Send one compact JSON request per
line. The bound `MOLT_BACKEND_STDIN_REQUEST_LIMIT_BYTES` includes the newline.
Read the flushed reply before sending another request. EOF between requests
ends the session. A partial or oversized frame ends it with an error.

The reply's `status` identifies the publication boundary. `published` carries
the build report. `failed` carries an error and a report when available.
`published_with_error` means the exclusive output already exists but a later
step failed. A client that loses the reply must check output custody before
retrying. It cannot assume that nothing was published.

The process owns the verified producer, worker resources and captured settings.
Change settings by starting a new process. Every request has its own source
session and solver. It rechecks runtime callable inputs, including after
a previous failure. Even a cache hit must pass the source and provider fences.
The first observed change to the loaded compiler retires it for every reader.
There is no second graph or history of previous applications to invalidate.

On Apple arm64 at parent `bcc3c35b07`, one dev-fast compiler seeded all 77 core
benchmark inputs in separate processes. For the 62 admitted programs, one
warm pair per file alternated execution order. Process per request versus one
live compiler took 56.71 → 15.46 ms median and 61.80 → 18.44 ms p90. Objects
matched byte for byte. The other 15 had identical refusals. These are backend
times through publication, excluding compilation of the compiler, linking
and execution. The public CLI and Wasm still need separate qualification.

Retaining a process also retains allocator capacity. In a separate sequence,
five refused orders ETL solves followed by a small build left about 699 MiB
resident. The macOS allocator reported only 206 KiB of live allocations in
its default zone. A build owner can close the stream to return the process
footprint. Measure idle and peak memory independently of response time before
adopting a long-lived session for large graphs.

### Sealed source work before the switch (HF-938)

An image request stops at a failed seal or a changed provider. After a
successful seal, an unresolved import can prevent publication while each
held source still has a well-defined lowering. This relies on the current
by-name global reads, frame-observing imports and empty fixed layouts. A
specialization that consumes a solver fact must establish that dependency
before lowering the affected body.

The plan keeps source units in provider order, apart from namespace
portions and refusals. A clean object hit skips the entire source pass.
On a miss the compiler pool uses the existing CPU and memory budget.
Workers lower independent sources. One ordered fold assigns tuple
temporaries and appends functions. The first failure discards the provisional
assembly. Subsequent workers can check the full remaining range, dropping
successful bodies immediately. An unwind during source work becomes a
module-attributed `internal_fault` on unwind-enabled builds. A blocked plan
cannot restore an object or publish rows. `source_attempts` counts actual
source visits, including failures. Namespaces count only toward `modules`.

On Apple arm64 with the dev-fast compiler at parent `902829aca8`, the
previous ETL and SQLGlot requests stopped at 648 and 675 import refusals.
Replaying those inputs reached 419 and 503 sources with the same ordered
refusals and no additional lowering errors. Serial lowering took 2.64 and
4.06 seconds. The bounded pool with a CPU limit of eight took 1.46 and
2.19 seconds. These are single observations. The four-request stream,
including two failures before sealing, took 10.88 seconds with the old
early return, 17.11 with serial checks and 14.46 with the bounded pool.
Peak resident memory rose from 935 to 1,126 MiB over the old
early return. This buys diagnostic coverage. The public CLI switch still
requires resolved imports, judged TIR and successful publication.

### The Rust schedule owns reachability and work estimates (HF-982)

Protocol 66 stops sending named direct edges to the CLI. The lowering
schedule already groups import cycles and shares their transitive premises.
The compiler marks each seeded component with one bit per entry or support
role, then reads its existing closure once for all those roles. Roots win
over closure membership within the same role. A module can be a root for
one role and a dependency of another. Independent modules in a wave stay
separate. The direct request union includes support roots and non-job
providers before the native catalog checks custody. Entry execution alone
does not request an import.

The scheduler receives one estimate per admitted source from the raw
capture size and direct provider count. A refused source has a runtime
stub, a checksum and a singleton premise, with no scheduling cost. Missing
jobs fail admission. Build recording and publication still check the source
generation independently. The CLI no longer builds either direction of
the direct graph or predicts costs. Transitive premises remain necessary
for scoped cache keys and downstream optimization. The image compiler
continues to use held inputs without this wire projection.

In an arm64 macOS dev-fast comparison against `18fba784ae2d`, the orders
ETL revision scheduled 388 sources and had 2,438 direct edges. Its JSON
response fell from 5,816,360 to 5,789,411 bytes excluding the newline.
An independent traversal of the previous edges reproduced the three
roles and 387 requests. The raw byte lengths and direct counts reproduced
all costs. Four requests with a cycle, independent imports, overlapping
roots and an entry change also matched, including a small response that
grew by 14 bytes. These measurements establish the transfer of graph work.
End-to-end build time and the public CLI switch remain open.

## Next

1. Stage-level cutoff: the runtime and backend identity checks (13 s of a warm
   build) reuse the ledger to prove by stat that nothing changed.
   Their source half comes from Cargo's own per-unit outputs
   ([Cargo input authority](cargo_input_authority.md)).
   Developer LLVM backend admission captures the SDK resources and their live
   generations before selecting a stored compiler. A stored compiler uses its
   own artifact and capability receipts. A source build runs any deferred SDK
   compile-link probe before starting Cargo and checks the plan again afterward.
   Full SDK verification and release attestation keep their existing proof.
2. Runtime tables use pinned Unicode data selected by the target Python version;
   native errno uses target headers with CPython's conditional publication
   policy. Rust artifacts have no build-Python dependency; explicit source
   generators and differential oracles retain development-side Python custody.
   Unicode generation consumes every pinned CPython source cohort member,
   including pending versions, independently of guest target admission. Pure
   descriptors use complete `(major, minor)` coordinates; runtime and C-API
   consumers select only registered guest targets. Missing C-API providers and
   unsupported targets report the existing `SystemError`, while out-of-range
   code points retain their false predicate result. Source facts do not admit a
   guest version or establish target qualification.
3. A directory the import resolver lists is a full listing row in a v19
   record, so a new log or editor file beside the entry is a miss (stricter
   than the resolver's projection, which the v18 replay checked). Recording
   the projection it used (its module candidates) as plain rows returns that
   precision, as Bazel's `GlobValue` cuts off (HF-938 R4).
   Executable search already does this (HF-976): it records each probed name,
   absent or found, never a directory. A compiler generation runs by absolute
   path from a content-addressed directory, so publishing a sibling
   generation no longer refuses the record. A build that starts within the
   2 s racy window after publishing its compiler still cannot record it:
   `exec` is an unbound read of the new file. One extra unchanged build pays
   for that (10.15 s, then 0.28 s, SQLGlot on Linux arm64).
4. Recent source edits now record through consumed-byte evidence. Remaining
   weak metadata inputs keep the conservative window until their actual
   consuming authority can prove a stronger contract; filesystem precision alone
   does not justify relaxing it.
