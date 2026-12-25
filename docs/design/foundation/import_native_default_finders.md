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

## 15. The loader of a compiled module (HF-1233, HF-534, HF-1407, 2026-12-25)

**Status.** Design only. No code, no run. A critic reads it before the build.

**The wrong result.** `json.__spec__.loader` is an instance of `BuiltinImporter`. CPython gives
`SourceFileLoader('json', path)` and never makes an instance of `BuiltinImporter`.
`BuiltinImporter.find_spec('json')` returns a spec, and CPython returns None. `modulefinder`, `pyclbr`,
`doctest` and `linecache` in the pinned Lib read this loader.

**The cause.** One class does two jobs. `BuiltinImporter` finds the built-in names and also the whole
compiled catalog, so its loader stands for both.

**The contract.** `sys.meta_path` keeps CPython's three entries. The registry row states the kind of
its module. The kind selects the finder that answers and the loader, and nothing else does.

| Kind of the row | Finder that answers | `spec.loader` | `origin`, `has_location` |
| --- | --- | --- | --- |
| Built-in: C in CPython | `BuiltinImporter` | the class `BuiltinImporter` | `built-in`, False |
| Frozen: in `stdlib_modules` of the pinned `Python/frozen.c` | `FrozenImporter` | the class `FrozenImporter` | `frozen`, False; `loader_state` holds the file and the original name |
| Source | `PathFinder` | a new `SourceFileLoader(name, origin)` for each module | the logical source path, True |
| Namespace | `PathFinder` | `NamespaceLoader`, as today | None, False |
| Static extension | `PathFinder` | `ExtensionFileLoader(name, origin)`; HF-569 owns its `create_module`, so this row keeps today's loader until then | the path, True |

- **The catalog is a finder of its own, inside `PathFinder`.** `_get_spec` asks it before the path
  entries. It is not an object that a program can reach. A program that removes `PathFinder` loses the
  source modules, and one that removes `BuiltinImporter` keeps them, both as in CPython.
- For a submodule, the catalog answers only when the directory of the row is an entry of the `path`
  argument. For a top-level name `sys.path` still does not decide (owner, 2026-12-24).
- `__main__` started from a file gets `SourceFileLoader('__main__', file)` and `__spec__` None.
- `module.__loader__` is the loader of the spec for every kind, with `_io`, `builtins` and `sys` too.

**How the start stays cheap.** The reads of a loader must not run `_bootstrap_external`, and the loader
must be real from the first statement of a module. A value that is filled in at the first read cannot
do both: `vars(m)`, `globals().values()` and the C API read the dictionary directly. That rule was
tried for class members and deleted ([regret avoided](import_native_class_binding.md)).

So `SourceLoader`, `FileLoader` and `SourceFileLoader` become native classes of the pinned module, as
`_LoaderBasics` and `PathFinder` are. The runtime makes each class with all its functions. A function
that stays pinned runs its module at the first call. Four members that every import calls need native
bodies: `_LoaderBasics.create_module` and `exec_module`, `FileLoader.__init__` and `get_filename`.
A program that only reads a loader, or imports a module, then runs no line of `_bootstrap_external`.
Discovery adds `*.__loader__` and `*.__spec__` to the `importer` reads of
`molt_importlib_bootstrap_external_function`. A program that calls a pinned member of a loader links
the module, and a program that only reads one does not.

**HF-1541 gets simpler.** The runtime makes `get_code`, `get_data` and `source_to_code`, so it can
record each function when it makes the class, and its code object when the class statement moves the
body in. `exec_module` compares both. This replaces the step after the module body that the row asks
for. If the critic refuses this section, the row's own step stands.

**What is deleted.**

- `compiled_loader_singleton`, its state slot, and its three uses (`compiled_module_spec`,
  `publish_script_metadata`, tests).
- The catalog branch of `molt_importlib_compiled_loader_find_spec` and of
  `molt_importlib_importer_create_module`, which today returns None for a compiled source module.
- The instance rules of `exec_compiled_module`: the name that it takes from a loader without a module
  name. `SourceFileLoader.exec_module` reads `module.__name__`, as CPython does.
- The two empty answers `FrozenImporter.find_spec` and `_imp.find_frozen`. Both read the frozen rows.
- In the contract, the sentences "`BuiltinImporter` on `sys.meta_path` serves the catalog" and
  "`FrozenImporter.find_spec` returns `None`". That text is the owner's; the integrator takes it there.

**Cost at start, by reading; nothing is measured.** Once for each program: three more classes, about 20
function objects. `hello` pays this too, because `__main__` has a loader. For each source module that
runs: one object with two entries, `name` and `path`, whose values the spec already owns. Nothing is
read from a file. Measure `hello` and `import json` in retired instructions, before and after, and
count the calls of the `_bootstrap_external` initializer. **Kill line:** one call of that initializer in
a program that calls no loader member, or more than 1 % on `hello`. Over 1 %, the classes become
constant data of the image. The loader does not become lazy.

**What refutes it.** One program for all kinds, on 3.12 to 3.15, native and WASM: type and identity of
the loader, `name`, the last part of `path`, `origin` kind, `has_location`, `__loader__ is
__spec__.loader`, each finder asked for each kind, each finder removed in turn, and a submodule asked
with a foreign `path`. It must fail on today's runtime. Then `stdlib/builtin_module_specs`,
`stdlib/importlib_meta_path_member_demand` and the turtle spec program of HF-1233.

**Open, for the critic.**

1. CPython serves `os`, `abc`, `io` and the other frozen names from `FrozenImporter` by default
   (`use_frozen_modules = 1` in a release build, `Python/initconfig.c`). HF-1407 says that CPython finds
   `site` with the path finder. I read the source and did not run it. The oracle decides.
2. The file of a frozen module comes from `sys._stdlib_dir`, which Molt does not have. It needs the
   logical directory `/__molt__/stdlib`. A program can then see that name.
3. `get_source` on a bundled module asks for a file that is not on the machine. It raises `ImportError`,
   and CPython returns the text. The text is not in the image. This is a difference, not a limit that
   I may set.
