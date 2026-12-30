# Native stdlib constituent object reuse

The shared stdlib archive remains the reachability, runtime admission and final
publication authority. A program-key miss first looks the archive up by its
content: an unchanged partition transfers whole. Otherwise only incompatible
constituent objects compile, and both admitted and newly emitted ordinary
objects pass through the existing native archive validator/assembler and
archive publisher.

## Checked results across application objects

The application archive planner specializes its target-specific terminal TIR
before assigning definitions to workers. A private clone can return a scalar
on success when every incoming reference is a direct call whose normal
continuation dominates every use of that scalar. The original Python entry
keeps its published machine ABI.

Each participating worker receives the clone's origin and a commitment to its
terminal body, target and linkage. The defining worker checks its body bytes
and derives the successful return carrier again. A consuming worker checks
each incoming call against its own terminal control flow. Both bind the same
hidden, content-addressed symbol. A stale provider or a missing exception
observation fails worker admission. Shared-stdlib constituents continue to
use the independently closed source inputs below.

## Closed native object inputs

`NativeBatchObjectJob` carries its module context inline. `close_dependencies`
uses `NativeBackendModuleContext::object_dependencies` to select all definitions
and the generated defined-function reference edges, including indirect calls,
name-taking constructors and task targets. DFE, native object dependencies and
provider closure share `visit_function_reference_targets`: generated opcode roles plus
compiler-owned GPU descriptor body identities. In particular async targets and
GPU bodies cannot pass provider closure while depending on application code;
ordinary guest strings remain data. The visitor borrows ordinary target names;
closure checking allocates only for violations, and DFE filters external names
before cloning. No per-function temporary reference set is constructed for
object projection or closure checking. Descriptor parsing runs only in functions
that publish GPU metadata and reuses the existing descriptor authority.
Canonical callable metadata adds
escaped callable targets; an application job also includes its resolver and
module-registry symbols. It retains exact external/import decisions for those
names. There is no body-only key and no whole-program context path to consult.

`project_object_dependencies` owns the projection of all eight context fields:
partition-source chains, function arity, return presence, closure membership,
task kind, task closure size, leaf membership and complete native linkage ABI.
The ABI includes source signature, parameter custody, machine parameter types
and return carrier. An exhaustive struct destructure requires new context
fields to receive a projection policy. The worker consumes exactly the context
that is hashed, rather than computing a smaller key over a larger live graph.
There is no additional opcode classifier or guessed companion-symbol rule.

The object input digest binds the complete named MessagePack job (including
ordered FunctionIR, extern declarations, literal bits, profile and target) and
the canonical versioned FunctionIR contract. The job carries the native-worker
settings (`NativeCodegenEnvironment`): backend selection, code generation
controls and the SHA-256 of the admitted runtime entries. The digest also binds
every field of the admitted shared-stdlib compiler manifest except two that name
the whole program: `cache_key` and `cache_variant`. The
compiler is named by the code that executes the job, not by how it was built
(see "Executing compiler identity").

The runtime's bytes are not an input. An object imports runtime entries by name
through relocations. The compiler contains the layouts, constants and entry
signatures that an object uses, so the executing compiler identity binds them.
The admitted entry set is the one fact a job reads about the selected runtime.
A runtime edit that keeps this set and the compiler therefore keeps every
object, on the native and WASM routes. The program link still binds the exact
runtime: `cache_variant` stays in every whole-program key.

The program context (entry module and
stdlib module set) only selects the functions of each job and never reaches the
worker, so it stays out of the object digest; whole-program keys and the archive key
bind it. An import that leaves a constituent's closed job unchanged therefore
keeps that object. Adding another retained body from the same source can change
the batch and require recompilation, even when its existing bodies did not
change. The effective Cranelift target/shared/ISA flags plus host TIR SIMD
facts are additional inputs. LLVM builds bind the host triple, CPU and features
used by its target-machine owner. Transport paths and timestamps are never
content identity. The existing CLI runtime-codegen binding still owns file
verification and worker environment inheritance; constituent reuse does not
relax or replace that admission.

## Executing compiler identity

An admission fingerprint names how a compiler was built: its sources, Cargo
plan and installation. A persistent product depends instead on the code that
runs. A byte-identical compiler at a new installation or source fingerprint
(a test-only edit, a relocated store) once invalidated every TIR body and
native object (HF-976).

