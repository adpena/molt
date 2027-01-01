# Backend compile daemon

Status: landed design (2026-10-15). The code is the authority:
`runtime/molt-backend/src/backend_process/daemon/` (server), `runtime/molt-ir/src/backend_environment.rs`
(request settings), `src/molt/cli/backend_execution.py` (client), `src/molt/backend_daemon_custody.py`
(identity custody), `tests/molt_diff.py` (pruning).

## Problem

`molt build` sends backend work to a long-lived `molt-backend --daemon` on a Unix socket, so later
builds reuse warm caches. The daemon served one connection at a time. In a 12-job differential run on
2026-10-15, WASM builds spent a mean 111 s in `backend_daemon_compile`, almost all of it waiting in the
accept queue; one isolated build spends 9 s there. The daemon could not simply serve connections in
parallel: each request wrote its settings into the process environment with `std::env::set_var`
(HF-211), and per-build data such as `MOLT_ENTRY_MODULE` and `MOLT_STDLIB_MODULES` travelled
the same way. Two concurrent compiles would read each other's values.

## Design

Differential runs use the compiler's platform policy: the daemon is enabled on
POSIX, including macOS, and unavailable on Windows. `MOLT_BACKEND_DAEMON` selects
the compiler mode; `MOLT_DIFF_BACKEND_DAEMON` can override it for a differential
run. The harness has no separate platform workaround or automatic retry in
one-shot mode. Mach-O validation and actual guest execution retain their first
failure instead of treating daemon selection as a binary-validity check. This
is development/compiler work and adds no work to emitted programs.

Socket and sidecar paths belong to the shared core module
`src/molt/backend_daemon_paths.py`. DX, the CLI and differential pruning import
that authority directly; core execution and interpreter-capture authorities
load no CLI facade. The complete module is included in Python capture and
proof-source identity. This changes ownership without another path registry,
probe or emitted-program operation.

DX derives socket directories with the same Unix path-length policy as the CLI;
long default temporary roots cannot turn an enabled daemon into one-shot
compilation. Its default also excludes guarded command scratch, which can be
reclaimed before a persistent daemon retires. Explicit socket directories and
roots retain their operator-selected meaning and fail the existing admission
checks if unusable. An explicit directory needs no default path resolution.

### Request-scoped settings

- `src/molt/backend_environment.json` is the one membership authority. `runtime/molt-ir/build.rs`
  generates a closed `BackendEnv` enum (variants keep the variable's spelling) and a closed
  `BackendEnvGroup`, so a new key or group fails every exhaustive consumer at compile time.
- Compiler crates read settings only through `backend_environment::{var, var_os, is_set}`, which keep
  `std::env`'s contracts. A one-shot backend reads its process environment. The daemon calls
  `serve_requests()` at startup: it strips every request-scoped variable from its process environment,
  and afterwards a read outside a request scope panics.
- Each request's `env` object becomes a typed `BackendEnvironment` (`from_request` rejects unknown
  keys, non-strings and the build-identity group). The dispatcher installs it on the compiling thread
  (`enter`). Work that runs on other threads captures the scope (`carry`) and enters it per item:
  `molt-passes/src/tir/parallel.rs`, `molt-tir/src/passes/pipeline.rs`, the TIR pool in
  `molt-tir/src/tir/pipeline_cache.rs`, and Cranelift's deferred flush. Native batch worker processes
  receive exactly the request's settings (`configure_child`).
- Build identity (`MOLT_BACKEND_COMPILER_FINGERPRINT`) stays process-scoped: the config digest that
  names the daemon's socket already fixes it. That digest binds only process-scoped roles
  (`daemon_process_environment_inputs` in `src/molt/backend_environment.py`), so one daemon serves
  every program and codegen setting of a build configuration. Each cache key binds the request's
  active environment, not the namespace the request asserts
  (`cache_context_binds_the_active_environment_not_the_asserted_namespace`). A request-scoped value
  in the digest starts one daemon per value: from 2026-10-17 to 2026-10-22 the entry module did, and
  one lane's differential run held 105 idle daemons with 9.0 GB of RSS at once (HF-462).
- The digest splits in two (HF-998). The slot payload (`_backend_daemon_slot_payload`: checkout,
  cargo profile, process-scoped environment, backend features, emission scope, suite lease, target)
  names what a daemon serves; the compiler fingerprint and backend binary name its generation. The
  process-scoped environment leaves out the `build_identity` group
  (`MOLT_BACKEND_COMPILER_FINGERPRINT`), which every build passes: until 2026-11-29 it reached the
  slot through that route, so each compiler edit opened a new slot and the old generation idled for
  1,800 s beside its successor. The
  frontend's own source is not an input: the daemon runs none of it, and every artifact key it
  caches binds the IR payload (`backend_cache_setup`), so a CLI edit keeps the warm daemon. Until
  2026-11-29 the digest bound `frontend_tooling_fingerprint`, and two edits of one test file left
  three 1.1 GB daemons. The identity record carries the slot digest (slot payload plus the session
  that owns the socket). When a spawned daemon answers ready, it asks every other verified daemon of
  its slot with another config digest to retire (`_retire_superseded_backend_daemons`); they drain
  and exit. Daemons that may serve at the same time (another profile, feature set, target, suite
  lease or session) are other slots and are never touched. A record without a slot digest is left
  to its idle timeout.
