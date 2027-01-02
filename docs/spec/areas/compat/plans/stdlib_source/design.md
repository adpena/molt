# Pinned CPython standard library providers and toolchain artifacts

Author: Alejandro Peña. Date: 2026-11-16.
State: target admission landed. The 2026-12-03 design revision updates source and object delivery. Provider migration and qualification remain open.
Architecture owner: [Closed-world stdlib](../stdlib_lowering_plan.md#closed-world-stdlib-architecture).
Open obligations: HF-820 and HF-855 in `docs/agent/V1_HANDOFF_FINDINGS.md`.

## Toolchain artifact decision (2026-12-03)

The compiler selects upstream providers lazily from a pinned toolchain catalog.
Toolchain assembly acquires the CPython release once, verifies its source and
resources, and publishes the exact content the compiler consumes. Molt's Git
tree keeps the release pin, source catalog schema, owned runtime primitives,
and any admitted small patch. The upstream Python files and package data are
distribution artifacts. This replaces the 2026-11-16 delivery choice of
checking generated copies of upstream files into Git. The 3.15 baseline and
target policy still follow the dated correction.

| Upstream owner | Generic producer | User compilation |
|---|---|---|
| Python module | Compile pinned source with the ordinary Molt compiler and publish the source facts and verified objects. | Find reachable providers, read their summaries, admit compatible object members, and specialize selected bodies when the optimization profile calls for it. |
| Python module with a C accelerator | Compile the Python module and qualify the accelerator independently. | Resolve the import against the catalog's target availability and preserve the upstream Python module's optional-import semantics. |
| C module or accelerator | Recompile eligible source against the Molt source-compatible C API, or use one explicitly owned Rust provider. | Admit the chosen provider's artifacts, exported initializer and dependency closure for the requested target. |

### Whole-SDK inventory and qualification

Derive candidates for the entire SDK at toolchain assembly. Use the same
pinned Git inventory for `Lib/` source, private helpers and package resources.
Reuse the upstream module-name derivation, frozen and bootstrap declarations,
and target extension build metadata. Keep test and build inputs distinct from
user-importable members. Derive package boundaries from the upstream layout
and preserve normal finder precedence. Account for each candidate in the
derived catalog.

Reuse the compiler's import and effect queries to discover native dependencies
while qualifying source candidates. An import edge carries its importer and
source location. Upstream optional-import control flow can handle a genuinely
unavailable accelerator. A reachable, required import with no eligible provider
reports the missing provider and target. A damaged selected provider is an
installation error. Imports whose target or reachability cannot yet be decided
stay unresolved in the qualification report. The compiler and extension
producer record the first blocker for each affected closure, so a fix to one
primitive, ABI dependency or language feature can unblock a batch.

Run bulk qualification during SDK preparation using the ordinary compiler and
existing CPython differential harness. Share a compiler session across the
source batch and schedule dependency work from the reached roots. Requeue the
affected closures when a source, compiler capability or provider changes.
Publish qualified members and their evidence through the existing signed
toolchain artifacts. User builds resolve from the installed catalog and load
reachable source or compatible objects on demand. SDK preparation owns the
full scan and qualification. The explicit decisions are shared compiler and ABI
fixes, target policy, and changes of ownership whose actual guest evidence
passes.

At `dd82566f09df`, the existing release snapshot helper captured every tracked
`Lib/` entry plus the license and build metadata selected for the inventory
probe. Two independent captures of the CPython 3.15.2 pin produced
the same 2,651-file record. The existing materializer projected it and its
verifier rejected a same-size edit to `Lib/urllib/parse.py`. This checks the
bulk custody mechanism. Catalog selection and guest qualification remain
separate acceptance steps.

### Capture, scheduling and publication

1. Use the existing CPython pin and the release producer's execution root.
   Toolchain assembly may fetch the pinned input. It verifies the Git tree
   and original blobs, preserves `compiler_payload.source_snapshot`'s Git
   checkout inventory, and stages CPython inputs beside it as provider
   payload members. Require an exact provider-root inventory of relative
   paths, file modes, sizes and digests in canonical path order. Extra entries,
   duplicates, type changes and wrong content fail admission. The compiler
   manifest schema adds a source-and-summary provider role with catalog,
   file and summary digests. A separately qualified generic object role adds
   its own member index. Each artifact record carries its applicable source
   release, provenance, target, backend, profile, ABI/header and recipe
   identities. The compiler-source v9 payload supplies the pinned SDK
   members. The filesystem stage admits each reached member against its
   source digest. Discovery builds the requested facts from those bytes.
   The release payload no longer publishes Python scanner summaries.
2. The pre-signing consumer verifies its sealed candidate or proof manifest
   and exact archive digest before setup. The production release workflow
   runs that consumer before attestation. Publication uses
   `release_authority.verify_signed_release` for the complete signed release.
   Public installation obtains the selected archive, release manifest and
   provenance bundle. It applies `release_evidence.verify_provenance`
   separately to the manifest and archive against the expected repository,
   workflow and source commit, then checks the archive against its
   authenticated manifest subject. This is the single-package handoff to
   setup. For the native bundle, `packaging/bootstrap.py` receives the
   admitted immutable root from the launcher. Bootstrap checks
   the provider manifest and complete provider inventory within that root
   before creating or selecting its locked frontend dependency environment.
   Include the compiler manifest's verified provider-role digest in
   bootstrap's existing root and interpreter environment identity. Setup
   may fetch locked frontend dependencies. Use the existing staged
   environment and stable-file admission rules. A failed setup leaves the
   supplied bundle and any previously usable bundle intact. Version
   selection belongs to installation or invocation of a verified bundle
   root. Bootstrap operates within that selected root. Offline proof starts
   after explicit setup and covers ordinary build and guest execution.
   The separate wheel installation requires its own setup proof.
3. V1-07 owns the closed generic provider producer. The existing native
   archive and object-admission path provides a basis. Its current source
   slicing and dead-function elimination occur before object production,
   which can change the provider object as application demand changes.
   Produce closed target-lowerable members from complete source and derive
   resolver and feature roots from application reachability. Publish the
   generic index only for qualified backend, target, profile and runtime
   ABI cells. WASM has its own verified provider and linked-artifact admission.
   Give an initializer and its bodies independent link reachability where the
   existing object format permits it. Use the current
   [reachability contract](../../../../../design/foundation/feature_reachability_tree_shaking.md)
   to account for module publication, first-class functions, native callbacks,
   exports and WASM table entries. The linker sweeps unreferenced sections
   after the compiler resolves which of these roots Python can observe. A
   function published by an initializer remains live while that publication
   is observable, including through module dictionaries and callbacks. Treat
   bounded dynamic imports and reflection as demand over their admissible
   targets. Unknown reachability retains the affected scope when that scope is
   closed. An unsupported open-world operation receives the existing
   source-located diagnostic.
4. Keep signed installed object admission distinct from same-host incremental
   object keys. The signed producer record binds member bytes, target recipe,
   provider dependencies, exported ABI and runtime SDK. The installed reader
   checks those fields and actual object origins through the existing
   release receiver. Local reuse keeps its executing-backend identity,
   including mapped platform dependencies. Relocation of an installed
   toolchain can reuse the signed member under its admitted coordinate.
   A different user host or target requires a qualified producer-to-consumer
   cell. CPU or feature, SDK, runtime, export and relocation mismatches
   refuse admission.
   Share source and semantic facts across profiles when their recorded
   dependencies agree. The host compiler profile controls compiler execution.
   The guest codegen profile controls emitted code, debug and instrumentation
   behavior. Profile options that affect Python semantics, such as `__debug__`,
   enter the semantic query inputs. Runtime feature tiers constrain the linked
   capabilities. Record requirements at the granularity of link reachability
   within the target feature ceiling. Use the reached feature set to choose
   the smallest admissible automatic tier. Reuse member bytes across tier
   selections when the recorded ABI, retained requirements and codegen inputs
   agree.
   Start with a portable ISA baseline per target family and qualify additional
   feature variants through the same artifact coordinate.
5. Drive ordinary compilation by demanded providers. The Rust query database
   can admit summaries and members against their recorded reads, including
   positive and absent resolutions. Open source and body records when
   semantics, source locations, reflection or specialization need them.
   Specialization uses the existing TIR call binding, clone admission and
   inlining cost bounds. A change to a consumed type, layout, callback,
   exception or provider assumption invalidates the dependent specialization.
   An unproven assumption or exhausted budget selects the admitted generic
   entry when the target can use it. The linker binds current reachable
   objects, ordered relocations and the application-owned registry and code
   slots.
   Keep provenance, semantic and emitted-code inputs distinct when validating
   their dependent queries. An edit can change source bytes or locations while
   leaving an exported semantic summary equal. Reuse the equal summary and
   revalidate location-dependent debug or exception metadata separately.
   Keep the resolver query database resident across edits. Use the existing
   versioned artifact records to recover reusable summaries and their recorded
   dependencies across process restarts.
   Stage a revised catalog or build record and publish the complete generation
   through the existing custody boundary after revalidating its input reads.
   Readers resolve against one admitted generation for the build.
6. Precompilation fixes code and summaries. Interpreter-local mutable state,
   import ordering and failure visibility follow the executable's ordered
   initializer. A `urllib.parse.uses_netloc` append changes later
   `urlunsplit` results. Verify first and repeated imports, mutation, and
   partial visibility through an initialization failure or cycle. Only
   values with independent proof of safe persistence can enter the image
   heap. Use AST inventories and isolated CPython introspection during
   toolchain preparation for independent provenance and parity probes.
   A cycle may observe an initializing module. A failed first import removes
   that module while preserving other modules successfully imported during its
   execution. Compile-time dependency cycles schedule work. Runtime import
   state governs visibility and side effects.

### Rebuilding upstream C accelerators

Use Molt's [source-compat C API](../../../compat/contracts/libmolt_extension_abi_contract.md)
as the build target. The source-compatible Tier B facade supplies public APIs
and Tier C admits upstream-owned generated inputs. The release provider
producer captures admitted CPython `Modules/` sources and header bytes
from the same pinned commit as Lib, and third-party sources from their own
immutable pins. It hands each typed recipe to the existing
`source_extension_producer` and `source_extension_input_custody` owners.
Generated sources or headers bind their tool, inputs and output digests.
The public SDK and the default recipe exclude CPython private headers.
The stdlib recipe below is the one exception, under the owner's ruling of
December 21.
The distinct linked
header tier declares CPython 3.12 object layouts. A Python 3.15 semantic
target supplies no higher layout claim. Each module and target has one
catalogued C or Rust implementation. Bind the recipe to the upstream source
and generated inputs, target data model, selected headers, runtime ABI,
compile and link flags, and initializer symbol. Native qualification
checks the actual loadable or linkable artifact and its symbol closure.
WASM qualifies a statically linked provider where supported. Existing
CPython wheel binaries carry a different linkage contract.

Start with unmodified source compiled against the public Molt SDK. Capture the
first missing public primitive, private header or layout dependency. Add
generally applicable public primitives to their existing Rust authority when
the semantics are implementable. A provider depending on CPython's private
object model requires either a bounded source adaptation or Rust ownership.
Record approved C adaptations in the existing extension recipe, including
review authority, exact preimage and postimage, license and the named C ABI
dependency. Python verified-subset patches retain their existing authority. Delete the
superseded provider and its consumers when the selected implementation passes.
Compile success is an intermediate check. Qualification imports the actual
extension in a standalone native executable or linked WASM, verifies the
initializer, per-interpreter state, lifecycle and error paths, and measures
build cost and guest performance against the prior provider. A legitimately
absent optional accelerator lets the upstream Python module follow its own
optional-import branch. A corrupt selected artifact fails before that
branch can mask the installation error.

The current source compile controls make this selection concrete. CPython
3.15.2 `_bisectmodule.c` requires `pycore_call.h`. Its `_json.c` requires
several private headers beginning with `pycore_ceval.h`. MarkupSafe 3.0.3's
`_speedups.c` includes only `Python.h` and requires an exposed
`PyUnicodeObject` type in the current compile. All three failed compilation
against the checkout SDK. These are evidence-only probes. A selected
accelerator needs a named provider and recipe under the C-API authority.
`urllib.parse` is the Python-owned control. Its first product witness combines
upstream source identity, tuple results, a mutable scheme table and exact
output.

### The stdlib build compiles the pinned C modules (December 23)

Status: design, not built. Amended on December 23 after a fresh critic
(`logs/agents/flagship-20261206/handoff-20261208/c_provider_sheet_critic_20261223.md`,
13 findings) and one compile experiment. The owner ruled on December 21 that
the stdlib build may compile pinned `Modules/*.c` against one Molt header that
declares the CPython-private names, and that a Rust port per module is a
defect of method. This section is the plan for that ruling.

**End state.** Molt has one C-API: the bridge in `runtime/molt-cpython-abi`.
A stdlib C module is a statically linked client of it, the same as a
third-party extension. It compiles from its unmodified pinned source, native
and WASM, in the runtime build. The change that admits a module deletes
its hand-written provider and its Python glue. No glue imports its client,
because no glue remains: `Lib/struct.py` imports `_struct`, and `_struct` is
the object that `Modules/_struct.c` built. That removes the cycle class of
HF-1336 and HF-1405 for each admitted module.

The first version of this section proposed a second representation of
`PyObject *` for stdlib modules ("B": a Molt address as the pointer). It is
withdrawn. Molt's object header holds a `type_id` at a negative offset and no
type pointer, tuple items are 8-byte words, and `str` is a byte encoding. A C
module that reads `ob_type`, `ob_item` or PEP 393 data cannot read those, and
the Rust exports that the sheet counted as existing all take bridge views. B
was a second C-API.

**One link.** C can enter an image four ways today. This design keeps one link and one start, with two builders: the runtime build for the stdlib's C, the producer for packages.

| Route | Where | State after this design |
| --- | --- | --- |
| 1. `dlopen` of an allowlisted `.so` | `molt-cpython-abi/src/loader.rs` (278 lines), feature `extension-loader` | Deleted with route 2 |
| 2. The runtime's dynamic extension loader | `platform_importlib_ffi/bootstrap_loader.rs`, feature `cext_loader` | Deleted in the change that admits the first stdlib C module |
| 3. Producer archives, started by address | `source_extension_producer` (`.molt.a`, `.molt.wasm`, manifest with initializer symbol and object closure), `run_static_extension_init` | The one route for packages |
| 4. The runtime build | `molt-stdlib-c`, beside the bridge's own C shim | The stdlib's own C enters here. Its archive takes route 3's link and start; see "The pinned C archive" |

No product build sets `cext_loader`: `src/molt` names it nowhere. Its other
consumer is the `molt-cext-discovery` crate; inventory that crate's readers
before the deletion. The tests of routes 1 and 2 leave with them, by ledger
row with their exact IDs.

The archive's member enters the program link only
when discovery reaches the module. There is no table of admitted modules.
Each program's module registry has one row per reached module, and the row's
`init_symbol` is the address of `PyInit_<module>`, a constant of the link. Nothing is loaded or found by name at run time. A compiled call
site that discovery binds to a C function converts each argument to its view,
places the views in the fast-call array and makes one direct call. It builds
no tuple and no keyword dict, and it does no lookup.

**What the header adds.** The bridge's headers stay the C contract:
`include/molt/Python.h` and the linked tier with its CPython 3.12 object
layouts. The stdlib rows add one generated header for the private names and
one `pyconfig.h` per target. Each `pycore_*.h` that a module includes is a
stand-in that includes that one header. A private name is a general entry of
the bridge, never one module's helper. The header compiles Argument Clinic
output in its module form, where `KWTUPLE` is `NULL`. So no statically laid
out tuple enters an object file, and `_Py_ID(name)` is a read of an interned
string by generated index.

**Hardest first: `_collectionsmodule.c`, measured.** HF-1385 (no `deque`, no
`defaultdict`) stops 1,910 of 3,462 measured programs, and the module is the
hardest of the four: a C subtype of a builtin, five collected types, critical
sections. Runs `20261223T223413Z-1ef8d75c4d73dfd658c0842691620627` (my error:
one include root left out) and `20261223T223808Z-e0d66564efeedd83adec20660f5f5caa`
on `molt-linux`, pinned 3.15.2 source (84,000 bytes, 2,906 lines). Compilers:
`/usr/bin/clang` 21.1.8 native, wasi-sdk 34.0 clang 23.1.0 for wasm32.

| Question | Result |
| --- | --- |
| Compiles against the bridge headers, 10 empty `pycore` stand-ins | No. Canonical root: native 71 errors, wasm32 76. Linked root: 81 |
| Why not | 26 undeclared functions or macros, 6 undeclared identifiers, 1 unknown type. The same sets on both targets |
| `defdictobject` embeds `PyDictObject` | No error. The bridge's dict layout is complete enough to embed |
| Compiles against CPython's own headers, native | Yes. Object 58,528 bytes, text 24,665, 77 functions |
| Compiles against CPython's headers, wasm32 with the aarch64 `pyconfig.h` | No: data model (`LONG_BIT`, signal types). A WASM cell needs its own `pyconfig.h` |
| Undefined names of that object | 86 `Py` names, 0 libc names |
| Those 86 against the bridge | 60 exported and declared. 7 declared only (seven `PyExc_` names; my text search does not find their export). 2 exported only. 17 missing |
| The 17 missing | 4 come only from CPython's own inline bodies (`_PyRuntime`, `_Py_tss_tstate`, `_PyObject_MakeTpCall`, `_Py_CheckFunctionResult`) and leave with the bridge's headers. 13 are real |
| Signatures | 49 bridge declarations read back under CPython's headers: 49 agree |
| Layout reads in the module's own expanded text | 21: `ob_item` 7, `tp_name` 4, `tp_iternext` 3, `tp_init` 2, `tp_alloc` 2, `tp_free` 2, `ob_size` 1 |
| Writable data objects | 25: method, slot, member and spec tables, and the clinic parser caches |

The 13 real missing names are 12 functions (`PyType_GetBaseByToken`,
`Py_ReprEnter`, `Py_ReprLeave`, `_PyArg_CheckPositional`,
`_PyArg_NoKeywords`, `_PyArg_UnpackKeywords`, `_PyDict_SetItem_KnownHash`,
`_PyEval_SliceIndexNotNone`, `_PyNumber_Index`, `_PyObject_GetState`,
`_PyType_LookupRef`, `_PyType_Name`) and the data symbol `PyODict_Type`. The
header-level gap adds macros and inline bodies: `_Py_ID`, the `FT_ATOMIC` and
`FT_CLEAR_WEAKREFS` macros, three cast macros, `_PyLong_GetZero`,
`_PyLong_GetOne`, `_PyObject_HashFast`, `_PyObject_CallNoArgs`,
`_PyObject_SIZE`, `_PyType_GetModuleState`, `_PyModule_GetState`, the
`_PyArg_Parser` type and the slot ids `Py_tp_token`, `Py_TP_USE_SPEC` and
`_Py_ABI_SLOT`.

I predicted that 55 to 70 percent of the link names exist. 80 percent exist
(69 of 86), and 15 percent are really missing. The critic predicted that
`defdictobject` fails to compile and that over 80 percent of the exports need
new bodies; that prediction was for the withdrawn representation B and does
not apply to the bridge. The gap is about 30 private names and one
`pyconfig.h` per target. It is not a layout problem. Three clinic functions
and one struct unblock every clinic-generated module: 1,892 `_impl` functions
at 3.15.2.

Not tested: linking, running, and any cost per call.

**The other three modules.** Single-file `clang -fsyntax-only` and `clang -E`
probes against `include/molt` with empty stand-ins. Nothing was compiled to
an object.

| Module | C lines | Called `Py` names | Exist today | Not declared | Parse errors |
| --- | --- | --- | --- | --- | --- |
| `_struct.c` | 2,951 | 89 | 73 | 16 | 61 |
| `_randommodule.c` | 683 | 39 | 31 | 8 | 24 |
| `_csv.c` | 1,865 | 61 | 56 | 5 | 17 |

Their union is 135 called names, of which 112 exist. Their missing set is 32
names. 21 are private: the three clinic functions and `_PyArg_Parser` again,
`_PyArg_BadArgument`, `_PyLong_UInt64_Converter`, `_PyLong_AsByteArray` (six
arguments from 3.13; the bridge exports that form, and the header passes the sixth for
the versions before 3.13),
`_PyOnceFlag` and `_PyOnceFlag_CallOnce`, `_PyOS_URandomNonblock`,
`_Py_FALLTHROUGH` and names already listed above. 11 are public at 3.15 and
absent from the SDK: `PyBytesWriter` and its four functions, `PyTime_t`,
`PyTime_Time`, `PyTime_Monotonic`, `Py_ISSPACE`, `PY_LITTLE_ENDIAN` and the
declaration of `PyUnicode_FindChar`.

**The cost of a crossing is a property of the bridge.** Every client pays it,
NumPy included. So the fix belongs to the bridge and serves all of them.

Today (`bridge/publication.rs:1577`, `bridge/identity.rs:245`,
`api/numbers.rs:292`):

| Value | Molt to C | C to Molt |
| --- | --- | --- |
| `None`, `True`, `False` | A constant address | Three pointer compares |
| Inline int in the small cache | Range check and index into a static array. No lock, no map | Range check on the pointer |
| Other inline int, float | First time: one allocation and one entry in each of two maps, each under its shard lock. Later: one lock, one probe | Address shard lock and one probe |
| Heap object | First time: allocation, two map entries, and its projection. Later: one lock, one probe | Two shard locks, three or four probes |
| `str` | As a heap object. The projection copies every unit into a non-compact PEP 393 buffer | As a heap object |
| Tuple item | The tuple's projection publishes every item when the tuple crosses. `PyTuple_GET_ITEM` is then one load in C | - |

The first version of this section counted six map transactions for
`struct.pack("<iHd", 1, 2, 3.0)`. That was too many: `1` and `2` cross through
the static cache with no transaction.

The change, the critic's option 7: the view carries the Molt word. The bridge
allocates every view, and every object that C allocates through `tp_alloc`,
`PyObject_Malloc` or `PyObject_GC_New`, from its own arena, with the word in
a prefix before the CPython head. A pointer inside the arena has that word. The check is an address compare on a 64-bit target and one bit of a
page map on wasm32. It uses no bit of the CPython head, which has none to
spare at 3.12 or on a 32-bit target. A static object (a static type, a
singleton, the small-int cache) and an object that C placed in memory of its
own lie outside the arena and keep today's path. This keeps one C-API on every target and Python version.

| Value | Molt to C | C to Molt |
| --- | --- | --- |
| `None`, `True`, `False` | Unchanged | Unchanged |
| Inline int in the small cache | Unchanged: about 5 instructions | Unchanged |
| Other inline int, float | One probe of one table keyed by the word. A miss allocates the box from a free list | Arena check and one load: about 4 instructions, no lock |
| Heap object | One probe of one table keyed by the word. The address map is gone | Arena check and one load |
| `str` | As a heap object. An ASCII string needs no copy: its UTF-8 bytes are its PEP 393 kind-1 units, so the view's data pointer is Molt's buffer. Any other string keeps one projected copy | Arena check and one load |
| Tuple item | Unchanged in C. The projection costs one Molt-to-C step per item | - |

Two limits of option 7, stated now. First, an inline float or large int keeps
its table. C compares pointers, so equal words must give one view while that
view lives: CPython answers `nan in deque([nan])` with `True` by identity, and
two boxes would answer `False`. Second, the ASCII case needs Molt's string
bytes to end in a zero byte, as PEP 393 data does. If they do not, the ASCII
view keeps its copy. I have not checked which holds.

**The measurement, with a rule for every result.** On `molt-linux`. Cases:
`struct.pack` and `struct.unpack` on `<iHd`, `random.random()`, one 10-field
`csv.reader` row, and a `deque` `append` then `popleft`. Three columns:
CPython 3.15.2 with `-I -S -B`, today's Rust intrinsic in a Molt program, and
the C module through the bridge in a Molt program. Each cell is retired
instructions per call under valgrind, as the difference of two loop counts,
and wall time beside it. One run holds one slot.

Let R be C through the bridge over the Rust intrinsic, and P be C through the
bridge over CPython, both in instructions per call.

| Result | Rule |
| --- | --- |
| R at or under 1.0 | The module is admitted. Its Rust intrinsic and glue leave in that change |
| R over 1.0 | The Rust intrinsic stays and the module is not admitted. The profile splits the excess into Molt-to-C steps, C-to-Molt steps, call entry and the C body. The bridge change that removes the largest part lands for every client, and the case is measured again |
| No Rust intrinsic passes its tests (`_collections`: 1 of 4 differentials) | R has no meaning. The module is admitted on its tests and one kill number for P that its change names. P decides the ledger row |
| P at or under 1.0 | No row |
| P over 1.0 | The module's ledger row stays open with the excess per call, its split, and me as owner |

Prediction, before the run. On `struct.pack` today's bridge pays one float
box with two map entries, one string probe, the cache lookup inside the
module (two C-to-Molt steps and one Molt-to-C step) and the result: 800 to
1,400 instructions of crossing over a body of 300 to 500. So P is 2.5 to 4
and R is 2 to 4, and the first run keeps every Rust intrinsic. With the word
in the view the crossing falls to 250 to 450 instructions: P is 1.5 to 2 and
R is 1 to 1.5. `random.random()` crosses one float out and nothing in: P
under 1.5 today. The `deque` pair crosses one value each way: P 1.5 to 2.5
today. Refuted if `struct.pack` measures P under 1.5 today (the derivation is
then wrong and option 7 is not the first slice) or over 6 (a cost is missing
from the table).

**No regression.** Three things work today through the Rust providers and
must still work.

- Isolates. A static C extension raises `RuntimeError` in an isolated runtime
  today (`cpython_abi_hooks.rs:5745`), and `struct`, `random` and `csv` work
  there. All four sources declare `Py_MOD_PER_INTERPRETER_GIL_SUPPORTED`, as
  do 81 of the 101 top-level `Modules/*.c` files at the pin. A module that
  replaces a working provider is admitted only when its tests pass in an
  isolate. That needs per-isolate module instances, heap types and view tables
  in a bridge whose state is one per process today. This is not designed here.
  It is open, mine, and it comes before the first module that replaces a
  working provider. A module without the declaration is not admitted.
- Locks. Molt serializes runtime entry with its own lock on native targets
  (`gil_declarations.rs:19`). The first version of this section said that
  Molt has no GIL; that was wrong. So the SDK's empty
  `Py_BEGIN_CRITICAL_SECTION` is correct today. For the free-threaded
  runtime the rule is CPython's, taken whole: a per-thread stack of held
  sections, re-entrant for the holding thread, all released when the thread
  blocks or detaches and taken again when it returns, and two-object sections
  taken in address order. There is no lock per module: one held across
  `__index__` deadlocks on itself, and two of them deadlock on each other. A
  module that does not declare `Py_MOD_GIL_NOT_USED` runs under one
  process-wide extension lock with the same release rule, as CPython turns
  its GIL back on.
- Writable statics. The first version refused them and so refused its own
  first module. `_collectionsmodule.c` has 25. The gate reads the type of
  each writable data symbol, never its name. Tables of the C-API's own struct
  types (`PyMethodDef`, `PyMemberDef`, `PyGetSetDef`, `PyType_Slot`,
  `PyType_Spec`, `PyModuleDef_Slot`, `PyModuleDef`) are admitted: nothing
  writes them after the initializer, and CPython shares them between
  interpreters. A `_PyArg_Parser` is admitted and is never written: the
  bridge compares each keyword with the parser's own C names and keeps no
  parsed form. Any other writable
  static stops the build and names the symbol.

**The pinned C archive.** Status: design, December 24, second version, not
built. The first version made each module a row of the package producer. Its
fresh critic (`c_producer_row_critic_20261224.md`, 11 findings) refused it:
that producer has no content key to reuse, and the row's key left out six
inputs.

End state. The standard library's C is Molt's own runtime code, so the runtime
build compiles it, as it compiles `pyarg_variadic.c` today. Packages of other
people go through the package producer. Both give a static archive, both enter
the same link, and both start by the address of `PyInit_<module>`. An
installed Molt can then ship the archive, and a user's build needs neither the
C source nor a C compiler. The measurement that refutes this version: a
program that does not reach a pinned module starts a C compiler or links one
more byte.

*One crate, one key.* `runtime/molt-stdlib-c` is a static library that holds
every admitted module, one object for each. There is one archive per cell, so
an installed Molt ships one file and no feature selects a module. The crate is
no dependency of `molt-runtime`, so admitting a module does not rebuild the
runtime. A program that reaches no pinned C module does not ask for the
archive. A program that reaches one gets that object and nothing of the
others, because only its registry row names the `PyInit`. The key is a
`RuntimeBuildIdentity`, the type that the standalone CPython-ABI archive
already has. Its inputs, and where each one is captured today:

| Input | Captured by |
| --- | --- |
| Module sources, clinic header, the `Include` closure | The pin digest that names their directory, checked by `verify_member` |
| Private-header generator, `pyconfig.h`, bridge headers | The crate's declared `build-inputs`, hashed as one source tree |
| Compiler, its content, sysroot, linker tools | The toolchain content manifest |
| `CFLAGS` and the other names that `cc` reads | `ambient_c_build_environment` |
| Target, profile, features | The family configuration |
| Python release | New: one field. The archive is built for one release. A 3.12, 3.13 or 3.14 target has no archive, so the import raises `ModuleNotFoundError`, as in every cell that is not qualified |
| libc | The target triple and the sysroot content on WASM. New on native: the libc name and its floor. The floor is the highest `GLIBC_` version that the archive's undefined symbols need, read from the build host's libc. A shipped archive states it, and a link against an older libc is refused with both versions |
| Bridge exports | New: the digest of the generated export list |

The input digest is that identity. The archive digest is the output hash in
its receipt. They are two types already, and neither can stand in for the
other.

*An undeclared read fails.* The build script compiles with `-MD` and reports
each file of the depfile as a build input. `uncovered_build_inputs`
(`cargo_build_reads.py:621`) already refuses to publish a Cargo product that
read a file outside its declared tree, and it names the file. A depfile also
lists the system headers, and the native build passes no toolchain root today
(`runtime_native_build.py:1059`), so it would refuse `stdio.h`. The native
plan therefore passes two roots, both from the compiler that it already
records: the compiler's resource directory and its system include directories.
`-MMD` is not used, because it would hide those reads.

*Where the sources are.* `molt setup` owns them. They are in the repository's
toolchain store, `cpython-stdlib/<revision>/c-<pins>/`, and
`upstream_c_sources` (`stdlib_sources.py`) is the one function that names the
place.

*Each pinned file outside `Lib` has a typed use.* One list holds the pins
(`pinned_sources` in `config/cpython_stdlib_members.json`), and each row says
`build`, `reference` or `test_input`. One path rule for each use admits a
row (`_SOURCE_PATHS`, `gen_stdlib_members.py`); any other row is one typed
refusal, `SourcePinRefusal`, which names the release, the row and the
allowed uses. `build` is `Include` and `Modules`, and `Python/opcode_metadata.h`,
which has the stack effects of 3.12 and which the owner admitted by name on
2027-01-01 (HF-1634). `reference` and
`test_input` are the files the owner approved by name on 2026-12-24 for the
syntax work (HF-1416): CPython's parser helpers, tokenizer and
`c_generator.py`, and five files of `Lib/test`. `Parser/parser.c` is not
among them and the rule refuses it.

*A build is keyed on the build rows only.* The generator projects the
`build` rows into `_stdlib_members_generated.py`, which is a keyed input of
the frontend cache (`cache_fingerprints.py`), and the other rows into
`_stdlib_reference_pins_generated.py`, which no frontend producer imports.
So a new reference row changes no frontend key. The check: the lane that
added 37 reference rows leaves `_stdlib_members_generated.py` byte for byte
as it was, and a probe that drops or changes a reference row changes only
the reference projection, where a changed build row changes only the keyed
one. Each use also has its own directory, named by the digest of its own
pins: `c-`, `reference-` and `test-input-`. A new reference row does not
rename the build directory, and the root a build admits holds build files
only.

*Who reads the reference files.* Nothing at this head: the rows and the
install path land first, and nobody fetches before they are on main. The
first reader is the generator of the parser's helper records (HF-1416,
slice 3), and it adds the function that names a reference root. `molt
setup --install-stdlib-sources` installs every use. `molt doctor` verifies
a reference directory that is installed, reports one that is absent
without failing, and refuses a root that is a plain file or a link.

