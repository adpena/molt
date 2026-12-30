# Native default import finders (HF-737)

**Status:** implemented; integration qualification remains open (section 13). The pinned bootstrap
modules now own the file finder and the file loaders (section 14).
**Owner contract:** [import system contract](../../spec/areas/compat/contracts/import_system_contract.md), section 1.
**Related:** [frozen module layer](import_bedrock_frozen_module_layer.md), HF-693 (finder code size), HF-297 (loader details).

## 1. Problem

This section describes the pre-migration baseline. Sections 3 and 13 describe
the implemented native defaults.

At bootstrap the runtime seeds `sys.meta_path = [BuiltinImporter]` and
`sys.path_hooks = []` (`runtime/molt-runtime/src/builtins/modules.rs`,
`sys_populate_bootstrap_metadata`). CPython's `PathFinder` and its two path
hooks are Python classes in `src/molt/stdlib/importlib/machinery.py`. They do
not exist until that body runs. So the first meta-path walk
(`importlib_find_spec_impl`, `platform_importlib_ffi/find_spec.rs:78`) first
calls `importlib_complete_initial_defaults` (`reload_bootstrap.rs:342`). That
function executes the machinery body, and the body calls
`molt_importlib_ensure_default_meta_path(globals())`. The intrinsic appends
`PathFinder` and the default hooks, but only while each list keeps its bootstrap
backing epoch (`extend_if_epoch`, `object/list_mutation.rs:1015`; cancellation
at `reload_bootstrap.rs:565-581`).

This has two defects.

- **Cost.** Every program with a cold import runs the machinery body, even when
  the catalog finder (`BuiltinImporter`) serves the module. The HF-737 ledger row
  attributes 15.2M instructions to the machinery body (macOS arm64 release,
  2026-11-02 profile; 36% of it is function setup). Step 1 (8d3e1e3147) already
  removed the eager `importlib.util` import, so the remaining admission cost is
  the machinery body plus what that body imports. The A/B in section 8 measures
  base and head on one base commit; older ledger numbers come from different
  commits and are context only.
- **Semantics.** `sys.meta_path` before the first import holds only
  `BuiltinImporter`; CPython holds three finders. A program that mutates
  `sys.meta_path` or `sys.path_hooks` before its first import never gets
  `PathFinder` or the default hooks, because the epoch check cancels
  completion. A later trigger cannot fix this: design reviews rejected it because
  it loses `PathFinder` after `sys.meta_path.append(F)`. A microbinary without the
  machinery source never gets `PathFinder` at all
  (`initial_machinery_capability`, `reload_bootstrap.rs:335`).

## 2. Prior art