- Each compiler crate's `clippy.toml` disallows `std::env::var` and `std::env::var_os`. A
  process-level read outside the catalog states its reason with `#[expect(clippy::disallowed_methods)]`;
  test builds may read the process environment.

### Immutable callable inputs

`RuntimeCallableSymbols` owns symbols decoded from the exact buffer admitted
against the CLI's independent path/SHA256 pair. A request's non-cloneable `BackendEnvironment`
retains one successful admission in a `OnceLock<Arc<_>>`; modules and carried
workers share that snapshot. The LLVM module borrows the shared set through
`Arc`, and the app-callable resolver borrows it while filtering requirements.
Test fixtures that intentionally change membership use copy-on-write, leaving
other modules' admitted sets intact.

A fresh request re-admits its selected bytes. Replacement or removal after a
successful admission does not change that request's snapshot; it fails the
next admission when the expected digest/path no longer matches. Invalid input
never becomes an empty set. A loader panic is not cached as success. The
existing empty required-set carve-out remains confined to `molt-ir` unit tests.
Unscoped one-shot captures retain fresh reads; this is not a process-global
cache. Entering a carrier captured without a request clears the current scope
until its guard restores it, so nested work cannot inherit another request's
settings or callable snapshot.

For `B` input bytes, `S` callable names and `M` modules in a request, admission
reads and hashes `B` bytes and constructs one ordered set, rather than repeating
that work per consumer. Successful later captures allocate no symbol strings
and perform no input-file IO; LLVM modules clone shared references instead of
`S` strings. The retained set lives until the request and its workers release
it, trading that bounded lifetime for avoided repeated allocations. Optional
standalone LLVM modules still own an empty shared set when no pair is supplied.
This changes compiler input work, without a claim about guest execution speed.