*The build's place.* The store belongs to the repository and not to a checkout, so every
linked worktree reads the same files, and they are outside the worktree. The
build admits that directory as one declared root whose identity is the pin
digest in its name. `verify_member` checks each file against its Git blob id
before the build and again before publication, so bytes that change during the
compile are not published. The test of this build runs in a linked worktree.

*The compiler.* The one that the runtime's Cargo plan selects and records. On
WASM that is the pinned wasi-sdk clang. On native it is the `cc` crate's
choice; the first version of this section said that the build never uses the
system `cc`, and that was false. The content of that compiler is part of the
key. A missing compiler fails the archive build with the name of the module
that needs it. The compiler must be Clang or GCC 11 or newer; the build script
asks it and refuses any other.

*The row.* One entry in one table names the module, its sources and its
releases. The generated `c_sources` pins of `molt setup` (the `build` rows) are then derived from
it. Discovery gets a new typed provider, `PinnedC`, with two generated facts.
`RuntimeOnly` cannot serve: it is a bare variant without facts, and it means
that no body is linked.

| Fact | Producer | Check |
| --- | --- | --- |
| Public names | `dir()` of the module in the pinned CPython 3.15.2, recorded on the farm, as the module surfaces are | A differential prints `sorted(vars(module))` from the initialized module and must equal CPython |
| Modules that the C code imports | The import calls with a literal name in the preprocessed source | A call without a literal refuses the row and names file and line |