On Linux GNU (`molt-ir::backend_product`), the backend hashes the images it has
mapped: the executable through `/proc/self/exe`, every loader dependency that
`dl_iterate_phdr` reports, and the vDSO. Each image's `/proc/self/maps` inode
must match the file whose bytes are hashed; an executable mapping outside the
loader's census, `LD_AUDIT` or secure-execution mode makes the identity
unavailable. That loaded-product digest names the TIR cache namespace and
replaces the compiler fingerprint in the constituent manifest
(`executing_backend_product`). The digest is computed once per process; before
publication the backend re-checks the loader epoch and each image's file stamp.
A native worker receives a stamp token for the parent's images, refuses a
different loaded image and uses the parent's constituent cache. The request
manifest still carries compiler provenance to link admission.

Per-function products key by the backend's codegen projection, not the whole
request identity. The shared stdlib reuse entry (`MOLT_STDLIB_CACHE_KEY` and
its manifest) selects a whole artifact and names compiler provenance; one
body's terminal TIR reads only its preterminal body, the callee facts that
`FinalizationCalls` records and the codegen settings. The daemon's
whole-artifact cache keeps the request identity.

On macOS (`backend_product/macos.rs`), dyld owns one image namespace: index 0
is the main executable, named by the kernel's vnode path, and every loaded or
inserted image appears in dyld's list. A file-backed image is attested by
comparing its mapped Mach-O header and load commands, which dyld maps
read-only from the file, with the same extent of the architecture's file
slice; its file bytes are hashed. Shared-cache images contribute the cache
UUID and their install names.

Hosts that cannot establish the loaded image (Windows today) keep the
per-installation TIR namespace and bind the executing backend file's SHA256
and the compiler fingerprint. Each host needs its own enumeration and
attestation before it joins.

## Linkage carriers

Before partitioning, the backend freezes one native linkage ABI row per
defined function (`NativeBackendModuleContext`). The source signature and
parameter custody come from the `FunctionIR`. The machine carriers (parameter
carriers and the inferred return type) come from the function's TIR lowering
and its value-range and representation facts, so they are a pure function of
one `FunctionIR` contract and the backend code.

The carriers live in the backend binary's TIR cache namespace
(`molt-passes::tir::cache`), keyed by the function's contract digest
(`linkage_carriers.rs`). An unchanged body costs one digest and one verified
read. A changed body has a new key; its row is computed on the request's
compiler pool and published. Compilation diagnostics bypass this reuse, as they
bypass every other backend cache. Go's build cache serves an unchanged package
by its action ID in the same way.

Before this, every build that reached the backend lowered every defined body,
the unchanged stdlib included: 5.6 s on one thread for a 91-line asyncio
program (3,612 functions, 3,592 of them stdlib). Reuse takes 0.24 s. In an
interleaved comparison of the same edit-rebuild (macOS arm64, load 9-11,
three builds each), build CPU fell from 22.5 s to 17.2 s and wall time from
27.8 s to 21.7 s (medians). Computed and reused rows link byte-identical
binaries, and computed rows hit all 171 constituents published from reused
rows.

## Stable bounded batches

Stdlib batching first groups functions by their existing exact `source_file`
identity. Missing source metadata forms one group; it is distinct from an empty
source path. Each group orders symbols by a domain-separated SHA256 and starts
with one radix bucket. A bucket splits on further hash bits only when the
existing function-count or operation budget requires it. Siblings never absorb
overflow from another bucket. Source groups and symbols are ordered
deterministically, independent of input traversal. No new module classifier or
worker scheduler is involved.

Adding an unrelated source cannot change existing compilation units. A budget
change can change batches, and a reachability change can split or coalesce
buckets within its source group. Keeping sources separate can increase cold
worker launches in exchange for avoiding cross-source recompilation. A single
oversized function remains one compiler input under the existing megafunction
authority.

## Module production versus application reachability

Source grouping does not yet establish independently compiled modules.
`prune_and_partition_native_stdlib` eliminates unreachable functions before
forming cached stdlib jobs. A source group containing `f` can therefore become
a different object containing `f` and `g` after an application-root change.
Published Python functions may already both be rooted by their initializer;
this cost applies when the retained body set actually changes, not to every
additional attribute call. Frontend native-support slicing also removes
definitions and imports before lowering. The backend cannot reconstruct a
complete provider module from those sliced inputs.

The existing frontend producer now carries a required `ModuleBodySelection`:
`complete_source` or `native_support` with nonempty canonical binding roots.
Discovery, source-scan merging, AST selection, scoped lowering, worker transport,
and persisted scan/analysis/lowering records consume this same selection.
Application import requests may still supply optional support roots; admission
converts them to the typed selection. An absent serialized selection is never
interpreted as complete source. Current cache schemas reject retired records,
and lowering replay checks the selection against the request before decoding
function bodies or refreshing the record. A support selection containing every
definition still differs from complete source: it removes unrelated imports,
top-level statements and decorators.