The lifetime follows [rustc's shared compilation data](https://rustc-dev-guide.rust-lang.org/memory.html):
allocate stable facts once and release them with their compilation context.
[OnceLock](https://doc.rust-lang.org/std/sync/struct.OnceLock.html) supplies
single initialization across worker races without a second input registry.

### Concurrency

- The accept loop polls the listener and a `UnixStream::pair` wake socket, and serves each connection
  on its own thread with the 64 MiB stack compiler workers get (`COMPILE_THREAD_STACK_BYTES`); a refused
  thread drops its connection, and accept errors back off instead of spinning. At most one compile per
  core runs. A job takes its compile slot only after the cache probes and the single-flight wait miss,
  so cache hits and followers never hold one.
- The in-memory output cache (`DaemonCache`) holds its LRU lock only to look up or insert bytes, never
  across a compile. Keys carry the request's configuration namespace and whole typed job target.
- Single flight: concurrent requests for one cache key compile once. The first caller leads; followers
  wait, then probe the cache again. A leader that caches nothing (an error, or output above the memory
  budget) releases its followers, and each then compiles for itself.
- The shared native stdlib archive has one producer per cache entry, across processes and threads.
  A build first tries lock-free reuse; on a miss it takes the entry's producer stripe
  (`<cache>/locks/shared-stdlib-producer.<key[..2]>.lock`, taken before the publication stripe) and
  checks again, so one build compiles the stdlib and the rest hydrate its archive. On 2026-10-15 the
  first wave of 10 concurrent native builds each compiled the stdlib for 139-214 s. A build that cannot
  reuse an archive (no entry module, or diagnostics requested) compiles without waiting.
- All compiler parallelism (TIR optimization, the SimpleIR pass pipeline, Cranelift's deferred
  codegen) runs on `compile_thread_pool`: exact-width pools shared by concurrent compiles, at most four
  widths, least recently used first out. A request's `RAYON_NUM_THREADS` sizes its pool, and the daemon
  keeps one thread per planned worker instead of one pool per compile.
- A panicking compile fails only its job: `compile_contained_job` turns the panic into an error reply.
- Memory: on Linux the backend installs a soft `RLIMIT_DATA` from its build's budget and keeps the
  inherited hard limit. The daemon widens the soft limit to `compile slots x budget`, the envelope of the
  same number of one-shot backends; each compile still plans within its own request's budget.

### Cache identity and job transitions

The cache and single-flight table use the same typed identity: the caller's
source key, configuration namespace, complete `DaemonJobTarget`, and admitted
semantic environment. Native
identity includes both target triple and object/archive kind. WASM identity
includes relocation mode and all three layout overrides, retaining absent
versus explicit zero. Structural equality and hashing derive from the existing
closed target/options types; adding an option therefore changes identity
without maintaining a second field list or encoding.

Schema 2 of `src/molt/backend_environment.json` owns request transport,
semantic target applicability, raw/presence projection, native-worker capture,
diagnostics bypass and reuse-only constraints. Both Python and the generated
Rust enums consume these roles. Resource budgets, observation destinations and
optional cache publication paths are transported without fragmenting artifact
identity; diagnostics force execution. A stdlib output path contributes presence,
while entry module, module symbols and expected reuse constraints contribute
actual values. The core frontend variant excludes reuse constraints derived
from that variant, avoiding recursive stdlib keys. Shared stdlib constituent
objects bind only the native-worker settings their jobs carry: the entry module
and module symbols describe the program, not one object's code
(`docs/spec/areas/compiler/NATIVE_STDLIB_OBJECT_REUSE.md`).

Cache setup resolves profile defaults, selected entry/stdlib context and the
admitted WASM runtime layout before computing keys. It carries that environment
and layout to dispatch; daemon and one-shot execution apply the same selected
partition contract. Later runtime binding checks still reject changed files.
Native worker schema 2 carries typed keys with raw strings/null so existing
failure replay manifests remain usable. The job binds only the callable input's
digest (`MOLT_RUNTIME_CALLABLE_SYMBOLS_SHA256`); its path is a transport setting
the build removes. A failure manifest (schema 3) therefore keeps a copy of the
exact admitted bytes, verified against that digest, as `runtime_callable_input`,
and its replay environment names the copy. Success paths read and write nothing
more.

The module and function keys share one immutable target/namespace/environment context.
Request strings move into the keys; the LRU and single-flight
retain shared handles rather than formatting and copying composite strings.
Equal module/function source keys share a handle. A bypassed cache or an empty
source key creates no key or context. Key preparation allocates one context and up to two keys,
plus a native triple clone when present. An eligible keyed request lazily computes
one typed 32-byte SHA-256 identity per selected target; subsequent jobs copy that
identity. It hashes borrowed admitted values, with no raw projection allocation.
Unkeyed and bypassed jobs need no digest. Canonical catalog order, explicit
target/domain and tagged length-delimited names/raw values/presence markers
preserve target, absence/empty and relocation distinctions. Native worker replay
continues to carry raw values independently. Process-only consumers stream
fallible environment reads without an intermediate map.

The existing `molt_ir::content_digest::CompilationCacheKey` owns framing for both
this identity and persistent TIR keys; its relocation preserves persistent bytes.
This follows [Go's fixed-width compiler cache hashes](https://go.dev/src/cmd/go/internal/cache/hash.go)
and [Bazel's declared-input environment identity](https://bazel.build/remote/caching).
Equality assumes SHA-256 collision resistance, as other content-addressed compiler
caches do; it does not authenticate a caller's IR claim. Cold preparation pays
one linear SHA-256 pass over selected bytes plus catalog/setting lookup. Warm
map hashing compares the fixed identity, rather than traversing or retaining
raw semantic bytes such as stdlib manifests. Source key, namespace and native
triple hashing still scale with their lengths. This adds no file read, syscall,
serialization, process spawn or guest operation. These costs belong to compiler
requests, never emitted binaries.

A Darwin arm64 development-profile measurement uses the actual process accessor
and derived identity hashing, with nine rounds per setting size. A 64 KiB raw
projection costs 15.05 us per hash; the fixed identity costs about 9 ns. Cold
process capture rises from 6.41 to 29.77 us for 64 KiB and from 2.89 to 3.92 us
for one byte. This named trade buys bounded residency and amortizes after two
large-settings hashes in this aperture. It is not a scoped-request or product
latency result. Optimizing the existing `sha2` dependency at O1 for development
reduces the initially measured 234.20 us large cold capture to 29.77 us; release
profiles retain their normal optimization. No end-to-end speedup is claimed.

### Resident ownership and eviction

The daemon and TIR memory tier share `molt_passes::resident_cache::ResidentCache`.
It uses the already pinned [hashlink ordered map](https://docs.rs/hashlink/0.12.2/hashlink/linked_hash_map/struct.LinkedHashMap.html)
with Rust's randomized hasher: an LRU lookup promotes a live node in place, and
oldest removal drops its key/value owners immediately. Both custom heaps and
logical clocks are deleted. Warm hits allocate nothing and retain no historical
generations. Expected lookup/promotion is constant work after key hashing;
source/namespace/triple hashing still scales with their lengths.
An insertion that evicts E entries does O(E) map operations. Sparse storage is
shrunk only on mutation when table capacity exceeds four times live entries;
that amortized linear reclamation never runs on a hit.

Limits measure charged retained ownership, rather than payload length alone.
Each entry charges its inline key/value/charge storage and four pointer words
for links/table slots. The daemon additionally charges the complete source key,
namespace, native triple, typed context (including the inline semantic digest),
output allocation and Arc headers. TIR charges its hash, precomputed quarantine
path capacity, payload and Arc headers. Raw semantic settings are not retained
or charged by resident entries. Metadata accounting inspects field
lengths/capacities on insertion; it
performs no byte scan, serialization, I/O or process spawn. Equal identities
with different allocation capacity remain semantically equal. A single oversized
entry is refused before it can evict unrelated work; replacement retires the old
value even when the new one cannot be retained. Zero-sized payloads still pay
for metadata; byte arithmetic cannot overflow admission.

The daemon charges each published archive and its emission provenance once.
An index maps module and function lookup keys to the same immutable LRU
generation. Either key promotes the generation. Each lookup key charges its
typed key, context and index entry. The index adds a numeric LRU lookup to an
archive hit.
Replacing a key unlinks just that lookup. Eviction unlinks every remaining key
in the generation. In-flight readers retain their own `Arc` to the original
emission. A later lookup can only see a currently admitted generation.
A prepared-link connection can lease one uniquely matching closed stdlib plan
from the same LRU. The plan stays charged and protected from eviction until
the last lease releases it. The candidate index contains archive plans only.
Selection compares the candidate's target and source digest order before
body promotion. Final preparation checks the exact archive authority. If
leases leave too little room for a new entry, the cache declines retention
and the full-body retry can still finish with its request-owned bodies.
The lease transfers into the held link generation and survives commit through
application output publication. A newly verified replacement plan is installed
and leased atomically under the same LRU lock, so it has the same protection.
Refusal, explicit release and connection close release the lease.
The budget is explicitly an ownership charge: allocator headers/slack, table
capacity rounding, active compiles, flight waiters and outputs retained by callers are
not process RSS. The mutation reclamation rule bounds historical table/free-node
capacity relative to live entries. Health `cache_bytes` and TIR
`resident_bytes` report that same charge; their configured limits use those
units. Full process/resource acceptance remains V1-07.

Native artifact capture reserves the observed output length, hashes the bytes
during the read, and moves the completed buffer into the shared cache generation.
The generation owns both the boxed bytes and their emission origin. Cache hits
share that generation. If the reservation fails, capture continues to verify
the output and reports that it skipped memory retention.

The ownership weighers destructure the closed key/context/target types without
`..`; adding a field fails the weigher until its allocation policy is explicit.
The semantic identity has fixed inline storage and no transitive allocations.
Retention accounting never participates in structural identity.

A 2026-10-17 Darwin arm64 mechanism comparison compiles the frozen d77bad5ec
heap owner and this owner into one optimized executable with identical surrogate
string keys: 128 resident entries, 200,000 warm hits, nine alternating rounds.
Median loop time falls from 15.42 ms to 7.19 ms. This isolates order maintenance
and lookup overhead; it does not measure full request context hashing, frontend
compilation, product startup or release performance. Real TIR warm-hit controls
retain zero allocations for 10,000 shared 1 MiB hits, and native/WASM daemon
producer/replay controls exercise the typed request boundary. Independent tiny
payload controls reject metadata above budget, and weak handles prove immediate
release of replaced/evicted allocations. V1-07 still owns full acceptance.

This follows the explicit resource-limit policy of [LLVM cache pruning](https://github.com/llvm/llvm-project/blob/main/llvm/include/llvm/Support/CachePruning.h)
while preserving the existing authenticated Go-style disk store. Disk integrity,
quarantine, trimming and request single-flight keep their existing owners; no
cache policy is added to the emitted program or runtime dependency graph.

The existing job state machine remains:

```text
target admission -> cache probe -> hit: publish/sync output -> reply
                         |
                         +-> probe-only miss: needs_ir -> reply
                         |
                         +-> single-flight -> re-probe -> compile slot
                                                           |
                                              complete IR -> compile
                                                           |
                                               publish -> cache -> reply
```

A different typed target cannot hit an entry or wait on its flight, even when
the caller supplies equal source/configuration keys. Cache-only operations do
not open unused IR leases. Output paths and job IDs select delivery, so changing
them does not change artifact identity. Diagnostics and native shared-stdlib
admission keep their existing checks before reuse.

This follows [sccache's inclusion of compiler arguments and architecture in
cache identity](https://github.com/mozilla/sccache/blob/main/docs/Caching.md)
and [Bazel's explicit action inputs and command](https://bazel.build/remote/caching).
Molt's in-process cache keeps structural keys instead of introducing a second
serialized target schema. The configuration namespace and source key remain
caller-provided. Actual admitted semantic settings now bind cache and flight identity even
when a caller repeats its configuration claim. Binding consumed IR bytes to
caller source claims remains open under V1-01; target/environment isolation
does not establish authenticated compiler-input or release provenance.

### IR transport and admission

`runtime/backend_protocol.toml` owns the protocol version and every message type
migrated to it; `tools/gen_backend_protocol.py` renders the Rust serde types, the
Python msgspec types and `src/molt/backend_daemon_protocol_version.txt`. Python
reads that packaged integer; Rust includes the same expression at compile time.
The file participates in backend source identity, package data and release
source inventory. Protocol 2 retired inline IR. Protocol 5 sends each function
body to a daemon at most once while the daemon keeps it (HF-516), with
original-emission provenance carried by the compiled artifact entry. Protocol 5
is the single combined revision; neither incompatible protocol-3 proposal is
admitted. See [original emission origin](../spec/areas/tooling/0001-toolchains.md#original-emission-and-retained-cache-generations)
for the partial-lease/ordered-assembly observation and its admission limits.

#### Held link preparation

A compatible native compiler advertises `held_link` on ping. The CLI can then
submit one finalized addressed lease for runtime-symbol and shared-stdlib
projection. The receiver keeps the admitted program with its exact input identity and
target until that connection commits or releases the generation. The daemon
projects inputs from per-body facts and carries typed declarations for bodies
that remain encoded. The stdio receiver keeps a materialized document.
The commit uses the existing native artifact emitter and does not reopen the IR
lease. Stdio and the daemon share the generation owner. Existing jobs and source
queries retain their existing wire shapes.

The daemon-disabled native and linked-Wasm CLI paths use the held compiler for
ordinary builds. The projection memo covers the admitted compiler, program
header and ordered body hashes, exact target, and every semantic prepare field.
A matching memo uses the ordinary artifact fast path without loading bodies in
the receiver. Explicit compile deadlines, verbose or backend tracing, IR and
factgraph requests, JIT, and origin-capture builds retain their existing
dispatch. Source discovery can close its idle child without interrupting another
build's held generation.

#### Content-addressed function transport (protocol 5)

On 2026-10-23 (macOS arm64, development backend, load average 4-8) a one-line
edit of a 27-line asyncio program (96 modules, 3,638 functions, 677,711
operations) streamed 38.7 MB of MessagePack to the daemon. The CLI spent
0.76-2.13 s encoding it. The daemon spent 0.27 s decoding it and 0.41 s
validating every body, then 1.03 s partitioning the shared stdlib, to compile 8
functions in 0.10 s. Only one function had changed.

A function's identity is its digest: SHA-256 over the domain tag
`molt.function-body.msgpack.v1\0` and the exact sorted MessagePack body
(`src/molt/cli/function_records.py`). The frontend computes it once per body and
stores it with the lowering record; `FunctionDigests` is the CLI's one owner.

The lease is one MessagePack map with sorted keys: the header fields
(`code_slots`, `module_registry`, `profile`; other header keys are refused),
`function_digests` (one `bin` of 32·N bytes in program order) and
`function_bodies` (an array of `bin`, each the exact bytes of one body). The
receiver hashes each shipped body. A body whose digest is not in the program
list, a repeated digest, or a listed digest with neither a shipped body nor a
resident copy is an error. The lease is the backend's only program input.

```text
CLI                                   daemon
probe {function_digests: hex}  ---->  artifact cache hit: reply
                                      miss: reply needs_ir, missing_functions
                                      (indices the store lacks; lookups promote
                                      the rest, as FindMissingBlobs extends
                                      blob lifetimes)
lease: header + digests + the   ---->  admit shipped bodies: hash, decode,
missing bodies only                    per-function validation
                                      resolve the rest from the store
                                      evicted since the probe: needs_ir again;
                                      the CLI resends every body, which cannot
                                      miss
                                      program validation, compile, insert
                                      admitted bodies, reply
```

Request parsing constructs one closed `DaemonIrSource`: `Probe` with the
program's digests and no `ir_path`, or `Lease` with a nonempty MessagePack
path. A probe without digests, a null probe path or a retired inline `ir` is an
error.

A portable lease body names its callees by symbol. The Rust encoder projects
document-local function IDs through the same symbolic representation used by
the function contract hash. It streams digests for bodies the request omits.
The receiver rejects a document-local ID at body admission. Retained bodies
bind their symbols against the destination program's current function order.

The daemon keeps each admitted body's exact MessagePack bytes and immutable
function facts (`AdmittedWireBody`) in its resident cache alongside compiled
artifacts and closed stdlib plans, under `MOLT_BACKEND_DAEMON_CACHE_MB`. Lease
admission verifies the digest and per-function contract before admitting the
body. Wire and compiler-owned bodies share the same fact producer. The facts
record symbolic calls, slot references, link roots, and callable contributions.
Each entry charges its bytes, facts and shared allocation headers. Current
program admission resolves the facts in canonical body order and checks
cross-function execution contexts, extern call ABIs, direct-call custody,
source calls, code slots and module slots. A resident decode recovers the
validated original body on demand, outside the store lock, using the current
program's resolved bindings. Shipped bodies move into the program directly.

A held prepared-link request can build an application against a published
shared stdlib archive while its resident library bodies stay encoded. The
current closed stdlib cohort must reproduce the selected source digests,
resolved providers, publication facts, symbolic ABI dependencies and split-name
collision answers captured when the archive was prepared. The archive key binds
the producer and target, and the partition manifest binds function contracts,
linkage ABIs of definitions and dependencies, and the PGO profile. Current app
preparation verifies the exact published archive, projects its required
externs and honors release observers while materializing application bodies.
When the closure or dependencies change, or the archive cannot be admitted,
ordinary partitioning materializes the required bodies and can publish a new
archive plan.

Until 2026-11-29 the store held decoded `FunctionIR` (856 inline bytes per
`OpIR`). The seven-import program's 2,675 bodies used 565 MB against 44 MB of
wire bytes, and assembly cloned every resident body.

After S1, the daemon's idle footprint was the freed transient of the last
compile (the decoded program and the compile working set), which macOS
libmalloc keeps dirty until memory pressure: 90-850 MB for the seven-import
program. The CLI starts a daemon on macOS with `MallocSpaceEfficient=1`
(`_backend_daemon_allocator_environment`), which returns freed pages eagerly.
An interleaved on/off A/B (3 pairs, 3 edits each, 2026-11-29) measured idle
footprint 38-41 MB against 90-309 MB, lifetime maximum 523-528 MB against
640-642 MB, and +2.3% daemon instructions per edit (11.66 G against 11.3-11.5
G); edit walls stayed within the host's spread. One-shot backends keep the
default allocator settings; Linux sets nothing.

One-shot backends, the fact graph and `molt-jit` read the same format with every
body shipped; they keep no store.

Trust: a function the CLI does not ship relies on its seeded digest. The
artifact cache key already relies on the same seeds (the payload digest is a
Merkle node over them), so protocol 5 adds no new trust; `MOLT_VERIFY_FUNCTION_DIGESTS=1`
re-encodes every seed. Every shipped body is verified by its receiver.

The CLI reads N memoized digests and hex-joins 32·N bytes into the probe. The
daemon parses them and looks up resident bodies under one lock. It validates
cross-function facts for the current program and decodes only the resident
bodies needed by the selected compilation path. Before the closed stdlib cut,
decoding all 2,675 resident bodies took 103-128 ms serially or 29-39 ms on
16 threads. The older serial clone of all decoded bodies took 57-68 ms. Each
shipped body pays for encoding, hashing, decoding, validation, fact extraction
and retaining its wire bytes.

Historical donor measurements on 2026-10-23 (macOS arm64, the same host,
alternating builds of base 60166bada and the addressed-transport protocol-3
donor, one-line edits of the program above):

| Metric | Protocol 2 | Protocol 3 donor |
|---|---|---|
| CLI lease encode | 735-913 ms, 38.7 MB | 1 ms, 0.259 MB (1 body) |
| `backend_daemon_compile`, diagnostics on, 4 rounds, load 6-15 | 3.5-3.7 s | 1.7-1.9 s |
| CLI daemon client wall time, no diagnostics, 2 rounds, load 4.7-5.6 | 2.41, 2.92 s | 1.07, 1.10 s |
| Whole build wall time, same rounds | 12.2, 14.8 s | 10.1, 10.6 s |
| Daemon lease read and assembly (sampled) | 681 ms | 147 ms |
| New program sharing the stdlib: bodies sent, `backend_daemon_compile` | 3,638, 5.4 s | 5, 3.7 s |
| Daemon RSS after both programs | 621 MB | 1,024 MB |

These measurements do not qualify the combined protocol 5, which additionally
hashes consumed lease bytes and retains, transports and verifies the original
emission observation. Its integrated latency and memory remain unmeasured.

The donor's resident store charged 420 MB for 3,652 functions: decoded
`FunctionIR` is about 11 times its MessagePack size. That is the named cost of
skipping decode and validation. The remaining edit cost is whole-program work
in the daemon: the shared-stdlib partition (1.04 s sampled), the app callable
manifest (80 ms) and the stdlib archive transfer for a new program (1.83 s).

The CLI allocates a lease only after a cache miss. It writes an exclusive file
with standard map and array headers and one encoded body resident at a time.
A failed create does not grant cleanup ownership; a failed write removes only
the newly created lease. The lease lives until its synchronous request ends.
When the caller needs an emission observation, the writer retains the size and
SHA-256 of the exact stream it wrote, including the module registry, code slots
and profile. For a new emission, the CLI checks
these facts and the ordered function digests against the backend's observation
of the consumed stream. The CLI does not reopen the lease to derive its expected
identity. A cache hit carries the original emission's observation.
Daemon and standalone receivers share one direct typed reader rather than
decoding through a JSON value tree. Both require EOF and admit a regular file
descriptor using the existing nonblocking/device-aware open authority. Cache
hits never open unused leases. Input file size remains governed by the caller
and compiler resource guard; the stdin byte ceiling does not bound files.
Public JSON exports and batch-artifact JSON are distinct
interfaces and retain their formats.

Prior art, read 2026-10-23:

- Bazel's Remote Execution API sends a digest list to
  `ContentAddressableStorage.FindMissingBlobs`, uploads only the missing blobs,
  and lets `Execute` fail with `FAILED_PRECONDITION` and one `MISSING` violation
  per absent input, after which the client uploads again. Servers "SHOULD
  increase the lifetimes of the referenced blobs" on a probe
  ([remote_execution.proto](https://github.com/bazelbuild/remote-apis/blob/main/build/bazel/remote/execution/v2/remote_execution.proto)).
  Protocol 5 has the same shape with a request-scoped list and indices.
- rustc reuses a query result when `try_mark_green` proves its inputs
  unchanged by fingerprint, and reuses a codegen unit's object files when the
  unit's dep-node is green
  ([incremental compilation in detail](https://rustc-dev-guide.rust-lang.org/queries/incremental-compilation-in-detail.html)).
  Molt's per-function digests play the fingerprint role for the transport.
- Cranelift's incremental cache keys a function by a SHA-256 over its
  parameter-free stencil, the ISA and flags, and a version marker, and applies
  the parameters after a hit
  ([incremental_cache.rs](https://github.com/bytecodealliance/wasmtime/blob/main/cranelift/codegen/src/incremental_cache.rs)).
  The daemon store is keyed by body content only; the backend binary is fixed
  for a daemon's life, so its version needs no key field.
- Mojo, open source since 2026-08-18 under Apache-2.0 with LLVM exceptions,
  caches transforms in a tiered `BlobCache` (an in-memory backend that delegates
  to a filesystem backend) keyed by a strong hash of the serialized module and
  pipeline (`Cache/include/Cache/CachedTransform.h`, `BlobCache.h`), but its
  compilation server still sends the whole printed MLIR module per request
  (`Mojo/tools/compilation-server/Protocol.h`, `EmitArchiveParams.module`) in
  [modular/modular](https://github.com/modular/modular). Molt's store is that
  in-memory tier; protocol 5 also removes the whole-program send.

Executable transport maps use lexical key order in both JSON and MessagePack.
Cold lowering and hydrated function records can have different insertion orders;
these must produce identical bytes. The shared JSON C encoder sorts nested
maps, and both streaming writers sort the small top-level map without building
a second IR tree. Function/operation array order remains executable order.
Sorting costs O(k log k) per map; temporary transport memory remains bounded by
one encoded array element. MessagePack retains its existing sorted function
codec; emitted guest programs pay none of this compiler-side cost.

The framing follows the [MessagePack specification](https://github.com/msgpack/msgpack/blob/master/spec.md),
including its container bounds and IEEE 754 values. Reusing the encoder follows
[msgspec's performance guidance](https://github.com/msgspec/msgspec/blob/main/docs/perf-tips.rst).
Streaming avoids a whole-document byte buffer, while direct typed deserialization
preserves floating-point bits without a JSON projection. This trades small
per-element writes for bounded temporary memory; the buffered file owns syscall
batching. Encoding and file IO remain linear in emitted bytes. There is one
exclusive file create and one unlink per miss, no added sync, worker, retry or
guest-binary dependency. The existing msgspec dependency belongs to the compiler.

A bounded production-writer comparison on one 74,829-operation executable IR
measures encoding CPU medians of 18.0 ms for streamed JSON and 5.9 ms for
MessagePack, with 5.19/4.01 MB emitted and 7.91/4.39 MB traced temporary Python
peaks. The source and decoded values are held equal. Filesystem wall timings
are noisy; this does not establish whole-build speed, decoder performance or
release acceptance.

### Module syntax facts and the stdio carrier (protocol 8)

Discovery reads each module's namespace declarations (the universe of names
its code can spell, its initializer bindings, its isolate spawn line and its
flat callable declarations) from the Rust compiler (HF-938 R2;
[rust_compiler_pipeline.md](rust_compiler_pipeline.md)). A `syntax_facts`
request carries one discovery wave: each source's key (the SHA-256 of its text
as UTF-8 with `\n` line ends), a UTF-8 file path or the text itself, the target
minor and the record store root. The backend answers every source in request
order, in parallel across sources. A source is parsed once per producer
(the digest of `runtime/molt-discovery`'s sources), target minor and key: the
record it writes under `<MOLT_CACHE>/syntax-facts/<producer>/py3<minor>/`
answers every later wave without parsing; a carrier sends the response before
it writes the wave's new records. Each result reports its store read
(`hit`, `disabled`, `absent`, `invalid_record`); the build diagnostics carry the
counts, waves, producer time and round-trip time (`frontend_parallel_details`
`syntax_facts`). A file whose text no longer has the requested key is
answered with no facts, and the CLI sends its text.

The same JSON lines travel on two carriers. The daemon socket serves them with
compile jobs. `molt-backend --stdio` reads one request line on stdin and writes
one response line on stdout until stdin closes, and needs no socket, which
Windows lacks. A client keeps stdin open until it has its answer. If stdin
closes under an unanswered request, nobody waits for the work and the process
ends at once (`backend_process/client.rs`), so it never outlives the build that
started it. A native batch worker ends the same way: its parent streams the
job's length and bytes, then holds the stream open until the worker ends. The
stdio carrier answers `ping`, `syntax_facts` and the operations on a link it
holds, and refuses cache-addressed compile jobs, whose cache lives in the
daemon. Both carriers share the framing, the request parser and the
response encoder (`backend_process/protocol`). A build admits its backend
compiler once (`_ensure_backend_binary` memoizes a successful admission in the
operation's fingerprint transaction), so discovery's facts and code generation
run one generation and the build pays one admission.

### Retirement

- Three events start retirement (`RetireCause` in the daemon log): a
  `{"retire": true}` request; `MOLT_BACKEND_DAEMON_IDLE_TIMEOUT` seconds with
  no connection doing work; or a lost socket. The default timeout is 1800
  seconds; zero disables it. The idle clock starts at daemon creation and resets
  when a connection that did work (admitted compile jobs or syntax facts)
  finishes. A ping, a retire request or a refused request is a probe: it never
  resets the clock, so a census of the host's daemons cannot keep them all
  alive. A live connection of any kind defers the idle check. A long compile
  cannot consume the next idle interval. The existing listener/wake poll owns
  the timer; no timer thread or repeated process scan is added. Each wait lasts
  at most `SOCKET_WATCH_INTERVAL` (5 s), and every wake, timed or not, judges
  the idle clock before it accepts the new connection, so a stream of probes
  cannot hide the deadline. Interrupted polls retain their original monotonic
  budget, and positive fractional milliseconds round up rather than
  busy-polling.
- A lost socket retires the daemon. On every wake the daemon compares its
  socket path's device/inode with the socket it bound (one `lstat`). A missing
  or replaced path means no client can reach it: lane retirement deleted its
  socket directory, a launcher unlinked it, or a successor bound the path. It
  retires, drains accepted work and exits within one watch interval, instead of
  holding its memory for the idle timeout. Bazel's server exits the same way
  when its pid file changes (`PidFileWatcher`, a 3 s check). A remount that
  changes the device id (HF-604) costs one cold start, never a wrong answer.
- `ping` and `retire` answer at every protocol version, before the version
  check: a client of another compiler generation must see and retire this
  daemon. Health carries the daemon's `protocol_version`. Compile jobs and
  syntax facts still require the daemon's own version, so the CLI's readiness
  wait (`_backend_daemon_wait_until_ready`) accepts a pong only at its own
  version. Daemons built before this rule refuse a mismatched ping and have
  no socket watch; they leave through their idle timeout.
- Retirement unlinks the socket before writing the wake byte. The accept loop
  stops only on that byte, drains the accepted backlog, waits for every
  connection thread, and exits. Accepted work finishes. Before unlinking, the
  daemon compares the path's device/inode with the socket it bound. Cooperating
  launchers serialize startup and preserve a verified live socket; replacement
  starts after unlink. This preflight identity check is not an atomic defense
  against arbitrary external pathname replacement or concurrent direct launches.
- Health reports `active_jobs` (jobs admitted and not answered) and `retiring`.
- `tests/molt_diff.py` retires a verified daemon whose RSS exceeds `MOLT_DIFF_DAEMON_MAX_RSS_KB` only
  when the observed process generation matches its identity and the responder
  reports that pid with no active jobs. The daemon owns its retiring state;
  Python writes no parallel retirement marker. The harness never signals a
  daemon based on age, missing health or a missing socket. A silent/busy daemon
  remains under its own lifecycle and explicit owner cancellation. Disabled RSS
  maintenance scans no processes or identity files, and ordinary small daemons
  trigger no identity-file scan. Before this change the pruner sent SIGTERM to
  oversized daemons mid-compile; three WASM builds in the 2026-10-15 corpus failed
  with "no linked module" that way.
- A verified daemon with no socket may be draining accepted work. The launcher
  starts its successor without stopping it. Missing readiness alone does not
  replace a verified live daemon with a socket.
- The CLI orphan sweep removes a dead retired daemon's identity but leaves its socket path, which now
  belongs to the successor.

## Prior art (primary sources, read 2026-10-15)

| Concern | Prior art | Molt |
|---|---|---|
| Per-request settings | sccache sends `Compile { exe, cwd, args, env_vars }` per request and applies them only to the compiler child ([protocol.rs](https://github.com/mozilla/sccache/blob/main/src/protocol.rs#L109-L118), [compiler.rs](https://github.com/mozilla/sccache/blob/main/src/compiler/compiler.rs#L217)). Bazel's `WorkerKey` includes the environment; multiplex workers get arguments per `WorkRequest` ([WorkerKey.java](https://github.com/bazelbuild/bazel/blob/master/src/main/java/com/google/devtools/build/lib/worker/WorkerKey.java#L37)). Gradle mutates the daemon's environment per build, which is safe only because it runs one build at a time ([ApplyClientEnvironmentVariables.java](https://github.com/gradle/gradle/blob/master/platforms/core-runtime/launcher/src/main/java/org/gradle/launcher/daemon/server/exec/ApplyClientEnvironmentVariables.java)). | Typed per-request scope; the process environment is never written after startup. |
| Context into worker threads | rustc's `rustc_thread_pool` captures the creator's thread-local context in every job and sets it before the job runs ([job.rs](https://github.com/rust-lang/rust/blob/main/compiler/rustc_thread_pool/src/job.rs#L84-L130)). | `carry()` captured on the request thread, entered per parallel item. |
| CPU bound across concurrent compiles | The make/Cargo jobserver bounds total threads; rustc workers hold a token only while they work ([sleep/mod.rs](https://github.com/rust-lang/rust/blob/main/compiler/rustc_thread_pool/src/sleep/mod.rs#L245-L254)). | Compile slots per core and one shared TIR pool per thread count. |
| Duplicate concurrent work | sccache, Bazel workers, Gradle and Kotlin daemons do not coalesce identical concurrent compiles; Go's `singleflight` is the reference pattern. | Single flight per cache key. |
| Memory | Bazel admits actions by declared resources and evicts idle workers first under `--experimental_total_worker_memory_limit_mb` ([WorkerLifecycleManager.java](https://github.com/bazelbuild/bazel/blob/master/src/main/java/com/google/devtools/build/lib/worker/WorkerLifecycleManager.java#L152)); Gradle expires a daemon gracefully after the current build under heap pressure ([HealthExpirationStrategy.java](https://github.com/gradle/gradle/blob/master/platforms/core-runtime/launcher/src/main/java/org/gradle/launcher/daemon/server/health/HealthExpirationStrategy.java#L106-L120)); Buck2 freezes or retries actions under cgroup v2 PSI pressure but never the oldest one ([scheduler.rs](https://github.com/facebook/buck2/blob/main/app/buck2_resource_control/src/scheduler.rs#L173-L200)). | Envelope of `slots x budget`; retire only idle daemons; retirement drains. |
| Panics | sccache runs each compile under `catch_unwind` and replies with an error. | `compile_contained_job`. |
| Replacement | nginx keeps the old master draining (`.oldbin`); Envoy drains over `--drain-time-s`. Unlinking a Unix socket leaves the bound socket usable and new `connect()` calls fail with `ENOENT` ([unix(7)](https://man7.org/linux/man-pages/man7/unix.7.html)). | Unlink, drain the backlog, wait, exit. |

## Open work

- Qualify the idle policy on supported daemon hosts and measure reuse intervals,
  memory retention and cold rewarming costs before claiming an optimal default.
- Memory admission by declared request budgets, corrected by measured pressure (Linux PSI, cgroup v2),
  instead of the static envelope.
- A client that disconnects does not cancel its compile; the output still reaches the cache.
- The rest of HF-211: the process settings outside the catalog (cache roots, daemon limits) could move
  to typed accessors as well.


### Original producer retention

The common `backend_process/origin` owner serves one-shot and daemon emissions;
protocol 5 transports producer kind, original scope/PID, addressed input and output
identities. The [toolchain origin contract](../spec/areas/tooling/0001-toolchains.md#original-emission-and-retained-cache-generations)
owns persisted generation, shared-stdlib, post-closure and cost semantics. Scope is
an untrusted routing correlation outside semantic cache keys. Existing measurements
of earlier protocol revisions do not qualify this origin/retention revision.