`_sre` has one such import, `re._compile_template` (`sre.c:1175`). It becomes
a typed root of the row.

*One provider per module.* Generation refuses a row if the same name has a
file under `src/molt/stdlib`, a manifest entry or another provider row, and
names both. So a change that admits `_struct` must delete `_struct.py` and its
intrinsics, or it does not generate.

*Slots.* All four probed modules and `_sre` start with `_Py_ABI_SLOT`, and
`PyModule_ExecDef` refuses that slot today. The bridge gets `Py_mod_abi`
(109 at the pin) in `[cpython_module]` with CPython's check
(`PyABIInfo_Check`, `Python/modsupport.c`): a wrong version, both internal and
stable flags, or a wrong free-threading bit raises `ImportError`. Its test initializes a module with a
right record and one with a wrong record.

**The first module is `_sre`.** Not `_struct` and not `_collections`. Both have
a provider that works or is on its way, so the rule for R decides them, and
the forecast says that they fail it at first. `_sre` has no provider, `import
re` fails in every program today, and 10 of the 48 imports in the December 23
table stop on it. The risk that a large first module hides defects of the
producer is smaller now, because this version adds no producer.

| Question | Answer |
| --- | --- |
| Target | aarch64 Linux, Cranelift dev, Python 3.15.2 |
| Slice 1 | `import _sre`, `sorted(vars(_sre))`, and one direct `_sre.compile` call with a code list taken from CPython, whose pattern then matches. Linked, run and equal to CPython 3.15.2 |
| Slice 2 | `import re`, one `search`, one `sub` with a template and one `finditer`. It needs HF-1408: `re` imports `functools`, which calls `namedtuple` at import, and that call fails at 3.15.2 |
| Refusing case | One changed byte in the fetched `sre.c`: the build stops and names the file and `molt setup` |
| Landing | `import re` and `import json` run and equal CPython 3.15.2. No 3.15 program imports either one without `_sre`, so a cost over the bar does not hold the module back |
| Bar | Per match, in retired instructions: CPython's count is the bar. A cost over it stays open on HF-1350 with its number and its cause |

One long scan measures the C text, which is the same on both sides. Matches
measure the boundary. So the bar is per match, as the difference of
two input lengths under callgrind, for the LLVM release build. Valgrind does
not decode one store that Cranelift emits on this guest (HF-1203).

| Case | Crossings per match | Prediction against CPython |
| --- | --- | --- |
| `finditer` over 1 MB with 100,000 short matches | One call of `scanner.search`, one new C object to Molt | 1.5 to 3 |
| `sub` with a Python callable, same input | One C object to Molt, one call from C, one string back | 1.5 to 2.5 |
| One `search` over 1 MB without a match | None in the loop | 1.0 to 1.05. Over 1.10 is a defect of the compile or of the string view |
| `match(text, pos)` in a loop, text of 10,000 and of 1,000,000 characters | One call, one new C object | The cost per call is the same at both lengths. A cost that grows with the text is a copy of the subject, which is a defect |

CPython is the floor, so the bar is 1.0. At or under it the row closes. Over
it the module lands with an open release-blocking ledger row that names the
cost per call and the mechanism that removes it. The measured costs on
2026-12-24 are far over the prediction, so their causes come before the word in
the view.

*Isolates.* A static C extension raises `RuntimeError` in an isolated runtime
(`cpython_abi_hooks.rs:5745`). `_sre` works in no runtime today, so that named
refusal takes nothing away. `concurrency/isolates.rs` already tests its text. The condition
"tests pass in an isolate" stays for each module that replaces a working
provider. The design for it is owed before `_struct`, `_random` or `_csv`, not
before `_sre`.

*Cells.* A cell is qualified by a run. In every other cell the module has no
provider, as before this change: the program builds, and the import raises
`ModuleNotFoundError` with the module's name. A build that stops would take
away programs that catch that error today.

`_QUALIFIED_CELLS` in `stdlib_c_archive.py` is the one list. The toolchain step
writes its answer into the receipt, and the Rust compiler reads that.

| Cell | State at the first landing |
| --- | --- |
| aarch64 Linux, Cranelift and LLVM | Qualified by the differential |
| x86-64 Linux; aarch64 macOS; Cranelift and LLVM on each | Same archive. Qualified by the same differential in the postsubmit cell; no provider until it passed once |
| wasm32-wasip1, linked | Qualified by `tests/differential/stdlib/sre_pinned_c_module.py` as a linked program |
| wasm32-unknown-unknown | No provider. `_sre` calls `tolower` and `isalnum`, and no libc is there |
| Windows | No provider. No run of the bridge's C shim there is on record in this design |
| Free-threaded | No provider. The headers stop with `#error` on `Py_GIL_DISABLED` |
| Python 3.12, 3.13, 3.14 | No provider. The archive holds 3.15.2 |

*Size.* Prediction: `_sre` adds 90 to 160 KB of text, and the bridge entries
it names add under 400 KB to a program that used no C before. The link takes
archive members by undefined symbol, so no export list enters a program that
loads nothing. Refused: a growth over 1 MB, which means that the whole bridge
came in.

*Speed at a proven site.* The first form makes one direct call of the C
function with boxed arguments. The trigger for the next form is a number:
crossings are over 10 percent of the retired instructions, under valgrind, of
the SQLGlot flagship program once it runs. Its path is typed and needs no LLVM. The unit that the archive
compiles is a generated file that includes the unmodified source and then
defines one exported function per clinic `_impl`, with the C types that the
clinic file declares. A site with proven argument types calls it with raw
integers and pointers from Cranelift, LLVM or WASM. 10 of 15 `_struct`
functions have such an `_impl`.

*Not chosen.* A mechanical C-to-Rust translation keeps the same boundary and
adds a source that Molt must maintain.

No separate layout check is necessary. A module compiles against the linked
header tier itself, and `gen_cpython_abi_layout.py --check` compares that tier
with Rust. An object struct that the tier does not declare is opaque to the
module, and an inline function that reads one becomes a call of the bridge.
The first `_sre` build had `_PyModule_GetState` inline. It read CPython's
module struct from a Molt module and stopped with SIGSEGV. The licence text of
the pinned source ships with the archive. Slice 1 ships no archive, so
packaging brings it. The writable-static gate above reads the
archive's symbols.

**Lifetime of each built thing.**