This is source-production authority, not a certificate that every body is
target-lowerable or that the resulting provider closes over its dependencies.
It adds no body retention, new process, filesystem object, optimizer or object
cache. Record identity changes once with the schema; steady-state selection
comparison is proportional to the selected roots. The next migration must
transport the admitted lowered module inventory and its existing reference/ABI
dependencies before partitioning. Only then can application reachability select
final sections without changing the producer inventory. V1-07 remains open;
the typed selection alone establishes no compile-time or reuse improvement.

The intended boundary is one admitted, closed module producer independent of
application export selection, with application roots selecting final sections.
Reuse the existing module payload, projected ABI, reference edges, object cache
and linker; no body-only cache key or second compiler pipeline is needed.
This follows [rustc's separation of stable module units from volatile instances](https://doc.rust-lang.org/nightly/nightly-rustc/src/rustc_monomorphize/partitioning.rs.html)
and [ThinLTO's separate module summaries and cached backend work](https://clang.llvm.org/docs/ThinLTO.html).
Neither mechanism permits reuse after a consumed body, signature or imported
dependency changes.

Moving the current elimination pass alone would change admission. Provider
closure validation rejects references to application-defined functions, even
when the referring body is uncalled. The application resolver currently also
consumes the incoming body set. Retaining more bodies can introduce new
resolver roots, unavailable intrinsics or code that is not lowerable on the
selected target. A complete migration must supply target-lowerable closed
provider units first, derive resolver and feature demand from the application
reached view, and migrate both partition/externalization producers together.
Module initializers and published/address-taken functions remain real roots.

The decisive witness uses one unchanged provider with `f` and `g`: applications
selecting `f`, then `f` and `g`, must reuse its object while producing correct
outputs and final symbol sets. Body and ABI changes must invalidate reuse;
dead unavailable-intrinsic and provider-to-application edges must preserve the
declared admission boundary. Verify actual native linking and the distinct
LLVM/WASM export/table contracts before expanding the claim. Measure cold
lowering, object count, memory and disk costs alongside warm reuse: eagerly
compiling all source modules or emitting one process/object per function is
not an accepted substitute. This producer migration remains open under V1-07.

Even zero- and one-body archives use this same path. An empty partition emits
one real native object containing the ABI anchor. The former direct-only
stdlib compiler path is removed.

## Archive reuse by content

The archive key binds the program (its entry module and stdlib module set),
because the CLI must find the archive before any backend work. Two programs
with the same stdlib partition therefore had different keys, and each new
program restored all constituents, assembled the archive and copied it into
the cache: 67 MB written three times for a 91-line asyncio program whose 171
constituents all hit.

The archive is a pure function of its ordered constituent inputs. Each input
key already binds the complete job, the program-independent manifest, the
executing backend bytes and the effective ISA (see "Closed native object
inputs"). So the backend first plans the constituent jobs and hashes them
(`PlannedStdlibArchive`, 0.23 s for 3,592 functions), then derives the
archive's content key from the ordered input keys
(`StdlibObjectCache::archive_key`). A content-addressed generation lives in
`<cache>/native-stdlib-archives-v1/<content-key>/stdlib.a` with the shared
sidecar contract: the key sidecar holds the content key and the manifest
sidecar the program-independent constituent manifest. When it is present and
admits, it transfers whole to the build path, which records the program's key
and manifest: no constituent admission, no assembly. Otherwise the plan
assembles, and the new archive publishes to both the content entry and the
program entry. Go's build cache serves an unchanged package archive by its
action ID in the same way; the program entry stays the CLI's lookup key, as
Go's action ID maps to an output ID.

Every archive transfer is a platform copy
(`molt_artifact_publish::copy_file_atomically`, Rust's `std::fs::copy`): a
copy-on-write clone on APFS, btrfs, XFS and ReFS writes no data, and other
volumes copy in the kernel. A transfer verifies the private copy against the
source's recorded digest before it replaces the destination; a mismatch is a
miss, as for any archive admission. That one read also leaves the copy's pages
cached for the CLI admission and the linker. A clone is a new file, so its
first read goes to disk: on the USB build volume that read costs about 1.8 s
for 67 MB, against 3-5 s for the writes it replaces. Sidecars of a transferred
copy record the verified digest instead of hashing the copy again.

Interleaved A/B, macOS arm64, the 91-line asyncio program as a new program
(new entry module) each build, warm constituents, `MOLT_BACKEND_DAEMON=0`,
host load 8.7-18.3 (four builds per arm): wall 23.2 s to 16.2 s and CPU 16.05 s
to 14.89 s (medians). The stdlib step fell from 0.9-2.9 s of constituent
restore plus 2.5-4.5 s of publication to 0.23 s of planning plus 1.8-2.0 s of
transfer. A content miss with warm constituents (the content store moved
aside) kept its wall time (23.4 s and 23.35 s); constituent admission fell from
0.9-2.9 s to 0.02 s. An edit of one program in one output directory reuses the
build path as before (13.8 s and 14.9 s). Every archive in these builds, cold,
transferred or assembled from mapped constituents, is byte-identical
(sha256 `181e8f015a7d259c...`).

## Admission and publication

The canonical archive and sidecars live in
`<cache>/shared-stdlib/<archive-key>/stdlib.a`. Content-addressed archives
live in `<cache>/native-stdlib-archives-v1/<content-key>/stdlib.a` with their
own lock stripe. Constituent generations live in
`<cache>/native-stdlib-objects-v1/<input-digest>/object.entry`, independently of
an archive generation. Persistent bounded lock stripes in `<cache>/locks/`
serialize each archive or constituent generation across publishers, readers
and retention. Explicit standalone archive paths retain their adjacent
publication lock. Compilation workspaces belong to guard or suite scratch;
only immutable entries and their publication stages live in the cache.
`MOLT_STDLIB_OBJ` names the archive the build links: the canonical
`<cache>/shared-stdlib/<key>/stdlib.a` store entry, linked in place, or a
standalone path that a `--no-cache` or standalone request owns. A build that
misses the entry takes its producer stripe and checks again before it
compiles, so concurrent builds compile one archive; Rust reuse admits the
published generation under its cache stripe. The CLI renews the entry on each
use, and shared-stdlib entries carry the eviction reader grace
(`GENERATION_STORE_IDLE_SECONDS`), so a byte budget cannot evict an entry a
build renewed. No build copy exists: an unchanged rebuild reads no file the
previous build rewrote, so its build record holds and the no-change rebuild
takes the fast path.
A single atomic constituent envelope retains
schema, input digest, output digest, exact length and object bytes. Publication
uses `molt_artifact_publish`; object validation uses the same target/format
contract as archive assembly. There is no separate sidecar generation to mix.

Only a missing generation is a cache miss. Malformed content, digest mismatch,
I/O errors, publication failures and divergent outputs for identical inputs
return errors. Admission verifies a constituent under its lock and keeps a
read-only mapping of it (`MappedObject`); archive assembly reads the object in
place, so no private copy is written. Publication never edits a generation in
place. On POSIX a mapping keeps its generation's bytes when retention unlinks
the entry; on Windows retention cannot delete a mapped entry until assembly
drops the mapping (not yet run on Windows). Cache errors never silently fall
back to compilation. Standalone backend invocations
without an admitted compiler manifest explicitly report reuse unavailable and
use the same compilation/assembly path.

Each archive miss reports object hits/misses, reused/emitted bytes and admission,
codegen and assembly time through the existing backend log stream. Measurements
must include cold process count, budget utilization and total wall time as well
as warm reuse; no throughput claim follows from cache counts alone.

Native batch failure artifacts now retain a self-contained replay job. No
external module-context file or path rewrite is needed after temporary cleanup.

## Environment custody

`src/molt/backend_environment.json` is the membership authority shared by CLI
cache variants, daemon request reset/forwarding, and native batch jobs. It replaces
both handwritten environment lists. Common pass controls, native emitter controls,
runtime callable content identity, and selected compiler identity are serialized
in each job with unset and empty values kept distinct. The worker verifies its
inherited settings before emission; replay artifacts record required values and
null removals. Runtime callable bytes are admitted by the existing digest owner.

The embedded catalog participates in every backend source fingerprint, including
native and WASM binary admission. Its Python reader and catalog also participate
in the broad CLI tooling fingerprint; backend configuration does not enlarge the
frontend lowering semantic scope.

Compilation dumps, audits and pass instruments bypass frontend artifact replay,
daemon output reuse, whole-archive and constituent reuse, and optimized TIR reuse.
Every boundary consults the same catalog, with presence (including an empty value)
requiring compilation. Explicit TIR dump/stats options also bypass optimized TIR
reuse. Diagnostic runs may still publish semantic artifacts for ordinary requests.
Timing and artifact-directory settings alone permit hits. The emitter's
inline-exception flag is read per operation; no process-global memo can disagree
with a later request.