- **CPython 3.12.15.** `pyinit_core` runs `_bootstrap._install`
  (`Lib/importlib/_bootstrap.py:1538-1543`), which appends `BuiltinImporter` and
  `FrozenImporter`. `init_importlib_external` then runs
  `_bootstrap._install_external_importers` (`_bootstrap.py:1546`), which calls
  `_bootstrap_external._install` (`Lib/importlib/_bootstrap_external.py:1744-1749`):
  `sys.path_hooks.extend([FileFinder.path_hook(*supported_loaders)])` and
  `sys.meta_path.append(PathFinder)`. `_PyImportZip_Init`
  (https://github.com/python/cpython/blob/v3.12.15/Python/import.c) inserts
  `zipimport.zipimporter` at `sys.path_hooks[0]`. All of this runs from frozen
  code before user code, so no user mutation can precede it. The loader classes
  are frozen too, so `FileFinder.path_hook` captures them at bootstrap.
  `PathFinder` is at `_bootstrap_external.py:1438-1559`; `FileFinder.path_hook`
  at `:1680-1697`; `_NamespacePath._epoch` at `:1334` and its increment in
  `PathFinder.invalidate_caches` at `:1455`.
- **CPython 3.13+.** `_find_spec` copies `meta_path` before the walk
  (gh-130094); the import contract cites the pinned lines.
- **Bun and Deno.** Module resolution is native code in the runtime; no script
  runs to install the resolver.
- **GraalVM Native Image and Go.** Initialization that the build can fix is
  fixed at build or link time (family W in `docs/design/findings_prior_art.md`).

Adopt CPython's ordering: the default finders and hooks exist before any user
code, so nothing completes them later. Adopt Bun's mechanism: the finders are
native, so seeding them runs no script.

## 3. Mechanism

### 3.1 Classes

The runtime owns one more heap class, `PathFinder`. `FileFinder` is the class of the
pinned `_bootstrap_external` (section 14). The method bodies live in
`runtime/molt-runtime/src/builtins/platform_importlib_ffi/path_finder.rs`, next
to the helper they call (`importlib_enforce_extension_spec_object_boundary`).
The class is built in `builtins/types/compiled_loader.rs`, beside
`BuiltinImporter`, and cached in one new slot of the `types` runtime state
(`path_finder_class`), built once by
`init_cached_runtime_class_configured` with `ClassSemanticPolicy::heap(false, true)`
(mutable, subclassable, instances carry a `__dict__`), as `BuiltinImporter` is.

| Class | `__module__` | Members |
| --- | --- | --- |
| `PathFinder` | `_frozen_importlib_external` | `find_spec`, `_get_spec` (`classmethod` objects), `invalidate_caches` (`staticmethod` object) |

Each `classmethod`/`staticmethod` member wraps a `Function`-kind native callable
in a real `classmethod`/`staticmethod` object (`alloc_classmethod_obj`,
`alloc_staticmethod_obj`, `object/builders.rs:2030,2045`), so
`type(PathFinder.__dict__["find_spec"]) is classmethod` as in CPython.

`FrozenImporter` gains `find_spec` as a `classmethod` object that returns
`None`: Molt has no frozen bytecode, and the catalog serves CPython's frozen
names through `BuiltinImporter`.

The pinned `class` statements of `_bootstrap.py` and `_bootstrap_external.py` bind these classes
([native classes in pinned modules](import_native_class_binding.md)).

### 3.2 Bootstrap seeding

`sys_populate_bootstrap_metadata` seeds, in CPython order:

- `sys.meta_path = [BuiltinImporter, FrozenImporter, PathFinder]`
- `sys.path_hooks = [zip_hook, file_hook]`

**`zip_hook`** is a native function (`__name__` `_zip_path_hook`). For a `str`
path it applies today's rule: lower-case the path, map `\` to `/`, and raise
`ImportError("not an archive path")` unless it ends with or contains a `.zip`,
`.whl` or `.egg` segment. A non-`str` path raises the `TypeError` or
`AttributeError` today's `path.lower()` raises, through the same attribute call.
An archive path imports `zipimport` through the ordinary import transaction
(`importlib_import_module_impl` in `import_transaction.rs`) and returns
`zipimporter(path)`. `machinery.py:598` was the compiler's only static edge to
`zipimport`, so `zipimport` joins `_RUNTIME_IMPORT_SUPPORT_ROOT_MODULES`
(`src/molt/cli/module_import_scanner.py:32`). The closure of an importing
program keeps the same module set as today.

**`file_hook`** is a native function (`__name__` `path_hook_for_FileFinder`). A call
runs `FileFinder.path_hook(*_get_supported_file_loaders())(path)` of the pinned
`_bootstrap_external`, as CPython's `_install` builds its hook, and loads that module
when no import has (section 14).

### 3.3 Method bodies

The bodies port today's Python bodies in `importlib/machinery.py`. Each rule
below is explicit because a port can lose it silently.

- **Fresh reads.** Every use reads `sys.path_importer_cache`, `sys.path_hooks`
  and `sys.path` from the interpreter `sys` module again, as the Python body
  does. No borrowed pointer or Rust reference is held across a callback; each
  held value has an owned reference (`ExceptionValue`).
- **Iteration.** `path` and `sys.path_hooks` are iterated with Python's live
  iterator protocol (`OwnedIterator`), so a hook that mutates them sees the same
  effects as in Python.
- **`PathFinder._get_spec(cls, fullname, path, target=None)`.** For each
  entry: skip non-`str`. Map `""` to the current directory: admit operation
  `OsGetcwd`, then read the directory; a `NotFound` error skips the entry and
  caches nothing. From 3.14 a `PermissionError`, also the one of a denied
  capability, does the same. Any other error raises the `OSError` that
  `os.getcwd` raises. Look up `sys.path_importer_cache[entry]` with a generic subscription
  that catches only `KeyError` (`lookup_namespace_item`). On a miss, call each
  hook in order; only `ImportError` rejects a hook; store the result, `None`
  included, with a generic item assignment. Skip a `None` finder. Call
  `finder.find_spec(fullname, target)` through attribute lookup; skip a `None`
  spec; apply extension admission
  (`importlib_enforce_extension_spec_object_boundary`); return a spec whose
  `loader` is not `None`; raise `ImportError("spec missing loader")` when
  `submodule_search_locations` is `None`; else extend the portion list. At the
  end return `ModuleSpec(fullname, None)` with `submodule_search_locations` set
  to the portion list.
- **`PathFinder.find_spec(cls, fullname, path=None, target=None)`.** Use
  `sys.path` when `path` is `None`. Call `cls._get_spec(fullname, path, target)`
  through attribute lookup, so subclass overrides apply. Return `None` when it
  returns `None` (CPython `_bootstrap_external.py:1532`). Return a spec with a
  loader. Return `None` for an empty portion list. Otherwise set `origin` to
  `None` and wrap the portions in `_NamespacePath(fullname, portions,
  cls._get_spec)` (section 3.4).
- **`PathFinder.invalidate_caches()`.** Take a list snapshot of
  `sys.path_importer_cache.items()`. For each pair: delete the key when the
  finder is `None`; else delete it when the key is not an import root; else call
  the finder's `invalidate_caches` when it has one. An exception stops the loop
  and propagates; earlier effects stay; the epoch does not advance. After the
  loop, increment the namespace epoch. The root rule is one pure Rust function
  with a flavor parameter. The POSIX flavor calls the key's `startswith("/")`
  method, so a bytes key raises `TypeError` and a non-string key raises the
  error its missing method raises, as today. The Windows flavor applies today's
  facade rule over the native `path_splitroot` components (drive plus root,
  `/` mapped to `\`, absolute when longer than one character and either UNC or
  ending in a separator; bytes and str both). The flavor comes from the runtime
  value of `sys.platform == "win32"`, not from `cfg`, so a macOS unit test covers
  both.

### 3.4 Loader classes and `_NamespacePath`

The loader classes, `NamespaceLoader`, `_NamespacePath` and `FileFinder` are the classes of the
pinned `_bootstrap_external`. A native body that needs one reads it from the completed
globals of `_frozen_importlib_external` (`external_global`), as CPython's code reads its own
globals. It loads the module when no import has. The support root of
`importlib_import_transaction` names that module, so the build holds it whenever a program can
reach a dynamic import. `PathFinder.invalidate_caches` adds 1 to `_NamespacePath._epoch`.

### 3.5 Retirement

The import-lock refusal after shutdown keeps its behavior and message
("interpreter import state is retired"). The state becomes one `AtomicBool`
(`import_retired`) in the platform state. `platform_clear_runtime_state` stores
`true` with `Release` ordering at the point where it retires the default
generation today: before it releases the environment mapping and the object
slots, so no finalizer can import. `importlib_acquire_import_lock` loads it
with `Acquire` before and after taking the lock. The flag holds no object, so it
adds nothing to the function's returned "released owners" bit; the declared
loader tuple does.

## 4. Settled decisions

**CPython-visible identity.**
- `[(f.__module__, f.__qualname__) for f in sys.meta_path]` before any import
  equals CPython 3.12: `_frozen_importlib.BuiltinImporter`,
  `_frozen_importlib.FrozenImporter`, `_frozen_importlib_external.PathFinder`.
- `importlib.machinery.PathFinder is sys.meta_path[2]`, and
  `_frozen_importlib_external.PathFinder is importlib.machinery.PathFinder`.
- `type(sys.path_hooks[1](d)) is importlib.machinery.FileFinder` for a
  directory `d`, so `isinstance` holds.
- `type(PathFinder.__dict__[name])` is `classmethod` for `find_spec` and
  `_get_spec`, `staticmethod` for `invalidate_caches`; `FileFinder.path_hook`
  is a `classmethod`.
- Known deviations that this change keeps: `sys.path_hooks[0]` is Molt's lazy
  archive hook, not `zipimport.zipimporter`; `PathFinder` lacks
  `find_distributions`, `_path_hooks` and `_path_importer_cache`; the empty
  `sys.path_hooks` warning is not emitted; `importlib.machinery.FileFinder`
  has CPython's own body.
- Known deviations that this change adds, each Molt-private or cosmetic: the
  native hook functions are `builtin_function_or_method` objects, not Python
  functions (their `__name__` matches CPython; `__qualname__` and `repr` follow
  Molt's native callables); the `sys.path_hooks[1]` hook has no
  closure.
- Gained: `FrozenImporter.find_spec` exists; programs that mutate the finder
  lists before their first import keep `PathFinder` and the default hooks;
  microbinaries have `PathFinder`.

**What `importlib.machinery` imports and re-exports.** It binds `PathFinder`
and `FileFinder` from `_frozen_importlib_external`, whose class statements bind the native
classes. The first form of this change deleted
`_default_path_hooks`, `_zip_path_hook`, its own `PathFinder` and `FileFinder`
bodies, the `_MOLT_IMPORTLIB_ADMIT_SPEC`, `_MOLT_IMPORTLIB_FILEFINDER_FIND_SPEC`
and `_MOLT_PATH_SPLITROOT` bindings, and the call to
`molt_importlib_ensure_default_meta_path`.
`__all__` is unchanged. `_frozen_importlib_external` receives both classes from
the runtime through its existing payload (`payloads.rs`), which now reads the
runtime classes instead of the facade; `_frozen_importlib_external.py` itself
does not change.

**The 3.13+ copy of `meta_path`** (`find_spec.rs:97-104`) is unchanged. The walk
no longer runs a completion step first, so the copy sees exactly the list the
bootstrap seeded or the user mutated, as in CPython.

**Molt-only errors.** The change deletes seven Molt-only error sites ("initial
import finders failed to initialize", "admitted machinery initializer is
unavailable", "admitted machinery body did not complete initial finders",
"default finder producer has no admitted source body", "default finder producer
does not own its defining globals", "default path hooks must be a list",
"default path hooks snapshot allocation failed"). It adds no user-facing error.
Two internal refusals guard runtime invariants that no Python program can
violate through the public API: a read of `_frozen_importlib_external` before its body
completed, and a malformed split in the Windows root rule. The compiler admits machinery whenever reached
Python code imports or calls an import entry point
(`_RUNTIME_IMPORT_SUPPORT_ROOT_MODULES`). The public import transaction is
reached only from compiled import sites and import calls (both scanned) and from
C-API imports of an admitted extension (whose program imports it). A typed,
site-naming error for excluded finder code belongs to HF-693, which owns dropping
that code. No new authority is needed.

**Capability outcomes.** A catalog miss now reaches `PathFinder` in every
program. Under a tier that refuses `os.stat` its hook refuses each entry, and the
miss is a `ModuleNotFoundError`, by the rule of the import contract.

## 5. Invariants

1. `sys.meta_path` and `sys.path_hooks` hold their defaults from the moment
   `sys` exists. No later code appends, repairs or cancels them.
2. A catalog hit of a module, a cached hit, a miss and any custom finder never
   execute `importlib.machinery`. Only a filesystem hit or a namespace package
   acquires it (section 3.4).
3. One class identity per finder: the runtime class is the object in
   `sys.meta_path`, in `importlib.machinery` and in `_frozen_importlib_external`.
4. Finder callbacks run under the same import lock and ordering as today. The one
   new ordering is the on-demand machinery execution of section 3.4, which runs
   at the consumer's point, after the finder that produced the hit returned.
5. Every path-entry, cache and hook operation happens in the order of today's
   Python body; each user callback runs once per visit.

## 7. Cost

- Bootstrap: two class constructions (about ten native function objects), two
  hook functions, two more list entries. No script, no I/O.
- Cached import: unchanged.
- Catalog hit: unchanged walk minus the completion step.
- Catalog miss: one native `FrozenImporter.find_spec` call, then the native
  `PathFinder` walk. Per `sys.path` entry: one cache subscription; on the first
  visit, the hook calls and one admitted `stat`; then one `find_spec` call.
  Today the same walk is Python code.
- Filesystem hit or namespace package: today's cost, plus a one-time machinery
  execution if no body has declared yet.

Pass criterion: `import tiny` drops by at least 10M instructions retired
(the machinery body is 15.2M) with peak RSS not higher; hello world stays within
1% (it has no cold import).

## 8. Phases and test plan

Phase 1 (one atomic change; splitting it leaves zero or two `PathFinder`
entries): names and intrinsics, native classes and hooks, seeding, the
machinery rewrite, the declare, deletion of the completion lane, regeneration.
Gate: `cargo build` and the touched Rust unit tests, `tools/generators.py check`,
then the differentials below on native.

Phase 2: the contract update, LLVM and WASM differentials, the A/B, and
`land --static-only`.

New differentials in `tests/differential/stdlib/`, each run on native, LLVM and
WASM against CPython 3.12:
1. `importlib_default_finders_identity.py`: before any import, the shape of
   `sys.meta_path` and `sys.path_hooks`; each finder's `__module__` and
   `__qualname__`; then an import of a sibling package (the "import tiny from a
   path entry" case) and the same shape after it; `PathFinder` identity across
   `importlib.machinery` and `_frozen_importlib_external`; the `classmethod` and
   `staticmethod` member types; `FrozenImporter.find_spec("x") is None`;
   `isinstance` of a hook result against `importlib.machinery.FileFinder`;
   `importlib.invalidate_caches()` returns `None` and keeps the lists.
2. `importlib_default_finders_append_first.py`: `sys.meta_path.append(F)` and
   `sys.path_hooks.append(h)` before the first import, then a sibling import and
   a missing import; `PathFinder` stays at index 2 and `F` sees the miss.
3. `importlib_default_finders_insert_first.py`: `sys.meta_path.insert(0, F)`
   before the first import, where `F` serves a virtual module; the module
   imports and the default finders follow `F`.
4. `importlib_default_finders_subclass.py`: a `PathFinder` subclass that
   overrides `_get_spec` (its `find_spec` honors it, and a `None` result gives
   `None`); `FileFinder.path_hook` on a subclass returns the subclass;
   monkeypatching `PathFinder.find_spec` changes the next import.

Required existing passes: `importlib_namespace_path_protocol.py` (epoch),
`importlib_find_spec_invalidate_caches_intrinsic.py`,
`importlib_cached_module_identity.py`, `importlib_find_spec_zip_source_intrinsic.py`
and the other importlib differentials on native and WASM; the Rust unit tests
of this change; pytest of the direct readers of every changed file.

Performance: instructions retired and peak RSS for `import tiny` and hello world,
base and head scratch checkouts built with identical settings, five interleaved
pairs with `/usr/bin/time -l`; binary size recorded.

## 9. Unverified cells

- Windows: the root rule's Windows flavor runs in a macOS unit test only; the
  native `path_splitroot` edge cases need a Windows host.
- Linux, WASI hosts other than the local WASM runner, browser hosts.
- Python targets 3.13 and 3.14 (the differentials run against 3.12).
- A `""` path entry with a deleted current directory, a refused `os.stat` or
  `os.getcwd` tier, and the machinery `None`/stand-in case before a physical
  filesystem hit: specified above, not run in this lane (an AOT build has no
  uncompiled source to hit; the stand-in case with a custom hook is covered by
  `importlib_cached_module_identity.py`).
- Free-threaded builds: they share the import lock; no new lock is added.

## 10. Out of scope

The inline-cache flush on every `def` (revisit after HF-747), `json` through
`marshal` (HF-744), the eager machinery import in `importlib/__init__.py`, and
HF-693's removal of finder code from microbinaries.

## 12. Discovery correction after native finder admission

Removing the old machinery body also removes its `zipimport` dependency. That
module's computed `sys.modules` mutation had accidentally hidden an imprecise
source-value transfer: dataclass initialization acquired a module dictionary,
and discovery treated acquisition as invocation of its entire namespace. The
native finder changes exposed that latent defect. Restoring the old forwarding
wrapper did not repair it; restoring the old machinery body merely masked it.

A module's `__dict__` data descriptor returns a live mapping without invoking
PEP 562. The source-demand worklist now represents that mapping separately from
its owner. Merely reading, retaining or discarding it does not invoke exported
functions. Selected lookup, mapping views and copies transport their actual
value provenance. Opaque exposure persists on the namespace owner so later
publications remain reachable. Destructive operations and owned-copy retirement
release possible contained instances through the existing destructor demand.
Unknown selectors remain conservative, and custom attribute protocols keep their
actual descriptor demands.

The intrinsic identity catalog declares the real native attribute-reader facet
and dataclass initializer facet. The returned initializer retains its globals,
builtins, defaults, annotations and closure as metadata, rather than executing
them during construction. Its existing immutable specification selects factories,
ordinary stores and post-init inputs. Invocation transports actual arguments,
defaults and selected global/builtin values into post-init formals, including
variadic formals. Member aliases and `__call__` preserve that invocation context;
late publications replay the existing candidate-demand incidences. A factory
binding is callable; an ordinary captured function default remains a value until
an actual consumer invokes it. Descriptor stores retain their conservative
callback boundary.

One catalog generates the specification field indices for Python discovery and
Rust runtime consumption. The numeric layout and runtime ABI are unchanged.
Immutable tuple publication preserves positional edges while expiring mutable
descendant contents; evaluated unbound `dict.get` uses the existing method-shape
authority rather than falling back to whole-container exposure. Unknown or rebound
callees retain the ordinary conservative analysis.

This follows the closed-world points-to approach already researched in
[findings prior art, family B](../findings_prior_art.md): availability and execution
are separate demands on the same source provenance. It introduces no source-name
exemption, import allowlist or alternative module graph. The source-record cache
schema changes with these facts, including strict decoding of selectors and class
namespace facts.

Two independent diagnosis reviews considered the reductions before implementation.
An implementation review then identified actual/default/variadic post-init
transport, builtin fallback, member reactivation, `__call__`, late namespace
publication, cleanup and factory-selection obligations. The correction addresses
those at their producers and shared worklist consumers. Regression controls use
CPython's mapping/data-descriptor and public dataclass behavior as independent
oracles, alongside cold/warm source-record graph checks. Qualification requires
the parent's 144-program census with no per-program admission additions over main,
the existing dataclass exclusion test, static landing gates and the original
hello/import-tiny instruction budget. The parent owns integration and the V1
ledger; private receipts remain in the assigned lane artifact directory.

### 12.1 Immutable membership and release custody

The publication correction retains immutable membership, not ownership of mutable
descendants. The release-custody authority remains
[lowering rules](../../spec/areas/compiler/0190_LOWERING_RULES.md): cached recursive
publication-release stability is false for an unrooted object-bearing mutable or
unknown leaf and therefore for every containing tuple/frozenset. Publication
widens release risk before rebuilding edges. Exact bytearray payloads cannot
contain Python objects and retain their independent release proof. Member
selection, joins and repeated publication must transport these facts without
inventing a retained lifetime root. Frozenset members never imply positions.

This agrees with [Python's data model](https://docs.python.org/3.12/reference/datamodel.html):
immutable containers retain their immediate referenced objects while mutable
referents can change. Erasing immutable edges is unnecessary; erasing mutable
contents at callback boundaries is mandatory. No release assertion is relaxed.

Two independent correction reviews identified consumers where publication had
been used as callback expiry. A loop could restore a mutable child's old scalar
element fact after an opaque callback inserted a finalizable object; a later
`pop()` then appeared release-safe. An earlier explicit `dict.get` argument could
similarly retain scalar key facts while a later argument installed a colliding
user key, hiding its comparison callback. The existing recursive mutable-content
expiry authority must handle loop and comprehension yields, retained temporaries,
and earlier call arguments. Ordinary binding/selection publication remains
distinct, preserving the namespace-mapping precision from section 12.
Cached iterator yields also consult the existing accumulated body-write effects:
an object write need not advance the callback epoch. The correction does not
depend on incidental unpacking or retirement callbacks to expire these facts.

The owning shape tests use CPython witnesses whose nested mutable-leaf release
runs `__del__`, and whose changed dictionary key runs `__eq__`. They retain
conservative finalizer/weakref and invocation-effect assertions, plus bytearray,
selection, repeated-publication and compact shared-DAG controls. The correction's
qualification is the whole shape suite, affected binding readers, the supplied
144-program no-gain census, the four selected native/LLVM/WASM differentials and
static gates. Earlier cost evidence and the parent-owned landing gate remain
separate facts; this correction makes no new instruction-cost claim.

## 13. Family W startup premise reconciliation (2026-11-05)

The native default finder migration now implements sections 3–4: bootstrap
publishes all default finders and hooks before user code, and the ordered
meta-path walk no longer calls `importlib_complete_initial_defaults`. Therefore
HF-737's earlier suggestion to complete Python defaults on a catalog miss is
superseded by this implementation. Keep the existing catalog-hit, catalog-miss,
pre-import observation and mutation differentials as the semantic authority.
Any remaining execution of `importlib.machinery` must be traced to an actual
consumer, not assigned the old completion cost. Family W's measurement and
runtime-init plan lives in [startup design section 10](62_startup_cold_start.md#10-runtime-startup-work-family-w-2026-11-05).

Family W recorded CPython 3.12.16 matches on native, LLVM and WASM for the
existing identity, append-first and insert-first controls. These cover a catalog
hit, miss, pre-import observation and user mutation. The enclosing matrix
exited nonzero with other failures and indeterminate guard custody; it is not
integration or release acceptance.

The static-extension catalog path has a separate existing consumer gap. The
pending-call C fixture runs its initializer, then the compiled loader reports
no compiler-emitted body. A controlled reversal of HF-749 reproduces the same
error. The private Python execution context captures CompilerNamespace
publication, while C initialization publishes exact module identity as
Extension. The parent must settle the typed C create/exec connection; a generic
cache lookup or missing-body fallback would hide that boundary. Native finder
bootstrap does not qualify this path.

## 14. The file finder is CPython's own (HF-1418, HF-297, 2026-12-24)

**End state.** Molt has no file finder of its own. `importlib.machinery.FileFinder` is the class
statement of the pinned `_bootstrap_external`, compiled. So the questions it asks the host, their
order, its loader table, its caches, its `repr` and its errors are CPython's by construction.

**Which imports it serves.** The catalog finder runs first and answers each module that is in the
image, without a file call. The file finder serves the rest: names that the build did not see, changed
paths, and direct calls.

**What refutes it.** A spec, exception or loaded module that differs from CPython's in the programs
below.

**What it replaced.** A Rust `FileFinder` that probed candidate files and never listed the directory,
tried source before extension, hashed an extension during the search and ignored `loader_details`. Its
loader classes came from a declaration that commit 6997c9ea0d left without a caller, so each hit
raised `RuntimeError: runtime support module unavailable: importlib.machinery` (HF-1058).

**Why not a repaired Rust finder.** An earlier sheet chose one, because CPython's class would run
Python for each path entry before the first import. That premise is false: `file_hook` loads the
module only when `PathFinder` asks it for an entry, which is after the catalog missed. A second
implementation of these rules also had seven differences from the first.

| Fact | One owner |
| --- | --- |
| The search, its caches, its order | The pinned `FileFinder` |
| The default loader table | The pinned `_get_supported_file_loaders` |
| Extension suffixes | `_imp.extension_suffixes()`. It is empty today, as `_imp.create_dynamic` refuses each load. HF-569 owns the list |
| Permission | The operations of `os.stat` and `os.listdir`. A refusal is an `OSError`, which the pinned code takes as an unreadable directory. The operation `importlib.filefinder.find_spec` is gone |
| The extension check | The load (`importlib_require_extension_metadata`) and the boundary check of a spec whose origin is an extension |
| Archives | `zipimport`, through `zip_hook` |

**Still open here.** `importlib_find_in_path` has one caller left, the native resources payload, which
no program is known to reach. It ends with that payload. The boundary check
finds an extension by its file name. The cost of a missed import is not measured.

**Programs.** `importlib_filefinder_custom_loader_details`, `importlib_default_finders_identity`,
`importlib_default_finders_subclass`, `import_namespace_packages` and
`import_namespace_packages_pep420`, and the two capability tests of
`tests/test_native_importlib_public_api_regressions.py`.

## 15. The loader of a compiled module (HF-1233, HF-534, HF-1407, 2026-12-29)

**Status.** Design only. No code and no Molt run. It replaces the design of 2026-12-25. Two critics with
no context read it in turn. Each said: sound with changes. "Probed" means that I ran CPython 3.12.16,
3.13.18, 3.14.10 and 3.15.2. Every statement about Molt comes from its source, at
`lane/native-typing-ast-3` cf90f0999d.

**The wrong result.** `json.__spec__.loader` is an instance of `BuiltinImporter`. CPython gives
`SourceFileLoader('json', path)`. `BuiltinImporter.find_spec('json')` returns a spec. CPython returns
None. `modulefinder`, `pyclbr`, `doctest` and `linecache` read this loader.

**The cause.** One class does two jobs. `BuiltinImporter` finds the built-in names and also the whole
compiled catalog, so its loader stands for both.

### 15.1 The rule

The finder that answers decides the loader, as in CPython. A registry row states facts. It does not
choose the finder.

| Finder | Rows that it answers | Loader that it gives |
| --- | --- | --- |
| `BuiltinImporter` | kind `RuntimeBuiltin` | the class itself |
| `FrozenImporter` | the fact `Frozen` | the class itself |
| `PathFinder` | every row that has a source file, with or without the fact `Frozen` | a new `SourceFileLoader(name, origin)` |
| `PathFinder` | kind `NamespaceParent` | `NamespaceLoader`, made by `_init_module_attrs` |
| `PathFinder` | kind `Extension` | today's extension loader, until HF-569 gives `ExtensionFileLoader` |

`Frozen` is a flag beside the kind, not a kind. `PathFinder.find_spec('os').loader` is a
`SourceFileLoader` in CPython (probed), and a program that removes `FrozenImporter` still imports `os`.
A compiled body that starts without a finder walk (`InitializingBody::spec`) gets the spec that the
default order of the finders gives.

**Who asks the catalog through `BuiltinImporter` today, and whom they ask after it.** `find_spec` and
`exec_compiled_module` have callers beside the import itself:

| Caller | Needs | New source |
| --- | --- | --- |
| The initializer of a static C extension that runs without a spec (`cpython_abi_hooks/extension_init.rs`, line 194) | the spec of its own row | `compiled_module_spec` over `ModuleRegistry::compiled_spec(name)`. It asks the row, not a finder |
| `load_module` of `BuiltinImporter` and `FrozenImporter`, to 3.14 | a spec with the class as its loader | a row of its own kind. For another name, CPython's `ImportError`: "'json' is not a built-in module", "No such frozen object named 'json'" (probed). 3.15 has no `load_module` |
| `load_module` of the extension loader | the spec of its own row | the row that the loader holds, by the same function as the first caller |
| `BuiltinImporter.exec_module` | the body of a built-in module that has not run | the row that `module.__spec__.name` names, if its kind is `RuntimeBuiltin`. For a module whose body has run, it does nothing |
| `FrozenImporter.exec_module` | the body of a frozen module | the same, if the row has the flag `Frozen` |
| `exec_module` of the shared loader instance | any body | goes away with the instance |

So `exec_compiled_module` stays for the two importers. It takes a row, not a loader and a name.

### 15.2 The end state for each module kind

The CPython values are probed on the four versions, except the `exec_module` row, which I read. They are
equal on all four, except where a cell names a version. The compiled program gives the same values,
except where the table says "Molt".

| Module | Loader | `origin` | `has_location` | `cached` | `__file__` | `__cached__` |
| --- | --- | --- | --- | --- | --- | --- |
| Source | new `SourceFileLoader` | the path | True | the `.pyc` path | the path | the `.pyc` path to 3.14; absent on 3.15 |
| Package | the same | the path of `__init__.py` | True | the `.pyc` path | the path | as for source |
| Script `__main__` | `SourceFileLoader('__main__', file)`; `__spec__` is None | - | - | - | the path | None to 3.14; absent on 3.15 |
| Namespace | `NamespaceLoader` instance | None | False | None | None | absent |
| Built-in | the class `BuiltinImporter` | `built-in` | False | None | absent | absent |
| Frozen | the class `FrozenImporter` | `frozen` | False | None | the path | absent |
| Extension | `ExtensionFileLoader` instance. Molt: its own loader until HF-569 | the path | True | None | the path | absent |

- `__loader__ is __spec__.loader` for every kind that has a spec, `sys`, `builtins` and `_io` included.
- A path is the logical source path of the import contract, section 2.
- The extension row is `_tkinter`, the one shared library that I found in these builds. The critic found
  none.
- `loader_state` of a frozen module holds `filename` and `origname`. For `_frozen_importlib` alone,
  `filename` is None, because CPython sets `sys._stdlib_dir` after it runs `_setup`.

| Member | Source, package | Namespace | Built-in | Frozen | Extension |
| --- | --- | --- | --- | --- | --- |
| `is_package` | from the file name | True | False | from the row | False |
| `get_filename` | the path; `ImportError` for another name | absent | absent | absent | the path |
| `create_module` | None | None | the module | a new module with `__file__` | the module |
| `exec_module` | runs the file. Molt: the compiled body | does nothing | does nothing when initialized | runs the code. Molt: the compiled body | runs the init |
| `get_source` | the text of the file now | `''` | None | None | None |
| `get_source`, no file | `ImportError` from `FileNotFoundError` | - | - | - | - |
| `get_data` | the bytes of the file now; `FileNotFoundError` without it | absent | absent | absent | as for source |
| `get_code` | a code object. Molt: one fixed refusal | a code object. Molt: open, 15.10 | None | a code object. Molt: the same refusal | None |
| `get_resource_reader` | a `FileReader`; HF-383 owns its files | a `NamespaceReader` | absent | absent | a `FileReader` |

`get_source` and `get_data` read the file as it is now, not as the build read it. CPython does the same.

**`get_code` refuses in one way, whatever is on the disk.** The pinned body looks for a `.pyc`, then for
the source. So a compiled program would raise `ValueError` from `marshal`, reach `compile`, or raise
`FileNotFoundError`, by the files that the machine holds. A native `SourceLoader.get_code` calls
`self.get_filename(fullname)`, so a wrong name still gives CPython's `ImportError`. Then it refuses. It
opens no file. A subclass that defines its own `get_code` runs its own.

**The exception.** I recommend `ImportError(..., name=fullname)`. The rule of 2026-12-18 says that a
refusal raises what CPython raises for its nearest refusal. `FrozenImporter.get_code('json')` raises
`ImportError` (probed). The other candidate is `NotImplementedError`, the exception of a refused `exec`.
No `except ImportError` hides it.

The pinned caller agrees with `ImportError`. In the whole pinned library, one function calls `get_code`
of a loader that it did not write: `runpy._get_module_details`. `runpy.run_module`, `pdb -m` and `trace
--module` reach it. It catches `ImportError` and nothing else. `pkgutil` does not call it (I searched
3.15, and the likely modules of the other three). Molt also has a native `molt_runpy_run_module`, which
never asks for the code. I found no binding of it in the bundled library, whose `runpy` is the pinned
file. The table `simpleir_runtime_qualified_callable` names it. A run must show which one a program
reaches.

**The candidate for the end state: the real code object.** `get_code` of a source loader returns the
code object of the module, and its entry is the compiled body. CPython defines what must hold (probed on
the four versions):

| Program | Result |
| --- | --- |
| `exec(loader.get_code(name), ns)` | None. The body binds its names in `ns`. `ns['__name__']` stays, `__builtins__` is added, `__file__` is not |
| `exec(code, ns, loc)` | the names go to `loc` |
| `eval(code, ns)`, `types.FunctionType(code, ns)()` | the same run, result None |
| `code.co_name`, `co_filename` | `<module>`, the path of the module |
| `loader.get_code(name) is loader.get_code(name)` | False |

What it needs:

1. **From HF-1546:** `find_text` admits a code object. It refuses each one today (`TextMiss::NotText`).
   `run_code` already makes a function from a code object and globals, and calls it.
2. **From HF-1546:** the refusals `ModuleNamespace` and `SeparateLocals` go. `runpy.run_module(...,
   alter_sys=True)` runs the code in the dictionary of a new module, and without `alter_sys` in a plain
   dictionary.
3. **A body for any namespace.** The body of a text "owns no module, no global slot and no source
   constant" (`module_initializer/text.rs`). The body of a module can own them. So either the module
   body must take its namespace, or the build emits the module a second time in the form of a text. The
   second way costs up to one more copy of each module whose `get_code` the program can reach. An
   unknown name reaches all of them.
4. **From the owner:** contract 0216 says "`eval` and `exec` run a source text only if the build
   compiled exactly that text for that call." and "Molt does not make code objects from bytecode." A
   module's own code object breaks neither. But the first sentence speaks of a source text for one call,
   so it does not allow the code object either. Choice B of 15.9 has the sentence.

It repairs `runpy.run_module`, `pdb -m` and `trace --module` for compiled modules. With the refusal,
each of them ends with an `ImportError`. By reading, they end the same way today, because the pinned
`BuiltinImporter.get_code` raises `ImportError` for a name that is not built in.

The refusal can be slice 1. The native function, its name check and its rule about the disk are the same
in both states. Only the last step changes, from the refusal to the code object of the row. A module
that the build did not link keeps the refusal.

### 15.3 How the start stays cheap

A loader must be real from the first statement of a module, because `vars(m)`, `globals().values()` and
the C API read the dictionary directly. A value that is filled in at the first read cannot do that. The
rule was tried for class members and deleted ([regret avoided](import_native_class_binding.md)).

So `SourceLoader`, `FileLoader` and `SourceFileLoader` become native classes of the pinned module.
`_LoaderBasics` is one already, but it is `issued_early = false`; that changes. The runtime makes each
class with all its functions. A function that stays pinned runs its module at the first call.

These members get native bodies. Six are new. `exec_module` exists:

| Member | Who calls it without naming it |
| --- | --- |
| `_LoaderBasics.create_module` | every import |
| `FileLoader.__init__` | every import |
| `FileLoader.get_filename` | every import whose loader has a changed `get_filename` |
| `FileLoader.__eq__`, `__hash__` | `p.__spec__ == p.__spec__`, `x in vars(p).values()`, a set or dictionary key |
| `SourceLoader.get_code` | nobody; it is the fixed refusal |
| `_LoaderBasics.exec_module` | every import |

Discovery records a member at an attribute read. An `==` or a `hash` records nothing. A pinned `__eq__`
would run a module that the build did not link, and `==` would raise. So the two must be native.

**Reads that must go.** `external_global` loads `_bootstrap_external`. It has seven call sites:

| Site | After the change |
| --- | --- |
| `code_of_loader`, `SourceFileLoader` | reads the class from its runtime slot |
| `file_path_hook`, two reads | the image is asked first (15.5); only a directory outside the image loads the module |
| `path_finder_invalidate_caches_with`, `_NamespacePath` | adds 1 to the epoch only when the module has completed; before that, no namespace path exists |
| `path_finder_find_spec`, `compiled_namespace_spec`, `importlib_init_module_attrs_impl` | stay; only a namespace package reaches them |

A program that imports source modules and packages then runs no line of `_bootstrap_external`. A
namespace import runs it, as today.

**HF-1541 gets simpler.** The runtime makes `get_code`, `get_data` and `source_to_code`, so it records
each function when it makes the class. It records the code object when the class statement moves the
body in. `exec_module` compares both, but only when the class of the loader has the default attribute
read. A class with its own `__getattribute__` can return another `get_code`, and CPython runs that one
(probed). For such a class, `exec_module` makes the real attribute reads. This replaces the step after
the module body that the row asks for. The program patches the class before the pinned module runs and
again after it.

### 15.4 The frozen modules: two candidate end states

CPython always freezes three modules: `_frozen_importlib`, `_frozen_importlib_external` and `zipimport`.
By default it also freezes a start-up set, `os` and `codecs` for example. The documented option `-X
frozen_modules=off` turns the second set off. Nothing turns the three off (probed).

A written contract decided this in part.
`docs/spec/areas/core/0025_REPRODUCIBLE_AND_DETERMINISTIC_MODE.md`, lines 104-108, says: "The stdlib
keeps a path-shaped name, not `<frozen NAME>`. Molt compiles every stdlib module ahead of time, not only
CPython's frozen set. One rule keeps `co_filename == __file__ == __spec__.origin`". The first version of
this section missed it.

**Both candidates need the same mechanism, because of the three modules (HF-1402).** `Python/frozen.c`
has three tables: `bootstrap_modules`, `stdlib_modules` and `test_modules`. Candidate 1 reads the first
table. Candidate 2 reads all three. The mechanism is:

- **One map** for each release, from the full dotted name to the original name.
  `frozen_bootstrap_sources` gives only the names with an alias today, so it omits `zipimport`. It must
  give each row of the table. Its readers move in the same change: the Rust `frozen_sources(minor)`,
  read by `owner_scans/program/filesystem.rs`; `StdlibIndex.frozen`, read by
  `tools/check_stdlib_intrinsics.py`; and `_frozen_roots`, which takes its top-level names from the same
  parse. The two readers that add a second name for a source keep only the rows whose two names differ.
- **The flag `Frozen`** and the original name on the registry row. Only the image route writes them.
- **`FrozenImporter`** answers for the rows with the flag. `loader_state` holds `filename` and
  `origname`. `exec_module` runs the compiled body in the module that it receives.
- **The five answers of `_imp`**, read from the rows. A frozen name that the build did not link is not
  frozen here.
- **`sys._stdlib_dir`** is `/__molt__/stdlib`. Molt has no such name today.
  `FrozenImporter._resolve_filename` reads it. Without it, `_fix_up_module` raises `AssertionError`
  (probed).

| Function of `_imp` | Today | After |
| --- | --- | --- |
| `find_frozen(name)` | None | `(None, is_package, origname)` for a frozen row, else None. `withdata=True` refuses as `get_code` does |
| `is_frozen(name)` | False | the flag |
| `is_frozen_package(name)` | False | the package flag of the row; `ImportError` for another name, as CPython |
| `get_frozen_object(name)` | `ImportError`, own text | the refusal of `get_code`; CPython's `ImportError` text for another name |
| `init_frozen(name)` | None | runs the compiled body for a frozen name, else None |

**What the owner chooses.** "Default" is CPython without an option.

| Question | Candidate 1: `-X frozen_modules=off` | Candidate 2: the default of CPython |
| --- | --- | --- |
| Frozen here | the three modules | each linked module of the three tables |
| `os.__spec__.loader` | a `SourceFileLoader`. Default: `FrozenImporter` | as default |
| `os.__spec__.origin`, `has_location` | the path, True. Default: `frozen`, False | as default |
| `os.__spec__.loader_state`, `cached` | None, the `.pyc` path. Default: a namespace, None | as default |
| `os.__cached__` | the `.pyc` path to 3.14; absent on 3.15. Default: absent | as default |
| `os.walk.__code__.co_filename` | the logical path. Default: `<frozen os>` | `<frozen os>`, in a slice of its own |
| Traceback through `os` | names the path. Default: `<frozen os>` | names `<frozen os>` |
| Source line of that frame | none (0025, line 119). CPython shows it under `off`; default: none | none, as default |
| `_imp.is_frozen('os')`, `FrozenImporter.find_spec('site')` | False, None. Default: True, a spec | as default |
| Is it a state of CPython? | yes, apart from the source line and the names of the three modules in tracebacks | yes, with the exceptions below |
| Contract rows | row 9 (15.9) | rows 9 and 10 |
| Code that is written | the mechanism above | the same, plus `co_filename` |
| Code that is deleted | the constant answers of `_imp`, the constant `find_spec`, the `PrivateSetup` step | the same |
| Cost, import of `os` | 3 finders, 1 loader | 2 finders, 1 `loader_state`, no loader |
| What breaks for a user | a tool that tests `origin == 'frozen'` finds three modules | a traceback gives no path. `os.path.dirname(os.__spec__.origin)` gives `''` |
| What a veteran team regrets | the tests that read these fields must run CPython with the option | see below |

Under both candidates the three modules have `origin` `frozen`, as in every CPython mode. So candidate 1
also changes a contract: lines 276 and 303 of the import contract, and one clause of 0025. The change is
small, but it is not zero. The three modules keep their logical path as `co_filename` in candidate 1,
where CPython has `<frozen importlib._bootstrap>`. 0025 decided that already.

**The readers of `co_filename`**, which candidate 2 must move with it:

- the key of the text table: `find_text` in `text_calls.rs` builds it from the `co_filename` of the
  caller, and `emit_text_table` writes the same file name at build time;
- `FunctionIR.source_file`: cache keys and the stdlib batch grouping (0025, line 73);
- the traceback source registry of the native entry stub, and `traceback_source_span_native`, which
  opens the file of that name;
- `is_internal_filename` in `warnings_ext.rs`, which accepts both spellings;
- deferred compile warnings and the module registry origin that `runpy` reads (0025, line 74).

**What a veteran team would regret in candidate 2.** The set changes by release: `linecache` is frozen
on 3.15 only, and `os.path` on 3.12 and 3.13 only (probed). So one stdlib module changes its reported
file between two targets, for no gain to the program. CPython freezes modules to start faster. A
compiled program has no such reason. One body has one `co_filename`, so a program that removes
`FrozenImporter` still sees `<frozen os>`, where CPython gives the path.

**I recommend candidate 1.** It is one rule, it keeps the sentence of 0025, and a traceback names a real
place. CPython documents the mode. The probes speak against it in one point only: a program that prints
`os.__spec__` differs from a default CPython. A differential program that reads these fields declares
`-X frozen_modules=off` for its CPython run. I found no such option in the tests or the tools, so the
harness must learn it.

**`_setup` in both candidates.** Molt calls the pinned `_setup` when a program first needs
`_frozen_importlib`, after user code. CPython calls it before any user module. I ran the pinned function
on a new copy of `_bootstrap` under `-X frozen_modules=off`, on the four versions:

| State when `_setup` runs | Result |
| --- | --- |
| `_frozen_importlib` has a complete `loader_state`, `__file__` and `_stdlib_dir` | passes |
| Its `loader_state.filename` is None, as in a finished CPython | `AssertionError` |
| The program put its own module in `sys.modules['zipimport']` | `AssertionError`, so `import importlib` fails |
| The program put its own module in `sys.modules['math']` | passes, and writes `__spec__` and `__loader__` into the module of the program |

The last row needs no frozen module, so by reading Molt has that defect today. CPython never does this,
because its loop has ended before user code. In candidate 2 three more programs fail: one that assigns
`os.__file__`, one that puts its own module in `sys.modules['os']`, and one that imports `runpy` after
it removed `FrozenImporter` (probed on the four versions).

So `_setup` does not run unchanged, in either candidate. Its loop repairs modules that C code made
without a spec. Molt makes no such module, so the loop has no work. The completion row of
`_frozen_importlib` states the results as steps: bind `sys`, `_imp`, `_thread`, `_warnings` and
`_weakref`, and bind `_blocking_on` to a new `_WeakValueDictionary()`. The two step forms are new, and
discovery reads them as it reads `store`.

The steps replace pinned code, so the receipts must see each change of that code. The digest covers
`_setup`, `_install` and `_install_external_importers` of `_bootstrap`, and `_set_bootstrap_module` and
`_install` of `_bootstrap_external`. A changed digest stops the generator. A program of 15.8 compares
the names and the kinds of the finished globals of both modules with CPython.

### 15.5 The catalog is a path-entry finder

I compared two designs.

| Question | H: a hidden answer inside `PathFinder._get_spec` | P: a finder that the directory hook returns |
| --- | --- | --- |
| Submodule import | a compare of the row's directory with each entry of `path` | CPython's walk: importer cache, then `find_spec` of the finder |
| `pkgutil.iter_modules`, `walk_packages`, `extend_path`; `PathFinder.discover` on 3.15 | wrong: nothing on a machine without the sources, and no error | right, by CPython's own code |
| `pkg.__path__.append(d)`, a body compiled from `d` | needs a second rule | right (15.8, test 5) |
| A program that empties `sys.path_hooks` and the cache | submodules still import; CPython raises `ModuleNotFoundError` (probed) | as CPython |
| `type(sys.path_hooks[1](d))` for a directory of the image | `FileFinder`, as CPython | Molt's finder. **A difference** |
| Extra cost, one submodule import | none | 1 dictionary lookup, 1 attribute read, 1 bound method, 1 call |
| Extra cost, first import from a directory | none | 2 hook calls, 1 dropped `ImportError`, 1 finder, 1 cache entry |
| Extra cost, top-level import | none | none |

**P is the end state.** H would need P later, to repair `pkgutil`. A veteran team would regret two
mechanisms for one question. Prior art, from general knowledge and not checked here: `zipimporter` is
such a finder in CPython, and PyInstaller moved its frozen importer from `sys.meta_path` to a path-entry
finder.

**The hook.** `sys.path_hooks` keeps its two entries. `file_hook` asks the registry with the exact
spelling that it receives. Only after a miss does it make the path absolute, as `FileFinder.__init__`
does, and ask again. If the image has that directory, the hook returns the image finder and makes no
`stat`, so it works under a tier that refuses `os.stat`. If not, it does what it does today.

**Which directories the image has.** A directory counts only if it directly holds the file of a row, a
package of a row, or a portion of a namespace row. The last part of the row's name must equal the name
of that file or directory. So `/Users`, an ancestor, does not count, and neither does `/`, which holds
`__molt__` but no module of that name. Alias rows do not count.

**Windows.** `/__molt__/stdlib` is not absolute there. I ran the Windows branch of the pinned
`_path_isabs` with a stand-in for `nt`, and it gives False on the four versions. The pinned
`_path_abspath` would add a drive, and no row has that path. So the question with the exact spelling
comes first. `PathFinder.invalidate_caches` drops each entry with a relative path, so it would drop this
one each time. It keeps an entry whose finder is the image finder. The test is
`image_hook_asks_the_exact_spelling`, a Rust unit test beside `file_path_hook`. It uses
`ImportRootFlavor` for both path forms, so each host runs it.

**The image finder.** It is a native class with the attribute `path`. A program reaches it through
`sys.path_importer_cache` and `pkgutil.get_importer`.

- `find_spec(fullname, target=None)` takes the last part of the name and asks for
  `<path>/<tail>/__init__.py`, then `<path>/<tail>.py`, the order of the pinned `FileFinder`. The row
  whose name is `fullname` is tried first, so the usual case is one hash and one compare. A directory
  that only holds rows gives a spec without a loader, and `PathFinder` joins the portions.
- A `RuntimeBuiltin` row has no file here. A row that `known_import_absence` excludes is absent.
- **A file that the build did not see.** CPython lists it and finds it (probed). The image finder does
  both too. `find_spec` looks at the rows first. On a miss it looks on the disk for the directory
  `<path>/<tail>` and for `<path>/<tail>` with each suffix. If one exists, it makes the pinned
  `FileFinder` of the directory and returns its answer. So the import raises today's error text, and an
  admitted extension beside compiled modules still loads.
- `iter_modules(prefix='')` gives the rows of the directory and the real files that `find_spec` would
  find, each name once. The order is CPython's, which is by file name. `pkgutil` calls this function
  because the finder has it (probed with a hook of my own). `discover` exists on 3.15 only, and gives
  the specs of the same names.
- The two agree by construction: one native function gives the names of a directory, and `find_spec`
  asks it for one name. On a machine without the directory, both give the rows alone. A refused read
  gives the rows alone too, as `FileFinder` treats an unreadable directory.
- A directory below `/__molt__` is on no disk. There the finder never looks at the disk.
- `invalidate_caches()` forwards to the inner `FileFinder` when one exists.

It cannot be a subclass of `FileFinder`. `pkgutil` dispatches on the class, so a subclass would get the
function that lists the disk.

**What `sys.path` holds.**

| | Entries at the start |
| --- | --- |
| CPython, `python script.py` | the directory of the script, `lib/python312.zip`, the stdlib directory, `lib-dynload` (probed; the zip does not exist) |
| Molt today | `''` for the trusted tier only, then the entries of `MOLT_MODULE_ROOTS`. The native stub puts the staged roots of external extensions in that variable. A program without such an extension has none, unless its user sets the variable |
| Molt, end state | the directory of the script, the other directories from which the build took a top-level module of the program, the entries of `MOLT_MODULE_ROOTS`, `/__molt__/stdlib` |

`sys_bootstrap_state_from_module_file` (`platform.rs`, line 362) makes the list of today.
`startup_sys_path` calls it without a module file, so the stdlib root is absent. So
`find_spec('mymodule', sys.path)` is None for a module of the program, and `pkgutil.iter_modules()`
lists nothing.

- **The writer** is the build. It knows the ordered search roots. It writes those that directly hold a
  linked top-level module of the program. The runtime reads them as constant data.
- **`''` goes.** CPython has no `''` for a script. The directory of the script replaces it. The current
  directory holds no compiled module of its own.
- **What a shipped program shows.** The entries are directories of the build machine, as `__file__`
  shows them today (0025, line 67). They need not exist. This is owner row 5.
- **The cost of a miss.** `import missing` walks `sys.path` and looks on the disk once for each program
  directory. Today it looks nowhere, or in `''`. A name that the closed-world rule knows to be absent
  makes no walk.
- **CPython with `-I`** has no script directory. The end state is CPython's plain `python script.py`.

**The directory index** is one sorted array of row numbers. The registry builds it at the first hook
question and keeps it to the end of the process. The rows are its only source. The image can hold it as
constant data; 15.6 says when.

**The path decides.**

- An explicit `path` argument always decides, for a top-level name too. `PathFinder.find_spec('json',
  ['/foreign'])` is None (probed).
- The owner's exception of 2026-12-24 covers `path=None` only. `PathFinder.find_spec` then asks the
  registry for the name, without a walk, when `cls._get_spec` is the native one. A subclass with its own
  `_get_spec` gets `sys.path`, as in CPython.
- `PathFinder.find_spec('json', sys.path)` finds `json` in CPython (probed). `modulefinder` calls it
  that way. `startup_sys_path` passes no stdlib directory, so the explicit rule alone would give None.
  `sys.path` must therefore hold the directories that the image has.

### 15.6 Cost

By reading, except the CPython counts. Nothing in Molt is measured.

**What CPython pays.** I counted the calls made inside importlib for one cold import, with no `.pyc`:

| Import | 3.12 to 3.14, Python calls | 3.15, Python calls | `stat` calls |
| --- | --- | --- | --- |
| Top-level source module | 86 | 82 | 3 |
| Submodule | 104 | 104 | 5 |
| Frozen module | 41 | 39 | 0 |

The pinned order is: `BuiltinImporter.find_spec`, `FrozenImporter.find_spec`, `PathFinder.find_spec`,
`_get_spec`, one cached finder for each entry, `find_spec` of that finder, the loader, the spec,
`create_module`, `_init_module_attrs`, `exec_module`.

**What one cold source import pays more than today in Molt.**

| Step | Today | After |
| --- | --- | --- |
| Finders visited, each with the import lock, a `find_spec` read and a call | 1 | 3; 2 for a frozen module |
| Inside `PathFinder`, top level | - | 1 `_get_spec` read, 1 name lookup |
| Inside `PathFinder`, submodule | - | 1 `_get_spec` read and call, 1 walk of `path`, then the P costs of 15.5 |
| Loader | shared | 1 object with the entries `name` and `path`, whose values the spec owns |
| `create_module`, `exec_module` | static functions, no bound method | 2 reads and 1 read, 3 bound methods |
| Whose code is it | nothing | 3 function compares |

For a file loader, `code_of_loader` makes 4 bound methods today, 3 to compare and 1 for `get_filename`.
The change compares the functions on the class and the entries of the instance, and makes none. For an
unchanged `get_filename` it reads `path`. Without the direct call below, a submodule import makes 7 more
short-lived bound methods and 1 loader. A frozen import makes no loader. It makes one `loader_state`.

**What a program pays that never reads `__spec__`.** The same. The loader is an entry of the module
dictionary, and 15.3 says why it cannot wait. `hello` pays once: 4 classes, 21 functions to 3.14 or 19
on 3.15, and the loader of `__main__`.

**The direct call is part of the design.** The three finders, the image finder and the source loader are
native functions of the runtime. When the entry of `sys.meta_path` is the native class and its member is
unchanged, the import calls the function directly: no attribute read, no bound method, no argument
binding. The same holds for `_get_spec`, for `find_spec` of the image finder, and for `create_module`
and `exec_module` of an exact `SourceFileLoader`. The guard has these possible writers: an assignment to
the member of the class, a changed `sys.meta_path`, and a subclass. The first moves the version of the
class. The other two give another object or another type. A changed member takes the normal call. So the
reads and bound methods of the table above are the cost of a program that patched a finder.

**The measurement that must exist before slice 1 lands.** Without it the slice does not land. It counts
retired instructions and executed runtime calls, on the parent commit and on the change, native, release
profile:

| Program | What it isolates |
| --- | --- |
| One cold top-level import of an empty module | the walk of three finders and one loader |
| One cold submodule import from a package that is loaded | the walk, the hook, the finder and the cache entry |
| 400 linked modules, of which the program imports one submodule | the fixed cost of the directory index |
| 200 top-level modules and 20 packages of 10 modules, all imported, 420 cold imports | the cost for each import |

**Kill lines.** The numbers are proposals. A run must set the base first.

1. **Per import.** In the last program, the change may add at most 10 % retired instructions for each
   import. P may add at most 5 % against H, measured by a build that answers inside `_get_spec`. The
   total must stay below CPython 3.15.2 on the same files with warm `.pyc` files. **Fixed cost:** in the
   400-module program, the build of the index may take at most 1 % of the retired instructions of the
   parent. Over it, the index becomes constant data of the image before the slice lands.
2. **Size.** Record the module count and the binary bytes before and after, for `hello`, a program that
   prints a traceback, and the stock Django demo. `hello`: no new module and at most 1 % more bytes.
   Traceback program: at most `_frozen_importlib_external` and its own imports, and at most 2 % more
   bytes. Django: at most 1 % more bytes.

`hello` keeps its line of 1 % retired instructions. Over it, the classes become constant data of the
image. One call of the `_bootstrap_external` initializer in a program that has only source imports and
calls no pinned member also stops the change.

**Why the size can grow.** Discovery adds `*.__loader__` and `*.__spec__` to the `importer` reads of
`molt_importlib_bootstrap_external_function`. `linecache` reads both names and calls `get_source`. So a
program that reaches `traceback` links `_bootstrap_external`. Its `decode_source` needs `tokenize`,
which `linecache` imports itself on the four versions.

### 15.7 Slices, writers and deletions

| Fact | One writer |
| --- | --- |
| Kind, origin, package flag of a row | the image route, as today |
| `Frozen` flag and original name of a row | `image_program.rs`, from the stdlib manifest of the release |
| The program directories of `sys.path` | the build, from its ordered search roots |
| The directory index | the registry, from the rows |
| `__loader__` of a module | `_init_module_attrs` for a found module; `admit_initialization_spec` for one that the runtime makes |
| `__loader__` of a script | `publish_script_metadata` |

**Slice 1: the source loader. It needs no new row fact and can land before the Rust switch.** The
directories of `sys.path` are a fact of the build, not of a row. The launch plan of the build carries
them. It holds the native classes, the image finder and its hook, the narrow `BuiltinImporter`, the new
sources of its callers (15.1), the loader of `__main__`, `__loader__`, the direct calls of 15.6, and
`sys.path`. Frozen names get `SourceFileLoader` in this slice. For all but three of them, that is
CPython's own state under `-X frozen_modules=off` (probed). The three are wrong until slice 2.

It uses donor e43142a42e (`loader_donor_e43142a42e.patch`, 18 lines), which publishes `spec.loader` as
`__loader__` in `admit_initialization_spec`. Derive it again where `InitializingBody` now stores the
metadata. Do not apply the patch. The code around it has moved.

It deletes:

- `compiled_loader_singleton`, its state slot, and its uses in `compiled_module_spec`,
  `publish_script_metadata` and the tests;
- the catalog branch of `molt_importlib_compiled_loader_find_spec` and of
  `molt_importlib_importer_create_module`;
- in `exec_compiled_module`, the name that it takes from the loader, and the arm for the shared
  instance. The extension loader keeps its own methods;
- the two pinned-class reads of `file_path_hook` for a directory of the image, and the read in
  `code_of_loader`;
- the bound-method test `is_method_of`, except for a loader class with its own `__getattribute__`;
- in this page, the `file_hook` text of 3.2, invariant 2 of section 5 and the "catalog hit" line of
  section 7.

**Slice 2: the frozen modules. It lands with or after the switch, and only the Rust image route writes
the flag.** It holds the map, the flag, `FrozenImporter`, the five answers of `_imp`, `sys._stdlib_dir`
and the completion steps. The candidate of 15.4 decides only which tables of `Python/frozen.c` the map
reads. `RegistryFlag` has two free bits (its mask is `0x3f`). `src/molt/cli/module_registry.py` gets no
frozen kind.

It deletes:

- the constant answer of `molt_importlib_frozen_importer_find_spec` and the empty bodies in
  `src/molt/stdlib/_imp.py`;
- the `call = "PrivateSetup"` step and the loop that it runs;
- in this page, the `FrozenImporter` paragraph of 3.1.

**Slice 3: `co_filename` of a frozen module.** Only under candidate 2. It moves all the readers that
15.4 lists, in one change.

**Slice 4: the code object of a module.** Only if the owner takes it (choice B). It comes after HF-1546.

No slice adds a line to the frozen Python front end.

### 15.8 Proof

Each program is judged by CPython 3.12 to 3.15 and runs on native and WASM. Each must be red before its
slice, except where the table says green.

| # | Claim | Program | Red today because |
| --- | --- | --- | --- |
| 1 | The table of 15.2 for source, package, namespace and script | new `importlib_loader_of_each_kind` | the loader is a `BuiltinImporter` |
| 2 | Each finder asked for each kind, and each finder removed in turn | the same program | `BuiltinImporter` answers for `json` |
| 3 | `==`, `hash` and `in vars(p).values()` on a loader, with no `import importlib` | new `importlib_loader_equality` | the type and `hash` differ. A mutant with a pinned `__eq__` must raise |
| 4 | An explicit `path` decides; `find_spec(name, sys.path)` finds the stdlib and a module of the program; `pkgutil.iter_modules()` lists both | program 1 | the catalog ignores `path`, and `sys.path` names no directory of the program |
| 5 | `iter_modules`, `walk_packages`, `discover` on 3.15, an edited `__path__`, an emptied hook list | new `pkgutil_compiled_package`, run where the sources are absent. Run it again with an unseen file in the package: `iter_modules` and `find_spec` must both have it | the list is empty |
| 6 | `__loader__` of `sys`, `builtins`, `_io` | donor `builtin_module_specs` (`loader_donor_builtin_module_specs.py`) | `__loader__` is None |
| 7 | A patched `get_code`, `get_data` or `source_to_code`, before and after the pinned module runs, and a class with its own `__getattribute__` | the program of HF-1541, extended | the compiled body runs |
| 8 | The three modules of 15.4, the stand-ins for `zipimport` and `math`, and the finished globals of both bootstrap modules. Candidate 2 adds its three programs | new `importlib_frozen_modules`, slice 2 | `zipimport.__loader__` is not `FrozenImporter`. A mutant that calls `_setup` must raise |
| 9 | The frozen names of each release | the same program, over the names that it imports | `_imp.is_frozen` is False |
| 10 | `get_code` refuses alike with no file, a source file and a `.pyc` | a native test with a declared difference from CPython | three different errors |
| 11 | No line of `_bootstrap_external` runs | a count of its initializer in the program of kill line 1 | green today; a mutant that keeps the read in `code_of_loader` must fail |
| 12 | A static C extension that starts without a spec keeps its spec, and `load_module` of each importer to 3.14 | new `static_extension_spec`: a program with one linked static extension | green today; a mutant that asks the narrow `BuiltinImporter` must fail |
| 13 | The Windows spelling | `image_hook_asks_the_exact_spelling` | no image finder exists. A mutant that makes the path absolute first must fail |

Donor program 6 waits for 34 of its 80 C modules (HF-1336). Its other imports report each failure alone.
`stdlib/importlib_meta_path_member_demand` and the turtle program of HF-1233 must stay or become green.

**Existing texts that change.**

- `tests/test_native_importlib_public_api_regressions.py`: `package-spec` and `child-spec`, from
  `BuiltinImporter` to `SourceFileLoader`.
- `tests/wasm_runtime_heavy_witnesses.py`: `spec`, the same change.
- `stdlib/importlib_default_finders_subclass`: its line `file hook` asks for the exact class
  `FileFinder` on the program's own directory. The image finder answers there. This is the difference of
  15.5. The program asks a directory without compiled files instead, if the owner accepts row 4.
- `tests/test_wasm_importlib_smoke.py` stays. It defines its own class `BuiltinImporter`.
- `compiled_loader/catalog_tests.rs` and `module_table/tests.rs` lose the singleton.

### 15.9 Owner decisions

I change no contract. "Lines" are of `docs/spec/areas/compat/contracts/import_system_contract.md` on
this branch, then on `origin/main` at 28d9b5ff19, unless the row names another file.
`lane/native-typing-ast-3` has the text of this branch. In row 3, `origin/main` names `_MoltLoader` in
the second sentence, and neither `PathFinder` nor `_LoaderBasics`.

**Slice 1, needed with each choice.**

| # | Lines here; on `origin/main` | Old sentence | New sentence | Reason | What a user loses |
| --- | --- | --- | --- | --- | --- |
| 1 | 457-459; 436-438 | "`sys.path` does not decide the import of a compiled provider: `BuiltinImporter` on `sys.meta_path` serves the catalog. CPython would search `sys.path` for a source module; Molt does not." | "`sys.path` does not decide the import of a top-level compiled module: `PathFinder` on `sys.meta_path` serves it. CPython would search `sys.path`; Molt does not. An explicit `path` argument decides, as in CPython." | `BuiltinImporter` finds only built-in modules in CPython. | A program that removes `PathFinder` loses its source modules, as in CPython. |
| 2 | 274-280; 254-260 | "The existing runtime-owned `BuiltinImporter` is registered before `FrozenImporter` and `PathFinder` for Molt's compiled providers." and "Its read-only projection uses the admitted module registry and the shared compiled loader; describing a provider does not execute or publish it." and "This is Molt's existing compiled-provider classification, not a claim that compiled source modules are CPython builtins." | "`BuiltinImporter` answers for built-in modules, and `PathFinder` for every module with a source file. Each finder reads the admitted module registry. Describing a module does not execute or publish it." The third sentence goes. | One class must not stand for all modules. | Code that tests for `BuiltinImporter` to detect a compiled module stops working. |
| 3 | 353-354, 380-381, 393-394; 333-334, 360-361, 372-373 | "Generated metadata obtains the canonical `ModuleSpec` class and compiled-loader singleton directly from the runtime." and "`_LoaderBasics` and the shared compiled-loader singleton." and "internal loader classification, including reload's compiled-loader detection, does not change when a facade alias is rebound." | "Generated metadata obtains the canonical `ModuleSpec` class and the loader of the module directly from the runtime." and "`_LoaderBasics`, `SourceLoader`, `FileLoader` and `SourceFileLoader`." and "internal loader classification does not change when a facade alias is rebound." | Each source module has its own loader. | Two modules no longer share one loader object. |
| 4 | 203-204; 183-184 | "`sys.path_hooks` is the archive hook followed by `FileFinder.path_hook()`" | "`sys.path_hooks` is the archive hook followed by the directory hook. For a directory that directly holds a compiled module, package or namespace portion, the directory hook returns the finder of the image. For another directory it returns a `FileFinder`." | `pkgutil` must see the compiled modules. | `isinstance(finder, FileFinder)` is False for a directory of the program. Setuptools' `pkg_resources` registers on that class (from general knowledge). |
| 5 | 451; 430 | "`sys.path` is deterministic for a given build." | The same sentence, then: "It holds the directories from which the build took a top-level module of the program, in the order of the build and with the directory of the script first. Then come the runtime source roots. The last entry is `/__molt__/stdlib`, the logical directory of the stdlib." | `find_spec(name, sys.path)`, `pkgutil.iter_modules()` and `modulefinder` read it (15.5). | The program shows the build directories in `sys.path`. `__file__` shows them today. The entry `''` of the trusted tier goes. |
| 6 | 207-212, 240-244, 396-397; 187-192, 220-224, 375-376 | "The file loader classes and `_NamespacePath` stay in the machinery body, which declares them to the runtime; a filesystem hit or a namespace result acquires them by running that admitted body, never through a public `sys.modules` spelling." and "`FileFinder` is a native physical lookup leaf over its explicit directory, with no hook reentry, hidden bootstrap path injection, or module-name authorization exception." and "Invalidating a stateless `FileFinder` preserves its identity;" and "The frozen-external facade still requires machinery for its file, source and extension loader classes." | "The other file loader classes, `FileFinder` and `_NamespacePath` are classes of the pinned `_bootstrap_external`. A file that the build did not see, or a namespace result, runs that body." The other three texts go. | The text is wrong today: section 14 and the native class binding changed the code. | Nothing. |
| 7 | `docs/spec/areas/compat/surfaces/stdlib/stdlib_surface_matrix.md` 174; the same | "BuiltinImporter describes admitted compiled providers without execution. PathFinder owns path-hook selection and the public finder cache; native FileFinder performs exact-directory lookup." | "Each default finder describes its own kind of module without execution. PathFinder owns path-hook selection and the public finder cache; the finder of the image answers for a directory of compiled modules, and the pinned FileFinder for another directory." | It repeats rows 2 and 4. | Nothing. |
| 8 | `dynamic_execution_policy_contract.md`, not here; 104-106 | "`marshal.dumps` of a code object raises `ValueError`, and so does `marshal.loads` of data that holds one." | The same sentence, then: "`get_code` of a source or frozen loader raises `ImportError`, whatever files the machine holds." | The answer must not depend on a file that is left on the machine. | A tool that calls `get_code` on a compiled module gets an error. Choice B can end this. |

**Slice 2, the frozen modules.**

| # | Needed under | Lines here; on `origin/main` | Old sentence | New sentence | Reason | What a user loses |
| --- | --- | --- | --- | --- | --- | --- |
| 9 | both; the words in brackets only under candidate 2 | 275-276 and 303-304; 255-256 and 283-284. Also 0025, 105-108; the same | "Molt has no frozen bytecode, so `FrozenImporter.find_spec` returns `None`." and "`__file__`, `__spec__.origin`, a package's `__path__` and every `co_filename` report the module's logical source path." and, in 0025, "One rule keeps `co_filename == __file__ == __spec__.origin`, as for CPython's non-frozen stdlib" | "Molt has no frozen bytecode. `FrozenImporter.find_spec` describes `_frozen_importlib`, `_frozen_importlib_external` and `zipimport`, which CPython always freezes [each linked module that the pinned `Python/frozen.c` freezes], and the compiled body runs." The second sentence stays, then: "The origin of a built-in module is `built-in`, and that of a frozen module is `frozen`." 0025 gets the clause: "The origin of a frozen module is `frozen`." | CPython reports it in each mode (probed). HF-1402. | Candidate 1: nothing that a program is likely to read. Candidate 2: `os.__spec__.origin` is no path. |
| 10 | candidate 2 only | 0025, 104-108; the same | "The stdlib keeps a path-shaped name, not `<frozen NAME>`. Molt compiles every stdlib module ahead of time, not only CPython's frozen set." | "A stdlib module that CPython freezes has the `co_filename` `<frozen NAME>`, as in CPython. Each other stdlib module keeps a path-shaped name." | The default of CPython. | A traceback through `os` names no path. |

**Open choices of the owner.**

- **A. The frozen modules.** Candidate 1 or 2 (15.4). I recommend candidate 1.
- **B. `get_code`.** The refusal as the end state, or the code object of the module as a later slice
  (15.2). I recommend the refusal in slice 1 and the code object after HF-1546. The code object needs
  one more sentence in contract 0216, after "Any other text raises `NotImplementedError`.": "A code
  object that the build compiled also runs: `get_code` of a source loader returns the code object of its
  module, and `eval` and `exec` run its body in the namespaces of their call."
- **C. The exception of the refusal.** `ImportError` or `NotImplementedError`. I recommend `ImportError`
  (15.2).
- **D. `get_source` of a bundled module when the file is absent.** It raises `ImportError`, as CPython
  does without the file. CPython has the file, so `inspect.getsource(json)` works there. The other
  answer is to put the text of each module in the binary. I recommend `ImportError` and no text in the
  binary.

Row 4 is the one new difference from CPython that the core design makes. The other design leaves
`pkgutil` wrong.

### 15.10 Open defects that this design leaves

**Rows that exist.**

- HF-569: `ExtensionFileLoader` and `_imp.create_dynamic`. Extension rows keep Molt's own loader until
  then.
- HF-383: the files behind `get_resource_reader` and `get_data`.
- HF-1336: 34 C modules that do not load, so donor program 6 is not complete.
- HF-1402: open until slice 2. After slice 1 the three modules have a `SourceFileLoader`. No mode of
  CPython does that for them.
- HF-1233 and HF-1407: under candidate 1 they close with slice 1, because `site` and `os` then have
  their end state. Under candidate 2 they stay open until slice 2.
- HF-1541: closes with slice 1, if the owner of the row accepts 15.3.
- HF-1546: choice B needs it.

**Text for the integrator. The ledger has no row that names `iter_modules` or `walk_packages`.**

New row, `pkgutil` and an absent directory:

> `pkgutil.iter_modules(package.__path__)` and `pkgutil.walk_packages` give an empty list and no error
> when the sources of a compiled package are not on the machine. CPython lists the modules. By reading,
> 2026-12-29: pinned `pkgutil` asks the path-entry finder, and the default one lists the real directory.
> On 3.15, `PathFinder.discover` has the same cause. Next: the image finder of
> `docs/design/foundation/import_native_default_finders.md`, 15.5. Close with `pkgutil_compiled_package`
> on native and WASM, run where the sources are absent.

New row, the modules of the program and `sys.path`:

> `importlib.machinery.PathFinder.find_spec(name, sys.path)` is None for each compiled module of the
> program, and `pkgutil.iter_modules()` lists none of them. CPython finds them through the directory of
> the script. By reading, 2026-12-29: `startup_sys_path` (`platform.rs`) gives only the runtime source
> roots, and `''` for the trusted tier. Next: `docs/design/foundation/import_native_default_finders.md`,
> 15.5. Close with program 4 of 15.8.

New row, modules that only a listing names:

> A program that imports the names it gets from `pkgutil.iter_modules` or `walk_packages` finds only
> modules that the build linked for another reason. The closed-world rule links nothing for a computed
> name. The image finder lists what the binary holds, so an unlinked module is missing from the list
> with no error. From general knowledge, not checked: Django finds its management commands this way.
> Next: decide whether a listing of a package whose path the build proves is a demand for its modules.
> Close with a package whose modules only a listing names.

New row, `get_code` of the other loaders:

> `get_code` of `NamespaceLoader`, `SourcelessFileLoader` and `zipimporter` returns a code object in
> CPython. Their pinned bodies reach `compile` or `marshal`, which contract 0216 refuses. So the
> exception of a compiled program depends on the loader and on the files. By reading, 2026-12-29; not
> run. Next: the refusal of `SourceLoader.get_code` for all of them, and an empty compiled body for
> `NamespaceLoader`.

New row, `_setup` writes into a module of the program:

> A program that puts its own module in `sys.modules['math']` and then imports `importlib` finds a new
> `__spec__` and `__loader__` on that module. CPython leaves it alone, because it runs `_setup` before
> user code. By reading of the completion row of `_frozen_importlib`, and by a run of the pinned
> `_setup` in CPython, 2026-12-29. No Molt program was run. Next: the completion steps of
> `docs/design/foundation/import_native_default_finders.md`, 15.4.

Correction of HF-1407. Replace "CPython returns None there and finds site with the path finder." with:

> `BuiltinImporter.find_spec('site')` is None in CPython. `FrozenImporter` finds `site` by default: it
> is in `stdlib_modules` of `Python/frozen.c` on 3.12 to 3.15. Under `-X frozen_modules=off`,
> `PathFinder` finds it (run 2026-12-29).

**Not checked.** Any Molt run, instruction count, size or WASM result. Any Windows machine. Whether the
global slots of a module body allow a second run in another namespace while the first module lives. What
Molt's `compile` returns to a pinned caller. Whether a call of `runpy.run_module` enters the pinned
function or the native `molt_runpy_run_module` (15.2).