| Thing | Owner | Bound | Ends when |
| --- | --- | --- | --- |
| Fetched source file | `molt setup` source store | The admitted rows for one revision | The pin changes: the setup run that writes the new tree deletes the old one. Not built; setup deletes no old tree today (HF-1474) |
| Private-name header, `pyconfig.h` | The archive's build | One per archive generation | The generation is evicted |
| Registry row with `PyInit_<module>` | The program's build | One per reached module | The program's object is evicted |
| Object in the archive | The archive's build | One per admitted module and target | The generation is evicted |
| Box of an inline int or float | The bridge's word table | One per live word; the free list is bounded | Its count reaches zero: the entry and the box leave together |
| String projection | The string's view | One per published non-ASCII string | The view ends |
| Type view | The bridge, per isolate | One per runtime type that C has seen, plus one per C-defined type | The isolate ends; a heap type's view ends with the type |
| Object lock | The object's view | One per view, in the prefix beside the word | The view ends |
| Parser cache | The bridge, per isolate | One per `_PyArg_Parser` in the admitted objects, a count known at link time | The isolate ends |
| Module state | The module object | One per module and isolate | The module is collected |

No object file has a cache entry of its own, so nothing is left to sweep.

**Libc.** The program link owns libc on WASM: wasi-libc from
that sysroot, linked once. The symbol gate admits five sets and refuses any
other undefined symbol by name: the bridge's exports, a listed freestanding
set (`memcpy`, `memset`, `strlen`, the `math.h` functions), `tolower` and
`isalnum` from the target's libc, which `_sre` calls, the compiler's
own helpers from its builtins library, and the WASM linker's symbols
(`__stack_pointer`, `__memory_base`, `__table_base`,
`__indirect_function_table`). The `_collections` object has no undefined libc
name. `pyconfig.h` leaves `HAVE_GETPID` and its like undefined, so
`_randommodule.c` reaches entropy and time only through
`_PyOS_URandomNonblock` and `PyTime_*`, which the runtime owns. A module that
needs files, sockets or processes waits for the capability gate.

**Fetch.** Approved on December 18 and 19: opt-in through `molt setup`, the
pinned `Modules/<m>.c` and `Modules/clinic/<m>.c.h` of admitted modules only,
each checked against its Git blob id at the revision in
`config/cpython_regrtest_sources.toml`. `stdlib_sources.verify_member` is the
one checker. The build never downloads. A missing or changed file stops the
build and names the file and the `molt setup` command.

**What `_collections` still needs.** Beyond the names:

1. Five types carry `Py_TPFLAGS_HAVE_GC`. The collector must call their C
   `tp_traverse` and `tp_clear`.
2. 57 lines open or close a critical section (22 in the module, 35 in its
   clinic header). They are empty under today's lock and real under the rule
   above.
3. `defdictobject` calls `PyDict_Type.tp_init`, `tp_repr`, `tp_traverse`,
   `tp_clear` and `tp_dealloc` as fields. The embedding compiles. Whether the
   bridge's dict type view fills those five slots for a C subtype is not
   tested.
4. Line 2873 publishes `PyODict_Type`. CPython defines it in
   `Objects/odictobject.c` on dict internals that no bridge header may pin.
   The runtime owns the ordered dict as its own type, and `PyODict_Type` is
   that type's view. It stays hand-written.

The next farm step: link the object against the bridge, and run CPython's
`test_deque` and `test_defaultdict` in a Molt program.

**Order.** `_sre` first, by its differential and its kill number (HF-1350).
Then the isolate design. Then `_collections`, `_struct`, `_random` and `_csv`,
each by the measurement's rule.

**The oracle, and what each admission deletes.** CPython's own `test_deque`,
`test_defaultdict`, `test_struct`, `test_random` and `test_csv` at the pin,
through the regrtest harness, on native and WASM, plus the existing
differentials. Admitting `_struct`, `_random` and `_csv` deletes 5,902 Rust
lines (`structs.rs` 1,691, `random_mod.rs` 1,975, `csv.rs` 2,236), 68 glue
lines and 56 manifest rows (7, 24, 25) with their generated resolvers,
against 5,499 upstream C lines that Molt does not maintain. That number is
for three modules. It is no claim about the rest. What stays hand-written:
`_ast`, `_codecs`, `_imp` and the missing-name check; every module with host
access until the capability gate admits it; the ordered dict; and the bridge
itself, which grows by the private names above. Inventory every reader of a
provider's entries before its deletion: the GPU runtime reads struct origins
today. A fast path that stays is a client of a proven fact with a measured
gain, never a second implementation. A test that pins the deleted provider
leaves with it, by ledger row with its exact IDs.

**Regrets of others.**

- PyPy `cpyext` gave each object a C proxy and kept the link in a dictionary.
  PyPy 5.8 ran C-API microbenchmarks 2.5x to 10x slower than CPython 2.7, and
  one integer argument about doubled the cost of an empty call. PyPy 6.0 moved
  the hot API into C and passed CPython on most of them; `allocate_int` and
  `allocate_tuple` stayed slower. Today's bridge is that design. The word in
  the view removes the dictionary in one direction; the box of an inline
  number is the case that stayed slow there. Source: pypy.org, "Inside
  cpyext: Why emulating CPython C API is so Hard", September 2018.
- The same post names the cost that lasted: one object lives in two memory
  models, so its lifetime and its identity have two owners. Every row of the
  lifetime table above answers that for one kind of state. Representation B
  would have added a third model.
- HPy hides every layout behind handles and removes borrowed references, at
  the price of a source port from `Python.h` to `hpy.h`. Pinned, unmodified
  sources cannot pay that price. Source: hpyproject.org.
- GraalPy's documentation says that extension code gains little from its JIT
  and that speed varies with how native and Python code interact. A C module
  is opaque to Molt's optimizer in the same way. Option (b) below is the
  reply. Source: graalpy.org, Python Performance, "Execution Performance".
- CPython's free-threaded build found extensions with unguarded static state
  one module at a time. The gate above reads every writable static at build
  time.

**Options not taken.** (a) Keep the Rust ports: 5,902 lines for three
modules, moved by each CPython release, and 1 of 4 differentials passing on
the `_collections` port. (b) Compile the C to LLVM bitcode and inline the
bridge's entries across the boundary on the LLVM release backend: it removes
call cost, it cannot repair a representation, and it does nothing for the
Cranelift development backend. It follows the word in the view if a named
case still misses its bar. (c) Call Argument Clinic's typed `_impl` functions
past argument parsing: 10 of 15 `_struct`, 1 of 6 `_random` and 0 of 4 `_csv`
functions take an unboxed C argument, so it is a later gain, with
the trigger that "Speed at a proven site" states, and not the mechanism. (d) Representation B, a Molt address as the pointer:
withdrawn above. (e) A word bijection in the pointer on 64-bit targets: a
wasm32 pointer has 32 bits, so it needs a second scheme.

### CPython source conformance

Use `config/cpython_regrtest_sources.toml` as the common pin for upstream
providers, `Lib/test` cases and the CPython reference build. Reuse the existing
regrtest harness for admitted cases. For provider boundaries, compile exact
upstream Python bytes through the ordinary Molt CLI and execute standalone
native and linked WASM artifacts. Capture selected source, initialization,
exit and exception behavior, and exact output for deterministic observables.
Run independent builds with the same input seal to test artifact determinism.
Running one artifact at multiple hash seeds tests guest behavior.

On Molt `a9752f919e0a`, the unmodified CPython 3.14.10 `urllib.parse`
fixture matched 107 reference bytes on native and linked WASM at hash seeds
1 and 43. The unmodified CPython 3.15.2 provider built on both targets and
failed at import on the missing `sentinel` builtin. This is a versioned
runtime primitive under [PEP 661](https://peps.python.org/pep-0661/).
Its acceptance includes the upstream `test_builtin` sentinel cases and a
rerun of the provider witness. These runs selected the sources from a project
root. The installed-provider proof has its own source-admission receipt.

The stock CPython 3.15.2 interpreter built from the same pin on macOS arm64.
It passed all six upstream sentinel cases and matched the `urllib` oracle at
both seeds. Use the stock C toolchain where a source-built interpreter helps
check an oracle. Use the extension producer to test C source against Molt's
SDK. Interpreter portability and the Molt extension ABI have separate receipts.

### First implementation boundary

HF-820 can land source capture and selection independently of V1-07's
generic object producer. Implement the first source-only slice in
`tools/release/compiler_payload.py`,
`src/molt/compiler_distribution.py` and the Rust resolver in
`runtime/molt-discovery`. Pass admitted bundle facts through the existing
build-input contract. Extend `packaging/bootstrap.py`,
`tools/release/build_bundle.py`, `tools/release/execution_root.py`,
`tools/release/verify_consumer.py`, `tools/release/consumer_replay.py`,
and the existing source-resolution and release-supply-chain tests. Register the exact proof inputs with the
existing proof-plan owner.

Use `urllib.parse` in two complementary source-only controls. The development
mechanism check compiles an explicit project-local copy of the complete
pinned `urllib` package through the existing PathFinder precedence.
For source-only qualification, extend `build_bundle.py` to stage an
isolated native bundle in the existing release proof executor. The proof
candidate has a closed probe-only manifest. `build_bundle.py` records the
named proof cell, bundle size and digest, compiler source identity, provider
catalog digest, target platform/architecture, Rust target, runtime ABI, and
guest input and oracle digests. The proof entry validates them against the
selected proof cell and authentic sealed bundle independently of the
production candidate loader. The native audit binds the executable's
architecture and linked runtime identities to the bundle coordinate through
the existing binary-architecture and runtime admission checks. Wheel tag
and minimum-platform claims remain in the existing production audit.
The probe catalog assigns the complete pinned `urllib` package a single
upstream owner. Its source and
summary inventories are required, and the generic object index stays
absent. Extend `verify_consumer.py` with a native-bundle-only source
provider probe entry using its existing candidate staging and guest
verification functions. This probe uses the named proof-plan cell and
its scoped receipt. The production release consumer retains its
bundle-and-wheel scope and its separate result schema.

Bind the probe purpose, exact bundle, input source and CPython output
digest into compilation and the native and linked WASM guest replay.
`consumer_replay.py` checks that same input and output pair instead of
using the production case's source. Both guests must reproduce the
CPython tuple, hostname and mutable scheme-policy outputs. Compilation
records must identify the selected upstream `urllib.parse` bytes.
Production candidate and receipt admission explicitly reject the probe
manifest and receipt purposes.
Regular installations keep their production owner until package cutover.
HF-855 owns the first production family, asyncio, and its Rust lifecycle
work. A production family moves with its complete package closure and
retires old producers and Rust entry points after consumer and cost checks.

Use the same qualification path to find further complete replacements. At
`dd82566f09df`, the local `email`, `argparse` and `logging` paths contain 10,503
tracked Python lines across 33 files. Each has a CPython 3.15.2 counterpart
with different bytes. This is a candidate retirement inventory. Compile and
execute the pinned closures, compare observable behavior and actual artifact
origins, and resolve shared blockers before removing their old owners. Count
net tracked Python across the repository, including generated files, tools
and tests. Record retired responsibilities alongside line counts.

Two independent payload assemblies from the same pinned inputs must
produce identical provider file inventories and bytes, catalog and summary
digests. A separate two-location installation of one seal tests relocation.
Extend `execution_root.stage_compilation_inputs` to project the admitted
provider catalog and every source, resource and summary member to its
bundle-relative coordinate. Verify canonical executable bits when the
sealed projection normalizes regular-file modes to 0444 or 0555. Re-admit
the exact provider inventory before launching a build. A missing, extra or
tampered member fails at this boundary. The Git checkout inventory remains
under its existing owner. Use the existing compilation-input custody and
guest case records. A source-only receipt qualifies source acquisition,
admitted selection and the specified execution cells. Generic object
publication needs its own receipts.

Then qualify V1-07's independently produced generic objects. Install the same
sealed toolchain into two fresh locations and build applications reaching
`f` and `f + g` from one unchanged provider. Require identical admitted
provider bytes and expected final symbols and guest output. Independently
check same-source retention, body and ABI changes, absent dependencies
becoming present, dead and live unavailable intrinsics, provider-to-application
references and exhausted specialization budget. The WASM cell exercises
linked exports, table placement and relocations through its own link and
guest runner. The target matrix gates publication of each object coordinate.

Exercise an import-closure-preserving application edit and an edit that adds
one demanded standard-library body. Check the reopened sources, recomputed
semantic summaries, regenerated objects and final binary symbols for each.
Exercise development and release guest codegen with the same host compiler
and record which semantic facts can be reused. Include one closure that fits
the small runtime tier, one that requires a higher tier, and an explicit tier
that excludes a required capability. Compare a warm incremental result with
a clean build of the same inputs. Race a provider-generation change against
publication and check that a rejected build leaves the previous product and
its record usable.

The installed witness runs with networking disabled, empty user caches,
and no checkout, host Lib, Rust toolchain, Cargo or developer-capacity guard
dependency. Declare the installed linker and other qualified tools it may
invoke. A compatible generic object is admitted. A legitimately unavailable
provider receives the specified target diagnostic or upstream optional-import
behavior. An unsupported artifact coordinate is visible at selection.
An explicitly authorized development or specialization configuration may
produce an object from the same sealed source after a genuine input change.
Missing data for a selected installed provider and tampering report
installation damage. Interrupted setup preserves previously verified bundles
and prevents use of the incomplete dependency environment.
Assert artifact origin, diagnostic, exit status and execution for each case.

Compare sealed source and summaries alone with the configuration that adds
generic objects on the five-import and larger application workloads.
Record installation and package bytes, source parses, summary and object
reads, rebuilt units, peak RSS and end-to-end cold, no-change and edit wall
time. Adopt generic packing per qualified cell when it improves ordinary
compile time within the existing release size and memory budgets. Reuse
the existing release consumer and proof cells.

### Long-term standard library performance

The first delivery goal is upstream behavior, deterministic provider selection
and reusable generic objects. Profile those products across core compilation,
application startup, hot stdlib calls and representative applications. Keep
whole-program stdlib specialization, proven immutable initialization and
Rust acceleration of measured kernels as longer-term work. A kernel proposal
names the real cost, preserves the upstream wrapper and observable semantics
where applicable, and earns adoption with native and WASM evidence plus a
maintenance and size comparison. Version and target expansion follow the
same evidence without making a full handwritten stdlib a release condition.

## Owner decisions and delivery order (2026-11-16)

> "We primarily care about supporting the latest minor version" for the first
> release; supporting more minors "will involve a lot of minutiae" and comes later.

Python 3.15 is the default and the only Tier 1 (release-blocking) Python.
Python 3.12, 3.13 and 3.14 remain buildable and tested as Tier 2, never
release-blocking. Part 1 admits 3.15, changes the default and migrates its
consumers; it lands before any source replacement. Part 2 builds version-keyed
source selection for the pinned 3.15 toolchain artifact. The 2026-12-14
[blocker-first order](../stdlib_lowering_plan.md#blocker-first-execution-order)
supersedes starting with asyncio. Resolve import blockers first, then the
socket and selector substrate, threading and asyncio, followed by core and
long-tail providers. Admission, source availability and
qualified behavior are separate facts. These decisions supersede this draft's
earlier four-minor vendoring proposal and pending-admission question.

> "Some of the asyncio and related tests have caused out of memory and crashed
> my computer in the past, and we don't want that to happen."

The explicit caps and isolated hazard procedure below are binding for all
proofs, including tests selected indirectly by a consumer or landing gate.
The requested review artifact is
`logs/agents/lane-stdlib-source/artifacts/design.md`, a byte-identical review
copy of this committed design, not a second authority. Repository hygiene keeps
raw evidence and review copies under ignored `logs/`; this maintained design
and its architecture pointer are the exact commit scope. The integrator recorded the binding review in the dated Correction below;
this worker launches no reviewer or other agent.

### Source selection progress and rollback (2026-12-14)

The [control and overlay](../stdlib_lowering_plan.md#source-first-progress-hf-1166-2026-12-14)
measure different questions. At 6e6a9896a8, hello grew from 26 to 253
planned modules. The entry reached only itself. Eight bootstrap roots
reached 242 modules. The machinery closure reached 231, overlapping those
roots. Time to refusal grew from a successful 31.467 seconds to 174.635
seconds cold and from 4.813 to 51.193 on retry. The failed build has no
executable and no successful ready time.

**Release index, zero custody movement (2026-12-15).** Ordinary discovery,
core roots and runtime import support now ask the same resolver for an SDK
candidate. The generated release index supplies the pinned release, root
exclusions, upstream receipts and runtime edges. Rust still verifies the
selected path and SHA-256 before admission. The compiler asks for a candidate
only after applying application and package precedence. Keep the origin
conflict check that exposed two owners for importlib in run 448f737c.
The first-slice control passed in `14ed5e38` at `ee5ef740c3` against
`38a93059f7`. The [five control programs](../stdlib_lowering_plan.md#source-first-progress-hf-1166-2026-12-14)
retained their reached and compiled counts, executable bytes and CPython
output. The full-source overlay below remains unqualified.

The generator subtracts SDK import identities and admitted receipts from
each release's Python inventory. The four targets have 0, 0, 0 and 39
missing identities. A path-only subtraction would count three extra gaps
on 3.12 and one on 3.13 because a module can become a package. The union
audit and import differential consume the derived gaps. Adding a second
provider fails generation. The 39-gap ceiling must fall as providers land.
No handwritten exception set or run-time source switch remains.

An index row binds target release, qualified identity, package role, relative
path, digest, owner and provider edges. Lookup respects admitted application
precedence and package locations. Parent and children change custody as a
closed package unit. Refuse conflicting origins or changed bytes. A migrated
member cannot fall through to an SDK copy. Bind only the requested target's
inventory, including its absences. An installed compiler uses the same
receipts as a checkout. [PEP 451](https://peps.python.org/pep-0451/)
distinguishes module identity, origin and search locations.

**Provenance.** The pinned generator snapshot at CPython v3.15.2 revision
`5e58eaad7c58df58dfa8ea549c87996e01dd1077` has 753 Python paths including
54 package initializers. Comparing the actual release tree to that snapshot
found no missing path. Of 2,060 Lib files, 693 lie outside test, tests and
idle_test. The header admits 688 of those and 65 test-tree files. The five
remaining files under __hello__ and __phello__ are frozen fixtures. There
are 1,367 test-tree files in total. The 952-provider implementation audit
counts SDK and extension providers as well. It is neither the source index
nor a provenance test.

**Demand.** Compute the least reachable set of observable bodies and bootstrap
effects. A mandatory core name is available without compiling its whole
dependency tree. Introduce a bootstrap edge only for a reached reader or
observable effect. Let a sealed summary discharge a read at image construction
when no reachable writer can change it. Reopen the dependency on a conflicting
writer. A deferred import retains its target in the image and does not publish
an initialized-module fact. Bootstrap and PEP 810 share the typed initialization
obligation. The 27 syntax refusals are a compiler capability gap.
The 2026-12-15 join of 321 failing Python providers to the pinned census
reaches lazy syntax in 262 required-import closures and the missing C
provider for `_sre` in 219. The counts overlap. Of those 262, 239 reach
`collections`. HF-1164 separates possible import identities from initialized
values in discovery. It does not yet enable a provider change. The migration
admits zero patches for them. A separately approved subset patch requires an
upstream digest, a rule and an expiry witness, and retires when that rule closes.
Share immutable body inputs across programs. Keep each program's roots, writers
and live module state separate. See [PyCG](https://arxiv.org/abs/2103.00587)
(ICSE 2021, paper) and [Native Image](https://www.graalvm.org/latest/reference-manual/native-image/)
(Graal compiler, GPLv2 with Classpath Exception). Neither import spelling nor
whole-Lib compilation proves a reached binding.

**Release gates and rollback.** Reproduce 26/27/41/181/47 modules and identical
output bytes on the five control programs before any custody move. Compare
same-host release builds for startup, size, peak memory, cold and ready wall
time. The 1,298 already retired encodings lines still need their matched cost
pair. The hello ceiling is 26 modules. Other cells may add only dependencies
justified by the program's own demand. A larger image or slower startup
requires a named Python observable, and every measurement must meet the
mandatory memory envelope. A refusal fails the gate.

Track the 654 overlapping SDK paths at the control revision, including five
identical copies, separately from the 228 SDK-only paths needing provider or
private-support classification. A bucket is the package closures unblocked by
one independently verified compiler rule, C provider or demand correction.
Report remaining counts before and after each change. The integrator reviews
the unifying diff before the first deletion. Migrate a bucket with its consumer
deletions only after native and Wasm oracle equality and the cost gates pass.
Revert dependent buckets newest first, each with its selection and deletions
together. Finish at zero local Python replacements and zero unclassified SDK
paths. No alternate provider or per-name fallback remains.

## Problem and evidence

Molt compiles a second Python implementation of much of CPython's standard
library. This loses APIs, changes semantics and adds runtime work. The existing
AST audit reports 131 pure-Python rewrites, 42 accelerated-Python rewrites and
172 pure-Python stubs for its 3.15 baseline. Those are retained audit results,
not a fresh census of this proposal. Its classifier accepts 90% identical
callables as CPython source and classifies intrinsic-reading rewrites separately;
neither label proves source provenance. All Python-implemented modules, including
the current Rust-backed category, belong to the migration.

HF-855 records release LLVM measurements on macOS arm64 against isolated CPython
3.12: await of a non-suspending coroutine uses 23,498 versus 1,976 instructions;
sleep(0), 90,619 versus 38,531; gather of ten tasks, 10,398,430 versus 594,946.
This proposal does not repeat those performance runs or claim a speedup.
The previous draft reported an installed-source identity probe, but this
relaunch has not recovered its receipt; it does not claim a fresh interpreter
verification. The pin authority records CPython 3.12.16, 3.13.18, 3.14.10 and
3.15.2. The retained HF-855 3.12 comparison says asyncio's entry has 47 lines and
base_events has 2,024. Molt's entry instead owns event-loop implementation.

The existing `_asyncio.py` proxies Task and Future back to the Python rewrite.
`tests/test_asyncio_private_module_surface.py` fakes that circular boundary and
therefore cannot qualify real accelerated types. Rust Future storage already
exists in `runtime/molt-runtime-asyncio/src/asyncio_core.rs`; task execution,
running-loop and context ownership also exist in `molt-runtime/src/async_rt`.
Reuse and reconcile them rather than adding another scheduler or Future store.

## Goals and limits

Every module implemented in upstream Python is selected through the typed target
from exact pinned source, plus explicitly recorded subset patches. The v1 toolchain captures 3.15 source. Older-minor source and behavior require their own evidence. Source
availability, semantic support and executed qualification remain different facts.
CPython C implementations select a source-rebuilt accelerator or an owned Rust provider with thin glue, according to the accelerator rules above. A completed family
deletes its Molt Python implementation and every consumer of retired interfaces.
Installed compilers, repository builds, development and release use the same
selection and bytes. No generated program uses a host Python interpreter.

This design owns acquisition, selection, packaging, provenance, reachability,
bootstrap demand, image initialization and sealed summaries. Coordinate changes
to shared compiler owners with the Rust pipeline. A blocked dependency keeps
the corresponding custody change open.

There is an explicit admission discrepancy: `CPYTHON_RELEASES` contains all four
pins, while `target_python_policy.py` admits only 3.12, 3.13 and 3.14 and defaults
to 3.12. The owner has settled admission; Part 1 corrects that discrepancy.

## Part 1: target admission and default, landed independently

`src/molt/target_python_policy.py` remains the one admission/default authority.
Represent its finite spellings with a closed `Literal` and annotated constants;
the admitted tuple gains 3.15 and the default becomes 3.15. Reuse the existing
`TargetPythonVersion` record and generated `CPYTHON_RELEASES` to resolve exact
release facts. Do not add a second version table or infer defaults from the host.
The tier owner remains `config/release_targets.toml`: remove its two 3.12
`tier1_cell` rows and retain the two 3.15 rows; regenerate `release_matrix.py`.
Do not add a competing tier field to target policy. Older targets remain in the
admitted set and the supported-target test families.

Resolve frontend and differential oracle commands through `python_interpreter`
and `PythonIdentityVerifier`, requesting the exact pinned 3.15.2 release for
qualification. The existing `PythonInterpreterRequest` already models an exact
patch; reuse it. `verify_target_python_command` currently accepts a matching
minor regardless of patch: the release-qualified path must require the exact
request, with wrong-patch and foreign-executable refusal tests. Keep a general
frontend minimum of 3.12+ distinct from release qualification on 3.15. Repository
drivers still run under the selected slot image; never change `.python-version`
or the active environment as a shortcut to choosing the oracle or frontend.
If the existing selected-image mechanism cannot execute the 3.15 frontend, fix
its owned interpreter boundary; if a change in `src/molt/frontend` is needed,
stop that item and return evidence to the integrator.

Migrate `tools/proof_plan.toml` by each cell's purpose, not a global text replace:
the Tier 1 witness paths and default-target native/LLVM/WASM differentials use
3.15; host-only tooling cells need no semantic-target claim. Preserve the serial
`r6.target-version-parity.py312/313/314` programs as cheap Tier 2 evidence and add
the equivalent 3.15 producer through the existing named-lane mechanism. Remove
old default assumptions from matrix IDs, job references, command templates and
fixtures together. A matrix row's Python value is insufficient if its argv still
forces 3.12. Preserve tests explicitly exercising old-minor behavior. Generate
workflow/proof projections through `tools/generators.py write/check`; never edit
their output manually. Release acceptance derives required Python cells solely
from the release matrix, so a Tier 2 failure remains visible without blocking a
release or silently dropping its tests.

The acceptance oracle is a build with the target selector omitted, on native
and LLVM, whose output and exact interpreter identity match isolated CPython
3.15.2. Run the existing differential basic smoke against the same oracle; an
explicit `--python-version 3.15` run alone cannot prove the default. Retain
target-metadata, wrong-oracle, removed-module and older-minor cases. Record
3.15-only semantic failures through `tools/ledger_edit.py open`, with source,
command and result evidence; ledger entry creation is not a passing result.
Reserved-path failures stop that item. No version-specific stdlib workaround
or verified-subset expansion belongs in this slice.

Update `docs/design/v0_1_support_matrix.md` with the dated owner quotations and
revised cells, plus README and getting-started default/explicit-target examples.
The checked-out AGENTS.md already says "pinned source" without the obsolete
one-pin-per-minor phrase; no gratuitous AGENTS edit is needed. That phrase is
in `stdlib_lowering_plan.md` and is reconciled in this design change.

## Architecture

### One source chain

Reuse `config/cpython_regrtest_sources.toml` for upstream commits and
`tools/gen_stdlib_module_union.py` for source capture and release generation.
`src/molt/_python_release_generated.py` stays a projection of receipted
`Include/patchlevel.h`, never a separately edited pin list.

The capture extends the existing release provenance. It binds exact original
bytes, encodings, file modes, package data and license texts to the pinned
Git tree. The managed interpreter's installed Lib files are independent
witnesses. Capture reports any mismatch and acquires upstream-only files from
the same pin. The full private-helper inventory is distinct from the public
module union. `Lib/test` stays with the regrtest harness.

The release pipeline publishes consumed files and a compact provider catalog
through the existing compiler payload and source-summaries producer. The
entry binds the upstream commit, blob identity and digest, optional admitted
patch, owner and exact target availability. Source extraction and admission
are bounded and atomic, with no path escape, symlink substitution or payload
rewrite during user compilation. Development and release select the same
provider bytes through the provisioned artifact.

### Patches and migration ownership

Store patches under `config/cpython_stdlib_patches/<construct>/<minor>.patch`.
Each construct has one record in that directory's `manifest.toml`: the existing
verified-subset rule, affected source paths, exact preimage and postimage hashes,
and ordered patch identities. A patch may have per-release hunks but cannot
combine unrelated constructs. Apply with exact context and zero fuzz into
private staging, check the postimage, then publish through existing atomic file
publication. No shell expansion, path traversal, external symlinks, executable
source imports or partial writes are permitted. Pin refresh requires explicit
reconciliation of every patch; unchanged pins with changed bytes fail closed.
No concrete subset patch is approved by this design.

Custody is two tables. `config/cpython_stdlib_members.json` pins each Python
module a release ships (path, SHA-256, Git object), and the compiler admits only
those bytes. A file under `src/molt/stdlib` is C glue or compiler-private
support. `tools/gen_stdlib_members.py` refuses a file there for a module the
release ships in Python: a Molt rewrite is a second semantics, not a provider.
A release module with neither a pin nor a provider is listed in the generated
index (`ReleaseIndex.missing`) and refuses at build time.

Owner, 2026-12-17: "pull the plug on it and just do it" and "You can land it
red." Custody flipped to the pins for every pinned Python module at once.
Failures burn down afterwards, one general mechanism at a time (HF-1166).

**Upstream Lib identity (HF-1341, 2026-12-19).** The revision in
`config/cpython_stdlib_members.json` names the source of every Python member.
The release inventory derives its exact revision and admitted paths from the
CPython source snapshot. The Git blob ID and SHA-256 for each admitted path
must both describe the bytes at that revision. The local Python environment
has a separate job as the interpreter and differential oracle. For example,
python-build-standalone build 20261026 changes certificate discovery in
`ssl.py` and supplies a different bundled pip version on 3.12.16. Interpreter
verification retains the build's own file identity. No distribution change
automatically enters a compiled program. Any required semantic change follows
the subset patch review above.

Only an explicit `molt setup --install-stdlib-sources RELEASE` may acquire the
files. Admit an exact supported release and request only its manifest-listed
`Lib/*.py` paths at that revision. Bound each read and the whole operation.
Verify the full cohort in private staging before publishing an immutable
revision directory under the repository toolchain store. On failure retire
only that attempt's staging. Concurrent publishers verify the winner. A
missing or damaged cohort must identify the failed input and the setup
command. Builds, generators, audits and doctor never fetch a file.

The compiler passes the published Lib directory and release through the
existing upstream root. Discovery verifies each selected member during
capture. It never scans all of Lib at build startup. The codec generator and
stdlib audit read that same source. Setup and doctor verify the complete
selected cohort. Closure requires independent comparisons with upstream Git
objects across all supported releases, rejection of a changed byte, and an
offline build using the admitted source root.

**Candidate lookup (HF-1166, 2026-12-16).** A runtime demand may
carry a string that cannot name a file in the portable source domain.
Empty components, separators, a drive separator or NUL exclude that
candidate before search. An explicit module entry still needs a
`ModuleName`. A valid string import may name a non-identifier file.
A missing provider does not prove the import succeeds at run time.

Linux probe 6969aa10 staged 418 verified release files for 68 package
roots in a temporary SDK. The managed ensurepip initializer differed
from the release, so the probe used the pinned bytes. The 6 GiB process
guard stopped the session after 85 of 322 rows. A control and 82 imports
had partial lowering (7,533 diagnostics). Two import graphs refused at
provider admission because a widget command reached lookup. This is
front-end evidence only. No module changed owner.

The original control reached 195 modules and lowered 126. All 82 partial import
graphs repeated the control's 69 first diagnostics. Of these, 19 stopped
at deletion and 15 at assignment (eight pinned sources and 26 SDK sources
in total). The initializer had a names-only assignment traversal and
excluded module deletion. Both now use the shared target traversal in the
Rust front end. Count a module as lowered only after its entire body
verifies, since a later statement can still refuse.

At 26ac582fda, Linux 011370ad lowered 164/195. Of the 34 assignment and
deletion witnesses, 30 cleared and four stopped at a later loop. Eight
others cleared through frame and exception handling. The 31 remaining
refusals split into 19 protected or loop suites, six declaration layouts,
four lazy imports, one annotation and one function definition. This
experiment staged 418 files. With those same files, f0578f5d3d (Linux
86a0a1a8) reached 187/195 including http.client. Eight first refusals
remain across four lazy imports, two function definitions, one annotated
assignment and one augmented assignment. It changed no production source selection. The annotation refusal in the SDK and its sibling in the support graph require the compiler to publish a deferred evaluator before module execution. Replacing these annotations with strings would change observable namespace behavior.

**Namespace evidence (HF-1166, 2026-12-16).** Comparing module-level
imports with the 3.15.2 AST across the 321 failing Python-owned providers
found 113 local sources importing `annotations` from `__future__` where
the pin does not, 18 with the opposite difference, two with that import in
both and 188 with neither. A string search misclassifies the documentation
in `pydoc_data.topics`. These counts measure source differences. Only an
executed module can establish the resulting namespace. Preserve upstream
imports and their actual bindings, including future-feature objects.

**Callable custody (HF-1035).** Module ownership determines the admitted
source. A callable takes its execution kind from its defining provider and
keeps it through aliases and re-exports. Assigning every binding in a glue
module the native kind would hide real Python frames. Today `_struct` and
`_pickle` import ten Python functions from their public consumers. Restore
the dependency direction by generating those native exports from the
provider declarations and compiling the public modules from the pin. A
release differential must check type, callability and identity across the
re-export, together with observable frame and callback behavior.

Generate a compact source catalog alongside the consumed sources. Dense
`StdlibModuleId` and `StdlibReleaseId` index flat tuples of source records.
Generate their closed Python enum types from the captured catalog through the
existing generator. Source spellings enter once at the import-scanner boundary;
arbitrary user package names remain open-ended inputs. They do not become
string-keyed optimizer facts. No handwritten family list duplicates this catalog.

### Target selection and import topology

The Rust resolver owns compiler-side source selection. It consumes the explicit
target Python and the admitted catalog through the existing build-input
contract. Use the ordered search roots and source identities already tracked by
discovery. Resolve the target before selecting the installed source release.

The semantic target and source release are different typed fields. The initial
admitted provider set captures exact 3.15 source. For any admitted older target,
a reachable request for a migrated family with no matching provider record
fails before compilation with a family-specific availability diagnostic.
Missing bytes for an admitted provider are installation damage. Test success
on an older target without the family, then add a reachable import and assert
the exact diagnostic and zero legacy provider admissions.

The older-target refusal is an availability rule with an exit condition.
Use the same provider pipeline to qualify a family from an already pinned
older minor when the package's exact source, resources, private dependencies,
target-specific semantics and native/WASM evidence pass. Publish a matching
catalog entry under its own source release. This can restore that import
while the target stays Tier 2. Preserve the existing 3.15-first rollout.
Record an explicit owner decision before expanding the release's promised
provider set. A release-blocking promotion is a separate decision in
the [support matrix](../../../../../design/v0_1_support_matrix.md).

Replace the assumption of a single unversioned `Path` with this selection across
CLI build records, import resolution, graph discovery, source scanning and
fingerprinting. The selection has explicit roots for versioned Python and common
C glue, with one source record per known stdlib module. It is not an ordered
search fallback: the record names exactly one file or an unavailable result.
An absent owned file is a corrupt compiler installation and fails closed.
Normal user-module shadowing keeps the existing import-topology semantics;
once an import resolves to stdlib custody, the catalog controls its source.

Relative package imports, `from ... import ...`, submodule discovery, module-name
reconstruction, resources and traceback paths must use the selected package
identity. They cannot reconstruct paths beneath the old single root. A migrated
package must migrate its whole source package; do not load its parent from one
minor and children from another. A reachable private helper is part of the same
closure even if its public module union omits it. Version-absent modules cannot
fall through into the old union's copies.

Reuse the existing source leases and import topology for reads and mutation
detection. Bind the catalog digest to custody of the whole build. Bind the
selected release and the recorded source and resolution reads to each dependent
query or reusable artifact. The emitted program gets existing typed target
facts and its application module registry. The compiler owns SDK catalog
selection. Platform branches use the existing target
plan. A failure to fold an unsupported target branch is compiler evidence, not
permission to rewrite upstream Python around it.

### Asyncio's boundary

Migrate the full target-version asyncio package first. All Python algorithms,
including event-loop policy, queues, locks, task groups, streams and callbacks,
come from upstream. `_asyncio.py` becomes thin bindings to Rust Task and Future
types and running-loop/task-context primitives. Remove its lazy proxy classes;
the new types must preserve identity, subclassing, callbacks, context, cancellation
and exception behavior. CPython's optional pure-Python reference implementations
remain upstream source; they cannot hide a missing required accelerator.

Reuse Future storage from `molt-runtime-asyncio`, task/coroutine execution and
`TaskContextBinding` from `molt-runtime`, and existing selector/socket/platform
primitives. One task owns its context and result references; its existing GC
visitation and shutdown path must enumerate every retained edge. Future completion
is a single pending-to-result/exception/cancelled transition; callbacks are
scheduled on the owning loop in registration order under captured contexts.
Callbacks may re-enter and register callbacks: detach the completed callback
batch before invoking Python; do not hold a state mutex across callbacks.
Cancellation, task wakeup and loop restoration must retain exception ordering.

Retire Rust implementations of upstream Python algorithms only after tracing
all callers and retaining a before/after cost comparison. Likely candidates
include asyncio queue, lock, semaphore and helper algorithm entries. The existing
Rust Future store is a donor, not automatically dead. `async_rt` also implements
Python coroutine protocols independent of asyncio; do not delete it as a family.
No second scheduler, name cache, method-name dispatch or pointer-keyed state store
is introduced. Fixed registered names use generated `NameId` only. Changes to
runtime bindings originate in `manifest.pyi`/`runtime_abi.toml` and regenerate
consumers. If a generator requires changes to a reserved backend, return the
cross-lane dependency before implementation.

## Global invariants

1. **Pin custody:** every upstream byte traces to the existing source pin and an
   exact blob; installed interpreter release and source origin are recorded.
2. **Target custody:** every selected source is a function of the admitted target
   and catalog, never host state; source capture alone admits no language target.
   Semantic target and source release are distinct typed identities. V1 captures
   3.15 initially. A missing target-family provider fails at selection.
   A qualified matching-source provider may serve a Tier 2 target.
3. **Single owner:** a module/release has exactly one source owner; migrated
   modules have no legacy candidate, proxy or silent fallback. Package closure
   cannot mix minors. Unavailable and corrupt are distinct outcomes.
4. **Patch custody:** output equals exact original bytes plus the recorded ordered
   subset patches. A compiler workaround cannot be registered as a subset patch.
5. **Publication:** capture and generation are failure-atomic, deterministic and
   unchanged-input writes are zero. Compilation consumes immutable projections.
6. **Artifact closure:** source selection, package resources, licenses and source
   digests survive wheels, source distributions, bundles and shared stdlib objects.
7. **Runtime ownership:** existing task/loop/context stores have one owner;
   Future completion schedules each registered callback once without losing GC
   edges or invoking Python under a state lock. Registered names are `NameId`.
8. **Qualification:** source equality is not behavioral parity; a family lands
   only with affected consumer, differential and applicable regrtest evidence.
   Unqualified target/backend/profile cells and reserved defects stay explicit.
9. **Admission and tiers:** the default is 3.15 and the only release-blocking
   Python is 3.15; 3.12-3.14 stay admitted and tested Tier 2. Policy, exact
   interpreter selection and generated release/proof consumers agree. Existing
   generator checks and release-matrix tests enforce the single tier authority.
10. **Bounded execution:** affected concurrent/process tests have at most two
    workers, explicit 6/24/48 GiB limits and timeouts. The spinning-loop hazard
    runs alone for at most 60 seconds. A guard trip stops the family until its
    cause is fixed; raising a cap cannot qualify a run.

## Binding skeleton (illustrative, not production code)

The generated catalog owns the closed IDs and `SourceOwner` enum. `SourceOwner`
has UPSTREAM_PYTHON, C_GLUE, UNMIGRATED and UNAVAILABLE variants. `SourceRelease`
is captured release metadata independent of target admission. `VerifiedSubsetRule`
is projected from `config/verified_subset.toml`, not a free-text patch reason.
SHA-256 and Git object IDs use distinct immutable value types. Source paths are
`PurePosixPath`, admitted beneath the owning root. The wire decoder uses typed
records and exhaustive cases; no `Any` enters these interfaces.

```python
# src/molt/target_python_policy.py; sole admission and default authority.
TargetPythonShortVersion = Literal["3.12", "3.13", "3.14", "3.15"]
SUPPORTED_TARGET_PYTHON_SHORT_VERSIONS: tuple[TargetPythonShortVersion, ...] = (
    "3.12",
    "3.13",
    "3.14",
    "3.15",
)
DEFAULT_TARGET_PYTHON_SHORT_VERSION: TargetPythonShortVersion = "3.15"


# src/molt/python_interpreter.py; retain the existing request and verifier.
def verify_target_python_command(
    command: Sequence[str],
    *,
    target_python: TargetPythonVersion,
    env: Mapping[str, str] | None = None,
    cwd: Path | None = None,
    timeout: float = 10.0,
    verifier: PythonIdentityVerifier,
) -> tuple[bool, str]:
    """Verify the physical oracle against the pinned target (I1, I9).

    Requires: admitted target with release facts from CPYTHON_RELEASES; argv
    is a physical command, and env is the existing open OS environment boundary.
    Ensures: true only for the exact CPython release and admitted executable;
    preserve the existing false-plus-diagnostic return for failed verification.
    Raises: no new public exception; request/identity failures become diagnostics.
    """
    ...


# tools/gen_stdlib_module_union.py; extend the existing generator owner.
def capture_stdlib_sources(
    source: CPythonSource,
    interpreter: PythonInterpreter,
    upstream: Path,
) -> CapturedStdlib:
    """Capture Lib inputs and admitted provider-recipe inputs under invariants 1 and 5.

    Requires: upstream revision and exact interpreter identity are verified.
    Ensures: sorted typed file receipts, complete private-helper inventory,
    licenses, explicit upstream-only origins for absent installed files,
    and provenance for original and generated accelerator inputs.
    Raises: source mismatch, unsafe path, changed input or incomplete capture;
    the previous snapshot remains intact on every refusal.
    """
    ...


def render_stdlib_sources(
    captured: CapturedStdlib,
    patches: tuple[SubsetPatch, ...],
) -> tuple[GeneratedSource, ...]:
    """Render source bytes, receipts and types under invariants 3, 4 and 5.

    Requires: exact pin receipts and admitted subset-rule patch records.
    Ensures: deterministic outputs, one owner per module and zero patch fuzz.
    Raises: preimage/postimage mismatch or duplicate owner before publication.
    """
    ...
```

The asyncio implementation retains the existing ABI entry signatures until the
review settles the full accelerator surface; this skeleton binds the internal
completion boundary. `FutureRef` is a typed borrow of existing Future storage,
not a second allocation or registry. `FutureCompletion` is a generated closed
sum with result, exception and cancellation payloads. Add its declaration to the
owning runtime lifecycle schema when that schema is identified during review;
do not invent a parallel generator. This schema owner is an explicit review
question, not an implementation-ready claim.

```rust
// runtime/molt-runtime-asyncio/src/asyncio_core.rs
/// Complete the existing Future storage and detach its callback batch (I7).
/// Requires: a live typed reference and owned payload under its runtime token.
/// Ensures: one terminal transition and one ordered callback batch; no Python
/// callback runs while the state is borrowed or locked. Callback dispatch uses
/// the existing loop, carries contexts, and visits retained edges for GC.
/// Errors: InvalidState for an already terminal Future; failure preserves the
/// prior state and payload custody. Cancellation's bool API wraps this result.
fn complete_future(
    py: &molt_runtime_core::PyToken,
    future: FutureRef<'_>,
    completion: FutureCompletion,
) -> Result<ReadyCallbacks, FutureTransitionError> {
    todo!()
}
```

String audit: upstream source text, user-visible diagnostics, filesystem paths,
Git URLs and arbitrary user import spellings are open data and remain text at
their boundaries. Release/module identities, provenance roles, owner kinds,
patch rules, future state and error kinds are closed typed values. JSON/TOML
keys are wire syntax only. Digests are newtypes, not generic strings. No new
string-keyed compiler fact, untyped signature, cache or environment variable is
part of this design. `Sequence[str]` is OS argv and `Mapping[str, str]` is the
existing open process environment, not a closed compiler fact map; the boolean
and diagnostic pair preserves the existing verification interface. Version
spellings use the one policy's closed Literal and release records, not free text.
The existing pin parser's string fields are decoded once
into typed capture records; this does not authorize a project-wide parser rewrite.

## GoldfishContext and consumers

Read these files from the assigned source revision. This is a proposed consumer
map, not permission to edit reserved paths. Generated siblings come from their
listed generator. At implementation, a new consumer discovered by the same
mechanism joins the slice before landing; an unreconciled consumer blocks it.

| Boundary | Existing consumers and intended change |
| --- | --- |
| Target default and exact interpreter | `src/molt/target_python_policy.py`, `src/molt/target_python.py`, `src/molt/python_interpreter.py`, `src/molt/python_environment_identity.py`, `src/molt/host_python.py`, `src/molt/cli/build_inputs.py`, `build_pipeline.py`, `external_native.py`, `tests/molt_diff.py`, `tools/dev.py`, `.github/actions/setup-project/action.yml`: distinguish frontend execution from semantic target, route default/oracle through the policy, and preserve exact physical interpreter identity. `.python-version` and `uv.lock` retain development-image custody. |
| Tier and proof projections | `config/release_targets.toml`, `config/verified_subset.toml`, `tools/gen_release_matrix.py`, generated `src/molt/release_matrix.py`, `src/molt/verified_subset.py`, `tools/verified_subset.py`, `tools/release/consumer_replay.py`, `tools/proof_plan.py`, `tools/proof_plan.toml`, generated workflows declared by `tools/generator_manifest.toml`: remove 3.12 Tier 1 cells, preserve admitted Tier 2 targets, migrate default-target cells and their references together. |
| Admission-dependent generators | `tools/gen_stdlib_module_union.py`, `tools/gen_host_capabilities.py`, `tools/gen_token_metadata.py`, `tools/gen_python_numeric_errors.py`, `tools/check_table_drift.py`, `tools/generator_manifest.toml` and all their manifest-declared output siblings: generate 3.15 projections from pinned source and selected interpreters, without borrowing host metadata. Reserved output changes are returned to their owner. |
| Policy fixtures and direct readers | `tests/cli/test_cli_target_python.py`, `test_cli_target_python_coverage.py`, `tests/test_target_python_oracle.py`, `test_python_runtime_identity.py`, `test_module_registry_gates.py`, `test_proof_plan.py`, `test_table_drift_gate.py`, `test_generator_manifest.py`, `tests/tools/test_release_supply_chain.py`, `test_setup_project_inputs.py`, `test_dev_py.py`, `test_verified_subset.py`, `test_gen_python_numeric_errors.py`, `test_gen_token_metadata.py`, `tests/cli/test_cli_cache_fingerprint.py`, `test_cli_module_graph_cache_authority.py`, `test_cli_import_collection.py`, `test_cli_lowering_cache_tooling_scope.py`: separate default assumptions from intentional version tests and update fake release/interpreter records at their real boundary. |
| Memory and timeout readers | `src/molt/environment_registry.toml` and generated `_environment_registry.py`, `tools/harness_memory_guard.py`, `tools/memory_guard_core/harness_outcomes.py`, `tools/ci_resource_env.py`, `tests/conftest.py`, `tests/process_guard_common.py`, `tests/test_molt_diff_memory_guard.py`, `tests/test_cpython_regrtest_memory_guard.py`, `tests/test_harness_memory_guard.py`, `tests/tools/test_ci_resource_env.py`: reuse the existing registered limits, verify effective child environments, and retain guard receipts; no new environment selector or guard registry. |
| Pins and capture | `config/cpython_regrtest_sources.toml`, `config/cpython_stdlib_snapshot.json`, `tools/gen_stdlib_module_union.py`, `tools/cpython_regrtest.py`, `src/molt/_python_release_generated.py`, `src/molt/target_python.py`, `src/molt/target_python_policy.py`: preserve pin/admission split; extend existing capture and typed source projections. |
| Generated source and patches | Sealed compiler payload, generated provider catalog, `runtime/molt-discovery`, `config/cpython_stdlib_patches/manifest.toml` and construct patches: source selection and reproducible subset changes. `tools/generator_manifest.toml` owns all output registration. |
| Resolution and package closure | `src/molt/cli/module_resolution.py`, `build_inputs.py`, `models.py`, `module_graph.py`, `module_dependencies.py`, `module_stdlib_policy.py`, `python_import_resolution.py`, `python_import_topology.py`, `frontend_pipeline.py`: pass selection instead of assuming one unversioned path; keep existing topology/lease authority. |
| Source identity and artifacts | `src/molt/cli/module_source.py`, `module_graph_cache.py`, `cache_fingerprints.py`, `python_source_closure.py`, `python_source_closure.toml`, `backend_cache_setup.py`, `src/molt/logical_source_paths.py`, `src/molt/typed_cache.py`: update role tables, source captures and shared-stdlib identity consumers; no new cache. |
| Packaging | `pyproject.toml`, `tools/release/compiler_payload.py`, `tools/release/build_bundle.py`, `packaging/bootstrap.py`: package versioned source, resources and notices; preserve snapshot omission; test installed paths without checkout borrowing. |
| Audits and inventories | `src/molt/stdlib_intrinsic_policy.py`, `tools/check_stdlib_intrinsics.py`, `tools/check_stdlib_intrinsic_surface.py`, `tools/stdlib_full_coverage_manifest.py`, `tools/stdlib_intrinsics_ratchet.json`, `tools/gen_stdlib_members.py`, generated `tools/stdlib_module_union*.py`: iterate target-selected sources; refuse provenance-free Python ownership and stub regeneration over migrated modules. Intrinsic backing is not source origin. |
| Asyncio Python | Delete migrated `src/molt/stdlib/asyncio/*.py`; replace `src/molt/stdlib/_asyncio.py` proxy boundary with real typed bindings. Capture every upstream 3.15 package file, including private dependencies. |
| Asyncio Rust donors | `runtime/molt-runtime-asyncio/src/{asyncio_core,asyncio_queue,asyncio_helpers,bridge,lib}.rs`, `runtime/molt-runtime/src/asyncio_bridge.rs`, `async_rt/{awaitable,cancellation,generators_async_future,task}.rs`, `async_rt/scheduler/{task_state,mod}.rs`, `async_rt/scheduler/asyncio_runtime/{loops,task_registry,event_waiters,token}.rs`, `async_rt/event_loop/` and `async_rt/io_poller/`: reuse existing Future, task and I/O ownership; retire only proven dead Python-algorithm helpers. |
| Runtime registrations | `runtime/molt-runtime/src/intrinsics/{manifest.pyi,public_objects.toml,categories.toml}`, `runtime/runtime_abi.toml`, `runtime/molt-ir/src/tir/runtime_names.toml`, `tools/gen_runtime_names.py`, `tools/gen_intrinsics.py`, generated attached exports and resolvers: migrate signatures, names, public identities and retired producers together. Reserved generated outputs require integrator routing. |
| Test fakes and path readers | `tests/test_asyncio_private_module_surface.py`, `tests/stdlib_intrinsic_registry.py`, `tests/test_native_async_shutdown_refcount.py`, `tests/test_native_async_protocol.py`, `tests/test_wasm_async_protocol.py`, `tests/test_stdlib_stubs.py`, `tests/test_check_stdlib_intrinsics.py`, `tests/test_stdlib_intrinsic_import_evidence.py`, `tests/test_stdlib_intrinsic_registry.py`, `tests/conftest.py`: replace circular fake success and migrate source-path/finalizer lists. Keep independent lifecycle oracles. |
| Compiler/source tests | `tests/cli/test_cli_module_resolution_authority.py`, `test_cli_module_stdlib_policy_authority.py`, `test_compiler_source_root.py`, `test_cli_cache_fingerprint.py`, `test_cli_source_closure_receipt.py`, `test_cli_python_source_closure.py`, `test_source_scan_authority_closure.py`, `test_installed_compiler.py`, `test_cli_shared_stdlib_cache.py`, `test_cli_native_link_stdlib_cache.py`, `tests/test_target_python_oracle.py`, `tests/test_cpython_regrtest_memory_guard.py`, `tests/tools/test_gen_stdlib_module_union_memory_guard.py`: extend existing source/target and pin fixture boundaries. |
| Proof selection | `tools/proof_plan.toml`, `tools/gen_diff_lanes.py`, `tests/differential/stdlib/TESTS.txt`, `tests/differential/basic/CORE_TESTS.txt`, `tests/differential/COVERAGE_INDEX.yaml`, `tools/cpython_regrtest_core.txt`, `tools/cpython_regrtest_skip.txt`, `tools/suite_honesty/differential_expectations.json`: register new source globs and changed readers; select real producers and remove only proven obsolete skips. |
| Public contracts | `README.md`, `docs/getting-started.md`, `docs/design/v0_1_support_matrix.md`, `docs/spec/areas/compat/plans/stdlib_lowering_plan.md`, `docs/internals/source_scan_authority.md`, stdlib surface/audit generated documents and `docs/agent/V1_HANDOFF_FINDINGS.md`: quote the owner decisions in changed owning docs, explain selected source and qualify only demonstrated cells. No parallel burndown. |

The retained `logs/agents/stdlib-ast-diff/{stdlib_ast_diff.py,stdlib_report.py}`
are audit inputs, not production runners. Their flat-root and handwritten
four-version assumptions must consume explicit selected source roots and pins
when rerun. Keep historical similarity counts for comparison and add exact
source/patch provenance classification. Do not hide the Rust-backed Python
rewrites, zero-callable modules or unresolved dynamic surfaces behind a green
similarity count. Keep C-module stubs in a separately listed residual inventory.

Extensions beyond the starting aperture are `pyproject.toml`, `packaging/`,
`.github/` generated workflows and setup readers, `runtime/molt-runtime-asyncio/`,
`runtime/molt-runtime/`, `runtime/runtime_abi.toml` and the existing runtime name
authority `runtime/molt-ir/src/tir/runtime_names.toml`, with generated outputs
owned by these inputs. `.python-version` and `uv.lock` are read-only environment
authorities in this proposal. No reserved path or descendant is writable.

## Verification and rollout

1. After integrator review, implement and land Part 1 with default native/LLVM
   builds, existing basic smoke and serial older-minor Tier 2 cases, then the
   generators check, exact-path consumer gate and landing precheck. Only then
   make source capture/selection and the asyncio closure concrete. Use the
   exact 3.15 source pin and interpreter identity. Keep
   capture independent from target admission. Stop at a source mismatch before
   generating replacements. Measure snapshot and package bytes so the duplicate
   original and consumed payload storage costs are visible.
2. Extend existing source/generator tests: wrong tag/revision, wrong interpreter
   patch, modified installed source, missing cross-OS file, non-UTF-8 resource,
   unsafe path, patch preimage mismatch, failed publication, duplicate ownership,
   removed module and unchanged-input no-write. Test that source capture cannot
   itself change admission. A crafted fixture must fail for a plausible provenance defect.
3. Exercise versioned resolution with a host/target mismatch, relative imports,
   package resources, negative membership, corrupted installs and stale shared
   stdlib artifacts. Build from installed payloads as well as the checkout.
   No test may fake a generated source catalog with an impossible record shape.
4. Qualify asyncio with isolated exact-release CPython as the independent oracle.
   Start with existing `asyncio_basic.py`, `asyncio_sleep_result.py`,
   `asyncio_future_protocol_identity.py`, `asyncio_future_callback_context.py`,
   `asyncio_future_invalid_state_messages.py`, `asyncio_gather_cancel_order.py`,
   `asyncio_task_current_identity.py` and task-group exception-order cases, then
   the remaining affected asyncio differential family. Exercise native and LLVM
   using one `tests/molt_diff.py --build-profile release --target native,llvm
   --jobs 2` invocation per selected batch under the caps below, and the owning
   WASM cell under the same limits. One diff
   run per checkout; sources remain fixed while any dependent build runs.
5. Select CPython `test_asyncio` cases admitted by spec 0216, including Futures,
   Tasks, contexts and cancellation. Existing broad asyncio skips are not proof.
   Inspect the runner's selected tests and actual result records; a skipped or
   host-only run proves no compiled behavior. Reconcile `host_python_cmd`'s
   legacy project-scoped uv selection with the canonical resolved interpreter
   before using it. Reserved compiler failures get a minimized input, exact
   source/tool/target identities and diagnostic; no stdlib workaround.
6. Runtime changes select the focused tests of what changed, Clippy and
   builds in their declared feature/profile cells; postsubmit runs every
   reached crate's library tests. A zero-test producer is insufficient. Include GC cycles, repeated loop
   construction, cancellation races and shutdown/refcount behavior.
7. Compare the same whole programs before/after and against CPython `-I`:
   retired instructions and sampled runtime calls per iteration for await,
   sleep(0) and gather; output, wall time, peak process-tree RSS, allocations,
   startup, binary/package size and cold/no-change compile time. Use existing
   `opt_explorer`/performance authorities and platform time tools. Do not claim
   that source vendoring by itself fixes direct coroutine-call lowering.
8. Rerun the AST audit per family with exact selected version roots. Require
   byte/patch provenance and deletion of the old owner as well as falling
   rewrite counts. Reconcile required intrinsics and generated audits. Run the
   exact-path consumer gate, then the mandatory plain-environment landing
   precheck. Commit each green family and use the authorized leased landing;
   the integrator reviews landing and owns lane retirement. No family is
   reported landed without observing its SHA on main.

After asyncio, rank families by imports in the existing differential corpus and
benchmarks, recording static versus observed import evidence separately. Do not
invent the ranking now. Advance complete package closures; where a reserved
defect blocks one, preserve its evidence and return that item to the integrator.
No extra runner, proof registry or standing benchmark gate is proposed.

### Mandatory memory envelope

Every differential or test run executing asyncio, threading, socket, subprocess
or event-loop programs has at most two jobs (pytest `-n 2`, regrtest `--workers 2`,
or the runner's equivalent). Use these existing environment variables explicitly:

```text
MOLT_DIFF_MAX_PROCESS_RSS_GB=6
MOLT_DIFF_MAX_TOTAL_RSS_GB=24
MOLT_DIFF_MAX_GLOBAL_RSS_GB=48
MOLT_MAX_PROCESS_RSS_GB=6
MOLT_MAX_TOTAL_RSS_GB=24
MOLT_MAX_GLOBAL_RSS_GB=48
MOLT_TEST_PROCESS_TIMEOUT_SEC=120
```

Inspect effective child limits before a run, including runner-specific timeout
overrides; setting a variable unused by a runner proves nothing. The shared
fallbacks carry the same caps. A suite's shorter per-test timeout is retained.
Never run the full asyncio corpus at default parallelism. The known
`asyncio_close_running_loop` hazard spins when `loop.stop` is called by a
`call_soon` callback inside `run_forever`: until fixed, exclude it from family
batches and execute it alone with one job and a verified 60-second per-test
timeout under the same RSS limits. After a guard trip, stop that family, retain
the guard receipt and fix the cause before resuming; never raise a cap. Do not
kill ambiguous host processes. No asyncio execution is needed for this design
artifact, and none is claimed here.

Invoke tools from this checkout through `env -u VIRTUAL_ENV
-u UV_PROJECT_ENVIRONMENT uv run --no-project python tools/venv_exec.py ...`.
For landing precheck also unset `CARGO_TARGET_DIR` and select a data-volume
`TMPDIR`, using the runner's plain environment. Never pass uv `--python`, call a
bare `python3`, or source a lane environment script. Save receipts under
`logs/agents/lane-stdlib-source/artifacts`. Freeze sources during dependent
builds; execute one differential run per checkout. The pre-review commit is
design-only, not a qualified implementation or release.

## Alternatives and risks

**Read the build host's Lib on every compile:** smaller checkout, but changes
semantics with host installation, misses cross-platform files and fails offline
installed-compiler custody. Rejected for invariants 1, 2 and 6.

**Four vendored minor trees now:** maximizes exact source correspondence but
multiplies patch reconciliation and qualification ahead of the first release.
The owner explicitly chose 3.15-only vendoring for v1. The mechanism remains
version-keyed; adding another source release later needs its own receipts.

**A shared source release across targets:** requires independently qualified
older-target syntax and behavior. Prefer the exact pinned source release
per admitted target. The initial 3.15 artifact defines the first available
coordinate. Each added provider enters through its own catalog and proof.

**Acquire a content-addressed tree during toolchain assembly:** the release
producer seals the bytes and the installer admits them. The user compile
resolves only installed artifacts. The existing source-summaries and object
stores remain the consumers. Compare packaged bytes and checkout footprint
before choosing the physical split between source, summaries and objects.

**Ordered overlay paths or retained proxy shims:** apparently easier incremental
migration, but silently selects legacy code and can mix package versions. Explicit
per-module ownership is required. Temporary unmigrated records expose debt and
are deleted with their last producer; they never shadow a migrated record.

**Replace Rust async wholesale:** discards working task, context, I/O and lifetime
mechanisms with no measured replacement. Reuse those donors; remove only the
algorithms whose Python producers have migrated and whose cost is recovered.

Principal risks are upstream constructs outside spec 0216, compiler limitations
on large upstream modules, incomplete `_asyncio` type identity, source-capture
size, and target/OS resource omissions. Exact source capture and failure-atomic
publication address supply-chain drift; adversarial source/installation tests
address missing inputs. Runtime ownership and differential tests address semantic
drift. The reserved-path rule and unresolved Tier 2 source-compatibility risk remain explicit limits,
not permission for patches. No implementation, parity, performance improvement
or family landing is claimed by this design.

## Primary sources and review questions

- CPython source identity is the 3.15 commit in
  `config/cpython_regrtest_sources.toml`; inspect `Lib/asyncio`,
  `Modules/_asynciomodule.c`, `Lib/test/test_asyncio` and `LICENSE` at that pin.
  Older pin records remain interpreter/metadata authorities, not a mandate to
  vendor older trees. The retained audit was read from the canonical checkout's
  `logs/agents/stdlib-ast-diff/report.md` on 2026-11-16; this slot has no copy of
  the old interpreter-probe receipt. Its historical counts are not rerun proof.
- [Python license](https://docs.python.org/3/license.html): retain upstream license
  and copyright notices, incorporated-code notices and a summary of changes in
  source and binary distribution. Ship the pinned notices, not this web page.
- [GraalVM Native Image build configuration](https://www.graalvm.org/latest/reference-manual/native-image/overview/BuildConfiguration/)
  documents configuration packaged with its owning artifact. The applicable
  principle here is self-contained compilation inputs; it does not prove Python
  compatibility or authorize runtime class loading.
- EGM's installed `resources/document_standards/feature-spec-standard.md` supplies
  the alternatives/risk bar. The dated Correction below records the integrator verdict.

The integrator's review must preserve settled 3.15 admission/default and tier
policy, and settle the exact generated lifecycle type owner for accelerated
Future/Task state and the accelerator's public type binding surface. Challenge
the explicit 3.15-source mapping for older semantic targets against the promise
to keep Tier 2 buildable, complete package/resource closure, target selection
ordering, migration rows as explicit debt rather than fallback, all direct path
readers, fake `_asyncio` success, and deletion of any fast path before cost proof.
The dated Correction below settles those questions for implementation.

## Relaunch evidence boundary

Inspected slot-04 on `lane/stdlib-source`, HEAD
`3720765f73bc4dac0343b0a0a1b29782c5f0c85c`. Its two existing dirty paths were this
draft and the lowering-plan pointer; both were reused. Relevant source history:
`0a9931e7fc` separates target admission from pinned release facts, `d0a4d83169`
owns the closed-world stdlib architecture, and `3720765f73` opens HF-855.
The startup context command exited 2: eight errors and one warning in the
existing proof-queue audit, with no active proof record or coordination claim.
This is not a compiler failure or a passed qualification. The startup upstream
tip `da713e6eb5e079a729c093b895c43866a031a53a` adds HF-858 in the ledger and
finding-ID projection. Preserve those independent changes on integration.

This revision reconciles four mechanisms in the prior draft: stale target
admission/default assumptions and their release/proof siblings; four-minor
capture scope versus the owner's 3.15-only source scope; unsafe four-job asyncio
proof guidance and its indirectly selected test siblings; and an unreceipted
interpreter probe stated as fresh verification. Only the design and owning
architecture pointer change now. All native/LLVM/WASM, Python-minor, platform,
package and runtime behavioral cells remain unverified by this relaunch.

## Integrator Correction (2026-11-16, target and lifecycle decisions)

Design review by the integrator (Claude). The design is accepted with these settlements;
implementation starts with Part 1.

1. **Future/Task lifecycle owner.** One typed lifecycle state machine (AGENTS: typed
   identity and state machines from one generated source), owned by `molt-runtime-asyncio`,
   reusing its Future store. The `_asyncio` public types (Future, Task, the running-loop and
   task-context entry points) are runtime classes declared in
   `runtime/molt-runtime/src/intrinsics/manifest.pyi` / `runtime/runtime_abi.toml` and
   regenerated. They are bound by typed id and generated `NameId` only, never looked up by
   name.
2. **Older semantic targets (Tier 2: 3.12, 3.13, 3.14) under 3.15-only vendored source.** A
   module migrated to pinned source is REFUSED for an older target, with a
   diagnostic naming the family and stating that it is available for target 3.15 in this
   release (AGENTS: refuse unsupported cells early with useful diagnostics). No Molt Python
   rewrite is retained to serve older targets, because that would be a second semantics.
   Older targets stay buildable for programs that do not use a migrated family. Their
   failing Tier 2 cells become owned expectations on an open ledger row, never silent drops.
   This also avoids parsing 3.15-only syntax with an older frontend. Per-minor vendored
   trees are post-v1 work (owner: "later we can explore supporting more minor versions").
3. **Accepted as written:** package and resource closure from the full inventory (not the
   public union); target selection by the typed target only; migration gaps as explicit
   ledger debt, never fallback; every direct path reader migrated; `_asyncio` must refuse,
   never fake success; Rust fast paths deleted only with a before-and-after cost comparison
   and every caller traced.

## Part 1 status (2026-11-18)

Part 1 is complete: `target_python_policy` admits 3.12-3.15 with default 3.15;
`config/release_targets.toml` holds only the two 3.15 Tier 1 cells; oracles and
the regrtest host resolve the exact pinned release. Admission landed on
2026-11-17 with the default held at 3.12; the default moved to 3.15 when HF-901
closed. Verification settled four points:

1. **PEP 667 frame-locals writers are a closed-world fact (HF-901).** From 3.13 a
   callback may rebind a running function's fast locals through a `frame.f_locals`
   proxy. The namespace graph now records every `f_locals` read (an attribute
   read, or the literal name passed to a call) and names the program's first one,
   or a native extension, as `PythonNamespacePremise.frame_locals_writer`. With
   none, a 3.13+ target keeps a function's locals in SSA across callbacks as 3.12
   does; with one, it keeps the conservative 3.13 rule, and the build's binding
   diagnostics name the writer. Before the fact, target 3.15 retired 11.0x the
   instructions of 3.12 on bench_attr_access and 7.6x on bench_struct.
2. **Older frontend, newer target.** The development image stays CPython 3.12
   (owner correction above). `_parse_source_for_target` parses with the host
   grammar and names the target's frontend only for source the host cannot parse.
   Evidence: over 9,320 files of CPython 3.12.16 and 3.15.2 Lib and Molt's own
   tree, every file both parsers accept has the same normalized AST, and no file
   that 3.12 accepts is refused by 3.15. Qualification cells still compile under
   the exact target release (molt_diff's managed frontend).
3. **`project.requires-python` constrains the target.** The default target
   serves when the project admits it, else the newest admitted target it admits.
4. **Absent 3.15 modules.** The release index measures 39 missing Python
   modules on 3.15.2. The union gate rejects stale gaps. No stub stands in
   for a missing provider.

Proof-plan cells keep the development interpreter (3.12) as their harness. Every
differential lane names its target explicitly; `r6.target-version-parity.py315`
compiles and compares on the pinned 3.15 release, and the lanes that name 3.12
stay Tier 2 cells.
